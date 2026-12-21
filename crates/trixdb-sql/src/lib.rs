//! The SQL frontend: parsing, name resolution, binding, planning and lowering
//! to the typed programs of `trixdb-compiler-port`. Execution, sessions,
//! transactions and privileges belong to `trixdb-engine`, which calls this
//! crate only through [`compiler::SqlCompiler`].

use std::sync::Arc;

use trixdb_core::DbError;
use trixdb_storage::Storage;

pub mod classify;
pub mod compiler;
mod ddl;
mod definitions;
pub mod dialect;
#[cfg(test)]
mod expr_tests;
pub mod frontend;
mod frontend_compiler;
mod fulltext;
mod mysql_ddl;
mod names;
mod normalize;
mod parameters;
mod parser;
mod query;
mod routine;
pub mod security;
mod statement;
mod stored;
pub mod subquery_runner;
pub mod sysrel;
mod view_write;

/// Planning entry points for tools that plan a query without a session.
pub mod planner {
    pub use crate::frontend_compiler::{ReadContext, plan_query};

    /// One parsed statement, without its syntax tree.
    pub struct ParsedText(crate::parser::ParsedStatement);

    impl ParsedText {
        pub fn parse(
            sql: &str,
            dialect: trixdb_core::Dialect,
        ) -> Result<Self, trixdb_core::DbError> {
            crate::parser::parse_statement(sql, dialect).map(Self)
        }

        pub fn layout(&self) -> &trixdb_compiler_port::BindLayout {
            &self.0.bind_layout
        }

        /// Plan the statement, which has to be a query.
        pub fn plan(
            &self,
            ctx: &ReadContext<'_, '_>,
        ) -> Result<trixdb_executor::PlannedQuery, trixdb_core::DbError> {
            match &self.0.statement {
                trixdb_syntax::ast::Statement::Query(query) => plan_query(query, ctx),
                _ => Err(trixdb_core::DbError::Unsupported(
                    "only a query can be planned".into(),
                )),
            }
        }
    }
}

pub use classify::{GuardSqlClass, classify_for_guard, enforce_guard_sql};
pub use dialect::fold_unquoted;

// The engine's runtime surface, so embedders name one crate.
pub use trixdb_catalog::catalog;
pub use trixdb_catalog::catalog_codec;
pub use trixdb_catalog::upgrade;
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, FeatureBits, RightsPolicy,
    inspect_catalog,
};
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_core::{IsolationLevel, Scope, ScopeId, TxnState};
pub use trixdb_engine::{
    AuthenticatedIdentity, BatchFailure, BatchMode, BindKind, BoundParam, ChunkedBatch,
    ContextFingerprint, CursorCell, Description, DevCredentials, Engine, EngineOptions, Execution,
    FetchLimits, FetchedBatch, InsertedKeys, KeyColumns, LanguageState, ListenerAuth, LoginTicket,
    MutationResult, Outcome, OwnedRowIter, ParameterMeta, Prepared, PrincipalLease, QueryCursor,
    Receipts, ResultColumn, Session, SessionConfig, SessionStatus, SpillPolicy, StatementKind,
    StatementRef, SweepReport, VarValue, is_literal_loopback, upgrade_database_catalog,
    validate_bound_params, validate_listener_bind, value_cost,
};
pub use trixdb_engine::engine::{ObjectUsage, StorageUsage};
pub use trixdb_engine::{
    access, admission, auth, config, constraints, db_upgrade, dml, password, prepared, rights,
    rowstore, session, trigger, upsert,
};
#[cfg(feature = "redb")]
pub use trixdb_engine::{
    inspect_database_directory, migrate_database_layout, upgrade_database_directory,
};
pub use crate::frontend::bind::{BindLabel, BindLayout};
pub use trixdb_ir as ir;
pub use trixdb_ir::controls;
pub use trixdb_ir::controls::{PlanControls, PlanInstrumentation, PlanStats, PlanStatsSnapshot};
pub use trixdb_ir::{EvalCtx, RuntimeSlotFrame, Validity};
pub use trixdb_rowstore::keyutil;
#[cfg(feature = "redb")]
pub use trixdb_storage::LayoutMigrationReport;
pub use trixdb_storage::{
    DEFAULT_PERSISTENT_LAYOUT, MemoryImage, RedbDurability as Durability, StorageLayout,
};

fn sql_compiler() -> Arc<dyn trixdb_compiler_port::Compiler> {
    Arc::new(compiler::SqlCompiler)
}

/// Constructors that give an engine this crate's compiler. An embedder with
/// another frontend calls the engine's own constructors instead.
pub trait EngineExt: Sized {
    fn in_memory() -> Result<Self, DbError>;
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
}

impl EngineExt for Engine {
    fn in_memory() -> Result<Self, DbError> {
        Self::in_memory_with_options(EngineOptions::default())
    }

    fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Engine::in_memory_with_options_and_compiler(options, sql_compiler())
    }

    #[cfg(feature = "redb")]
    fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        Self::open_with_options(path, EngineOptions::default())
    }

    #[cfg(feature = "redb")]
    fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Engine::open_with_options_and_compiler(path, options, sql_compiler())
    }

    fn new(storage: Storage) -> Result<Self, DbError> {
        Engine::new_with_options_and_compiler(storage, EngineOptions::default(), sql_compiler())
    }

    fn from_template_child(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<CatalogState>,
    ) -> Result<Self, DbError> {
        Engine::from_template_child_with_compiler(storage, options, catalog_state, sql_compiler())
    }
}

/// Oracle client rendering of semantic conditions, for protocol adapters.
pub mod oracle {
    /// Profile marker accepted by the renderer entry points.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct OracleProfile;

    pub fn diagnose(
        error: &trixdb_core::DbError,
        context: &trixdb_core::FaultContext,
        _profile: &OracleProfile,
    ) -> trixdb_core::Diagnostic {
        crate::dialect::oracle::diagnose(error, context, &Default::default())
    }

    pub fn render(fault: &trixdb_core::Fault, _profile: &OracleProfile) -> trixdb_core::Diagnostic {
        crate::dialect::oracle::render(fault, &Default::default())
    }

    pub fn code(error: &trixdb_core::DbError) -> u32 {
        crate::dialect::oracle::code(error)
    }

    pub fn sqlerrm(error: &trixdb_core::DbError) -> String {
        crate::dialect::oracle::sqlerrm(error)
    }
}

/// MySQL client rendering of semantic conditions, for protocol adapters.
pub mod mysql {
    /// Profile marker accepted by the renderer entry points.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct MysqlProfile;

    pub const EMITTED_CODES: &[u16] = crate::dialect::mysql::EMITTED_CODES;

    pub fn diagnose(
        error: &trixdb_core::DbError,
        context: &trixdb_core::FaultContext,
        _profile: &MysqlProfile,
    ) -> trixdb_core::Diagnostic {
        crate::dialect::mysql::diagnose(error, context, &Default::default())
    }

    pub fn render(fault: &trixdb_core::Fault, _profile: &MysqlProfile) -> trixdb_core::Diagnostic {
        crate::dialect::mysql::render(fault, &Default::default())
    }

    pub fn code(error: &trixdb_core::DbError) -> u16 {
        crate::dialect::mysql::code(error)
    }

    pub fn sqlstate(code: u16) -> &'static str {
        crate::dialect::mysql::sqlstate(code)
    }
}

/// Inspect a persisted storage catalog read-only through `trixdb-catalog` (G11.C).
pub fn inspect_database_catalog(storage: &Storage) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::inspect_catalog(storage)
}
