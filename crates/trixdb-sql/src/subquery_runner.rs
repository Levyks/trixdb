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

use crate::routine::GET_DDL;
use trixdb_compiler_port::dml::{
    DmlEvaluatorRequest, DmlSourcePlan, DmlSourceQuery, DmlSourceRows, DmlSubqueryEval,
    DmlSubqueryPlan, SourceQuery,
};
use trixdb_compiler_port::procedure::{
    HostOutcome, MaterializedCursor, OutputBuffer, ProceduralHost, StoredCode, UnitIdentity,
    resolve_callable,
};
use trixdb_compiler_port::{
    Command, CompileInput, QueryContext, QueryOutput, Statement, StatementAction,
};
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_engine::dml::contains_subquery_marker;

use crate::dialect::BindConfig;
use crate::frontend::expr_bind::ScalarSubqueryCapture;
use crate::frontend_compiler::ScalarSubquerySpec;
use crate::frontend_compiler::subquery::PlannedSubqueryCapture;
use crate::frontend_compiler::subquery::build_subquery_specs;
use crate::frontend_compiler::{
    QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage, drain,
    plan_query_with_column_usage,
};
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
    pub layout: crate::frontend::bind::BindLayout,
    pub cancel: trixdb_core::cancel::Cancel,
    /// The rights stored functions this statement calls run under.
    pub(crate) rights: std::sync::Arc<crate::rights::RightsContext>,
    /// Session values shared by every evaluation of the statement.
    pub(crate) slots: trixdb_ir::RuntimeSlotFrame,
    /// Values of the blocks around the one whose rows drive the evaluation.
    pub(crate) enclosing: Vec<Value>,
    /// Recursive `WITH` results the statement can name.
    pub(crate) cte_rows: Vec<crate::frontend_compiler::CteRows>,
    /// Engine service for MySQL stored functions that may change data.
    pub(crate) routine_host: Option<std::sync::Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
    /// The statement's plan counters, which the subquery's reads add to.
    pub(crate) instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
    pub(crate) for_update: Option<trixdb_executor::ForUpdateRuntime>,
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
        enclosing: crate::frontend_compiler::outer_values(ctx).to_vec(),
        cte_rows: ctx.cte_rows.to_vec(),
        routine_host: ctx.routine_host.clone(),
        instr: ctx.instr.clone(),
        for_update: ctx
            .for_update
            .as_ref()
            .filter(|lock| lock.implicit_shared)
            .cloned(),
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
        let outer_values = std::sync::Arc::new(
            spec.outer_scope
                .outer_values(&row.values, &self.runtime.enclosing),
        );
        let ctx = ReadContext {
            subquery_outer: Some((std::sync::Arc::clone(&spec.outer_scope), Some(outer_values))),
            ..self.runtime.read(txn)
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
        // Direct probes borrow the outer row when it already contains the
        // complete scope. Nested scopes and general plans need owned values.
        let width = spec.outer_scope.nearest_width();
        let outer_values = match row.values.get(..width) {
            Some(values) if self.runtime.enclosing.is_empty() => std::borrow::Cow::Borrowed(values),
            _ => std::borrow::Cow::Owned(
                spec.outer_scope
                    .outer_values(&row.values, &self.runtime.enclosing),
            ),
        };
        if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.runtime.catalog.generation()
            && let Some((_, rows)) = crate::frontend_compiler::direct::execute_with_outer(
                simple,
                txn,
                &self.runtime.frozen,
                &self.runtime.catalog,
                self.runtime.config.as_ref(),
                &self.runtime.binds,
                Some(outer_values.as_ref()),
                if spec.first_row_only {
                    Some(1)
                } else {
                    Some(2)
                },
                self.runtime.instr.as_deref(),
                &self.runtime.cancel,
            )?
        {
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
        let ctx = ReadContext {
            subquery_outer: Some((
                std::sync::Arc::clone(&spec.outer_scope),
                Some(Arc::new(outer_values.into_owned())),
            )),
            ..self.runtime.read(txn)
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
    /// The statement's own read, over `txn` for partition metadata.
    fn read<'a>(&'a self, txn: &'a Transaction) -> ReadContext<'a, 'a> {
        ReadContext {
            storage: Some(self.storage.clone()),
            catalog_pin: Some(self.catalog.clone()),
            slots: Some(&self.slots),
            cte_rows: &self.cte_rows,
            instr: self.instr.clone(),
            for_update: self.for_update.clone(),
            ..ReadContext::new(
                txn,
                &self.frozen,
                &self.catalog,
                self.config.as_ref(),
                (&self.binds, &self.layout),
                self.rights.clone(),
                self.cancel.clone(),
            )
        }
    }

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
            output: OutputBuffer::new(),
            frames: crate::rights::Frames::new(runtime.rights.sql_call()?),
            conditions: Vec::new(),
            row_count: -1,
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
            let ddl = crate::dialect::oracle::plsql::try_dbms_metadata_get_ddl(
                &mut host,
                &kind,
                &name,
                text(2).as_deref(),
            )?;
            return Ok(Value::Varchar(ddl));
        }
        let code =
            crate::stored::resolve_function(&runtime.catalog, runtime.config.schema(), qualified);
        let mysql = code
            .as_ref()
            .filter(|code| code.unit().creation.dialect == trixdb_core::Dialect::MySql)
            .map(|code| code.unit().clone());
        if let (Some(service), Some(code)) = (&runtime.routine_host, code.clone())
            && mysql.is_some()
        {
            return service.call_function(code, qualified, args);
        }
        let result = match mysql {
            Some(unit) => runtime.rights.output.once(&unit, || {
                crate::stored::call_function(&mut host, code, qualified, args)
            }),
            None => crate::stored::call_function(&mut host, code, qualified, args),
        };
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
    output: OutputBuffer,
    /// The rights of the unit running now, innermost last; the first is the
    /// calling statement's. Each unit's SQL is checked against its own, and
    /// its names resolve in the schema of its frame.
    frames: crate::rights::Frames,
    conditions: Vec<trixdb_compiler_port::diagnostics::Condition>,
    row_count: i64,
}

