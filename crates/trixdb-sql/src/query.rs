//! The programs of statements that return rows: queries, `EXPLAIN` and `SHOW`.

use std::sync::{Arc, Mutex};
use trixdb_compiler_port::{
    BindLayout, CompileInput, QueryContext, QueryOutput, QueryProgram as QueryPort, SnapshotRead,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_executor::operators::collect;
use trixdb_ir::controls::{PlanControls, PlanStatsSnapshot};
use trixdb_storage::FrozenReadView;
use trixdb_syntax::ast::{
    Expr, LimitClause, LockWait, Query, SelectItem, SetExpr, Statement as Ast, Value as AstValue,
};
use trixdb_syntax::visit;

use crate::frontend::expr_bind::bare_bind;
use crate::frontend_compiler::direct::{self, DirectOutput, DirectPlan};
use crate::frontend_compiler::{
    PartitionScanTrace, QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage,
    describe_uncompiled, plan_query, plan_query_with_column_usage,
};
use crate::parser::ParsedStatement;

/// A query bound and planned once for its catalog cut.
pub(crate) struct SqlQuery {
    parsed: Arc<ParsedStatement>,
    usage: QueryColumnUsage,
    /// `None` when the shape depends on the values of an execution, which then
    /// binds the syntax tree again.
    program: Option<QueryProgram>,
    /// The point or index walk that runs the statement without operators.
    direct: Option<Arc<DirectPlan>>,
    /// The bind types the statement was prepared with. The direct walk reads
    /// values by their own type, so it runs only when each value is of its
    /// declared family (see [`values_fit_declared`]).
    declared: Vec<Option<trixdb_core::DataType>>,
    output: Vec<ColumnMeta>,
    bound_columns: Vec<(usize, usize)>,
    /// MySQL text binds carry their own types: an expression built over an
    /// undeclared slot is planned for the types of the supplied values, as
    /// MySQL itself re-prepares when a parameter's type changes.
    replan_with_binds: bool,
    /// By slot: every occurrence of the bind is a row count or compared with a
    /// column.
    compared_slots: Vec<bool>,
    /// The plans made at execution, most recently used first: one per set of
    /// those types, and apart from them the ones whose every read locks.
    typed: Mutex<Vec<(Vec<trixdb_ir::mysql::Ty>, Arc<TypedPlan>)>>,
    mysql_routines: bool,
}

/// A statement planned by an execution, for its bind types and isolation.
struct TypedPlan {
    /// Every read takes shared locks, as MySQL's do under SERIALIZABLE.
    shared_reads: bool,
    /// The statement's layout, with `value_typed` set when the plan is by bind
    /// types. Nested plans built at execution read it too.
    layout: BindLayout,
    /// `None` when the shape depends on more than the types, such as a
    /// statement clock or temporal arithmetic over parameters; those
    /// executions plan from the values.
    program: Option<QueryProgram>,
    direct: Option<Arc<DirectPlan>>,
}

/// Bind-type variants kept per statement. A statement whose values keep
/// changing type (text of every length, say) cycles through them and plans
/// once per new type, which is what it did for every execution before.
const TYPED_PLANS: usize = 16;

fn query_of(parsed: &ParsedStatement) -> Result<&Query, DbError> {
    match &parsed.statement {
        Ast::Query(query) => Ok(query),
        _ => Err(DbError::Internal("a query program without a query".into())),
    }
}

/// Whether a declared bind type leaves the direct walk's reading of the value
/// unchanged once the value is of that type's family: a number declared
/// NUMBER, text declared character data.
fn direct_reads_declared(declared: &Option<trixdb_core::DataType>) -> bool {
    use trixdb_core::DataType;
    matches!(
        declared,
        None | Some(
            DataType::Decimal {
                precision: None,
                scale: None,
            } | DataType::Int64
                | DataType::Varchar { max_len: None }
        )
    )
}

/// Whether every value is of its declared family (NULL is of every family), so
/// that the direct walk, which types a value by itself, sees what the declared
/// plan would.
fn values_fit_declared(declared: &[Option<trixdb_core::DataType>], binds: &[Value]) -> bool {
    use trixdb_core::DataType;
    declared.iter().zip(binds).all(|(declared, value)| {
        matches!(
            (declared, value),
            (None, _)
                | (_, Value::Null)
                | (
                    Some(DataType::Decimal { .. } | DataType::Int64),
                    Value::Int64(_) | Value::Decimal(_),
                )
                | (Some(DataType::Varchar { .. }), Value::Varchar(_))
        )
    })
}

impl SqlQuery {
    pub(crate) fn compile(
        parsed: Arc<ParsedStatement>,
        input: &CompileInput<'_>,
    ) -> Result<Self, DbError> {
        let query = query_of(&parsed)?;
        let usage = analyze_query_column_usage(query, input.config.dialect());
        // A description has no values: a shape that needs them is described
        // from NULLs.
        let nulls = vec![Value::Null; input.layout.arity];
        let probe = input.storage.begin()?;
        let frozen = Arc::new(FrozenReadView::capture(&probe));
        let read = ReadContext::of_compile(input, &probe, &frozen, &nulls);
        let program = QueryProgram::compile_body(query, &read, &usage)?;
        let output = match &program {
            Some(program) => program.describe(&read)?,
            None => describe_uncompiled(query, &read, &usage)?.0,
        };
        let direct = program
            .as_ref()
            .filter(|_| input.layout.declared.iter().all(direct_reads_declared))
            .and_then(QueryProgram::direct_select)
            .map(Arc::new);
        let bound_columns = bound_columns(query, input.layout);
        let replan_with_binds = input.config.dialect() == trixdb_core::Dialect::MySql
            && input.layout.arity > 0
            && (0..input.layout.arity).any(|slot| input.layout.declared_type(slot).is_none());
        let compared_slots = if replan_with_binds {
            compared_slots(query, input.layout)
        } else {
            Vec::new()
        };
        let mysql_routines = crate::routine::mentions_mysql_function(
            query,
            input.catalog,
            input.config.dialect(),
            input.config.schema(),
            input.config.routine_package(),
        );
        Ok(Self {
            parsed,
            usage,
            program,
            direct,
            declared: input.layout.declared.clone(),
            output,
            bound_columns,
            replan_with_binds,
            compared_slots,
            typed: Mutex::new(Vec::new()),
            mysql_routines,
        })
    }
}

impl SqlQuery {
    /// The plan for the isolation of this execution and the types of its
    /// values, compiled on first sight of them.
    fn typed_plan(
        &self,
        ctx: &QueryContext<'_>,
        shared_reads: bool,
    ) -> Result<Arc<TypedPlan>, DbError> {
        if let Some(plan) = self.cached_typed_plan(ctx.binds, shared_reads) {
            return Ok(plan);
        }
        let signature: Vec<_> = self
            .typed_binds(ctx.binds)
            .iter()
            .enumerate()
            .map(|(slot, value)| self.plan_type(slot, value))
            .collect();
        let read = ReadContext::of_query(ctx);
        let layout = BindLayout {
            value_typed: self.replan_with_binds,
            ..read.layout.clone()
        };
        let typed_read = ReadContext {
            layout: &layout,
            ..read
        };
        let program =
            QueryProgram::compile_body(query_of(&self.parsed)?, &typed_read, &self.usage)?;
        let direct = program
            .as_ref()
            .filter(|_| self.replan_with_binds || self.declared.iter().all(direct_reads_declared))
            .and_then(QueryProgram::direct_select)
            .map(Arc::new);
        let plan = Arc::new(TypedPlan {
            shared_reads,
            layout,
            program,
            direct,
        });
        let mut plans = self.typed.lock().unwrap_or_else(|error| error.into_inner());
        plans.insert(0, (signature, Arc::clone(&plan)));
        plans.truncate(TYPED_PLANS);
        Ok(plan)
    }
}

impl SqlQuery {
    /// The type a plan is compiled and cached for: a bind only ever compared
    /// with a column is planned by its type without its width, since the
    /// comparison is chosen by the type alone and the value passes through
    /// unchanged. So is a row count, whose type nothing reads.
    fn plan_type(&self, slot: usize, value: &Value) -> trixdb_ir::mysql::Ty {
        let ty = trixdb_ir::mysql::Ty::of_value(value);
        if self.compared_slots.get(slot).copied().unwrap_or(false) {
            trixdb_ir::mysql::Ty { len: 0, ..ty }
        } else {
            ty
        }
    }

    /// The values whose types choose the plan: none when the statement is
    /// planned from its declared types.
    fn typed_binds<'a>(&self, binds: &'a [Value]) -> &'a [Value] {
        if self.replan_with_binds { binds } else { &[] }
    }

    /// The plan already compiled for the types of `binds`, made the most
    /// recently used.
    fn cached_typed_plan(&self, binds: &[Value], shared_reads: bool) -> Option<Arc<TypedPlan>> {
        let binds = self.typed_binds(binds);
        let mut plans = self.typed.lock().unwrap_or_else(|error| error.into_inner());
        let found = plans.iter().position(|(types, plan)| {
            plan.shared_reads == shared_reads
                && types.len() == binds.len()
                && types
                    .iter()
                    .zip(binds)
                    .enumerate()
                    .all(|(slot, (ty, value))| *ty == self.plan_type(slot, value))
        })?;
        if found != 0 {
            let entry = plans.remove(found);
            plans.insert(0, entry);
        }
        Some(Arc::clone(&plans[0].1))
    }
}

