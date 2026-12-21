//! Embedded facade API for TrixDB.
//!
//! The facade is intentionally thin: all durable state and execution logic live
//! in [`trixdb_sql::Engine`], while this crate provides the ergonomic embedding
//! surface and re-exports the public types applications need.
//!
//! The embedded surface end to end — text execution with typed outcomes,
//! explicit prepare with changing bind sets, lazy cursors, bounded
//! collection, rollback, early close and a template child outliving its
//! parent:
//!
//! ```rust
//! use trixdb::{Database, DbError, Outcome, Value};
//!
//! # fn main() -> Result<(), DbError> {
//! let db = Database::in_memory()?;
//! let mut s = db.session()?;
//! s.execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])?;
//!
//! // One prepared handle, changing bind sets, mutation counts per execution.
//! let insert = s.prepare("INSERT INTO items VALUES (:1, :2)")?;
//! for (id, v) in [(1i64, 10i64), (2, 20), (3, 30)] {
//!     let execution = s
//!         .execute_prepared(&insert, &[Value::Int64(id), Value::Int64(v)])?;
//!     let Outcome::Mutation(mutation) = execution.outcome else {
//!         panic!("inserts are mutations")
//!     };
//!     assert_eq!(mutation.affected, 1);
//! }
//!
//! // DML pends until commit: rolling back here undoes all three inserts
//! // (the CREATE TABLE implicit-committed itself, Oracle-style).
//! s.rollback()?;
//! let empty = s.query("SELECT id FROM items", &[])?;
//! assert_eq!(empty.into_rows()?.len(), 0, "rollback undid the inserts");
//!
//! // Reinsert and commit; lazy cursor streams rows on demand.
//! for (id, v) in [(1i64, 10i64), (2, 20)] {
//!     s.execute_prepared(&insert, &[Value::Int64(id), Value::Int64(v)])?;
//! }
//! s.commit()?;
//! let mut cursor = s.query("SELECT id FROM items ORDER BY id", &[])?;
//! assert_eq!(cursor.fetch(1, 4096)?.len(), 1);
//! cursor.close()?; // early close: remaining rows are never produced
//!
//! // A frozen template forks independent children that outlive the parent.
//! let template = db.memory_template()?;
//! drop(db);
//! let child = template.fork()?;
//! let mut check = child.session()?;
//! let rows = check.query("SELECT COUNT(*) FROM items", &[])?;
//! assert_eq!(rows.into_rows()?[0].values[0], Value::Int64(2));
//! # Ok(())
//! # }
//! ```
//!
//! # Borrowing rules the types enforce (G18.B)
//!
//! A transaction guard owns the session until it settles:
//!
//! ```compile_fail,E0499
//! let db = trixdb::Database::in_memory().unwrap();
//! let mut session = db.session().unwrap();
//! let tx = trixdb::TransactionGuard::begin(&mut session).unwrap();
//! let other = &mut session;
//! other.commit().unwrap();
//! tx.commit().unwrap();
//! ```
//!
//! A settled guard is consumed:
//!
//! ```compile_fail,E0382
//! let db = trixdb::Database::in_memory().unwrap();
//! let mut session = db.session().unwrap();
//! let tx = trixdb::TransactionGuard::begin(&mut session).unwrap();
//! tx.commit().unwrap();
//! tx.rollback().unwrap();
//! ```
//!
//! A guard does not dereference to the raw session:
//!
//! ```compile_fail,E0599
//! let db = trixdb::Database::in_memory().unwrap();
//! let mut session = db.session().unwrap();
//! let mut tx = trixdb::TransactionGuard::begin(&mut session).unwrap();
//! tx.set_autocommit(true);
//! ```
//!
//! One connection has one transaction authority, so a session cannot be cloned:
//!
//! ```compile_fail,E0599
//! let db = trixdb::Database::in_memory().unwrap();
//! let session = db.session().unwrap();
//! let second = session.clone();
//! ```
//!
//! A lent row cannot outlive the next advance:
//!
//! ```compile_fail,E0499
//! let db = trixdb::Database::in_memory().unwrap();
//! let mut session = db.session().unwrap();
//! let cursor = session.query("SELECT 1 FROM DUAL", &[]).unwrap();
//! let mut lending = trixdb::LendingCursor::new(cursor);
//! let first = lending.next_ref().unwrap();
//! let second = lending.next_ref().unwrap();
//! drop((first, second));
//! ```

pub mod typed;

