//! Query planning pipeline: AST -> `LogicalQuery` ->
//! [`trixdb_planner::simplify::optimize_logical`]
//! -> `PhysicalQuery` -> `build_operators` (`Box<dyn Executor>`).
//!
//! * `bind`: Name resolution, dialect rules, view expansion, type checking,
//!   and AST-to-`LogicalPlan` lowering (zero storage or executor coupling).
//! * `trixdb_planner::logical` / `simplify`: the parser-free logical tree and
//!   its algebraic rewrites.
//! * `access_path`: Physical decisions (`LogicalPlan -> CompiledQuery`), made
//!   once per program over parameter slots: access paths
//!   (`trixdb_planner::access`), join algorithm selection and sort elimination.
//! * `compiled`: One execution of a compiled query: slots filled, guards
//!   checked, partitions pruned, `PhysicalPlan` assembled.
//! * `trixdb_executor::PhysicalPlan`: the decided plan and its operators.
//! * `program`: The bound and rewritten form kept for repeated execution.

pub(crate) mod access_path;
pub(crate) mod bind;
pub(crate) mod compiled;
mod cost;
pub(crate) mod direct;
pub(crate) mod dml;
pub(crate) mod program;
mod recursive;
pub(crate) mod rewrite;
mod semijoin;
pub(crate) mod subquery;

use crate::dialect::BindConfigExt as _;
use std::collections::HashSet;
use std::ops::ControlFlow;
use crate::frontend::walk;

use sqlparser::ast::{Expr, JoinConstraint, JoinOperator, Query, SelectItem, SetExpr};
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::dialect::BindConfig;
use trixdb_executor::operators::collect;
use trixdb_executor::{
    BuildContext, DeferredProjection, ForUpdateRuntime, PhysicalQuery, PlannedQuery,
    build_query_executor,
};
use crate::frontend::CatalogScope;
use trixdb_planner::logical::{self, PlanPayload};

pub(crate) use program::{QueryProgram, outer_values};
use trixdb_ir::expr::map_bound_children;

// Report the SQL construct alone. Formatting the AST would echo arbitrary
// predicates and literal values from the rejected statement to the client.
fn unsupported_join(operator: &JoinOperator) -> DbError {
    use JoinOperator::*;
    let name = match operator {
        Join(_) => "JOIN",
        Inner(_) => "INNER JOIN",
        Left(_) => "LEFT JOIN",
        LeftOuter(_) => "LEFT OUTER JOIN",
        Right(_) => "RIGHT JOIN",
        RightOuter(_) => "RIGHT OUTER JOIN",
        FullOuter(_) => "FULL OUTER JOIN",
        CrossJoin(_) => "CROSS JOIN",
        Semi(_) => "SEMI JOIN",
        LeftSemi(_) => "LEFT SEMI JOIN",
        RightSemi(_) => "RIGHT SEMI JOIN",
        Anti(_) => "ANTI JOIN",
        LeftAnti(_) => "LEFT ANTI JOIN",
        RightAnti(_) => "RIGHT ANTI JOIN",
        CrossApply => "CROSS APPLY",
        OuterApply => "OUTER APPLY",
        AsOf { .. } => "ASOF JOIN",
        StraightJoin(_) => "STRAIGHT_JOIN",
        ArrayJoin => "ARRAY JOIN",
        LeftArrayJoin => "LEFT ARRAY JOIN",
        InnerArrayJoin => "INNER ARRAY JOIN",
    };
    DbError::Unsupported(format!("join operator `{name}` is not supported"))
}

#[test]
fn rejected_join_names_the_operator_without_echoing_the_predicate() {
    let predicate = Expr::Identifier(sqlparser::ast::Ident::new("private_column"));
    let operator = JoinOperator::LeftAnti(JoinConstraint::On(predicate));
    let DbError::Unsupported(message) = unsupported_join(&operator) else {
        panic!("expected an unsupported operator");
    };
    assert_eq!(message, "join operator `LEFT ANTI JOIN` is not supported");
}

