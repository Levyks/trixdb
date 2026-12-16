//! Direct and prepared statement execution paths.

use crate::dialect::BindConfig as _;
use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use super::*;
use crate::config::LanguageState;
use crate::frontend_compiler::direct::DirectPlan;
use crate::frontend_compiler::{
    QueryColumnUsage, QueryProgram, ReadContext, plan_query, plan_query_with_column_usage,
};
use crate::mutation_program::WriteProgramSlot;
use crate::parser::ParsedStatement;

/// Completed non-streaming statement output: either materialized rows
/// (the simple fast path and sequence-deferred projections) or a mutation
/// count. Crate-private â€” the public surface is `prepared::Outcome`.
pub(super) type PreparedExecution<'b> = (
    Arc<str>,
    Arc<ParsedStatement>,
    std::borrow::Cow<'b, [Value]>,
    Arc<WriteProgramSlot>,
);

pub(super) type PreparedParse = (Arc<str>, Arc<ParsedStatement>, Arc<WriteProgramSlot>);

pub(crate) enum DoneOutput {
    Rows {
        schema: Vec<ColumnMeta>,
        rows: Vec<Row>,
    },
    Affected(u64),
    /// Mutation completion carrying matched/changed counts when the
    /// frontend distinguishes them (G17.C).
    Write {
        affected: u64,
        matched: Option<u64>,
        changed: Option<u64>,
    },
}

pub(crate) enum StatementOutput {
    Done(DoneOutput),
    Stream {
        cancel: Option<crate::prepared::CursorCancelGuard>,
        exec: Box<dyn trixdb_executor::operators::Executor>,
        schema: Vec<trixdb_core::ColumnMeta>,
    },
}

/// Query artifacts a prepared handle compiled once; the caller has already
/// validated that they belong to the current generation.
#[derive(Default)]
pub(crate) struct Precompiled {
    pub(crate) usage: Option<Arc<QueryColumnUsage>>,
    pub(crate) plan: Option<Arc<DirectPlan>>,
    pub(crate) program: Option<Arc<QueryProgram>>,
    /// Prepared-handle validity proof rechecked against the statement's
    /// actual pinned cut immediately before effects (G05.B).
    pub(crate) validity: Option<trixdb_ir::Validity>,
}

pub(crate) struct PreparedQuery<'a> {
    pub(crate) column_usage: Option<&'a QueryColumnUsage>,
    pub(crate) simple_plan: Option<Arc<DirectPlan>>,
    pub(crate) query_program: Option<Arc<QueryProgram>>,
    pub(crate) compile_program: bool,
    pub(crate) compiled_program_out: &'a mut Option<Option<Arc<QueryProgram>>>,
    pub(crate) instr: &'a std::sync::Arc<crate::controls::PlanInstrumentation>,
}

impl PreparedQuery<'_> {
    /// Operators for one execution of `query`: opened from the compiled
    /// program when one applies to this catalog cut, compiling it first if
    /// this statement's cache entry asks for one, otherwise planned from the
    /// syntax tree.
    pub(super) fn plan(
        self,
        query: &sqlparser::ast::Query,
        ctx: &ReadContext<'_, '_>,
    ) -> Result<trixdb_executor::PlannedQuery, DbError> {
        let generation = ctx.catalog.generation();
        if let Some(program) = self
            .query_program
            .as_ref()
            .filter(|program| program.is_current(generation))
        {
            return program.open(ctx);
        }
        let Some(usage) = self.column_usage else {
            return plan_query(query, ctx);
        };
        if self.compile_program {
            let compiled = QueryProgram::compile(query, ctx, usage)?.map(Arc::new);
            *self.compiled_program_out = Some(compiled.clone());
            if let Some(program) = compiled {
                return program.open(ctx);
            }
        }
        plan_query_with_column_usage(query, ctx, usage)
    }
}

/// Immutable execution environment for one statement (C3): engine handle,
/// session configuration and the transaction-pinned catalog cut.
pub(crate) struct StatementEnv<'a> {
    pub(crate) engine: &'a Engine,
    pub(crate) config: &'a LanguageState,
    pub(crate) catalog: &'a crate::catalog::CatalogState,
    /// The pinned catalog cut as an Arc: scalar-subquery evaluation operators
    /// are 'static and capture this for runtime re-planning.
    pub(crate) catalog_pin: &'a std::sync::Arc<crate::catalog::CatalogState>,
    /// Cooperative cancellation token of the executing statement, threaded
    /// into scan and blocking operators.
    pub(crate) cancel: trixdb_core::cancel::Cancel,
    /// Uncommitted table churn in this transaction, visible only to the owning session.
    pub(crate) pending_stat_churn: &'a std::collections::BTreeMap<u32, u64>,
    pub(crate) read_committed: bool,
    pub(crate) snapshot_seq: u64,
    pub(crate) rc_retry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Nesting of trigger bodies that issued DML which fired further triggers.
    pub(crate) trigger_depth: std::cell::Cell<usize>,
    /// Zero-based row the statement's own DML loop was processing when it
    /// failed; fresh for every attempt.
    pub(crate) fault_row: std::cell::Cell<Option<u64>>,
    /// Session values captured once for this statement. Nested statements
    /// receive their own frame.
    pub(crate) slots: &'a trixdb_ir::RuntimeSlotFrame,
    /// Session state that nested executions of this statement add to.
    pub(crate) nested: &'a std::cell::RefCell<NestedState>,
}

/// What trigger bodies share with the statement that fired them (G13.C): the
/// `DBMS_OUTPUT` buffer and `CURRVAL` state, handed from each nested frame to
/// the next and merged into the session when the statement ends.
#[derive(Default)]
pub(crate) struct NestedState {
    output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    /// `CURRVAL` as the session had it when the statement started.
    pub(super) seeded: std::collections::HashMap<u32, i64>,
    /// Present when the caller of the running statement wants its `RETURNING`
    /// rows, which it then holds.
    pub(super) returning: Option<Vec<Row>>,
    /// Descriptors of those rows.
    pub(super) returning_schema: Vec<ColumnMeta>,
    /// Tables whose row-level trigger is currently running; a nested body
    /// may not read them (ORA-04091).
    pub(super) mutating_tables: Vec<(String, String)>,
}

impl NestedState {
    pub(super) fn seeded(session: &trixdb_executor::seqproj::SequenceCurrval) -> Self {
        let mut state = Self::default();
        state.seeded.clone_from(session);
        state.sequence_currval.clone_from(session);
        state
    }

