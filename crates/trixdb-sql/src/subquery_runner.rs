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

use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_dialect_oracle::plsql::{DbmsOutputBuffer, PlsqlHost, StoredCode, UnitIdentity};
use trixdb_dialect_oracle::routine::{GET_DDL, resolve_callable};

use crate::dialect::BindConfig;
use crate::expr::ScalarSubqueryCapture;
use crate::frontend_compiler::ScalarSubquerySpec;
use crate::frontend_compiler::subquery::PlannedSubqueryCapture;
use crate::frontend_compiler::{ReadContext, analyze_query_column_usage};
use trixdb_ir::SubqueryRunner;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};
use trixdb_storage::{FrozenReadView, Storage, Transaction};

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
    pub config: std::sync::Arc<dyn BindConfig>,
    pub binds: Vec<Value>,
    pub layout: trixdb_frontend_support::bind::BindLayout,
    pub cancel: trixdb_core::cancel::Cancel,
    /// The rights stored functions this statement calls run under.
    pub(crate) rights: std::sync::Arc<crate::rights::RightsContext>,
    /// Session values shared by every evaluation of the statement.
    pub(crate) slots: trixdb_ir::RuntimeSlotFrame,
}

/// Build the executor-facing subquery evaluator for the planner's specs. This
/// is installed on [`ReadContext`] as the engine half of the subquery port.
pub fn build_subquery_runner(
    specs: Vec<std::sync::Arc<ScalarSubquerySpec>>,
    ctx: &crate::frontend_compiler::ReadContext<'_, '_>,
) -> Result<trixdb_ir::expr::SubqueryHandle, DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let rights = crate::rights::concrete_plan_rights(&ctx.rights)?;
    let runtime = ScalarSubqueryRuntime {
        storage,
        catalog: catalog_pin,
        frozen: std::sync::Arc::clone(ctx.frozen),
        config: ctx.config.snapshot(),
        binds: ctx.binds.to_vec(),
        layout: ctx.layout.clone(),
        cancel: ctx.cancel.clone(),
        rights,
        slots: match ctx.slots {
            Some(slots) => slots.clone(),
            None => ctx.config.capture_runtime_frame(),
        },
    };
    let shapes = specs.iter().map(|spec| spec.shape()).collect();
    let (cancel, budget) = (
        runtime.cancel.clone(),
        runtime.config.operator_budget_bytes(),
    );
    let runner = std::sync::Arc::new(AstSubqueryRunner::new(specs, runtime));
    Ok(trixdb_ir::expr::SubqueryHandle(std::sync::Arc::new(
        trixdb_executor::operators::ScalarSubqueryEvaluator::new(shapes, runner, cancel, budget),
    )))
}

/// The engine implementation of the subquery port.
pub(crate) struct AstSubqueryRunner {
    specs: Vec<std::sync::Arc<ScalarSubquerySpec>>,
    runtime: ScalarSubqueryRuntime,
    txn: std::sync::Mutex<Option<trixdb_storage::Transaction>>,
}