impl ReadOnlyHost<'_> {
    /// The rows of a query compiled with the function that holds it.
    fn query(
        &self,
        statement: &Arc<Statement>,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        let StatementAction::Compiled(source) = &statement.action else {
            return Err(DbError::DmlInQuery);
        };
        let frame = Arc::clone(self.frames.current());
        let config = self.frames.config_dyn(self.runtime.config.as_ref());
        let instr = Arc::default();
        let rights: Arc<dyn trixdb_ir::PlanRights> =
            crate::rights::as_plan_rights(Arc::clone(&frame));
        let input = CompileInput {
            engine_id: 0,
            catalog: &self.runtime.catalog,
            config: config.as_ref(),
            layout: &statement.layout,
            storage: &self.runtime.storage,
            rights: Arc::clone(&rights),
            instr: &instr,
            notes: Default::default(),
        };
        if frame.rights.is_restricted() {
            frame.rights.check_plan(
                &frame.security,
                &crate::compiler::SqlCompiler,
                &source.access(&input)?,
            )?;
        }
        let Command::Query(program) = source.compile(&input)?.command else {
            return Err(DbError::DmlInQuery);
        };
        let slots = config.capture_runtime_frame();
        let output = program.open(&QueryContext {
            txn: self.txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: config.as_ref(),
            binds,
            layout: &statement.layout,
            instr: Some(instr),
            cancel: self.runtime.cancel.clone(),
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(Arc::clone(&self.runtime.catalog)),
            pending_stat_churn: None,
            for_update: self.runtime.for_update.clone(),
            rights,
            slots: Some(&slots),
            routine_host: None,
        })?;
        match output {
            QueryOutput::Point { schema, row } => Ok((schema.to_vec(), row.into_iter().collect())),
            QueryOutput::Rows { schema, rows } => Ok((schema.to_vec(), rows)),
            QueryOutput::Stream { exec, .. } => trixdb_executor::operators::collect(exec),
            QueryOutput::Planned(planned) if planned.deferred.is_none() => {
                trixdb_executor::operators::collect(planned.exec)
            }
            QueryOutput::Planned(_) => Err(DbError::DmlInQuery),
        }
    }
}