    /// Apply what nested executions produced; sequences they did not move keep
    /// the value the statement itself left in the session.
    pub(super) fn merge_into(
        self,
        output: &mut trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
        currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) {
        output.absorb(self.output);
        for (sequence, value) in self.sequence_currval.iter() {
            if self.seeded.get(sequence) != Some(value) {
                currval.insert(*sequence, *value);
            }
        }
    }
}

impl<'a> StatementEnv<'a> {
    /// The same environment with another session configuration (the schema of
    /// a stored unit's frame). The trigger nesting depth carries over.
    pub(super) fn with_config<'b>(&'b self, config: &'b LanguageState) -> StatementEnv<'b> {
        StatementEnv {
            engine: self.engine,
            config,
            catalog: self.catalog,
            catalog_pin: self.catalog_pin,
            cancel: self.cancel.clone(),
            pending_stat_churn: self.pending_stat_churn,
            read_committed: self.read_committed,
            snapshot_seq: self.snapshot_seq,
            rc_retry: std::sync::Arc::clone(&self.rc_retry),
            trigger_depth: std::cell::Cell::new(self.trigger_depth.get()),
            fault_row: std::cell::Cell::new(None),
            slots: self.slots,
            nested: self.nested,
        }
    }
}

/// Runs trigger bodies for one statement: each body's SQL executes through
/// [`Session::execute_statement`] in the triggering statement's transaction.
pub(super) struct SessionTriggers<'a, 'e> {
    pub(super) env: &'a StatementEnv<'e>,
    /// The parent statement's authorization; nested statements derive theirs
    /// from it.
    pub(super) authorized: &'a Authorized<'a>,
}

impl crate::dml::DmlTriggerHost for SessionTriggers<'_, '_> {
    fn table_triggers<'t>(
        &'t self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
    ) -> Result<Option<Box<dyn crate::dml::DmlTableTriggers + 't>>, DbError> {
        crate::trigger::table_triggers(
            self,
            crate::trigger_compiler::compiler(),
            catalog,
            table,
        )
    }
}

impl crate::trigger::TriggerDriver for SessionTriggers<'_, '_> {
    fn observe_sequences(&self, allocated: std::collections::HashMap<u32, i64>) {
        let mut nested = self.env.nested.borrow_mut();
        for (sequence, value) in allocated {
            nested.sequence_currval.insert(sequence, value);
        }
    }

    fn run(
        &self,
        txn: &mut Transaction,
        unit: &crate::catalog::ProgramUnitDef,
        trigger: &trixdb_compiler_port::CompiledTrigger,
        event: trixdb_compiler_port::TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError> {
        const MAX_DEPTH: usize = 32;
        let depth = self.env.trigger_depth.get();
        if depth >= MAX_DEPTH {
            return Err(DbError::Rule(trixdb_core::Rule::RecursionDepth(
                MAX_DEPTH as u32,
            )));
        }
        self.env.trigger_depth.set(depth + 1);
        // A trigger body always runs with the rights of the schema that owns
        // the trigger, in the language it was created in, on the security view
        // of the firing statement. Session restrictions carry over.
        let frame =
            self.authorized
                .context()
                .trigger_frame(&unit.schema, unit.owner_id, &unit.creation);
        let (output, sequence_currval) = {
            let mut nested = self.env.nested.borrow_mut();
            (
                std::mem::take(&mut nested.output),
                std::mem::take(&mut nested.sequence_currval),
            )
        };
        let mut host = TriggerHost {
            env: self.env,
            authorized: self.authorized,
            frames: crate::rights::Frames::new(frame),
            txn,
            sequence_currval,
            output,
            instr: Arc::new(crate::controls::PlanInstrumentation::new()),
        };
        let header = trigger.header.clone();
        let dialect_compiled = crate::trigger_compiler::dialect_compiled(trigger)
            .ok_or_else(|| DbError::Internal("trigger program is not an Oracle trigger".into()))?;
        let definition = format!("{}.{}", unit.schema, unit.name);
        let mutating = (header.for_each_row
            && header.timing != trixdb_compiler_port::TriggerTiming::InsteadOf)
            .then(|| {
                let (schema, table) = match header.table.as_slice() {
                    [table] => (unit.creation.schema.clone(), table.clone()),
                    [schema, table] => (schema.clone(), table.clone()),
                    _ => return None,
                };
                let (schema, table) = self.env.catalog.resolve_object_name(&schema, &table);
                Some((schema, table))
            })
            .flatten();
        if let Some(pair) = &mutating {
            self.env
                .nested
                .borrow_mut()
                .mutating_tables
                .push(pair.clone());
        }
        let result = trixdb_dialect_oracle::plsql::run_compiled_trigger(
            &mut host,
            dialect_compiled,
            crate::trigger_compiler::dialect_event(event),
            old,
            new,
            (&definition, &unit.source),
        );
        if mutating.is_some() {
            self.env.nested.borrow_mut().mutating_tables.pop();
        }
        {
            let mut nested = self.env.nested.borrow_mut();
            nested.output = host.output;
            nested.sequence_currval = host.sequence_currval;
        }
        self.env.trigger_depth.set(depth);
        // The outer caller learns which definition failed.
        result.map_err(|error| {
            trixdb_dialect_oracle::plsql::with_definition_cause(error, &unit.schema, &unit.name)
        })
    }
}

/// The SQL a trigger body issues runs as nested statements of the same transaction.
pub(super) struct TriggerHost<'a, 'e> {
    env: &'a StatementEnv<'e>,
    authorized: &'a Authorized<'a>,
    /// The rights of the unit running now, innermost last: the trigger's
    /// owner, then the owner of each stored unit its body calls. They also
    /// decide the schema the body's names resolve in.
    frames: crate::rights::Frames,
    txn: &'a mut Transaction,
    sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    instr: Arc<crate::controls::PlanInstrumentation>,
}

impl TriggerHost<'_, '_> {
    fn run(&mut self, sql: &str, binds: &[Value]) -> Result<StatementOutput, DbError> {
        // Trigger bodies parse and bind in the language they were created in
        // and resolve names in the frame's schema, whatever dialect the firing
        // session speaks (G13.B/C).
        let def_config = self.frames.config(self.env.config).into_owned();
        let parsed = crate::parser::parse_statement(sql, def_config.dialect)?;
        let mutating = self.env.nested.borrow().mutating_tables.clone();
        if !mutating.is_empty() {
            let mut offending = None;
            let _ = sqlparser::ast::visit_relations(&parsed.statement, |name| {
                let Ok(parts) = crate::parser::object_name_parts(name, &def_config) else {
                    return std::ops::ControlFlow::<()>::Continue(());
                };
                let (schema, table) = crate::dialect::resolve_schema_name(&parts, &def_config);
                let (schema, table) = self.env.catalog.resolve_object_name(&schema, &table);
                if mutating.iter().any(|(s, t)| *s == schema && *t == table) {
                    offending = Some(format!("{schema}.{table}"));
                    return std::ops::ControlFlow::Break(());
                }
                std::ops::ControlFlow::Continue(())
            });
            if let Some(table) = offending {
                return Err(DbError::Rule(trixdb_core::Rule::MutatingTable(table)));
            }
        }
        let nested = Authorized::authorize_nested(
            self.authorized,
            self.frames.current(),
            &def_config,
            &parsed,
        )?;
        let nested_slots = def_config.capture_runtime_frame();
        let def_env = StatementEnv {
            engine: self.env.engine,
            config: &def_config,
            catalog: self.env.catalog,
            catalog_pin: self.env.catalog_pin,
            cancel: self.env.cancel.clone(),
            pending_stat_churn: self.env.pending_stat_churn,
            read_committed: self.env.read_committed,
            snapshot_seq: self.env.snapshot_seq,
            rc_retry: std::sync::Arc::clone(&self.env.rc_retry),
            trigger_depth: std::cell::Cell::new(self.env.trigger_depth.get()),
            fault_row: std::cell::Cell::new(None),
            slots: &nested_slots,
            nested: self.env.nested,
        };
        let mut compiled = None;
        let mut churn = Vec::new();
        // Triggers this statement fires continue from this body's state.
        let before = {
            let mut nested = self.env.nested.borrow_mut();
            nested.output = std::mem::take(&mut self.output);
            nested.sequence_currval.clone_from(&self.sequence_currval);
            nested.sequence_currval.clone()
        };
        let nested_write_program = WriteProgramSlot::default();
        let executed = Session::execute_statement(
            &def_env,
            &nested,
            &mut *self.txn,
            &mut self.sequence_currval,
            &parsed,
            binds,
            &nested_write_program,
            PreparedQuery {
                column_usage: None,
                simple_plan: None,
                query_program: None,
                compile_program: false,
                compiled_program_out: &mut compiled,
                instr: &self.instr,
            },
            &mut churn,
        );
        {
            let mut nested = self.env.nested.borrow_mut();
            self.output = std::mem::take(&mut nested.output);
            for (sequence, value) in nested.sequence_currval.iter() {
                if before.get(sequence) != Some(value) {
                    self.sequence_currval.insert(*sequence, *value);
                }
            }
        }
        let (output, _) = executed?;
        Ok(output)
    }
}

impl trixdb_dialect_oracle::plsql::PlsqlHost for TriggerHost<'_, '_> {
    fn numbered_binds(&self) -> bool {
        self.frames
            .config(self.env.config)
            .semantics()
            .numbered_binds
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        match self.run(sql, binds)? {
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => Ok((schema, rows)),
            StatementOutput::Done(DoneOutput::Affected(_) | DoneOutput::Write { .. }) => {
                Ok((Vec::new(), Vec::new()))
            }
            StatementOutput::Stream {
                mut exec, schema, ..
            } => {
                let mut rows = Vec::new();
                while let Some(row) = exec.next_row()? {
                    rows.push(row);
                }
                Ok((schema, rows))
            }
        }
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        match self.run(sql, binds)? {
            StatementOutput::Done(DoneOutput::Affected(n)) => Ok(n),
            StatementOutput::Done(DoneOutput::Write { affected, .. }) => Ok(affected),
            StatementOutput::Done(DoneOutput::Rows { rows, .. }) => Ok(rows.len() as u64),
            StatementOutput::Stream { mut exec, .. } => {
                let mut n = 0;
                while exec.next_row()?.is_some() {
                    n += 1;
                }
                Ok(n)
            }
        }
    }