#[cfg(feature = "redb")]
use std::path::Path;

/// Approved semantic error and diagnostic exports (G09, G18).
/// Internal dialect renderer modules are NOT re-exported on the public facade.
pub use trixdb_core::Uuid;
pub use trixdb_core::{
    ColumnMeta, DataType, DbError, Decimal, DefinitionFrame, Diagnostic, Dialect, Domain, Fault,
    FaultContext, OwnedBind, Phase, Retry, Row, Value, Vendor,
};
pub use trixdb_engine::engine::{ObjectUsage, StorageUsage};
#[cfg(feature = "mysql")]
pub use trixdb_server_mysql::{MysqlHandle, MysqlOptions};
#[cfg(any(feature = "tns", feature = "tns-smol"))]
pub use trixdb_server_tns::{AsyncRuntime, TnsError, TnsHandle, TnsOptions};
#[cfg(feature = "tns-smol")]
pub use trixdb_server_tns::{SmolRuntime, SmolTcpListener};
#[cfg(feature = "tns")]
pub use trixdb_server_tns::{TokioRuntime, TokioTcpListener};
pub use trixdb_sql::Durability;
#[cfg(feature = "redb")]
pub use trixdb_sql::LayoutMigrationReport;
#[cfg(any(feature = "tns", feature = "tns-smol", feature = "mysql"))]
pub use trixdb_sql::ListenerAuth;

pub use trixdb_sql::{ChunkedBatch, CursorCell};

/// Render a condition with the same dialect rules and source context as the listeners.
pub fn render_diagnostic(dialect: Dialect, fault: &Fault) -> Diagnostic {
    match dialect {
        Dialect::MySql => trixdb_sql::mysql::render(fault, &Default::default()),
        Dialect::Oracle => trixdb_sql::oracle::render(fault, &Default::default()),
    }
}
pub use trixdb_sql::{
    AuthenticatedIdentity, BatchFailure, BatchMode, BindKind, BindLabel, BindLayout, BoundParam,
    Cancel, CancelHandle, CancelSignal, CatalogHeader, CatalogInspection,
    DEFAULT_PERSISTENT_LAYOUT, Description, EngineOptions, Execution, FetchLimits, FetchedBatch,
    InsertedKeys, KeyColumns, LanguageState, MutationResult, Outcome, OwnedRowIter, ParameterMeta,
    Prepared, PrincipalLease, QueryCursor, Receipts, ResultColumn, ScopeId, Session, SessionConfig,
    SessionStatus, SpillPolicy, StatementKind, StatementRef, StorageLayout, SweepReport, TxnState,
    validate_bound_params, value_cost,
};
pub use typed::{
    BindParams, FromCell, LendingCursor, OwnedRow, Param, RowRef, ToParam, TypedBind, ValueRef,
    execute_returning, query_one, query_optional, query_optional_scalar, query_scalar,
};

use trixdb_sql::Engine;

// Intended thread-safety bounds of the public handles (G18.B). A session and
// its cursors move between threads but are used by one operation at a time.
const _: () = {
    const fn shareable<T: Send + Sync>() {}
    const fn movable<T: Send>() {}
    shareable::<Database>();
    shareable::<MemoryTemplate>();
    shareable::<Prepared>();
    shareable::<CancelHandle>();
    movable::<Session>();
    movable::<QueryCursor>();
};

/// A database instance embedded in the current process.
///
/// Cloning is cheap: every clone shares the same underlying engine, storage,
/// transaction coordinator, and catalog. Network listeners created through the
/// server crate share that same engine rather than opening another database.
///
/// Storage lifetime: live sessions hold the engine, so dropping the last
/// `Database` handle does not invalidate them. The backend closes and the
/// maintenance janitor stops when the last handle and session are gone. A
/// streaming [`QueryCursor`] owns its snapshot and stays readable after later
/// statements, commits and rollbacks on its session; it also holds the engine,
/// so it stays readable after its session and every handle are dropped. Dropping an uncommitted
/// session discards its transaction. No drop path commits or syncs; call
/// [`Database::sync`] or [`Database::close`] when a relaxed durability mode
/// must be flushed and its error observed.
///
/// A [`Session`] is exclusively borrowed by every operation and owns the one
/// transaction of its connection. [`Session::cancellation`] returns the handle
/// that cancels the statement in flight, and [`Session::transaction_status`]
/// reports the typed transaction state.
#[derive(Clone)]
pub struct Database {
    engine: Engine,
}

