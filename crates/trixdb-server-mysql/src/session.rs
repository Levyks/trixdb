//! One MySQL connection: authentication, then statements run on a session of
//! the shared engine.

use std::collections::HashMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use opensrv_mysql::{
    AsyncMysqlShim, Column, ErrorKind, InitWriter, OkResponse, ParamParser, QueryResultWriter,
    StatementMetaWriter, StatusFlags,
};
use rand::RngCore;
use tokio::io::AsyncWrite;
use trixdb_core::{DbError, Fault, FaultContext, Phase, Value};
use trixdb_engine::{Engine, FetchLimits, Outcome, Prepared, Session, SessionConfig};

use crate::{MysqlOptions, WorkerAccounting};
use crate::convert::{Cell, cell, column, param_value, wire_error, wire_fault};

const MYSQL_NATIVE_PASSWORD: &str = "mysql_native_password";

/// The shim `opensrv-mysql` drives for one client connection.
pub struct TrixdbShim {
    engine: Engine,
    options: Arc<MysqlOptions>,
    accounting: Arc<WorkerAccounting>,
    connection_id: u32,
    salt: [u8; 20],
    authenticated: Mutex<Option<trixdb_engine::AuthenticatedIdentity>>,
    database: Mutex<Option<String>>,
    session: Option<Arc<Mutex<Session>>>,
    cancel_handle: Option<trixdb_core::cancel::CancelHandle>,
    prepared: HashMap<u32, Prepared>,
    next_statement: u32,
}

/// Bounded batch size for streaming rows from the blocking worker to the socket (G20).
const STREAM_BATCH_ROWS: usize = 256;
/// Maximum queued batches in flight per connection (1 queued + 1 writing).
const STREAM_MAX_PENDING_BATCHES: usize = 2;

/// Explicit streaming events: a closed channel without [`StreamEvent::Eof`]
/// indicates a worker panic or abnormal termination and NEVER terminates the
/// wire result as a successful EOF (G20.B).
enum StreamEvent {
    Batch(Vec<Vec<Cell>>),
    Eof,
    Failed(DbError),
}

/// RAII guard decrementing `active_workers` even on panic.
struct ActiveWorkerGuard(Arc<WorkerAccounting>);
impl ActiveWorkerGuard {
    fn enter(accounting: &Arc<WorkerAccounting>) -> Self {
        accounting.active_workers.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(accounting))
    }
}
impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.0.active_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What running one statement produced, ready to be written.
enum Reply {
    Rows {
        columns: Vec<Column>,
        rx: tokio::sync::mpsc::Receiver<StreamEvent>,
        cancel: Option<trixdb_core::cancel::CancelHandle>,
    },
    Ok(OkResponse),
}

impl TrixdbShim {
    pub(crate) fn new(
        engine: Engine,
        options: Arc<MysqlOptions>,
        accounting: Arc<WorkerAccounting>,
        connection_id: u32,
    ) -> Self {
        let mut salt = [0u8; 20];
        rand::thread_rng().fill_bytes(&mut salt);
        // The protocol cannot carry a NUL (or `$`) in the scramble.
        for byte in &mut salt {
            *byte = 33 + *byte % 94;
            if *byte == b'$' {
                *byte = b'%';
            }
        }
        Self {
            engine,
            options,
            accounting,
            connection_id,
            salt,
            authenticated: Mutex::new(None),
            database: Mutex::new(None),
            session: None,
            cancel_handle: None,
            prepared: HashMap::new(),
            next_statement: 0,
        }
    }

