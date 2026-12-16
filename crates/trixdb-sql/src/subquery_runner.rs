//! Engine-side implementation of the executor's [`SubqueryRunner`] port.
//!
//! The executor owns demand-driven evaluation order, uncorrelated caching,
//! cancellation and budgets (`executor::ScalarSubqueryEvaluator`). Everything
//! that needs the parser AST, the planner, the simple-select fast path or the
//! stored-routine host lives here. A captured query is compiled once into a
//! program whose outer references are filled from each outer row; a query the
//! binder cannot compile is re-planned from its syntax tree per row.
//!
//! Consistency: every evaluation plans and scans through the statement's
//! pinned catalog and frozen read view, so all rows observe one read view.
//! The lazily-created side transaction exists purely because the planner's
//! read context requires one for partition metadata visibility, never for
//! row data.

use trixdb_core::{DataType, DbError, Row, Value};
use trixdb_ir::SubqueryRunner;

/// Runtime materials a scalar-subquery evaluation needs to re-plan its
/// captured query per row. Everything is Arc-shared or cheap-cloned from the
/// outer statement's planning context: row scans read through the SAME
/// frozen view (exact statement-level read consistency), the catalog is the
/// SAME pinned cut, and the side transaction exists purely because the
/// planner's read context requires one for partition metadata visibility —
/// never for row data.
pub struct ScalarSubqueryRuntime {
    pub storage: trixdb_storage::Storage,
    pub catalog: std::sync::Arc<crate::catalog::CatalogState>,
    pub frozen: std::sync::Arc<trixdb_storage::FrozenReadView>,
    pub config: crate::LanguageState,
    pub binds: Vec<Value>,
    pub layout: crate::params::BindLayout,
    pub cancel: trixdb_core::cancel::Cancel,
    /// The rights stored functions this statement calls run under.
    pub(crate) rights: std::sync::Arc<crate::rights::RightsContext>,
    /// Session values shared by every evaluation of the statement.
    pub(crate) slots: trixdb_ir::RuntimeSlotFrame,
}

/// One scalar subquery captured in a projection: the original query AST, its
/// compiled program, the input-row scope it correlates against, the probed output
/// type, and whether probe binding observed any outer reference — the
/// uncorrelated case evaluates once and caches.
pub struct ScalarSubquerySpec {
    pub query: sqlparser::ast::Query,
    pub outer_scope: trixdb_ir::Scope,
    pub data_type: DataType,
    pub correlated: bool,
    /// EXISTS evaluation: stop at the first row instead of raising the
    /// multi-row error — row presence is the whole semantics.
    pub first_row_only: bool,
    /// `IN` evaluation: collect every row instead of requiring at most one.
    pub list: bool,
    /// Precomputed AST column-usage analysis so fallback re-planning never
    /// re-walks the subquery AST per outer row.
    pub(crate) column_usage: crate::planner::QueryColumnUsage,
    /// The query compiled once for every outer row; `None` when its shape
    /// depends on the row or the execution.
    pub(crate) program: Option<std::sync::Arc<crate::planner::QueryProgram>>,
    /// Precompiled value-independent plan for simple single-table correlated
    /// or uncorrelated subqueries (zero AST re-analysis or re-planning per row).
    pub(crate) simple_plan: Option<std::sync::Arc<crate::simple_plan::SimpleSelectPlan>>,
    /// A stored function call: the qualified routine name. `query` then
    /// selects the call's arguments, and `data_type` is the return type.
    pub routine: Option<String>,
}

impl ScalarSubquerySpec {
    /// Operators over this subquery for the outer row carried by `ctx`.
    pub(crate) fn open(
        &self,
        ctx: &crate::planner::ReadContext<'_, '_>,
    ) -> Result<trixdb_executor::PlannedQuery, DbError> {
        match &self.program {
            Some(program) if program.is_current(ctx.catalog.generation()) => program.open(ctx),
            _ => crate::planner::plan_query_with_column_usage(&self.query, ctx, &self.column_usage),
        }
    }

    /// The executor-visible shape of this slot.
    pub(crate) fn shape(&self) -> trixdb_executor::operators::SubqueryShape {
        trixdb_executor::operators::SubqueryShape {
            data_type: self.data_type.clone(),
            correlated: self.correlated,
            first_row_only: self.first_row_only,
            list: self.list,
        }
    }
}

/// The engine implementation of the subquery port.
pub(crate) struct AstSubqueryRunner {
    specs: Vec<std::sync::Arc<ScalarSubquerySpec>>,
    runtime: ScalarSubqueryRuntime,
    txn: std::sync::Mutex<Option<trixdb_storage::Transaction>>,
}