/// Frozen committed image of an in-memory database, used as a test fixture
/// template.
///
/// The template is opaque, cheaply cloneable and `Send + Sync`. It shares no
/// runtime, engine, worker thread, session, lock, statement cache or open
/// transaction with databases forked from it. [`MemoryTemplate::fork`] opens
/// an independent in-memory child whose initial committed state is exactly
/// the captured instant; children cannot observe later parent or sibling
/// writes, and their own writes never propagate anywhere else.
///
/// The capture covers only committed physical data at one instant. A commit
/// concurrent with capture appears wholly before or wholly after the cut;
/// uncommitted transaction state is never part of the image. Persistent
/// file-backed databases are rejected with [`DbError::Unsupported`].
#[derive(Clone)]
pub struct MemoryTemplate {
    image: trixdb_sql::MemoryImage,
    /// Immutable committed catalog cut captured atomically with the storage
    /// image (M2.3). Children initialize their own publication cell from
    /// this shared immutable state instead of re-decoding every catalog
    /// entry from storage — fork cost stays flat in table count.
    catalog_state: std::sync::Arc<trixdb_sql::CatalogState>,
}

impl MemoryTemplate {
    /// Open an independent in-memory child database with deterministic
    /// maintenance defaults (background retention janitor disabled).
    pub fn fork(&self) -> Result<Database, DbError> {
        self.fork_with_options(EngineOptions {
            retention_janitor_interval: None,
            ..Default::default()
        })
    }

    /// Open an independent in-memory child database with explicit engine
    /// maintenance options.
    pub fn fork_with_options(&self, options: EngineOptions) -> Result<Database, DbError> {
        Ok(Database {
            engine: trixdb_sql::Engine::from_template_child(
                self.image.open_storage()?,
                options,
                self.catalog_state.clone(),
            )?,
        })
    }
}

/// Fallible builder for configuring [`Database`] options (G18.A).
///
/// Defaults are validated: immediate persistence durability, a nonzero unique
/// build workspace budget, the engine's 60-second retention janitor, and no
/// listener of any kind (listeners are only ever started by an explicit
/// `serve_*` call). Every terminal operation returns a `Result` so invalid
/// options fail before opening storage or spawning maintenance.
#[derive(Debug, Clone, Default)]
pub struct DatabaseBuilder {
    options: EngineOptions,
}

impl DatabaseBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Persistence durability for file-backed databases. Defaults to
    /// [`Durability::Immediate`]. In-memory databases reject a relaxed mode.
    pub fn durability(mut self, durability: Durability) -> Self {
        self.options.redb_durability = durability;
        self
    }

    /// Select the persistent storage layout explicitly. New stores are
    /// created in `layout`; an existing store must record exactly the same
    /// layout or the open is refused without modifying it. Without this call,
    /// existing stores open in their persisted layout (including legacy
    /// file-per-partition databases) and new stores use the default
    /// single-file layout.
    pub fn layout(mut self, layout: StorageLayout) -> Self {
        self.options.storage_layout = Some(layout);
        self
    }

    /// Maximum unique-index build guard workspace in bytes; must be nonzero.
    pub fn unique_build_budget(mut self, bytes: usize) -> Self {
        self.options.unique_build_budget = bytes;
        self
    }

    /// Explicit background maintenance interval. `None` disables the
    /// automatic retention janitor; `run_retention_now` remains available.
    pub fn retention_janitor_interval(mut self, interval: Option<std::time::Duration>) -> Self {
        self.options.retention_janitor_interval = interval;
        self
    }

    fn validate(&self) -> Result<(), DbError> {
        if self.options.unique_build_budget == 0 {
            return Err(DbError::TypeMismatch(
                "unique_build_budget must be nonzero".into(),
            ));
        }
        if self
            .options
            .retention_janitor_interval
            .is_some_and(|interval| interval.is_zero())
        {
            return Err(DbError::TypeMismatch(
                "retention_janitor_interval must be nonzero when enabled".into(),
            ));
        }
        Ok(())
    }

    fn validate_in_memory(&self) -> Result<(), DbError> {
        self.validate()?;
        if self.options.redb_durability != Durability::Immediate {
            return Err(DbError::Unsupported(
                "in-memory databases have no relaxed persistence durability mode".into(),
            ));
        }
        Ok(())
    }

    pub fn in_memory(self) -> Result<Database, DbError> {
        self.validate_in_memory()?;
        Database::in_memory_with_options_validated(self.options)
    }

    #[cfg(feature = "redb")]
    pub fn open(self, path: impl AsRef<Path>) -> Result<Database, DbError> {
        self.validate()?;
        Database::open_with_options_validated(path.as_ref(), self.options)
    }
}