/// What this frontend plans after binding: captured subquery syntax, the
/// language state a view body was bound under, and the bodies evaluated while
/// a plan is opened.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SqlPayload;

impl PlanPayload for SqlPayload {
    type Subquery = crate::frontend_compiler::subquery::PlannedSubqueryCapture;
    type ViewEnv = std::sync::Arc<dyn BindConfig>;
    type Correlated = std::sync::Arc<recursive::Member>;
    type Recursion = std::sync::Arc<recursive::RecursiveTable>;
}

pub(crate) type LogicalPlan = logical::LogicalPlan<SqlPayload>;
pub(crate) type LogicalQuery = logical::LogicalQuery<SqlPayload>;
pub(crate) type LogicalSubqueryBatch = logical::LogicalSubqueryBatch<SqlPayload>;
pub(crate) type LogicalViewScan = logical::LogicalViewScan<SqlPayload>;

/// One captured scalar/EXISTS/stored-function subquery compiled for execution.
/// The planner owns this spec (query AST, probe-bound scope, cached program and
/// direct plan); the engine supplies the runtime evaluator through
/// [`SubqueryRunnerBuilder`].
pub struct ScalarSubquerySpec {
    pub query: sqlparser::ast::Query,
    /// Shared with every execution's context: a correlated subquery runs
    /// once per outer row.
    pub outer_scope: std::sync::Arc<trixdb_ir::Scope>,
    pub data_type: trixdb_core::DataType,
    pub correlated: bool,
    /// EXISTS evaluation: stop at the first row instead of raising the
    /// multi-row error - row presence is the whole semantics.
    pub first_row_only: bool,
    /// `IN` evaluation: collect every row instead of requiring at most one.
    pub list: bool,
    /// Precomputed AST column-usage analysis so fallback re-planning never
    /// re-walks the subquery AST per outer row.
    pub(crate) column_usage: QueryColumnUsage,
    /// The query compiled once for every outer row; `None` when its shape
    /// depends on the row or the execution.
    pub(crate) program: Option<std::sync::Arc<QueryProgram>>,
    /// Precompiled value-independent plan for simple single-table correlated
    /// or uncorrelated subqueries (zero AST re-analysis or re-planning per row).
    pub(crate) simple_plan: Option<std::sync::Arc<direct::DirectPlan>>,
    /// A stored function call: the qualified routine name. `query` then
    /// selects the call's arguments, and `data_type` is the return type.
    pub routine: Option<String>,
}

/// Builds the executor-facing subquery evaluator for a set of planner specs.
/// The engine's `subquery_runner` module supplies the implementation; naming a
/// function pointer here keeps the planner parser-free of the engine module.
pub type SubqueryRunnerBuilder =
    for<'a, 'b, 'c> fn(
        Vec<std::sync::Arc<ScalarSubquerySpec>>,
        &'c ReadContext<'a, 'b>,
    ) -> Result<trixdb_ir::expr::SubqueryHandle, DbError>;

pub type VirtualRelationOpener =
    fn(
        &[String],
        Vec<ColumnMeta>,
        trixdb_catalog::RelationRequest,
        &ReadContext<'_, '_>,
    ) -> Result<Box<dyn trixdb_executor::operators::Executor>, DbError>;

/// The enclosing query's scope a correlated body binds against, and the
/// outer row an execution supplies.
pub type SubqueryOuter = (
    std::sync::Arc<trixdb_ir::Scope>,
    Option<std::sync::Arc<Vec<Value>>>,
);

