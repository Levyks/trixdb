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
    validate_listener_bind,
};
pub use trixdb_sql::prepared::{
    BatchFailure, BatchMode, BindKind, BoundParam, Description,
    Execution as StatementExecution, FetchLimits, FetchedBatch, MutationResult, Outcome,
    OwnedRowIter, ParameterMeta, Prepared, QueryCursor, ResultColumn, SessionStatus,
    StatementKind, StatementRef, value_cost,
};
pub use trixdb_sql::params::{BindLabel, BindLayout};
pub use trixdb_sql::session::prepared::validate_bound_params;
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_sql::{
    Engine, EngineOptions, IsolationLevel, LanguageState, Session, SessionConfig,
};
pub use trixdb_sql::session::SweepReport;

/// Inspect a persisted storage catalog read-only through `trixdb-catalog` (G11.C).
pub fn inspect_database_catalog(storage: &Storage) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::inspect_catalog(storage)
}

