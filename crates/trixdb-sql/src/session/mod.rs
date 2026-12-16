//! Public embedded engine, session, transaction, and result API.

mod account;
mod admission;
pub(crate) mod bind_types;
mod block;
pub mod execute;
mod mysql_stmt;
pub mod prepared;
mod temp;
pub mod txn;

#[cfg(feature = "test-support")]
pub use admission::AdmissionRecorder;
pub use admission::{AdmissionEvent, BatchPath};
use admission::{Authorized, Permit};
pub(crate) use execute::statement_kind_name;
pub(crate) use prepared::TextCache;
use txn::CommitSettlement;

use std::sync::Arc;

use trixdb_core::DbError;
use trixdb_storage::Storage;

use trixdb_catalog::CatalogState;
use crate::config::{EngineOptions, LanguageState, SessionConfig};

pub use trixdb_engine::{
    Engine, EngineInner, EngineInnerToken, ReadAdmissionGuard, SchemaAdmissionGate, SweepReport,
    SweepBarrierSlot, WriteAdmissionGuard,
};

impl Drop for Session {
    fn drop(&mut self) {
        self.engine.release_session();
    }
}

fn default_compiler() -> Arc<dyn trixdb_compiler_port::Compiler> {
    Arc::new(crate::compiler::SqlCompiler)
}

/// Composition-root constructors and session opening for the engine-owned
/// `Engine`. The SQL frontend supplies the default compiler and constructs the
/// parser-aware `Session`; the engine owns storage, catalog, lifecycle and all
/// runtime state.
pub trait EngineExt: Sized {
    fn in_memory() -> Result<Self, DbError>;
    fn in_memory_with_compiler(
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError>;
    fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError>;
    fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError>;
    fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError>;
    fn new(storage: Storage) -> Result<Self, DbError>;
    fn from_template_child(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<CatalogState>,
    ) -> Result<Self, DbError>;
    fn session(&self, config: SessionConfig) -> Session;
    fn try_session(&self, config: SessionConfig) -> Result<Session, DbError>;
}

impl EngineExt for Engine {
    fn in_memory() -> Result<Self, DbError> {
        Engine::in_memory_with_compiler(default_compiler())
    }

    fn in_memory_with_compiler(
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        Engine::in_memory_with_options_and_compiler(EngineOptions::default(), compiler)
    }

    fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Engine::in_memory_with_options_and_compiler(options, default_compiler())
    }

    #[cfg(feature = "redb")]
    fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        Engine::open_with_options_and_compiler(
            path,
            EngineOptions::default(),
            default_compiler(),
        )
    }

    #[cfg(feature = "redb")]
    fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Engine::open_with_options_and_compiler(path, options, default_compiler())
    }

    fn new(storage: Storage) -> Result<Self, DbError> {
        Engine::new_with_options_and_compiler(storage, EngineOptions::default(), default_compiler())
    }

    fn from_template_child(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<CatalogState>,
    ) -> Result<Self, DbError> {
        Engine::from_template_child_with_compiler(
            storage,
            options,
            catalog_state,
            default_compiler(),
        )
    }

    fn session(&self, mut config: SessionConfig) -> Session {
        if config.user.is_empty() {
            config.user = config.schema.clone();
        }
        let opened_dialect = config.dialect;
        let read_only = config.read_only;
        let closed = self.is_shutdown();
        self.register_session();
        let language = LanguageState::from_config(&config);
        let mut session = Session {
            engine: self.clone(),
            identity: SessionIdentity::Owner,
            config,
            language,
            txn_manager: trixdb_engine::transaction::TransactionManager::new(
                crate::dialect::semantics_for(opened_dialect).default_isolation,
                closed,
            ),
            #[cfg(feature = "test-support")]
            batch_observer: None,
            #[cfg(feature = "test-support")]
            admission_recorder: None,
            last_fault_row: None,
            namespace_ensured: None,
            cancel_handle: trixdb_core::cancel::CancelHandle::default(),
            cursor_registry: crate::prepared::CursorRegistry::new(),
            sequence_currval: trixdb_executor::seqproj::SequenceCurrval::new(),
            text_cache: TextCache::new(),
            returning: None,
            function_output: Arc::default(),
            instrumentation: std::sync::Arc::new(crate::controls::PlanInstrumentation::new()),
            temp_rows: Default::default(),
            dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer::new(),
            block_cancel: None,
            request_cancel: None,
            read_only,
            definer_frames: Vec::new(),
        };
        session.refresh_user_id();
        session
    }

    fn try_session(&self, config: SessionConfig) -> Result<Session, DbError> {
        self.ensure_open()?;
        Ok(self.session(config))
    }
}

