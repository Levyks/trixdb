//! AST-to-`LogicalQuery` binder (name resolution, dialect rules, view expansion,
//! type checking, and subquery capture) with zero storage or executor coupling.

use crate::dialect::BindConfigExt as _;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use crate::frontend::CatalogScope;
use crate::frontend::expr_utils::expr_has_subquery_syntax;
use crate::frontend::walk;
use trixdb_ir::expr::HierarchyExtras;
use trixdb_ir::expr::{
    ExprKind, ExprRef, HierarchyPath, NullabilityInput, NullabilityRule, ScalarFunc, WindowFunc,
    WindowOrderKey, WindowSpec,
};
use trixdb_ir::spec::RowLimit;

use sqlparser::ast::{
    BinaryOperator, ConnectByKind, Distinct, Expr, GroupByExpr, JoinConstraint, JoinOperator,
    LimitClause, OrderByKind, Query, Select, SelectItem, SelectItemQualifiedWildcardKind, SetExpr,
    SetOperator, SetQuantifier, TableFactor, TableWithJoins, Value as AstValue,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use crate::catalog::{TableDef, ViewDef};
use trixdb_core::Dialect;
use crate::frontend::expr_bind::{Binder, ScalarSubqueryCapture};
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::Builtin;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, collect_aggregates, contains_aggregate};
use trixdb_ir::spec::JoinType;
use trixdb_ir::{Scope, ScopeColumn};

use super::map_bound_children;
use super::{
    LogicalPlan, LogicalQuery, LogicalSubqueryBatch, LogicalViewScan, QueryColumnUsage,
    ReadContext, RowLock, analyze_query_column_usage, needed_columns_for_table,
    output_reachability_for_table,
};
use trixdb_ir::table_function::{
    JsonFallback, JsonTableColumnSpec, JsonTableFunction, TableFunctionKind, TableFunctionPlan,
    validate_json_path,
};
use trixdb_planner::logical::{
    ConjunctId, LogicalConjunct, LogicalLockSpec, LogicalLockTarget, LogicalRightJoinCandidate,
    LogicalSysRelScan, LogicalTableFunction, LogicalTableScan, RowLockWait,
};

struct BoundRelation {
    plan: LogicalPlan,
    scope: Scope,
    filter: Option<BoundExpr>,
    output_schema: Vec<ColumnMeta>,
}

struct BoundSelect {
    plan: LogicalPlan,
    output_schema: Vec<ColumnMeta>,
    input_scope: Scope,
    projection: Vec<BoundExpr>,
    distinct: bool,
    /// The block has super-aggregate grouping sets, so a selected expression
    /// cannot be re-derived from the carried representative input row.
    has_grouping_sets: bool,
    deferred_projection: Option<Vec<BoundExpr>>,
    /// Output columns whose expression is a bare untyped NULL literal. Set
    /// operations adopt the other branch's type for these columns.
    untyped_null_columns: Vec<bool>,
}

/// What the `ORDER BY` above a query block asks of it.
#[derive(Clone, Copy, Default)]
struct BlockOrder {
    /// Keys may read the input columns, so they follow the output.
    carry_input_for_order: bool,
    /// Every key is descending.
    desc_order_hint: bool,
    /// How many of the last select items are keys and not results.
    hidden: usize,
}

#[derive(Clone, Copy)]
struct ScanSelectionMode {
    whole_selection_in_scope: bool,
    owns_selection: bool,
    needs_rownum: bool,
    desc_order_hint: bool,
    /// The selection applies to the rows of a `CONNECT BY`, not to the scans
    /// feeding it, so no filter is pushed into them.
    below_hierarchy: bool,
}

fn normalize_derived_column_name(name: &str, dialect: Dialect) -> String {
    // Oracle names are already canonical, including exact quoted spelling.
    // MySQL wildcard headings may retain declaration spelling.
    match dialect {
        Dialect::Oracle => name.to_string(),
        Dialect::MySql => name.to_uppercase(),
    }
}

fn bind_preserving(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let mut trial = binder.clone();
    let bound = trial.bind(expr, scope)?;
    binder.reaches(trial.outer_reach);
    // A value baked into the trial's binding bakes it into the plan as well.
    binder.template_uncacheable |= trial.template_uncacheable;
    binder
        .scalar_subqueries
        .append(&mut trial.scalar_subqueries);
    Ok(bound)
}

/// Take the subqueries captured since the last call.
fn take_subqueries(binder: &mut Binder<'_>) -> Option<LogicalSubqueryBatch> {
    let captures = std::mem::take(&mut binder.scalar_subqueries);
    (!captures.is_empty()).then(|| LogicalSubqueryBatch {
        captures: captures.into_iter().map(Into::into).collect(),
    })
}

/// Bind with subqueries allowed.
fn with_subqueries<T>(
    binder: &mut Binder<'_>,
    bind: impl FnOnce(&mut Binder<'_>) -> Result<T, DbError>,
) -> Result<T, DbError> {
    let allowed = std::mem::replace(&mut binder.allow_scalar_subqueries, true);
    let bound = bind(binder);
    binder.allow_scalar_subqueries = allowed;
    bound
}

fn reads_subquery<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    match expr.node() {
        ExprKind::ScalarSubquery { .. } => true,
        // Read while the groups form, not from their rows.
        ExprKind::Aggregate(_) => false,
        _ => trixdb_ir::expr::child_exprs(expr)
            .into_iter()
            .any(reads_subquery),
    }
}

pub(crate) fn bind_query<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<LogicalQuery, DbError> {
    bind_query_impl(query, ctx, column_usage, false)?
        .ok_or_else(|| DbError::Internal("uncacheable path hit in non-template bind".into()))
}

pub(crate) fn bind_query_template<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<Option<LogicalQuery>, DbError> {
    bind_query_impl(query, ctx, column_usage, true)
}

/// Bind the joined row source of a multi-table UPDATE or DELETE. Its output
/// is the complete physical row of every source table, in table-reference
/// order, including hidden columns.
pub(crate) fn bind_write_source<'t>(
    from: &[TableWithJoins],
    selection: Option<&Expr>,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
    defer_binds: bool,
) -> Result<Option<LogicalQuery>, DbError> {
    #[cfg(feature = "test-support")]
    trixdb_ir::expr::work::bound();
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Binding);
    let mut binder = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout);
    let describe = |capture: &ScalarSubqueryCapture| super::subquery::describe(capture, ctx);
    binder.describe_subquery = Some(&describe);
    binder.defer_binds = defer_binds;
    binder.capture_bind_slots = defer_binds;
    if let Some((outer_scope, outer_values)) = &ctx.subquery_outer {
        binder.outer_scope = Some((**outer_scope).clone());
        binder.outer_values = outer_values.clone();
    }
    let mut bound: Option<BoundRelation> = None;
    for table_with_joins in from {
        let before = if reads_sideways(table_with_joins) {
            bound.take()
        } else {
            None
        };
        let Some(one) = bind_table_with_joins(
            before,
            table_with_joins,
            ctx,
            &mut binder,
            selection,
            ScanSelectionMode {
                whole_selection_in_scope: false,
                owns_selection: false,
                needs_rownum: false,
                desc_order_hint: false,
                below_hierarchy: false,
            },
            column_usage,
        )?
        else {
            return Ok(None);
        };
        bound = Some(match bound {
            None => one,
            Some(left) => cross_join_relation(left, one),
        });
    }
    let mut relation =
        bound.ok_or_else(|| DbError::Syntax("joined write requires a table".into()))?;
    // A scan may have accepted only a subset of the selection. Bind the
    // complete predicate above the scan so the remaining conjuncts survive.
    let (direct_filter, post_conjuncts, subqueries) = if let Some(selection) = selection {
        binder.allow_scalar_subqueries = true;
        let mut ast_conjuncts = Vec::new();
        collect_ast_conjuncts(selection, &mut ast_conjuncts);
        let mut bound_conjuncts = Vec::with_capacity(ast_conjuncts.len());
        for (position, ast) in ast_conjuncts.into_iter().enumerate() {
            match binder.bind(ast, &relation.scope) {
                Ok(expr) => bound_conjuncts.push(LogicalConjunct {
                    id: ConjunctId(position as u32),
                    expr,
                }),
                Err(error) => {
                    binder.allow_scalar_subqueries = false;
                    binder.scalar_subqueries.clear();
                    return Err(error);
                }
            }
        }
        binder.allow_scalar_subqueries = false;
        let subqueries = take_subqueries(&mut binder);
        (None, bound_conjuncts, subqueries)
    } else {
        (None, Vec::new(), None)
    };
    let has_rownum = relation
        .scope
        .columns
        .iter()
        .any(|column| column.name == "ROWNUM");
    if direct_filter.is_some() || !post_conjuncts.is_empty() || has_rownum {
        let output_schema = relation.output_schema.clone();
        relation.plan = LogicalPlan::Selection {
            input: Box::new(relation.plan),
            scope: relation.scope.clone(),
            direct_filter,
            post_conjuncts,
            subqueries,
            has_rownum,
        };
        relation.output_schema = output_schema;
    }
    if ctx
        .for_update
        .as_ref()
        .is_some_and(|lock| lock.implicit_shared)
    {
        let locks = [RowLock {
            of: None,
            spec: LogicalLockSpec {
                exclusive: false,
                wait: RowLockWait::Wait(std::time::Duration::from_secs(5)),
            },
        }];
        let targets = lock_targets(&relation, &ctx.with_row_locks(&locks))?;
        if !targets.is_empty() {
            relation.plan = LogicalPlan::LockRows {
                input: Box::new(relation.plan),
                targets,
            };
        }
    }
    if defer_binds && binder.template_uncacheable {
        return Ok(None);
    }
    Ok(Some(LogicalQuery {
        recursion: Vec::new(),
        body: Box::new(relation.plan),
        order_by: None,
        carry_input_for_order: false,
        output_schema: relation.output_schema,
        projection: Vec::new(),
        row_limit: None,
        deferred_projection: None,
        outer_reach: binder.outer_reach,
    }))
}

fn bind_query_impl<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
    defer_binds: bool,
) -> Result<Option<LogicalQuery>, DbError> {
    #[cfg(feature = "test-support")]
    trixdb_ir::expr::work::bound();
    Ok(bind_query_typed(query, ctx, column_usage, defer_binds)?.map(|(query, _)| query))
}

fn bind_query_typed<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
    defer_binds: bool,
) -> Result<Option<(LogicalQuery, Vec<bool>)>, DbError> {
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Binding);
    let query = &*pin_headings(query, ctx);
    let query = &*super::rewrite::lower_query(query, ctx.config.dialect())?;
    let query = &*ctx.config.frontend().lower_query(query, ctx)?;
    let query = &*crate::routine::lower_query(
        query,
        ctx.catalog,
        ctx.config.dialect(),
        ctx.config.schema(),
        ctx.config.routine_package(),
    )?;
    if query.for_clause.is_some() || !query.pipe_operators.is_empty() {
        return Err(DbError::Unsupported(
            "FOR XML/JSON and pipe operators are not supported".into(),
        ));
    }
    let mut written = row_locks(query, ctx)?;
    if written.is_empty()
        && matches!(query.body.as_ref(), SetExpr::Select(_))
        && ctx
            .for_update
            .as_ref()
            .is_some_and(|lock| lock.implicit_shared)
    {
        written.push(RowLock {
            of: None,
            spec: LogicalLockSpec {
                exclusive: false,
                wait: RowLockWait::Wait(std::time::Duration::from_secs(5)),
            },
        });
    }
    let locked;
    let locked_usage;
    let (ctx, column_usage) = if written.is_empty() {
        (ctx, column_usage)
    } else {
        // The key that finds a row again may be a column nothing else reads.
        locked_usage = QueryColumnUsage {
            all_columns: true,
            ..column_usage.clone()
        };
        locked = ctx.with_row_locks(&written);
        (&locked, &locked_usage)
    };
    // A parenthesised query block is that block; clauses written outside the
    // parentheses apply to it.
    if let SetExpr::Query(inner) = query.body.as_ref()
        && query.with.is_none()
        && query.locks.is_empty()
    {
        let outer_bare =
            query.order_by.is_none() && query.limit_clause.is_none() && query.fetch.is_none();
        if outer_bare {
            return bind_query_typed(inner, ctx, column_usage, defer_binds);
        }
        if inner.order_by.is_none() && inner.limit_clause.is_none() && inner.fetch.is_none() {
            let mut merged = inner.as_ref().clone();
            merged.order_by = query.order_by.clone();
            merged.limit_clause = query.limit_clause.clone();
            merged.fetch = query.fetch.clone();
            return bind_query_typed(&merged, ctx, column_usage, defer_binds);
        }
    }
    let (query, sibling_order) = split_sibling_order(query);
    let query = &*query;
    // Lowering leaves only recursive entries on a query.
    if let Some(with) = &query.with {
        let mut tables = ctx.cte_rows.to_vec();
        let mut recursion = Vec::with_capacity(with.cte_tables.len());
        let mut outer_reach = 0;
        for cte in &with.cte_tables {
            let (table, shape) = super::recursive::compile(cte, &tables, ctx)?;
            outer_reach = outer_reach.max(table.outer_reach());
            recursion.push(std::sync::Arc::new(table));
            tables.push(shape);
        }
        let mut body = query.clone();
        body.with = None;
        let Some((mut bound, null_columns)) = bind_query_typed(
            &body,
            &ctx.with_cte_rows(&tables),
            column_usage,
            defer_binds,
        )?
        else {
            return Ok(None);
        };
        recursion.append(&mut bound.recursion);
        bound.recursion = recursion;
        bound.outer_reach = bound.outer_reach.max(outer_reach);
        return Ok(Some((bound, null_columns)));
    }
    let is_set_operation = matches!(query.body.as_ref(), SetExpr::SetOperation { .. });
    if is_set_operation && !ctx.row_locks.is_empty() && ctx.config.semantics().locks_by_column {
        return Err(locking_read(ctx));
    }
    if !is_set_operation && !matches!(query.body.as_ref(), SetExpr::Select(_)) {
        return Err(DbError::Unsupported(
            "only SELECT and set-operation query bodies are supported".into(),
        ));
    }
    let describe = |capture: &ScalarSubqueryCapture| super::subquery::describe(capture, ctx);
    let mut binder = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout);
    binder.describe_subquery = Some(&describe);
    binder.defer_binds = defer_binds;
    binder.capture_bind_slots = defer_binds;
    if let Some((outer_scope, outer_values)) = &ctx.subquery_outer {
        binder.outer_scope = Some((**outer_scope).clone());
        binder.outer_values = outer_values.clone();
    }
    if sibling_order.is_some()
        && !matches!(query.body.as_ref(), SetExpr::Select(s) if !s.connect_by.is_empty())
    {
        return Err(DbError::Rule(trixdb_core::Rule::SiblingsWithoutConnectBy));
    }
    binder.sibling_order = sibling_order;
    let (query, hidden) = computed_order_keys(query, ctx)?;
    let query = &*query;
    let carry_input_for_order =
        query
            .order_by
            .as_ref()
            .is_some_and(|order_by| match &order_by.kind {
                OrderByKind::Expressions(expressions) => !expressions.is_empty(),
                OrderByKind::All(_) => false,
            });
    let references_rownum = column_usage.unqualified.contains("ROWNUM")
        || column_usage.qualified.iter().any(|(_, column)| column == "ROWNUM");
    let desc_order_hint = !references_rownum
        && query
            .order_by
            .as_ref()
            .is_some_and(|order_by| match &order_by.kind {
                OrderByKind::Expressions(expressions) => {
                    !expressions.is_empty()
                        && expressions
                            .iter()
                            .all(|order| order.options.asc == Some(false))
                }
                OrderByKind::All(_) => false,
            });
    let bound = match query.body.as_ref() {
        SetExpr::Select(select) => {
            let Some(bound) = bind_select(
                select,
                ctx,
                &mut binder,
                column_usage,
                BlockOrder {
                    carry_input_for_order,
                    desc_order_hint,
                    hidden,
                },
            )?
            else {
                return Ok(None);
            };
            bound
        }
        SetExpr::SetOperation { .. } => {
            let Some(bound) = bind_set_operation_body(&query.body, ctx, &mut binder, column_usage)?
            else {
                return Ok(None);
            };
            bound
        }
        other => unreachable!(
            "validated query body shape: {:?}",
            std::mem::discriminant(other)
        ),
    };
    let output_width = bound.output_schema.len();
    let deferred_exprs = bound.deferred_projection.as_ref();
    let carry_input_for_order = carry_input_for_order && !is_set_operation;
    let deferred_exprs_present = deferred_exprs.is_some();

    let order_by = if let Some(order_by) = &query.order_by {
        let OrderByKind::Expressions(expressions) = &order_by.kind else {
            return Err(DbError::Unsupported("ORDER BY ALL is not supported".into()));
        };
        if !expressions.is_empty() {
            let mut output_scope = scope_from_meta(&bound.output_schema);
            for column in output_scope.columns.iter_mut().skip(output_width - hidden) {
                column.hidden = true;
            }
            let mut keys = Vec::with_capacity(expressions.len());
            for order in expressions {
                let ordinal = order_expr_as_usize(&order.expr, output_width).or_else(|| {
                    bound
                        .has_grouping_sets
                        .then(|| selected_projection_ordinal(query, &order.expr))
                        .flatten()
                });
                let bound_expr = bind_order_expr(
                    ordinal,
                    &order.expr,
                    &mut binder,
                    &output_scope,
                    (carry_input_for_order && !bound.distinct).then_some(&bound.input_scope),
                    (carry_input_for_order && bound.distinct)
                        .then_some((&bound.input_scope, bound.projection.as_slice())),
                    ctx.config.semantics().folds_inferred_names,
                )?;
                let expr = if let Some(projection) = deferred_exprs {
                    rebase_order_key(bound_expr, projection, output_width)?
                } else {
                    bound_expr
                };
                let desc = order.options.asc == Some(false);
                keys.push(trixdb_ir::expr::SortKey {
                    expr,
                    desc,
                    nulls_first: order
                        .options
                        .nulls_first
                        .unwrap_or_else(|| ctx.config.semantics().nulls_first(desc)),
                });
            }
            Some(keys)
        } else {
            None
        }
    } else {
        None
    };

    let row_limit = bind_row_limit(query, &mut binder, ctx.config.semantics().clamps_row_limit)?;
    if deferred_exprs_present
        && row_limit
            .as_ref()
            .is_some_and(|limit| limit.needs_sorted_input())
    {
        return Err(DbError::Unsupported(
            "FETCH WITH TIES/PERCENT over sequence values is not supported".into(),
        ));
    }
    if defer_binds && binder.template_uncacheable {
        return Ok(None);
    }
    if let Some(used_out) = &ctx.outer_used_out {
        used_out.store(binder.outer_reach, std::sync::atomic::Ordering::Relaxed);
    }
    let mut untyped_null_columns = bound.untyped_null_columns;
    let mut output_schema = bound.output_schema;
    let mut projection = bound.projection;
    if hidden > 0 {
        if deferred_exprs_present {
            return Err(DbError::Unsupported(
                "ORDER BY over a sequence-valued projection is not supported".into(),
            ));
        }
        output_schema.truncate(output_width - hidden);
        untyped_null_columns.truncate(output_width - hidden);
        // The keys are not positions of the visible projection, so no scan
        // order can stand in for the sort.
        projection.clear();
    }
    Ok(Some((
        LogicalQuery {
            recursion: Vec::new(),
            body: Box::new(bound.plan),
            order_by,
            carry_input_for_order: carry_input_for_order && deferred_exprs.is_none(),
            output_schema,
            projection,
            row_limit,
            deferred_projection: bound.deferred_projection,
            outer_reach: binder.outer_reach,
        },
        untyped_null_columns,
    )))
}

