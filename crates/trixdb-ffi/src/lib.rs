//! BoltFFI native bridge over the public [`trixdb`] embedded facade.
//!
//! This crate depends exclusively on the public `trixdb` crate (no internal
//! engine, SQL, storage, catalog, or wire-listener imports).

// `TrixError` is BoltFFI's `#[error]` record: bindings marshal it by value
// across the language boundary, so it cannot be boxed.
#![allow(clippy::result_large_err)]

#[cfg(feature = "native-allocator")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod error;
#[cfg(feature = "listeners")]
mod listeners;
mod packed;
#[cfg(all(trixdb_pgo_training, feature = "listeners"))]
mod pgo_training;
pub mod types;

use std::num::NonZeroUsize;

use std::sync::{Mutex, RwLock};

use boltffi::export;
use trixdb::{
    BatchMode, BoundParam, Cancel, CancelHandle, CancelSignal, Database, Dialect, Durability,
    FetchLimits, InsertedKeys, MemoryTemplate, Outcome, Prepared, QueryCursor, Session,
    SessionStatus, StatementRef,
};

pub use error::{ErrorCode, ErrorPhase, RetryKind, TrixError};
#[cfg(feature = "listeners")]
pub use listeners::TrixListener;
pub use types::{
    BatchOutcome, BindKindTag, ColumnDescriptor, ExecutionSummary, FfiParam, FfiRow, FfiValue,
    KeyRequest, KeyRows, MutationOutcome, OpenOptions, OutcomeKind, ParamMeta, ParamRow, RowBatch,
    SessionOptions, SessionStateSnapshot, SqlDialect, SqlTypeTag, StatementDescription,
    StatementKindTag, TxnStateKind,
};

boltffi::scaffolding!();

/// Checked by managed loaders before any database operation.
pub const TRIXDB_FFI_ABI_VERSION: u32 = 4;

#[export]
pub fn trixdb_abi_version() -> u32 {
    TRIXDB_FFI_ABI_VERSION
}

#[export]
pub fn trixdb_engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[export]
pub fn open_in_memory() -> Result<TrixDatabase, TrixError> {
    TrixDatabase::in_memory()
}

#[export]
pub fn open_file(path: String) -> Result<TrixDatabase, TrixError> {
    TrixDatabase::open(path)
}

#[export]
pub fn open_file_with_options(
    path: String,
    options: OpenOptions,
) -> Result<TrixDatabase, TrixError> {
    TrixDatabase::open_with_options(path, options)
}

/// An embedded TrixDB database instance (in-memory or persistent file-backed).
#[export]
pub struct TrixDatabase {
    inner: RwLock<Option<Database>>,
    #[cfg(feature = "listeners")]
    listeners: std::sync::Mutex<Vec<std::sync::Arc<listeners::ListenerInner>>>,
}

#[export]
impl TrixDatabase {
    fn from_database(db: Database) -> Self {
        Self {
            inner: RwLock::new(Some(db)),
            #[cfg(feature = "listeners")]
            listeners: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub fn in_memory() -> Result<TrixDatabase, TrixError> {
        let db = Database::builder()
            .retention_janitor_interval(None)
            .in_memory()
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Connect))?;
        Ok(Self::from_database(db))
    }

    pub fn open(path: String) -> Result<TrixDatabase, TrixError> {
        Self::open_with_options(
            path,
            OpenOptions {
                immediate_durability: true,
                page_cache_bytes: None,
            },
        )
    }