    /// The session of this connection, opened on first use from the verified
    /// identity proof captured during the handshake (G04).
    fn session(&mut self) -> Result<Arc<Mutex<Session>>, DbError> {
        if let Some(session) = &self.session {
            return Ok(Arc::clone(session));
        }
        let identity = lock(&self.authenticated)
            .clone()
            .ok_or_else(|| DbError::Identity(trixdb_core::IdentityFault::Unauthenticated))?;
        let mut config = SessionConfig::mysql();
        if let Some(database) = lock(&self.database).clone() {
            config.schema =
                trixdb_sql::ident::fold_unquoted(&database, trixdb_core::Dialect::Oracle);
        }
        // The identity the handshake verified, never a second lookup of the
        // user name: a catalog identity keeps its principal, a development
        // identity is refused once its name is a principal.
        let mut session = self.engine.open_session(identity, config)?;
        session.set_read_only(self.options.read_only);
        self.cancel_handle = Some(session.cancellation());
        let session = Arc::new(Mutex::new(session));
        self.session = Some(Arc::clone(&session));
        Ok(session)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn ok_response(
    affected_rows: u64,
    last_insert_id: u64,
    in_transaction: bool,
    autocommit: bool,
) -> OkResponse {
    let mut flags = StatusFlags::empty();
    if in_transaction {
        flags |= StatusFlags::SERVER_STATUS_IN_TRANS;
    }
    if autocommit {
        flags |= StatusFlags::SERVER_STATUS_AUTOCOMMIT;
    }
    OkResponse {
        header: 0,
        affected_rows,
        last_insert_id,
        status_flags: flags,
        warnings: 0,
        info: String::new(),
        session_state_info: String::new(),
    }
}

/// Stream rows from `outcome` in byte- and row-bounded batches (`FetchLimits`)
/// over a bounded channel (`STREAM_MAX_PENDING_BATCHES`) with explicit terminal
/// [`StreamEvent::Eof`] and panic safety (`catch_unwind`), so slow readers stay
/// memory-bounded, worker panics surface as errors rather than truncated EOFs,
/// and client disconnects cancel and settle the worker promptly (G20.B/C).
fn stream_outcome(
    outcome: Outcome,
    in_transaction: bool,
    autocommit: bool,
    max_batch_bytes: usize,
    accounting: Arc<WorkerAccounting>,
    cancel: Option<trixdb_core::cancel::CancelHandle>,
) -> Result<Reply, DbError> {
    match outcome {
        Outcome::Rows(mut cursor) => {
            let schema = cursor.schema().to_vec();
            let columns = schema.iter().map(column).collect();
            let (tx, rx) = tokio::sync::mpsc::channel(STREAM_MAX_PENDING_BATCHES);
            let nz = std::num::NonZeroUsize::new(STREAM_BATCH_ROWS).expect("nonzero batch rows");
            let limits = FetchLimits::new(nz, max_batch_bytes.max(1024));
            let worker_cancel = cancel.clone();
            tokio::task::spawn_blocking(move || {
                let _active = ActiveWorkerGuard::enter(&accounting);
                let run = catch_unwind(AssertUnwindSafe(|| {
                    loop {
                        match cursor.fetch_bounded(limits) {
                            Ok(fetched) => {
                                if !fetched.rows.is_empty() {
                                    let encoded: Vec<Vec<Cell>> = fetched
                                        .rows
                                        .into_iter()
                                        .map(|row| {
                                            row.values
                                                .into_iter()
                                                .zip(&schema)
                                                .map(|(value, meta)| cell(value, &meta.data_type))
                                                .collect()
                                        })
                                        .collect();
                                    if tx.blocking_send(StreamEvent::Batch(encoded)).is_err() {
                                        accounting.cancelled.fetch_add(1, Ordering::AcqRel);
                                        if let Some(c) = &worker_cancel {
                                            c.cancel();
                                        }
                                        let _ = cursor.close();
                                        return;
                                    }
                                }
                                if fetched.eof {
                                    let _ = tx.blocking_send(StreamEvent::Eof);
                                    let _ = cursor.close();
                                    return;
                                }
                            }
                            Err(err) => {
                                let _ = tx.blocking_send(StreamEvent::Failed(err));
                                let _ = cursor.close();
                                return;
                            }
                        }
                    }
                }));
                if run.is_err() {
                    let _ = tx.blocking_send(StreamEvent::Failed(DbError::Internal(
                        "mysql streaming worker panicked".into(),
                    )));
                }
            });
            Ok(Reply::Rows {
                columns,
                rx,
                cancel,
            })
        }
        Outcome::Mutation(mutation) => Ok(Reply::Ok(ok_response(
            mutation.affected,
            mutation.generated_id.unwrap_or(0),
            in_transaction,
            autocommit,
        ))),
        Outcome::Command | Outcome::Plsql(_) => {
            Ok(Reply::Ok(ok_response(0, 0, in_transaction, autocommit)))
        }
    }
}

/// Run a closure on the blocking pool with the session locked.
///
/// A failure comes back as a [`Fault`] whose context carries the zero-based row
/// the statement was processing, when a DML loop noted one, so MySQL text can
/// say "at row N".
async fn blocking<T: Send + 'static>(
    session: Arc<Mutex<Session>>,
    work: impl FnOnce(&mut Session) -> Result<T, DbError> + Send + 'static,
) -> Result<T, Fault> {
    tokio::task::spawn_blocking(move || {
        let mut session = lock(&session);
        work(&mut session).map_err(|error| Fault::new(error, session.last_fault_context()))
    })
    .await
    .map_err(|e| unlocated(DbError::Internal(format!("worker join: {e}"))))?
}

fn unlocated(error: DbError) -> Fault {
    Fault::new(error, FaultContext::in_phase(Phase::Execute))
}

async fn send<W: AsyncWrite + Send + Unpin>(
    results: QueryResultWriter<'_, W>,
    reply: Result<Reply, Fault>,
) -> io::Result<()> {
    match reply {
        Ok(Reply::Ok(ok)) => results.completed(ok).await,
        Ok(Reply::Rows {
            columns,
            mut rx,
            cancel,
        }) => {
            let mut writer = results.start(&columns).await?;
            let mut saw_eof = false;
            while let Some(event) = rx.recv().await {
                match event {
                    StreamEvent::Batch(rows) => {
                        for row in rows {
                            for cell in row {
                                writer.write_col(cell)?;
                            }
                            if let Err(io_err) = writer.end_row().await {
                                if let Some(c) = &cancel {
                                    c.cancel();
                                }
                                return Err(io_err);
                            }
                        }
                    }
                    StreamEvent::Eof => {
                        saw_eof = true;
                        break;
                    }
                    StreamEvent::Failed(error) => {
                        let (kind, text) = wire_error(&error, trixdb_core::Phase::Fetch);
                        return writer.finish_error(kind, &text).await;
                    }
                }
            }
            if !saw_eof {
                // Sender closed without explicit Eof (worker crashed or aborted):
                // NEVER finish cleanly on a truncated result set (G20.B).
                return writer
                    .finish_error(
                        ErrorKind::ER_UNKNOWN_ERROR,
                        b"query stream terminated before EOF",
                    )
                    .await;
            }
            writer.finish().await
        }
        Err(fault) => {
            let (kind, text) = wire_fault(&fault);
            results.error(kind, &text).await
        }
    }
}

#[async_trait]
impl<W: AsyncWrite + Send + Unpin> AsyncMysqlShim<W> for TrixdbShim {
    type Error = io::Error;