/// Receipt returned when a [`TransactionGuard`] commits (G18.C).
/// `durable` reflects the actual persistence mode (never fabricated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitReceipt {
    pub scope_id: ScopeId,
    pub durable: bool,
}

/// Exclusive transaction guard (G18.C): no `DerefMut` escape to raw `Session`.
///
/// Enforces an explicit owned scope (`ScopeId`):
/// - Refuses to start when a transaction is already active.
/// - Suspends session autocommit for the duration of the guard.
/// - Rejects `COMMIT`, `ROLLBACK`, `START TRANSACTION`, `SET TRANSACTION`,
///   `SAVEPOINT`, `USE`, `ALTER SESSION`, and implicit-commit DDL via
///   [`trixdb_sql::enforce_guard_sql`] so raw SQL cannot silently end the
///   guarded scope.
/// - On `Drop`, rolls back only an unsettled active owned scope (never a
///   committed or commit-ambiguous scope) and restores prior autocommit.
pub struct TransactionGuard<'s> {
    session: &'s mut Session,
    scope_id: ScopeId,
    prior_autocommit: bool,
    settled: bool,
}

/// Preferred alias for [`TransactionGuard`] (G18.C).
pub type Transaction<'s> = TransactionGuard<'s>;

impl<'s> TransactionGuard<'s> {
    pub fn begin(session: &'s mut Session) -> Result<Self, DbError> {
        let prior_autocommit = session.config().autocommit;
        // The session owns the single transaction authority: the guard's
        // scope id is the session's actual explicit scope id, not a second
        // tracking counter that could drift from TxnState.
        let scope_id = session.begin_guarded_transaction()?;
        session.set_autocommit(false);
        Ok(Self {
            session,
            scope_id,
            prior_autocommit,
            settled: false,
        })
    }

    pub fn scope_id(&self) -> ScopeId {
        self.scope_id
    }

    pub fn execute(&mut self, sql: &str, params: impl BindParams) -> Result<Outcome, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        let binds = params.into_bound_params();
        Ok(self
            .session
            .execute_statement_ref(StatementRef::Sql(sql), &binds)?
            .outcome)
    }

    pub fn query(&mut self, sql: &str, params: impl BindParams) -> Result<QueryCursor, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        let binds = params.into_bound_params();
        self.session
            .query_statement_ref(StatementRef::Sql(sql), &binds)
    }

    /// Run DML with `RETURNING` inside the guarded scope.
    pub fn execute_returning(
        &mut self,
        sql: &str,
        params: impl BindParams,
    ) -> Result<Vec<OwnedRow>, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        execute_returning(self.session, sql, params)
    }

    /// Typed cardinality helpers scoped to this guarded transaction (G19.C).
    pub fn query_one(&mut self, sql: &str, params: impl BindParams) -> Result<OwnedRow, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        query_one(self.session, sql, params)
    }

    pub fn query_optional(
        &mut self,
        sql: &str,
        params: impl BindParams,
    ) -> Result<Option<OwnedRow>, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        query_optional(self.session, sql, params)
    }

    /// Create a nested savepoint guard inside this transaction scope (G18.C).
    pub fn savepoint(&mut self, name: &str) -> Result<SavepointGuard<'_>, DbError> {
        SavepointGuard::new(self.session, name, 0)
    }

    /// Commit the owned transaction scope once, returning a [`CommitReceipt`].
    /// Durability comes from the storage commit contract. An error leaves the
    /// receipt unissued. An unknown outcome is settled so `Drop` does not
    /// roll it back, and is still returned as an error.
    pub fn commit(mut self) -> Result<CommitReceipt, DbError> {
        let outcome = self.session.commit_guarded(self.scope_id);
        let uncertain = matches!(
            outcome,
            Err(DbError::CommitOutcomeUnknown { .. }) | Err(DbError::RecoveryRequired(_))
        );
        if outcome.is_ok() || uncertain || !self.session.in_transaction() {
            self.settled = true;
            self.session.set_autocommit(self.prior_autocommit);
        }
        let outcome = outcome?;
        Ok(CommitReceipt {
            scope_id: self.scope_id,
            durable: outcome.durable,
        })
    }

    /// Explicitly roll back the owned transaction scope once.
    pub fn rollback(mut self) -> Result<(), DbError> {
        let res = self.session.rollback_guarded(self.scope_id);
        self.settled = true;
        self.session.set_autocommit(self.prior_autocommit);
        res
    }
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            // A failed cleanup invalidates the session inside this call.
            let _ = self.session.rollback_guarded(self.scope_id);
            self.session.set_autocommit(self.prior_autocommit);
            self.settled = true;
        }
    }
}

