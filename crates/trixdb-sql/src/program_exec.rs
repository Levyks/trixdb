//! One prepared-query execution entry for plans the physical program can run.
//!
//! `compile_and_execute_plan` optimizes a typed plan, lowers a reusable
//! [`trixdb_ir::Program`], and runs that program. Prepared primary-key and
//! unique-index point reads compile their program once into the cached
//! `SimpleSelectPlan` and execute it through the same interpreter with only
//! per-call [`trixdb_executor::Execution`] state. Joins, windows, aggregation
//! and other shapes the program interpreter does not implement yet stay on
//! the volcano operators, reached from the same statement arm.

use std::sync::Arc;

use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, Row, Value};
use trixdb_executor::PointRead;
use trixdb_ir::controls::PlanControls;
use trixdb_ir::{Plan, RuntimeSlotFrame, Validity};

use crate::catalog::CatalogState;
use crate::config::SessionConfig;

/// Compile `plan` and execute the lowered program.
///
/// Point reads use [`PointRead`], so a primary-key program runs against a
/// transaction or a snapshot. Operators that scan require a transaction and
/// return [`DbError::Unsupported`] when only a snapshot was supplied.
pub fn compile_and_execute_plan(
    plan: Plan,
    validity: Validity,
    controls: &PlanControls,
    params: &[Value],
    slots: &RuntimeSlotFrame,
    cancel: Cancel,
    memory_budget_bytes: u64,
    read: PointRead<'_>,
    catalog: &CatalogState,
) -> Result<Vec<Row>, DbError> {
    let optimized = trixdb_planner::optimize_plan(plan)?;
    let program = Arc::new(trixdb_planner::lower_plan(
        &optimized,
        catalog,
        validity,
        controls,
    )?);
    let mut exec = trixdb_executor::Execution::new(
        program,
        params,
        slots,
        cancel,
        memory_budget_bytes,
    );
    trixdb_executor::execute_program(&mut exec, read, catalog)
}

/// Build the validity proof for a compiled plan against `catalog`'s pinned
/// generation and the session binding context. Object dependencies are added
/// by callers that resolved specific names during planning.
pub(crate) fn validity_for(
    engine_id: u64,
    config: &SessionConfig,
    catalog: &CatalogState,
) -> Validity {
    let bind = crate::prepared::ContextFingerprint::from_config(config).to_bind_key();
    Validity {
        engine_id,
        bind,
        catalog_generation: catalog.generation(),
        objects: Arc::from([]),
    }
}