impl AstSubqueryRunner {
    pub(crate) fn new(
        specs: Vec<std::sync::Arc<ScalarSubquerySpec>>,
        runtime: ScalarSubqueryRuntime,
    ) -> Self {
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
        let ctx = crate::frontend_compiler::ReadContext {
            txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: self.runtime.config.as_ref(),
            binds: &self.runtime.binds,
            layout: &self.runtime.layout,
            partition_trace: None,
            explain_only: false,
            rights: crate::rights::as_plan_rights(std::sync::Arc::clone(&self.runtime.rights)),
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
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: build_subquery_runner,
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
            let (_, rows) = crate::frontend_compiler::direct::execute_with_outer(
                simple,
                txn,
                &self.runtime.frozen,
                &self.runtime.catalog,
                self.runtime.config.as_ref(),
                &self.runtime.binds,
                Some(&row.values[..outer_len]),
                row_limit,
                &self.runtime.cancel,
            )?;
            return match rows.len() {
                0 => Ok(Value::Null),
                1 if spec.first_row_only => Ok(Value::Int64(1)),
                1 => Ok(rows
                    .into_iter()
                    .next()
                    .unwrap()
                    .values
                    .into_iter()
                    .next()
                    .unwrap_or(Value::Null)),
                _ if spec.first_row_only => Ok(Value::Int64(1)),
                _ => Err(DbError::SingleRowSubqueryMultiRow),
            };
        }
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = crate::frontend_compiler::ReadContext {
            txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: self.runtime.config.as_ref(),
            binds: &self.runtime.binds,
            layout: &self.runtime.layout,
            partition_trace: None,
            explain_only: false,
            rights: crate::rights::as_plan_rights(std::sync::Arc::clone(&self.runtime.rights)),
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
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: build_subquery_runner,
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
            let ddl = trixdb_dialect_oracle::plsql::try_dbms_metadata_get_ddl(
                &mut host,
                &kind,
                &name,
                text(2).as_deref(),
            )?;
            return Ok(Value::Varchar(ddl));
        }
        let result =
            trixdb_dialect_oracle::plsql::call_function_with_host(&mut host, qualified, args);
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
            .config_dyn(self.runtime.config.as_ref())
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
        let config = self.frames.config_dyn(self.runtime.config.as_ref());
        let parsed = crate::parser::parse_statement(sql, config.dialect())?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::DmlInQuery);
        };
        // The SQL of a stored function is checked against the rights of the
        // function's owner, on the security view of the calling statement.
        frame
            .rights
            .check_statement(&frame.security, &parsed, config.as_ref())?;
        let ctx = ReadContext {
            txn: self.txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: config.as_ref(),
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
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: build_subquery_runner,
        };
        crate::frontend_compiler::collect_planned(query, &ctx)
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
        self.frames.schema(self.runtime.config.schema())
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(resolve_callable(
            &self.runtime.catalog,
            self.frames.schema(self.runtime.config.schema()),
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

/// Demand-driven subquery evaluator for DML (`UPDATE`/`DELETE`/`MERGE`).
/// Reuses the statement transaction and a pre-mutation frozen read view so
/// subqueries observe statement-start consistency without needing a side txn.
pub(crate) struct DmlSubqueryEvaluator<'a> {
    specs: Vec<std::sync::Arc<ScalarSubquerySpec>>,
    frozen: &'a std::sync::Arc<FrozenReadView>,
    catalog_pin: std::sync::Arc<crate::catalog::CatalogState>,
    storage: Option<&'a Storage>,
    config: &'a dyn BindConfig,
    binds: &'a [Value],
    layout: &'a trixdb_frontend_support::bind::BindLayout,
    cancel: &'a trixdb_core::cancel::Cancel,
    rights: std::sync::Arc<crate::rights::RightsContext>,
    slots: trixdb_ir::RuntimeSlotFrame,
    scalar_cache: Vec<Option<Value>>,
    list_cache: Vec<Option<Vec<Value>>>,
}

impl<'a> DmlSubqueryEvaluator<'a> {
    /// Plan and collect one source query under a statement read context.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_query(
        txn: &Transaction,
        frozen: &Arc<FrozenReadView>,
        catalog: &crate::catalog::CatalogState,
        config: &dyn BindConfig,
        binds: &[Value],
        layout: &trixdb_frontend_support::bind::BindLayout,
        cancel: trixdb_core::cancel::Cancel,
        rights: Arc<crate::rights::RightsContext>,
        storage: Option<Storage>,
        catalog_pin: Option<Arc<crate::catalog::CatalogState>>,
        query: &sqlparser::ast::Query,
    ) -> Result<crate::frontend_compiler::MaybeDeferredRows, DbError> {
        let ctx = ReadContext {
            txn,
            frozen,
            catalog,
            config,
            binds,
            layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel,
            subquery_outer: None,
            outer_used_out: None,
            storage,
            catalog_pin,
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights,
            slots: None,
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: build_subquery_runner,
        };
        crate::frontend_compiler::collect_planned_maybe_deferred(query, &ctx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_fresh(
        captures: &[ScalarSubqueryCapture],
        probe_txn: &Transaction,
        frozen: &'a std::sync::Arc<FrozenReadView>,
        catalog: &'a crate::catalog::CatalogState,
        storage: Option<&'a Storage>,
        config: &'a dyn BindConfig,
        binds: &'a [Value],
        layout: &'a trixdb_frontend_support::bind::BindLayout,
        cancel: &'a trixdb_core::cancel::Cancel,
        rights: std::sync::Arc<crate::rights::RightsContext>,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<Self, DbError> {
        let wrapped: Vec<_> = captures.iter().cloned().map(Into::into).collect();
        Self::new(
            &wrapped, probe_txn, frozen, catalog, storage, config, binds, layout, cancel, rights,
            slots,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        captures: &[PlannedSubqueryCapture],
        probe_txn: &Transaction,
        frozen: &'a std::sync::Arc<FrozenReadView>,
        catalog: &'a crate::catalog::CatalogState,
        storage: Option<&'a Storage>,
        config: &'a dyn BindConfig,
        binds: &'a [Value],
        layout: &'a trixdb_frontend_support::bind::BindLayout,
        cancel: &'a trixdb_core::cancel::Cancel,
        rights: std::sync::Arc<crate::rights::RightsContext>,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<Self, DbError> {
        let catalog_pin = std::sync::Arc::new(catalog.with_security_of(catalog));
        let mut specs = Vec::with_capacity(captures.len());
        let generation = catalog.generation();
        for capture in captures {
            if let Some(spec) = capture.spec(generation) {
                specs.push(spec);
                continue;
            }
            let routine = trixdb_dialect_oracle::routine::split_marker(&capture.query);
            let routine_name = routine.as_ref().map(|(name, _)| name.clone());
            let effective_query = match &routine {
                Some((_, args)) => args,
                None => &*capture.query,
            };
            let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probe_ctx = ReadContext {
                txn: probe_txn,
                frozen,
                catalog,
                config,
                binds,
                layout,
                partition_trace: None,
                explain_only: true,
                view_path: &[],
                instr: None,
                cancel: cancel.clone(),
                subquery_outer: Some((capture.outer_scope.clone(), None)),
                outer_used_out: Some(used_outer.clone()),
                storage: storage.cloned(),
                catalog_pin: Some(catalog_pin.clone()),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: rights.clone(),
                slots: None,
                virtual_relation: crate::sysrel::open_relation,
                subquery_runner: build_subquery_runner,
            };
            let usage = analyze_query_column_usage(effective_query, config.dialect());
            let probe_logical =
                crate::frontend_compiler::bind::bind_query(effective_query, &probe_ctx, &usage)?;
            // The probe already reported any bind error.
            let program = crate::frontend_compiler::QueryProgram::compile_body(
                effective_query,
                &probe_ctx,
                &usage,
            )
            .ok()
            .flatten()
            .map(std::sync::Arc::new);
            let probe_schema = probe_logical.output_schema;
            if routine.is_none() && !capture.first_row_only && probe_schema.len() != 1 {
                return Err(DbError::SubqueryTooManyColumns {
                    found: probe_schema.len(),
                });
            }
            let data_type = match &routine_name {
                Some(name) => {
                    trixdb_dialect_oracle::routine::return_type(catalog, config.schema(), name)?
                }
                None => probe_schema[0].data_type.clone(),
            };
            let correlated =
                routine.is_some() || used_outer.load(std::sync::atomic::Ordering::Relaxed);
            let simple_plan = if routine.is_some() || capture.list {
                None
            } else {
                program
                    .as_ref()
                    .and_then(|program| program.direct_subquery())
                    .map(std::sync::Arc::new)
            };
            let spec = std::sync::Arc::new(ScalarSubquerySpec {
                routine: routine_name.clone(),
                query: effective_query.clone(),
                outer_scope: capture.outer_scope.clone(),
                data_type,
                correlated,
                first_row_only: capture.first_row_only,
                list: capture.list,
                column_usage: usage,
                program,
                simple_plan,
            });
            capture.keep_spec(generation, &spec);
            specs.push(spec);
        }
        let n = specs.len();
        Ok(Self {
            specs,
            frozen,
            catalog_pin,
            storage,
            config,
            binds,
            layout,
            cancel,
            rights,
            slots: slots.clone(),
            scalar_cache: vec![None; n],
            list_cache: vec![None; n],
        })
    }

    fn eval_scalar(&mut self, txn: &Transaction, slot: usize, row: &Row) -> Result<Value, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.scalar_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let val = if let Some(routine) = &spec.routine {
            let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
            let ctx = ReadContext {
                txn,
                frozen: self.frozen,
                catalog: &self.catalog_pin,
                config: self.config,
                binds: self.binds,
                layout: self.layout,
                partition_trace: None,
                explain_only: false,
                view_path: &[],
                instr: None,
                cancel: self.cancel.clone(),
                subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
                outer_used_out: None,
                storage: self.storage.cloned(),
                catalog_pin: Some(self.catalog_pin.clone()),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: self.rights.clone(),
                slots: Some(&self.slots),
                virtual_relation: crate::sysrel::open_relation,
                subquery_runner: build_subquery_runner,
            };
            let planned = spec.open(&ctx)?;
            let mut exec = planned.exec;
            let first = exec.next_row()?;
            let args = if trixdb_dialect_oracle::routine::has_no_args(&spec.query) {
                Vec::new()
            } else {
                first.map(|r| r.values).unwrap_or_default()
            };
            let runtime = crate::subquery_runner::ScalarSubqueryRuntime {
                storage: self
                    .storage
                    .cloned()
                    .ok_or_else(|| DbError::Internal("routine call without storage".into()))?,
                catalog: std::sync::Arc::clone(&self.catalog_pin),
                frozen: std::sync::Arc::clone(self.frozen),
                config: self.config.snapshot(),
                binds: self.binds.to_vec(),
                layout: self.layout.clone(),
                cancel: self.cancel.clone(),
                rights: self.rights.clone(),
                slots: self.slots.clone(),
            };
            let value = runtime.call_function(txn, routine, args)?;
            trixdb_ir::value::coerce_value(value, &spec.data_type)?
        } else if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.catalog_pin.generation()
        {
            let row_limit = Some(if spec.first_row_only { 1 } else { 2 });
            let (_, rows) = crate::frontend_compiler::direct::execute_with_outer(
                simple,
                txn,
                self.frozen,
                &self.catalog_pin,
                self.config,
                self.binds,
                Some(&row.values[..outer_len]),
                row_limit,
                self.cancel,
            )?;
            match rows.len() {
                0 => Value::Null,
                1 => {
                    if spec.first_row_only {
                        Value::Int64(1)
                    } else {
                        rows.into_iter()
                            .next()
                            .and_then(|r| r.values.into_iter().next())
                            .unwrap_or(Value::Null)
                    }
                }
                _ if spec.first_row_only => Value::Int64(1),
                _ => return Err(DbError::SingleRowSubqueryMultiRow),
            }
        } else {
            let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
            let ctx = ReadContext {
                txn,
                frozen: self.frozen,
                catalog: &self.catalog_pin,
                config: self.config,
                binds: self.binds,
                layout: self.layout,
                partition_trace: None,
                explain_only: false,
                view_path: &[],
                instr: None,
                cancel: self.cancel.clone(),
                subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
                outer_used_out: None,
                storage: self.storage.cloned(),
                catalog_pin: Some(self.catalog_pin.clone()),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: self.rights.clone(),
                slots: None,
                virtual_relation: crate::sysrel::open_relation,
                subquery_runner: build_subquery_runner,
            };
            let planned = spec.open(&ctx)?;
            let mut exec = planned.exec;
            let first = exec.next_row()?;
            if let Some(first_row) = first {
                if spec.first_row_only {
                    Value::Int64(1)
                } else if exec.next_row()?.is_some() {
                    return Err(DbError::SingleRowSubqueryMultiRow);
                } else {
                    first_row.values.into_iter().next().unwrap_or(Value::Null)
                }
            } else {
                Value::Null
            }
        };
        if !self.specs[slot].correlated {
            self.scalar_cache[slot] = Some(val.clone());
        }
        Ok(val)
    }

    fn eval_list(
        &mut self,
        txn: &Transaction,
        slot: usize,
        row: &Row,
    ) -> Result<Vec<Value>, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.list_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let ctx = ReadContext {
            txn,
            frozen: self.frozen,
            catalog: &self.catalog_pin,
            config: self.config,
            binds: self.binds,
            layout: self.layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.cancel.clone(),
            subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
            outer_used_out: None,
            storage: self.storage.cloned(),
            catalog_pin: Some(self.catalog_pin.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: self.rights.clone(),
            slots: None,
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: build_subquery_runner,
        };
        let planned = spec.open(&ctx)?;
        let mut limits = trixdb_executor::operators::OperatorLimits::new(
            self.cancel.clone(),
            self.config.operator_budget_bytes(),
        );
        let mut exec = planned.exec;
        let mut values = Vec::new();
        while let Some(r) = exec.next_row()? {
            limits.poll_cancel(values.len() as u64)?;
            limits.charge_workspace(
                trixdb_executor::operators::estimate_row_bytes(&r),
                "IN subquery",
            )?;
            values.push(r.values.into_iter().next().unwrap_or(Value::Null));
        }
        if !self.specs[slot].correlated {
            self.list_cache[slot] = Some(values.clone());
        }
        Ok(values)
    }

    pub(crate) fn eval<'e>(
        &mut self,
        txn: &Transaction,
        expr: impl Into<ExprRef<'e>>,
        row: &Row,
    ) -> Result<Value, DbError> {
        let expr = expr.into();
        if !crate::dml::contains_subquery_marker(expr) {
            return expr.eval(row);
        }
        match expr.node() {
            ExprKind::ScalarSubquery { slot, .. } => self.eval_scalar(txn, *slot, row),
            ExprKind::IsNull { expr, negated } => {
                let value = self.eval(txn, expr, row)?;
                Ok(Value::Bool(if *negated {
                    !value.is_null()
                } else {
                    value.is_null()
                }))
            }
            ExprKind::InSubquery {
                expr: needle_expr,
                list,
                negated,
            } => {
                let ExprKind::ScalarSubquery { slot, .. } = list.node() else {
                    return Err(DbError::Internal("IN subquery marker expected".into()));
                };
                let candidates = self.eval_list(txn, *slot, row)?;
                if candidates.is_empty() {
                    return Ok(Value::Bool(*negated));
                }
                let needle = self.eval(txn, needle_expr, row)?;
                let mut saw_null = needle.is_null();
                for candidate in &candidates {
                    match trixdb_ir::expr::compare_sql_values(&needle, candidate)? {
                        Some(std::cmp::Ordering::Equal) => return Ok(Value::Bool(!*negated)),
                        None => saw_null = true,
                        _ => {}
                    }
                }
                Ok(if saw_null {
                    Value::Null
                } else {
                    Value::Bool(*negated)
                })
            }
            ExprKind::Binary {
                left,
                op: trixdb_ir::BinaryOp::And,
                right,
            } => {
                let l = self.eval(txn, left, row)?;
                if l.truthy() == Some(false) {
                    return Ok(Value::Bool(false));
                }
                let r = self.eval(txn, right, row)?;
                match (l.truthy(), r.truthy()) {
                    (Some(true), Some(true)) => Ok(Value::Bool(true)),
                    (Some(false), _) | (_, Some(false)) => Ok(Value::Bool(false)),
                    _ => Ok(Value::Null),
                }
            }
            ExprKind::Binary {
                left,
                op: trixdb_ir::BinaryOp::Or,
                right,
            } => {
                let l = self.eval(txn, left, row)?;
                if l.truthy() == Some(true) {
                    return Ok(Value::Bool(true));
                }
                let r = self.eval(txn, right, row)?;
                match (l.truthy(), r.truthy()) {
                    (Some(true), _) | (_, Some(true)) => Ok(Value::Bool(true)),
                    (Some(false), Some(false)) => Ok(Value::Bool(false)),
                    _ => Ok(Value::Null),
                }
            }
            ExprKind::Case {
                operand,
                conditions,
                else_result,
            } => {
                let lhs = operand.map(|op| self.eval(txn, op, row)).transpose()?;
                for (cond, res) in conditions.iter() {
                    let matched = match &lhs {
                        Some(l) => {
                            let rhs = self.eval(txn, cond, row)?;
                            trixdb_ir::expr::compare_sql_values(l, &rhs)?
                                == Some(std::cmp::Ordering::Equal)
                        }
                        None => self.eval(txn, cond, row)?.truthy() == Some(true),
                    };
                    if matched {
                        return self.eval(txn, res, row);
                    }
                }
                match else_result {
                    Some(e) => self.eval(txn, e, row),
                    None => Ok(Value::Null),
                }
            }
            _ => {
                let rewritten = self.substitute_subqueries(txn, expr.to_expr(), row)?;
                rewritten.eval(row)
            }
        }
    }

    fn substitute_subqueries(
        &mut self,
        txn: &Transaction,
        expr: BoundExpr,
        row: &Row,
    ) -> Result<BoundExpr, DbError> {
        if !crate::dml::contains_subquery_marker(&expr) {
            return Ok(expr);
        }
        match expr.node() {
            ExprKind::ScalarSubquery { slot, .. } => {
                let val = self.eval_scalar(txn, *slot, row)?;
                Ok(BoundExpr::literal(val))
            }
            ExprKind::InSubquery {
                expr: needle,
                list,
                negated,
            } => {
                let ExprKind::ScalarSubquery { slot, .. } = list.node() else {
                    return Err(DbError::Internal("IN subquery marker expected".into()));
                };
                let needle = self.substitute_subqueries(txn, needle.to_expr(), row)?;
                let vals = self.eval_list(txn, *slot, row)?;
                Ok(BoundExpr::in_list(
                    needle,
                    vals.into_iter().map(BoundExpr::literal).collect(),
                    *negated,
                ))
            }
            _ => expr
                .as_ref()
                .try_rebuild(|child| self.substitute_subqueries(txn, child.to_expr(), row)),
        }
    }
}

impl crate::dml::DmlSubqueryEval for DmlSubqueryEvaluator<'_> {
    fn eval(
        &mut self,
        txn: &Transaction,
        expr: &trixdb_ir::expr::BoundExpr,
        row: &Row,
    ) -> Result<Value, DbError> {
        DmlSubqueryEvaluator::eval(self, txn, expr, row)
    }
}

/// Engine execution services for the DML pipeline: rights frame for nested
/// stored code and definition notes, source-query planning, and subquery
/// evaluators opened against the statement's frozen read view.
pub(crate) struct EngineDmlHost {
    rights: Arc<crate::rights::RightsContext>,
}

impl EngineDmlHost {
    pub(crate) fn new(rights: Arc<crate::rights::RightsContext>) -> Self {
        Self { rights }
    }
}

impl crate::dml::DmlSubqueryHost for EngineDmlHost {
    fn notes(&self) -> &dyn trixdb_frontend_support::DefinitionNotes {
        &*self.rights.output
    }

    fn plan_query(
        &self,
        request: crate::dml::DmlSourceQuery<'_>,
    ) -> Result<crate::dml::DmlSourceRows, DbError> {
        DmlSubqueryEvaluator::plan_query(
            request.txn,
            request.frozen,
            request.catalog,
            request.config,
            request.binds,
            request.layout,
            request.cancel,
            self.rights.clone(),
            request.storage,
            request.catalog_pin,
            request.query.ast(),
        )
    }

    fn open_fresh<'a>(
        &self,
        captures: &[ScalarSubqueryCapture],
        probe_txn: &Transaction,
        request: crate::dml::DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn crate::dml::DmlSubqueryEval + 'a>, DbError> {
        let evaluator = DmlSubqueryEvaluator::new_fresh(
            captures,
            probe_txn,
            request.frozen,
            request.catalog,
            request.storage,
            request.config,
            request.binds,
            request.layout,
            request.cancel,
            self.rights.clone(),
            request.slots,
        )?;
        Ok(Box::new(evaluator))
    }

    fn open_cached<'a>(
        &self,
        program: &dyn crate::dml::DmlWriteProgram,
        probe_txn: &Transaction,
        request: crate::dml::DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn crate::dml::DmlSubqueryEval + 'a>, DbError> {
        let program = program
            .as_any()
            .downcast_ref::<crate::mutation_program::WriteProgram>()
            .ok_or_else(|| DbError::Internal("write program is not engine-owned".into()))?;
        let evaluator = DmlSubqueryEvaluator::new(
            program.captures(),
            probe_txn,
            request.frozen,
            request.catalog,
            request.storage,
            request.config,
            request.binds,
            request.layout,
            request.cancel,
            self.rights.clone(),
            request.slots,
        )?;
        Ok(Box::new(evaluator))
    }
}