/// Whether `expr` contains an aggregate call in this query block, without
/// descending into a nested subquery (whose aggregate is its own).
fn expression_has_aggregate_call(expr: &Expr, frontend: &dyn crate::dialect::FrontendOps) -> bool {
    let is_aggregate = |function: &sqlparser::ast::Function| {
        let name = function.name.to_string().to_uppercase();
        function.over.is_none()
            && (frontend.is_ordered_aggregate(&name)
                || frontend
                    .builtin(&name)
                    .is_some_and(|def| matches!(def.kind, Builtin::Aggregate(_))))
    };
    match expr {
        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => false,
        Expr::Function(function) => {
            if is_aggregate(function) {
                return true;
            }
            let sqlparser::ast::FunctionArguments::List(list) = &function.args else {
                return false;
            };
            list.args.iter().any(|arg| match arg {
                sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(
                    expr,
                )) => expression_has_aggregate_call(expr, frontend),
                _ => false,
            })
        }
        Expr::BinaryOp { left, right, .. } => {
            expression_has_aggregate_call(left, frontend)
                || expression_has_aggregate_call(right, frontend)
        }
        Expr::UnaryOp { expr, .. }
        | Expr::Nested(expr)
        | Expr::Cast { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr) => expression_has_aggregate_call(expr, frontend),
        Expr::Between {
            expr, low, high, ..
        } => {
            expression_has_aggregate_call(expr, frontend)
                || expression_has_aggregate_call(low, frontend)
                || expression_has_aggregate_call(high, frontend)
        }
        Expr::InList { expr, list, .. } => {
            expression_has_aggregate_call(expr, frontend)
                || list
                    .iter()
                    .any(|item| expression_has_aggregate_call(item, frontend))
        }
        Expr::Tuple(items) => items
            .iter()
            .any(|item| expression_has_aggregate_call(item, frontend)),
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            operand
                .as_deref()
                .is_some_and(|expr| expression_has_aggregate_call(expr, frontend))
                || conditions.iter().any(|when| {
                    expression_has_aggregate_call(&when.condition, frontend)
                        || expression_has_aggregate_call(&when.result, frontend)
                })
                || else_result
                    .as_deref()
                    .is_some_and(|expr| expression_has_aggregate_call(expr, frontend))
        }
        _ => false,
    }
}

fn select_is_aggregated(select: &Select, frontend: &dyn crate::dialect::FrontendOps) -> bool {
    if !matches!(&select.group_by, GroupByExpr::Expressions(exprs, _) if exprs.is_empty()) {
        return true;
    }
    let item_expr = |item: &SelectItem| match item {
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
            expression_has_aggregate_call(expr, frontend)
        }
        _ => false,
    };
    select.projection.iter().any(item_expr)
        || select
            .having
            .as_ref()
            .is_some_and(|expr| expression_has_aggregate_call(expr, frontend))
}

fn query_has_aggregate_call(query: &Query, frontend: &dyn crate::dialect::FrontendOps) -> bool {
    match query.body.as_ref() {
        SetExpr::Select(select) => select_is_aggregated(select, frontend),
        SetExpr::Query(inner) => query_has_aggregate_call(inner, frontend),
        SetExpr::SetOperation { left, right, .. } => {
            let branch = |body: &SetExpr| match body {
                SetExpr::Select(select) => select_is_aggregated(select, frontend),
                SetExpr::Query(inner) => query_has_aggregate_call(inner, frontend),
                SetExpr::SetOperation { .. } => false,
                _ => false,
            };
            branch(left) || branch(right)
        }
        _ => false,
    }
}

fn bound_has_correlated_aggregate_subquery(
    expr: ExprRef<'_>,
    binder: &Binder<'_>,
    frontend: &dyn crate::dialect::FrontendOps,
) -> bool {
    match expr.node() {
        ExprKind::ScalarSubquery { slot, .. } => {
            binder
                .scalar_subquery_correlated
                .get(*slot)
                .copied()
                .unwrap_or(false)
                && binder
                    .scalar_subqueries
                    .get(*slot)
                    .is_some_and(|capture| query_has_aggregate_call(&capture.query, frontend))
        }
        _ => trixdb_ir::expr::child_exprs(expr)
            .into_iter()
            .any(|child| bound_has_correlated_aggregate_subquery(child, binder, frontend)),
    }
}

fn bound_references_input_column(expr: ExprRef<'_>) -> bool {
    match expr.node() {
        ExprKind::Column { .. } => true,
        _ => trixdb_ir::expr::child_exprs(expr)
            .into_iter()
            .any(bound_references_input_column),
    }
}

/// Move `ORDER BY` keys that need the groups, a window or a subquery into the
/// select list, where those are computed. A key the list already holds names
/// its column; the others are appended and counted, and the caller drops them
/// from the result.
fn computed_order_keys<'q>(
    query: &'q Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<(std::borrow::Cow<'q, Query>, usize), DbError> {
    use std::borrow::Cow;
    let frontend = ctx.config.frontend();
    let computed = |key: &Expr| {
        walk::visit_expressions(key, |expr| {
            let found = match expr {
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => true,
                Expr::Function(function) => {
                    let name = function.name.to_string().to_uppercase();
                    function.over.is_some()
                        || name == "GROUPING"
                        || frontend.is_ordered_aggregate(&name)
                        || frontend
                            .builtin(&name)
                            .is_some_and(|def| matches!(def.kind, Builtin::Aggregate(_)))
                }
                _ => false,
            };
            if found {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
    };
    let (SetExpr::Select(select), Some(OrderByKind::Expressions(keys))) = (
        query.body.as_ref(),
        query.order_by.as_ref().map(|order| &order.kind),
    ) else {
        return Ok((Cow::Borrowed(query), 0));
    };
    if ctx.config.dialect() == Dialect::MySql
        && !select_is_aggregated(select, frontend)
        && let Some((position, _)) = keys
            .iter()
            .enumerate()
            .find(|(_, key)| expression_has_aggregate_call(&key.expr, frontend))
    {
        return Err(DbError::Rule(trixdb_core::Rule::AggregateInOrderBy(
            position + 1,
        )));
    }
    if !keys.iter().any(|key| computed(&key.expr)) {
        return Ok((Cow::Borrowed(query), 0));
    }
    let dialect = ctx.config.dialect();
    let aliases: Vec<(String, Expr)> = select
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::ExprWithAlias { expr, alias } => {
                // A heading pinned to its written spelling is quoted; the name
                // it answers to still folds.
                let name = if ctx.config.semantics().folds_inferred_names {
                    frontend.fold_unquoted(&alias.value)
                } else {
                    normalize_ident(alias, dialect)
                };
                Some((name, expr.clone()))
            }
            _ => None,
        })
        .collect();
    let mut query = query.clone();
    let SetExpr::Select(select) = query.body.as_mut() else {
        unreachable!("matched above");
    };
    let Some(OrderByKind::Expressions(keys)) = query.order_by.as_mut().map(|order| &mut order.kind)
    else {
        unreachable!("matched above");
    };
    let mut hidden = 0;
    for key in keys.iter_mut().filter(|key| computed(&key.expr)) {
        let listed = select
            .projection
            .iter()
            .take_while(|item| {
                matches!(
                    item,
                    SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }
                )
            })
            .position(|item| {
                matches!(
                    item,
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }
                        if *expr == key.expr
                )
            });
        let position = match listed {
            Some(position) => position,
            None if matches!(select.distinct, Some(Distinct::Distinct))
                && !ctx.config.semantics().distinct_orders_by_unselected =>
            {
                return Err(DbError::DistinctOrderByNotSelected(key.expr.to_string()));
            }
            None => {
                let mut expr = key.expr.clone();
                let _ = walk::visit_expressions_mut(&mut expr, |expr| {
                    if let Expr::Identifier(ident) = expr {
                        let name = normalize_ident(ident, dialect);
                        if let Some((_, aliased)) = aliases.iter().find(|(alias, _)| *alias == name)
                        {
                            *expr = Expr::Nested(Box::new(aliased.clone()));
                        }
                    }
                    ControlFlow::<()>::Continue(())
                });
                let name = format!("__TRIXDB_ORDER_{hidden}");
                select.projection.push(SelectItem::ExprWithAlias {
                    expr,
                    alias: sqlparser::ast::Ident::with_quote('"', name.clone()),
                });
                hidden += 1;
                key.expr = Expr::Identifier(sqlparser::ast::Ident::with_quote('"', name));
                continue;
            }
        };
        key.expr =
            Expr::Value(AstValue::Number((position + 1).to_string(), false).with_empty_span());
    }
    Ok((Cow::Owned(query), hidden))
}

/// The locking clauses of `query`.
fn row_locks(query: &Query, ctx: &ReadContext<'_, '_>) -> Result<Vec<RowLock>, DbError> {
    query
        .locks
        .iter()
        .map(|lock| {
            Ok(RowLock {
                of: lock
                    .of
                    .as_ref()
                    .map(|name| ctx.config.object_name_parts(name))
                    .transpose()?,
                spec: LogicalLockSpec {
                    exclusive: matches!(lock.lock_type, sqlparser::ast::LockType::Update),
                    // A `WAIT n` clause is not part of the syntax tree; lowering
                    // applies it from the executing statement.
                    wait: match lock.nonblock {
                        Some(sqlparser::ast::NonBlock::Nowait) => RowLockWait::NoWait,
                        Some(sqlparser::ast::NonBlock::SkipLocked) => RowLockWait::SkipLocked,
                        None => RowLockWait::Wait(std::time::Duration::from_secs(5)),
                    },
                },
            })
        })
        .collect()
}

fn locking_read(ctx: &ReadContext<'_, '_>) -> DbError {
    DbError::Rule(trixdb_core::Rule::LockingRead {
        in_view: !ctx.view_path.is_empty(),
    })
}

/// The clause that locks the rows of the view or inline view `qualifier`.
fn lock_of_view(qualifier: &str, ctx: &ReadContext<'_, '_>) -> Option<RowLock> {
    ctx.row_locks
        .iter()
        .find(|lock| match &lock.of {
            None => true,
            // An unqualified column may be the view's.
            Some(name) if ctx.config.semantics().locks_by_column => {
                name.len() < 2 || name[name.len() - 2] == qualifier
            }
            Some(name) => name.last().is_some_and(|name| name == qualifier),
        })
        .map(|lock| RowLock {
            of: None,
            spec: lock.spec,
        })
}

/// The base tables of one query block, with the names their columns carry.
fn base_tables<'p>(plan: &'p LogicalPlan, out: &mut Vec<(&'p str, &'p std::sync::Arc<TableDef>)>) {
    match plan {
        LogicalPlan::TableScan(scan) => out.push((&scan.qualifier, &scan.table)),
        LogicalPlan::Join { left, right, .. } => {
            base_tables(left, out);
            base_tables(right, out);
        }
        LogicalPlan::Lateral { left: input, .. }
        | LogicalPlan::ConnectBy { input, .. }
        | LogicalPlan::Project { input, .. }
        | LogicalPlan::Selection { input, .. } => base_tables(input, out),
        _ => {}
    }
}

/// The table rows the locking clauses of this block hold for each input row.
fn lock_targets(
    relation: &BoundRelation,
    ctx: &ReadContext<'_, '_>,
) -> Result<Vec<LogicalLockTarget>, DbError> {
    use trixdb_core::Rule;
    let columns = &relation.scope.columns;
    let mut tables = Vec::new();
    base_tables(&relation.plan, &mut tables);
    let mut targets = Vec::new();
    let mut named: Vec<String> = Vec::new();
    for lock in ctx.row_locks {
        let only = match &lock.of {
            None => None,
            Some(name) if ctx.config.semantics().locks_by_column => {
                let (column, qualifier) = name
                    .split_last()
                    .ok_or_else(|| DbError::Internal("empty name after OF".into()))?;
                let index = relation
                    .scope
                    .resolve(qualifier.last().map(String::as_str), column)?;
                columns[index].qualifier.clone()
            }
            Some(name) => {
                let name = name.last().cloned().unwrap_or_default();
                if !columns
                    .iter()
                    .any(|column| column.qualifier.as_ref() == Some(&name))
                {
                    return Err(DbError::Rule(Rule::LockTableUnknown(name)));
                }
                if named.contains(&name) {
                    return Err(DbError::Rule(Rule::LockTableRepeated(name)));
                }
                named.push(name.clone());
                Some(name)
            }
        };
        for (qualifier, table) in &tables {
            if only.as_ref().is_some_and(|only| only != qualifier) {
                continue;
            }
            let positions: Vec<usize> = columns
                .iter()
                .enumerate()
                .filter(|(_, column)| column.qualifier.as_deref() == Some(*qualifier))
                .map(|(index, _)| index)
                .collect();
            if positions.len() != table.columns.len() {
                return Err(DbError::Internal(format!(
                    "the columns of {qualifier} are not all in the joined row"
                )));
            }
            targets.push(LogicalLockTarget {
                table: std::sync::Arc::clone(table),
                columns: positions,
                spec: lock.spec,
            });
        }
    }
    Ok(targets)
}

fn rebase_order_key(
    expr: BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Result<BoundExpr, DbError> {
    match expr.node() {
        ExprKind::Column { index, .. } if *index < output_width => {
            let target = projection
                .get(*index)
                .ok_or_else(|| DbError::Internal("ORDER BY output index out of range".into()))?;
            if trixdb_ir::expr::contains_sequence_ref(target) {
                return Err(DbError::Unsupported(
                    "ORDER BY over a sequence-valued projection column is not supported".into(),
                ));
            }
            Ok(target.clone())
        }
        ExprKind::Column {
            index,
            data_type,
            declared,
        } if *index >= output_width => Ok(BoundExpr::column(
            *index - output_width,
            data_type.clone(),
            declared.clone(),
        )),
        _ => map_bound_children(&expr, |child| {
            rebase_order_key(child.to_expr(), projection, output_width)
        }),
    }
}

/// A selected projection expression equals the ORDER BY key, returned as its
/// zero-based column position. Only a plain select list maps positions to
/// result columns without expansion.
fn selected_projection_ordinal(query: &Query, expr: &Expr) -> Option<usize> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if !select.projection.iter().all(|item| {
        matches!(
            item,
            SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }
        )
    }) {
        return None;
    }
    select.projection.iter().position(|item| match item {
        SelectItem::UnnamedExpr(written) | SelectItem::ExprWithAlias { expr: written, .. } => {
            written == expr
        }
        _ => false,
    })
}

fn order_expr_as_usize(expr: &Expr, width: usize) -> Option<usize> {
    let Expr::Value(value) = expr else {
        return None;
    };
    let AstValue::Number(text, _) = &value.value else {
        return None;
    };
    let index = text.parse::<usize>().ok()?;
    (index > 0 && index <= width).then(|| index - 1)
}

/// `ENUM` values sort by their place in the declaration, not by spelling.
fn by_enum_position(key: BoundExpr) -> BoundExpr {
    match key.data_type() {
        DataType::Enum { .. } => BoundExpr::scalar(ScalarFunc::EnumOrdinal, vec![key]),
        _ => key,
    }
}

fn bind_order_expr(
    ordinal: Option<usize>,
    expr: &Expr,
    binder: &mut Binder<'_>,
    output_scope: &Scope,
    input_scope: Option<&Scope>,
    distinct_match: Option<(&Scope, &[BoundExpr])>,
    fold_output: bool,
) -> Result<BoundExpr, DbError> {
    if let Some(index) = ordinal {
        let column = output_scope
            .columns
            .get(index)
            .ok_or_else(|| DbError::ColumnNotFound(format!("ORDER BY position {}", index + 1)))?;
        return Ok(BoundExpr::column(
            index,
            column.data_type.clone(),
            column.declared.clone(),
        ));
    }
    // A name of this block hides the same name of an enclosing one, so the
    // enclosing block is out of reach until the input columns were tried too.
    let mut output_binder = binder.clone();
    output_binder.outer_scope = None;
    match output_binder.bind(expr, output_scope) {
        Ok(bound) => {
            output_binder.outer_scope = binder.outer_scope.take();
            *binder = output_binder;
            Ok(by_enum_position(bound))
        }
        Err(DbError::ColumnNotFound(_)) => {
            if fold_output {
                let folded = Scope {
                    columns: output_scope
                        .columns
                        .iter()
                        .cloned()
                        .map(|mut column| {
                            column.name = column.name.to_uppercase();
                            column
                        })
                        .collect(),
                    fulltext_indexes: output_scope.fulltext_indexes.clone(),
                };
                let mut trial = binder.clone();
                trial.outer_scope = None;
                if let Ok(bound) = trial.bind(expr, &folded) {
                    trial.outer_scope = binder.outer_scope.take();
                    *binder = trial;
                    return Ok(by_enum_position(bound));
                }
            }
            if let Some((distinct_input_scope, projection)) = distinct_match {
                let mut trial = binder.clone();
                if let Ok(bound_input) = trial.bind(expr, distinct_input_scope)
                    && let Some(index) = projection.iter().position(|p| *p == bound_input)
                    && index < output_scope.columns.len()
                {
                    *binder = trial;
                    return Ok(BoundExpr::column(
                        index,
                        output_scope.columns[index].data_type.clone(),
                        output_scope.columns[index].declared.clone(),
                    ));
                }
                return Err(DbError::DistinctOrderByNotSelected(format!("{expr}")));
            }
            let Some(input_scope) = input_scope else {
                return binder.bind(expr, output_scope).map(by_enum_position);
            };
            let combined = output_scope.merge(input_scope);
            binder.bind(expr, &combined).map(by_enum_position)
        }
        Err(error) => Err(error),
    }
}

/// A branch of a set operation whose columns become text where the operation
/// made them text. Writing a value out takes its own type, which the operation
/// no longer has; what is left in `targets` it converts itself.
fn with_text_columns(
    plan: LogicalPlan,
    schema: &[ColumnMeta],
    targets: &mut [Option<DataType>],
) -> LogicalPlan {
    let is_text = |data_type: &DataType| matches!(data_type, DataType::Varchar { .. });
    let mut converts = false;
    let mut physical_schema = schema.to_vec();
    let exprs = schema
        .iter()
        .zip(targets)
        .enumerate()
        .map(|(index, (column, target))| {
            let read = BoundExpr::column(index, column.data_type.clone(), String::new());
            if is_text(&column.data_type) || !target.as_ref().is_some_and(is_text) {
                return read;
            }
            converts = true;
            let text = target.take().expect("checked above");
            physical_schema[index].data_type = text.clone();
            BoundExpr::cast(read, text)
        })
        .collect();
    if !converts {
        return plan;
    }
    LogicalPlan::Project {
        input: Box::new(plan),
        exprs,
        subqueries: None,
        physical_schema,
        carry_input_for_order: false,
    }
}

/// Whether a FROM item names a materialized recursive `WITH` entry, which
/// has no table scan to own the selection.
fn names_cte_rows(relation: &TableFactor, ctx: &ReadContext<'_, '_>) -> bool {
    let TableFactor::Table { name, .. } = relation else {
        return false;
    };
    let [part] = name.0.as_slice() else {
        return false;
    };
    part.as_ident().is_some_and(|ident| {
        let name = normalize_ident(ident, ctx.config.dialect());
        ctx.cte_rows.iter().any(|cte| cte.name == name)
    })
}