    fn version(&self) -> String {
        self.options.server_version.clone()
    }

    fn connect_id(&self) -> u32 {
        self.connection_id
    }

    fn salt(&self) -> [u8; 20] {
        self.salt
    }

    async fn authenticate(
        &self,
        auth_plugin: &str,
        username: &[u8],
        salt: &[u8],
        auth_data: &[u8],
    ) -> bool {
        if auth_plugin != MYSQL_NATIVE_PASSWORD {
            return false;
        }
        let Ok(user) = std::str::from_utf8(username) else {
            return false;
        };
        let key = trixdb_sql::ident::fold_unquoted(user, trixdb_core::Dialect::Oracle);
        // One consistent read of the principal and its verifiers; only a
        // successful verification against it yields the identity.
        let identity = match self.engine.login_ticket(&key) {
            Ok(Some(ticket)) => ticket
                .verify_mysql_native(salt, auth_data)
                .ok()
                .map(trixdb_sql::auth::AuthenticatedIdentity::Catalog),
            Ok(None) => match &self.options.auth {
                trixdb_sql::auth::ListenerAuth::CatalogOnly => None,
                trixdb_sql::auth::ListenerAuth::DevelopmentLoopback(dev) => dev
                    .verify_mysql_native(salt, auth_data)
                    .then(|| trixdb_sql::auth::AuthenticatedIdentity::DevelopmentLoopback {
                        user: key,
                    }),
            },
            Err(error) => {
                tracing::warn!(user = %key, %error, "failed to read login ticket");
                None
            }
        };
        let accepted = identity.is_some();
        *lock(&self.authenticated) = identity;
        accepted
    }

