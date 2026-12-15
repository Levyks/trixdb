//! Production TrixDB engine crate (T14, G12, G13, G14, G16, G17).
//!
//! Coordinates all extracted architecture layers:
//! - `trixdb-catalog` (immutable schema, codecs, inspection, copy-based upgrades)
//! - `trixdb-ir` (parser-free typed IR, `EvalCtx`, `RuntimeSlotFrame`, `Program`, `MutationCounts`)
//! - `trixdb-rowstore` (ordered key codecs, projected decoding, partition bounds, row/index mutations)
//! - `trixdb-planner` (IR optimization, cost estimation, immutable `Program` lowering)
//! - `trixdb-executor` (per-execution `Execution` interpreter and row publish, rewrite, and delete)
//! - `trixdb-dialect-oracle` & `trixdb-dialect-mysql` (closed frontend dispatch & diagnostics)

pub mod classify;
pub mod invocation;
pub mod lifecycle;

use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, Diagnostic, Dialect, Fault, Row, Value};
use trixdb_storage::{Storage, Transaction};

pub use classify::{GuardSqlClass, classify_for_guard, enforce_guard_sql};
pub use invocation::{Invocation, MAX_NESTED_INVOCATION_DEPTH};
pub use lifecycle::{LanguageState, LastResult, OpenOptions, Scope, ScopeId, TxnState};

// Re-export the engine runtime types owned by the engine layer.
pub use trixdb_catalog::{
    CatalogHeader, CatalogInspection, CatalogState, CreationContext, Definition, DefinitionKind,
    FeatureBits, RightsPolicy, inspect_catalog, upgrade_catalog_copy,
};
pub use trixdb_ir::controls::{PlanControls, PlanInstrumentation, PlanStats};
pub use trixdb_ir::{EvalCtx, MutationCounts, MutationPlan, Plan, Program, RuntimeSlotFrame, Validity};
pub use trixdb_sql::auth::{
    AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, PrincipalLease,
    validate_listener_bind,
};
pub use trixdb_sql::prepared::{
    BatchFailure, BatchMode, BindKind, BoundParam, CursorCancelGuard, Description,
    Execution as StatementExecution, FetchLimits, FetchedBatch, MutationResult, Outcome,
    OwnedRowIter, ParameterMeta, Prepared, QueryCursor, ResultColumn, SessionStatus,
    StatementKind, StatementRef, value_cost,
};
pub use trixdb_sql::params::{BindLabel, BindLayout};
pub use trixdb_sql::session::prepared::validate_bound_params;
pub use trixdb_core::cancel::{Cancel, CancelHandle, CancelSignal};
pub use trixdb_sql::{
    Engine, EngineOptions, IsolationLevel, Session, SessionConfig,
};
pub use trixdb_sql::session::SweepReport;

/// Closed SQL frontend dispatch owned by the engine (G14.B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frontend {
    Oracle(trixdb_dialect_oracle::OracleProfile),
    MySql(trixdb_dialect_mysql::MysqlProfile),
}

impl Frontend {
    pub fn for_dialect(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => Self::Oracle(trixdb_dialect_oracle::OracleProfile::default()),
            Dialect::MySql => Self::MySql(trixdb_dialect_mysql::MysqlProfile::default()),
        }
    }

    /// Render a semantic [`Fault`] independently using the owning frontend (G09.B, G14.B).
    pub fn diagnose(&self, fault: &Fault) -> Diagnostic {
        match self {
            Self::Oracle(profile) => trixdb_dialect_oracle::render(fault, profile),
            Self::MySql(profile) => trixdb_dialect_mysql::render(fault, profile),
        }
    }

    /// Validate SQL syntax directly in this frontend without cross-dialect rewriting (G14.C).
    pub fn validate_syntax(&self, sql: &str) -> Result<(), DbError> {
        match self {
            Self::Oracle(_) => {
                let _ = trixdb_dialect_oracle::parse_oracle_statement(sql)?;
                Ok(())
            }
            Self::MySql(_) => {
                let _ = trixdb_dialect_mysql::parse_mysql_statement(sql)?;
                Ok(())
            }
        }
    }
}

/// Compile a verified typed [`Plan`] via `trixdb-planner` into a reusable immutable
/// [`Program`] and execute it with isolated per-call state via `trixdb-executor` (G15, G16).
pub fn compile_and_execute_plan(
    plan: Plan,
    validity: Validity,
    controls: &PlanControls,
    params: &[Value],
    slots: &RuntimeSlotFrame,
    cancel: Cancel,
    memory_budget_bytes: u64,
    txn: &Transaction,
    catalog: &trixdb_catalog::CatalogState,
) -> Result<Vec<Row>, DbError> {
    // The body lives in `trixdb-sql` so the prepared-statement path, which
    // cannot depend on this crate, and this public entry share one function.
    trixdb_sql::compile_and_execute_plan(
        plan,
        validity,
        controls,
        params,
        slots,
        cancel,
        memory_budget_bytes,
        trixdb_executor::PointRead::Txn(txn),
        catalog,
    )
}

/// Inspect a persisted storage catalog read-only through `trixdb-catalog` (G11.C).
pub fn inspect_database_catalog(storage: &Storage) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::inspect_catalog(storage)
}

/// Perform a copy-based non-destructive catalog upgrade through `trixdb-catalog` (G11.C).
pub fn upgrade_database_catalog(
    source: &Storage,
    dest: &Storage,
) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::upgrade_catalog_copy(source, dest)
}