impl QueryPort for SqlQuery {
    fn output_schema(&self) -> &[ColumnMeta] {
        &self.output
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError> {
        // Locking policy is chosen at execution, including for prepared statements
        // compiled before the session changed isolation.
        let shared_reads = ctx
            .for_update
            .as_ref()
            .is_some_and(|lock| lock.implicit_shared);
        if shared_reads || self.replan_with_binds {
            let typed = self.typed_plan(ctx, shared_reads)?;
            let read = ReadContext {
                layout: &typed.layout,
                ..ReadContext::of_query(ctx)
            };
            if let Some(direct) = &typed.direct
                && (self.replan_with_binds || values_fit_declared(&self.declared, ctx.binds))
                && let Some(output) = direct::execute_txn(direct, ctx)?
            {
                if let Some(instr) = &ctx.instr {
                    instr.stats.count(&instr.stats.simple_selects, 1);
                }
                return Ok(output.into());
            }
            if let Some(instr) = &ctx.instr {
                instr.stats.count(&instr.stats.generic_selects, 1);
            }
            return Ok(QueryOutput::Planned(match &typed.program {
                Some(program) => program.open(&read)?,
                None => plan_query_with_column_usage(
                    query_of(&self.parsed)?,
                    &ReadContext::of_query(ctx),
                    &self.usage,
                )?,
            }));
        }
        let read = ReadContext::of_query(ctx);
        if let Some(direct) = &self.direct
            && values_fit_declared(&self.declared, ctx.binds)
            && let Some(output) = direct::execute_txn(direct, ctx)?
        {
            if let Some(instr) = &ctx.instr {
                instr.stats.count(&instr.stats.simple_selects, 1);
            }
            return Ok(output.into());
        }
        if let Some(instr) = &ctx.instr {
            instr.stats.count(&instr.stats.generic_selects, 1);
            if self.program.is_none() {
                instr.stats.count(&instr.stats.program_uncacheable, 1);
            }
        }
        Ok(QueryOutput::Planned(match &self.program {
            Some(program) => program.open(&read)?,
            None => plan_query_with_column_usage(query_of(&self.parsed)?, &read, &self.usage)?,
        }))
    }

    fn open_snapshot(&self, read: &SnapshotRead<'_>) -> Result<Option<QueryOutput>, DbError> {
        // A plan by bind types answers from the snapshot once those types
        // were compiled; the first execution of them compiles in a
        // transaction.
        let typed;
        let direct = if self.replan_with_binds {
            typed = self.cached_typed_plan(read.binds, false);
            match typed.as_ref().and_then(|typed| typed.direct.as_ref()) {
                Some(direct) => direct,
                None => return Ok(None),
            }
        } else {
            match &self.direct {
                Some(direct) if values_fit_declared(&self.declared, read.binds) => direct,
                _ => return Ok(None),
            }
        };
        let output = direct::execute_snapshot(
            direct,
            read.snapshot,
            read.sequence,
            read.catalog,
            read.config,
            read.binds,
            Some(read.instr),
            read.cancel,
        )?;
        if output.is_some() {
            read.instr.stats.count(&read.instr.stats.simple_selects, 1);
        }
        Ok(output.map(Into::into))
    }

    fn row_locks(&self) -> Option<Option<u64>> {
        let lock = query_of(&self.parsed).ok()?.locks.first()?;
        Some(match lock.wait {
            LockWait::Seconds(seconds) => Some(seconds),
            _ => None,
        })
    }

    fn bound_columns(&self) -> &[(usize, usize)] {
        &self.bound_columns
    }

    fn may_call_mysql_routine(&self) -> bool {
        self.mysql_routines
    }

    fn retained_bytes(&self) -> usize {
        // The syntax tree is the statement's; this is the plan built from it.
        4096 + self.parsed.original_sql.len() * 8
    }
}

impl From<DirectOutput> for QueryOutput {
    fn from(output: DirectOutput) -> Self {
        match output {
            DirectOutput::Point(schema, row) => Self::Point { schema, row },
            DirectOutput::Rows(schema, rows) => Self::Rows { schema, rows },
            DirectOutput::Stream(exec, schema) => Self::Stream { schema, exec },
        }
    }
}

/// The result columns that are a parameter without a declared type, projected
/// as it is.
fn bound_columns(query: &Query, layout: &BindLayout) -> Vec<(usize, usize)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (column, item) in select.projection.iter().enumerate() {
        let mut expr = match item {
            SelectItem::UnnamedExpr { expr, .. } | SelectItem::ExprWithAlias { expr, .. } => expr,
            // A wildcard takes an unknown number of positions.
            SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => return Vec::new(),
        };
        while let Expr::Nested(inner) = expr {
            expr = inner;
        }
        if let Expr::Value(AstValue::Bind(id)) = expr
            && let Some(occurrence) = layout.occurrence(*id)
            && layout.declared_type(occurrence.slot as usize).is_none()
        {
            found.push((column, occurrence.slot as usize));
        }
    }
    found
}

