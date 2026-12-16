//! Engine-side implementation of the executor's [`SubqueryRunner`] port.
//!
//! The executor owns demand-driven evaluation order, uncorrelated caching,
//! cancellation and budgets (`executor::ScalarSubqueryEvaluator`). Everything
//! that needs the parser AST, the planner, the direct plans or the
//! stored-routine host lives here. A captured query is compiled once into a
//! program whose outer references are filled from each outer row; a query the
//! binder cannot compile is re-planned from its syntax tree per row.
//!
//! Consistency: every evaluation plans and scans through the statement's
//! pinned catalog and frozen read view, so all rows observe one read view.
//! The lazily-created side transaction exists purely because the planner's
//! read context requires one for partition metadata visibility, never for
//! row data.

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_dialect_oracle::plsql::{DbmsOutputBuffer, PlsqlHost, StoredCode, UnitIdentity};
use trixdb_dialect_oracle::routine::{GET_DDL, resolve_callable};

use crate::planner::ReadContext;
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
    pub layout: trixdb_frontend_support::bind::BindLayout,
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
    pub(crate) simple_plan: Option<std::sync::Arc<crate::planner::direct::DirectPlan>>,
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
            let (_, rows) = crate::planner::direct::execute_with_outer(
                simple,
                txn,
                &self.runtime.frozen,
                &self.runtime.catalog,
                &self.runtime.config,
                &self.runtime.binds,
                Some(&row.values[..outer_len]),
                row_limit,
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
            let args = if trixdb_dialect_oracle::routine::has_no_args(&spec.query) {
                Vec::new()
            } else {
                first.map(|row| row.values).unwrap_or_default()
            };
            let value = self.runtime.call_function(txn, routine, args)?;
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

impl ScalarSubqueryRuntime {
    /// Run the stored function `qualified` with `args` against the read view
    /// the running statement holds.
    pub(crate) fn call_function(
        &self,
        txn: &trixdb_storage::Transaction,
        qualified: &str,
        args: Vec<Value>,
    ) -> Result<Value, DbError> {
        let runtime = self;
        let mut host = ReadOnlyHost {
            runtime,
            txn,
        output: DbmsOutputBuffer::new(),
        frames: crate::rights::Frames::new(runtime.rights.sql_call()?),
    };
    if qualified == GET_DDL {
        let text = |index: usize| -> Option<String> {
            match args.get(index) {
            Some(Value::Null) | None => None,
            Some(Value::Varchar(text)) => Some(text.clone()),
            Some(other) => Some(format!("{other:?}")),
            }
        };
        let (Some(kind), Some(name)) = (text(0), text(1)) else {
            return Ok(Value::Null);
        };
        let ddl = trixdb_dialect_oracle::plsql::try_dbms_metadata_get_ddl(&mut host, &kind, &name, text(2).as_deref())?;
        return Ok(Value::Varchar(ddl));
    }
    let result = trixdb_dialect_oracle::plsql::call_function_with_host(&mut host, qualified, args);
    // Lines a function wrote stay even when it failed.
    runtime.rights.output.deliver(host.output);
    result
    }
}

/// A PL/SQL host that can query but not modify, so a function called from SQL
/// cannot change the data its own statement is reading.
struct ReadOnlyHost<'a> {
    runtime: &'a ScalarSubqueryRuntime,
    txn: &'a trixdb_storage::Transaction,
    output: DbmsOutputBuffer,
    /// The rights of the unit running now, innermost last; the first is the
    /// calling statement's. Each unit's SQL is checked against its own, and
    /// its names resolve in the schema of its frame.
    frames: crate::rights::Frames,
}

impl PlsqlHost for ReadOnlyHost<'_> {
    fn numbered_binds(&self) -> bool {
        self.frames
            .config(&self.runtime.config)
            .semantics()
            .numbered_binds
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        // The SQL of a stored function parses and binds under the running
        // definition's language/schema context, independent of the caller's
        // dialect (G13.B/C).
        let frame = Arc::clone(self.frames.current());
        let config = self.frames.config(&self.runtime.config);
        let parsed = crate::parser::parse_statement(sql, config.dialect)?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::DmlInQuery);
        };
        // The SQL of a stored function is checked against the rights of the
        // function's owner, on the security view of the calling statement.
        frame
            .rights
            .check_statement(&frame.security, &parsed, &config)?;
        let ctx = ReadContext {
            txn: self.txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &config,
            binds,
            layout: &parsed.bind_layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: None,
            outer_used_out: None,
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: frame,
            slots: None,
        };
        crate::planner::collect_planned(query, &ctx)
    }

    fn execute_sql(&mut self, _sql: &str, _binds: &[Value]) -> Result<u64, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn execute_returning(&mut self, _sql: &str, _binds: &[Value]) -> Result<Vec<Row>, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.runtime.cancel.check()
    }

    fn schema_name(&self) -> &str {
        self.frames.schema(&self.runtime.config.schema)
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(resolve_callable(
            &self.runtime.catalog,
            self.frames.schema(&self.runtime.config.schema),
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(&mut self, unit: &UnitIdentity) -> Result<(), DbError> {
        self.frames.enter(unit)
    }

    fn leave_routine(&mut self) {
        self.frames.leave();
    }

    fn note_origin(&mut self, frame: trixdb_core::DefinitionFrame) {
        self.runtime.rights.output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.runtime.rights.output.clear_origin();
    }
}