    pub fn open_with_options(
        path: String,
        options: OpenOptions,
    ) -> Result<TrixDatabase, TrixError> {
        let mut builder = Database::builder().durability(if options.immediate_durability {
            Durability::Immediate
        } else {
            Durability::None
        });
        if let Some(bytes) = options.page_cache_bytes {
            builder = builder.page_cache_bytes(usize::try_from(bytes).unwrap_or(usize::MAX));
        }
        let db = builder
            .retention_janitor_interval(None)
            .open(&path)
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Connect))?;
        Ok(Self::from_database(db))
    }

    /// Start a catalog-authenticated MySQL listener on this database.
    #[cfg(feature = "listeners")]
    pub fn serve_mysql(&self, address: String) -> Result<TrixListener, TrixError> {
        self.start_listener(address, listeners::Protocol::Mysql)
    }

    /// Start a catalog-authenticated Oracle listener on this database.
    #[cfg(feature = "listeners")]
    pub fn serve_tns(
        &self,
        address: String,
        service_name: String,
    ) -> Result<TrixListener, TrixError> {
        self.serve_tns_with_timestamps_as_date(address, service_name, false)
    }

    /// Start an Oracle listener with an explicit zone-less timestamp mapping.
    #[cfg(feature = "listeners")]
    pub fn serve_tns_with_timestamps_as_date(
        &self,
        address: String,
        service_name: String,
        timestamps_as_date: bool,
    ) -> Result<TrixListener, TrixError> {
        self.start_listener(
            address,
            listeners::Protocol::Tns {
                service_name,
                timestamps_as_date,
            },
        )
    }

    pub fn connect(&self, options: SessionOptions) -> Result<TrixSession, TrixError> {
        let dialect = Dialect::from(options.dialect);
        let config = options.to_session_config();
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        let session = db
            .session_with(config)
            .map_err(|e| TrixError::from_db_error(e, dialect, None, ErrorPhase::Connect))?;
        Ok(TrixSession::from_session(session))
    }

    pub fn login(&self, options: SessionOptions) -> Result<TrixSession, TrixError> {
        let dialect = Dialect::from(options.dialect);
        let config = options.to_session_config();
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        let session = db
            .login(config)
            .map_err(|e| TrixError::from_db_error(e, dialect, None, ErrorPhase::Connect))?;
        Ok(TrixSession::from_session(session))
    }

    pub fn authenticate_and_connect(
        &self,
        user: String,
        password: String,
        options: SessionOptions,
    ) -> Result<TrixSession, TrixError> {
        let dialect = Dialect::from(options.dialect);
        let config = options.to_session_config();
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        let lease = db
            .authenticate(&user, &password)
            .map_err(|e| TrixError::from_db_error(e, dialect, None, ErrorPhase::Connect))?;
        let session = db
            .session_authenticated(lease, config)
            .map_err(|e| TrixError::from_db_error(e, dialect, None, ErrorPhase::Connect))?;
        Ok(TrixSession::from_session(session))
    }

    pub fn ensure_bootstrap_admin(&self, user: String, password: String) -> Result<(), TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        db.ensure_bootstrap_admin(&user, &password)
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Connect))
    }

    pub fn memory_template(&self) -> Result<TrixTemplate, TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        let template = db
            .memory_template()
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Execute))?;
        Ok(TrixTemplate {
            inner: RwLock::new(Some(template)),
        })
    }

    pub fn sync(&self) -> Result<(), TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?;
        db.sync()
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Commit))
    }

    pub fn active_sessions(&self) -> u64 {
        self.inner
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(|db| db.active_sessions() as u64))
            .unwrap_or(0)
    }

    pub fn is_shutdown(&self) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Database::is_shutdown))
            .unwrap_or(true)
    }

    pub fn close_checked(&self) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let taken = guard.take();
        #[cfg(feature = "listeners")]
        let stopped = self.stop_listeners();
        let closed = if let Some(db) = taken {
            db.close()
                .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Commit))
        } else {
            Ok(())
        };
        #[cfg(feature = "listeners")]
        stopped?;
        drop(guard);
        closed
    }

    pub fn shutdown(&self) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let taken = guard.take();
        #[cfg(feature = "listeners")]
        let stopped = self.stop_listeners();
        let closed = if let Some(db) = taken {
            db.shutdown()
                .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Commit))
        } else {
            Ok(())
        };
        #[cfg(feature = "listeners")]
        stopped?;
        drop(guard);
        closed
    }
}

/// Frozen committed cut of an in-memory database that forks independent child databases.
#[export]
pub struct TrixTemplate {
    inner: RwLock<Option<MemoryTemplate>>,
}

#[export]
impl TrixTemplate {
    pub fn fork(&self) -> Result<TrixDatabase, TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("template lock poisoned"))?;
        let tpl = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("template"))?;
        let child = tpl
            .fork()
            .map_err(|e| TrixError::from_db_error(e, Dialect::Oracle, None, ErrorPhase::Connect))?;
        Ok(TrixDatabase::from_database(child))
    }

    pub fn release(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.take();
        }
    }
}