    async fn on_prepare<'a>(
        &'a mut self,
        query: &'a str,
        info: StatementMetaWriter<'a, W>,
    ) -> io::Result<()> {
        if self.prepared.len() >= self.options.max_statements_per_conn {
            return info
                .error(
                    ErrorKind::ER_MAX_PREPARED_STMT_COUNT_REACHED,
                    b"Can't create more than max_prepared_stmt_count statements",
                )
                .await;
        }
        let prepared = match self.session() {
            Ok(session) => {
                let sql = query.to_string();
                blocking(session, move |s| s.prepare(&sql)).await
            }
            Err(error) => Err(unlocated(error)),
        };
        match prepared {
            Ok(prepared) => {
                self.next_statement = self.next_statement.wrapping_add(1).max(1);
                let id = self.next_statement;
                let description = prepared.describe();
                let params: Vec<Column> = description
                    .parameters
                    .iter()
                    .map(|p| match &p.data_type {
                        Some(data_type) => column(&trixdb_core::ColumnMeta::new("?", data_type.clone(), true)),
                        None => column(&trixdb_core::ColumnMeta::new(
                            "?",
                            trixdb_core::DataType::Varchar { max_len: None },
                            true,
                        )),
                    })
                    .collect();
                let columns: Vec<Column> = description.columns.iter().map(|c| column(&c.meta)).collect();
                self.prepared.insert(id, prepared);
                info.reply(id, &params, &columns).await
            }
            Err(error) => {
                let (kind, text) = wire_error(&error.condition, trixdb_core::Phase::Prepare);
                info.error(kind, &text).await
            }
        }
    }

