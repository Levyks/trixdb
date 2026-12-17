//! Parser-aware TrixDB SQL frontend layer: parsing, binding, planning, DDL/DML
//! execution, session state, access control and protocol-facing results. It
//! consumes parser-free engine services and shared runtime state from
//! `trixdb-engine`.

pub use trixdb_catalog::catalog;
pub use trixdb_catalog::catalog_codec;
pub use trixdb_catalog::upgrade;
pub use trixdb_ir as ir;
pub use trixdb_ir::controls;
pub use trixdb_rowstore::keyutil;

pub mod account;
pub use trixdb_engine::{
    auth, config, constraints, db_upgrade, dml, password, rowstore, trigger, upsert,
};
pub mod classify;
pub mod compiler;
pub mod ddl;
mod definitions;
pub mod dialect;
#[cfg(test)]
mod expr_tests;
pub mod frontend_compiler;
mod mutation_program;
mod parser;
/// SQL frontend compiler and query-program glue (parser-aware).
pub use frontend_compiler as planner;
pub mod prepared;
pub mod rights;
pub mod security;
pub mod session;
pub mod subquery_runner;
pub mod sysrel;
pub(crate) mod trigger_compiler;

use trixdb_core::DbError;
use trixdb_storage::Storage;

pub use classify::{GuardSqlClass, classify_for_guard, enforce_guard_sql};
pub use trixdb_core::{Scope, ScopeId, TxnState};

// Re-export the engine runtime types owned by the engine layer.
pub use auth::{
    AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, PrincipalLease,
    is_literal_loopback, validate_listener_bind,
};
pub use controls::{PlanControls, PlanInstrumentation, PlanStats, PlanStatsSnapshot};
pub use db_upgrade::upgrade_database_catalog;
#[cfg(feature = "redb")]
pub use db_upgrade::{
    inspect_database_directory, migrate_database_layout, upgrade_database_directory,
};
pub use dialect::fold_unquoted;
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, FeatureBits, RightsPolicy,
    inspect_catalog,
};
pub use trixdb_ir::{EvalCtx, RuntimeSlotFrame, Validity};
/// One OUT value of a procedural block, with the session's cursor type.
pub type VarValue = trixdb_dialect_oracle::plsql::VarValue<trixdb_engine::cursor::QueryCursor>;
// Public result/cursor values owned by the engine, exposed through the SQL
// facade surface for the existing public API.
pub use trixdb_engine::cursor::{
    BatchFailure, FetchLimits, FetchedBatch, OwnedRowIter, QueryCursor, value_cost,
};
pub use trixdb_engine::result::{
    BatchMode, BindKind, BoundParam, ContextFingerprint, Description, Execution, MutationResult,
    Outcome, ParameterMeta, ResultColumn, SessionStatus, StatementKind,
};

pub use config::{EngineOptions, LanguageState, SessionConfig, SpillPolicy};
pub use prepared::{Prepared, StatementRef};
pub use session::prepared::validate_bound_params;
pub use session::{
    Engine, EngineAuthExt, EngineExt, IsolationLevel, Session, SweepReport,
};
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_frontend_support::bind::{BindLabel, BindLayout};
#[cfg(feature = "redb")]
pub use trixdb_storage::LayoutMigrationReport;
pub use trixdb_storage::{
    DEFAULT_PERSISTENT_LAYOUT, MemoryImage, RedbDurability as Durability, StorageLayout,
};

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

    pub fn render(
        fault: &trixdb_core::Fault,
        _profile: &OracleProfile,
    ) -> trixdb_core::Diagnostic {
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

    pub fn render(
        fault: &trixdb_core::Fault,
        _profile: &MysqlProfile,
    ) -> trixdb_core::Diagnostic {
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

#[cfg(feature = "test-support")]
pub use session::SessionTestControl;