/// The row limiting clause of a query block. An operand that is a constant is
/// checked here, so that preparing the statement reports it; a parameter is
/// read by each execution.
pub(super) fn bind_row_limit(
    query: &Query,
    binder: &mut Binder<'_>,
    clamped: bool,
) -> Result<Option<RowLimit<BoundExpr>>, DbError> {
    let mut operand = |expr: &Expr| binder.bind(expr, &Scope::default());
    let mut limit = RowLimit {
        offset: None,
        count: None,
        percent: false,
        ties: false,
        clamped,
    };
    match &query.limit_clause {
        None => {}
        Some(LimitClause::LimitOffset {
            limit: count,
            offset,
            limit_by,
        }) => {
            if !limit_by.is_empty() {
                return Err(DbError::Unsupported("LIMIT BY is not supported".into()));
            }
            limit.count = count.as_ref().map(&mut operand).transpose()?;
            limit.offset = offset
                .as_ref()
                .map(|offset| operand(&offset.value))
                .transpose()?;
        }
        Some(LimitClause::OffsetCommaLimit {
            offset,
            limit: count,
        }) => {
            limit.offset = Some(operand(offset)?);
            limit.count = Some(operand(count)?);
        }
    }
    if let Some(fetch) = &query.fetch {
        limit.count = Some(match &fetch.quantity {
            Some(quantity) => operand(quantity)?,
            None => BoundExpr::literal(Value::Int64(1)),
        });
        limit.percent = fetch.percent;
        limit.ties = fetch.with_ties;
    }
    if limit.offset.is_none() && limit.count.is_none() {
        return Ok(None);
    }
    let empty = Row::new(Vec::new());
    limit.resolve(|operand| {
        if trixdb_ir::expr::contains_open_value(operand) {
            Ok(Value::Int64(0))
        } else {
            operand.eval(&empty)
        }
    })?;
    Ok(Some(limit))
}

fn unify_branch_type(
    left: &DataType,
    right: &DataType,
    left_null: bool,
    right_null: bool,
    converts: bool,
    oracle: bool,
) -> Result<(DataType, bool, bool), DbError> {
    use trixdb_core::DataType as T;
    if left_null && right_null {
        return Ok((left.clone(), false, false));
    }
    if left_null {
        return Ok((right.clone(), true, false));
    }
    if right_null {
        return Ok((left.clone(), false, true));
    }
    if left == right {
        return Ok((left.clone(), false, false));
    }
    // Oracle combines CHAR and VARCHAR2 within the character type group.
    // Different CHAR widths also produce VARCHAR2 in a set operation.
    let oracle_character = |ty: &T| match ty {
        T::Varchar { max_len } => Some((false, *max_len)),
        T::Text(text) if matches!(text.kind, trixdb_core::TextKind::Char | trixdb_core::TextKind::Varchar2) =>
            Some((text.kind == trixdb_core::TextKind::Char, text.max_len)),
        _ => None,
    };
    let character_type = if oracle {
        match (oracle_character(left), oracle_character(right)) {
            (Some((lc, ll)), Some((rc, rl))) => {
                let len = match (ll, rl) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    _ => None,
                };
                Some(if lc && rc && ll == rl {
                    T::Text(trixdb_core::TextType::new(trixdb_core::TextKind::Char, len, true))
                } else {
                    T::Varchar { max_len: len }
                })
            }
            _ => None,
        }
    } else {
        None
    };
    let widened = if let Some(ty) = character_type {
        ty
    } else { match (left, right) {
        (T::Int64, T::Decimal { precision, scale })
        | (T::Decimal { precision, scale }, T::Int64) => T::Decimal {
            precision: *precision,
            scale: *scale,
        },
        (
            T::Decimal {
                precision: p1,
                scale: s1,
            },
            T::Decimal {
                precision: p2,
                scale: s2,
            },
        ) => T::Decimal {
            precision: (*p1).max(*p2),
            scale: (*s1).max(*s2),
        },
        (T::Float64, T::Int64 | T::Decimal { .. }) | (T::Int64 | T::Decimal { .. }, T::Float64) => {
            T::Float64
        }
        (T::Varchar { max_len: a }, T::Varchar { max_len: b }) => {
            let max_len = match (a, b) {
                (Some(a), Some(b)) => Some((*a).max(*b)),
                _ => None,
            };
            T::Varchar { max_len }
        }
        (T::Text(a), T::Text(b)) if a.kind == b.kind => {
            let max_len = match (a.max_len, b.max_len) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
            T::Text(trixdb_core::TextType::new(
                a.kind,
                max_len,
                a.bytes && b.bytes,
            ))
        }
        (T::Bytes, T::Blob) | (T::Blob, T::Bytes) => T::Blob,
        (a, b) if a.is_temporal() && b.is_temporal() => T::Timestamp {
            precision: trixdb_core::DEFAULT_TIMESTAMP_PRECISION,
        },
        _ if converts => T::Varchar { max_len: None },
        _ => {
            return Err(DbError::SetOperationTypeMismatch {
                left: format!("{left:?}"),
                right: format!("{right:?}"),
            });
        }
    }};
    let lc = &widened != left;
    let rc = &widened != right;
    Ok((widened, lc, rc))
}

#[allow(clippy::type_complexity)]
fn bind_set_branch<'t>(
    body: &SetExpr,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<Option<(LogicalPlan, Vec<ColumnMeta>, Vec<bool>)>, DbError> {
    match body {
        SetExpr::Select(select) => {
            // Each set-operation branch is an ordinary read in a MySQL
            // SERIALIZABLE transaction. The outer set operation has no row
            // identity of its own to lock.
            let locks = [RowLock {
                of: None,
                spec: LogicalLockSpec {
                    exclusive: false,
                    wait: RowLockWait::Wait(std::time::Duration::from_secs(5)),
                },
            }];
            let locked;
            let ctx = if ctx.row_locks.is_empty()
                && ctx.for_update.as_ref().is_some_and(|lock| lock.implicit_shared)
            {
                locked = ctx.with_row_locks(&locks);
                &locked
            } else {
                ctx
            };
            let Some(bound) = bind_select(select, ctx, binder, column_usage, BlockOrder::default())?
            else {
                return Ok(None);
            };
            if bound.deferred_projection.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            Ok(Some((
                bound.plan,
                bound.output_schema,
                bound.untyped_null_columns,
            )))
        }
        SetExpr::Query(query) => {
            let usage = analyze_query_column_usage(query, ctx.config.dialect());
            let _ = column_usage;
            let Some((bound, null_columns)) =
                bind_query_typed(query, ctx, &usage, binder.defer_binds)?
            else {
                binder.template_uncacheable = true;
                return Ok(None);
            };
            if bound.deferred_projection.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            binder.reaches(bound.outer_reach);
            let schema = bound.output_schema.clone();
            Ok(Some((
                LogicalPlan::Derived {
                    query: Box::new(bound),
                    output_schema: schema.clone(),
                },
                schema,
                null_columns,
            )))
        }
        SetExpr::SetOperation { .. } => {
            let Some(bound) = bind_set_operation_body(body, ctx, binder, column_usage)? else {
                return Ok(None);
            };
            Ok(Some((
                bound.plan,
                bound.output_schema,
                bound.untyped_null_columns,
            )))
        }
        other => {
            let name = match other {
                SetExpr::Values(_) => "VALUES",
                SetExpr::Insert(_) => "INSERT",
                SetExpr::Update(_) => "UPDATE",
                SetExpr::Delete(_) => "DELETE",
                SetExpr::Merge(_) => "MERGE",
                SetExpr::Table(_) => "TABLE",
                _ => unreachable!("supported set-operation branch"),
            };
            Err(DbError::Unsupported(format!(
                "set-operation branch shape {name} is not supported"
            )))
        }
    }
}

fn bind_set_operation_body<'t>(
    body: &SetExpr,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<Option<BoundSelect>, DbError> {
    let SetExpr::SetOperation {
        left,
        op,
        set_quantifier,
        right,
    } = body
    else {
        return Err(DbError::Internal(
            "bind_set_operation_body called with a non-set-operation body".into(),
        ));
    };
    match set_quantifier {
        SetQuantifier::None | SetQuantifier::All | SetQuantifier::Distinct => {}
        other => {
            return Err(DbError::Unsupported(format!(
                "set-operation quantifier {other:?} is not supported"
            )));
        }
    }

    // A locking clause after a set operation belongs to its last branch.
    let unlocked = ctx.with_row_locks(&[]);
    let Some((left_plan, left_schema, left_nulls)) =
        bind_set_branch(left, &unlocked, binder, column_usage)?
    else {
        return Ok(None);
    };
    let Some((right_plan, right_schema, right_nulls)) =
        bind_set_branch(right, ctx, binder, column_usage)?
    else {
        return Ok(None);
    };
    if left_schema.len() != right_schema.len() {
        return Err(DbError::SetOperationColumnCount {
            left: left_schema.len(),
            right: right_schema.len(),
        });
    }

    let mut unified_types = Vec::with_capacity(left_schema.len());
    let mut left_targets: Vec<Option<DataType>> = Vec::new();
    let mut right_targets: Vec<Option<DataType>> = Vec::new();
    let mut untyped_null_columns = Vec::with_capacity(left_schema.len());
    for (index, (l, r)) in left_schema.iter().zip(&right_schema).enumerate() {
        let left_null = left_nulls.get(index).copied().unwrap_or(false);
        let right_null = right_nulls.get(index).copied().unwrap_or(false);
        let (unified, lc, rc) = unify_branch_type(
            &l.data_type,
            &r.data_type,
            left_null,
            right_null,
            ctx.config.semantics().set_operations_convert,
            ctx.config.dialect() == Dialect::Oracle,
        )?;
        left_targets.push((lc && !left_null).then_some(unified.clone()));
        right_targets.push((rc && !right_null).then_some(unified.clone()));
        unified_types.push(unified);
        untyped_null_columns.push(left_null && right_null);
    }
    let infers_nullability = ctx.config.semantics().nullability == NullabilityRule::Operands;
    let output_schema: Vec<ColumnMeta> = left_schema
        .iter()
        .zip(&right_schema)
        .zip(&unified_types)
        .map(|((l, r), t)| {
            let mut col = l.clone();
            col.data_type = t.clone();
            // Oracle describes every column of a set operation as nullable.
            col.nullable = !infers_nullability || l.nullable || r.nullable;
            col
        })
        .collect();

    let to_coerced = |targets: Vec<Option<DataType>>| -> Option<Vec<DataType>> {
        if targets.iter().any(|t| t.is_some()) {
            Some(
                targets
                    .into_iter()
                    .zip(output_schema.iter())
                    .map(|(t, c)| t.unwrap_or_else(|| c.data_type.clone()))
                    .collect(),
            )
        } else {
            None
        }
    };
    let left_plan = with_text_columns(left_plan, &left_schema, &mut left_targets);
    let right_plan = with_text_columns(right_plan, &right_schema, &mut right_targets);
    let left_coercions = to_coerced(left_targets);
    let right_coercions = to_coerced(right_targets);

    let distinct_default = !matches!(set_quantifier, SetQuantifier::All);
    let plan = match op {
        SetOperator::Union => {
            let union_all = LogicalPlan::SetOp {
                left: Box::new(left_plan),
                right: Box::new(right_plan),
                op: trixdb_ir::spec::SetOperator::UnionAll,
                left_coercions,
                right_coercions,
                output_schema: output_schema.clone(),
            };
            if distinct_default {
                LogicalPlan::Distinct {
                    input: Box::new(union_all),
                    width: None,
                    output_schema: output_schema.clone(),
                }
            } else {
                union_all
            }
        }
        SetOperator::Intersect => LogicalPlan::SetOp {
            left: Box::new(left_plan),
            right: Box::new(right_plan),
            op: if distinct_default {
                trixdb_ir::spec::SetOperator::Intersect
            } else {
                trixdb_ir::spec::SetOperator::IntersectAll
            },
            left_coercions,
            right_coercions,
            output_schema: output_schema.clone(),
        },
        SetOperator::Except | SetOperator::Minus => LogicalPlan::SetOp {
            left: Box::new(left_plan),
            right: Box::new(right_plan),
            op: if distinct_default {
                trixdb_ir::spec::SetOperator::Except
            } else {
                trixdb_ir::spec::SetOperator::ExceptAll
            },
            left_coercions,
            right_coercions,
            output_schema: output_schema.clone(),
        },
    };

    Ok(Some(BoundSelect {
        plan,
        output_schema: output_schema.clone(),
        projection: Vec::new(),
        input_scope: scope_from_meta(&output_schema),
        distinct: false,
        has_grouping_sets: false,
        deferred_projection: None,
        untyped_null_columns,
    }))
}