pub struct ReadContext<'a, 't> {
    pub txn: &'t Transaction,
    /// Frozen scan read position for this statement (P3.1.3): the snapshot
    /// Arc plus the statement-start overlay copy. Every scan operator in the
    /// executor tree reads through this — never the live transaction — so a
    /// cursor-held tree stays consistent no matter what the session does
    /// after execution starts, and scans never observe writes made by their
    /// own statement mid-execution (statement-level read consistency).
    pub frozen: &'a std::sync::Arc<trixdb_storage::FrozenReadView>,
    /// Immutable catalog cut pinned at transaction begin (C3). Planning,
    /// access paths, virtual tables and reads resolve object definitions
    /// exclusively against this state — never the live catalog — so a
    /// transaction can never mix rows of one schema generation with index
    /// definitions of another.
    pub catalog: &'a crate::catalog::CatalogState,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    /// Lexical bind layout fixed at parse time for the executing statement.
    pub layout: &'a crate::frontend::bind::BindLayout,
    /// Optional planner trace used by EXPLAIN. Normal execution leaves this
    /// unset; the trace records committed/MVCC-visible partition pruning
    /// decisions without executing the scan operators.
    pub partition_trace: Option<&'a std::sync::Mutex<Vec<PartitionScanTrace>>>,
    /// When true, build the same access-path plan but do not read row data.
    /// The executor is never pulled in this mode; EXPLAIN uses it only to
    /// validate bindability and observe deterministic scan decisions.
    pub explain_only: bool,
    /// Canonical `(schema, view)` expansion chain. Views are re-planned from
    /// their stored SQL at execution time; this immutable path rejects direct
    /// and indirect recursive definitions without relying on a depth heuristic.
    pub view_path: &'a [(String, String)],
    /// Per-session plan controls and execution counters. `None` means stock
    /// behavior with no counting and is what internal DDL/DML read contexts
    /// use when no session instrumentation is available.
    pub instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
    /// Cooperative cancellation token for the executing statement. Scan and
    /// blocking operators poll it at least every 256 examined rows.
    pub cancel: trixdb_core::cancel::Cancel,
    /// Correlation context for planning a scalar subquery body: the outer
    /// scope references cascade into, plus the row values to substitute as
    /// literals (None = probe planning, which substitutes NULL purely for
    /// shape validation). `None` for ordinary statement planning.
    pub subquery_outer: Option<SubqueryOuter>,
    /// Correlation observation channel: when planning a subquery body, the
    /// binder's outer-resolution hits are mirrored here so the caller can
    /// distinguish correlated from uncorrelated captures (cache eligibility).
    pub outer_used_out: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    /// Storage handle for scalar-subquery runtime construction: the
    /// evaluation operator owns a dedicated read transaction because the
    /// planner's read context requires one for partition metadata
    /// visibility. Row data never flows through it — scans read the shared
    /// frozen view. Absent in probe/describe contexts, where scalar
    /// subqueries in projections fail honestly if captured.
    pub storage: Option<trixdb_storage::Storage>,
    /// Pinned catalog as an Arc for the same runtime: executor trees are
    /// 'static and cannot borrow the planning frame.
    pub catalog_pin: Option<std::sync::Arc<crate::catalog::CatalogState>>,
    /// Uncommitted per-table write churn in the current transaction, so the
    /// owning session sees its own uncommitted churn without polluting the
    /// shared statistics store before commit.
    pub pending_stat_churn: Option<&'a std::collections::BTreeMap<u32, u64>>,
    /// Runtime locking handle and wait policy when executing `SELECT ... FOR UPDATE`.
    pub for_update: Option<ForUpdateRuntime>,
    /// The locking clauses of the query block being bound.
    pub row_locks: &'a [RowLock],
    /// Materialized recursive `WITH` results visible to the query being
    /// planned; a later entry shadows an earlier one.
    pub cte_rows: &'a [CteRows],
    /// The rights stored code called from this statement runs under, with the
    /// security view they were checked on. Always present: a context without a
    /// session behind it says so with `RightsContext::trusted`; the planner
    /// names only the parser-free port.
    pub rights: std::sync::Arc<dyn trixdb_ir::PlanRights>,
    /// Engine-provided opener for dictionary virtual relations.
    pub virtual_relation: VirtualRelationOpener,
    /// Engine-provided builder for the subquery evaluator port.
    pub subquery_runner: SubqueryRunnerBuilder,
    /// Dynamic session values captured once at the statement boundary.
    /// `None` captures from `config` at instantiation.
    pub slots: Option<&'a trixdb_ir::RuntimeSlotFrame>,
    /// Engine service for MySQL stored functions that change data.
    pub routine_host: Option<std::sync::Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
}