    fn execute_returning(&mut self, sql: &str, binds: &[Value]) -> Result<Vec<Row>, DbError> {
        let outer = self.env.nested.borrow_mut().returning.replace(Vec::new());
        let executed = self.execute_sql(sql, binds);
        let rows = std::mem::replace(&mut self.env.nested.borrow_mut().returning, outer);
        executed?;
        Ok(rows.unwrap_or_default())
    }

    fn dbms_output(&mut self) -> &mut trixdb_dialect_oracle::plsql::DbmsOutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.env.cancel.check()
    }

    fn schema_name(&self) -> &str {
        self.frames.schema(&self.env.config.schema)
    }

    fn stored_subprogram(
        &mut self,
        name: &str,
    ) -> Result<Option<trixdb_dialect_oracle::plsql::StoredCode>, DbError> {
        Ok(trixdb_dialect_oracle::routine::resolve_callable(
            self.env.catalog,
            self.frames.schema(&self.env.config.schema),
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(
        &mut self,
        unit: &trixdb_dialect_oracle::plsql::UnitIdentity,
    ) -> Result<(), DbError> {
        self.frames.enter(unit)
    }

    fn leave_routine(&mut self) {
        self.frames.leave();
    }

    fn note_origin(&mut self, frame: trixdb_core::DefinitionFrame) {
        self.authorized.context().output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.authorized.context().output.clear_origin();
    }
}



/// A bare open placeholder projected as its own result column has no static
/// result type; at execution time the supplied value determines it. Without
/// this, `SELECT :1` would describe every value as text and an encoder could
/// not represent a temporal or binary bind in its actual type.
pub(super) fn retype_projected_bind_columns(
    query: &sqlparser::ast::Query,
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
    output: &mut StatementOutput,
) {
    if !layout.declared.is_empty() {
        return;
    }
    let sqlparser::ast::SetExpr::Select(select) = query.body.as_ref() else {
        return;
    };
    let schema = match output {
        StatementOutput::Done(DoneOutput::Rows { schema, .. })
        | StatementOutput::Stream { schema, .. } => schema,
        _ => return,
    };
    if schema.len() != select.projection.len() {
        return;
    }
    for (column, item) in schema.iter_mut().zip(&select.projection) {
        let expr = match item {
            sqlparser::ast::SelectItem::UnnamedExpr(expr) => expr,
            sqlparser::ast::SelectItem::ExprWithAlias { expr, .. } => expr,
            _ => continue,
        };
        let mut expr = expr;
        while let sqlparser::ast::Expr::Nested(inner) = expr {
            expr = inner;
        }
        let sqlparser::ast::Expr::Value(value) = expr else {
            continue;
        };
        let sqlparser::ast::Value::Placeholder(text) = &value.value else {
            continue;
        };
        let Some(id) = trixdb_frontend_support::bind::BindLayout::decode_internal(text) else {
            continue;
        };
        let Some(occurrence) = layout.occurrence(id) else {
            continue;
        };
        let slot = occurrence.slot as usize;
        if layout.declared_type(slot).is_some() {
            continue;
        }
        let Some(bound) = binds.get(slot) else {
            continue;
        };
        if let Some(data_type) = literal_data_type(bound) {
            column.data_type = data_type;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExplainOutputFormat {
    Text,
    Json,
}

pub(super) fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn explain_json(
    statement: &sqlparser::ast::Statement,
    trace: Vec<crate::frontend_compiler::PartitionScanTrace>,
    analyze: bool,
    verbose: bool,
    actual_rows: Option<usize>,
    elapsed_us: u64,
    before: crate::controls::PlanStatsSnapshot,
    after: crate::controls::PlanStatsSnapshot,
) -> String {
    let delta = |a: u64, b: u64| b.saturating_sub(a);
    let scans: Vec<String> = trace
        .iter()
        .map(|scan| {
            let names: Vec<String> = scan
                .selected_partition_names
                .iter()
                .map(|name| json_escape(name))
                .collect();
            let optional = |value: Option<String>| value.unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"schema\":{},\"table\":{},\"selected_partitions\":{},\"total_partitions\":{},\"partitions\":[{}],\"estimated_rows\":{},\"estimated_bytes\":{},\"stats_generation\":{},\"sample_seed\":{},\"confidence_bps\":{}}}",
                json_escape(&scan.schema),
                json_escape(&scan.table),
                scan.selected_partitions,
                scan.total_partitions,
                names.join(","),
                optional(scan.estimated_rows.map(|value| value.to_string())),
                optional(scan.estimated_bytes.map(|value| value.to_string())),
                optional(scan.statistics_generation.map(|value| value.to_string())),
                optional(scan.statistics_sample_seed.map(|value| value.to_string())),
                optional(scan.statistics_confidence_bps.map(|value| value.to_string()))
            )
        })
        .collect();
    let counters = format!(
        "{{\"point_scans\":{},\"index_scans\":{},\"covering_index_scans\":{},\"full_scans\":{},\"join_lookup_scans\":{},\"projected_row_decodes\":{},\"full_row_decodes\":{},\"scan_visit_calls\":{},\"partitions_pruned\":{},\"program_executions\":{},\"program_compiles\":{},\"program_opens\":{},\"program_fallbacks\":{},\"plan_lowerings\":{}}}",
        delta(before.point_scans, after.point_scans),
        delta(before.index_scans, after.index_scans),
        delta(before.covering_index_scans, after.covering_index_scans),
        delta(before.full_scans, after.full_scans),
        delta(before.join_lookup_scans, after.join_lookup_scans),
        delta(before.projected_row_decodes, after.projected_row_decodes),
        delta(before.full_row_decodes, after.full_row_decodes),
        delta(before.scan_visit_calls, after.scan_visit_calls),
        delta(before.partitions_pruned, after.partitions_pruned),
        delta(before.program_executions, after.program_executions),
        delta(before.program_compiles, after.program_compiles),
        delta(before.program_opens, after.program_opens),
        delta(before.program_fallbacks, after.program_fallbacks),
        delta(before.plan_lowerings, after.plan_lowerings),
    );
    format!(
        "{{\"version\":1,\"verbose\":{},\"statement\":{},\"analyze\":{},\"rows_actual\":{},\"elapsed_us\":{},\"partition_scans\":[{}],\"counters\":{}}}",
        verbose,
        json_escape(&statement.to_string()),
        analyze,
        actual_rows
            .map(|rows| rows.to_string())
            .unwrap_or_else(|| "null".to_string()),
        elapsed_us,
        scans.join(","),
        counters
    )
}

pub(super) fn literal_data_type(value: &Value) -> Option<DataType> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(_) => DataType::Bool,
        Value::Int64(_) => DataType::Int64,
        Value::Float64(_) => DataType::Float64,
        Value::Decimal(_) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        Value::Varchar(_) => DataType::Varchar { max_len: None },
        Value::Timestamp(_) => DataType::timestamp(),
        Value::TimestampTz { .. } => DataType::TimestampTz { precision: 6 },
        Value::Time(_) => DataType::Time { precision: 6 },
        Value::IntervalYm(_) => DataType::IntervalYm { precision: 9 },
        Value::IntervalDs(_) => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        Value::Bytes(_) => DataType::Bytes,
    })
}

/// The one bind-boundary check every entry path runs before any effect (text on
/// first sight and from the cache, prepared handles, batch rows): the number of
/// values is exactly the number of placeholders, and no float is non-finite
/// (it can never enter a comparison domain, a key or an expression).
pub(crate) fn check_exact_bind_arity(arity: usize, binds: &[Value]) -> Result<(), DbError> {
    if binds.len() != arity {
        return Err(DbError::TypeMismatch(format!(
            "statement requires exactly {} bind values, but {} were supplied",
            arity,
            binds.len()
        )));
    }
    if binds
        .iter()
        .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
    {
        return Err(DbError::TypeMismatch(
            "non-finite FLOAT bind values are not supported".to_string(),
        ));
    }
    Ok(())
}

/// Human-readable statement family for precise direct-only prepare errors.
pub(crate) fn statement_kind_name(statement: &Statement) -> &'static str {
    match statement {
        Statement::CreateTable(_) => "CREATE TABLE",
        Statement::CreateView(_) => "CREATE VIEW",
        Statement::CreateIndex(_) => "CREATE INDEX",
        Statement::CreateSequence { .. } => "CREATE SEQUENCE",
        Statement::Drop { .. } => "DROP",
        Statement::AlterTable(_) => "ALTER TABLE",
        Statement::RenameTable(_) => "RENAME TABLE",
        Statement::Truncate(_) => "TRUNCATE",
        Statement::Commit { .. } | Statement::Rollback { .. } => "transaction control",
        Statement::Savepoint { .. } | Statement::ReleaseSavepoint { .. } => "savepoint control",
        Statement::StartTransaction { .. } | Statement::Set(_) => "transaction control",
        Statement::Explain { .. } => "EXPLAIN",
        _ => "this",
    }
}

/// E9d eligibility: exactly one VALUES row, no ordering/limit/fetch â€” the
/// shape `execute_many` rows bind into. Everything else uses per-row
/// dispatch.
/// Test-support admission observer adapted to the engine's compiled-program
/// orchestration port.
pub(crate) struct SqlProgramObserver {
    #[cfg(feature = "test-support")]
    recorder: Option<Arc<crate::session::AdmissionRecorder>>,
}

impl SqlProgramObserver {
    pub(super) fn new(
        #[cfg(feature = "test-support")] recorder: Option<Arc<crate::session::AdmissionRecorder>>,
    ) -> Self {
        Self {
            #[cfg(feature = "test-support")]
            recorder,
        }
    }