impl AstSubqueryRunner {
    pub(crate) fn new(specs: Vec<std::sync::Arc<ScalarSubquerySpec>>, runtime: ScalarSubqueryRuntime) -> Self {
        Self {
            specs,
            runtime,
            txn: std::sync::Mutex::new(None),
        }
    }

    fn spec(&self, slot: usize) -> Result<&ScalarSubquerySpec, DbError> {
        self.specs
            .get(slot)
            .map(|spec| &**spec)
            .ok_or_else(|| DbError::Internal(format!("scalar subquery slot {slot} out of range")))
    }
}

impl std::fmt::Debug for AstSubqueryRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AstSubqueryRunner")
            .field("specs", &self.specs.len())
            .finish()
    }
}

impl SubqueryRunner for AstSubqueryRunner {
    fn rows(
        &self,
        slot: usize,
        row: &Row,
        sink: &mut dyn FnMut(Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let spec = self.spec(slot)?;
        let mut txn_guard = self.txn.lock().unwrap();
        if txn_guard.is_none() {
            *txn_guard = Some(self.runtime.storage.begin()?);
        }
        let txn = txn_guard.as_ref().unwrap();
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let ctx = crate::planner::ReadContext {
            txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &self.runtime.config,
            binds: &self.runtime.binds,
            layout: &self.runtime.layout,
            partition_trace: None,
            explain_only: false,
            rights: std::sync::Arc::clone(&self.runtime.rights),
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
            outer_used_out: None,
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            slots: Some(&self.runtime.slots),
        };
        let planned = spec.open(&ctx)?;
        let mut exec = planned.exec;
        while let Some(row) = exec.next_row()? {
            sink(row)?;
        }
        Ok(())
    }

    fn scalar(&self, slot: usize, row: &Row) -> Result<Value, DbError> {
        let spec = self.spec(slot)?;
        let mut txn_guard = self.txn.lock().unwrap();
        if txn_guard.is_none() {
            *txn_guard = Some(self.runtime.storage.begin()?);
        }
        let txn = txn_guard.as_ref().unwrap();
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.runtime.catalog.generation()
        {
            let row_limit = if spec.first_row_only {
                Some(1)
            } else {
                Some(2)
            };
            let (_, rows) = crate::simple_plan::execute_simple_select_with_outer(
                simple,
                txn,
                Some(&self.runtime.frozen),
                &self.runtime.catalog,
                &self.runtime.config,
                &self.runtime.binds,
                Some(&row.values[..outer_len]),
                row_limit,
                None,
                &self.runtime.cancel,
            )?;
            return match rows.len() {
                0 => Ok(Value::Null),
                1 if spec.first_row_only => Ok(Value::Int64(1)),
                1 => Ok(rows.into_iter().next().unwrap().values.into_iter().next().unwrap_or(Value::Null)),
                _ if spec.first_row_only => Ok(Value::Int64(1)),
                _ => Err(DbError::SingleRowSubqueryMultiRow),
            };
        }
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = crate::planner::ReadContext {
            txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &self.runtime.config,
            binds: &self.runtime.binds,
            layout: &self.runtime.layout,
            partition_trace: None,
            explain_only: false,
            rights: std::sync::Arc::clone(&self.runtime.rights),
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
            outer_used_out: Some(used_outer.clone()),
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            slots: Some(&self.runtime.slots),
        };
        let planned = spec.open(&ctx)?;
        let mut exec = planned.exec;
        let first = exec.next_row()?;
        if let Some(routine) = &spec.routine {
            let args = if crate::routine::has_no_args(&spec.query) {
                Vec::new()
            } else {
                first.map(|row| row.values).unwrap_or_default()
            };
            let value = crate::routine::call_function(&self.runtime, txn, routine, args)?;
            return trixdb_ir::value::coerce_value(value, &spec.data_type);
        }
        let value = match first {
            None => Value::Null,
            Some(first_row) => {
                if spec.first_row_only {
                    // EXISTS: row presence is the entire semantics. The
                    // marker must be non-null whenever a row exists —
                    // including aggregate rows whose value is itself NULL
                    // (`SELECT MAX(x) FROM ...` over empty input) — and must
                    // not depend on the projection's values at all.
                    Value::Int64(1)
                } else {
                    if exec.next_row()?.is_some() {
                        return Err(DbError::SingleRowSubqueryMultiRow);
                    }
                    first_row.values.into_iter().next().unwrap_or(Value::Null)
                }
            }
        };
        Ok(value)
    }
}