/// By slot, whether every occurrence of the bind is a row count or an operand
/// compared with a column: `LIMIT ?`, `col = ?`, `col IN (?, ...)` or
/// `col BETWEEN ? AND ?`.
fn compared_slots(query: &Query, layout: &BindLayout) -> Vec<bool> {
    let slot = |expr: &Expr| {
        layout
            .occurrence(bare_bind(expr)?)
            .map(|occurrence| occurrence.slot as usize)
    };
    let column = |expr: &Expr| matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
    let mut total = vec![0usize; layout.arity];
    let mut compared = vec![0usize; layout.arity];
    let _ = visit::visit_expressions(query, |expr| {
        if let Some(at) = slot(expr).filter(|at| *at < total.len()) {
            total[at] += 1;
        }
        let mut count = |operand: &Expr| {
            if let Some(at) = slot(operand).filter(|at| *at < compared.len()) {
                compared[at] += 1;
            }
        };
        match expr {
            Expr::BinaryOp {
                left,
                op:
                    trixdb_syntax::ast::BinaryOperator::Eq
                    | trixdb_syntax::ast::BinaryOperator::NotEq
                    | trixdb_syntax::ast::BinaryOperator::Lt
                    | trixdb_syntax::ast::BinaryOperator::LtEq
                    | trixdb_syntax::ast::BinaryOperator::Gt
                    | trixdb_syntax::ast::BinaryOperator::GtEq,
                right,
            } => {
                if column(left) {
                    count(right);
                }
                if column(right) {
                    count(left);
                }
            }
            Expr::InList { expr, list, .. } if column(expr) => list.iter().for_each(count),
            Expr::Between {
                expr, low, high, ..
            } if column(expr) => {
                count(low);
                count(high);
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    let (limit, offset) = match &query.limit_clause {
        Some(LimitClause::LimitOffset { limit, offset }) => (limit.as_ref(), offset.as_ref()),
        Some(LimitClause::OffsetCommaLimit { offset, limit }) => (Some(limit), Some(offset)),
        None => (None, None),
    };
    for at in [limit, offset].into_iter().flatten().filter_map(slot) {
        if let Some(compared) = compared.get_mut(at) {
            *compared += 1;
        }
    }
    total
        .iter()
        .zip(&compared)
        .map(|(total, compared)| *total > 0 && total == compared)
        .collect()
}

/// The columns of a view being defined by `query`. `path` names the view, so
/// that a definition reading itself is refused.
pub(crate) fn view_columns(
    query: &Query,
    input: &CompileInput<'_>,
    path: &[(String, String)],
) -> Result<Vec<ColumnMeta>, DbError> {
    let probe = input.storage.begin()?;
    let frozen = Arc::new(FrozenReadView::capture(&probe));
    let read = ReadContext {
        explain_only: true,
        view_path: path,
        ..ReadContext::of_compile(input, &probe, &frozen, &[])
    };
    let usage = analyze_query_column_usage(query, input.config.dialect());
    let (columns, allocates) = describe_uncompiled(query, &read, &usage)?;
    if allocates {
        return Err(DbError::Unsupported(
            "sequence references are not supported in view definitions".into(),
        ));
    }
    Ok(columns)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExplainFormat {
    Text,
    Json,
}

/// `EXPLAIN [ANALYZE]` of a query, planned afresh for each run so that its
/// trace shows the decisions of that run.
pub(crate) struct Explain {
    parsed: Arc<ParsedStatement>,
    analyze: bool,
    verbose: bool,
    format: ExplainFormat,
    output: [ColumnMeta; 1],
}

impl Explain {
    pub(crate) fn compile(parsed: Arc<ParsedStatement>) -> Result<Self, DbError> {
        let Ast::Explain(explain) = &parsed.statement else {
            return Err(DbError::Internal("EXPLAIN without its statement".into()));
        };
        let format = match explain.format.as_deref() {
            None => ExplainFormat::Text,
            Some(name) => match name.to_ascii_uppercase().as_str() {
                "TEXT" | "TRADITIONAL" | "TREE" => ExplainFormat::Text,
                "JSON" => ExplainFormat::Json,
                other => {
                    return Err(DbError::Unsupported(format!(
                        "EXPLAIN format {other} is not supported"
                    )));
                }
            },
        };
        let Ast::Query(query) = &explain.statement else {
            return Err(DbError::Unsupported(
                "EXPLAIN currently supports SELECT queries".into(),
            ));
        };
        if explain.analyze && !query.locks.is_empty() {
            return Err(DbError::Unsupported(
                "EXPLAIN ANALYZE does not execute locking reads".into(),
            ));
        }
        Ok(Self {
            analyze: explain.analyze,
            verbose: explain.verbose,
            format,
            output: [ColumnMeta::new(
                "PLAN_OUTPUT",
                DataType::Varchar {
                    max_len: Some(DataType::CLOB_LENGTH),
                },
                false,
            )],
            parsed,
        })
    }

    fn explained(&self) -> Result<(&str, &Query), DbError> {
        if let Ast::Explain(explain) = &self.parsed.statement
            && let Ast::Query(query) = &explain.statement
        {
            Ok((explain.span.text(&self.parsed.original_sql), query))
        } else {
            Err(DbError::Internal("EXPLAIN without its query".into()))
        }
    }
}

struct Report {
    trace: Vec<PartitionScanTrace>,
    actual_rows: Option<usize>,
    elapsed_us: u64,
    before: PlanStatsSnapshot,
    after: PlanStatsSnapshot,
}

impl QueryPort for Explain {
    fn output_schema(&self) -> &[ColumnMeta] {
        &self.output
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError> {
        let (statement, query) = self.explained()?;
        let base_instr = ctx.instr.clone().unwrap_or_else(|| {
            Arc::new(
                trixdb_ir::controls::PlanInstrumentation::new()
                    .with_controls(PlanControls::default()),
            )
        });
        let mut measured = base_instr.with_controls(base_instr.controls);
        measured.measure_scan_entries = self.analyze;
        let instr = Arc::new(measured);
        let before = instr.stats.snapshot();
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let trace = Mutex::new(Vec::new());
        let read = ReadContext {
            partition_trace: Some(&trace),
            explain_only: !self.analyze,
            instr: Some(Arc::clone(&instr)),
            ..ReadContext::of_query(ctx)
        };
        // Planning alone validates the statement and records its access paths;
        // only ANALYZE pulls rows.
        let planned = plan_query(query, &read)?;
        let actual_rows = if self.analyze {
            if planned.deferred.is_some() {
                return Err(DbError::Unsupported(
                    "EXPLAIN ANALYZE cannot run sequence-allocating projections".into(),
                ));
            }
            Some(collect(planned.exec)?.1.len())
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        #[cfg(target_arch = "wasm32")]
        let elapsed_us = 0;
        let report = Report {
            trace: trace
                .into_inner()
                .unwrap_or_else(|error| error.into_inner()),
            actual_rows,
            elapsed_us,
            before,
            after: instr.stats.snapshot(),
        };
        let text = match self.format {
            ExplainFormat::Text => self.text(statement, &report),
            ExplainFormat::Json => self.json(statement, &report),
        };
        Ok(QueryOutput::Rows {
            schema: self.output.as_slice().into(),
            rows: vec![Row::new(vec![Value::Varchar(text)])],
        })
    }

    fn retained_bytes(&self) -> usize {
        512
    }
}

fn json_string(text: &str) -> String {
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

/// A value an estimate may lack, as `missing` when it does.
fn or(value: Option<impl ToString>, missing: &str) -> String {
    value.map_or_else(|| missing.to_string(), |value| value.to_string())
}

impl Explain {
    fn text(&self, statement: &str, report: &Report) -> String {
        let mut lines = vec!["TRIXDB QUERY PLAN v1".to_string()];
        if self.verbose {
            lines.push(format!("STATEMENT {statement}"));
        }
        if report.trace.is_empty() {
            lines.push("NO PHYSICAL TABLE SCAN".to_string());
        }
        for scan in &report.trace {
            let names = if scan.selected_partition_names.is_empty() {
                "<none>".to_string()
            } else {
                scan.selected_partition_names.join(",")
            };
            let estimate = match scan.estimated_rows {
                Some(rows) => format!(
                    " estimated_rows={} estimated_bytes={} stats_generation={} sample_seed={} confidence_bps={}",
                    rows,
                    scan.estimated_bytes.unwrap_or(0),
                    or(scan.statistics_generation, "unavailable"),
                    or(scan.statistics_sample_seed, "unavailable"),
                    or(scan.statistics_confidence_bps, "unavailable"),
                ),
                None => " estimated_rows=unavailable".to_string(),
            };
            lines.push(format!(
                "PARTITION SCAN table={}.{} selected_partitions={} total_partitions={} partitions={}{}",
                scan.schema,
                scan.table,
                scan.selected_partitions,
                scan.total_partitions,
                names,
                estimate
            ));
            lines.push(format!("ACCESS {}", scan.access));
        }
        lines.push(format!(
            "ACTUAL rows={} elapsed_us={}",
            or(report.actual_rows, "not_executed"),
            report.elapsed_us
        ));
        let (before, after) = (&report.before, &report.after);
        lines.push(format!(
            "COUNTERS point_scans={} index_scans={} covering_index_scans={} full_scans={} scan_visit_calls={} partitions_pruned={} rows={} fallbacks={}",
            after.point_scans.saturating_sub(before.point_scans),
            after.index_scans.saturating_sub(before.index_scans),
            after
                .covering_index_scans
                .saturating_sub(before.covering_index_scans),
            after.full_scans.saturating_sub(before.full_scans),
            after.scan_visit_calls.saturating_sub(before.scan_visit_calls),
            after
                .partitions_pruned
                .saturating_sub(before.partitions_pruned),
            report.actual_rows.unwrap_or(0),
            after
                .program_fallbacks
                .saturating_sub(before.program_fallbacks),
        ));
        if self.analyze {
            lines.push(format!(
                "SCAN ENTRIES examined={}",
                after
                    .scan_entries_examined
                    .saturating_sub(before.scan_entries_examined)
            ));
        }
        lines.join("\n")
    }

    fn json(&self, statement: &str, report: &Report) -> String {
        let scans: Vec<String> = report
            .trace
            .iter()
            .map(|scan| {
                let names: Vec<String> = scan
                    .selected_partition_names
                    .iter()
                    .map(|name| json_string(name))
                    .collect();
                format!(
                    "{{\"schema\":{},\"table\":{},\"access\":{},\"selected_partitions\":{},\"total_partitions\":{},\"partitions\":[{}],\"estimated_rows\":{},\"estimated_bytes\":{},\"stats_generation\":{},\"sample_seed\":{},\"confidence_bps\":{}}}",
                    json_string(&scan.schema),
                    json_string(&scan.table),
                    json_string(&scan.access),
                    scan.selected_partitions,
                    scan.total_partitions,
                    names.join(","),
                    or(scan.estimated_rows, "null"),
                    or(scan.estimated_bytes, "null"),
                    or(scan.statistics_generation, "null"),
                    or(scan.statistics_sample_seed, "null"),
                    or(scan.statistics_confidence_bps, "null")
                )
            })
            .collect();
        let (before, after) = (&report.before, &report.after);
        let counters: Vec<String> = [
            ("point_scans", before.point_scans, after.point_scans),
            ("index_scans", before.index_scans, after.index_scans),
            (
                "covering_index_scans",
                before.covering_index_scans,
                after.covering_index_scans,
            ),
            ("full_scans", before.full_scans, after.full_scans),
            (
                "join_lookup_scans",
                before.join_lookup_scans,
                after.join_lookup_scans,
            ),
            (
                "projected_row_decodes",
                before.projected_row_decodes,
                after.projected_row_decodes,
            ),
            (
                "full_row_decodes",
                before.full_row_decodes,
                after.full_row_decodes,
            ),
            (
                "scan_visit_calls",
                before.scan_visit_calls,
                after.scan_visit_calls,
            ),
            (
                "scan_entries_examined",
                before.scan_entries_examined,
                after.scan_entries_examined,
            ),
            (
                "partitions_pruned",
                before.partitions_pruned,
                after.partitions_pruned,
            ),
            (
                "program_executions",
                before.program_executions,
                after.program_executions,
            ),
            (
                "program_compiles",
                before.program_compiles,
                after.program_compiles,
            ),
            ("program_opens", before.program_opens, after.program_opens),
            (
                "program_fallbacks",
                before.program_fallbacks,
                after.program_fallbacks,
            ),
            (
                "plan_lowerings",
                before.plan_lowerings,
                after.plan_lowerings,
            ),
        ]
        .into_iter()
        .map(|(name, before, after)| format!("\"{name}\":{}", after.saturating_sub(before)))
        .collect();
        format!(
            "{{\"version\":1,\"verbose\":{},\"statement\":{},\"analyze\":{},\"rows_actual\":{},\"elapsed_us\":{},\"partition_scans\":[{}],\"counters\":{{{}}}}}",
            self.verbose,
            json_string(statement),
            self.analyze,
            or(report.actual_rows, "null"),
            report.elapsed_us,
            scans.join(","),
            counters.join(",")
        )
    }
}

/// `SHOW TABLES`, `SHOW COLUMNS` and `SHOW CREATE`, read from the dictionary
/// as the running user sees it.
pub(crate) struct Show {
    parsed: Arc<ParsedStatement>,
}

impl Show {
    pub(crate) fn new(parsed: Arc<ParsedStatement>) -> Self {
        Self { parsed }
    }
}

impl QueryPort for Show {
    /// The columns depend on the form and are reported with the rows.
    fn output_schema(&self) -> &[ColumnMeta] {
        &[]
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError> {
        let scan = crate::sysrel::ScanContext {
            catalog: ctx.catalog,
            txn: ctx.txn,
            session: ctx.config,
            catalog_pin: ctx.catalog_pin.clone(),
            cancel: ctx.cancel.clone(),
            rights: crate::rights::concrete_plan_rights(&ctx.rights)?,
        };
        let (schema, rows) = crate::sysrel::with_host(&scan, |host| {
            let Ast::Show(show) = &self.parsed.statement else {
                return Err(DbError::Internal(
                    "a SHOW plan over another statement".into(),
                ));
            };
            crate::dialect::mysql::dictionary::execute_show(show, ctx.catalog, host)
        })?;
        Ok(QueryOutput::Rows {
            schema: schema.into(),
            rows,
        })
    }

    fn retained_bytes(&self) -> usize {
        256
    }
}

/// MySQL `SHOW` forms outside the shared tree.
pub(crate) struct MysqlShow {
    command: crate::dialect::mysql::dictionary::ShowCommand,
}

impl MysqlShow {
    pub(crate) fn new(command: crate::dialect::mysql::dictionary::ShowCommand) -> Self {
        Self { command }
    }
}

impl QueryPort for MysqlShow {
    fn output_schema(&self) -> &[ColumnMeta] {
        &[]
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError> {
        let scan = crate::sysrel::ScanContext {
            catalog: ctx.catalog,
            txn: ctx.txn,
            session: ctx.config,
            catalog_pin: ctx.catalog_pin.clone(),
            cancel: ctx.cancel.clone(),
            rights: crate::rights::concrete_plan_rights(&ctx.rights)?,
        };
        let (schema, rows) = crate::sysrel::with_host(&scan, |host| {
            crate::dialect::mysql::dictionary::execute_show_command(
                &self.command,
                ctx.catalog,
                host,
            )
        })?;
        Ok(QueryOutput::Rows {
            schema: schema.into(),
            rows,
        })
    }

    fn retained_bytes(&self) -> usize {
        256
    }
}

/// `SHOW CREATE` of a MySQL routine, trigger or event.
pub(crate) struct ShowCreateUnit {
    kind: trixdb_catalog::ProgramUnitKind,
    schema: String,
    name: Vec<String>,
    columns: Vec<ColumnMeta>,
}

impl ShowCreateUnit {
    pub(crate) fn new(
        kind: trixdb_catalog::ProgramUnitKind,
        name: Vec<String>,
        config: &dyn crate::dialect::BindConfig,
    ) -> Self {
        Self {
            kind,
            schema: match name.as_slice() {
                [schema, _] => schema.to_uppercase(),
                _ => config.schema().to_string(),
            },
            name,
            columns: crate::dialect::mysql::stored::show::create_columns(kind),
        }
    }
}

impl QueryPort for ShowCreateUnit {
    fn output_schema(&self) -> &[ColumnMeta] {
        &self.columns
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError> {
        let own = self.name.last().map_or("", String::as_str).to_uppercase();
        let unit = ctx.catalog.program_unit(&self.schema, self.kind, &own);
        let row = crate::dialect::mysql::stored::show::create_row(
            ctx.catalog,
            unit.as_deref(),
            self.kind,
            &self.name,
            ctx.config.time_zone_minutes(),
        )?;
        Ok(QueryOutput::Rows {
            schema: self.columns.as_slice().into(),
            rows: vec![row],
        })
    }

    fn retained_bytes(&self) -> usize {
        512
    }
}