pub trait EngineAuthExt {
    fn verifiers(&self, user: &str) -> Result<Option<crate::password::PasswordVerifiers>, DbError>;
    fn verify_password(&self, user: &str, password: &str) -> Result<bool, DbError>;
    fn login_ticket(&self, user: &str) -> Result<Option<crate::auth::LoginTicket>, DbError>;
    fn authenticate(
        &self,
        user: &str,
        password: &str,
    ) -> Result<crate::auth::PrincipalLease, DbError>;
    fn open_session(
        &self,
        identity: crate::auth::AuthenticatedIdentity,
        config: SessionConfig,
    ) -> Result<Session, DbError>;
    fn open_authenticated(
        &self,
        lease: crate::auth::PrincipalLease,
        config: SessionConfig,
    ) -> Result<Session, DbError>;
    fn check_lease(&self, lease: &crate::auth::PrincipalLease) -> Result<(), DbError>;
    fn open_development(&self, user: &str, config: SessionConfig) -> Result<Session, DbError>;
    fn ensure_bootstrap_admin(&self, user: &str, password: &str) -> Result<(), DbError>;
    fn login(&self, config: SessionConfig) -> Result<Session, DbError>;
}

/// How a transaction reads. The state machine itself is [`trixdb_core::TxnState`].
///
/// ```text
/// effective autocommit = configured_autocommit && scope != Explicit
/// START TRANSACTION (MySQL) -> finish active transaction first, enter Explicit
/// COMMIT or ROLLBACK        -> finish, return Idle, configured flag preserved
/// ```
///
/// `ReadCommitted`, the Oracle-dialect default, gives every statement a new
/// snapshot that includes the transaction's own writes; an open cursor keeps
/// the snapshot it was opened with. Writers lock what they write, wait for a
/// competing writer and run the statement again if it committed.
///
/// `Snapshot`, the MySQL-dialect default and what `SERIALIZABLE` and
/// `SET TRANSACTION READ ONLY` select, reads one catalog-and-data cut for the
/// whole transaction. Two transactions writing the same key conflict: the later
/// commit fails with `DbError::SerializationConflict`.
///
/// Snapshot isolation admits write skew: two concurrent transactions may
/// each read overlapping state, write disjoint keys, and both commit even
/// when their combined writes violate an invariant that spans the keys they
/// read. Uniqueness constraints are protected against this by owner-bearing
/// guard keys that force equal logical values onto one shared physical
/// conflict slot, but application-level invariants across rows are not.
pub use trixdb_core::IsolationLevel;

pub struct StmtSectionTimes {
    pub entry_nanos: u64,
    pub plan_nanos: u64,
    pub exec_nanos: u64,
    pub close_nanos: u64,
    pub statements: u64,
}

thread_local! {
    static ST_ENTRY: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_PLAN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_EXEC: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_CLOSE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "test-support")]
pub(super) fn st_add(counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, nanos: u64) {
    counter.with(|c| c.set(c.get() + nanos));
}

#[cfg(not(feature = "test-support"))]
pub(super) fn st_add(_counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, _nanos: u64) {}

/// Start-of-section clock. Compiles to a zero-cost placeholder without the
/// test-support feature so the production statement path pays nothing.
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub(super) fn st_clock() -> Option<std::time::Instant> {
    Some(std::time::Instant::now())
}

#[cfg(not(all(feature = "test-support", not(target_arch = "wasm32"))))]
pub(super) fn st_clock() -> Option<std::time::Instant> {
    None
}

#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub(super) fn st_elapsed(clock: Option<std::time::Instant>) -> u64 {
    clock.map(|c| c.elapsed().as_nanos() as u64).unwrap_or(0)
}

#[cfg(not(all(feature = "test-support", not(target_arch = "wasm32"))))]
pub(super) fn st_elapsed(_clock: Option<std::time::Instant>) -> u64 {
    0
}

/// Reset the statement-section counters on this thread.
#[cfg(feature = "test-support")]
pub fn reset_stmt_section_times() {
    for key in [&ST_ENTRY, &ST_PLAN, &ST_EXEC, &ST_CLOSE, &ST_COUNT] {
        key.with(|c| c.set(0));
    }
}

/// Read the accumulated statement-section counters on this thread.
#[cfg(feature = "test-support")]
pub fn stmt_section_times() -> StmtSectionTimes {
    StmtSectionTimes {
        entry_nanos: ST_ENTRY.with(|c| c.get()),
        plan_nanos: ST_PLAN.with(|c| c.get()),
        exec_nanos: ST_EXEC.with(|c| c.get()),
        close_nanos: ST_CLOSE.with(|c| c.get()),
        statements: ST_COUNT.with(|c| c.get()),
    }
}