    #[cfg(feature = "test-support")]
    fn note(&self, event: AdmissionEvent) {
        if let Some(recorder) = &self.recorder {
            recorder.push(event);
        }
    }

    #[cfg(not(feature = "test-support"))]
    fn note(&self, _event: AdmissionEvent) {}
}

impl trixdb_engine::AdmissionObserver for SqlProgramObserver {
    fn denied(&self) {
        self.note(AdmissionEvent::Denied);
    }

    fn admitted(&self) {
        self.note(AdmissionEvent::Admitted);
    }

    fn namespace_write(&self) {
        self.note(AdmissionEvent::NamespaceWrite);
    }

    fn authorized(&self) {
        self.note(AdmissionEvent::Authorized);
    }

    fn pre_commit(&self) {
        self.note(AdmissionEvent::PreCommit);
    }

    fn first_effect(&self) {
        self.note(AdmissionEvent::FirstEffect);
    }

    fn executed(&self) {
        self.note(AdmissionEvent::Executed);
    }
}

/// Parser-aware rights snapshot for one compiled program execution.
pub(super) struct CompiledProgramAuthorization {
    pub(super) rights: crate::rights::EffectiveRights,
    pub(super) output: Arc<crate::rights::FunctionOutput>,
    pub(super) live: Arc<crate::catalog::CatalogState>,
}

impl trixdb_engine::ProgramAuthorization for CompiledProgramAuthorization {
    /// Check a compiled program's resolved access plan against the session's
    /// rights and the statement's pinned security view, returning the rights
    /// context the engine threads into planner/executor work.
    fn authorize(
        &self,
        cut: &crate::catalog::CatalogState,
        program: &trixdb_compiler_port::Program,
    ) -> Result<Arc<dyn trixdb_ir::PlanRights>, DbError> {
        use crate::security::CatalogPrivileges as _;
        let security = if cut.generation() == self.live.generation() {
            Arc::clone(&self.live)
        } else {
            Arc::new(cut.with_security_of(&self.live))
        };
        if let Some(subject) = self.rights.principal.as_ref() {
            let access = crate::security::Access::of_subject(&security, subject.as_subject())
                .ok_or_else(|| crate::rights::no_longer_exists(&subject.name))?;
            for target in &program.access.relations {
                let action = match target.action {
                    trixdb_compiler_port::AccessAction::Select => crate::security::Action::Select,
                    trixdb_compiler_port::AccessAction::Insert => crate::security::Action::Insert,
                    trixdb_compiler_port::AccessAction::Update => crate::security::Action::Update,
                    trixdb_compiler_port::AccessAction::Delete => crate::security::Action::Delete,
                    trixdb_compiler_port::AccessAction::Execute => {
                        return Err(DbError::InsufficientPrivileges(format!(
                            "EXECUTE on {}.{}",
                            target.schema, target.name
                        )));
                    }
                };
                if let Some(object) = security.relation_ref(&target.schema, &target.name) {
                    access.require(&object, action)?;
                }
            }
            for target in &program.access.sequences {
                if let Some(object) = security.sequence_ref(&target.schema, &target.name) {
                    access.require(&object, crate::security::Action::Select)?;
                }
            }
            for target in &program.access.units {
                self.rights
                    .check_execute(&security, &target.schema, &target.name)?;
            }
        }
        let context = Arc::new(crate::rights::RightsContext {
            rights: self.rights.clone(),
            security,
            output: Arc::clone(&self.output),
        });
        Ok(crate::rights::as_plan_rights(context))
    }
}

/// Map SQL transaction-control syntax to the parser-free compiler-port
/// transaction command. Returns `None` for every other statement.
pub(super) fn transaction_action(
    statement: &Statement,
) -> Result<Option<trixdb_compiler_port::TxnAction>, DbError> {
    use trixdb_compiler_port::TxnAction;
    let action = match statement {
        Statement::Commit { .. } => TxnAction::Commit,
        Statement::Rollback { savepoint, .. } => match savepoint {
            Some(name) => TxnAction::RollbackToSavepoint(name.value.clone()),
            None => TxnAction::Rollback,
        },
        Statement::Savepoint { name } => TxnAction::Savepoint(name.value.clone()),
        Statement::ReleaseSavepoint { name } => {
            TxnAction::ReleaseSavepoint(name.value.clone())
        }
        Statement::StartTransaction { modes, .. } => {
            let mut read_only = false;
            let mut isolation = None;
            for mode in modes {
                match mode {
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadWrite,
                    ) => {}
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadOnly,
                    ) => read_only = true,
                    sqlparser::ast::TransactionMode::IsolationLevel(
                        sqlparser::ast::TransactionIsolationLevel::ReadCommitted,
                    ) => isolation = Some(IsolationLevel::ReadCommitted),
                    sqlparser::ast::TransactionMode::IsolationLevel(
                        sqlparser::ast::TransactionIsolationLevel::Serializable,
                    ) => isolation = Some(IsolationLevel::Snapshot),
                    sqlparser::ast::TransactionMode::IsolationLevel(level) => {
                        return Err(DbError::Unsupported(format!(
                            "transaction characteristics are not supported: {level}"
                        )));
                    }
                }
            }
            TxnAction::Begin {
                read_only,
                isolation,
            }
        }
        Statement::Set(sqlparser::ast::Set::SetTransaction { modes, .. }) => {
            let mut read_only = false;
            let mut isolation = None;
            for mode in modes {
                match mode {
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadWrite,
                    ) => {}
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadOnly,
                    ) => read_only = true,
                    sqlparser::ast::TransactionMode::IsolationLevel(
                        sqlparser::ast::TransactionIsolationLevel::ReadCommitted,
                    ) => isolation = Some(IsolationLevel::ReadCommitted),
                    sqlparser::ast::TransactionMode::IsolationLevel(
                        sqlparser::ast::TransactionIsolationLevel::Serializable,
                    ) => isolation = Some(IsolationLevel::Snapshot),
                    sqlparser::ast::TransactionMode::IsolationLevel(level) => {
                        return Err(DbError::Unsupported(format!(
                            "SET TRANSACTION ISOLATION LEVEL {level} is not supported"
                        )));
                    }
                }
            }
            TxnAction::SetTransaction {
                read_only,
                isolation,
            }
        }
        Statement::Set(sqlparser::ast::Set::SingleAssignment {
            variable, values, ..
        }) if variable
            .0
            .last()
            .and_then(|part| part.as_ident())
            .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
        {
            let enabled = match values.as_slice() {
                [sqlparser::ast::Expr::Value(v)] => match &v.value {
                    sqlparser::ast::Value::Number(n, _) if n == "1" => true,
                    sqlparser::ast::Value::Number(n, _) if n == "0" => false,
                    sqlparser::ast::Value::Boolean(b) => *b,
                    _ => {
                        return Err(DbError::Unsupported(
                            "autocommit accepts only 0/1".into(),
                        ));
                    }
                },
                _ => {
                    return Err(DbError::Unsupported(
                        "autocommit accepts a single 0/1 value".into(),
                    ));
                }
            };
            TxnAction::SetAutocommit(enabled)
        }
        _ => return Ok(None),
    };
    Ok(Some(action))
}