impl ProceduralHost for ReadOnlyHost<'_> {
    fn run(&mut self, statement: &Arc<Statement>, binds: &[Value]) -> Result<HostOutcome, DbError> {
        let (schema, rows) = self.query(statement, binds)?;
        self.conditions.clear();
        self.row_count = -1;
        Ok(HostOutcome::Rows(Box::new(MaterializedCursor::new(
            schema, rows,
        ))))
    }

    fn evaluate(&mut self, query: &Arc<Statement>, binds: &[Value]) -> Result<Value, DbError> {
        let (_, rows) = self.query(query, binds)?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|row| row.values.into_iter().next())
            .unwrap_or(Value::Null))
    }

    fn store_value(
        &mut self,
        value: Value,
        column: &trixdb_catalog::ColumnDef,
    ) -> Result<Value, DbError> {
        let env = self.runtime.slots.env.as_deref();
        if let Some(env) = env {
            env.set_strict_write(env.modes.strict());
        }
        trixdb_rowstore::values::coerce_column(value, column, env)
    }

    fn user_variable(&mut self, name: &str) -> Value {
        self.runtime.config.user_variables().get(name).0
    }

    fn set_user_variable(&mut self, name: &str, value: Value) -> Result<(), DbError> {
        let ty = trixdb_ir::mysql::Ty::of_value(&value);
        self.runtime.config.user_variables().set(name, value, ty);
        Ok(())
    }

    fn set_user_variable_typed(
        &mut self,
        name: &str,
        value: Value,
        ty: trixdb_ir::mysql::Ty,
    ) -> Result<(), DbError> {
        self.runtime.config.user_variables().set(name, value, ty);
        Ok(())
    }

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        self.runtime.config.system_variable(name)
    }

    fn conditions(&self) -> Vec<trixdb_compiler_port::diagnostics::Condition> {
        self.conditions.clone()
    }

    fn set_conditions(&mut self, conditions: Vec<trixdb_compiler_port::diagnostics::Condition>) {
        self.conditions = conditions;
    }

    fn row_count(&self) -> i64 {
        self.row_count
    }

    fn set_row_count(&mut self, rows: i64) {
        self.row_count = rows;
    }

    fn routine_depth(&self, unit: &UnitIdentity) -> usize {
        self.frames.depth(unit)
    }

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
        let parsed = crate::parser::parse_statement(
            sql,
            trixdb_core::Language {
                dialect: config.dialect(),
                release: config.release(),
                modes: config.mysql().modes,
            },
        )?;
        let trixdb_syntax::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::DmlInQuery);
        };
        // The SQL of a stored function is checked against the rights of the
        // function's owner, on the security view of the calling statement.
        if frame.rights.is_restricted() {
            let plan = crate::security::access_plan(&frame.security, &parsed, config.as_ref())?;
            frame
                .rights
                .check_plan(&frame.security, &crate::compiler::SqlCompiler, &plan)?;
        }
        let ctx = ReadContext {
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            for_update: self.runtime.for_update.clone(),
            ..ReadContext::new(
                self.txn,
                &self.runtime.frozen,
                &self.runtime.catalog,
                config.as_ref(),
                (binds, &parsed.bind_layout),
                frame,
                self.runtime.cancel.clone(),
            )
        };
        let (schema, rows, deferred) = drain(crate::frontend_compiler::plan_query(query, &ctx)?)?;
        if deferred.is_some() {
            return Err(DbError::DmlInQuery);
        }
        Ok((schema, rows))
    }

    fn execute_sql(&mut self, _sql: &str, _binds: &[Value]) -> Result<u64, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn execute_returning(&mut self, _sql: &str, _binds: &[Value]) -> Result<Vec<Row>, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn output(&mut self) -> &mut OutputBuffer {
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

    fn package_state(
        &self,
    ) -> Option<std::sync::Arc<trixdb_compiler_port::procedure::PackageState>> {
        self.runtime.config.package_state()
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
    layout: &'a crate::frontend::bind::BindLayout,
    cancel: &'a trixdb_core::cancel::Cancel,
    rights: std::sync::Arc<crate::rights::RightsContext>,
    slots: trixdb_ir::RuntimeSlotFrame,
    routine_host: Option<std::sync::Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
    for_update: Option<trixdb_executor::ForUpdateRuntime>,
    scalar_cache: Vec<Option<Value>>,
    list_cache: Vec<Option<std::sync::Arc<trixdb_ir::expr::MaterializedList>>>,
}

impl<'a> DmlSubqueryEvaluator<'a> {
    fn new(
        captures: &[PlannedSubqueryCapture],
        probe_txn: &Transaction,
        request: DmlEvaluatorRequest<'a>,
    ) -> Result<Self, DbError> {
        let rights = crate::rights::concrete_plan_rights(&request.rights)?;
        let catalog_pin = Arc::clone(request.catalog_pin);
        let specs = build_subquery_specs(
            captures,
            &ReadContext {
                storage: request.storage.cloned(),
                catalog_pin: Some(Arc::clone(&catalog_pin)),
                for_update: request.for_update.clone(),
                ..ReadContext::new(
                    probe_txn,
                    request.frozen,
                    &catalog_pin,
                    request.config,
                    (request.binds, request.layout),
                    rights.clone(),
                    request.cancel.clone(),
                )
            },
        )?
        .0;
        let slots = specs.len();
        Ok(Self {
            specs,
            frozen: request.frozen,
            catalog_pin,
            storage: request.storage,
            config: request.config,
            binds: request.binds,
            layout: request.layout,
            cancel: request.cancel,
            rights,
            slots: request.slots.clone(),
            routine_host: request.routine_host.clone(),
            for_update: request.for_update,
            scalar_cache: vec![None; slots],
            list_cache: vec![None; slots],
        })
    }

    /// The statement's read, for one evaluation over `txn`.
    fn read<'r>(&'r self, txn: &'r Transaction) -> ReadContext<'r, 'r> {
        ReadContext {
            storage: self.storage.cloned(),
            catalog_pin: Some(self.catalog_pin.clone()),
            slots: Some(&self.slots),
            routine_host: self.routine_host.clone(),
            for_update: self.for_update.clone(),
            ..ReadContext::new(
                txn,
                self.frozen,
                &self.catalog_pin,
                self.config,
                (self.binds, self.layout),
                self.rights.clone(),
                self.cancel.clone(),
            )
        }
    }

    fn eval_scalar(&mut self, txn: &Transaction, slot: usize, row: &Row) -> Result<Value, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.scalar_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_values = std::sync::Arc::new(spec.outer_scope.outer_values(&row.values, &[]));
        let val = if let Some(routine) = &spec.routine {
            let ctx = ReadContext {
                subquery_outer: Some((
                    std::sync::Arc::clone(&spec.outer_scope),
                    Some(outer_values),
                )),
                ..self.read(txn)
            };
            let planned = spec.open(&ctx)?;
            let mut exec = planned.exec;
            let first = exec.next_row()?;
            let args = if crate::routine::has_no_args(&spec.query) {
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
                enclosing: Vec::new(),
                cte_rows: Vec::new(),
                routine_host: self.routine_host.clone(),
                instr: None,
                for_update: self.for_update.clone(),
            };
            let value = runtime.call_function(txn, routine, args)?;
            trixdb_ir::value::coerce_value(value, &spec.data_type)?
        } else if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.catalog_pin.generation()
            && let Some((_, rows)) = crate::frontend_compiler::direct::execute_with_outer(
                simple,
                txn,
                self.frozen,
                &self.catalog_pin,
                self.config,
                self.binds,
                Some(&outer_values),
                Some(if spec.first_row_only { 1 } else { 2 }),
                None,
                self.cancel,
            )?
        {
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
            let ctx = ReadContext {
                subquery_outer: Some((
                    std::sync::Arc::clone(&spec.outer_scope),
                    Some(outer_values),
                )),
                ..self.read(txn)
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
    ) -> Result<std::sync::Arc<trixdb_ir::expr::MaterializedList>, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.list_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_values = std::sync::Arc::new(spec.outer_scope.outer_values(&row.values, &[]));
        let ctx = ReadContext {
            subquery_outer: Some((std::sync::Arc::clone(&spec.outer_scope), Some(outer_values))),
            ..self.read(txn)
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
        let values = std::sync::Arc::new(trixdb_ir::expr::MaterializedList::new(
            values,
            if spec.correlated {
                0
            } else {
                self.config.operator_budget_bytes()
            },
        ));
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
        if !contains_subquery_marker(expr) {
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
                test,
                negated,
            } => {
                let ExprKind::ScalarSubquery { slot, .. } = list.node() else {
                    return Err(DbError::Internal("IN subquery marker expected".into()));
                };
                let candidates = self.eval_list(txn, *slot, row)?;
                let needle = if candidates.values().is_empty() {
                    Value::Null
                } else {
                    self.eval(txn, needle_expr, row)?
                };
                // DML's general value comparison orders two strings by their
                // bytes. Other types continue through the normal comparison.
                if *test == trixdb_ir::Quantified::IN
                    && let Some(holds) = candidates.int_contains(&needle)
                {
                    return Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)));
                }
                if *test == trixdb_ir::Quantified::IN
                    && let Some(holds) = candidates
                        .text_contains(trixdb_core::CollationId::UTF8MB4_0900_BIN, &needle)
                {
                    return Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)));
                }
                let holds = test.holds(
                    candidates
                        .values()
                        .iter()
                        .map(|candidate| trixdb_ir::expr::compare_sql_values(&needle, candidate)),
                )?;
                Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)))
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
        if !contains_subquery_marker(&expr) {
            return Ok(expr);
        }
        match expr.node() {
            ExprKind::ScalarSubquery { slot, .. } => {
                let val = self.eval_scalar(txn, *slot, row)?;
                Ok(BoundExpr::literal(val))
            }
            ExprKind::InSubquery { .. } => Ok(BoundExpr::literal(self.eval(txn, &expr, row)?)),
            _ => expr
                .as_ref()
                .try_rebuild(|child| self.substitute_subqueries(txn, child.to_expr(), row)),
        }
    }
}