/// The identity a session was opened for.
///
/// A `Principal` session is checked against that principal's live grants
/// before every statement and is refused outright once the principal is
/// dropped, also when another user has since taken the name. A `Development`
/// session is the unrestricted owner of its own schema, authenticated only by
/// a development credential: it is refused as soon as its name is a catalog
/// principal, so it can never act with (or over) an account created later.
/// `Owner` is the trusted embedded owner and is never refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionIdentity {
    Owner,
    Development,
    Principal(u64),
}

/// A stored unit running inside this session: the rights it runs with and the
/// current schema the session had before it started, restored when it ends.
#[derive(Debug)]
pub(super) struct DefinerFrame {
    pub(super) rights: crate::rights::EffectiveRights,
    /// The scope the session had before this frame entered.
    pub(super) outer: crate::rights::NameScope,
}

pub struct Session {
    pub(super) engine: Engine,
    /// Immutable opening options; `language` is the mutable runtime state.
    pub(super) config: SessionConfig,
    /// Single owner of mutable language, identity, display and last-result
    /// state (G12.A). Reset rebuilds it from `config`.
    pub(super) language: LanguageState,
    /// Whose session this is; see [`SessionIdentity`]. Reset keeps it.
    pub(super) identity: SessionIdentity,
    /// The rights of the stored units running inside this session's current
    /// statement, innermost last (definer rights; see `crate::rights`). Empty
    /// outside stored code. Never holds session restrictions: they are read
    /// from the session when the rights are used.
    pub(super) definer_frames: Vec<DefinerFrame>,
    /// Engine-owned transaction lifecycle, scope, savepoint and repair state.
    pub(super) txn_manager: trixdb_engine::transaction::TransactionManager,
    /// Test control (per instance): called once after the first row of a batch
    /// insert was written, so a test can synchronise with the batch instead
    /// of sleeping. Absent in production builds.
    #[cfg(feature = "test-support")]
    pub(super) batch_observer: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Test control (per instance): the admission event log. Absent in
    /// production builds.
    #[cfg(feature = "test-support")]
    pub(super) admission_recorder: Option<std::sync::Arc<AdmissionRecorder>>,
    /// Zero-based row at which the last statement failed, if its own
    /// multi-row loop knew it. Reset when the next statement starts.
    pub(super) last_fault_row: Option<u64>,
    pub(super) sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    /// Whether this session's schema has been registered in the stable
    /// namespace registry. Registration is a one-time mini-transaction per
    /// schema per database; the flag merely avoids re-checking on every
    /// statement of this session.
    /// The schema whose namespace this session registered in storage.
    pub(super) namespace_ensured: Option<String>,
    /// Session-stable cancellation slot: the wire layer holds a clone and
    /// cancels whatever statement generation is in flight right now.
    pub(super) cancel_handle: trixdb_core::cancel::CancelHandle,
    /// Live streaming cursors owning a read generation. Reset refuses while
    /// non-zero instead of transferring a cursor to the next borrower.
    pub(super) cursor_registry: std::sync::Arc<crate::prepared::CursorRegistry>,
    pub(super) text_cache: TextCache,
    /// Present while a PL/SQL `RETURNING ... INTO` statement runs: the rows it
    /// returns.
    pub(super) returning: Option<Vec<trixdb_core::Row>>,
    pub(super) function_output: Arc<crate::rights::FunctionOutput>,
    pub(super) instrumentation: std::sync::Arc<crate::controls::PlanInstrumentation>,
    /// Rows this session holds in `ON COMMIT PRESERVE ROWS` temporary tables.
    pub(super) temp_rows: temp::TempRows,
    /// `DBMS_OUTPUT` lines, kept between blocks until the client reads them.
    pub(super) dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    /// Set while an anonymous block runs: the token all its statements share.
    /// Autocommit waits until the block ends.
    pub(super) block_cancel: Option<trixdb_core::cancel::Cancel>,
    /// The caller's token for the request being run, set only inside
    /// [`Session::run_cancellable`].
    pub(super) request_cancel: Option<trixdb_core::cancel::Cancel>,
    /// Refuse every statement that would change data or definitions.
    pub(super) read_only: bool,
}


pub(super) struct CancelSlotGuard(Option<trixdb_core::cancel::CancelHandle>);
impl CancelSlotGuard {
    /// Transfer cancellation ownership out of the statement boundary: used
    /// when a streaming cursor escapes execute â€” the cursor's own guard
    /// clears the slot (generation-matched) when IT drops instead.
    pub(super) fn disarm(mut self) {
        self.0 = None;
    }
}
impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.clear();
        }
    }
}