/// One `FOR UPDATE` or `FOR SHARE` clause.
#[derive(Debug, Clone)]
pub struct RowLock {
    /// The normalized name after `OF`. `None` locks every table.
    pub of: Option<Vec<String>>,
    pub spec: trixdb_planner::logical::LogicalLockSpec,
}

/// The rows a recursive common table expression name stands for.
#[derive(Debug, Clone)]
pub struct CteRows {
    pub name: String,
    pub columns: Vec<ColumnMeta>,
    pub rows: std::sync::Arc<Vec<Row>>,
}

impl<'a, 't> ReadContext<'a, 't> {
    /// A statement's own read with nothing around it: no enclosing row, view,
    /// lock or instrumentation.
    pub fn new(
        txn: &'t Transaction,
        frozen: &'a std::sync::Arc<trixdb_storage::FrozenReadView>,
        catalog: &'a crate::catalog::CatalogState,
        config: &'a dyn BindConfig,
        (binds, layout): (&'a [Value], &'a crate::frontend::bind::BindLayout),
        rights: std::sync::Arc<dyn trixdb_ir::PlanRights>,
        cancel: trixdb_core::cancel::Cancel,
    ) -> Self {
        Self {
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
            storage: None,
            catalog_pin: None,
            pending_stat_churn: None,
            for_update: None,
            row_locks: &[],
            cte_rows: &[],
            rights,
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: crate::subquery_runner::build_subquery_runner,
            slots: None,
            routine_host: None,
        }
    }

