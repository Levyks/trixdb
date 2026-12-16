//! Production TrixDB engine crate: parsing, binding, planning, execution,
//! session state, access control, catalog and storage lifecycle.

pub use trixdb_catalog::catalog;
pub use trixdb_catalog::catalog_codec;
pub use trixdb_catalog::upgrade;
pub use trixdb_ir as ir;
pub use trixdb_ir::controls;
pub use trixdb_rowstore::keyutil;

pub mod classify;
mod db_upgrade;
pub mod auth;
pub mod account;
pub mod catalog_scope;
pub use catalog_scope::CatalogScope;
pub mod password;
pub mod config;
#[cfg(feature = "test-support")]
pub mod consistency;
pub mod constraints;
pub mod ddl;
pub mod dialect;
pub mod dml;
pub mod expr;
pub mod ident;
mod mutation_program;
mod definitions;
pub mod parser;
pub mod partition;
pub mod planner;
pub mod prepared;
pub mod rowstore;
pub mod seqproj;
pub mod session;
pub mod statistics;
mod stored_text;
pub mod subquery_runner;
pub mod rights;
pub(crate) mod routine;
pub(crate) mod trigger;
mod upsert;
pub mod values;
pub mod security;
pub mod sysrel;

use trixdb_core::DbError;
use trixdb_storage::Storage;

pub use classify::{GuardSqlClass, classify_for_guard, enforce_guard_sql};
pub use trixdb_core::{Scope, ScopeId, TxnState};

// Re-export the engine runtime types owned by the engine layer.
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, FeatureBits, RightsPolicy,
    inspect_catalog,
};
pub use db_upgrade::upgrade_database_catalog;
#[cfg(feature = "redb")]
pub use db_upgrade::{inspect_database_directory, upgrade_database_directory};
pub use controls::{PlanControls, PlanInstrumentation, PlanStats, PlanStatsSnapshot};
pub use trixdb_ir::{EvalCtx, RuntimeSlotFrame, Validity};
pub use auth::{
    AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, PrincipalLease,
    is_literal_loopback, validate_listener_bind,
};
pub use ident::fold_unquoted;
pub use trixdb_dialect_oracle::script::{is_plsql_block, is_program_unit_ddl, split_statements};
pub use parser::parse_statement;
/// One OUT value of a procedural block, with the session's cursor type.
pub type VarValue = trixdb_dialect_oracle::plsql::VarValue<prepared::QueryCursor>;
pub use prepared::{
    BatchFailure, BatchMode, BindKind, BoundParam, Description, Execution,
    Execution as StatementExecution, FetchLimits, FetchedBatch, MutationResult, Outcome,
    OwnedRowIter, ParameterMeta, Prepared, QueryCursor, ResultColumn, SessionStatus,
    StatementKind, StatementRef, value_cost,
};
pub use trixdb_frontend_support::bind::{BindLabel, BindLayout};
pub use session::prepared::validate_bound_params;
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use config::{EngineOptions, LanguageState, SessionConfig};
pub use session::{Engine, IsolationLevel, Session, SweepReport};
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