fn bind_select<'t>(
    select: &Select,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
    order: BlockOrder,
) -> Result<Option<BoundSelect>, DbError> {
    let BlockOrder {
        carry_input_for_order,
        desc_order_hint,
        hidden,
    } = order;
    if ctx.config.dialect() == Dialect::MySql
        && select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(
            &select.from[0].relation,
            TableFactor::Table { name, .. }
                if name.0.len() == 1
                    && name.0[0].as_ident().is_some_and(|ident| {
                        ident.quote_style.is_none()
                            && ident.value.eq_ignore_ascii_case("DUAL")
                    })
        )
        && select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
            )
        })
    {
        return Err(DbError::Rule(trixdb_core::Rule::NoTablesUsed));
    }
    if select.into.is_some()
        || select.prewhere.is_some()
        || !select.lateral_views.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.qualify.is_some()
        || select.top.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported SELECT clause in embedded Oracle v1".into(),
        ));
    }

    binder.define_windows(&select.named_window)?;

    let selection_has_subquery = select
        .selection
        .as_ref()
        .is_some_and(expr_has_subquery_syntax);
    let simple_table = select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(select.from[0].relation, TableFactor::Table { .. })
        && !selection_has_subquery
        && select.connect_by.is_empty()
        && !names_cte_rows(&select.from[0].relation, ctx);
    let oracle = ctx.config.semantics().implicit_dual;
    let references_rownum = column_usage.unqualified.contains("ROWNUM")
        || column_usage.qualified.iter().any(|(_, column)| column == "ROWNUM");
    let simple_needs_rownum = simple_table && oracle && references_rownum;
    let simple_owns_selection = simple_table && oracle;

    let mut relation = if select.from.is_empty() {
        let mut scope = Scope::default();
        if oracle {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        BoundRelation {
            plan: LogicalPlan::Dual {
                output_schema: Vec::new(),
            },
            scope,
            filter: None,
            output_schema: Vec::new(),
        }
    } else {
        let mut bound: Option<BoundRelation> = None;
        for table_with_joins in &select.from {
            // A lateral body reads the items written before it, so it joins
            // them instead of its own list item alone.
            let before = if reads_sideways(table_with_joins) {
                bound.take()
            } else {
                None
            };
            let Some(one) = bind_table_with_joins(
                before,
                table_with_joins,
                ctx,
                binder,
                select.selection.as_ref(),
                ScanSelectionMode {
                    whole_selection_in_scope: simple_table,
                    owns_selection: simple_owns_selection,
                    needs_rownum: simple_needs_rownum,
                    desc_order_hint: desc_order_hint && simple_table,
                    below_hierarchy: !select.connect_by.is_empty(),
                },
                column_usage,
            )?
            else {
                return Ok(None);
            };
            bound = Some(match bound {
                None => one,
                Some(left) => cross_join_relation(left, one),
            });
        }
        let mut rel = bound.expect("from list checked non-empty");
        if !simple_table && oracle {
            rel.scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        rel
    };

    if !select.connect_by.is_empty() {
        relation = wrap_connect_by(relation, select, ctx, binder, column_usage)?;
    }

    let has_rownum = relation
        .scope
        .columns
        .iter()
        .any(|column| column.name == "ROWNUM");

    let (direct_filter, post_conjuncts, subqueries) = if simple_table {
        (relation.filter.take(), Vec::new(), None)
    } else if let Some(selection) = &select.selection {
        binder.allow_scalar_subqueries = true;
        let mut ast_conjuncts = Vec::new();
        collect_ast_conjuncts(selection, &mut ast_conjuncts);
        let mut bound_conjuncts = Vec::with_capacity(ast_conjuncts.len());
        for (position, ast) in ast_conjuncts.into_iter().enumerate() {
            match binder.bind(ast, &relation.scope) {
                Ok(expr) => bound_conjuncts.push(LogicalConjunct {
                    id: ConjunctId(position as u32),
                    expr,
                }),
                Err(error) => {
                    binder.allow_scalar_subqueries = false;
                    binder.scalar_subqueries.clear();
                    binder.scalar_subquery_correlated.clear();
                    return Err(error);
                }
            }
        }
        binder.allow_scalar_subqueries = false;
        let subqueries = take_subqueries(binder);
        (None, bound_conjuncts, subqueries)
    } else {
        (None, Vec::new(), None)
    };

    if direct_filter.is_some() || !post_conjuncts.is_empty() || has_rownum {
        let output_schema = relation.output_schema.clone();
        relation.plan = LogicalPlan::Selection {
            input: Box::new(relation.plan),
            scope: relation.scope.clone(),
            direct_filter,
            post_conjuncts,
            subqueries,
            has_rownum,
        };
        relation.output_schema = output_schema;
    }

    let input_scope = relation.scope.clone();
    let input_width = input_scope.columns.len();
    if !ctx.row_locks.is_empty() {
        let mut targets = lock_targets(&relation, ctx)?;
        if ctx
            .for_update
            .as_ref()
            .is_some_and(|lock| lock.implicit_shared)
        {
            // An explicit OF clause strengthens its named tables. Other
            // inputs still need the shared locks required by SERIALIZABLE.
            let shared = [RowLock {
                of: None,
                spec: LogicalLockSpec {
                    exclusive: false,
                    wait: RowLockWait::Wait(std::time::Duration::from_secs(5)),
                },
            }];
            for target in lock_targets(&relation, &ctx.with_row_locks(&shared))? {
                if !targets.iter().any(|existing| {
                    existing.table.id == target.table.id && existing.columns == target.columns
                }) {
                    targets.push(target);
                }
            }
        }
        if !targets.is_empty() {
            relation.plan = LogicalPlan::LockRows {
                input: Box::new(relation.plan),
                targets,
            };
        }
    }
    let (group_exprs, grouping_sets) = match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) => {
            bind_group_by(exprs, modifiers, binder, &input_scope)?
        }
        GroupByExpr::All(_) => {
            return Err(DbError::Unsupported("GROUP BY ALL is not supported".into()));
        }
    };
    let has_grouping_sets = grouping_sets.is_some();

    binder.grouping_group_exprs = Some(group_exprs.clone());
    binder.grouping_is_rollup = grouping_sets.is_some();
    binder.allow_sequence_refs = true;
    binder.allow_scalar_subqueries = true;
    binder.windows = Some((input_width, Vec::new()));
    let raw_projection = expand_projection(&select.projection, &input_scope, binder);
    let windows = binder
        .windows
        .take()
        .map_or_else(Vec::new, |(_, specs)| specs);
    binder.allow_sequence_refs = false;
    binder.allow_scalar_subqueries = false;
    let raw_projection = raw_projection?;
    let mut output_exprs = Vec::with_capacity(raw_projection.len());
    let mut output_names = Vec::with_capacity(raw_projection.len());
    for (expr, name) in raw_projection {
        output_exprs.push(expr);
        output_names.push(name);
    }
    let untyped_null_columns: Vec<bool> = output_exprs
        .iter()
        .map(|expr| matches!(expr.node(), ExprKind::Literal(Value::Null)))
        .collect();
    let projection_has_sequences = output_exprs
        .iter()
        .any(trixdb_ir::expr::contains_sequence_ref);

    let mut raw_having = select
        .having
        .as_ref()
        .map(|expr| with_subqueries(binder, |binder| binder.bind(expr, &input_scope)))
        .transpose()?;
    binder.grouping_group_exprs = None;
    binder.grouping_is_rollup = false;
    let mysql_scalar_aggregate_quirk = ctx.config.dialect() == Dialect::MySql
        && output_exprs.iter().any(|expr| {
            bound_has_correlated_aggregate_subquery(expr.as_ref(), binder, ctx.config.frontend())
        });
    let subqueries = take_subqueries(binder);
    let mut windows = windows;
    let mut has_aggregates = output_exprs.iter().any(contains_aggregate)
        || windows
            .iter()
            .any(|window| window_exprs(window).any(contains_aggregate))
        || raw_having.as_ref().is_some_and(contains_aggregate)
        || !group_exprs.is_empty()
        || grouping_sets.is_some();
    let mut input_scope = input_scope;
    let rule = ctx.config.semantics().nullability;
    let strict_strings = ctx.config.mysql().modes.strict();
    let enforce_group_by = ctx.config.dialect() != trixdb_core::Dialect::MySql
        || ctx
            .config
            .mysql()
            .modes
            .has(trixdb_core::SqlModes::ONLY_FULL_GROUP_BY);
    let grouped = has_aggregates;
    if !ctx.row_locks.is_empty()
        && ctx.config.semantics().locks_by_column
        && !ctx
            .for_update
            .as_ref()
            .is_some_and(|lock| lock.implicit_shared)
        && (grouped || select.distinct.is_some())
    {
        return Err(locking_read(ctx));
    }
    if grouped
        && group_exprs.is_empty()
        && ctx.config.semantics().grouped_list_subqueries
        && output_exprs.iter().any(reads_subquery)
    {
        return Err(DbError::Rule(trixdb_core::Rule::SelectNotSingleGroup));
    }
    let group_key = |index: usize| {
        group_exprs.iter().any(
            |group| matches!(group.node(), ExprKind::Column { index: key, .. } if *key == index),
        )
    };
    let aggregated_subqueries = |specs: &[AggregateSpec]| {
        let read = group_exprs.iter().any(reads_subquery)
            || specs.iter().any(|spec| {
                spec.arg.as_deref().is_some_and(reads_subquery)
                    || spec
                        .ordered
                        .iter()
                        .any(|o| o.keys.iter().any(|key| reads_subquery(&key.expr)))
            });
        subqueries.clone().filter(|_| read)
    };
    if has_aggregates
        && (!windows.is_empty() || output_exprs.iter().chain(&raw_having).any(reads_subquery))
    {
        // Windows and subqueries see the groups, so the groups become rows of
        // their own first: the representative input row, then the aggregates.
        // Input columns keep their positions, which is what the captured
        // subqueries refer to.
        if enforce_group_by {
            validate_grouped_references(
                &output_exprs,
                raw_having.as_ref(),
                &group_exprs,
                input_width,
            )?;
        }
        for window in &windows {
            for expr in window_exprs(window) {
                if enforce_group_by && !grouped_expression_valid(expr, &group_exprs, input_width) {
                    return Err(DbError::Rule(trixdb_core::Rule::SelectNotGrouped));
                }
            }
        }
        let mut specs: Vec<AggregateSpec> = Vec::new();
        for expr in output_exprs.iter_mut().chain(raw_having.as_mut()) {
            *expr = collect_aggregates(&*expr, &mut specs);
        }
        for window in &mut windows {
            for expr in window_exprs_mut(window) {
                *expr = collect_aggregates(&*expr, &mut specs);
            }
        }
        reject_grouping_in_aggregates(&specs)?;
        let grouping_active = grouping_sets.is_some();
        let column_nullable = |index: usize| {
            group_exprs.is_empty()
                || input_scope
                    .columns
                    .get(index)
                    .is_none_or(|column| column.nullable)
        };
        let nullability = NullabilityInput {
            rule,
            column: &column_nullable,
            aggregates: &specs,
            group_key: &group_key,
            strict_strings,
        };
        let mut groups = input_scope.clone();
        for (index, column) in groups.columns.iter_mut().enumerate() {
            column.nullable = column_nullable(index);
        }
        let mut group_outputs: Vec<BoundExpr> = input_scope
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                BoundExpr::column(index, column.data_type.clone(), column.declared.clone())
            })
            .collect();
        if grouping_active {
            for (index, group) in group_exprs.iter().enumerate() {
                groups.columns.push(ScopeColumn::new(
                    format!("__GROUP_KEY{index}"),
                    None,
                    group.data_type(),
                    true,
                ));
                group_outputs.push(BoundExpr::column(
                    input_width + index,
                    group.data_type(),
                    String::new(),
                ));
            }
            for index in 0..group_exprs.len() {
                groups.columns.push(
                    ScopeColumn::new(format!("__GROUP_FLAG{index}"), None, DataType::Int64, true)
                        .with_nullable(false),
                );
                group_outputs.push(BoundExpr::column(
                    input_width + group_exprs.len() + index,
                    DataType::Int64,
                    String::new(),
                ));
            }
        }
        for (index, spec) in specs.iter().enumerate() {
            let expr = BoundExpr::aggregate_ref(index);
            groups.columns.push(
                ScopeColumn::new(
                    format!("__AGGREGATE{index}"),
                    None,
                    BoundExpr::aggregate(spec.clone()).data_type(),
                    true,
                )
                .with_nullable(nullability.nullable(&expr)),
            );
            group_outputs.push(expr);
        }
        let overlay = GroupingOverlay {
            group_exprs: &group_exprs,
            active: grouping_active,
        };
        for expr in output_exprs.iter_mut().chain(raw_having.as_mut()) {
            *expr = over_groups(expr, input_width, &specs, &overlay)?;
        }
        for window in &mut windows {
            for expr in window_exprs_mut(window) {
                *expr = over_groups(expr, input_width, &specs, &overlay)?;
            }
        }
        relation.plan = LogicalPlan::Aggregate {
            input: Box::new(relation.plan),
            input_width,
            group_exprs: group_exprs.clone(),
            grouping_sets: grouping_sets.clone(),
            subqueries: aggregated_subqueries(&specs),
            specs,
            output_exprs: group_outputs,
            having: None,
            physical_schema: groups.column_meta(true),
            carry_input_for_order: false,
        };
        if let Some(having) = raw_having.take() {
            relation.plan = LogicalPlan::Selection {
                input: Box::new(relation.plan),
                scope: groups.clone(),
                direct_filter: None,
                post_conjuncts: vec![LogicalConjunct {
                    id: ConjunctId(0),
                    expr: having,
                }],
                subqueries: subqueries.clone(),
                has_rownum: false,
            };
        }
        input_scope = groups;
        has_aggregates = false;
    }
    if !windows.is_empty() {
        if projection_has_sequences {
            return Err(DbError::Unsupported(
                "sequence references are not supported with analytic functions".into(),
            ));
        }
        // The appended columns are real input positions for the projection
        // and for ORDER BY, but invisible to name resolution.
        for (i, spec) in windows.iter().enumerate() {
            let nullable = nullability_of_window(rule, strict_strings, &input_scope, spec);
            input_scope.columns.push(
                ScopeColumn::new(format!("__WINDOW{i}"), None, spec.data_type.clone(), true)
                    .with_nullable(nullable),
            );
        }
        let output_schema = input_scope.column_meta(true);
        relation.plan = LogicalPlan::Window {
            input: Box::new(relation.plan),
            specs: windows,
            output_schema,
        };
    }

    if projection_has_sequences
        && (grouped
            || !group_exprs.is_empty()
            || raw_having.is_some()
            || matches!(select.distinct, Some(Distinct::Distinct)))
    {
        return Err(DbError::Unsupported(
            "sequence references are not supported in grouped, aggregate or DISTINCT queries"
                .into(),
        ));
    }

    let column_nullable = |index: usize| {
        (has_aggregates && group_exprs.is_empty())
            || input_scope
                .columns
                .get(index)
                .is_none_or(|column| column.nullable)
    };
    let nullability = NullabilityInput {
        rule,
        column: &column_nullable,
        aggregates: &[],
        group_key: &group_key,
        strict_strings,
    };

    if projection_has_sequences {
        // Note: if projection also contains scalar subqueries alongside sequences,
        // lower them in access_path if needed, or resolve via deferred_projection.
        let output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| {
                output_column_meta(
                    expr,
                    name.clone(),
                    ctx.config.frontend().result_type(expr),
                    nullability.nullable(expr),
                    &input_scope,
                )
            })
            .collect();
        return Ok(Some(BoundSelect {
            plan: relation.plan,
            output_schema,
            input_scope,
            projection: Vec::new(),
            distinct: false,
            has_grouping_sets,
            deferred_projection: Some(output_exprs),
            untyped_null_columns,
        }));
    }

    let projection_snapshot = output_exprs.clone();
    let mut output_schema: Vec<ColumnMeta>;
    if has_aggregates {
        if enforce_group_by {
            validate_grouped_references(
                &output_exprs,
                raw_having.as_ref(),
                &group_exprs,
                input_width,
            )?;
        }
        let mut specs: Vec<AggregateSpec> = Vec::new();
        output_exprs = output_exprs
            .iter()
            .map(|expr| collect_aggregates(expr, &mut specs))
            .collect();
        raw_having = raw_having
            .as_ref()
            .map(|expr| collect_aggregates(expr, &mut specs));
        reject_grouping_in_aggregates(&specs)?;
        let rewrite = GroupingOutput {
            group_exprs: &group_exprs,
            input_width,
            active: grouping_sets.is_some(),
        };
        output_exprs = output_exprs
            .iter()
            .map(|expr| rewrite.rewrite(expr))
            .collect::<Result<Vec<_>, _>>()?;
        raw_having = raw_having
            .as_ref()
            .map(|expr| rewrite.rewrite(expr))
            .transpose()?;
        let nullability = NullabilityInput {
            aggregates: &specs,
            ..nullability
        };
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| {
                output_column_meta(
                    expr,
                    name.clone(),
                    aggregate_aware_type(expr, &specs, ctx.config.frontend()),
                    nullability.nullable(expr),
                    &input_scope,
                )
            })
            .collect();
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        relation.plan = LogicalPlan::Aggregate {
            input: Box::new(relation.plan),
            input_width,
            subqueries: aggregated_subqueries(&specs),
            group_exprs: group_exprs.clone(),
            grouping_sets,
            specs,
            output_exprs,
            having: raw_having,
            physical_schema,
            carry_input_for_order,
        };
    } else {
        if raw_having.is_some() {
            return Err(DbError::TypeMismatch(
                "HAVING requires aggregation or GROUP BY".into(),
            ));
        }
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| {
                output_column_meta(
                    expr,
                    name.clone(),
                    ctx.config.frontend().result_type(expr),
                    nullability.nullable(expr),
                    &input_scope,
                )
            })
            .collect();
        if mysql_scalar_aggregate_quirk && group_exprs.is_empty() {
            for (column, expr) in output_schema.iter_mut().zip(&output_exprs) {
                if bound_references_input_column(expr.as_ref()) {
                    column.nullable = true;
                    column.not_null_from_key = false;
                }
            }
        }
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        relation.plan = LogicalPlan::Project {
            input: Box::new(relation.plan),
            exprs: output_exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        };
    }

    if matches!(select.distinct, Some(Distinct::Distinct)) {
        let distinct_schema = relation.plan.output_schema().to_vec();
        relation.plan = LogicalPlan::Distinct {
            input: Box::new(relation.plan),
            width: (carry_input_for_order || hidden > 0).then_some(output_schema.len() - hidden),
            output_schema: distinct_schema,
        };
    } else if matches!(select.distinct, Some(Distinct::On(_))) {
        return Err(DbError::Unsupported("DISTINCT ON is not supported".into()));
    }

    let projection = if grouped {
        Vec::new()
    } else {
        projection_snapshot
    };
    Ok(Some(BoundSelect {
        plan: relation.plan,
        output_schema,
        input_scope,
        projection,
        distinct: matches!(select.distinct, Some(Distinct::Distinct)),
        has_grouping_sets,
        deferred_projection: None,
        untyped_null_columns,
    }))
}

fn output_column_meta(
    expr: &BoundExpr,
    name: String,
    data_type: DataType,
    nullable: bool,
    input_scope: &Scope,
) -> ColumnMeta {
    let not_null_from_key = matches!(
        expr.node(),
        ExprKind::Column { index, .. }
            if input_scope
                .columns
                .get(*index)
                .is_some_and(|column| column.not_null_from_key)
    );
    ColumnMeta::new(name, data_type, nullable).with_not_null_from_key(not_null_from_key)
}

fn schema_with_input_carry(
    output_schema: &[ColumnMeta],
    input_scope: &Scope,
    carry: bool,
) -> Vec<ColumnMeta> {
    let mut schema = output_schema.to_vec();
    if carry {
        schema.extend(
            input_scope
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    ColumnMeta::new(
                        format!("__TRIXDB_ORDER_CARRY_{index}"),
                        column.data_type.clone(),
                        column.nullable,
                    )
                }),
        );
    }
    schema
}

fn aggregate_aware_type(
    expr: &BoundExpr,
    specs: &[AggregateSpec],
    frontend: &dyn crate::dialect::FrontendOps,
) -> DataType {
    if let ExprKind::AggregateRef(index) = expr.node()
        && let Some(spec) = specs.get(*index)
    {
        return frontend.result_type(&BoundExpr::aggregate(spec.clone()));
    }
    frontend.result_type(expr)
}

/// The expressions a window evaluates for each row.
fn window_exprs(window: &WindowSpec) -> impl Iterator<Item = &BoundExpr> {
    let aggregate = match &window.func {
        WindowFunc::Aggregate(spec) => Some(spec),
        _ => None,
    };
    window
        .args
        .iter()
        .chain(&window.partition)
        .chain(window.order.iter().map(|key| &key.expr))
        .chain(aggregate.into_iter().flat_map(|spec| {
            spec.arg.as_deref().into_iter().chain(
                spec.ordered
                    .iter()
                    .flat_map(|o| o.keys.iter().map(|key| &key.expr)),
            )
        }))
        .chain(
            window
                .frame
                .iter()
                .flat_map(|frame| frame.start.key().into_iter().chain(frame.end.key())),
        )
}

fn window_exprs_mut(window: &mut WindowSpec) -> impl Iterator<Item = &mut BoundExpr> {
    let aggregate = match &mut window.func {
        WindowFunc::Aggregate(spec) => Some(spec),
        _ => None,
    };
    window
        .args
        .iter_mut()
        .chain(&mut window.partition)
        .chain(window.order.iter_mut().map(|key| &mut key.expr))
        .chain(aggregate.into_iter().flat_map(|spec| {
            let AggregateSpec { arg, ordered, .. } = &mut **spec;
            arg.as_deref_mut().into_iter().chain(
                ordered
                    .iter_mut()
                    .flat_map(|o| o.keys.iter_mut().map(|key| &mut key.expr)),
            )
        }))
        .chain(
            window
                .frame
                .iter_mut()
                .flat_map(|frame| frame.start.key_mut().into_iter().chain(frame.end.key_mut())),
        )
}

fn nullability_of_window(
    rule: NullabilityRule,
    strict_strings: bool,
    scope: &Scope,
    window: &WindowSpec,
) -> bool {
    NullabilityInput {
        rule,
        column: &|index| {
            scope
                .columns
                .get(index)
                .is_none_or(|column| column.nullable)
        },
        aggregates: &[],
        group_key: &|_| false,
        strict_strings,
    }
    .window(window)
}

/// Rewrite GROUP BY expressions and GROUPING() markers in grouped result
/// expressions. Direct output of a grouping set slot reads the synthetic key
/// column the executor fills per group (NULL when the slot is rolled up) and
/// GROUPING() reads the corresponding super-aggregate flags.
struct GroupingOutput<'a> {
    group_exprs: &'a [BoundExpr],
    input_width: usize,
    active: bool,
}

impl GroupingOutput<'_> {
    fn rewrite(&self, expr: &BoundExpr) -> Result<BoundExpr, DbError> {
        if !self.active && !contains_grouping_marker(expr) {
            return Ok(expr.clone());
        }
        if self.active
            && let Some(index) = self
                .group_exprs
                .iter()
                .position(|group| group.as_ref() == expr.as_ref())
        {
            return Ok(grouped_key_column(expr, self.input_width + index));
        }
        if let Some(marker) = grouping_marker_indices(expr) {
            let flag_base = self
                .active
                .then_some(self.input_width + self.group_exprs.len());
            return grouping_bits(marker, flag_base);
        }
        match expr.node() {
            ExprKind::AggregateRef(_) => Ok(expr.clone()),
            _ => map_bound_children(expr, |child| self.rewrite(&child.to_expr())),
        }
    }
}

struct GroupingOverlay<'a> {
    group_exprs: &'a [BoundExpr],
    active: bool,
}

fn bind_group_expr(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    with_subqueries(binder, |binder| binder.bind(expr, scope))
}

fn intern_group_expr(
    group_exprs: &mut Vec<BoundExpr>,
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
) -> Result<usize, DbError> {
    let bound = bind_group_expr(binder, expr, scope)?;
    if let Some(index) = group_exprs
        .iter()
        .position(|existing| existing.as_ref() == bound.as_ref())
    {
        return Ok(index);
    }
    group_exprs.push(bound);
    Ok(group_exprs.len() - 1)
}

fn rollup_sets(elements: &[Vec<usize>]) -> Vec<Vec<usize>> {
    (0..=elements.len())
        .rev()
        .map(|take| {
            let mut set = Vec::new();
            for element in &elements[..take] {
                for index in element {
                    if !set.contains(index) {
                        set.push(*index);
                    }
                }
            }
            set
        })
        .collect()
}

fn cube_sets(elements: &[Vec<usize>]) -> Result<Vec<Vec<usize>>, DbError> {
    if elements.len() > 16 {
        return Err(DbError::Unsupported(
            "GROUP BY CUBE supports at most 16 expressions".into(),
        ));
    }
    let count = 1usize << elements.len();
    let mut sets = Vec::with_capacity(count);
    for mask in (0..count).rev() {
        let mut set = Vec::new();
        for (position, element) in elements.iter().enumerate() {
            if mask & (1 << position) != 0 {
                for index in element {
                    if !set.contains(index) {
                        set.push(*index);
                    }
                }
            }
        }
        sets.push(set);
    }
    Ok(sets)
}

/// Grouping sets as lists of GROUP BY positions.
type GroupingSets = Option<Vec<Vec<usize>>>;