    /// The read an engine asks a program to run in.
    pub(crate) fn of_query(ctx: &'a trixdb_compiler_port::QueryContext<'t>) -> Self
    where
        't: 'a,
    {
        let catalog = ctx
            .catalog_pin
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(ctx.catalog.clone()));
        if let Some(env) = ctx.slots.and_then(|slots| slots.env.as_ref()) {
            env.install_fulltext_source(|| {
                std::sync::Arc::new(crate::fulltext::SqlFulltextSource::new(
                    ctx.storage.clone(),
                    std::sync::Arc::clone(&catalog),
                    std::sync::Arc::clone(ctx.frozen),
                    ctx.cancel.clone(),
                ))
            });
        }
        Self {
            instr: ctx.instr.clone(),
            storage: ctx.storage.clone(),
            catalog_pin: ctx.catalog_pin.clone(),
            pending_stat_churn: ctx.pending_stat_churn,
            for_update: ctx.for_update.clone(),
            slots: ctx.slots,
            routine_host: ctx.routine_host.clone(),
            ..Self::new(
                ctx.txn,
                ctx.frozen,
                ctx.catalog,
                ctx.config,
                (ctx.binds, ctx.layout),
                ctx.rights.clone(),
                ctx.cancel.clone(),
            )
        }
    }

    /// The read that binds a statement before it runs. Its transaction only
    /// completes the context: no row is read.
    pub(crate) fn of_compile(
        input: &'a trixdb_compiler_port::CompileInput<'_>,
        txn: &'t Transaction,
        frozen: &'a std::sync::Arc<trixdb_storage::FrozenReadView>,
        binds: &'a [Value],
    ) -> Self {
        Self {
            instr: Some(std::sync::Arc::clone(input.instr)),
            storage: Some(input.storage.clone()),
            catalog_pin: Some(std::sync::Arc::clone(input.catalog)),
            ..Self::new(
                txn,
                frozen,
                input.catalog,
                input.config,
                (binds, input.layout),
                input.rights.clone(),
                trixdb_core::cancel::Cancel::never(),
            )
        }
    }

    /// This context planning a body that correlates against `outer`.
    pub(crate) fn with_subquery_outer<'b>(
        &'b self,
        outer: Option<SubqueryOuter>,
    ) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        let mut context = self.with_cte_rows(self.cte_rows);
        context.subquery_outer = outer;
        context
    }

    /// This context binding a query block under `row_locks`.
    fn with_row_locks<'b>(&self, row_locks: &'b [RowLock]) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        ReadContext {
            row_locks,
            ..self.with_cte_rows(self.cte_rows)
        }
    }

    /// This context with another set of recursive `WITH` results.
    fn with_cte_rows<'b>(&self, cte_rows: &'b [CteRows]) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        ReadContext {
            txn: self.txn,
            frozen: self.frozen,
            catalog: self.catalog,
            config: self.config,
            binds: self.binds,
            layout: self.layout,
            partition_trace: self.partition_trace,
            explain_only: self.explain_only,
            view_path: self.view_path,
            instr: self.instr.clone(),
            cancel: self.cancel.clone(),
            subquery_outer: self.subquery_outer.clone(),
            outer_used_out: self.outer_used_out.clone(),
            storage: self.storage.clone(),
            catalog_pin: self.catalog_pin.clone(),
            pending_stat_churn: self.pending_stat_churn,
            for_update: self.for_update.clone(),
            row_locks: self.row_locks,
            cte_rows,
            rights: self.rights.clone(),
            virtual_relation: self.virtual_relation,
            subquery_runner: self.subquery_runner,
            slots: self.slots,
            routine_host: self.routine_host.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionScanTrace {
    pub schema: String,
    pub table: String,
    pub access: String,
    pub selected_partition_ids: Vec<u64>,
    pub selected_partition_names: Vec<String>,
    pub selected_partitions: usize,
    pub total_partitions: usize,
    pub estimated_rows: Option<u64>,
    pub estimated_bytes: Option<u64>,
    pub statistics_generation: Option<u64>,
    pub statistics_sample_seed: Option<u64>,
    pub statistics_confidence_bps: Option<u32>,
}

/// Entrypoint for full query planning: runs AST -> LogicalPlan -> Optimization
/// -> PhysicalPlan -> `Box<dyn Executor>`.
pub fn plan_query<'t>(query: &Query, ctx: &ReadContext<'_, 't>) -> Result<PlannedQuery, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect());
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) fn plan_query_with_column_usage<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {
    let logical = bind::bind_query(query, ctx, column_usage)?;
    let optimized = trixdb_planner::simplify::optimize_logical(logical);
    plan_logical(&optimized, ctx)
}

/// Compile and open a query no program is kept for.
fn plan_logical(
    logical: &LogicalQuery,
    ctx: &ReadContext<'_, '_>,
) -> Result<PlannedQuery, DbError> {
    let compiled = access_path::compile_query(logical, ctx)?;
    let physical = compiled::open_query(&compiled, ctx, &program::frame_of(ctx))?;
    build_operators(physical, ctx)
}

/// Open the operators of a lowered statement.
pub(crate) fn build_operators(
    physical: PhysicalQuery,
    ctx: &ReadContext<'_, '_>,
) -> Result<PlannedQuery, DbError> {
    build_query_executor(
        physical,
        &BuildContext {
            frozen: ctx.frozen,
            catalog: ctx.catalog,
            cancel: ctx.cancel.clone(),
            operator_budget_bytes: ctx.config.operator_budget_bytes(),
            instr: ctx.instr.clone(),
            for_update: ctx.for_update.as_ref(),
            spill: ctx
                .config
                .spill()
                .map(|policy| std::sync::Arc::new(trixdb_executor::spill::SpillScope::new(policy))),
        },
    )
}