    async fn on_execute<'a>(
        &'a mut self,
        id: u32,
        params: ParamParser<'a>,
        results: QueryResultWriter<'a, W>,
    ) -> io::Result<()> {
        let Some(prepared) = self.prepared.get(&id).cloned() else {
            return results
                .error(ErrorKind::ER_UNKNOWN_STMT_HANDLER, b"Unknown prepared statement handler")
                .await;
        };
        let binds: Result<Vec<trixdb_core::OwnedBind>, DbError> =
            params.into_iter().map(param_value).collect();
        let reply = match (binds, self.session()) {
            (Ok(binds), Ok(session)) => {
                let max_batch_bytes = self.options.max_batch_bytes;
                let accounting = Arc::clone(&self.accounting);
                let cancel = self.cancel_handle.clone();
                blocking(session, move |s| {
                    let execution = s.execute_prepared_typed(&prepared, &binds)?;
                    let in_transaction = execution.status.in_transaction;
                    let autocommit = s.config().autocommit;
                    stream_outcome(
                        execution.outcome,
                        in_transaction,
                        autocommit,
                        max_batch_bytes,
                        accounting,
                        cancel,
                    )
                })
                .await
            }
            (Err(error), _) | (_, Err(error)) => Err(unlocated(error)),
        };
        send(results, reply).await
    }

    async fn on_close<'a>(&'a mut self, stmt: u32)
    where
        W: 'async_trait,
    {
        self.prepared.remove(&stmt);
    }

    async fn on_query<'a>(
        &'a mut self,
        query: &'a str,
        results: QueryResultWriter<'a, W>,
    ) -> io::Result<()> {
        let reply = match self.session() {
            Ok(session) => {
                let sql = query.to_string();
                let max_batch_bytes = self.options.max_batch_bytes;
                let accounting = Arc::clone(&self.accounting);
                let cancel = self.cancel_handle.clone();
                blocking(session, move |s| {
                    let execution = s.execute(&sql, &[])?;
                    let in_transaction = execution.status.in_transaction;
                    let autocommit = s.config().autocommit;
                    stream_outcome(
                        execution.outcome,
                        in_transaction,
                        autocommit,
                        max_batch_bytes,
                        accounting,
                        cancel,
                    )
                })
                .await
            }
            Err(error) => Err(unlocated(error)),
        };
        send(results, reply).await
    }

    async fn on_init<'a>(&'a mut self, database: &'a str, writer: InitWriter<'a, W>) -> io::Result<()> {
        let schema = trixdb_sql::ident::fold_unquoted(database, trixdb_core::Dialect::Oracle);
        *lock(&self.database) = Some(database.to_string());
        let switched = match self.session() {
            Ok(session) => {
                let sql = format!("USE `{}`", database.replace('`', "``"));
                let _ = schema;
                blocking(session, move |s| s.execute(&sql, &[]).map(|_| ())).await
            }
            Err(error) => Err(unlocated(error)),
        };
        match switched {
            Ok(()) => writer.ok().await,
            Err(error) => {
                let (kind, text) = wire_error(&error.condition, trixdb_core::Phase::Execute);
                writer.error(kind, &text).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The handshake (`authenticate`) and the lazy open (`session`) are the
    //! two real steps of a login; the races between them run through both.

    use sha1::{Digest, Sha1};
    use trixdb_sql::auth::{DevCredentials, ListenerAuth};

    use super::*;

    /// The client's `mysql_native_password` answer to `salt`.
    fn scramble(password: &str, salt: &[u8]) -> Vec<u8> {
        let stage1 = Sha1::digest(password.as_bytes());
        let mask = Sha1::new()
            .chain_update(salt)
            .chain_update(Sha1::digest(stage1))
            .finalize();
        stage1.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect()
    }

    fn shim(engine: &Engine, auth: ListenerAuth) -> TrixdbShim {
        let options = MysqlOptions { auth, ..MysqlOptions::default() };
        TrixdbShim::new(
            engine.clone(),
            Arc::new(options),
            Arc::new(WorkerAccounting::default()),
            1,
        )
    }

    fn dev() -> ListenerAuth {
        ListenerAuth::DevelopmentLoopback(DevCredentials::new("dev-pw").unwrap())
    }

    fn login(shim: &TrixdbShim, user: &str, password: &str) -> bool {
        let salt = shim.salt;
        let answer = scramble(password, &salt);
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(<TrixdbShim as AsyncMysqlShim<Vec<u8>>>::authenticate(
                shim,
                MYSQL_NATIVE_PASSWORD,
                user.as_bytes(),
                &salt,
                &answer,
            ))
    }

    fn admin(engine: &Engine, sql: &str) {
        engine.session(SessionConfig::oracle()).execute(sql, &[]).unwrap();
    }

    fn engine_with_alice() -> Engine {
        let engine = Engine::in_memory().unwrap();
        admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
        admin(&engine, "GRANT CREATE SESSION TO alice");
        engine
    }

    fn runs(shim: &mut TrixdbShim, sql: &str) -> bool {
        let session = shim.session().unwrap();
        lock(&session).execute(sql, &[]).is_ok()
    }

    #[test]
    fn credentials_are_checked_against_the_user_that_exists() {
        let engine = engine_with_alice();
        let catalog_only = shim(&engine, ListenerAuth::CatalogOnly);
        assert!(login(&catalog_only, "alice", "secret1"));
        assert!(!login(&catalog_only, "alice", "wrong"));
        assert!(!login(&catalog_only, "zed", "dev-pw"), "no development credential");
        // The development password never opens a catalog user.
        let with_dev = shim(&engine, dev());
        assert!(!login(&with_dev, "alice", "dev-pw"));
        assert!(login(&with_dev, "zed", "dev-pw"));
        // A failed attempt leaves no identity behind.
        assert!(lock(&with_dev.authenticated).is_some());
        assert!(!login(&with_dev, "zed", "other"));
        assert!(lock(&with_dev.authenticated).is_none());
    }

    #[test]
    fn catalog_identity_reaches_the_open_and_never_falls_back_to_an_owner_session() {
        let engine = engine_with_alice();
        let mut now = shim(&engine, ListenerAuth::CatalogOnly);
        assert!(login(&now, "alice", "secret1"));
        assert_eq!(lock(&now.session().unwrap()).user(), "ALICE");
        assert!(!runs(&mut now, "CREATE TABLE t (id INT)"), "restricted to ALICE's rights");

        for auth in [ListenerAuth::CatalogOnly, dev()] {
            // Dropped between handshake and first use: refused, in particular
            // not an owner session for a name that looks unregistered now.
            let mut dropped = shim(&engine, auth.clone());
            assert!(login(&dropped, "alice", "secret1"));
            admin(&engine, "DROP USER alice");
            assert!(dropped.session().is_err());
            // Created again: another principal, refused.
            admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
            admin(&engine, "GRANT CREATE SESSION TO alice");
            assert!(dropped.session().is_err());
            // Rotated in the window: refused.
            let mut rotated = shim(&engine, auth);
            assert!(login(&rotated, "alice", "secret1"));
            admin(&engine, "ALTER USER alice IDENTIFIED BY secret1");
            assert!(rotated.session().is_err());
        }
    }

    #[test]
    fn development_identity_never_turns_into_a_catalog_session() {
        let engine = engine_with_alice();
        let mut zed = shim(&engine, dev());
        assert!(login(&zed, "zed", "dev-pw"));
        assert!(runs(&mut zed, "CREATE TABLE mine (id INT)"), "unrestricted development owner");

        let mut yan = shim(&engine, dev());
        assert!(login(&yan, "yan", "dev-pw"));
        admin(&engine, "CREATE USER yan IDENTIFIED BY pw");
        admin(&engine, "GRANT CREATE SESSION TO yan");
        assert!(yan.session().is_err());

        let mut staff = shim(&engine, dev());
        assert!(login(&staff, "staff", "dev-pw"));
        admin(&engine, "CREATE ROLE staff");
        assert!(staff.session().is_err());
    }
}
