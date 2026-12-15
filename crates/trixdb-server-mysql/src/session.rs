//! One MySQL connection: authentication, then statements run on a session of
//! the shared engine.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use opensrv_mysql::{
    AsyncMysqlShim, Column, ErrorKind, InitWriter, OkResponse, ParamParser, QueryResultWriter,
    StatementMetaWriter, StatusFlags,
};
use rand::RngCore;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWrite;
use trixdb_core::{DbError, Fault, FaultContext, Phase, Row, Value};
use trixdb_sql::prepared::{Outcome, Prepared};
use trixdb_sql::{Engine, Session, SessionConfig};

use crate::MysqlOptions;
use crate::convert::{Cell, cell, column, param_value, wire_error, wire_fault};

const MYSQL_NATIVE_PASSWORD: &str = "mysql_native_password";

/// The shim `opensrv-mysql` drives for one client connection.
pub struct TrixdbShim {
    engine: Engine,
    options: Arc<MysqlOptions>,
    connection_id: u32,
    salt: [u8; 20],
    authenticated: Mutex<Option<trixdb_sql::auth::AuthenticatedIdentity>>,
    database: Mutex<Option<String>>,
    session: Option<Arc<Mutex<Session>>>,
    prepared: HashMap<u32, Prepared>,
    next_statement: u32,
}

/// Bounded batch size for streaming rows from the blocking worker to the socket (G20).
const STREAM_BATCH_ROWS: usize = 256;
/// Maximum queued batches in flight per connection (1 queued + 1 writing).
const STREAM_MAX_PENDING_BATCHES: usize = 2;

/// What running one statement produced, ready to be written.
enum Reply {
    Rows {
        columns: Vec<Column>,
        rx: tokio::sync::mpsc::Receiver<Result<Vec<Vec<Cell>>, DbError>>,
    },
    Ok(OkResponse),
}