/// E9d eligibility: exactly one VALUES row, no ordering/limit/fetch — the
/// shape `execute_many` rows bind into. Everything else uses per-row
/// dispatch.
pub(crate) fn batch_insert_eligible(insert: &sqlparser::ast::Insert) -> bool {
    // Conflict rules need the whole statement path.
    if insert.on.is_some() || insert.replace_into || insert.ignore {
        return false;
    }
    let Some(source) = &insert.source else {
        return false;
    };
    if source.order_by.is_some() || source.limit_clause.is_some() || source.fetch.is_some() {
        return false;
    }
    matches!(
        source.body.as_ref(),
        sqlparser::ast::SetExpr::Values(values) if values.rows.len() == 1
    )
}

/// Conservative AST scan: does any VALUES expression mention a sequence
/// pseudocolumn? Batches without one skip per-row resolution entirely.
/// Anything that could hide a nested reference counts as sequence-bearing;
/// resolution on reference-free trees is a pass-through, so conservative
/// `true` is always correct.
pub(crate) fn insert_values_has_sequence(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return false;
    };
    fn might_be_sequence(expr: &sqlparser::ast::Expr) -> bool {
        match expr {
            sqlparser::ast::Expr::Value(_) => false,
            sqlparser::ast::Expr::Identifier(ident) => {
                ident.value.eq_ignore_ascii_case("NEXTVAL")
                    || ident.value.eq_ignore_ascii_case("CURRVAL")
            }
            _ => true,
        }
    }
    values
        .rows
        .iter()
        .any(|row| row.content.iter().any(might_be_sequence))
}