impl DmlSubqueryEval for DmlSubqueryEvaluator<'_> {
    fn eval(&mut self, txn: &Transaction, expr: &BoundExpr, row: &Row) -> Result<Value, DbError> {
        DmlSubqueryEvaluator::eval(self, txn, expr, row)
    }
}

/// The programs of a query whose rows another statement consumes: one for
/// ordinary reads and one whose every read takes shared locks, as MySQL's do
/// under SERIALIZABLE. `None` inside when the shape depends on the values of an
/// execution.
#[derive(Default)]
struct SourcePrograms {
    plain: std::sync::OnceLock<Option<QueryProgram>>,
    shared_reads: std::sync::OnceLock<Option<QueryProgram>>,
}

impl SourcePrograms {
    fn compiled(&self) -> bool {
        self.plain.get().is_some() || self.shared_reads.get().is_some()
    }

    /// The program this execution runs, compiled by the first that needs it.
    fn get(
        &self,
        ctx: &ReadContext<'_, '_>,
        compile: impl FnOnce() -> Result<Option<QueryProgram>, DbError>,
    ) -> Option<&QueryProgram> {
        let shared_reads = ctx
            .for_update
            .as_ref()
            .is_some_and(|lock| lock.implicit_shared);
        let slot = if shared_reads {
            &self.shared_reads
        } else {
            &self.plain
        };
        let program = match slot.get() {
            Some(program) => program.as_ref(),
            // A template that does not bind may still bind with the values of
            // this execution, which then reports the error it really has.
            None => match compile() {
                Ok(compiled) => slot.get_or_init(|| compiled).as_ref(),
                Err(_) => None,
            },
        };
        program.filter(|program| program.is_current(ctx.catalog.generation()))
    }
}