impl TrixdbShim {
    pub(crate) fn new(engine: Engine, options: Arc<MysqlOptions>, connection_id: u32) -> Self {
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
            connection_id,
            salt,
            authenticated: Mutex::new(None),
            database: Mutex::new(None),
            session: None,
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
            .ok_or_else(|| DbError::InsufficientPrivileges("connection not authenticated".into()))?;
        let mut config = SessionConfig::mysql();
        if let Some(database) = lock(&self.database).clone() {
            config.schema =
                trixdb_sql::ident::fold_unquoted(&database, trixdb_sql::Dialect::Oracle);
        }
        let mut session = match identity {
            trixdb_sql::auth::AuthenticatedIdentity::Catalog(lease) => {
                self.engine.open_authenticated(lease, config)?
            }
            trixdb_sql::auth::AuthenticatedIdentity::DevelopmentLoopback { user } => {
                config.user =
                    trixdb_sql::ident::fold_unquoted(&user, trixdb_sql::Dialect::Oracle);
                self.engine.login(config)?
            }
        };
        session.set_read_only(self.options.read_only);
        let session = Arc::new(Mutex::new(session));
        self.session = Some(Arc::clone(&session));
        Ok(session)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn xor(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b).map(|(a, b)| a ^ b).collect()
}

/// Whether `scramble` proves knowledge of the password whose double SHA-1 is
/// `stored`: `scramble = SHA1(pw) XOR SHA1(salt || SHA1(SHA1(pw)))`.
fn native_password_matches(stored: &[u8; 20], salt: &[u8], scramble: &[u8]) -> bool {
    if scramble.len() != 20 {
        return false;
    }
    let mask = Sha1::new().chain_update(salt).chain_update(stored).finalize();
    let stage1 = xor(scramble, &mask);
    let check: [u8; 20] = Sha1::digest(&stage1).into();
    // Compare every byte so the time taken says nothing about a prefix.
    check.iter().zip(stored).fold(0, |d, (a, b)| d | (a ^ b)) == 0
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

/// Stream rows from `outcome` in bounded batches of `STREAM_BATCH_ROWS` over a
/// bounded channel (`STREAM_MAX_PENDING_BATCHES`), so slow readers never cause
/// unbounded buffering and client disconnect stops the worker immediately (G20).
fn stream_outcome(
    outcome: Outcome,
    in_transaction: bool,
    autocommit: bool,
) -> Result<Reply, DbError> {
    match outcome {
        Outcome::Rows(mut cursor) => {
            let schema = cursor.schema().to_vec();
            let columns = schema.iter().map(column).collect();
            let (tx, rx) = tokio::sync::mpsc::channel(STREAM_MAX_PENDING_BATCHES);
            tokio::task::spawn_blocking(move || {
                loop {
                    let mut batch = Vec::with_capacity(STREAM_BATCH_ROWS);
                    for _ in 0..STREAM_BATCH_ROWS {
                        match cursor.next_row() {
                            Ok(Some(Row { values })) => {
                                batch.push(
                                    values
                                        .into_iter()
                                        .zip(&schema)
                                        .map(|(value, meta)| cell(value, &meta.data_type))
                                        .collect(),
                                );
                            }
                            Ok(None) => break,
                            Err(err) => {
                                let _ = tx.blocking_send(Err(err));
                                return;
                            }
                        }
                    }
                    if batch.is_empty() {
                        break;
                    }
                    if tx.blocking_send(Ok(batch)).is_err() {
                        // Receiver dropped (client disconnected); settle and exit.
                        break;
                    }
                }
            });
            Ok(Reply::Rows { columns, rx })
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
        trixdb_sql::fault_row::clear_row();
        work(&mut lock(&session)).map_err(|error| {
            let mut context = FaultContext::in_phase(Phase::Execute);
            context.row = trixdb_sql::fault_row::take_row();
            Fault::new(error, context)
        })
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
        Ok(Reply::Rows { columns, mut rx }) => {
            let mut writer = results.start(&columns).await?;
            while let Some(batch) = rx.recv().await {
                match batch {
                    Ok(rows) => {
                        for row in rows {
                            for cell in row {
                                writer.write_col(cell)?;
                            }
                            writer.end_row().await?;
                        }
                    }
                    Err(error) => {
                        let (kind, text) = wire_error(&error, trixdb_core::Phase::Fetch);
                        return writer.finish_error(kind, &text).await;
                    }
                }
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
        let key = trixdb_sql::ident::fold_unquoted(user, trixdb_sql::Dialect::Oracle);
        if self.engine.catalog().pin().principal(&key).is_some() {
            let stored = match self.engine.verifiers(&key) {
                Ok(Some(verifiers)) => Some(verifiers.mysql_native),
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(user = %key, %error, "failed to load password verifiers");
                    None
                }
            };
            let accepted =
                stored.is_some_and(|stored| native_password_matches(&stored, salt, auth_data));
            if accepted
                && let Ok(lease) = self.engine.issue_verified_lease(&key)
            {
                *lock(&self.authenticated) =
                    Some(trixdb_sql::auth::AuthenticatedIdentity::Catalog(lease));
                return true;
            }
            return false;
        }
        match &self.options.auth {
            trixdb_sql::auth::ListenerAuth::CatalogOnly => false,
            trixdb_sql::auth::ListenerAuth::DevelopmentLoopback(dev) => {
                let stored: [u8; 20] =
                    Sha1::digest(Sha1::digest(dev.secret_str().as_bytes())).into();
                if native_password_matches(&stored, salt, auth_data) {
                    *lock(&self.authenticated) = Some(
                        trixdb_sql::auth::AuthenticatedIdentity::DevelopmentLoopback {
                            user: user.to_string(),
                        },
                    );
                    true
                } else {
                    false
                }
            }
        }
    }

    async fn on_prepare<'a>(
        &'a mut self,
        query: &'a str,
        info: StatementMetaWriter<'a, W>,
    ) -> io::Result<()> {
        let prepared = match self.session() {
            Ok(session) => {
                let sql = query.to_string();
                blocking(session, move |s| s.prepare(&sql)).await
            }
            Err(error) => Err(unlocated(error)),
        };
        match prepared {
            Ok(prepared) => {
                self.next_statement += 1;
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
        let binds: Result<Vec<Value>, DbError> = params.into_iter().map(param_value).collect();
        let reply = match (binds, self.session()) {
            (Ok(binds), Ok(session)) => {
                blocking(session, move |s| {
                    let execution = s.execute_prepared(&prepared, &binds)?;
                    let in_transaction = execution.status.in_transaction;
                    let autocommit = s.config().autocommit;
                    stream_outcome(execution.outcome, in_transaction, autocommit)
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
                blocking(session, move |s| {
                    let execution = s.execute(&sql, &[])?;
                    let in_transaction = execution.status.in_transaction;
                    let autocommit = s.config().autocommit;
                    stream_outcome(execution.outcome, in_transaction, autocommit)
                })
                .await
            }
            Err(error) => Err(unlocated(error)),
        };
        send(results, reply).await
    }

    async fn on_init<'a>(&'a mut self, database: &'a str, writer: InitWriter<'a, W>) -> io::Result<()> {
        let schema = trixdb_sql::ident::fold_unquoted(database, trixdb_sql::Dialect::Oracle);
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