impl Session {
    /// Where the most recent statement failed, as far as its own multi-row
    /// loop knew: the phase and the zero-based row. Valid until the next
    /// statement starts; a servers reads it while it still holds the session
    /// and hands it to a renderer together with the error.
    /// Entry of every public statement-running call: whatever the call
    /// returns, it must not carry the previous failure's row.
    pub(super) fn begin_call(&mut self) {
        self.last_fault_row = None;
    }

    pub fn last_fault_context(&self) -> trixdb_core::FaultContext {
        let mut context = trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Execute);
        context.row = self.last_fault_row;
        context.origin = self.function_output.origin();
        context
    }

    /// Current mutable session language/state (single owner, G12.A).
    pub fn config(&self) -> &LanguageState {
        &self.language
    }

    /// Invalidate every per-session compiled artifact after a binding-affecting
    /// setting change (G05.B). Text, normalized and simple-plan entries share
    /// this one bounded cache, and prepared handles revalidate their own
    /// immutable validity proof against the execution's pinned cut.
    pub(crate) fn clear_plan_caches(&mut self) {
        self.text_cache = TextCache::new();
    }

    /// Refuse statements that change data or definitions, including those
    /// reached from inside PL/SQL blocks.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Run one client request under the caller's own token. Every statement
    /// `work` starts polls that token instead of a generation minted at the
    /// statement boundary, so a break signalled before the engine gets there
    /// is kept, and signalling it never reaches an older streaming cursor.
    /// Cursors opened by the request keep the token.
    pub fn run_cancellable<T>(
        &mut self,
        cancel: &trixdb_core::cancel::Cancel,
        work: impl FnOnce(&mut Session) -> T,
    ) -> T {
        struct Restore<'a> {
            session: &'a mut Session,
            outer: Option<trixdb_core::cancel::Cancel>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.session.request_cancel = self.outer.take();
            }
        }
        let outer = self.request_cancel.replace(cancel.clone());
        let scope = Restore {
            session: self,
            outer,
        };
        work(&mut *scope.session)
    }

    /// Open the cancellation generation of one statement and publish its
    /// signal in the session slot. Refused before any effect when the
    /// request was already cancelled.
    pub(super) fn open_statement_cancel(
        &mut self,
    ) -> Result<(trixdb_core::cancel::Cancel, CancelSlotGuard), DbError> {
        let request = self
            .request_cancel
            .as_ref()
            .and_then(|cancel| Some((cancel.clone(), cancel.signal()?)));
        let (cancel, signal) = match request {
            Some(pair) => {
                pair.0.check()?;
                pair
            }
            None => trixdb_core::cancel::Cancel::new(),
        };
        self.cancel_handle.install(signal);
        Ok((cancel, CancelSlotGuard(Some(self.cancel_handle.clone()))))
    }

    /// Cancellation handle for the in-flight statement. Cloning shares the
    /// same generation slot; cancelling between statements is a no-op, and a
    /// signal never reaches into a future statement.
    pub fn cancellation(&self) -> trixdb_core::cancel::CancelHandle {
        self.cancel_handle.clone()
    }

    /// Replace this session's execution-path controls. Test-support only:
    /// controls force alternative execution paths whose results must be
    /// identical; they are diagnostics, not tuning knobs.
    #[cfg(feature = "test-support")]
    pub fn set_plan_controls(&mut self, controls: crate::controls::PlanControls) {
        let Some(instr) = std::sync::Arc::get_mut(&mut self.instrumentation) else {
            panic!(
                "cannot replace plan controls while a streaming cursor shares the instrumentation; drop the cursor first"
            );
        };
        instr.controls = controls;
    }

    /// Current execution-path controls.
    #[cfg(feature = "test-support")]
    pub fn plan_controls(&self) -> crate::controls::PlanControls {
        self.instrumentation.controls
    }

    /// Counters of execution paths actually taken since the last reset.
    #[cfg(feature = "test-support")]
    pub fn plan_stats(&self) -> crate::controls::PlanStatsSnapshot {
        self.instrumentation.stats.snapshot()
    }

    /// Zero this session's execution counters.
    #[cfg(feature = "test-support")]
    pub fn reset_plan_stats(&mut self) {
        self.instrumentation.stats.reset();
    }

    pub(super) fn effective_isolation(&self) -> IsolationLevel {
        self.txn_manager.txn_isolation.unwrap_or(self.txn_manager.session_isolation)
    }

    /// The isolation level the current (or next) transaction runs under.
    pub fn isolation_level(&self) -> IsolationLevel {
        self.effective_isolation()
    }

    /// Whether this session currently owns an active transaction (G12, G18).
    pub fn in_transaction(&self) -> bool {
        self.txn_manager.txn.is_some()
    }

    /// Typed transaction state (`Idle`, `Active{..}`, `Committing`,
    /// `InDoubt`, `Invalidated`) for callers that need more than a bool (G18.B).
    pub fn transaction_status(&self) -> trixdb_core::TxnState {
        self.txn_manager.txn_scope.clone()
    }

    /// Borrow the typed transaction state without cloning the savepoint names.
    pub fn transaction_state(&self) -> &trixdb_core::TxnState {
        &self.txn_manager.txn_scope
    }

    /// The active scope identity, if any. One session has at most one active
    /// transaction scope; guards and SQL settlement refer to this same state.
    pub fn active_scope_id(&self) -> Option<trixdb_core::ScopeId> {
        match self.txn_manager.txn_scope {
            trixdb_core::TxnState::Active { scope_id, .. } => Some(scope_id),
            _ => None,
        }
    }

    /// Begin one explicit transaction scope for an owning guard (G18.B/C).
    /// Returns the session's authoritative scope id. Refuses to begin while
    /// any transaction scope is already active, in doubt or invalidated; the
    /// caller's guard must commit or roll back this same scope.
    pub fn begin_explicit_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        if !self.txn_manager.txn_scope.is_idle() || self.txn_manager.txn.is_some() {
            return Err(DbError::Unsupported(
                "cannot begin a Transaction guard while a transaction is already active".into(),
            ));
        }
        self.enter_explicit_scope()?;
        self.active_scope_id()
            .ok_or_else(|| DbError::Internal("explicit scope did not become active".into()))
    }

    /// Begin the explicit scope a transaction guard owns (G18.C). Until
    /// [`Session::commit_guarded`] or [`Session::rollback_guarded`] settles
    /// it, every other way of ending it is refused.
    pub fn begin_guarded_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        let scope = self.begin_explicit_transaction()?;
        self.txn_manager.guard_scope = Some(scope);
        Ok(scope)
    }

    /// Commit the guarded scope `scope`. An error that left the transaction
    /// open keeps the scope guarded, so the guard can still roll it back.
    pub fn commit_guarded(
        &mut self,
        scope: trixdb_core::ScopeId,
    ) -> Result<CommitSettlement, DbError> {
        self.repair_pending_statement()?;
        if self.active_scope_id() != Some(scope) {
            return Err(DbError::Internal(
                "the guarded transaction scope is no longer active".into(),
            ));
        }
        self.txn_manager.guard_scope = None;
        let outcome = self.commit_outcome();
        if outcome.is_err() && self.in_transaction() {
            self.txn_manager.guard_scope = Some(scope);
        }
        outcome
    }

    /// Roll back the guarded scope `scope`. A rollback that cannot complete
    /// invalidates the session instead of leaving a half-undone transaction
    /// usable. A scope that already ended is left alone.
    pub fn rollback_guarded(&mut self, scope: trixdb_core::ScopeId) -> Result<(), DbError> {
        if self.txn_manager.guard_scope == Some(scope) {
            self.txn_manager.guard_scope = None;
        }
        if self.active_scope_id().is_some_and(|active| active != scope) {
            return Ok(());
        }
        let result = self.rollback();
        if let Err(error) = &result {
            self.invalidate(format!("guarded rollback failed: {error}"));
        }
        result
    }

    /// Fence the session after a cleanup that could not complete (G18.C).
    pub fn invalidate(&mut self, reason: impl Into<String>) {
        self.txn_manager.txn_scope.mark_invalidated(reason);
    }

    /// Whether the active scope belongs to a transaction guard.
    pub(super) fn guarded(&self) -> bool {
        self.txn_manager.guard_scope.is_some() && self.active_scope_id() == self.txn_manager.guard_scope
    }

    /// Refuse an attempt to end a guarded scope other than through its guard.
    pub(super) fn refuse_if_guarded(&self) -> Result<(), DbError> {
        if self.guarded() {
            return Err(DbError::Unsupported(
                "the transaction is owned by a Transaction guard; COMMIT, ROLLBACK and \
                 implicit-commit statements are refused until the guard settles it"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Configured autocommit setting, without transaction or batch scope (D3.6).
    pub fn autocommit(&self) -> bool {
        self.language.autocommit
    }

    /// Set whether statements commit implicitly when no explicit transaction guard is active (G18).
    pub fn set_autocommit(&mut self, enabled: bool) {
        self.language.autocommit = enabled;
    }
}