/// Nested savepoint guard inside a [`TransactionGuard`] (G18.C). Guards nest:
/// each one exclusively borrows its parent. Dropping an unsettled guard undoes
/// the work done since it was created.
pub struct SavepointGuard<'t> {
    session: &'t mut Session,
    name: String,
    depth: usize,
    settled: bool,
}

impl<'t> SavepointGuard<'t> {
    fn new(session: &'t mut Session, name: &str, depth: usize) -> Result<Self, DbError> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(DbError::Syntax(format!("invalid savepoint name `{name}`")));
        }
        // The reserved prefix keeps stored code's savepoints from shadowing a
        // guard's.
        let name = format!("TRIXDB$SP{depth}_{name}");
        session.savepoint(&name)?;
        Ok(Self {
            session,
            name,
            depth,
            settled: false,
        })
    }

    /// A savepoint nested inside this one.
    pub fn savepoint(&mut self, name: &str) -> Result<SavepointGuard<'_>, DbError> {
        SavepointGuard::new(self.session, name, self.depth + 1)
    }

    pub fn execute(&mut self, sql: &str, params: impl BindParams) -> Result<Outcome, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        let binds = params.into_bound_params();
        Ok(self
            .session
            .execute_statement_ref(StatementRef::Sql(sql), &binds)?
            .outcome)
    }

    pub fn query(&mut self, sql: &str, params: impl BindParams) -> Result<QueryCursor, DbError> {
        trixdb_sql::enforce_guard_sql(sql, self.session.config().dialect)?;
        let binds = params.into_bound_params();
        self.session
            .query_statement_ref(StatementRef::Sql(sql), &binds)
    }

    /// Keep the work done under this savepoint and discard the savepoint
    /// (and any nested inside it).
    pub fn release(mut self) -> Result<(), DbError> {
        self.settled = true;
        let result = self.session.release_savepoint(&self.name);
        if let Err(error) = &result {
            // The guard's savepoint stack can no longer be trusted to match
            // the transaction's undo stack; fence the session rather than
            // letting a later operation act on half-released state.
            self.session
                .invalidate(format!("savepoint release failed: {error}"));
        }
        result
    }

    /// Undo the work done under this savepoint, then discard it.
    pub fn rollback(mut self) -> Result<(), DbError> {
        self.settled = true;
        self.undo()
    }

    fn undo(&mut self) -> Result<(), DbError> {
        let result = self
            .session
            .rollback_to_savepoint(&self.name)
            .and_then(|()| self.session.release_savepoint(&self.name));
        if let Err(error) = &result {
            // The transaction may hold work the caller believes undone.
            self.session
                .invalidate(format!("savepoint rollback failed: {error}"));
        }
        result
    }
}

impl Drop for SavepointGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.settled = true;
            let _ = self.undo();
        }
    }
}

impl Database {
    /// Inspect logical SQL object bytes and, for persistent storage, shared
    /// redb tree statistics. This walks the committed keyspace and can be slow.
    pub fn storage_usage(&self) -> Result<StorageUsage, DbError> {
        self.engine.storage_usage()
    }
    /// Fallible builder for configuring durability and engine options (G18).
    pub fn builder() -> DatabaseBuilder {
        DatabaseBuilder::new()
    }

    fn validate_engine_options(options: &EngineOptions) -> Result<(), DbError> {
        if options.unique_build_budget == 0 {
            return Err(DbError::TypeMismatch(
                "unique_build_budget must be nonzero".into(),
            ));
        }
        if options
            .retention_janitor_interval
            .is_some_and(|interval| interval.is_zero())
        {
            return Err(DbError::TypeMismatch(
                "retention_janitor_interval must be nonzero when enabled".into(),
            ));
        }
        Ok(())
    }

    /// Open a trusted embedded session with explicit options (G18.B).
    /// Options are validated; a shut-down database returns an error.
    pub fn session_with(&self, config: SessionConfig) -> Result<Session, DbError> {
        config.validate()?;
        self.engine.try_session(config)
    }