/// Detached cancellation token bound to one specific execution.
///
/// Unlike [`TrixCancelHandle`], which targets whatever statement is currently
/// installed on a session, this token cancels only the operation it was passed
/// to. An idle or stale statement therefore can never cancel another
/// statement's work.
#[export]
pub struct TrixCancelToken {
    cancel: Cancel,
    signal: CancelSignal,
}

#[export]
impl TrixCancelToken {
    pub fn cancel(&self) {
        self.signal.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// Create a fresh per-execution cancellation token.
#[export]
pub fn new_cancel_token() -> TrixCancelToken {
    let (cancel, signal) = Cancel::new();
    TrixCancelToken { cancel, signal }
}

/// Lock-free cancellation handle for an in-flight statement on a session.
#[export]
pub struct TrixCancelHandle {
    handle: CancelHandle,
}

#[export]
impl TrixCancelHandle {
    pub fn cancel(&self) {
        self.handle.cancel();
    }

    pub fn generation(&self) -> u64 {
        self.handle.generation()
    }
}

/// Compiled prepared statement handle.
#[export]
pub struct TrixPrepared {
    inner: RwLock<Option<Prepared>>,
    description: StatementDescription,
}

#[export]
impl TrixPrepared {
    pub fn describe(&self) -> Result<StatementDescription, TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("prepared lock poisoned"))?;
        if guard.is_none() {
            return Err(TrixError::handle_closed("prepared statement"));
        }
        Ok(self.description.clone())
    }

    pub fn retained_bytes(&self) -> Result<u64, TrixError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("prepared lock poisoned"))?;
        let stmt = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("prepared statement"))?;
        Ok(stmt.retained_bytes() as u64)
    }

    pub fn release(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.take();
        }
    }
}

/// Streaming bounded-fetch query cursor.
#[export]
pub struct TrixCursor {
    inner: Mutex<Option<QueryCursor>>,
    columns: Vec<ColumnDescriptor>,
    dialect: Dialect,
}

impl TrixCursor {
    fn from_cursor(cursor: QueryCursor, dialect: Dialect) -> Self {
        let columns = cursor
            .columns()
            .iter()
            .map(ColumnDescriptor::from)
            .collect();
        Self {
            inner: Mutex::new(Some(cursor)),
            columns,
            dialect,
        }
    }
}

#[export]
impl TrixCursor {
    pub fn columns(&self) -> Vec<ColumnDescriptor> {
        self.columns.clone()
    }

