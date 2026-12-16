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
    auth, config, constraints, db_upgrade, dml, expr, password, rowstore, trigger, upsert,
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
pub mod parser;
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
pub use parser::parse_statement;
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, FeatureBits, RightsPolicy,
    inspect_catalog,
};
pub use trixdb_dialect_oracle::script::{is_plsql_block, is_program_unit_ddl, split_statements};
pub use trixdb_ir::{EvalCtx, RuntimeSlotFrame, Validity};
/// One OUT value of a procedural block, with the session's cursor type.
pub type VarValue = trixdb_dialect_oracle::plsql::VarValue<prepared::QueryCursor>;
pub use config::{EngineOptions, LanguageState, SessionConfig, SpillPolicy};
pub use prepared::{
    BatchFailure, BatchMode, BindKind, BoundParam, Description, Execution,
    Execution as StatementExecution, FetchLimits, FetchedBatch, MutationResult, Outcome,
    OwnedRowIter, ParameterMeta, Prepared, QueryCursor, ResultColumn, SessionStatus, StatementKind,
    StatementRef, value_cost,
};
pub use session::prepared::validate_bound_params;
pub use session::{Engine, IsolationLevel, Session, SweepReport};
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_frontend_support::bind::{BindLabel, BindLayout};
#[cfg(feature = "redb")]
pub use trixdb_storage::LayoutMigrationReport;
pub use trixdb_storage::{
    DEFAULT_PERSISTENT_LAYOUT, MemoryImage, RedbDurability as Durability, StorageLayout,
};

/// Oracle client rendering of semantic conditions, for protocol adapters.
pub mod oracle {
    pub use trixdb_dialect_oracle::{diagnose, render};
}

/// MySQL client rendering of semantic conditions, for protocol adapters.
pub mod mysql {
    pub use trixdb_dialect_mysql::{EMITTED_CODES, diagnose, render, sqlstate};
}

/// Inspect a persisted storage catalog read-only through `trixdb-catalog` (G11.C).
pub fn inspect_database_catalog(storage: &Storage) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::inspect_catalog(storage)
}