    /// Open or create a persistent database rooted at `path` using validated
    /// builder defaults (immediate durability, default maintenance).
    ///
    /// New stores use the default single-file layout. Existing stores keep and
    /// reopen their recorded layout, including legacy file-per-partition
    /// stores; mixed or corrupt layouts are refused, never guessed or converted
    /// implicitly.
    #[cfg(feature = "redb")]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        Database::builder().open(path)
    }

    /// Persistent storage layout selected for this database, or `None` for
    /// in-memory databases.
    pub fn storage_layout(&self) -> Option<StorageLayout> {
        self.engine.storage_layout()
    }

    /// Create an ephemeral in-memory database intended for tests and embedded
    /// short-lived workloads. Startup spawns the database's own commit
    /// coordinator thread, and the engine may spawn a retention janitor when
    /// constructed inside a Tokio runtime; use the builder or a
    /// [`MemoryTemplate`] fork to control that background work. No listener is
    /// started.
    pub fn in_memory() -> Result<Self, DbError> {
        Database::builder().in_memory()
    }

    /// Open or create a persistent database with explicit engine maintenance options.
    #[cfg(feature = "redb")]
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Self::validate_engine_options(&options)?;
        Self::open_with_options_validated(path.as_ref(), options)
    }

    #[cfg(feature = "redb")]
    fn open_with_options_validated(path: &Path, options: EngineOptions) -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::open_with_options(path, options)?,
        })
    }

    /// Create an ephemeral in-memory database with explicit engine maintenance options.
    pub fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Self::validate_engine_options(&options)?;
        Self::in_memory_with_options_validated(options)
    }

    fn in_memory_with_options_validated(options: EngineOptions) -> Result<Self, DbError> {
        Ok(Self {
            engine: Engine::in_memory_with_options(options)?,
        })
    }

    /// Capture this database's committed state as a frozen in-memory
    /// template. Only committed physical data is captured: a concurrent
    /// commit appears wholly before or wholly after the cut, so callers that
    /// need their own seeding writes must wait for the seeding commit to
    /// return first. Persistent backends are rejected.
    pub fn memory_template(&self) -> Result<MemoryTemplate, DbError> {
        let (image, catalog_state) = self.engine.memory_template_cut()?;
        Ok(MemoryTemplate {
            image,
            catalog_state,
        })
    }

    /// Convenience shorthand for `database.memory_template()?.fork()`: an
    /// independent in-memory child forked from the current committed state.
    pub fn fork_in_memory(&self) -> Result<Self, DbError> {
        self.memory_template()?.fork()
    }

    /// Report the catalog format and contents of the database at `path`
    /// without decoding rows or changing the catalog. The database must not be
    /// open elsewhere.
    #[cfg(feature = "redb")]
    pub fn inspect_catalog(path: impl AsRef<Path>) -> Result<CatalogInspection, DbError> {
        trixdb_sql::inspect_database_directory(path.as_ref())
    }

    /// Upgrade the database at `source` into a new database at `dest`, which
    /// must not exist. Every record, row key, index entry and uniqueness guard
    /// is copied or rebuilt and verified before `dest` appears; `source` keeps
    /// its contents.
    ///
    /// Stop writers before the call. To cut over, open `dest`; to roll back,
    /// open `source` again, which is only safe while nothing has been written
    /// to `dest`.
    #[cfg(feature = "redb")]
    pub fn upgrade_catalog(
        source: impl AsRef<Path>,
        dest: impl AsRef<Path>,
    ) -> Result<CatalogInspection, DbError> {
        trixdb_sql::upgrade_database_directory(source.as_ref(), dest.as_ref())
    }

    /// Migrate an existing persistent database from its recorded layout (for
    /// example a legacy file-per-partition database) into a fresh destination
    /// directory `dest` in `target_layout` (normally [`StorageLayout::SingleFile`]).
    ///
    /// The source is snapshotted into quarantine and left byte-identical. The
    /// destination is staged, bounded-batch copied, verified for exact logical
    /// keys/values/lifecycle, closed, reopened and catalog-loaded before this
    /// returns. A nonempty/aliased destination or any verification failure is
    /// refused; a failure after publication rolls the destination back.
    ///
    /// Cutover: stop writers, close the source, run this call, inspect the
    /// report, then open `dest`. Rollback before new writes on `dest`: reopen
    /// `source`, which remains in its persisted layout; once writers accept
    /// `dest`, keep `source` as the backup for rollback (writes accepted on
    /// `dest` after cutover are not replayed into `source`).
    #[cfg(feature = "redb")]
    pub fn migrate_layout(
        source: impl AsRef<Path>,
        dest: impl AsRef<Path>,
        target_layout: StorageLayout,
    ) -> Result<LayoutMigrationReport, DbError> {
        trixdb_sql::migrate_database_layout(source.as_ref(), dest.as_ref(), target_layout)
    }

    /// Start a trusted owner session with the default Oracle profile. One
    /// session owns one mutable transaction context and is exclusively
    /// borrowed per operation; there is no hidden global session. A shut-down
    /// database refuses.
    pub fn session(&self) -> Result<Session, DbError> {
        self.engine.try_session(SessionConfig::oracle())
    }

    /// Start a trusted embedded session for the user named by
    /// `config.schema`. A user created with `CREATE USER` is subject to its
    /// grants; see [`Engine::login`]. Options are validated before opening.
    pub fn login(&self, config: SessionConfig) -> Result<Session, DbError> {
        config.validate()?;
        self.engine.login(config)
    }

    /// Verify a catalog user's password and return an opaque principal lease
    /// (G04, G18.B). The lease is bound to this engine, principal id and
    /// credential version; it cannot be fabricated from a name.
    pub fn authenticate(&self, user: &str, password: &str) -> Result<PrincipalLease, DbError> {
        self.engine.authenticate(user, password)
    }

    /// Open a session from an already-authenticated principal lease. The
    /// lease's engine, live principal id, verifier version and CREATE SESSION
    /// grant are checked against one catalog cut before the session opens.
    pub fn session_authenticated(
        &self,
        lease: PrincipalLease,
        config: SessionConfig,
    ) -> Result<Session, DbError> {
        config.validate()?;
        self.engine.open_authenticated(lease, config)
    }

    /// Open the kind of session a protocol verified (catalog lease or
    /// loopback development identity) with the same validated options.
    pub fn session_verified(
        &self,
        identity: AuthenticatedIdentity,
        config: SessionConfig,
    ) -> Result<Session, DbError> {
        config.validate()?;
        self.engine.open_session(identity, config)
    }

    /// Create a bootstrap `DBA` user with `password` if `user` does not yet
    /// exist in the catalog, atomically (see [`Engine::ensure_bootstrap_admin`]).
    /// Existing users (including rotated passwords) are never overwritten or
    /// elevated.
    pub fn ensure_bootstrap_admin(&self, user: &str, password: &str) -> Result<(), DbError> {
        self.engine.ensure_bootstrap_admin(user, password)
    }

    /// Start an Oracle-compatible TNS/TTI listener sharing this exact embedded
    /// engine instance, with the default [`TnsOptions`]: catalog-only
    /// authentication. Only users created with `CREATE USER ... IDENTIFIED BY`
    /// that hold `CREATE SESSION` can log in (see
    /// [`Database::ensure_bootstrap_admin`]); there is no default password.
    /// Loopback-only development access is an explicit option
    /// ([`TnsOptions::development_loopback`]). The listener is plaintext
    /// (no TLS, no native encryption): bind loopback or tunnel it.
    #[cfg(feature = "tns")]
    pub async fn serve_tns(&self, listen_addr: &str) -> Result<TnsHandle, TnsError> {
        self.serve_tns_with_options(listen_addr, TnsOptions::default())
            .await
    }

    /// Start an Oracle-compatible TNS/TTI listener with explicit options. The
    /// address the socket is actually bound to is validated against
    /// `options.auth` before any connection is accepted.
    #[cfg(feature = "tns")]
    pub async fn serve_tns_with_options(
        &self,
        listen_addr: &str,
        options: TnsOptions,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve(self.engine.clone(), listen_addr, options).await
    }

    /// Start a TNS listener on a socket the caller bound, validated against
    /// `options.auth` by its actual local address before accepting.
    #[cfg(feature = "tns")]
    pub async fn serve_tns_with_listener(
        &self,
        listener: std::net::TcpListener,
        options: TnsOptions,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_std_listener(self.engine.clone(), listener, options).await
    }

    /// Start a MySQL-protocol listener sharing this exact embedded engine with
    /// catalog-only authentication: users created with `CREATE USER` that hold
    /// `CREATE SESSION` authenticate against their stored verifiers, nobody
    /// else does. Needs the `mysql` feature and Tokio. Plaintext: SSL is not
    /// offered, so bind loopback or tunnel it.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql(&self, listen_addr: &str) -> std::io::Result<MysqlHandle> {
        self.serve_mysql_with_options(listen_addr, MysqlOptions::default())
            .await
    }

    /// Start a MySQL-protocol listener with explicit options; the bound
    /// address is validated against `options.auth` before accepting.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql_with_options(
        &self,
        listen_addr: &str,
        options: MysqlOptions,
    ) -> std::io::Result<MysqlHandle> {
        trixdb_server_mysql::serve(self.engine.clone(), listen_addr, options).await
    }

    /// Start a MySQL-protocol listener on a socket the caller bound, validated
    /// against `options.auth` by its actual local address before accepting.
    #[cfg(feature = "mysql")]
    pub async fn serve_mysql_with_listener(
        &self,
        listener: std::net::TcpListener,
        options: MysqlOptions,
    ) -> std::io::Result<MysqlHandle> {
        trixdb_server_mysql::serve_with_std_listener(self.engine.clone(), listener, options).await
    }

    /// Start an Oracle-compatible TNS/TTI listener using an explicit [`AsyncRuntime`]
    /// (for example `TokioRuntime` or `SmolRuntime`) and catalog-only authentication.
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_runtime<R: AsyncRuntime>(
        &self,
        listen_addr: &str,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        self.serve_tns_with_options_and_runtime(listen_addr, TnsOptions::default(), runtime)
            .await
    }

    /// Start an Oracle-compatible TNS/TTI listener with explicit options and [`AsyncRuntime`].
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_options_and_runtime<R: AsyncRuntime>(
        &self,
        listen_addr: &str,
        options: TnsOptions,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_runtime(self.engine.clone(), listen_addr, options, runtime)
            .await
    }

    /// Start a TNS listener on a runtime listener the caller bound (for
    /// example `smol::net::TcpListener` wrapped by the runtime), validated
    /// against `options.auth` by its actual local address before accepting.
    #[cfg(any(feature = "tns", feature = "tns-smol"))]
    pub async fn serve_tns_with_listener_and_runtime<R: AsyncRuntime>(
        &self,
        listener: R::Listener,
        options: TnsOptions,
        runtime: R,
    ) -> Result<TnsHandle, TnsError> {
        trixdb_server_tns::serve_with_listener_and_runtime(
            self.engine.clone(),
            listener,
            options,
            runtime,
        )
        .await
    }

    /// Flush backend-level volatile committed state. With default immediate
    /// durability this is a no-op; with explicit volatile redb durability it
    /// makes preceding commits durable without changing transaction semantics.
    /// Open transactions are untouched (only their successful commits are on
    /// disk after sync).
    pub fn sync(&self) -> Result<(), DbError> {
        self.engine.sync()
    }

    /// Consume this handle after stopping background maintenance (for the
    /// whole engine, including other clones) and flushing volatile committed
    /// state (G18.A). Other cheap clones, live sessions and
    /// their cursors remain valid and keep the storage alive; this does not
    /// roll back or close live sessions, and it does not mark the engine shut
    /// down. The backend closes when the last shared handle/session drops.
    pub fn close(self) -> Result<(), DbError> {
        self.engine.close()
    }

    /// Consume this handle and explicitly shut the database down (G18.A):
    /// stop maintenance, flush volatile state, refuse new sessions on all
    /// remaining clones, and let already-open sessions/cursors finish or roll
    /// back against their pinned snapshots. Storage closes when the final
    /// handle or session drops. Idempotent on surviving handles.
    pub fn shutdown(self) -> Result<(), DbError> {
        self.engine.shutdown()
    }

    pub fn is_shutdown(&self) -> bool {
        self.engine.is_shutdown()
    }

    /// Number of live sessions currently holding this engine alive.
    pub fn active_sessions(&self) -> usize {
        self.engine.active_sessions()
    }

    /// Run one retention pass synchronously. This is deterministic and therefore
    /// suitable for tests; the engine also runs the background janitor when it
    /// is available.
    pub fn run_retention_now(&self) -> Result<(), DbError> {
        self.engine.run_retention_now().map(|_| ())
    }

    /// Run one incremental retired-owner uniqueness guard sweep explicitly.
    pub fn sweep_guards_now(&self) -> Result<SweepReport, DbError> {
        self.engine.sweep_guards_now()
    }
}

use trixdb_sql::EngineExt as _;