/// Plan and drain the joined source of a multi-table write from its syntax
/// tree. Used when a template could not keep the shape with parameter slots.
pub(crate) fn plan_write_source(
    from: &[sqlparser::ast::TableWithJoins],
    selection: Option<&sqlparser::ast::Expr>,
    ctx: &ReadContext<'_, '_>,
    usage: &QueryColumnUsage,
) -> Result<MaybeDeferredRows, DbError> {
    let logical = bind::bind_write_source(from, selection, ctx, usage, false)?
        .ok_or_else(|| DbError::Internal("uncacheable path hit in query bind".into()))?;
    let optimized = trixdb_planner::simplify::optimize_logical(logical);
    let compiled = access_path::compile_query(&optimized, ctx)?;
    let physical = compiled::open_query(&compiled, ctx, &program::frame_of(ctx))?;
    let planned = build_operators(physical, ctx)?;
    drain(planned)
}

/// The result columns of a query bound afresh, and whether its projection
/// allocates sequence values. No row is read.
pub(crate) fn describe_uncompiled(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
    usage: &QueryColumnUsage,
) -> Result<(Vec<ColumnMeta>, bool), DbError> {
    let logical = trixdb_planner::simplify::optimize_logical(bind::bind_query(query, ctx, usage)?);
    let compiled = access_path::compile_query(&logical, ctx)?;
    let frame = program::frame_of(ctx).describing();
    Ok(described(compiled::open_query(&compiled, ctx, &frame)?))
}

/// The result columns of an opened plan, and whether it defers its projection.
fn described(physical: PhysicalQuery) -> (Vec<ColumnMeta>, bool) {
    match physical.deferred_projection {
        Some(_) => (physical.output_schema, true),
        None => (physical.plan.output_schema().to_vec(), false),
    }
}

/// Drain a planned query. A projection that allocates sequence values is
/// returned with the rows it still has to be applied to.
pub type MaybeDeferredRows = (Vec<ColumnMeta>, Vec<Row>, Option<DeferredProjection>);

pub(crate) fn drain(planned: PlannedQuery) -> Result<MaybeDeferredRows, DbError> {
    let schema = match &planned.deferred {
        Some(deferred) => deferred.schema.clone(),
        None => planned.exec.schema().to_vec(),
    };
    let (_, rows) = collect(planned.exec)?;
    Ok((schema, rows, planned.deferred))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct QueryColumnUsage {
    pub(crate) all_columns: bool,
    pub(crate) unqualified: HashSet<String>,
    pub(crate) qualified: HashSet<(String, String)>,
    /// References outside every join constraint (J1).
    pub(crate) output_unqualified: HashSet<String>,
    pub(crate) output_qualified: HashSet<(String, String)>,
}

/// Whether any branch or `WITH` entry of `query` expands a `*`.
fn projects_wildcard(query: &Query) -> bool {
    fn body(expr: &SetExpr) -> bool {
        match expr {
            SetExpr::Select(select) => select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
                )
            }),
            SetExpr::Query(query) => projects_wildcard(query),
            SetExpr::SetOperation { left, right, .. } => body(left) || body(right),
            SetExpr::Values(_) => false,
            _ => true,
        }
    }
    body(&query.body)
        || query.with.as_ref().is_some_and(|with| {
            with.cte_tables
                .iter()
                .any(|cte| projects_wildcard(&cte.query))
        })
}