    /// Fetch an owned packed batch. `inline_bytes` enables row-scoped LOB
    /// handles for large strings and bytes; None returns values inline.
    pub fn fetch_packed(
        &self,
        max_rows: u32,
        max_bytes: u64,
        inline_bytes: Option<u32>,
    ) -> Result<Vec<u8>, TrixError> {
        let rows = NonZeroUsize::new(max_rows as usize)
            .ok_or_else(|| TrixError::invalid_argument("zero row limit"))?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("cursor lock poisoned"))?;
        let cursor = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("cursor"))?;
        let limits = FetchLimits::new(rows, max_bytes as usize);
        if let Some(inline) = inline_bytes {
            let batch = cursor
                .fetch_with_lobs(limits, inline as usize)
                .map_err(|e| TrixError::from_db_error(e, self.dialect, None, ErrorPhase::Fetch))?;
            let width = batch.rows.first().map_or(0, Vec::len);
            let mut packed =
                packed::PackedBatch::new(batch.rows.len(), width, batch.bytes, batch.eof)?;
            for row in &batch.rows {
                if row.len() != width {
                    return Err(TrixError::internal("inconsistent packed row width"));
                }
                for cell in row {
                    match cell {
                        trixdb::CursorCell::Inline(value) => packed.value(value)?,
                        trixdb::CursorCell::Lob { id, length, text } => {
                            packed.lob(*id, *length, *text)?
                        }
                    }
                }
            }
            packed.finish()
        } else {
            let batch = cursor
                .fetch_bounded(limits)
                .map_err(|e| TrixError::from_db_error(e, self.dialect, None, ErrorPhase::Fetch))?;
            let width = batch.rows.first().map_or(0, |row| row.values.len());
            let mut packed =
                packed::PackedBatch::new(batch.rows.len(), width, batch.bytes, batch.eof)?;
            for row in &batch.rows {
                if row.values.len() != width {
                    return Err(TrixError::internal("inconsistent packed row width"));
                }
                for value in &row.values {
                    packed.value(value)?;
                }
            }
            packed.finish()
        }
    }

    pub fn read_lob(&self, id: u64, offset: u64, max_bytes: u32) -> Result<Vec<u8>, TrixError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("cursor lock poisoned"))?;
        guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("cursor"))?
            .read_lob(id, offset, max_bytes.min(1024 * 1024) as usize)
            .map(<[u8]>::to_vec)
            .map_err(|e| TrixError::from_db_error(e, self.dialect, None, ErrorPhase::Fetch))
    }

    pub fn release_lob(&self, id: u64) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("cursor lock poisoned"))?;
        guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("cursor"))?
            .release_lob(id);
        Ok(())
    }

    pub fn fetch(&self, max_rows: u32, max_bytes: u64) -> Result<RowBatch, TrixError> {
        let Some(non_zero_rows) = NonZeroUsize::new(max_rows as usize) else {
            return Err(TrixError::invalid_argument(
                "max_rows must be greater than zero",
            ));
        };
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("cursor lock poisoned"))?;
        let cursor = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("cursor"))?;
        let limits = FetchLimits::new(non_zero_rows, max_bytes as usize);
        let batch = cursor
            .fetch_bounded(limits)
            .map_err(|e| TrixError::from_db_error(e, self.dialect, None, ErrorPhase::Fetch))?;
        Ok(RowBatch {
            rows: batch.rows.into_iter().map(FfiRow::from).collect(),
            bytes: batch.bytes as u64,
            eof: batch.eof,
        })
    }

    pub fn close_checked(&self) -> Result<(), TrixError> {
        let taken = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| TrixError::internal("cursor lock poisoned"))?;
            guard.take()
        };
        if let Some(cursor) = taken {
            cursor
                .close()
                .map_err(|e| TrixError::from_db_error(e, self.dialect, None, ErrorPhase::Fetch))?;
        }
        Ok(())
    }
}

/// Result of executing a statement (rows cursor, mutation counts, or command completion).
#[export]
pub struct TrixExecution {
    kind: OutcomeKind,
    mutation: Option<MutationOutcome>,
    cursor: Mutex<Option<TrixCursor>>,
    status: SessionStatus,
}

#[export]
impl TrixExecution {
    pub fn summary(&self) -> ExecutionSummary {
        ExecutionSummary {
            kind: self.kind,
            mutation: self.mutation.clone(),
            in_transaction: self.status.in_transaction,
            autocommit: self.status.autocommit,
            warning_count: self.status.warning_count,
        }
    }

    pub fn take_cursor(&self) -> Result<Option<TrixCursor>, TrixError> {
        let mut guard = self
            .cursor
            .lock()
            .map_err(|_| TrixError::internal("execution cursor lock poisoned"))?;
        Ok(guard.take())
    }

    pub fn close_checked(&self) -> Result<(), TrixError> {
        let taken = {
            let mut guard = self
                .cursor
                .lock()
                .map_err(|_| TrixError::internal("execution cursor lock poisoned"))?;
            guard.take()
        };
        if let Some(cursor) = taken {
            cursor.close_checked()?;
        }
        Ok(())
    }
}

/// Exclusive database session (one physical JDBC connection).
#[export]
pub struct TrixSession {
    inner: Mutex<Option<Session>>,
    cancel_handle: CancelHandle,
}

impl TrixSession {
    fn from_session(session: Session) -> Self {
        let cancel_handle = session.cancellation();
        Self {
            inner: Mutex::new(Some(session)),
            cancel_handle,
        }
    }

    fn convert_params(
        params: Vec<FfiParam>,
        dialect: Dialect,
    ) -> Result<Vec<BoundParam>, TrixError> {
        params
            .into_iter()
            .map(|p| p.into_bound_param(dialect))
            .collect()
    }