/// A query whose rows another statement consumes. It is compiled by its first
/// execution and lives as long as the program that holds it, so the cut and
/// the binding context stay the ones it was compiled for.
pub(crate) struct SqlSourceQuery {
    query: trixdb_syntax::ast::Query,
    usage: QueryColumnUsage,
    programs: SourcePrograms,
}

impl std::fmt::Debug for SqlSourceQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlSourceQuery")
            .field("compiled", &self.programs.compiled())
            .finish_non_exhaustive()
    }
}

impl SqlSourceQuery {
    pub(crate) fn new(query: trixdb_syntax::ast::Query, config: &dyn BindConfig) -> Self {
        Self {
            usage: analyze_query_column_usage(&query, config.dialect()),
            query,
            programs: SourcePrograms::default(),
        }
    }

    fn collect(&self, ctx: &ReadContext<'_, '_>) -> Result<DmlSourceRows, DbError> {
        let program = self.programs.get(ctx, || {
            QueryProgram::compile_body(&self.query, ctx, &self.usage)
        });
        drain(match program {
            Some(program) => program.open(ctx)?,
            None => plan_query_with_column_usage(&self.query, ctx, &self.usage)?,
        })
    }

    /// The rows of a query that may not allocate sequence values.
    pub(crate) fn rows(&self, ctx: &ReadContext<'_, '_>) -> Result<Vec<Row>, DbError> {
        match self.collect(ctx)? {
            (_, rows, None) => Ok(rows),
            _ => Err(DbError::Unsupported(
                "sequence values are not supported in a write to a view".into(),
            )),
        }
    }
}