/// Collect every column reference in the query before binding.
pub(crate) fn analyze_query_column_usage(
    query: &Query,
    dialect: trixdb_core::Dialect,
) -> QueryColumnUsage {
    let mut usage = QueryColumnUsage {
        all_columns: projects_wildcard(query),
        ..Default::default()
    };
    if let SetExpr::Select(select) = query.body.as_ref() {
        let has_natural_join = select.from.iter().any(|table| {
            table.joins.iter().any(|join| {
                matches!(
                    join.join_operator,
                    JoinOperator::Join(JoinConstraint::Natural)
                        | JoinOperator::Inner(JoinConstraint::Natural)
                        | JoinOperator::Left(JoinConstraint::Natural)
                        | JoinOperator::LeftOuter(JoinConstraint::Natural)
                        | JoinOperator::Right(JoinConstraint::Natural)
                        | JoinOperator::RightOuter(JoinConstraint::Natural)
                        | JoinOperator::FullOuter(JoinConstraint::Natural)
                )
            })
        });
        if has_natural_join {
            usage.all_columns = true;
        }
        for table in &select.from {
            for join in &table.joins {
                let using = match &join.join_operator {
                    JoinOperator::Join(JoinConstraint::Using(columns))
                    | JoinOperator::Inner(JoinConstraint::Using(columns))
                    | JoinOperator::Left(JoinConstraint::Using(columns))
                    | JoinOperator::LeftOuter(JoinConstraint::Using(columns))
                    | JoinOperator::Right(JoinConstraint::Using(columns))
                    | JoinOperator::RightOuter(JoinConstraint::Using(columns))
                    | JoinOperator::FullOuter(JoinConstraint::Using(columns)) => columns.as_slice(),
                    _ => &[],
                };
                for column in using {
                    if let Some(part) = column.0.last() {
                        let text = match part {
                            sqlparser::ast::ObjectNamePart::Identifier(ident) => Some(
                                crate::dialect::Frontend::for_dialect(dialect)
                                    .normalize_ident(ident),
                            ),
                            _ => None,
                        };
                        if let Some(text) = text {
                            usage.unqualified.insert(text);
                        } else {
                            usage.all_columns = true;
                        }
                    } else {
                        usage.all_columns = true;
                    }
                }
            }
        }
    }
    let _ = walk::visit_expressions(query, |expr| {
        match expr {
            // Oracle expands `JSON_OBJECT(*)` in the frontend, after this
            // syntactic usage pass. Its wildcard reads the row just as a
            // projection wildcard does; COUNT(*) is not a column read.
            Expr::Function(function)
                if function
                    .name
                    .0
                    .last()
                    .and_then(|part| part.as_ident())
                    .is_some_and(|ident| ident.value.eq_ignore_ascii_case("JSON_OBJECT"))
                    && matches!(
                        &function.args,
                        sqlparser::ast::FunctionArguments::List(list)
                            if list.args.iter().any(|arg| matches!(
                                arg,
                                sqlparser::ast::FunctionArg::Unnamed(
                                    sqlparser::ast::FunctionArgExpr::Wildcard
                                        | sqlparser::ast::FunctionArgExpr::QualifiedWildcard(_)
                                )
                            ))
                    ) =>
            {
                usage.all_columns = true;
            }
            // ROWID lowers to the key columns, which this pass cannot see.
            Expr::Identifier(ident)
                if ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID") =>
            {
                usage.all_columns = true;
                usage
                    .unqualified
                    .insert(crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident));
            }
            Expr::Identifier(ident) => {
                usage
                    .unqualified
                    .insert(crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = crate::dialect::Frontend::for_dialect(dialect)
                    .normalize_ident(parts.last().expect("compound identifier len checked"));
                if column == "ROWID" {
                    usage.all_columns = true;
                }
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| {
                        crate::dialect::Frontend::for_dialect(dialect).normalize_ident(part)
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = crate::dialect::Frontend::for_dialect(dialect)
                    .normalize_ident(qualifier_parts.last().expect("qualifier len checked"));
                usage.qualified.insert((full, column.clone()));
                usage.qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    let has_joins = matches!(query.body.as_ref(), SetExpr::Select(select) if select
        .from
        .iter()
        .any(|table| !table.joins.is_empty()));
    let mut blanked;
    let output_tree = if has_joins {
        blanked = query.clone();
        if let SetExpr::Select(select) = blanked.body.as_mut() {
            for table in &mut select.from {
                for join in &mut table.joins {
                    let blank = |operator: &mut JoinOperator| {
                        if let JoinOperator::Join(constraint)
                        | JoinOperator::Inner(constraint)
                        | JoinOperator::Left(constraint)
                        | JoinOperator::LeftOuter(constraint)
                        | JoinOperator::Right(constraint)
                        | JoinOperator::RightOuter(constraint)
                        | JoinOperator::FullOuter(constraint) = operator
                        {
                            *constraint =
                                JoinConstraint::On(Expr::Value(sqlparser::ast::ValueWithSpan {
                                    value: sqlparser::ast::Value::Boolean(true),
                                    span: sqlparser::tokenizer::Span::empty(),
                                }));
                        }
                    };
                    blank(&mut join.join_operator);
                }
            }
        }
        &blanked
    } else {
        query
    };
    let _ = walk::visit_expressions(output_tree, |expr| {
        match expr {
            Expr::Identifier(ident) => {
                usage
                    .output_unqualified
                    .insert(crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = crate::dialect::Frontend::for_dialect(dialect)
                    .normalize_ident(parts.last().expect("compound identifier len checked"));
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| {
                        crate::dialect::Frontend::for_dialect(dialect).normalize_ident(part)
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = crate::dialect::Frontend::for_dialect(dialect)
                    .normalize_ident(qualifier_parts.last().expect("qualifier len checked"));
                usage.output_qualified.insert((full, column.clone()));
                usage.output_qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    usage
}

/// Hidden key columns of function-based indexes are always read, because the
/// lowering that points expressions at them runs after usage analysis.
fn is_function_index_column(column: &crate::catalog::ColumnDef) -> bool {
    column.hidden
        && column
            .name
            .starts_with(trixdb_catalog::FUNCTION_INDEX_PREFIX)
}

pub(crate) fn output_reachability_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Vec<bool> {
    if usage.all_columns {
        return vec![true; table.columns.len()];
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.output_unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .output_qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>()
}

pub(crate) fn needed_columns_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Option<Vec<bool>> {
    if usage.all_columns {
        return None;
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    let needed = table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>();
    Some(needed)
}

/// The relations a frontend's query rewrites ask about, on the statement's
/// catalog cut.
impl crate::frontend::lower::RelationShapes for ReadContext<'_, '_> {
    fn column_names(&self, name: &sqlparser::ast::ObjectName) -> Option<Vec<String>> {
        let parts = self.config.object_name_parts(name).ok()?;
        let (schema, table) = self.config.resolve_schema_name(&parts);
        let (schema, table) = self.catalog.resolve_object_name(&schema, &table);
        let scope = match self.catalog.table(&schema, &table) {
            Some(table) => table.scope(None),
            None => self.catalog.view(&schema, &table)?.scope(None),
        };
        Some(scope.columns.iter().map(|c| c.name.clone()).collect())
    }

    fn output_columns(&self, query: &sqlparser::ast::Query) -> Result<Vec<String>, DbError> {
        let usage = analyze_query_column_usage(query, self.config.dialect());
        let bound = bind::bind_query(query, self, &usage)?;
        Ok(bound.output_schema.into_iter().map(|c| c.name).collect())
    }

    fn row_address(
        &self,
        name: &sqlparser::ast::ObjectName,
    ) -> Option<crate::frontend::lower::RowAddress> {
        let parts = self.config.object_name_parts(name).ok()?;
        let (schema, table) = self.config.resolve_schema_name(&parts);
        let (schema, table) = self.catalog.resolve_object_name(&schema, &table);
        let def = self.catalog.table(&schema, &table)?;
        crate::frontend::lower::table_row_address(self.catalog, &def)
    }
}
