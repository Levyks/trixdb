//! Production TrixDB engine crate (T14, G12, G13, G14, G16, G17).
//!
//! Coordinates all extracted architecture layers:
//! - `trixdb-catalog` (immutable schema, codecs, inspection, copy-based upgrades)
//! - `trixdb-ir` (bound expressions, operator and access specs, `EvalCtx`)
//! - `trixdb-rowstore` (ordered key codecs, projected decoding, partition bounds, row/index mutations)
//! - `trixdb-planner` (logical tree rewrites, property inference, access selection)
//! - `trixdb-executor` (operators, keyed reads, row publish, rewrite, and delete)
//! - `trixdb-dialect-oracle` & `trixdb-dialect-mysql` (frontends, through `trixdb-sql`)

pub mod classify;
mod upgrade;

use trixdb_core::DbError;
use trixdb_storage::Storage;

pub use classify::{GuardSqlClass, classify_for_guard, enforce_guard_sql};
pub use trixdb_core::{Scope, ScopeId, TxnState};

// Re-export the engine runtime types owned by the engine layer.
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, FeatureBits, RightsPolicy,
    inspect_catalog,
};
pub use upgrade::upgrade_database_catalog;
#[cfg(feature = "redb")]
pub use upgrade::{inspect_database_directory, upgrade_database_directory};
pub use trixdb_ir::controls::{PlanControls, PlanInstrumentation, PlanStats};
pub use trixdb_ir::{EvalCtx, RuntimeSlotFrame, Validity};
pub use trixdb_sql::auth::{
    AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, PrincipalLease,
    is_literal_loopback, validate_listener_bind,
};
pub use trixdb_sql::ident::fold_unquoted;
pub use trixdb_dialect_oracle::script::{is_plsql_block, is_program_unit_ddl, split_statements};
pub use trixdb_sql::parser::parse_statement;
/// One OUT value of a procedural block, with the session's cursor type.
pub type VarValue =
    trixdb_dialect_oracle::plsql::VarValue<trixdb_sql::prepared::QueryCursor>;
pub use trixdb_sql::prepared::{
    BatchFailure, BatchMode, BindKind, BoundParam, Description,
    Execution as StatementExecution, FetchLimits, FetchedBatch, MutationResult, Outcome,
    OwnedRowIter, ParameterMeta, Prepared, QueryCursor, ResultColumn, SessionStatus,
    StatementKind, StatementRef, value_cost,
};
pub use trixdb_frontend_support::bind::{BindLabel, BindLayout};
pub use trixdb_sql::session::prepared::validate_bound_params;
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_sql::{
    Engine, EngineOptions, IsolationLevel, LanguageState, Session, SessionConfig,
};
pub use trixdb_sql::session::SweepReport;
pub use trixdb_storage::{MemoryImage, RedbDurability as Durability};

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