/// What one row of a batch outside the compiled insert driver did.
pub(crate) struct BatchRow {
    pub(super) affected: u64,
    /// Matched and changed row counts, when the statement reports them.
    pub(super) counts: Option<(u64, u64)>,
    pub(super) generated: Option<u64>,
}

/// Statement restarts after a concurrent commit overtook it. Each one means
/// another transaction committed, so this only bounds a pathological hot row.
pub(super) const MAX_READ_COMMITTED_RESTARTS: usize = 256;

/// READ COMMITTED writers hold an exclusive lock on every key they write:
/// rows, but also unique guards and index entries, so that a later statement's
/// newer snapshot cannot hide a competing commit. Returns whether one of the
/// keys written by the statement was already committed by someone else after
/// its snapshot, in which case the statement must run again.
pub(super) enum BatchInsertCell {
    DefaultKeyword,
    BindSlot(usize),
    Static(Value),
}

pub(super) fn compile_batch_insert_cells(
    insert: &sqlparser::ast::Insert,
    target_width: usize,
    config: &LanguageState,
    layout: &trixdb_frontend_support::bind::BindLayout,
) -> Option<Vec<BatchInsertCell>> {
    let source = insert.source.as_ref()?;
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return None;
    };
    if values.rows.len() != 1 {
        return None;
    }
    let ast_row = &values.rows[0];
    if ast_row.content.len() != target_width {
        return None;
    }
    let mut compiled = Vec::with_capacity(ast_row.content.len());
    let empty_binds: [Value; 0] = [];
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(&empty_binds, config, crate::dialect::frontend_ops_static(config.dialect()), layout);
    let empty_scope = trixdb_ir::Scope::default();
    let empty_row = Row::new(Vec::new());
    for expr in &ast_row.content {
        if let sqlparser::ast::Expr::Identifier(ident) = expr
            && ident.quote_style.is_none()
            && ident.value.eq_ignore_ascii_case("DEFAULT")
        {
            compiled.push(BatchInsertCell::DefaultKeyword);
            continue;
        }
        if let sqlparser::ast::Expr::Value(v) = expr
            && let sqlparser::ast::Value::Placeholder(text) = &v.value
            && let Some(id) = trixdb_frontend_support::bind::BindLayout::decode_internal(text)
            && let Some(occ) = layout.occurrence(id)
        {
            compiled.push(BatchInsertCell::BindSlot(occ.slot as usize));
            continue;
        }
        if let sqlparser::ast::Expr::Value(_) = expr
            && let Ok(bound) = binder.bind(expr, &empty_scope)
            && let Ok(val) = bound.eval(&empty_row)
        {
            compiled.push(BatchInsertCell::Static(val));
            continue;
        }
        return None;
    }
    Some(compiled)
}

pub(super) fn lock_new_writes(
    txn: &mut Transaction,
    engine: &crate::session::EngineInner,
    token: trixdb_storage::StatementFrameToken,
) -> Result<bool, DbError> {
    let keys = txn.statement_new_keys(token);
    if keys.is_empty() {
        return Ok(false);
    }
    // Temporary table rows are private: every key of theirs starts with the
    // table id in partition 0.
    let temporary: Vec<u32> = engine
        .catalog
        .pin()
        .temporary_tables()
        .map(|(table_id, _)| table_id)
        .collect();
    let mut stale = false;
    for key in keys {
        if key.0 == 0
            && temporary
                .iter()
                .any(|table_id| key.1.starts_with(&table_id.to_be_bytes()))
        {
            continue;
        }
        txn.lock_key(
            key.clone(),
            trixdb_storage::LockMode::Exclusive,
            trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(5)),
        )?;
        if engine.storage.current_seq() > txn.snapshot_seq() {
            let (_, committed) = engine.storage.committed_get(key.0, &key.1)?;
            stale |= committed != txn.snapshot_raw_get(key.0, &key.1)?;
        }
    }
    Ok(stale)
}