impl DmlSourcePlan for SqlSourceQuery {
    fn plan(&self, request: DmlSourceQuery<'_>) -> Result<DmlSourceRows, DbError> {
        self.collect(&ReadContext {
            storage: request.storage.clone(),
            catalog_pin: request.catalog_pin.clone(),
            for_update: request.for_update.clone(),
            ..ReadContext::new(
                request.txn,
                request.frozen,
                request.catalog,
                request.config,
                (request.binds, request.layout),
                request.rights.clone(),
                request.cancel.clone(),
            )
        })
    }
}

pub(crate) fn source_query(
    query: trixdb_syntax::ast::Query,
    config: &dyn BindConfig,
) -> SourceQuery {
    SourceQuery::new(Arc::new(SqlSourceQuery::new(query, config)))
}

/// The joined physical rows of a multi-table write's table references and
/// WHERE clause, carrying every source table column including hidden ones.
struct JoinSourceQuery {
    from: Vec<trixdb_syntax::ast::TableWithJoins>,
    selection: Option<trixdb_syntax::ast::Expr>,
    usage: crate::frontend_compiler::QueryColumnUsage,
    programs: SourcePrograms,
}

impl std::fmt::Debug for JoinSourceQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinSourceQuery")
            .field("compiled", &self.programs.compiled())
            .finish_non_exhaustive()
    }
}

impl DmlSourcePlan for JoinSourceQuery {
    fn plan(&self, request: DmlSourceQuery<'_>) -> Result<DmlSourceRows, DbError> {
        let ctx = ReadContext {
            storage: request.storage.clone(),
            catalog_pin: request.catalog_pin.clone(),
            for_update: request.for_update.clone(),
            ..ReadContext::new(
                request.txn,
                request.frozen,
                request.catalog,
                request.config,
                (request.binds, request.layout),
                request.rights.clone(),
                request.cancel.clone(),
            )
        };
        let program = self.programs.get(&ctx, || {
            QueryProgram::compile_write_source(
                &self.from,
                self.selection.as_ref(),
                &ctx,
                &self.usage,
            )
        });
        match program {
            Some(program) => drain(program.open(&ctx)?),
            None => crate::frontend_compiler::plan_write_source(
                &self.from,
                self.selection.as_ref(),
                &ctx,
                &self.usage,
            ),
        }
    }
}

pub(crate) fn join_source_query(
    from: Vec<trixdb_syntax::ast::TableWithJoins>,
    selection: Option<trixdb_syntax::ast::Expr>,
) -> SourceQuery {
    SourceQuery::new(Arc::new(JoinSourceQuery {
        from,
        selection,
        usage: crate::frontend_compiler::QueryColumnUsage {
            all_columns: true,
            ..Default::default()
        },
        programs: SourcePrograms::default(),
    }))
}

/// The subqueries one write captured, with their compiled plans.
struct SqlSubqueryPlan {
    captures: Vec<PlannedSubqueryCapture>,
}

impl std::fmt::Debug for SqlSubqueryPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlSubqueryPlan")
            .field("captures", &self.captures.len())
            .finish()
    }
}

impl DmlSubqueryPlan for SqlSubqueryPlan {
    fn open<'a>(
        &self,
        probe_txn: &Transaction,
        request: DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn DmlSubqueryEval + 'a>, DbError> {
        Ok(Box::new(DmlSubqueryEvaluator::new(
            &self.captures,
            probe_txn,
            request,
        )?))
    }
}

pub(crate) fn subquery_plan(
    captures: Vec<ScalarSubqueryCapture>,
) -> Option<Arc<dyn DmlSubqueryPlan>> {
    if captures.is_empty() {
        return None;
    }
    Some(Arc::new(SqlSubqueryPlan {
        captures: captures.into_iter().map(Into::into).collect(),
    }))
}