/// The grouping sets of one GROUP BY clause. `None` is an ordinary GROUP BY
/// whose single implicit set is the whole expression list.
fn bind_group_by(
    exprs: &[Expr],
    modifiers: &[sqlparser::ast::GroupByWithModifier],
    binder: &mut Binder<'_>,
    scope: &Scope,
) -> Result<(Vec<BoundExpr>, GroupingSets), DbError> {
    let has_special = exprs.iter().any(|expr| {
        matches!(
            expr,
            Expr::GroupingSets(_) | Expr::Cube(_) | Expr::Rollup(_)
        )
    });
    if modifiers.is_empty() && !has_special {
        let mut group_exprs = Vec::with_capacity(exprs.len());
        for expr in exprs {
            group_exprs.push(bind_group_expr(binder, expr, scope)?);
        }
        return Ok((group_exprs, None));
    }
    if !modifiers.is_empty() {
        if has_special {
            return Err(DbError::Unsupported(
                "GROUP BY modifiers cannot be combined with grouping expressions".into(),
            ));
        }
        if modifiers.len() != 1 {
            return Err(DbError::Syntax(
                "multiple GROUP BY modifiers are not allowed".into(),
            ));
        }
        match &modifiers[0] {
            sqlparser::ast::GroupByWithModifier::Rollup => {
                if exprs.is_empty() {
                    return Err(DbError::Syntax(
                        "GROUP BY ... WITH ROLLUP requires an expression".into(),
                    ));
                }
                let mut group_exprs = Vec::with_capacity(exprs.len());
                for expr in exprs {
                    group_exprs.push(bind_group_expr(binder, expr, scope)?);
                }
                let elements: Vec<Vec<usize>> =
                    (0..group_exprs.len()).map(|index| vec![index]).collect();
                Ok((group_exprs, Some(rollup_sets(&elements))))
            }
            sqlparser::ast::GroupByWithModifier::Cube => Err(DbError::Syntax(
                "GROUP BY ... WITH CUBE is not supported".into(),
            )),
            sqlparser::ast::GroupByWithModifier::Totals => Err(DbError::Syntax(
                "GROUP BY ... WITH TOTALS is not supported".into(),
            )),
            sqlparser::ast::GroupByWithModifier::GroupingSets(_) => Err(DbError::Syntax(
                "GROUP BY ... WITH GROUPING SETS is not supported".into(),
            )),
        }
    } else {
        let mysql = binder.dialect() == Dialect::MySql;
        let mut group_exprs = Vec::new();
        let mut sets: Vec<Vec<usize>> = vec![Vec::new()];
        for expr in exprs {
            let options: Vec<Vec<usize>> = match expr {
                Expr::Rollup(elements) => {
                    if elements.is_empty() {
                        return Err(DbError::Syntax(
                            "ROLLUP requires at least one expression".into(),
                        ));
                    }
                    let mut bound_elements = Vec::with_capacity(elements.len());
                    for element in elements {
                        let mut indices = Vec::new();
                        for inner in element {
                            let index = intern_group_expr(&mut group_exprs, binder, inner, scope)?;
                            if !indices.contains(&index) {
                                indices.push(index);
                            }
                        }
                        bound_elements.push(indices);
                    }
                    rollup_sets(&bound_elements)
                }
                Expr::Cube(elements) => {
                    if mysql {
                        return Err(DbError::Syntax(
                            "GROUP BY CUBE is not supported in MySQL".into(),
                        ));
                    }
                    if elements.is_empty() {
                        return Err(DbError::Syntax(
                            "CUBE requires at least one expression".into(),
                        ));
                    }
                    let mut bound_elements = Vec::with_capacity(elements.len());
                    for element in elements {
                        let mut indices = Vec::new();
                        for inner in element {
                            let index = intern_group_expr(&mut group_exprs, binder, inner, scope)?;
                            if !indices.contains(&index) {
                                indices.push(index);
                            }
                        }
                        bound_elements.push(indices);
                    }
                    cube_sets(&bound_elements)?
                }
                Expr::GroupingSets(rows) => {
                    if mysql {
                        return Err(DbError::Syntax(
                            "GROUP BY GROUPING SETS is not supported in MySQL".into(),
                        ));
                    }
                    if rows.is_empty() {
                        return Err(DbError::Syntax(
                            "GROUPING SETS requires at least one set".into(),
                        ));
                    }
                    let mut options = Vec::with_capacity(rows.len());
                    for row in rows {
                        let mut indices = Vec::new();
                        for inner in row {
                            let index = intern_group_expr(&mut group_exprs, binder, inner, scope)?;
                            if !indices.contains(&index) {
                                indices.push(index);
                            }
                        }
                        options.push(indices);
                    }
                    options
                }
                _ => {
                    let index = intern_group_expr(&mut group_exprs, binder, expr, scope)?;
                    vec![vec![index]]
                }
            };
            let mut combined = Vec::with_capacity(sets.len().saturating_mul(options.len()));
            for existing in &sets {
                for option in &options {
                    let mut set = existing.clone();
                    for index in option {
                        if !set.contains(index) {
                            set.push(*index);
                        }
                    }
                    combined.push(set);
                }
            }
            sets = combined;
        }
        Ok((group_exprs, Some(sets)))
    }
}

fn grouping_marker_indices(expr: &BoundExpr) -> Option<Result<Vec<usize>, DbError>> {
    let ExprKind::Scalar {
        func: ScalarFunc::Grouping,
        args,
    } = expr.node()
    else {
        return None;
    };
    Some(
        args.iter()
            .map(|arg| match arg.node() {
                ExprKind::Literal(Value::Int64(index)) if *index >= 0 => Ok(*index as usize),
                _ => Err(DbError::Internal(
                    "malformed GROUPING marker argument".into(),
                )),
            })
            .collect(),
    )
}

fn grouped_key_column(expr: &BoundExpr, slot: usize) -> BoundExpr {
    let declared = match expr.node() {
        ExprKind::Column { declared, .. } => declared.clone(),
        _ => String::new(),
    };
    BoundExpr::column(slot, expr.data_type(), declared)
}

fn grouping_bits(
    marker: Result<Vec<usize>, DbError>,
    flag_base: Option<usize>,
) -> Result<BoundExpr, DbError> {
    let indices = marker?;
    let args = match flag_base {
        Some(base) => indices
            .into_iter()
            .map(|index| BoundExpr::column(base + index, DataType::Int64, String::new()))
            .collect(),
        None => Vec::new(),
    };
    Ok(BoundExpr::scalar(ScalarFunc::GroupingBits, args))
}

fn contains_grouping_marker(expr: &BoundExpr) -> bool {
    if matches!(
        expr.node(),
        ExprKind::Scalar {
            func: ScalarFunc::Grouping,
            ..
        }
    ) {
        return true;
    }
    trixdb_ir::expr::child_exprs(expr.as_ref())
        .into_iter()
        .any(|child| contains_grouping_marker(&child.to_expr()))
}

fn reject_grouping_in_aggregates(specs: &[AggregateSpec]) -> Result<(), DbError> {
    if specs
        .iter()
        .any(|spec| spec.inputs().any(contains_grouping_marker))
    {
        return Err(DbError::Syntax(
            "GROUPING is not allowed inside an aggregate function".into(),
        ));
    }
    Ok(())
}

/// `expr` over rows that are the input row followed by the aggregates. Window
/// results, bound to the positions after the input row, move past those.
fn over_groups(
    expr: &BoundExpr,
    input_width: usize,
    specs: &[AggregateSpec],
    grouping: &GroupingOverlay<'_>,
) -> Result<BoundExpr, DbError> {
    if grouping.active
        && let Some(index) = grouping
            .group_exprs
            .iter()
            .position(|group| group.as_ref() == expr.as_ref())
    {
        return Ok(grouped_key_column(expr, input_width + index));
    }
    if let Some(marker) = grouping_marker_indices(expr) {
        let flag_base = grouping
            .active
            .then_some(input_width + grouping.group_exprs.len());
        return grouping_bits(marker, flag_base);
    }
    let extra = if grouping.active {
        grouping.group_exprs.len() * 2
    } else {
        0
    };
    match expr.node() {
        ExprKind::AggregateRef(index) => Ok(BoundExpr::column(
            input_width + extra + *index,
            BoundExpr::aggregate(specs[*index].clone()).data_type(),
            String::new(),
        )),
        ExprKind::Column {
            index,
            data_type,
            declared,
        } if *index >= input_width => Ok(BoundExpr::column(
            *index + extra + specs.len(),
            data_type.clone(),
            declared.clone(),
        )),
        _ => map_bound_children(expr, |child| {
            over_groups(&child.to_expr(), input_width, specs, grouping)
        }),
    }
}

/// Columns from `input_width` on are results computed over the groups.
fn grouped_expression_valid<'a>(
    expr: impl Into<ExprRef<'a>>,
    group_exprs: &[BoundExpr],
    input_width: usize,
) -> bool {
    let expr = expr.into();
    if group_exprs.iter().any(|group| group.as_ref() == expr) {
        return true;
    }
    match expr.node() {
        ExprKind::Literal(_) | ExprKind::Aggregate(_) | ExprKind::AggregateRef(_) => true,
        ExprKind::Column { index, .. } => *index >= input_width,
        _ => trixdb_ir::expr::child_exprs(expr)
            .into_iter()
            .all(|child| grouped_expression_valid(child, group_exprs, input_width)),
    }
}

fn validate_grouped_references(
    output_exprs: &[BoundExpr],
    having: Option<&BoundExpr>,
    group_exprs: &[BoundExpr],
    input_width: usize,
) -> Result<(), DbError> {
    for expr in output_exprs {
        if !grouped_expression_valid(expr, group_exprs, input_width) {
            return Err(DbError::Rule(if group_exprs.is_empty() {
                trixdb_core::Rule::SelectNotSingleGroup
            } else {
                trixdb_core::Rule::SelectNotGrouped
            }));
        }
    }
    if let Some(having) = having
        && !grouped_expression_valid(having, group_exprs, input_width)
    {
        return Err(DbError::Rule(trixdb_core::Rule::HavingNotGrouped));
    }
    Ok(())
}

fn wrap_connect_by(
    mut relation: BoundRelation,
    select: &sqlparser::ast::Select,
    ctx: &ReadContext<'_, '_>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<BoundRelation, DbError> {
    if !ctx.config.semantics().connect_by {
        return Err(DbError::Unsupported(
            "CONNECT BY is not supported in the MySQL dialect".into(),
        ));
    }
    let mut relationships: Vec<Expr> = Vec::new();
    let mut nocycle = false;
    let mut start_with: Option<Expr> = None;
    for clause in &select.connect_by {
        match clause {
            ConnectByKind::ConnectBy {
                nocycle: nc,
                relationships: rels,
                ..
            } => {
                if !relationships.is_empty() {
                    return Err(DbError::Unsupported(
                        "multiple CONNECT BY clauses are not valid".into(),
                    ));
                }
                nocycle = *nc;
                relationships.extend(rels.iter().cloned());
            }
            ConnectByKind::StartWith { condition, .. } => {
                if start_with.is_some() {
                    return Err(DbError::Unsupported(
                        "multiple START WITH clauses are not valid".into(),
                    ));
                }
                start_with = Some((**condition).clone());
            }
        }
    }
    if relationships.is_empty() {
        return Err(DbError::Unsupported(
            "CONNECT BY requires a join condition".into(),
        ));
    }

    let scan_width = relation
        .scope
        .columns
        .iter()
        .position(|column| column.name == "ROWNUM")
        .unwrap_or(relation.scope.columns.len());
    let scan_scope = Scope {
        columns: relation.scope.columns[..scan_width].to_vec(),
        fulltext_indexes: relation.scope.fulltext_indexes.clone(),
    };
    let mut child_columns = scan_scope.columns.clone();
    child_columns.push(ScopeColumn::new("LEVEL", None, DataType::Int64, true));
    let child_scope = Scope {
        columns: child_columns,
        fulltext_indexes: scan_scope.fulltext_indexes.clone(),
    };

    let start_bound = start_with
        .as_ref()
        .map(|expr| binder.bind(expr, &scan_scope))
        .transpose()?;

    let combined = relationships
        .into_iter()
        .reduce(|left, right| Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        })
        .expect("non-empty checked");
    binder.prior_scope = Some((child_scope.clone(), scan_width + 1));
    let bound_result = binder.bind(&combined, &child_scope);
    binder.prior_scope = None;
    let condition = bound_result?;

    let mut has_prior = false;
    let _ = walk::visit_expressions(&combined, |expr| {
        if matches!(expr, Expr::Prior(_)) {
            has_prior = true;
        }
        ControlFlow::<(), ()>::Continue(())
    });

    let siblings = binder
        .sibling_order
        .take()
        .unwrap_or_default()
        .iter()
        .map(|key| {
            let desc = key.options.asc == Some(false);
            Ok(WindowOrderKey {
                expr: binder.bind(&key.expr, &scan_scope)?,
                desc,
                nulls_first: key
                    .options
                    .nulls_first
                    .unwrap_or_else(|| ctx.config.semantics().nulls_first(desc)),
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;

    let (mut paths, mut names) = (Vec::new(), Vec::<String>::new());
    let wants_leaf = column_usage
        .unqualified
        .iter()
        .any(|name| name.starts_with("CONNECT_BY_IS"));
    let mut path_error = None;
    let _ = walk::visit_expressions(select, |expr| {
        let found = match expr {
            Expr::Prefixed { prefix, value }
                if prefix.value.eq_ignore_ascii_case("CONNECT_BY_ROOT") =>
            {
                Some(binder.bind(value, &child_scope).map(HierarchyPath::Root))
            }
            Expr::Function(function)
                if function
                    .name
                    .to_string()
                    .eq_ignore_ascii_case("SYS_CONNECT_BY_PATH") =>
            {
                Some(bind_path(function, binder, &child_scope))
            }
            _ => None,
        };
        match found {
            Some(Ok(path)) => {
                let name = expr.to_string();
                if !names.contains(&name) {
                    names.push(name);
                    paths.push(path);
                }
            }
            Some(Err(error)) => {
                path_error = Some(error);
                return ControlFlow::Break(());
            }
            None => {}
        }
        ControlFlow::Continue(())
    });
    if let Some(error) = path_error {
        return Err(error);
    }

    // The operator appends these after the scanned columns, in this order.
    let mut appended: Vec<(String, DataType)> = vec![
        ("LEVEL".into(), DataType::Int64),
        ("CONNECT_BY_ISLEAF".into(), DataType::Int64),
        ("CONNECT_BY_ISCYCLE".into(), DataType::Int64),
    ];
    appended.extend(names.into_iter().zip(&paths).map(|(name, path)| {
        let data_type = match path {
            HierarchyPath::Root(expr) => expr.data_type(),
            HierarchyPath::Path(..) => DataType::Varchar { max_len: None },
        };
        (name, data_type)
    }));
    let mut output_schema = relation.output_schema.clone();
    for (offset, (name, data_type)) in appended.into_iter().enumerate() {
        relation.scope.columns.insert(
            scan_width + offset,
            ScopeColumn::new(name.clone(), None, data_type.clone(), true),
        );
        output_schema.insert(
            scan_width + offset,
            ColumnMeta::new(name, data_type, offset >= 3),
        );
    }
    relation.plan = LogicalPlan::ConnectBy {
        input: Box::new(relation.plan),
        condition,
        start_with: start_bound,
        nocycle,
        has_prior,
        scan_width,
        extras: Box::new(HierarchyExtras {
            siblings,
            paths,
            wants_leaf,
        }),
        output_schema: output_schema.clone(),
    };
    relation.output_schema = output_schema;
    Ok(relation)
}

fn bind_path(
    function: &sqlparser::ast::Function,
    binder: &mut Binder<'_>,
    scope: &Scope,
) -> Result<HierarchyPath, DbError> {
    let args: Vec<&Expr> = match &function.args {
        sqlparser::ast::FunctionArguments::List(list) => list
            .args
            .iter()
            .filter_map(|arg| match arg {
                sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(e)) => {
                    Some(e)
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let [value, separator] = args[..] else {
        return Err(DbError::Rule(trixdb_core::Rule::SysConnectByPathArguments));
    };
    let separator = binder.bind(separator, scope)?;
    let ExprKind::Literal(Value::Varchar(separator)) = separator.node() else {
        return Err(DbError::Rule(trixdb_core::Rule::SysConnectByPathSeparator));
    };
    Ok(HierarchyPath::Path(
        binder.bind(value, scope)?,
        separator.clone(),
    ))
}

/// Take the `ORDER SIBLINGS BY` keys off a query (see the parser's marker).
fn split_sibling_order(
    query: &Query,
) -> (
    std::borrow::Cow<'_, Query>,
    Option<Vec<sqlparser::ast::OrderByExpr>>,
) {
    use std::borrow::Cow;
    if let Some(OrderByKind::Expressions(keys)) = query.order_by.as_ref().map(|o| &o.kind)
        && let Some(Expr::Identifier(first)) = keys.first().map(|k| &k.expr)
        && first.value == "TRIXDB$SIBLINGS"
    {
        let rest = keys[1..].to_vec();
        let mut unordered = query.clone();
        unordered.order_by = None;
        return (Cow::Owned(unordered), Some(rest));
    }
    (Cow::Borrowed(query), None)
}

fn cross_join_relation(left: BoundRelation, right: BoundRelation) -> BoundRelation {
    let left_width = left.scope.columns.len();
    let right_width = right.scope.columns.len();
    let merged_scope = left.scope.merge(&right.scope);
    let output_schema = merged_scope.column_meta(true);
    let plan = LogicalPlan::Join {
        left: Box::new(left.plan),
        right: Box::new(right.plan),
        join_type: JoinType::Cross,
        predicate: None,
        subqueries: None,
        coalesce_pairs: Vec::new(),
        left_width,
        right_width,
        left_scope: left.scope,
        merged_scope: merged_scope.clone(),
        output_schema: output_schema.clone(),
        right_candidate: None,
        propagate_enforced: true,
    };
    BoundRelation {
        plan,
        scope: merged_scope,
        filter: None,
        output_schema,
    }
}

/// One FROM factor considered by the bounded inner join search. Only base
/// tables with fresh statistics take part; anything whose shape or estimate
/// is unknown keeps the written order.
struct JoinOrderFactor {
    qualifier: String,
    table: std::sync::Arc<TableDef>,
    stats: std::sync::Arc<trixdb_catalog::TableStats>,
}

/// One top-level ON comparison or conjunction of comparisons, with the
/// factors it references and the selectivity divisor used for costing.
struct JoinOrderPredicate<'a> {
    expr: &'a Expr,
    factors: Vec<usize>,
    divisor: u128,
}

enum JoinOrderOperand {
    Column { factor: usize, column: usize },
    Literal,
}

struct JoinOrderPlan<'a> {
    order: Vec<usize>,
    predicates: Vec<JoinOrderPredicate<'a>>,
}

fn join_order_operand(
    expr: &Expr,
    factors: &[JoinOrderFactor],
    dialect: trixdb_core::Dialect,
) -> Option<JoinOrderOperand> {
    match expr {
        Expr::Nested(inner) => join_order_operand(inner, factors, dialect),
        Expr::Value(_) => Some(JoinOrderOperand::Literal),
        Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
            let qualifier = normalize_ident(&parts[parts.len() - 2], dialect);
            let name = normalize_ident(&parts[parts.len() - 1], dialect);
            let factor = factors
                .iter()
                .position(|factor| factor.qualifier == qualifier)?;
            let column = factors[factor].table.column_index(&name)?;
            Some(JoinOrderOperand::Column { factor, column })
        }
        _ => None,
    }
}

fn join_order_factor(factor: &TableFactor, ctx: &ReadContext<'_, '_>) -> Option<JoinOrderFactor> {
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return None;
    };
    if args.is_some()
        || !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return None;
    }
    let parts = ctx.config.object_name_parts(name).ok()?;
    let (schema, table_name) = ctx.config.resolve_schema_name(&parts);
    if parts.len() == 1 && ctx.cte_rows.iter().rev().any(|cte| cte.name == table_name) {
        return None;
    }
    let (object_schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
    let table = ctx.catalog.table(&object_schema, &object)?.clone();
    let extra = ctx
        .pending_stat_churn
        .and_then(|map| map.get(&table.id).copied())
        .unwrap_or(0);
    let stats = ctx.catalog.statistics().get_with_pending_churn(
        table.id,
        table.definition_version,
        extra,
    )?;
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect()))
        .unwrap_or(table_name);
    Some(JoinOrderFactor {
        qualifier,
        table,
        stats,
    })
}

fn join_order_plan<'a>(
    table: &'a sqlparser::ast::TableWithJoins,
    selection: Option<&Expr>,
    ctx: &ReadContext<'_, '_>,
) -> Option<JoinOrderPlan<'a>> {
    if ctx.for_update.is_some()
        || ctx
            .instr
            .as_ref()
            .is_some_and(|instr| instr.controls.force_merge_join)
        || selection.is_some_and(expr_has_subquery_syntax)
    {
        return None;
    }
    let factor_count = table.joins.len() + 1;
    // Two-table joins already have the left order chosen by the statement and
    // are where the indexed/merge strategies are measured; search starts at
    // three factors and is bounded to eight for dynamic programming.
    if !(3..=64).contains(&factor_count) {
        return None;
    }
    let mut on_exprs = Vec::with_capacity(table.joins.len());
    for join in &table.joins {
        match &join.join_operator {
            JoinOperator::Join(JoinConstraint::On(expr))
            | JoinOperator::Inner(JoinConstraint::On(expr)) => on_exprs.push(expr),
            _ => return None,
        }
    }
    let mut factor_asts = Vec::with_capacity(factor_count);
    factor_asts.push(&table.relation);
    for join in &table.joins {
        factor_asts.push(&join.relation);
    }
    let mut factors = Vec::with_capacity(factor_count);
    for factor in &factor_asts {
        factors.push(join_order_factor(factor, ctx)?);
    }
    // Qualifiers must identify factors uniquely so predicate connectivity is
    // unambiguous.
    for (index, factor) in factors.iter().enumerate() {
        if factors[..index]
            .iter()
            .any(|earlier| earlier.qualifier == factor.qualifier)
        {
            return None;
        }
    }
    let mut predicates = Vec::with_capacity(on_exprs.len());
    for expr in on_exprs {
        let mut conjuncts = Vec::new();
        collect_ast_conjuncts(expr, &mut conjuncts);
        let mut referenced = Vec::new();
        let mut divisor: u128 = 1;
        for conjunct in conjuncts {
            let mut conjunct = conjunct;
            while let Expr::Nested(inner) = conjunct {
                conjunct = inner;
            }
            let Expr::BinaryOp { left, op, right } = conjunct else {
                return None;
            };
            if !matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
            ) {
                return None;
            }
            let left = join_order_operand(left, &factors, ctx.config.dialect())?;
            let right = join_order_operand(right, &factors, ctx.config.dialect())?;
            if matches!(left, JoinOrderOperand::Literal)
                && matches!(right, JoinOrderOperand::Literal)
            {
                return None;
            }
            let distinct = |factor: usize, column: usize| -> u128 {
                factors[factor].stats.columns.get(&column).map_or_else(
                    || u128::from(factors[factor].stats.rows.max(1)),
                    |stats| u128::from(stats.distinct.max(1)),
                )
            };
            let piece = if *op == BinaryOperator::Eq {
                match (&left, &right) {
                    (
                        JoinOrderOperand::Column {
                            factor: lf,
                            column: lc,
                        },
                        JoinOrderOperand::Column {
                            factor: rf,
                            column: rc,
                        },
                    ) => distinct(*lf, *lc).max(distinct(*rf, *rc)),
                    (JoinOrderOperand::Column { factor, column }, _) => distinct(*factor, *column),
                    (_, JoinOrderOperand::Column { factor, column }) => distinct(*factor, *column),
                    _ => 3,
                }
            } else {
                3
            };
            divisor = divisor.saturating_mul(piece.max(1)).min(1_000_000_000_000);
            for operand in [&left, &right] {
                if let JoinOrderOperand::Column { factor, .. } = operand
                    && !referenced.contains(factor)
                {
                    referenced.push(*factor);
                }
            }
        }
        if referenced.is_empty() {
            return None;
        }
        referenced.sort_unstable();
        predicates.push(JoinOrderPredicate {
            expr,
            factors: referenced,
            divisor,
        });
    }

    // Connected components: predicates with two or more factors connect them;
    // a component of one factor is already ordered.
    let mut adjacency = vec![0u64; factors.len()];
    for predicate in &predicates {
        if predicate.factors.len() >= 2 {
            for &left in &predicate.factors {
                for &right in &predicate.factors {
                    if left != right {
                        adjacency[left] |= 1u64 << right;
                    }
                }
            }
        }
    }
    let estimate = |mask: u64, local: &[usize], local_predicates: &[(Vec<usize>, u128)]| -> u128 {
        let mut rows: u128 = 1;
        for (bit, &factor) in local.iter().enumerate() {
            if mask & (1u64 << bit) != 0 {
                rows = rows.saturating_mul(u128::from(factors[factor].stats.rows));
                if rows == 0 {
                    return 0;
                }
            }
        }
        for (refs, divisor) in local_predicates {
            if refs.iter().all(|bit| mask & (1u64 << bit) != 0) {
                rows = (rows / (*divisor).max(1)).max(1);
            }
        }
        rows
    };
    let mut order = Vec::with_capacity(factor_count);
    let mut seen = vec![false; factor_count];
    for start in 0..factor_count {
        if seen[start] {
            continue;
        }
        let mut component = Vec::new();
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(factor) = stack.pop() {
            component.push(factor);
            for (other, is_seen) in seen.iter_mut().enumerate() {
                if !*is_seen && adjacency[factor] & (1u64 << other) != 0 {
                    *is_seen = true;
                    stack.push(other);
                }
            }
        }
        component.sort_unstable();
        if component.len() == 1 {
            order.push(component[0]);
            continue;
        }
        let local_predicates: Vec<(Vec<usize>, u128)> = predicates
            .iter()
            .filter_map(|predicate| {
                let mut refs = Vec::new();
                for &factor in &predicate.factors {
                    let bit = component.iter().position(|&member| member == factor)?;
                    refs.push(bit);
                }
                Some((refs, predicate.divisor))
            })
            .collect();
        let local_order = if component.len() <= 8 {
            let count = 1usize << component.len();
            let mut dp: Vec<Option<(u128, Vec<usize>)>> = vec![None; count];
            for bit in 0..component.len() {
                let mask = 1u64 << bit;
                let rows = estimate(mask, &component, &local_predicates);
                dp[(1u64 << bit) as usize] = Some((rows, vec![bit]));
            }
            for mask in 1u64..count as u64 {
                let Some((cost, order_so_far)) = dp[mask as usize].clone() else {
                    continue;
                };
                for next in 0..component.len() {
                    if mask & (1u64 << next) != 0 {
                        continue;
                    }
                    let has_edge = predicates.iter().any(|predicate| {
                        predicate.factors.contains(&component[next])
                            && predicate.factors.iter().any(|factor| {
                                mask & (1u64
                                    << component
                                        .iter()
                                        .position(|member| member == factor)
                                        .unwrap())
                                    != 0
                            })
                    });
                    if !has_edge {
                        continue;
                    }
                    let new_mask = mask | (1u64 << next);
                    let rows = estimate(new_mask, &component, &local_predicates);
                    let leaf_rows = factors[component[next]].stats.rows as u128;
                    let new_cost = cost.saturating_add(rows).saturating_add(leaf_rows);
                    let mut new_order = order_so_far.clone();
                    new_order.push(next);
                    let replace = match &dp[new_mask as usize] {
                        None => true,
                        Some((known_cost, known_order)) => {
                            new_cost < *known_cost
                                || (new_cost == *known_cost && new_order < *known_order)
                        }
                    };
                    if replace {
                        dp[new_mask as usize] = Some((new_cost, new_order));
                    }
                }
            }
            let mut chosen = dp[count - 1]
                .as_ref()
                .expect("connected component reached")
                .1
                .clone();
            for entry in &mut chosen {
                *entry = component[*entry];
            }
            chosen
        } else {
            let mut remaining: Vec<usize> = component.clone();
            let mut mask = 0u64;
            let start = remaining
                .iter()
                .copied()
                .min_by_key(|&factor| {
                    let bit = component
                        .iter()
                        .position(|member| *member == factor)
                        .unwrap();
                    (estimate(1u64 << bit, &component, &local_predicates), factor)
                })
                .expect("component nonempty");
            order.push(start);
            mask |= 1u64
                << component
                    .iter()
                    .position(|member| *member == start)
                    .unwrap();
            remaining.retain(|&factor| factor != start);
            while !remaining.is_empty() {
                let next = remaining
                    .iter()
                    .copied()
                    .filter(|&factor| {
                        predicates.iter().any(|predicate| {
                            predicate.factors.contains(&factor)
                                && predicate.factors.iter().any(|other| {
                                    let other_bit = component
                                        .iter()
                                        .position(|member| member == other)
                                        .unwrap();
                                    mask & (1u64 << other_bit) != 0
                                })
                        })
                    })
                    .min_by_key(|&factor| {
                        let bit = component
                            .iter()
                            .position(|member| *member == factor)
                            .unwrap();
                        (
                            estimate(mask | (1u64 << bit), &component, &local_predicates),
                            factor,
                        )
                    })
                    .or_else(|| remaining.iter().copied().min());
                let Some(next) = next else { break };
                order.push(next);
                let bit = component.iter().position(|member| *member == next).unwrap();
                mask |= 1u64 << bit;
                remaining.retain(|&factor| factor != next);
            }
            continue;
        };
        order.extend(local_order);
    }
    if order
        .iter()
        .enumerate()
        .all(|(index, factor)| index == *factor)
    {
        return None;
    }
    Some(JoinOrderPlan { order, predicates })
}