    fn build_execution(
        execution: trixdb::Execution,
        keys: InsertedKeys,
        dialect: Dialect,
    ) -> Result<TrixExecution, TrixError> {
        let status = execution.status;
        match execution.outcome {
            Outcome::Rows(cursor) => Ok(TrixExecution {
                kind: OutcomeKind::Rows,
                mutation: None,
                cursor: Mutex::new(Some(TrixCursor::from_cursor(cursor, dialect))),
                status,
            }),
            Outcome::Mutation(m) => Ok(TrixExecution {
                kind: OutcomeKind::Mutation,
                mutation: Some(MutationOutcome::new(&m, keys)),
                cursor: Mutex::new(None),
                status,
            }),
            Outcome::Command => Ok(TrixExecution {
                kind: OutcomeKind::Command,
                mutation: None,
                cursor: Mutex::new(None),
                status,
            }),
            Outcome::Call(mut call) if call.results.len() == 1 => Ok(TrixExecution {
                kind: OutcomeKind::Rows,
                mutation: None,
                cursor: Mutex::new(
                    call.results
                        .pop()
                        .map(|cursor| TrixCursor::from_cursor(cursor, dialect)),
                ),
                status,
            }),
            // Dropping result sets would report a complete answer that is not.
            Outcome::Call(call) if !call.results.is_empty() => Err(TrixError::from_db_error(
                trixdb::DbError::Unsupported(format!(
                    "the procedure ran and returned {} result sets; this binding delivers one",
                    call.results.len()
                )),
                dialect,
                None,
                ErrorPhase::Execute,
            )),
            Outcome::Plsql(_) | Outcome::Call(_) => Ok(TrixExecution {
                kind: OutcomeKind::Command,
                mutation: None,
                cursor: Mutex::new(None),
                status,
            }),
        }
    }
}

#[export]
impl TrixSession {
    /// Cancel any in-flight statement without waiting behind the session lock.
    pub fn cancel(&self) {
        self.cancel_handle.cancel();
    }

    /// Return a detached cancellation handle usable from another thread.
    pub fn cancel_handle(&self) -> TrixCancelHandle {
        TrixCancelHandle {
            handle: self.cancel_handle.clone(),
        }
    }

