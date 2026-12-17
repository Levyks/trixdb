//! Public embedded engine, session, transaction, and result API.

mod account;
mod admission;
pub(crate) mod bind_types;
mod block;
pub mod execute;
mod ext;
mod mysql_stmt;
pub mod prepared;

#[cfg(feature = "test-support")]
pub use ext::SessionTestControl;
pub(crate) use ext::SessionRuntime;

#[cfg(feature = "test-support")]
pub use admission::AdmissionRecorder;
pub use admission::{AdmissionEvent, BatchPath};
use admission::Authorized;
pub(crate) use execute::statement_kind_name;
pub(crate) use prepared::TextCache;

use std::sync::Arc;

use trixdb_core::DbError;
use trixdb_storage::Storage;

use trixdb_catalog::CatalogState;
use crate::config::{EngineOptions, LanguageState, SessionConfig};

pub use trixdb_engine::{
    Engine, EngineInner, EngineInnerToken, ReadAdmissionGuard, SchemaAdmissionGate, SweepReport,
    SweepBarrierSlot, WriteAdmissionGuard,
};

pub(super) fn default_compiler() -> Arc<dyn trixdb_compiler_port::Compiler> {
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
    #[cfg(feature = "redb")]
    fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError>;
    #[cfg(feature = "redb")]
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
        let mut session = Session::new(
            self.clone(),
            config,
            trixdb_engine::session::SessionCore::new(
                language,
                crate::prepared::CursorRegistry::new(),
                std::sync::Arc::new(crate::controls::PlanInstrumentation::new()),
                read_only,
            ),
            trixdb_engine::transaction::TransactionManager::new(
                crate::dialect::semantics_for(opened_dialect).default_isolation,
                closed,
            ),
            SqlFrontend {
                #[cfg(feature = "test-support")]
                batch_observer: None,
                #[cfg(feature = "test-support")]
                admission_recorder: None,
                sequence_currval: trixdb_executor::seqproj::SequenceCurrval::new(),
                text_cache: TextCache::new(),
                returning: None,
                function_output: Arc::default(),
                dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer::new(),
                definer_frames: Vec::new(),
            },
        );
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

pub(super) use trixdb_engine::session::SessionIdentity;

/// A stored unit running inside this session: the rights it runs with and the
/// current schema the session had before it started, restored when it ends.
#[derive(Debug)]
pub(super) struct DefinerFrame {
    pub(super) rights: crate::rights::EffectiveRights,
    /// The scope the session had before this frame entered.
    pub(super) outer: crate::rights::NameScope,
}

/// Parser-aware compile/plan state carried by the engine-owned session.
/// Runtime lifecycle, transactions, admission and results live in the engine.
pub struct SqlFrontend {
    /// The rights of the stored units running inside this session's current
    /// statement, innermost last (definer rights; see `crate::rights`). Empty
    /// outside stored code. Never holds session restrictions: they are read
    /// from the session when the rights are used.
    pub(super) definer_frames: Vec<DefinerFrame>,
    /// Test control (per instance): called once after the first row of a batch
    /// insert was written, so a test can synchronise with the batch instead
    /// of sleeping. Absent in production builds.
    #[cfg(feature = "test-support")]
    pub(super) batch_observer: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Test control (per instance): the admission event log. Absent in
    /// production builds.
    #[cfg(feature = "test-support")]
    pub(super) admission_recorder: Option<std::sync::Arc<AdmissionRecorder>>,
    pub(super) sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    pub(super) text_cache: TextCache,
    /// Present while a PL/SQL `RETURNING ... INTO` statement runs: the rows it
    /// returns.
    pub(super) returning: Option<Vec<trixdb_core::Row>>,
    pub(super) function_output: Arc<crate::rights::FunctionOutput>,
    /// `DBMS_OUTPUT` lines, kept between blocks until the client reads them.
    pub(super) dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
}

/// The SQL frontend session: engine-owned runtime plus opaque frontend state.
pub type Session = trixdb_engine::session::Session<SqlFrontend>;

pub(super) use trixdb_engine::session::CancelSlotGuard;