fn bind_table_with_joins_ordered<'t>(
    table: &sqlparser::ast::TableWithJoins,
    plan: JoinOrderPlan<'_>,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    mode: ScanSelectionMode,
    column_usage: &QueryColumnUsage,
) -> Result<Option<BoundRelation>, DbError> {
    let scan_selection = selection.filter(|_| {
        table.joins.iter().all(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Join(_) | JoinOperator::Inner(_) | JoinOperator::CrossJoin(_)
            )
        })
    });
    let mut factor_asts: Vec<&TableFactor> = Vec::with_capacity(plan.order.len());
    factor_asts.push(&table.relation);
    for join in &table.joins {
        factor_asts.push(&join.relation);
    }
    let mut leaf_scopes: Vec<Option<Scope>> = vec![None; factor_asts.len()];
    let mut left: Option<BoundRelation> = None;
    let mut applied = vec![false; plan.predicates.len()];
    for (position, &factor_index) in plan.order.iter().enumerate() {
        let factor = factor_asts[factor_index];
        if position == 0 {
            let Some(bound) =
                bind_table_factor(factor, ctx, binder, scan_selection, mode, column_usage)?
            else {
                return Ok(None);
            };
            leaf_scopes[factor_index] = Some(bound.scope.clone());
            left = Some(bound);
            continue;
        }
        let prefix_factors = &plan.order[..=position];
        let active: Vec<usize> = plan
            .predicates
            .iter()
            .enumerate()
            .filter_map(|(index, predicate)| {
                (!applied[index]
                    && predicate
                        .factors
                        .iter()
                        .all(|factor| prefix_factors.contains(factor)))
                .then_some(index)
            })
            .collect();
        for &index in &active {
            applied[index] = true;
        }
        let active_exprs: Vec<&Expr> = active
            .iter()
            .map(|&index| plan.predicates[index].expr)
            .collect();
        let left_relation = left.take().expect("seed bound first");
        let right_candidate = bind_right_join_candidate(
            &left_relation.scope,
            factor,
            &active_exprs,
            JoinType::Inner,
            ctx,
            binder,
        );
        let Some(right) = bind_table_factor(
            factor,
            ctx,
            binder,
            scan_selection,
            ScanSelectionMode {
                whole_selection_in_scope: false,
                owns_selection: false,
                needs_rownum: false,
                desc_order_hint: false,
                below_hierarchy: mode.below_hierarchy,
            },
            column_usage,
        )?
        else {
            return Ok(None);
        };
        leaf_scopes[factor_index] = Some(right.scope.clone());
        let left_width = left_relation.scope.columns.len();
        let right_width = right.scope.columns.len();
        let merged_scope = left_relation.scope.merge(&right.scope);
        let mut predicate: Option<BoundExpr> = None;
        for expr in active_exprs {
            let bound = binder.bind(expr, &merged_scope)?;
            predicate = Some(match predicate {
                None => bound,
                Some(existing) => BoundExpr::binary(existing, BinaryOp::And, bound),
            });
        }
        let output_schema = merged_scope.column_meta(true);
        let join_plan = LogicalPlan::Join {
            left: Box::new(left_relation.plan),
            right: Box::new(right.plan),
            join_type: JoinType::Inner,
            predicate,
            subqueries: None,
            coalesce_pairs: Vec::new(),
            left_width,
            right_width,
            left_scope: left_relation.scope,
            merged_scope: merged_scope.clone(),
            output_schema: output_schema.clone(),
            right_candidate: Some(right_candidate),
            propagate_enforced: false,
        };
        left = Some(BoundRelation {
            plan: join_plan,
            scope: merged_scope,
            filter: None,
            output_schema,
        });
    }
    let joined = left.expect("at least one factor");
    let leaf_widths: Vec<usize> = leaf_scopes
        .iter()
        .map(|scope| scope.as_ref().expect("every factor bound").columns.len())
        .collect();
    let mut original_scope = Scope::default();
    for scope in &leaf_scopes {
        original_scope = original_scope.merge(scope.as_ref().expect("every factor bound"));
    }
    let output_schema = original_scope.column_meta(true);
    let mut offsets = vec![0usize; factor_asts.len()];
    let mut offset = 0usize;
    for &factor_index in &plan.order {
        offsets[factor_index] = offset;
        offset += leaf_widths[factor_index];
    }
    let mut exprs = Vec::with_capacity(original_scope.columns.len());
    for (factor_index, &width) in leaf_widths.iter().enumerate() {
        for local in 0..width {
            let new_index = offsets[factor_index] + local;
            let column = &original_scope.columns[exprs.len()];
            exprs.push(BoundExpr::column(
                new_index,
                column.data_type.clone(),
                column.declared.clone(),
            ));
        }
    }
    let plan = LogicalPlan::Project {
        input: Box::new(joined.plan),
        exprs,
        subqueries: None,
        physical_schema: output_schema.clone(),
        carry_input_for_order: false,
    };
    Ok(Some(BoundRelation {
        plan,
        scope: original_scope,
        filter: None,
        output_schema,
    }))
}

fn bind_right_join_candidate(
    left_scope: &Scope,
    factor: &TableFactor,
    on_exprs: &[&Expr],
    join_type: JoinType,
    ctx: &ReadContext<'_, '_>,
    binder: &Binder<'_>,
) -> LogicalRightJoinCandidate {
    let mut reject_reason: Option<&'static str> = None;
    let mut unsupported_syntax = false;
    let mut table_out = None;
    let mut qualifier_out = String::new();
    let mut constraint_on = None;

    if join_type != JoinType::Inner {
        reject_reason.get_or_insert("merge join supports inner joins only");
    }
    if on_exprs.is_empty() {
        reject_reason.get_or_insert("merge join requires an ON equality constraint");
    }
    if let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    {
        if args.is_some()
            || !with_hints.is_empty()
            || !partitions.is_empty()
            || !index_hints.is_empty()
            || alias
                .as_ref()
                .is_some_and(|alias| !alias.columns.is_empty())
        {
            unsupported_syntax = true;
            reject_reason.get_or_insert("merge right input uses unsupported table syntax");
        } else if let Ok(parts) = ctx.config.object_name_parts(name) {
            let (schema, table_name) = ctx.config.resolve_schema_name(&parts);
            let (object_schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
            if let Some(table) = ctx.catalog.table(&object_schema, &object) {
                if table.partition.is_some() {
                    reject_reason.get_or_insert("merge right table is partitioned");
                }
                let qualifier = alias
                    .as_ref()
                    .map(|alias| normalize_ident(&alias.name, ctx.config.dialect()))
                    .unwrap_or_else(|| table_name.clone());
                qualifier_out = qualifier.clone();
                if !on_exprs.is_empty() {
                    let right_scope = table.scope(Some(qualifier));
                    let merged_scope = left_scope.merge(&right_scope);
                    let mut combined: Option<BoundExpr> = None;
                    let mut failed = false;
                    for expr in on_exprs {
                        let Ok(bound) = binder.clone().bind(expr, &merged_scope) else {
                            failed = true;
                            break;
                        };
                        combined = Some(match combined {
                            None => bound,
                            Some(existing) => BoundExpr::binary(existing, BinaryOp::And, bound),
                        });
                    }
                    if !failed {
                        constraint_on = combined;
                    }
                }
                table_out = Some(table);
            } else {
                reject_reason.get_or_insert("merge right table not found");
            }
        } else {
            reject_reason.get_or_insert("merge right table not found");
        }
    } else {
        reject_reason.get_or_insert("merge right input must be a base table");
    }

    LogicalRightJoinCandidate {
        table: table_out,
        qualifier: qualifier_out,
        constraint_on,
        reject_reason,
        unsupported_syntax,
        count_only: false,
    }
}

fn is_lateral(factor: &TableFactor) -> bool {
    matches!(factor, TableFactor::Derived { lateral: true, .. })
}

/// Whether a FROM item has a lateral body that can be joined to what precedes
/// the item. A RIGHT or FULL join keeps the item apart.
fn reads_sideways(table: &sqlparser::ast::TableWithJoins) -> bool {
    (is_lateral(&table.relation) || table.joins.iter().any(|join| is_lateral(&join.relation)))
        && !table.joins.iter().any(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Right(_) | JoinOperator::RightOuter(_) | JoinOperator::FullOuter(_)
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn bind_table_with_joins<'t>(
    before: Option<BoundRelation>,
    table: &sqlparser::ast::TableWithJoins,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    mode: ScanSelectionMode,
    column_usage: &QueryColumnUsage,
) -> Result<Option<BoundRelation>, DbError> {
    if !mode.below_hierarchy
        && before.is_none()
        && let Some(plan) = join_order_plan(table, selection, ctx)
    {
        return bind_table_with_joins_ordered(
            table,
            plan,
            ctx,
            binder,
            selection,
            mode,
            column_usage,
        );
    }
    let scan_selection = selection.filter(|_| {
        table.joins.iter().all(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Join(_) | JoinOperator::Inner(_) | JoinOperator::CrossJoin(_)
            )
        })
    });
    // The first relation keeps every row through LEFT joins too, so a WHERE
    // conjunct on it alone selects the same rows before the joins as after.
    let first_scan_selection = selection.filter(|_| {
        table.joins.iter().all(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Join(_)
                    | JoinOperator::Inner(_)
                    | JoinOperator::CrossJoin(_)
                    | JoinOperator::Left(_)
                    | JoinOperator::LeftOuter(_)
            )
        })
    });
    let no_constraint = JoinConstraint::None;
    let mut left = match (before, &table.relation) {
        (
            Some(before),
            TableFactor::Derived {
                lateral: true,
                subquery,
                alias,
                ..
            },
        ) => {
            let Some(joined) = bind_lateral_join(
                before,
                subquery,
                alias.as_ref(),
                JoinType::Cross,
                &no_constraint,
                ctx,
                binder,
            )?
            else {
                return Ok(None);
            };
            joined
        }
        (before, relation) => {
            let Some(first) = bind_table_factor(
                relation,
                ctx,
                binder,
                first_scan_selection,
                mode,
                column_usage,
            )?
            else {
                return Ok(None);
            };
            match before {
                Some(before) => cross_join_relation(before, first),
                None => first,
            }
        }
    };
    for join in &table.joins {
        let (join_type, constraint) = match &join.join_operator {
            JoinOperator::CrossApply => (JoinType::Cross, &no_constraint),
            JoinOperator::OuterApply => (JoinType::Left, &no_constraint),
            JoinOperator::Join(constraint)
            | JoinOperator::Inner(constraint)
            | JoinOperator::StraightJoin(constraint) => (JoinType::Inner, constraint),
            JoinOperator::Left(constraint) | JoinOperator::LeftOuter(constraint) => {
                (JoinType::Left, constraint)
            }
            JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint) => {
                (JoinType::Right, constraint)
            }
            JoinOperator::FullOuter(constraint) => (JoinType::Full, constraint),
            JoinOperator::CrossJoin(constraint) => (JoinType::Cross, constraint),
            other => return Err(super::unsupported_join(other)),
        };
        // The right side of APPLY reads the left without saying LATERAL.
        let applied = matches!(
            join.join_operator,
            JoinOperator::CrossApply | JoinOperator::OuterApply
        );
        if let TableFactor::Derived {
            lateral,
            subquery,
            alias,
            ..
        } = &join.relation
            && (*lateral || applied)
        {
            let Some(joined) = bind_lateral_join(
                left,
                subquery,
                alias.as_ref(),
                join_type,
                constraint,
                ctx,
                binder,
            )?
            else {
                return Ok(None);
            };
            left = joined;
            continue;
        }
        let on_exprs: Vec<&Expr> = match constraint {
            JoinConstraint::On(expr) => vec![expr],
            _ => Vec::new(),
        };
        let right_candidate = bind_right_join_candidate(
            &left.scope,
            &join.relation,
            &on_exprs,
            join_type,
            ctx,
            binder,
        );
        let Some(right) = bind_table_factor(
            &join.relation,
            ctx,
            binder,
            scan_selection,
            ScanSelectionMode {
                whole_selection_in_scope: false,
                owns_selection: false,
                needs_rownum: false,
                desc_order_hint: false,
                below_hierarchy: mode.below_hierarchy,
            },
            column_usage,
        )?
        else {
            return Ok(None);
        };
        let left_width = left.scope.columns.len();
        let right_width = right.scope.columns.len();
        let (left_rows, right_rows) = match join_type {
            JoinType::Left => (left.scope.clone(), right.scope.clone().null_extended()),
            JoinType::Right => (left.scope.clone().null_extended(), right.scope.clone()),
            JoinType::Full => (
                left.scope.clone().null_extended(),
                right.scope.clone().null_extended(),
            ),
            _ => (left.scope.clone(), right.scope.clone()),
        };
        let mut merged_scope = left_rows.merge(&right_rows);
        let using_columns: Vec<String> = match constraint {
            JoinConstraint::Using(columns) => columns
                .iter()
                .filter_map(|object| {
                    ctx.config
                        .object_name_parts(object)
                        .ok()
                        .and_then(|mut parts| parts.pop())
                })
                .collect(),
            JoinConstraint::Natural => {
                left.scope
                    .columns
                    .iter()
                    .filter(|column| !column.hidden && !column.invisible)
                    .filter(|column| {
                        right.scope.columns.iter().any(|right| {
                            !right.hidden && !right.invisible && right.name == column.name
                        })
                    })
                    .map(|column| column.name.clone())
                    .collect()
            }
            _ => Vec::new(),
        };
        let predicate = match constraint {
            JoinConstraint::On(expr) => Some(with_subqueries(binder, |binder| {
                binder.bind(expr, &merged_scope)
            })?),
            JoinConstraint::None => None,
            JoinConstraint::Using(_) | JoinConstraint::Natural => {
                if using_columns.is_empty() {
                    None
                } else {
                    Some(build_using_predicate(
                        &using_columns,
                        &left.scope,
                        &right.scope,
                        left_width,
                    )?)
                }
            }
        };
        let subqueries = take_subqueries(binder);
        // A condition that reads a subquery is evaluated on the joined row, not
        // by probing the right table.
        let right_candidate = subqueries.is_none().then_some(right_candidate);
        let mut coalesce_pairs: Vec<(usize, usize)> = Vec::new();
        for name in &using_columns {
            let right_index = right
                .scope
                .columns
                .iter()
                .position(|column| column.name == *name);
            let left_index = left
                .scope
                .columns
                .iter()
                .position(|column| column.name == *name);
            if let (Some(left_index), Some(right_index)) = (left_index, right_index) {
                let merged_index = left_width + right_index;
                coalesce_pairs.push((left_index, merged_index));
            }
        }
        if !coalesce_pairs.is_empty() {
            let insert_before: BTreeMap<usize, (usize, usize)> =
                coalesce_pairs.iter().map(|(l, r)| (*l, (*l, *r))).collect();
            let mut columns = Vec::with_capacity(merged_scope.columns.len() + coalesce_pairs.len());
            for index in 0..merged_scope.columns.len() {
                if let Some((left_index, right_index)) = insert_before.get(&index) {
                    let mut common = merged_scope.columns[*left_index].clone();
                    common.nullable &= merged_scope.columns[*right_index].nullable;
                    common.qualifier = None;
                    common.hidden = false;
                    // Oracle rejects a qualified NATURAL join key (ORA-25155); other
                    // dialects, and USING here, accept it.
                    if ctx.config.semantics().natural_join_key_unqualified
                        && matches!(constraint, JoinConstraint::Natural)
                    {
                        common.join_key = Some(true);
                    }
                    columns.push(common);
                }
                let mut physical = merged_scope.columns[index].clone();
                if insert_before.contains_key(&index)
                    || coalesce_pairs.iter().any(|(_, r)| *r == index)
                {
                    physical.hidden = true;
                }
                columns.push(physical);
            }
            merged_scope.columns = columns;
        }
        let output_schema = merged_scope.column_meta(true);
        let plan = LogicalPlan::Join {
            left: Box::new(left.plan),
            right: Box::new(right.plan),
            join_type,
            predicate,
            subqueries,
            coalesce_pairs,
            left_width,
            right_width,
            left_scope: left.scope,
            merged_scope: merged_scope.clone(),
            output_schema: output_schema.clone(),
            right_candidate,
            propagate_enforced: false,
        };
        left = BoundRelation {
            plan,
            scope: merged_scope,
            filter: None,
            output_schema,
        };
    }
    Ok(Some(left))
}