    pub fn prepare(&self, sql: String) -> Result<TrixPrepared, TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        let stmt = session.prepare(&sql).map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Prepare)
        })?;
        let description = StatementDescription::from(stmt.describe());
        Ok(TrixPrepared {
            inner: RwLock::new(Some(stmt)),
            description,
        })
    }

    fn execute_with_cancel_impl(
        &self,
        cancel: &Cancel,
        sql: String,
        params: Vec<FfiParam>,
        keys: KeyRequest,
    ) -> Result<TrixExecution, TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        let bound = Self::convert_params(params, dialect)?;
        let (execution, receipts) = session.with_receipts(keys.into_columns(), |s| {
            s.run_cancellable(cancel, |s| {
                s.execute_statement_ref(StatementRef::Sql(&sql), &bound)
            })
        });
        let execution = execution.map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
        })?;
        Self::build_execution(execution, receipts.keys, dialect)
    }

    pub fn execute(&self, sql: String, params: Vec<FfiParam>) -> Result<TrixExecution, TrixError> {
        self.execute_with_cancel_impl(&Cancel::never(), sql, params, KeyRequest::None)
    }

    pub fn execute_with_cancel(
        &self,
        token: &TrixCancelToken,
        sql: String,
        params: Vec<FfiParam>,
        keys: KeyRequest,
    ) -> Result<TrixExecution, TrixError> {
        self.execute_with_cancel_impl(&token.cancel, sql, params, keys)
    }

    fn query_with_cancel_impl(
        &self,
        cancel: &Cancel,
        sql: String,
        params: Vec<FfiParam>,
    ) -> Result<TrixCursor, TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        let bound = Self::convert_params(params, dialect)?;
        let cursor = session
            .run_cancellable(cancel, |s| {
                s.query_statement_ref(StatementRef::Sql(&sql), &bound)
            })
            .map_err(|e| {
                let ctx = session.last_fault_context();
                TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
            })?;
        Ok(TrixCursor::from_cursor(cursor, dialect))
    }

    pub fn query(&self, sql: String, params: Vec<FfiParam>) -> Result<TrixCursor, TrixError> {
        self.query_with_cancel_impl(&Cancel::never(), sql, params)
    }

    pub fn query_with_cancel(
        &self,
        token: &TrixCancelToken,
        sql: String,
        params: Vec<FfiParam>,
    ) -> Result<TrixCursor, TrixError> {
        self.query_with_cancel_impl(&token.cancel, sql, params)
    }

    fn execute_prepared_with_cancel_impl(
        &self,
        cancel: &Cancel,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
        keys: KeyRequest,
    ) -> Result<TrixExecution, TrixError> {
        let stmt_guard = stmt
            .inner
            .read()
            .map_err(|_| TrixError::internal("prepared lock poisoned"))?;
        let prepared = stmt_guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("prepared statement"))?;

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        let bound = Self::convert_params(params, dialect)?;
        let (execution, receipts) = session.with_receipts(keys.into_columns(), |s| {
            s.run_cancellable(cancel, |s| s.execute_prepared_bound(prepared, &bound))
        });
        let execution = execution.map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
        })?;
        Self::build_execution(execution, receipts.keys, dialect)
    }

    pub fn execute_prepared(
        &self,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
    ) -> Result<TrixExecution, TrixError> {
        self.execute_prepared_with_cancel_impl(&Cancel::never(), stmt, params, KeyRequest::None)
    }

    pub fn execute_prepared_with_cancel(
        &self,
        token: &TrixCancelToken,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
        keys: KeyRequest,
    ) -> Result<TrixExecution, TrixError> {
        self.execute_prepared_with_cancel_impl(&token.cancel, stmt, params, keys)
    }

    fn query_prepared_with_cancel_impl(
        &self,
        cancel: &Cancel,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
    ) -> Result<TrixCursor, TrixError> {
        let stmt_guard = stmt
            .inner
            .read()
            .map_err(|_| TrixError::internal("prepared lock poisoned"))?;
        let prepared = stmt_guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("prepared statement"))?;

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        let bound = Self::convert_params(params, dialect)?;
        let cursor = session
            .run_cancellable(cancel, |s| s.query_prepared_bound(prepared, &bound))
            .map_err(|e| {
                let ctx = session.last_fault_context();
                TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
            })?;
        Ok(TrixCursor::from_cursor(cursor, dialect))
    }

    pub fn query_prepared(
        &self,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
    ) -> Result<TrixCursor, TrixError> {
        self.query_prepared_with_cancel_impl(&Cancel::never(), stmt, params)
    }

    pub fn query_prepared_with_cancel(
        &self,
        token: &TrixCancelToken,
        stmt: &TrixPrepared,
        params: Vec<FfiParam>,
    ) -> Result<TrixCursor, TrixError> {
        self.query_prepared_with_cancel_impl(&token.cancel, stmt, params)
    }

    fn execute_batch_prepared_with_cancel_impl(
        &self,
        cancel: &Cancel,
        stmt: &TrixPrepared,
        rows: Vec<ParamRow>,
        atomic: bool,
        chunk_size: u32,
        keys: KeyRequest,
    ) -> Result<BatchOutcome, TrixError> {
        let stmt_guard = stmt
            .inner
            .read()
            .map_err(|_| TrixError::internal("prepared lock poisoned"))?;
        let prepared = stmt_guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("prepared statement"))?;

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;

        let mut converted = Vec::with_capacity(rows.len());
        for (index, row) in rows.into_iter().enumerate() {
            converted.push(Ok(Self::convert_params(row.params, dialect).map_err(
                |mut e| {
                    e.batch_row = Some(index as u64);
                    e.batch_committed = Some(0);
                    e
                },
            )?));
        }
        let mode = if atomic {
            BatchMode::atomic()
        } else {
            BatchMode::ChunkCommit {
                max_rows: NonZeroUsize::new(chunk_size.max(1) as usize).unwrap(),
            }
        };
        let (result, receipts) = session.with_receipts(keys.into_columns(), |s| {
            s.run_cancellable(cancel, |s| {
                s.execute_many_bound_stream(prepared, converted, mode)
            })
        });
        match result {
            Ok(result) => Ok(BatchOutcome {
                affected: result.affected,
                keys: KeyRows::from(receipts.keys),
                counts: receipts.counts,
            }),
            Err(failure) => {
                let mut err = TrixError::from_batch_failure(
                    failure,
                    dialect,
                    Some(session.last_fault_context()),
                );
                err.batch_counts = receipts.counts;
                Err(err)
            }
        }
    }

    pub fn execute_batch_prepared(
        &self,
        stmt: &TrixPrepared,
        rows: Vec<ParamRow>,
        atomic: bool,
        chunk_size: u32,
    ) -> Result<BatchOutcome, TrixError> {
        let never = Cancel::never();
        self.execute_batch_prepared_with_cancel_impl(
            &never,
            stmt,
            rows,
            atomic,
            chunk_size,
            KeyRequest::None,
        )
    }

    pub fn execute_batch_prepared_with_cancel(
        &self,
        token: &TrixCancelToken,
        stmt: &TrixPrepared,
        rows: Vec<ParamRow>,
        atomic: bool,
        chunk_size: u32,
        keys: KeyRequest,
    ) -> Result<BatchOutcome, TrixError> {
        self.execute_batch_prepared_with_cancel_impl(
            &token.cancel,
            stmt,
            rows,
            atomic,
            chunk_size,
            keys,
        )
    }

    pub fn commit(&self) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.commit().map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Commit)
        })
    }

    pub fn rollback(&self) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.rollback().map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Rollback)
        })
    }

    pub fn savepoint(&self, name: String) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.savepoint(&name).map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
        })
    }

    pub fn rollback_to_savepoint(&self, name: String) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.rollback_to_savepoint(&name).map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Rollback)
        })
    }

    pub fn release_savepoint(&self, name: String) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.release_savepoint(&name).map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
        })
    }

    pub fn autocommit(&self) -> Result<bool, TrixError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        Ok(session.autocommit())
    }

    pub fn set_autocommit(&self, enabled: bool) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        session.set_autocommit(enabled);
        Ok(())
    }

    pub fn set_read_only(&self, read_only: bool) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        session.set_read_only(read_only);
        Ok(())
    }

    pub fn in_transaction(&self) -> Result<bool, TrixError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        Ok(session.in_transaction())
    }

    pub fn state(&self) -> Result<SessionStateSnapshot, TrixError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let cfg = session.config();
        Ok(SessionStateSnapshot {
            dialect: SqlDialect::from(cfg.dialect),
            user: session.user().to_string(),
            schema: session.current_schema().to_string(),
            schema_selected: cfg.schema_selected,
            autocommit: session.autocommit(),
            in_transaction: session.in_transaction(),
            txn_state: TxnStateKind::from(session.transaction_state()),
            warning_count: u32::try_from(cfg.diagnostics.total()).unwrap_or(u32::MAX),
            last_insert_id: cfg.last_insert_id,
            row_count: cfg.row_count,
        })
    }

    pub fn reset(&self) -> Result<(), TrixError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| TrixError::internal("session lock poisoned"))?;
        let session = guard
            .as_mut()
            .ok_or_else(|| TrixError::handle_closed("session"))?;
        let dialect = session.config().dialect;
        session.reset().map_err(|e| {
            let ctx = session.last_fault_context();
            TrixError::from_db_error(e, dialect, Some(ctx), ErrorPhase::Execute)
        })
    }

    pub fn release(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(dialect: SqlDialect) -> SessionOptions {
        SessionOptions {
            dialect,
            schema: None,
            user: None,
            autocommit: Some(false),
            read_only: false,
            empty_string_as_null: None,
            operator_budget_bytes: None,
            strict_vendor: false,
        }
    }

    #[test]
    fn b1_bridge_vertical_slice_both_profiles_and_file_reopen() {
        for (dialect, ddl, ins, sel) in [
            (
                SqlDialect::Oracle,
                "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(64))",
                "INSERT INTO people (id, name) VALUES (:1, :2)",
                "SELECT id, name FROM people WHERE id = :1",
            ),
            (
                SqlDialect::MySql,
                "CREATE TABLE people (id BIGINT PRIMARY KEY, name VARCHAR(64))",
                "INSERT INTO people (id, name) VALUES (?, ?)",
                "SELECT id, name FROM people WHERE id = ?",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("store").to_string_lossy().into_owned();

            {
                let db = TrixDatabase::open(db_path.clone()).unwrap();
                let s = db.connect(opts(dialect)).unwrap();
                s.execute(ddl.to_string(), vec![]).unwrap();

                let insert_stmt = s.prepare(ins.to_string()).unwrap();
                let select_stmt = s.prepare(sel.to_string()).unwrap();

                // Insert row 1 with non-null name and row 2 with typed NULL
                let r1 = s
                    .execute_prepared(
                        &insert_stmt,
                        vec![
                            FfiParam {
                                value: FfiValue::Int64 { value: 1 },
                                null_type: None,
                            },
                            FfiParam {
                                value: FfiValue::Varchar {
                                    value: "Alice".to_string(),
                                },
                                null_type: None,
                            },
                        ],
                    )
                    .unwrap();
                let summary = r1.summary();
                assert_eq!(summary.kind, OutcomeKind::Mutation);
                assert_eq!(summary.mutation.unwrap().affected, 1);

                s.execute_prepared(
                    &insert_stmt,
                    vec![
                        FfiParam {
                            value: FfiValue::Int64 { value: 2 },
                            null_type: None,
                        },
                        FfiParam {
                            value: FfiValue::Null,
                            null_type: Some(SqlTypeTag::Varchar),
                        },
                    ],
                )
                .unwrap();

                // Commit rows 1 and 2
                s.commit().unwrap();

                // Insert row 3 then roll back
                s.execute_prepared(
                    &insert_stmt,
                    vec![
                        FfiParam {
                            value: FfiValue::Int64 { value: 3 },
                            null_type: None,
                        },
                        FfiParam {
                            value: FfiValue::Varchar {
                                value: "Transient".to_string(),
                            },
                            null_type: None,
                        },
                    ],
                )
                .unwrap();
                s.rollback().unwrap();

                // Bind two different keys on one prepared handle
                let c1 = s
                    .query_prepared(
                        &select_stmt,
                        vec![FfiParam {
                            value: FfiValue::Int64 { value: 1 },
                            null_type: None,
                        }],
                    )
                    .unwrap();
                let b1 = c1.fetch(16, 65536).unwrap();
                assert_eq!(b1.rows.len(), 1);
                assert_eq!(
                    b1.rows[0].values[1],
                    FfiValue::Varchar {
                        value: "Alice".to_string()
                    }
                );
                c1.close_checked().unwrap();

                let c2 = s
                    .query_prepared(
                        &select_stmt,
                        vec![FfiParam {
                            value: FfiValue::Int64 { value: 2 },
                            null_type: None,
                        }],
                    )
                    .unwrap();
                let b2 = c2.fetch(16, 65536).unwrap();
                assert_eq!(b2.rows.len(), 1);
                assert_eq!(b2.rows[0].values[1], FfiValue::Null);
                c2.close_checked().unwrap();

                // Observe a structured error (duplicate PK)
                let err = s
                    .execute_prepared(
                        &insert_stmt,
                        vec![
                            FfiParam {
                                value: FfiValue::Int64 { value: 1 },
                                null_type: None,
                            },
                            FfiParam {
                                value: FfiValue::Varchar {
                                    value: "Dup".to_string(),
                                },
                                null_type: None,
                            },
                        ],
                    )
                    .err()
                    .expect("duplicate PK must fail");
                assert_eq!(err.code, ErrorCode::UniqueViolation);
                assert_eq!(err.sql_state, "23000");

                insert_stmt.release();
                select_stmt.release();
                s.release();
                db.close_checked().unwrap();
            }

            // Reopen file database and verify committed rows survived and rolled-back row did not
            {
                let db = TrixDatabase::open(db_path).unwrap();
                let s = db.connect(opts(dialect)).unwrap();
                let c = s
                    .query(
                        "SELECT id, name FROM people ORDER BY id".to_string(),
                        vec![],
                    )
                    .unwrap();
                let batch = c.fetch(16, 65536).unwrap();
                assert_eq!(batch.rows.len(), 2);
                assert_eq!(batch.rows[0].values[0], FfiValue::Int64 { value: 1 });
                assert_eq!(batch.rows[1].values[0], FfiValue::Int64 { value: 2 });
                assert_eq!(batch.rows[1].values[1], FfiValue::Null);
                c.close_checked().unwrap();
                s.release();
                db.close_checked().unwrap();
            }
        }
    }
}