/// Hand the collected `RETURNING` rows back to the caller that asked.
pub(super) fn give_back(
    env: &StatementEnv<'_>,
    returned: Option<std::cell::RefCell<Vec<Row>>>,
    schema: &std::cell::RefCell<Vec<ColumnMeta>>,
) {
    if let Some(rows) = returned {
        let mut nested = env.nested.borrow_mut();
        nested.returning = Some(rows.into_inner());
        nested.returning_schema = schema.take();
    }
}

/// Whether the compiled batch driver must step aside because the insert target
/// has triggers. A target that cannot be resolved also steps aside, so the
/// ordinary path reports the error.
pub(super) fn insert_target_triggered(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    insert: &sqlparser::ast::Insert,
) -> bool {
    let sqlparser::ast::TableObject::TableName(name) = &insert.table else {
        return true;
    };
    let Ok(parts) = crate::parser::object_name_parts(name, config) else {
        return true;
    };
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    crate::trigger::may_fire_on(catalog, crate::trigger_compiler::compiler(), &schema, &object)
}

/// The view an `INSERT` targets when an `INSTEAD OF INSERT` trigger handles it.
pub(super) fn instead_of_targets(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    insert: &sqlparser::ast::Insert,
) -> Result<Option<(String, String)>, DbError> {
    let sqlparser::ast::TableObject::TableName(name) = &insert.table else {
        return Ok(None);
    };
    let parts = crate::parser::object_name_parts(name, config)?;
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    if catalog.view(&schema, &object).is_none() {
        return Ok(None);
    }
    let handled = crate::trigger::triggers_on(
        catalog,
        crate::trigger_compiler::compiler(),
        &schema,
        &object,
    )
    .iter()
    .filter_map(|unit| crate::trigger::header(unit, crate::trigger_compiler::compiler()).ok())
    .any(|trigger| {
        trigger.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .events
                .iter()
                .any(|(event, _)| *event == trixdb_compiler_port::TriggerEvent::Insert)
    });
    Ok(handled.then_some((schema, object)))
}

pub(super) fn instead_of_view_target(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    table: &sqlparser::ast::TableWithJoins,
    event: trixdb_compiler_port::TriggerEvent,
) -> Result<Option<(String, String)>, DbError> {
    if !table.joins.is_empty() {
        return Ok(None);
    }
    let sqlparser::ast::TableFactor::Table { name, .. } = &table.relation else {
        return Ok(None);
    };
    let parts = crate::parser::object_name_parts(name, config)?;
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    if catalog.view(&schema, &object).is_none() {
        return Ok(None);
    }
    let handled = crate::trigger::triggers_on(
        catalog,
        crate::trigger_compiler::compiler(),
        &schema,
        &object,
    )
    .iter()
    .filter_map(|unit| crate::trigger::header(unit, crate::trigger_compiler::compiler()).ok())
    .any(|trigger| {
        trigger.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger.events.iter().any(|(wanted, _)| *wanted == event)
    });
    Ok(handled.then_some((schema, object)))
}

pub(super) fn instead_of_delete_view_target(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    delete: &sqlparser::ast::Delete,
) -> Result<Option<(String, String)>, DbError> {
    let tables = match &delete.from {
        sqlparser::ast::FromTable::WithFromKeyword(tables)
        | sqlparser::ast::FromTable::WithoutKeyword(tables) => tables,
    };
    let [table] = tables.as_slice() else {
        return Ok(None);
    };
    instead_of_view_target(
        catalog,
        config,
        table,
        trixdb_compiler_port::TriggerEvent::Delete,
    )
}

/// Rows of the view as a statement-start read, projected in view column order.
pub(super) fn view_rows(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    schema: &str,
    name: &str,
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<Vec<Vec<Value>>, DbError> {
    let quote = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let sql = format!("SELECT * FROM {}.{}", quote(schema), quote(name));
    let parsed = crate::parser::parse_statement(&sql, env.config.dialect)?;
    let Statement::Query(query) = &parsed.statement else {
        return Err(DbError::Internal(
            "view scan did not parse as a query".into(),
        ));
    };
    let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
    let ctx = ReadContext {
        txn,
        frozen: &frozen,
        catalog: env.catalog,
        config: env.config,
        binds,
        layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: env.cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: Some(env.engine.inner.storage.clone()),
        catalog_pin: Some(env.catalog_pin.clone()),
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: triggers.authorized.context(),
        slots: Some(env.slots),
        virtual_relation: crate::sysrel::open_relation,
        subquery_runner: crate::subquery_runner::build_subquery_runner,
    };
    let (_, rows) = crate::frontend_compiler::collect_planned(query, &ctx)?;
    Ok(rows.into_iter().map(|row| row.values).collect())
}

pub(super) fn instead_of_event_headers(
    env: &StatementEnv<'_>,
    schema: &str,
    name: &str,
    event: trixdb_compiler_port::TriggerEvent,
) -> Vec<(
    std::sync::Arc<trixdb_compiler_port::CompiledTrigger>,
    std::sync::Arc<crate::catalog::ProgramUnitDef>,
)> {
    crate::trigger::triggers_on(
        env.catalog,
        crate::trigger_compiler::compiler(),
        schema,
        name,
    )
    .iter()
    .filter_map(|unit| {
        crate::trigger::body(unit, crate::trigger_compiler::compiler())
            .ok()
            .map(|trigger| (trigger, std::sync::Arc::clone(unit)))
    })
    .filter(|(trigger, _)| {
        trigger.header.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .header
                .events
                .iter()
                .any(|(wanted, _)| *wanted == event)
    })
    .collect()
}

/// `UPDATE` on a view with `INSTEAD OF UPDATE` triggers: each matching view row
/// is one trigger invocation with `:OLD` and the assigned `:NEW` image.
pub(super) fn instead_of_update(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    update: &sqlparser::ast::Update,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if update.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from an UPDATE of a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let qualifier = match &update.table.relation {
        sqlparser::ast::TableFactor::Table { alias, .. } => alias
            .as_ref()
            .map(|alias| crate::parser::normalize_ident(&alias.name, env.config.dialect)),
        _ => None,
    };
    let scope = trixdb_frontend_support::CatalogScope::scope(&*view, qualifier);
    let inputs = trixdb_frontend_support::bind::BindInputs::new(binds, layout);
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(inputs.values, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), inputs.layout);
    binder.allow_scalar_subqueries = true;
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let sqlparser::ast::AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = crate::parser::object_name_parts(object, env.config)?;
        let col_name = parts.last().cloned().unwrap_or_default();
        let index = view
            .columns
            .iter()
            .position(|column| column.name == col_name)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        let value = binder.bind(&assignment.value, &scope)?;
        assignments.push((index, value));
    }
    let headers = instead_of_event_headers(
        env,
        schema,
        name,
        trixdb_compiler_port::TriggerEvent::Update,
    );
    let rows = view_rows(env, triggers, txn, schema, name, layout, binds)?;
    let mut affected = 0u64;
    let empty = Row::new(Vec::new());
    for values in rows {
        if values.len() != view.columns.len() {
            return Err(DbError::Internal("view row width mismatch".into()));
        }
        let old_row = Row::new(values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&old_row)?.truthy() != Some(true)
        {
            continue;
        }
        let old_image: Vec<(String, Value)> = view
            .columns
            .iter()
            .zip(&values)
            .map(|(column, value)| (column.name.to_uppercase(), value.clone()))
            .collect();
        let mut new_image = old_image.clone();
        for (index, value) in &assignments {
            let evaluated = value.eval(&old_row)?;
            let coerced = trixdb_rowstore::values::coerce_column(evaluated, &view.columns[*index])?;
            new_image[*index].1 = coerced;
        }
        let _ = &empty;
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Update,
                Some(old_image.clone()),
                Some(new_image.clone()),
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}