/// `left JOIN LATERAL (subquery) alias`: the subquery is opened for each left
/// row with that row's values for its outer references, the engine's
/// correlated-subquery mechanism.
fn bind_lateral_join<'t>(
    left: BoundRelation,
    subquery: &Query,
    alias: Option<&sqlparser::ast::TableAlias>,
    join_type: JoinType,
    constraint: &JoinConstraint,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
) -> Result<Option<BoundRelation>, DbError> {
    if !matches!(
        join_type,
        JoinType::Inner | JoinType::Cross | JoinType::Left
    ) {
        return Err(DbError::Unsupported(
            "LATERAL supports only INNER, CROSS and LEFT joins".into(),
        ));
    }
    let dialect = ctx.config.dialect();
    // Compiled against the left scope; its values are read for each left row.
    let left_outer = left.scope.clone().enclosed_by(binder.outer_scope.as_ref());
    let mut probe_ctx =
        ctx.with_subquery_outer(Some((std::sync::Arc::new(left_outer.clone()), None)));
    probe_ctx.explain_only = true;
    let (right, mut right_schema, reach) =
        super::recursive::Member::compile(subquery.clone(), &probe_ctx)?;
    binder.reaches(reach.saturating_sub(1));
    if let Some(alias) = alias
        && !alias.columns.is_empty()
    {
        if alias.columns.len() != right_schema.len() {
            return Err(DbError::Rule(trixdb_core::Rule::AliasColumnCount));
        }
        for (column, name) in right_schema.iter_mut().zip(&alias.columns) {
            column.name = normalize_ident(&name.name, dialect);
        }
    }
    let qualifier = alias.map(|alias| normalize_ident(&alias.name, dialect));
    let mut right_scope = Scope::default();
    for column in &right_schema {
        right_scope.columns.push(
            ScopeColumn::new(
                normalize_derived_column_name(&column.name, dialect),
                qualifier.clone(),
                column.data_type.clone(),
                false,
            )
            .with_nullable(column.nullable || join_type == JoinType::Left)
            .with_not_null_from_key(column.not_null_from_key && join_type != JoinType::Left),
        );
    }
    let right_width = right_scope.columns.len();
    let merged_scope = left.scope.merge(&right_scope);
    let predicate = match constraint {
        JoinConstraint::On(expr) => Some(binder.bind(expr, &merged_scope)?),
        JoinConstraint::None => None,
        _ => {
            return Err(DbError::Unsupported(
                "LATERAL joins take ON or no condition".into(),
            ));
        }
    };

    let output_schema = merged_scope.column_meta(true);
    Ok(Some(BoundRelation {
        plan: LogicalPlan::Lateral {
            left: Box::new(left.plan),
            right: std::sync::Arc::new(right),
            left_scope: left_outer,
            predicate,
            keep_unmatched: join_type == JoinType::Left,
            right_width,
            output_schema: output_schema.clone(),
        },
        scope: merged_scope,
        filter: None,
        output_schema,
    }))
}

/// `columns` are already normalized under the statement\'s dialect.
fn build_using_predicate(
    columns: &[String],
    left: &Scope,
    right: &Scope,
    left_width: usize,
) -> Result<BoundExpr, DbError> {
    let mut predicate: Option<BoundExpr> = None;
    for name in columns {
        let l = left.resolve(None, name)?;
        let r = right.resolve(None, name)? + left_width;
        let equality = BoundExpr::binary(
            BoundExpr::column(
                l,
                left.columns[l].data_type.clone(),
                left.columns[l].declared.clone(),
            ),
            trixdb_ir::BinaryOp::Eq,
            BoundExpr::column(
                r,
                right.columns[r - left_width].data_type.clone(),
                right.columns[r - left_width].declared.clone(),
            ),
        );
        predicate = Some(match predicate {
            None => equality,
            Some(existing) => BoundExpr::binary(existing, trixdb_ir::BinaryOp::And, equality),
        });
    }
    predicate.ok_or_else(|| DbError::Syntax("empty USING column list".into()))
}

fn invalid_view_error(view: &ViewDef, error: DbError) -> DbError {
    match error {
        DbError::InvalidObject(_)
        | DbError::Rule(trixdb_core::Rule::LockingRead { .. })
        | DbError::Storage(_)
        | DbError::Internal(_)
        | DbError::SerializationConflict
        | DbError::Partition(_) => error,
        definition_error => DbError::InvalidObject(format!(
            "{} has errors: {definition_error}",
            view.qualified_name()
        )),
    }
}

fn validate_view_runtime_shape(view: &ViewDef, runtime: &[ColumnMeta]) -> Result<(), DbError> {
    let shape_changed = runtime.len() != view.columns.len()
        || runtime
            .iter()
            .zip(&view.columns)
            .any(|(runtime, stored)| runtime.data_type != stored.data_type);
    if shape_changed {
        return Err(DbError::InvalidObject(format!(
            "{} column shape changed; recreate the view",
            view.qualified_name()
        )));
    }
    Ok(())
}

pub(crate) fn collect_ast_conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    match expr {
        Expr::Nested(inner) => collect_ast_conjuncts(inner, out),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_ast_conjuncts(left, out);
            collect_ast_conjuncts(right, out);
        }
        _ => out.push(expr),
    }
}

fn ast_column_belongs_to_qualifier(
    expr: &Expr,
    qualifier: &str,
    dialect: trixdb_core::Dialect,
    unqualified_is_local: bool,
) -> bool {
    let parts = match expr {
        Expr::Nested(inner) => {
            return ast_column_belongs_to_qualifier(inner, qualifier, dialect, unqualified_is_local);
        }
        Expr::Identifier(_) if unqualified_is_local => return true,
        Expr::CompoundIdentifier(parts) => parts,
        _ => return false,
    };
    let normalized = parts
        .iter()
        .map(|part| normalize_ident(part, dialect))
        .collect::<Vec<_>>();
    match normalized.as_slice() {
        [candidate, _] => candidate == qualifier,
        [_, candidate, _] => candidate == qualifier,
        _ => false,
    }
}

fn constant_ast_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Value(_) | Expr::TypedString(_) => true,
        Expr::Nested(inner) => constant_ast_expr(inner),
        Expr::UnaryOp { expr, .. } => constant_ast_expr(expr),
        Expr::Function(function)
            if function.over.is_none()
                && matches!(
                    function.name.to_string().to_ascii_uppercase().as_str(),
                    "UUID_V7_MIN" | "UUID_V7_MAX"
                ) =>
        {
            let sqlparser::ast::FunctionArguments::List(list) = &function.args else {
                return false;
            };
            matches!(list.args.as_slice(),
                [sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(arg))]
                    if constant_ast_expr(arg))
        }
        _ => false,
    }
}

fn simple_local_scan_predicate(
    expr: &Expr,
    qualifier: &str,
    dialect: trixdb_core::Dialect,
    unqualified_is_local: bool,
) -> bool {
    // One value per execution: a constant, or, when this table is the query's
    // only one, a column another qualifier names, which can only be a column
    // of an enclosing query.
    let constant_ast_expr = |expr: &Expr| {
        constant_ast_expr(expr)
            || (unqualified_is_local
                && matches!(expr, Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()))
                && !ast_column_belongs_to_qualifier(expr, qualifier, dialect, false))
    };
    match expr {
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Eq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq,
            right,
        } => {
            (ast_column_belongs_to_qualifier(left, qualifier, dialect, unqualified_is_local)
                && constant_ast_expr(right))
                || (constant_ast_expr(left)
                    && ast_column_belongs_to_qualifier(
                        right,
                        qualifier,
                        dialect,
                        unqualified_is_local,
                    ))
        }
        Expr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            ast_column_belongs_to_qualifier(expr, qualifier, dialect, unqualified_is_local)
                && constant_ast_expr(low)
                && constant_ast_expr(high)
        }
        Expr::InList {
            expr,
            list,
            negated: false,
        } => {
            ast_column_belongs_to_qualifier(expr, qualifier, dialect, unqualified_is_local)
                && !list.is_empty()
                && list.iter().all(constant_ast_expr)
        }
        _ => false,
    }
}

fn combine_ast_conjunct(left: Option<Expr>, right: Expr) -> Option<Expr> {
    match left {
        None => Some(right),
        Some(left) => Some(Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        }),
    }
}

fn extract_scan_pushdown(
    selection: &Expr,
    qualifier: &str,
    dialect: trixdb_core::Dialect,
    unqualified_is_local: bool,
) -> (Option<Expr>, Option<ConjunctId>) {
    let mut conjuncts = Vec::new();
    collect_ast_conjuncts(selection, &mut conjuncts);
    let mut extracted = None;
    let mut taken = 0usize;
    let mut only = None;
    for (position, conjunct) in conjuncts.into_iter().enumerate() {
        if simple_local_scan_predicate(conjunct, qualifier, dialect, unqualified_is_local) {
            extracted = combine_ast_conjunct(extracted, conjunct.clone());
            taken += 1;
            only = Some(ConjunctId(position as u32));
        }
    }
    (extracted, only.filter(|_| taken == 1))
}

fn table_function_relation(
    plan: TableFunctionPlan,
    args: Vec<BoundExpr>,
    columns: Vec<ColumnMeta>,
    qualifier: Option<String>,
) -> BoundRelation {
    let scope = Scope {
        columns: columns
            .iter()
            .map(|column| {
                ScopeColumn::new(
                    column.name.clone(),
                    qualifier.clone(),
                    column.data_type.clone(),
                    false,
                )
                .with_nullable(column.nullable)
            })
            .collect(),
        fulltext_indexes: Vec::new(),
    };
    BoundRelation {
        plan: LogicalPlan::TableFunction(Box::new(LogicalTableFunction {
            plan,
            args,
            scope: scope.clone(),
            output_schema: columns.clone(),
        })),
        scope,
        filter: None,
        output_schema: columns,
    }
}

fn json_table_fallback(
    handling: Option<&sqlparser::ast::JsonTableColumnErrorHandling>,
    binder: &mut Binder<'_>,
    args: &mut Vec<BoundExpr>,
) -> Result<JsonFallback, DbError> {
    Ok(match handling {
        None | Some(sqlparser::ast::JsonTableColumnErrorHandling::Null) => JsonFallback::Null,
        Some(sqlparser::ast::JsonTableColumnErrorHandling::Error) => JsonFallback::Error,
        Some(sqlparser::ast::JsonTableColumnErrorHandling::Default(value)) => {
            let expr = Expr::Value(value.clone());
            let bound = binder.bind(&expr, &Scope::empty_row())?;
            let index = args.len();
            args.push(bound);
            JsonFallback::Default(index)
        }
    })
}