/// `DELETE` on a view with `INSTEAD OF DELETE` triggers: each matching view row
/// is one trigger invocation with `:OLD`.
pub(super) fn instead_of_delete(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    delete: &sqlparser::ast::Delete,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if delete.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from a DELETE of a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let tables = match &delete.from {
        sqlparser::ast::FromTable::WithFromKeyword(tables)
        | sqlparser::ast::FromTable::WithoutKeyword(tables) => tables,
    };
    let qualifier = match tables.as_slice().first().map(|table| &table.relation) {
        Some(sqlparser::ast::TableFactor::Table {
            alias: Some(alias), ..
        }) => Some(crate::parser::normalize_ident(
            &alias.name,
            env.config.dialect,
        )),
        _ => None,
    };
    let scope = trixdb_frontend_support::CatalogScope::scope(&*view, qualifier);
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(binds, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), layout);
    binder.allow_scalar_subqueries = true;
    let predicate = delete
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let headers = instead_of_event_headers(
        env,
        schema,
        name,
        trixdb_compiler_port::TriggerEvent::Delete,
    );
    let rows = view_rows(env, triggers, txn, schema, name, layout, binds)?;
    let mut affected = 0u64;
    for values in rows {
        if values.len() != view.columns.len() {
            return Err(DbError::Internal("view row width mismatch".into()));
        }
        let old_row = Row::new(values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&old_row)?.truthy() != Some(true)
        {
            continue;
        }
        let old_image: Vec<(String, Value)> = view
            .columns
            .iter()
            .zip(&values)
            .map(|(column, value)| (column.name.to_uppercase(), value.clone()))
            .collect();
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Delete,
                Some(old_image.clone()),
                None,
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}

/// `INSERT` into a view with `INSTEAD OF INSERT` triggers: each source row
/// becomes the `:NEW` image of one trigger run, and nothing is written to the
/// view itself.
pub(super) fn instead_of_insert(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    insert: &sqlparser::ast::Insert,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if insert.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from an INSERT into a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let targets: Vec<usize> = if insert.columns.is_empty() {
        (0..view.columns.len()).collect()
    } else {
        insert
            .columns
            .iter()
            .map(|ident| {
                let parts = crate::parser::object_name_parts(ident, env.config)?;
                let wanted = parts.last().cloned().unwrap_or_default();
                view.columns
                    .iter()
                    .position(|column| column.name == wanted)
                    .ok_or(DbError::ColumnNotFound(wanted))
            })
            .collect::<Result<_, _>>()?
    };
    let Some(source) = &insert.source else {
        return Err(DbError::Unsupported(
            "INSERT ... DEFAULT VALUES into a view".into(),
        ));
    };
    let source_rows: Vec<Vec<Value>> = match source.body.as_ref() {
        sqlparser::ast::SetExpr::Values(values) => {
            let mut binder = trixdb_frontend_support::expr_bind::Binder::new(binds, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), layout);
            let scope = trixdb_ir::Scope::default();
            let empty = Row::new(Vec::new());
            values
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|expr| binder.bind(expr, &scope)?.eval(&empty))
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .collect::<Result<_, _>>()?
        }
        _ => {
            let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = ReadContext {
                txn,
                frozen: &frozen,
                catalog: env.catalog,
                config: env.config,
                binds,
                layout,
                partition_trace: None,
                explain_only: false,
                view_path: &[],
                instr: None,
                cancel: env.cancel.clone(),
                subquery_outer: None,
                outer_used_out: None,
                storage: None,
                catalog_pin: None,
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: triggers.authorized.context(),
                slots: Some(env.slots),
                virtual_relation: crate::sysrel::open_relation,
                subquery_runner: crate::subquery_runner::build_subquery_runner,
            };
            let (_, rows) = crate::frontend_compiler::collect_planned(source, &ctx)?;
            rows.into_iter().map(|row| row.values).collect()
        }
    };
    let headers: Vec<_> = crate::trigger::triggers_on(
        env.catalog,
        crate::trigger_compiler::compiler(),
        schema,
        name,
    )
    .iter()
    .filter_map(|unit| {
        crate::trigger::body(unit, crate::trigger_compiler::compiler())
            .ok()
            .map(|trigger| (trigger, std::sync::Arc::clone(unit)))
    })
    .filter(|(trigger, _)| {
        trigger.header.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .header
                .events
                .iter()
                .any(|(event, _)| *event == trixdb_compiler_port::TriggerEvent::Insert)
    })
    .collect();
    let mut affected = 0u64;
    for values in source_rows {
        if values.len() != targets.len() {
            return Err(DbError::ColumnCountMismatch {
                found: values.len(),
                expected: targets.len(),
            });
        }
        let mut image: Vec<(String, Value)> = view
            .columns
            .iter()
            .map(|column| (column.name.to_uppercase(), Value::Null))
            .collect();
        for (index, value) in targets.iter().zip(values) {
            image[*index].1 = trixdb_rowstore::values::coerce_column(value, &view.columns[*index])?;
        }
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Insert,
                None,
                Some(image.clone()),
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}