fn bind_json_table_columns(
    columns: &[sqlparser::ast::JsonTableColumn],
    ctx: &ReadContext<'_, '_>,
    binder: &mut Binder<'_>,
    args: &mut Vec<BoundExpr>,
    spec: &mut Vec<JsonTableColumnSpec>,
    output: &mut Vec<ColumnMeta>,
) -> Result<(), DbError> {
    for column in columns {
        match column {
            sqlparser::ast::JsonTableColumn::ForOrdinality(ident) => {
                let name = normalize_ident(ident, ctx.config.dialect());
                spec.push(JsonTableColumnSpec::Ordinality { name: name.clone() });
                output.push(ColumnMeta::new(name, DataType::Int64, true));
            }
            sqlparser::ast::JsonTableColumn::Named(named) => {
                let name = normalize_ident(&named.name, ctx.config.dialect());
                let data_type = ctx.config.frontend().data_type(&named.r#type)?;
                let path =
                    named.path.value.clone().into_string().ok_or_else(|| {
                        DbError::Syntax("JSON_TABLE path must be a string".into())
                    })?;
                validate_json_path(&path)?;
                let on_empty = json_table_fallback(named.on_empty.as_ref(), binder, args)?;
                let on_error = json_table_fallback(named.on_error.as_ref(), binder, args)?;
                spec.push(JsonTableColumnSpec::Path {
                    name: name.clone(),
                    path,
                    data_type: data_type.clone(),
                    exists: named.exists,
                    on_empty,
                    on_error,
                });
                output.push(ColumnMeta::new(name, data_type, true));
            }
            sqlparser::ast::JsonTableColumn::Nested(nested) => {
                let path =
                    nested.path.value.clone().into_string().ok_or_else(|| {
                        DbError::Syntax("JSON_TABLE path must be a string".into())
                    })?;
                validate_json_path(&path)?;
                let mut nested_spec = Vec::new();
                bind_json_table_columns(
                    &nested.columns,
                    ctx,
                    binder,
                    args,
                    &mut nested_spec,
                    output,
                )?;
                spec.push(JsonTableColumnSpec::Nested {
                    path,
                    columns: nested_spec,
                });
            }
        }
    }
    Ok(())
}

fn bind_json_table(
    json_expr: &Expr,
    json_path: &sqlparser::ast::ValueWithSpan,
    columns: &[sqlparser::ast::JsonTableColumn],
    alias: Option<&sqlparser::ast::TableAlias>,
    ctx: &ReadContext<'_, '_>,
    binder: &mut Binder<'_>,
) -> Result<Option<BoundRelation>, DbError> {
    if ctx.config.dialect() != Dialect::Oracle {
        return Err(DbError::Unsupported(
            "JSON_TABLE is implemented with Oracle semantics".into(),
        ));
    }
    let document = binder.bind(json_expr, &Scope::empty_row())?;
    let path = json_path
        .value
        .clone()
        .into_string()
        .ok_or_else(|| DbError::Syntax("JSON_TABLE path must be a string".into()))?;
    validate_json_path(&path)?;
    let mut args = vec![document];
    let mut specs = Vec::new();
    let mut output = Vec::new();
    bind_json_table_columns(columns, ctx, binder, &mut args, &mut specs, &mut output)?;
    let qualifier = alias.map(|alias| normalize_ident(&alias.name, ctx.config.dialect()));
    if let Some(alias) = alias
        && !alias.columns.is_empty()
    {
        if alias.columns.len() != output.len() {
            return Err(DbError::Rule(trixdb_core::Rule::AliasColumnCount));
        }
        for (column, name) in output.iter_mut().zip(&alias.columns) {
            column.name = normalize_ident(&name.name, ctx.config.dialect());
        }
    }
    let plan = TableFunctionPlan {
        kind: TableFunctionKind::Json(JsonTableFunction {
            document_arg: 0,
            path,
            columns: specs,
        }),
    };
    Ok(Some(table_function_relation(plan, args, output, qualifier)))
}

fn bind_table_factor<'t>(
    factor: &TableFactor,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    mode: ScanSelectionMode,
    column_usage: &QueryColumnUsage,
) -> Result<Option<BoundRelation>, DbError> {
    // The lowered form depends only on the catalog: PIVOT takes a value list.
    if let Some(derived) = ctx.config.frontend().lower_table_factor(factor, ctx)? {
        return bind_table_factor(&derived, ctx, binder, selection, mode, column_usage);
    }
    if let TableFactor::Derived {
        subquery, alias, ..
    } = factor
    {
        let qualifier = alias
            .as_ref()
            .map(|alias| normalize_ident(&alias.name, ctx.config.dialect()));
        let mut usage = analyze_query_column_usage(subquery, ctx.config.dialect());
        let row_lock = qualifier
            .as_deref()
            .or(Some(""))
            .filter(|_| ctx.config.semantics().locks_by_column)
            .and_then(|qualifier| lock_of_view(qualifier, ctx));
        usage.all_columns |= row_lock.is_some();
        let inner_ctx = ctx.with_row_locks(row_lock.as_slice());
        let Some(inner) = bind_query_impl(subquery, &inner_ctx, &usage, binder.defer_binds)? else {
            binder.template_uncacheable = true;
            return Ok(None);
        };
        if inner.deferred_projection.is_some() {
            return Err(DbError::Unsupported(
                "sequence pseudocolumns in derived-table projections are not supported".into(),
            ));
        }
        let mut inner = inner;
        binder.reaches(inner.outer_reach);
        if let Some(alias) = alias
            && !alias.columns.is_empty()
        {
            if alias.columns.len() != inner.output_schema.len() {
                return Err(DbError::Rule(trixdb_core::Rule::AliasColumnCount));
            }
            for (column, name) in inner.output_schema.iter_mut().zip(&alias.columns) {
                column.name = normalize_ident(&name.name, ctx.config.dialect());
            }
        }
        let mut scope = Scope::default();
        for column in &inner.output_schema {
            scope.columns.push(
                ScopeColumn::new(
                    normalize_derived_column_name(&column.name, ctx.config.dialect()),
                    qualifier.clone(),
                    column.data_type.clone(),
                    false,
                )
                .with_spelling(&column.name)
                .with_nullable(column.nullable)
                .with_not_null_from_key(column.not_null_from_key),
            );
        }
        let output_schema = inner.output_schema.clone();
        return Ok(Some(BoundRelation {
            plan: LogicalPlan::Derived {
                query: Box::new(inner),
                output_schema: output_schema.clone(),
            },
            scope,
            filter: None,
            output_schema,
        }));
    }

    match factor {
        TableFactor::JsonTable {
            json_expr,
            json_path,
            columns,
            alias,
        } => {
            return bind_json_table(json_expr, json_path, columns, alias.as_ref(), ctx, binder);
        }
        TableFactor::XmlTable { .. } => {
            return Err(DbError::Unsupported("XMLTABLE is not supported".into()));
        }
        _ => {}
    }

    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return Err(DbError::Unsupported(format!(
            "unsupported FROM factor `{factor}`"
        )));
    };
    if args.is_some() || !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty()
    {
        return Err(DbError::Unsupported(
            "table functions, hints, and partition selection are not supported".into(),
        ));
    }
    let parts = ctx.config.object_name_parts(name)?;
    let (schema, table_name) = ctx.config.resolve_schema_name(&parts);
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect()))
        .unwrap_or_else(|| table_name.clone());
    let (extracted_selection, pushed_conjunct) = match selection {
        Some(expr) if !mode.owns_selection => extract_scan_pushdown(
            expr,
            &qualifier,
            ctx.config.dialect(),
            mode.whole_selection_in_scope,
        ),
        _ => (None, None),
    };
    let scan_selection = if mode.owns_selection {
        selection
    } else {
        extracted_selection.as_ref()
    };

    if parts.len() == 1
        && let Some(cte) = ctx.cte_rows.iter().rev().find(|cte| cte.name == table_name)
    {
        let mut scope = Scope::default();
        for column in &cte.columns {
            scope.columns.push(
                ScopeColumn::new(
                    normalize_derived_column_name(&column.name, ctx.config.dialect()),
                    Some(qualifier.clone()),
                    column.data_type.clone(),
                    false,
                )
                .with_spelling(&column.name)
                .with_nullable(column.nullable)
                .with_not_null_from_key(column.not_null_from_key),
            );
        }
        return Ok(Some(BoundRelation {
            plan: LogicalPlan::WorkingTable {
                name: cte.name.clone(),
                output_schema: cte.columns.clone(),
            },
            scope,
            filter: None,
            output_schema: cte.columns.clone(),
        }));
    }

    // A synonym stands for its target; columns stay qualified by the name
    // the statement wrote.
    let (object_schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
    if let Some(table) = ctx.catalog.table(&object_schema, &object) {
        let mut scope = table.scope(Some(qualifier.clone()));
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let scan_bound = scan_selection
            .map(|expr| bind_preserving(binder, expr, &scope))
            .transpose()?;
        let bound_filter = if mode.owns_selection {
            scan_bound.clone()
        } else if mode.whole_selection_in_scope {
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_bound.clone()
        };
        let needed_columns = needed_columns_for_table(&table, &qualifier, column_usage);
        let output_reachable = output_reachability_for_table(&table, &qualifier, column_usage);
        let mut scan_schema = scope.column_meta(true);
        if mode.needs_rownum {
            scan_schema.pop();
        }
        return Ok(Some(BoundRelation {
            plan: LogicalPlan::TableScan(Box::new(LogicalTableScan {
                table,
                qualifier,
                scope: scope.clone(),
                scan_schema: scan_schema.clone(),
                scan_predicate: scan_bound,
                bound_filter: None,
                pushed_conjunct,
                owns_selection: mode.owns_selection,
                needs_rownum: mode.needs_rownum,
                desc_order_hint: mode.desc_order_hint,
                needed_columns,
                output_reachable,
            })),
            scope,
            filter: bound_filter,
            output_schema: scan_schema,
        }));
    }

    if let Some(view) = ctx.catalog.view(&object_schema, &object) {
        let key = (object_schema.clone(), object.clone());
        if ctx.view_path.contains(&key) {
            return Err(DbError::InvalidObject(format!(
                "recursive view reference {}",
                view.qualified_name()
            )));
        }
        // A view binds under its creation language/name scope, with the
        // caller's identity, formats, zone, display values and variables; the
        // remaining transient session fields reset to binding defaults.
        let view_config = ctx.config.view_binding(&view.creation);
        let parsed = crate::parser::view_statement(ctx.catalog, &view)
            .map_err(|error| invalid_view_error(&view, error))?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::InvalidObject(format!(
                "view {} does not contain a SELECT query",
                view.qualified_name()
            )));
        };
        let row_lock = lock_of_view(&qualifier, ctx);
        let mut view_path = ctx.view_path.to_vec();
        view_path.push(key);
        let child_ctx = ReadContext {
            txn: ctx.txn,
            frozen: ctx.frozen,
            catalog: ctx.catalog,
            config: view_config.as_ref(),
            binds: ctx.binds,
            layout: &parsed.bind_layout,
            partition_trace: ctx.partition_trace,
            explain_only: ctx.explain_only,
            view_path: &view_path,
            instr: ctx.instr.clone(),
            cancel: ctx.cancel.clone(),
            subquery_outer: None,
            outer_used_out: None,
            storage: ctx.storage.clone(),
            catalog_pin: ctx.catalog_pin.clone(),
            pending_stat_churn: ctx.pending_stat_churn,
            for_update: ctx
                .for_update
                .as_ref()
                .filter(|lock| lock.implicit_shared)
                .cloned(),
            row_locks: row_lock.as_slice(),
            cte_rows: &[],
            // A definer-rights view runs with its owner's rights: stored
            // functions in its body need EXECUTE for the owner, not for the
            // caller. An invoker-rights view keeps the caller's rights.
            rights: match view.rights {
                trixdb_catalog::RightsPolicy::CurrentUser => ctx.rights.clone(),
                trixdb_catalog::RightsPolicy::Definer => {
                    ctx.rights
                        .check_view_owner(view.definer_name(), view.definer_owner_id())?;
                    ctx.rights
                        .definer(view.definer_name(), view.definer_owner_id())
                }
            },
            slots: None,
            routine_host: ctx.routine_host.clone(),
            virtual_relation: ctx.virtual_relation,
            subquery_runner: ctx.subquery_runner,
        };
        let mut view_usage = analyze_query_column_usage(query, child_ctx.config.dialect());
        view_usage.all_columns |= !child_ctx.row_locks.is_empty();
        let Some(inner) = bind_query_impl(query, &child_ctx, &view_usage, binder.defer_binds)
            .map_err(|error| {
                // Every kind of failure names the view it came out of.
                ctx.rights.note_origin(trixdb_core::DefinitionFrame {
                    definition: view.qualified_name(),
                    span: Some(crate::dialect::source_span(
                        &view.query_sql,
                        view.creation.dialect,
                        &error,
                    )),
                });
                invalid_view_error(&view, error)
            })?
        else {
            binder.template_uncacheable = true;
            return Ok(None);
        };
        if inner.deferred_projection.is_some() {
            return Err(DbError::Unsupported(
                "sequence references are not supported in view definitions".into(),
            ));
        }
        validate_view_runtime_shape(&view, &inner.output_schema)?;

        let mut scope = view.scope(Some(qualifier));
        for (column, runtime) in scope.columns.iter_mut().zip(&inner.output_schema) {
            column.nullable = runtime.nullable;
            column.not_null_from_key = runtime.not_null_from_key;
        }
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = if mode.owns_selection {
            scan_selection
                .map(|expr| binder.bind(expr, &scope))
                .transpose()?
        } else if mode.whole_selection_in_scope {
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_selection
                .map(|expr| binder.clone().bind(expr, &scope))
                .transpose()?
        };
        let output_schema = inner.output_schema.clone();
        return Ok(Some(BoundRelation {
            plan: LogicalPlan::View(LogicalViewScan {
                view,
                query: Box::new(inner),
                env: view_config,
                scope: scope.clone(),
                bound_filter: None,
            }),
            scope,
            filter: bound_filter,
            output_schema,
        }));
    }

    if let Some(relation) =
        crate::dialect::Frontend::for_dialect(ctx.config.dialect()).virtual_relation(&parts)
    {
        let columns = relation.columns();
        let mut scope = Scope {
            columns: columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        Some(qualifier.clone()),
                        column.data_type.clone(),
                        false,
                    )
                    .with_nullable(column.nullable)
                })
                .collect(),
            fulltext_indexes: Vec::new(),
        };
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = if mode.owns_selection {
            scan_selection
                .map(|expr| binder.bind(expr, &scope))
                .transpose()?
        } else if mode.whole_selection_in_scope {
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_selection
                .map(|expr| binder.clone().bind(expr, &scope))
                .transpose()?
        };
        let needed_columns = needed_columns_for_relation(&columns, column_usage);
        // ROWNUM numbers the rows the scan produces, so nothing is pruned
        // beneath it.
        let mut filters = Vec::new();
        if !mode.needs_rownum
            && !mode.below_hierarchy
            && let Some(filter) = &bound_filter
        {
            pushable_filters(filter.as_ref(), &columns, &mut filters);
        }
        return Ok(Some(BoundRelation {
            plan: LogicalPlan::SysRelScan(LogicalSysRelScan {
                parts,
                columns: columns.clone(),
                scope: scope.clone(),
                bound_filter: None,
                needed_columns,
                filters,
            }),
            scope,
            filter: bound_filter,
            output_schema: columns,
        }));
    }

    if ctx.config.dialect() == Dialect::MySql {
        if schema.eq_ignore_ascii_case("INFORMATION_SCHEMA") {
            return Err(DbError::Rule(
                trixdb_core::Rule::UnknownInformationSchemaTable(table_name.to_string()),
            ));
        }
        if !schema.eq_ignore_ascii_case("default")
            && ctx.catalog.namespace_user_id(&schema).is_none()
        {
            return Err(DbError::UnknownSchema(schema));
        }
    }
    Err(DbError::TableNotFound(format!("{schema}.{table_name}")))
}

/// The columns of a virtual relation the statement may read, matched by name
/// under any qualifier.
fn needed_columns_for_relation(
    columns: &[ColumnMeta],
    usage: &QueryColumnUsage,
) -> Option<Vec<bool>> {
    if usage.all_columns {
        return None;
    }
    Some(
        columns
            .iter()
            .map(|column| {
                usage
                    .unqualified
                    .iter()
                    .chain(usage.qualified.iter().map(|(_, name)| name))
                    .any(|name| name.eq_ignore_ascii_case(&column.name))
            })
            .collect(),
    )
}

/// The top-level `AND` conjuncts of `filter` that compare a character column
/// with character literals.
fn pushable_filters(
    filter: ExprRef<'_>,
    columns: &[ColumnMeta],
    out: &mut Vec<trixdb_catalog::ColumnFilter>,
) {
    let column = |expr: ExprRef<'_>| match expr.node() {
        ExprKind::Column { index, .. }
            if columns
                .get(*index)
                .is_some_and(|c| matches!(c.data_type, DataType::Varchar { .. })) =>
        {
            Some(*index)
        }
        _ => None,
    };
    let literal = |expr: ExprRef<'_>| match expr.node() {
        ExprKind::Literal(Value::Varchar(text)) if !text.is_empty() && !text.ends_with(' ') => {
            Some(text.clone())
        }
        _ => None,
    };
    match filter.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            pushable_filters(left, columns, out);
            pushable_filters(right, columns, out);
        }
        ExprKind::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            let pair = column(left)
                .zip(literal(right))
                .or_else(|| column(right).zip(literal(left)));
            if let Some((column, value)) = pair {
                out.push(trixdb_catalog::ColumnFilter {
                    column,
                    values: vec![value],
                });
            }
        }
        ExprKind::InList {
            expr,
            list,
            negated: false,
        } => {
            let values: Option<Vec<String>> = list.iter().map(literal).collect();
            if let Some((column, values)) = column(expr).zip(values) {
                out.push(trixdb_catalog::ColumnFilter { column, values });
            }
        }
        _ => {}
    }
}

/// The heading of a column a `*` expands to: MySQL shows the declared
/// spelling, Oracle the upper-case key.
fn star_heading(column: &ScopeColumn, dialect: Dialect) -> String {
    let keeps = crate::dialect::semantics_for(dialect).star_keeps_spelling;
    match (&column.spelling, keeps) {
        (Some(spelling), true) => spelling.clone(),
        _ => column.name.clone(),
    }
}

fn expand_projection(
    projection: &[SelectItem],
    scope: &Scope,
    binder: &mut Binder<'_>,
) -> Result<Vec<(BoundExpr, String)>, DbError> {
    let mut out = Vec::new();
    for item in projection {
        match item {
            SelectItem::Wildcard(_) => {
                for (index, column) in scope.columns.iter().enumerate() {
                    if column.hidden || column.invisible {
                        continue;
                    }
                    out.push((
                        binder.column_read(index, column),
                        star_heading(column, binder.dialect()),
                    ));
                }
            }
            SelectItem::QualifiedWildcard(kind, _) => {
                let qualifier = match kind {
                    SelectItemQualifiedWildcardKind::ObjectName(object) => {
                        crate::dialect::Frontend::for_dialect(binder.dialect())
                            .object_name_parts(object)?
                            .last()
                            .cloned()
                            .unwrap_or_default()
                    }
                    SelectItemQualifiedWildcardKind::Expr(_) => {
                        return Err(DbError::Unsupported(
                            "expression qualified wildcards are not supported".into(),
                        ));
                    }
                };
                let mut matched = false;
                for (index, column) in scope.columns.iter().enumerate() {
                    if column.hidden
                        || column.invisible
                        || column.qualifier.as_deref() != Some(qualifier.as_str())
                    {
                        continue;
                    }
                    matched = true;
                    out.push((
                        binder.column_read(index, column),
                        star_heading(column, binder.dialect()),
                    ));
                }
                if !matched {
                    return Err(DbError::TableNotFound(format!(
                        "wildcard qualifier `{qualifier}`"
                    )));
                }
            }
            SelectItem::UnnamedExpr(expr) => {
                let name = infer_expression_name(expr, binder);
                out.push((binder.bind(expr, scope)?, name));
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let name = normalize_ident(alias, binder.dialect());
                out.push((binder.bind(expr, scope)?, name));
            }
            SelectItem::ExprWithAliases { .. } => {
                return Err(DbError::Unsupported(
                    "multi-column expression aliases are not supported".into(),
                ));
            }
        }
    }
    if out.is_empty() {
        return Err(DbError::Syntax("SELECT projection is empty".into()));
    }
    Ok(out)
}

/// A query that the lowering passes will rewrite (a stored function call, a
/// `ROWID`) heads its unaliased expression columns with the text the client
/// wrote, not the rewritten form. Give those columns the heading as an alias
/// before the rewrite so the heading survives it.
fn pin_headings<'a>(query: &'a Query, ctx: &ReadContext<'_, '_>) -> std::borrow::Cow<'a, Query> {
    use sqlparser::ast::VisitorMut;
    if !ctx.config.semantics().source_text_headings {
        return std::borrow::Cow::Borrowed(query);
    }
    let mentions_rowid = walk::visit_expressions(query, |expr| {
        let is_rowid = match expr {
            Expr::Identifier(ident) => {
                ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID")
            }
            Expr::CompoundIdentifier(parts) => parts.last().is_some_and(|ident| {
                ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID")
            }),
            _ => false,
        };
        if is_rowid {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
    .is_break();
    // A WITH clause is inlined as derived tables, which would respell a
    // subquery that names the CTE in the heading.
    struct FindWith;
    impl sqlparser::ast::Visitor for FindWith {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> std::ops::ControlFlow<()> {
            if query.with.is_some() {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }
    }
    let mentions_with = walk::visit(query, &mut FindWith).is_break();
    if !mentions_rowid
        && !mentions_with
        && !crate::routine::mentions_stored_function(
            query,
            ctx.catalog,
            ctx.config.dialect(),
            ctx.config.schema(),
            ctx.config.routine_package(),
        )
    {
        return std::borrow::Cow::Borrowed(query);
    }
    struct Pin<'l> {
        layout: &'l crate::frontend::bind::BindLayout,
        frontend: crate::dialect::Frontend,
    }
    fn pin_set(
        set: &mut SetExpr,
        layout: &crate::frontend::bind::BindLayout,
        frontend: &crate::dialect::Frontend,
    ) {
        match set {
            SetExpr::Select(select) => {
                for item in &mut select.projection {
                    if let SelectItem::UnnamedExpr(expr) = item
                        && !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                    {
                        let heading = frontend.expression_heading(&expr.to_string(), layout);
                        let expr = expr.clone();
                        *item = SelectItem::ExprWithAlias {
                            expr,
                            alias: sqlparser::ast::Ident::with_quote('"', heading),
                        };
                    }
                }
            }
            SetExpr::SetOperation { left, .. } => pin_set(left, layout, frontend),
            _ => {}
        }
    }
    impl VisitorMut for Pin<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<()> {
            pin_set(query.body.as_mut(), self.layout, &self.frontend);
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut owned = query.clone();
    let mut pin = Pin {
        layout: ctx.layout,
        frontend: crate::dialect::Frontend::for_dialect(ctx.config.dialect()),
    };
    let _ = walk::visit_mut(&mut owned, &mut pin);
    std::borrow::Cow::Owned(owned)
}

fn infer_expression_name(expr: &Expr, binder: &Binder<'_>) -> String {
    let dialect = binder.dialect();
    match expr {
        Expr::Identifier(ident) => normalize_ident(ident, dialect),
        Expr::CompoundIdentifier(parts) => parts
            .last()
            .map(|part| normalize_ident(part, dialect))
            .unwrap_or_else(|| "EXPR".into()),
        other => crate::dialect::Frontend::for_dialect(dialect)
            .expression_heading(&other.to_string(), binder.layout()),
    }
}

fn scope_from_meta(meta: &[ColumnMeta]) -> Scope {
    Scope {
        columns: meta
            .iter()
            .map(|column| {
                ScopeColumn::new(column.name.clone(), None, column.data_type.clone(), false)
                    .with_nullable(column.nullable)
                    .with_not_null_from_key(column.not_null_from_key)
            })
            .collect(),
        fulltext_indexes: Vec::new(),
    }
}

/// Normalize one parsed identifier under `dialect`.
fn normalize_ident(ident: &sqlparser::ast::Ident, dialect: trixdb_core::Dialect) -> String {
    crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident)
}
