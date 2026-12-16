//! AST-to-`LogicalQuery` binder (name resolution, dialect rules, view expansion,
//! type checking, and subquery capture) with zero storage or executor coupling.

use crate::CatalogScope;
use crate::config::CreationContextExt as _;
use trixdb_ir::expr::{ScalarFunc, HierarchyPath, WindowOrderKey};
use trixdb_ir::expr::HierarchyExtras;
use trixdb_ir::spec::{FetchCount, FetchWindow};
use trixdb_core::Decimal;
use std::collections::BTreeMap;
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, ConnectByKind, Distinct, Expr, GroupByExpr, JoinConstraint, JoinOperator,
    LimitClause, ObjectName, OrderByKind, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, SetOperator, SetQuantifier, TableFactor,
    Value as AstValue, visit_expressions,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use crate::catalog::ViewDef;
use trixdb_core::Dialect;
use crate::config::LanguageState;
use trixdb_ir::BinaryOp;
use trixdb_ir::spec::JoinType;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, collect_aggregates, contains_aggregate};
use crate::expr::Binder;
use trixdb_ir::{Scope, ScopeColumn};
use crate::ident::{fold_unquoted, normalize_ident};

use trixdb_planner::logical::{
    ConjunctId, LogicalConjunct, LogicalLockSpec, LogicalRightJoinCandidate,
    LogicalSysRelScan, LogicalTableScan, RowLockWait,
};
use super::map_bound_children;
use super::subquery::expr_has_subquery_syntax;
use super::{
    LogicalPlan, LogicalQuery, LogicalSubqueryBatch, LogicalViewScan, QueryColumnUsage,
    ReadContext, analyze_query_column_usage, needed_columns_for_table,
    object_name_parts, object_name_parts_for_dialect, output_reachability_for_table,
    resolve_schema_name,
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
    deferred_projection: Option<Vec<BoundExpr>>,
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

fn normalize_derived_column_name(name: &str, _dialect: Dialect) -> String {
    name.to_uppercase()
}

fn bind_preserving(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let mut trial = binder.clone();
    let bound = trial.bind(expr, scope)?;
    binder.used_outer |= trial.used_outer;
    binder.scalar_subqueries.append(&mut trial.scalar_subqueries);
    Ok(bound)
}

fn used_outer_store(cell: &std::sync::atomic::AtomicBool, value: bool) {
    cell.store(value, std::sync::atomic::Ordering::Relaxed);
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

fn bind_query_impl<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
    defer_binds: bool,
) -> Result<Option<LogicalQuery>, DbError> {
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Binding);
    let query = &*pin_headings(query, ctx);
    let query = &*super::rewrite::lower_query(query, ctx)?;
    let query = &*super::rowid::lower_query(query, ctx)?;
    let query = &*crate::routine::lower_query(query, ctx)?;
    if query.for_clause.is_some() || !query.pipe_operators.is_empty() {
        return Err(DbError::Unsupported(
            "FOR XML/JSON and pipe operators are not supported".into(),
        ));
    }
    // A `WAIT n` clause is not part of the syntax tree; lowering applies it
    // from the executing statement.
    let locks = query.locks.first().map(|lock| LogicalLockSpec {
        exclusive: matches!(lock.lock_type, sqlparser::ast::LockType::Update),
        wait: match lock.nonblock {
            Some(sqlparser::ast::NonBlock::Nowait) => RowLockWait::NoWait,
            Some(sqlparser::ast::NonBlock::SkipLocked) => RowLockWait::SkipLocked,
            None => RowLockWait::Wait(std::time::Duration::from_secs(5)),
        },
    });
    // A parenthesised query block is that block; clauses written outside the
    // parentheses apply to it.
    if let SetExpr::Query(inner) = query.body.as_ref()
        && query.with.is_none()
        && locks.is_none()
    {
        let outer_bare = query.order_by.is_none()
            && query.limit_clause.is_none()
            && query.fetch.is_none();
        if outer_bare {
            return bind_query_impl(inner, ctx, column_usage, defer_binds);
        }
        if inner.order_by.is_none() && inner.limit_clause.is_none() && inner.fetch.is_none() {
            let mut merged = inner.as_ref().clone();
            merged.order_by = query.order_by.clone();
            merged.limit_clause = query.limit_clause.clone();
            merged.fetch = query.fetch.clone();
            return bind_query_impl(&merged, ctx, column_usage, defer_binds);
        }
    }
    let (query, sibling_order) = split_sibling_order(query);
    let query = &*query;
    // Lowering leaves only recursive entries on a query.
    if let Some(with) = &query.with {
        let mut tables = ctx.cte_rows.to_vec();
        let mut recursion = Vec::with_capacity(with.cte_tables.len());
        let mut used_outer = false;
        for cte in &with.cte_tables {
            let (table, shape) = super::recursive::compile(cte, &tables, ctx)?;
            used_outer |= table.used_outer();
            recursion.push(std::sync::Arc::new(table));
            tables.push(shape);
        }
        let mut body = query.clone();
        body.with = None;
        let bound = bind_query_impl(&body, &ctx.with_cte_rows(&tables), column_usage, defer_binds)?;
        return Ok(bound.map(|mut bound| {
            recursion.append(&mut bound.recursion);
            bound.recursion = recursion;
            bound.used_outer |= used_outer;
            bound
        }));
    }
    let is_set_operation = matches!(query.body.as_ref(), SetExpr::SetOperation { .. });
    if !is_set_operation && !matches!(query.body.as_ref(), SetExpr::Select(_)) {
        return Err(DbError::Unsupported(
            "only SELECT and set-operation query bodies are supported".into(),
        ));
    }
    let mut binder = Binder::new(ctx.binds, ctx.config, ctx.layout);
    binder.defer_binds = defer_binds;
    binder.capture_bind_slots = defer_binds;
    if let Some((outer_scope, outer_values)) = &ctx.subquery_outer {
        binder.outer_scope = Some(outer_scope.clone());
        binder.outer_values = outer_values.clone();
    }
    if sibling_order.is_some()
        && !matches!(query.body.as_ref(), SetExpr::Select(s) if !s.connect_by.is_empty())
    {
        return Err(DbError::Rule(trixdb_core::Rule::SiblingsWithoutConnectBy));
    }
    binder.sibling_order = sibling_order;
    let carry_input_for_order =
        query
            .order_by
            .as_ref()
            .is_some_and(|order_by| match &order_by.kind {
                OrderByKind::Expressions(expressions) => !expressions.is_empty(),
                OrderByKind::All(_) => false,
            });
    let references_rownum = column_usage.unqualified.contains("ROWNUM")
        || column_usage
            .qualified
            .iter()
            .any(|(_, column)| column == "ROWNUM");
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
                carry_input_for_order,
                column_usage,
                true,
                desc_order_hint,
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
            let output_scope = scope_from_meta(&bound.output_schema);
            let mut keys = Vec::with_capacity(expressions.len());
            for order in expressions {
                let bound_expr = bind_order_expr(
                    order_expr_as_usize(&order.expr, output_width),
                    &order.expr,
                    &mut binder,
                    &output_scope,
                    (carry_input_for_order && !bound.distinct).then_some(&bound.input_scope),
                    (carry_input_for_order && bound.distinct)
                        .then_some((&bound.input_scope, bound.projection.as_slice())),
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

    let (mut limit, mut offset) = limit_offset(query, &mut binder)?;
    let window = fetch_window(query, offset, &mut binder)?;
    if window.is_some() {
        if deferred_exprs_present {
            return Err(DbError::Unsupported(
                "FETCH WITH TIES/PERCENT over sequence values is not supported".into(),
            ));
        }
        (limit, offset) = (None, 0);
    }
    if defer_binds && binder.template_uncacheable {
        return Ok(None);
    }
    if let Some(used_out) = &ctx.outer_used_out {
        used_outer_store(used_out, binder.used_outer);
    }
    Ok(Some(LogicalQuery {
        recursion: Vec::new(),
        body: Box::new(bound.plan),
        order_by,
        carry_input_for_order: carry_input_for_order && deferred_exprs.is_none(),
        output_schema: bound.output_schema,
        projection: bound.projection,
        limit,
        offset,
        window,
        deferred_projection: bound.deferred_projection,
        used_outer: binder.used_outer,
        locks,
    }))
}

fn rebase_order_key(
    expr: BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Result<BoundExpr, DbError> {
    match expr {
        BoundExpr::Column { index, .. } if index < output_width => {
            let target = projection
                .get(index)
                .ok_or_else(|| DbError::Internal("ORDER BY output index out of range".into()))?;
            if trixdb_ir::expr::contains_sequence_ref(target) {
                return Err(DbError::Unsupported(
                    "ORDER BY over a sequence-valued projection column is not supported".into(),
                ));
            }
            Ok(target.clone())
        }
        BoundExpr::Column {
            index,
            data_type,
            declared,
        } if index >= output_width => Ok(BoundExpr::Column {
            index: index - output_width,
            data_type,
            declared,
        }),
        other => map_bound_children(other, |child| {
            rebase_order_key(child, projection, output_width)
        }),
    }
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
        DataType::Enum { .. } => BoundExpr::Scalar {
            func: ScalarFunc::EnumOrdinal,
            args: vec![key],
        },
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
) -> Result<BoundExpr, DbError> {
    if let Some(index) = ordinal {
        let column = output_scope
            .columns
            .get(index)
            .ok_or_else(|| DbError::ColumnNotFound(format!("ORDER BY position {}", index + 1)))?;
        return Ok(BoundExpr::Column {
            index,
            data_type: column.data_type.clone(),
            declared: column.declared.clone(),
        });
    }
    let mut output_binder = binder.clone();
    match output_binder.bind(expr, output_scope) {
        Ok(bound) => {
            *binder = output_binder;
            Ok(by_enum_position(bound))
        }
        Err(error @ DbError::ColumnNotFound(_)) => {
            if let Some((distinct_input_scope, projection)) = distinct_match {
                let mut trial = binder.clone();
                if let Ok(bound_input) = trial.bind(expr, distinct_input_scope)
                    && let Some(index) = projection.iter().position(|p| *p == bound_input)
                    && index < output_scope.columns.len()
                {
                    *binder = trial;
                    return Ok(BoundExpr::Column {
                        index,
                        data_type: output_scope.columns[index].data_type.clone(),
                        declared: output_scope.columns[index].declared.clone(),
                    });
                }
                return Err(DbError::DistinctOrderByNotSelected(format!("{expr}")));
            }
            let Some(input_scope) = input_scope else {
                return Err(error);
            };
            let combined = output_scope.merge(input_scope);
            binder.bind(expr, &combined).map(by_enum_position)
        }
        Err(error) => Err(error),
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
        let name = normalize_ident(ident, ctx.config.dialect);
        ctx.cte_rows.iter().any(|cte| cte.name == name)
    })
}

/// `FETCH ... WITH TIES` and `PERCENT` count rows of the sorted result, so
/// the sort applies them together with the offset.
fn fetch_window(
    query: &Query,
    offset: u64,
    binder: &mut Binder<'_>,
) -> Result<Option<FetchWindow>, DbError> {
    let Some(fetch) = query.fetch.as_ref().filter(|f| f.with_ties || f.percent) else {
        return Ok(None);
    };
    let count = match &fetch.quantity {
        Some(expr) if fetch.percent => {
            let bound = binder.bind(expr, &Scope::default())?;
            if binder.defer_binds && trixdb_ir::expr::contains_open_value(&bound) {
                binder.template_uncacheable = true;
                return Ok(None);
            }
            let value = bound.eval(&Row::new(Vec::new()))?;
            let percent = match value {
                Value::Int64(v) => Decimal::from(v),
                Value::Decimal(v) => v,
                Value::Null => Decimal::ZERO,
                _ => {
                    return Err(DbError::TypeMismatch(
                        "FETCH FIRST percentage must be a number".into(),
                    ));
                }
            };
            FetchCount::Percent(percent.clamp(Decimal::ZERO, Decimal::from(100)))
        }
        Some(expr) => FetchCount::Rows(eval_u64_constant(expr, binder, "FETCH FIRST")?),
        None => FetchCount::Rows(1),
    };
    Ok(Some(FetchWindow {
        count,
        offset,
        ties: fetch.with_ties,
    }))
}

fn limit_offset(query: &Query, binder: &mut Binder<'_>) -> Result<(Option<u64>, u64), DbError> {
    let mut limit = None;
    let mut offset = 0;
    if let Some(limit_clause) = &query.limit_clause {
        match limit_clause {
            LimitClause::LimitOffset {
                limit: limit_expr,
                offset: offset_expr,
                limit_by,
            } => {
                if !limit_by.is_empty() {
                    return Err(DbError::Unsupported("LIMIT BY is not supported".into()));
                }
                if let Some(expr) = limit_expr {
                    limit = Some(eval_u64_constant(expr, binder, "LIMIT")?);
                }
                if let Some(offset_expr) = offset_expr {
                    offset = eval_u64_constant(&offset_expr.value, binder, "OFFSET")?;
                }
            }
            LimitClause::OffsetCommaLimit {
                offset: offset_expr,
                limit: limit_expr,
            } => {
                offset = eval_u64_constant(offset_expr, binder, "LIMIT offset")?;
                limit = Some(eval_u64_constant(limit_expr, binder, "LIMIT")?);
            }
        }
    }
    if let Some(fetch) = query.fetch.as_ref().filter(|f| !f.with_ties && !f.percent) {
        limit = Some(match &fetch.quantity {
            Some(expr) => eval_u64_constant(expr, binder, "FETCH FIRST")?,
            None => 1,
        });
    }
    Ok((limit, offset))
}

fn eval_u64_constant(expr: &Expr, binder: &mut Binder<'_>, context: &str) -> Result<u64, DbError> {
    let bound = binder.bind(expr, &Scope::default())?;
    if binder.defer_binds && trixdb_ir::expr::contains_open_value(&bound) {
        binder.template_uncacheable = true;
        return Ok(0);
    }
    let value = bound.eval(&Row::new(Vec::new()))?;
    let negative = DbError::TypeMismatch(format!("{context} must be a non-negative integer"));
    match value {
        Value::Int64(v) if v >= 0 => Ok(v as u64),
        Value::Decimal(v) if v >= trixdb_core::Decimal::ZERO && v.fract().is_zero() => {
            v.to_string().parse::<u64>().map_err(|_| negative)
        }
        _ => Err(negative),
    }
}

fn unify_branch_type(
    left: &DataType,
    right: &DataType,
) -> Result<(DataType, bool, bool), DbError> {
    use trixdb_core::DataType as T;
    if left == right {
        return Ok((left.clone(), false, false));
    }
    let widened = match (left, right) {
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
        (T::Bytes, T::Blob) | (T::Blob, T::Bytes) => T::Blob,
        _ => {
            return Err(DbError::SetOperationTypeMismatch {
                left: format!("{left:?}"),
                right: format!("{right:?}"),
            });
        }
    };
    let lc = &widened != left;
    let rc = &widened != right;
    Ok((widened, lc, rc))
}

fn bind_set_branch<'t>(
    body: &SetExpr,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<Option<(LogicalPlan, Vec<ColumnMeta>)>, DbError> {
    match body {
        SetExpr::Select(select) => {
            let Some(bound) = bind_select(select, ctx, binder, false, column_usage, true, false)?
            else {
                return Ok(None);
            };
            if bound.deferred_projection.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            Ok(Some((bound.plan, bound.output_schema)))
        }
        SetExpr::Query(query) => {
            let usage = analyze_query_column_usage(query, ctx.config.dialect);
            let _ = column_usage;
            let Some(bound) = bind_query_impl(query, ctx, &usage, binder.defer_binds)? else {
                binder.template_uncacheable = true;
                return Ok(None);
            };
            if bound.deferred_projection.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            let schema = bound.output_schema.clone();
            Ok(Some((
                LogicalPlan::Derived {
                    query: Box::new(bound),
                    output_schema: schema.clone(),
                },
                schema,
            )))
        }
        SetExpr::SetOperation { .. } => {
            let Some(bound) = bind_set_operation_body(body, ctx, binder, column_usage)? else {
                return Ok(None);
            };
            Ok(Some((bound.plan, bound.output_schema)))
        }
        other => Err(DbError::Unsupported(format!(
            "set-operation branch shape {other:?} is not supported"
        ))),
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
    if matches!(set_quantifier, SetQuantifier::All) && !matches!(op, SetOperator::Union) {
        return Err(DbError::Unsupported(
            "ALL quantifier is only valid for UNION in Oracle".into(),
        ));
    }

    let Some((left_plan, left_schema)) = bind_set_branch(left, ctx, binder, column_usage)? else {
        return Ok(None);
    };
    let Some((right_plan, right_schema)) = bind_set_branch(right, ctx, binder, column_usage)?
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
    for (l, r) in left_schema.iter().zip(&right_schema) {
        let (unified, lc, rc) = unify_branch_type(&l.data_type, &r.data_type)?;
        left_targets.push(lc.then_some(unified.clone()));
        right_targets.push(rc.then_some(unified.clone()));
        unified_types.push(unified);
    }
    let output_schema: Vec<ColumnMeta> = left_schema
        .iter()
        .zip(&unified_types)
        .map(|(l, t)| {
            let mut col = l.clone();
            col.data_type = t.clone();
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
            op: trixdb_ir::spec::SetOperator::Intersect,
            left_coercions,
            right_coercions,
            output_schema: output_schema.clone(),
        },
        SetOperator::Except | SetOperator::Minus => LogicalPlan::SetOp {
            left: Box::new(left_plan),
            right: Box::new(right_plan),
            op: trixdb_ir::spec::SetOperator::Except,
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
        deferred_projection: None,
    }))
}

fn bind_select<'t>(
    select: &Select,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    carry_input_for_order: bool,
    column_usage: &QueryColumnUsage,
    allow_sequences: bool,
    desc_order_hint: bool,
) -> Result<Option<BoundSelect>, DbError> {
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
    let simple_needs_rownum = simple_table && oracle;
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
            let Some(one) = bind_table_with_joins(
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
    } else if let Some(filter) = relation.filter.take() {
        (Some(filter), Vec::new(), None)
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
                    return Err(error);
                }
            }
        }
        binder.allow_scalar_subqueries = false;
        let subqueries = if !binder.scalar_subqueries.is_empty() {
            if ctx.subquery_outer.is_some() {
                return Err(DbError::Unsupported(
                    "nested subqueries are not supported".into(),
                ));
            }
            Some(LogicalSubqueryBatch {
                captures: std::mem::take(&mut binder.scalar_subqueries),
            })
        } else {
            None
        };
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
    let group_exprs = match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) => {
            if !modifiers.is_empty() {
                return Err(DbError::Unsupported(
                    "GROUP BY modifiers are not supported".into(),
                ));
            }
            exprs
                .iter()
                .map(|expr| binder.bind(expr, &input_scope))
                .collect::<Result<Vec<_>, _>>()?
        }
        GroupByExpr::All(_) => {
            return Err(DbError::Unsupported("GROUP BY ALL is not supported".into()));
        }
    };

    binder.allow_sequence_refs = allow_sequences;
    binder.allow_scalar_subqueries = true;
    binder.windows = Some((input_width, Vec::new()));
    let raw_projection = expand_projection(&select.projection, &input_scope, binder);
    let windows = binder.windows.take().map_or_else(Vec::new, |(_, specs)| specs);
    binder.allow_sequence_refs = false;
    binder.allow_scalar_subqueries = false;
    let raw_projection = raw_projection?;
    let mut output_exprs = Vec::with_capacity(raw_projection.len());
    let mut output_names = Vec::with_capacity(raw_projection.len());
    for (expr, name) in raw_projection {
        output_exprs.push(expr);
        output_names.push(name);
    }
    let projection_has_sequences = output_exprs.iter().any(trixdb_ir::expr::contains_sequence_ref);

    let proj_subqueries = if !binder.scalar_subqueries.is_empty() {
        if ctx.subquery_outer.is_some() {
            return Err(DbError::Unsupported(
                "nested scalar subqueries are not supported".into(),
            ));
        }
        let captures = std::mem::take(&mut binder.scalar_subqueries);
        if output_exprs.iter().any(contains_aggregate) {
            return Err(DbError::Unsupported(
                "scalar subqueries in aggregate projections are not supported".into(),
            ));
        }
        Some(LogicalSubqueryBatch { captures })
    } else {
        None
    };

    let mut raw_having = select
        .having
        .as_ref()
        .map(|expr| binder.bind(expr, &input_scope))
        .transpose()?;
    let has_aggregates = output_exprs.iter().any(contains_aggregate)
        || raw_having.as_ref().is_some_and(contains_aggregate)
        || !group_exprs.is_empty();
    let mut input_scope = input_scope;
    if !windows.is_empty() {
        if has_aggregates || projection_has_sequences || proj_subqueries.is_some() {
            return Err(DbError::Unsupported(
                "analytic functions cannot yet be combined with aggregation, sequences \
                 or scalar subqueries in one query block"
                    .into(),
            ));
        }
        // The appended columns are real input positions for the projection
        // and for ORDER BY, but invisible to name resolution.
        for (i, spec) in windows.iter().enumerate() {
            input_scope.columns.push(ScopeColumn::new(
                format!("__WINDOW{i}"),
                None,
                spec.data_type.clone(),
                true,
            ));
        }
        let output_schema = input_scope.column_meta(true);
        relation.plan = LogicalPlan::Window {
            input: Box::new(relation.plan),
            specs: windows,
            output_schema,
        };
    }

    if projection_has_sequences
        && (has_aggregates
            || !group_exprs.is_empty()
            || raw_having.is_some()
            || matches!(select.distinct, Some(Distinct::Distinct)))
    {
        return Err(DbError::Unsupported(
            "sequence references are not supported in grouped, aggregate or DISTINCT queries"
                .into(),
        ));
    }

    if projection_has_sequences {
        // Note: if projection also contains scalar subqueries alongside sequences,
        // lower them in access_path if needed, or resolve via deferred_projection.
        let output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| ColumnMeta::new(name.clone(), expr.data_type(), true))
            .collect();
        return Ok(Some(BoundSelect {
            plan: relation.plan,
            output_schema,
            input_scope,
            projection: Vec::new(),
            distinct: false,
            deferred_projection: Some(output_exprs),
        }));
    }

    let projection_snapshot = output_exprs.clone();
    let output_schema: Vec<ColumnMeta>;
    if has_aggregates {
        validate_grouped_references(&output_exprs, raw_having.as_ref(), &group_exprs)?;
        let mut specs: Vec<AggregateSpec> = Vec::new();
        output_exprs = output_exprs
            .iter()
            .map(|expr| collect_aggregates(expr, &mut specs))
            .collect();
        raw_having = raw_having
            .as_ref()
            .map(|expr| collect_aggregates(expr, &mut specs));
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| {
                ColumnMeta::new(name.clone(), aggregate_aware_type(expr, &specs), true)
            })
            .collect();
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        relation.plan = LogicalPlan::Aggregate {
            input: Box::new(relation.plan),
            input_width,
            group_exprs,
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
            .map(|(expr, name)| ColumnMeta::new(name.clone(), expr.data_type(), true))
            .collect();
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        relation.plan = LogicalPlan::Project {
            input: Box::new(relation.plan),
            exprs: output_exprs,
            subqueries: proj_subqueries,
            physical_schema,
            carry_input_for_order,
        };
    }

    if matches!(select.distinct, Some(Distinct::Distinct)) {
        let distinct_schema = relation.plan.output_schema().to_vec();
        relation.plan = LogicalPlan::Distinct {
            input: Box::new(relation.plan),
            width: carry_input_for_order.then_some(output_schema.len()),
            output_schema: distinct_schema,
        };
    } else if matches!(select.distinct, Some(Distinct::On(_))) {
        return Err(DbError::Unsupported("DISTINCT ON is not supported".into()));
    }

    let projection = if has_aggregates {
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
        deferred_projection: None,
    }))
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
                        true,
                    )
                }),
        );
    }
    schema
}

fn aggregate_aware_type(expr: &BoundExpr, specs: &[AggregateSpec]) -> DataType {
    if let BoundExpr::AggregateRef(index) = expr
        && let Some(spec) = specs.get(*index)
    {
        return BoundExpr::Aggregate(spec.clone()).data_type();
    }
    expr.data_type()
}

fn grouped_expression_valid(expr: &BoundExpr, group_exprs: &[BoundExpr]) -> bool {
    if group_exprs.iter().any(|group| group == expr) {
        return true;
    }
    match expr {
        BoundExpr::Literal(_) | BoundExpr::Aggregate(_) | BoundExpr::AggregateRef(_) => true,
        BoundExpr::Column { .. } => false,
        _ => trixdb_ir::expr::child_exprs(expr)
            .into_iter()
            .all(|child| grouped_expression_valid(child, group_exprs)),
    }
}

fn validate_grouped_references(
    output_exprs: &[BoundExpr],
    having: Option<&BoundExpr>,
    group_exprs: &[BoundExpr],
) -> Result<(), DbError> {
    for expr in output_exprs {
        if !grouped_expression_valid(expr, group_exprs) {
            return Err(DbError::Rule(trixdb_core::Rule::SelectNotGrouped));
        }
    }
    if let Some(having) = having
        && !grouped_expression_valid(having, group_exprs)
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
    };
    let mut child_columns = scan_scope.columns.clone();
    child_columns.push(ScopeColumn::new("LEVEL", None, DataType::Int64, true));
    let child_scope = Scope {
        columns: child_columns,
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
    let _ = visit_expressions(&combined, |expr| {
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
    let _ = visit_expressions(select, |expr| {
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
    let BoundExpr::Literal(Value::Varchar(separator)) = binder.bind(separator, scope)? else {
        return Err(DbError::Rule(trixdb_core::Rule::SysConnectByPathSeparator));
    };
    Ok(HierarchyPath::Path(binder.bind(value, scope)?, separator))
}

/// Take the `ORDER SIBLINGS BY` keys off a query (see the parser's marker).
fn split_sibling_order(
    query: &Query,
) -> (std::borrow::Cow<'_, Query>, Option<Vec<sqlparser::ast::OrderByExpr>>) {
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

fn bind_right_join_candidate(
    left_scope: &Scope,
    factor: &TableFactor,
    constraint: &JoinConstraint,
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
    let on_expr = match constraint {
        JoinConstraint::On(expr) => Some(expr),
        _ => {
            reject_reason.get_or_insert("merge join requires an ON equality constraint");
            None
        }
    };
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
        } else if let Ok(parts) = object_name_parts(name, ctx.config) {
            let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
            let (object_schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
            if let Some(table) = ctx.catalog.table(&object_schema, &object) {
                if table.partition.is_some() {
                    reject_reason.get_or_insert("merge right table is partitioned");
                }
                let qualifier = alias
                    .as_ref()
                    .map(|alias| normalize_ident(&alias.name, ctx.config.dialect))
                    .unwrap_or_else(|| table_name.clone());
                qualifier_out = qualifier.clone();
                if let Some(expr) = on_expr {
                    let right_scope = table.scope(Some(qualifier));
                    let merged_scope = left_scope.merge(&right_scope);
                    constraint_on = binder.clone().bind(expr, &merged_scope).ok();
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

fn bind_table_with_joins<'t>(
    table: &sqlparser::ast::TableWithJoins,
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
    let Some(mut left) = bind_table_factor(
        &table.relation,
        ctx,
        binder,
        scan_selection,
        mode,
        column_usage,
    )?
    else {
        return Ok(None);
    };
    let no_constraint = JoinConstraint::None;
    for join in &table.joins {
        let (join_type, constraint) = match &join.join_operator {
            JoinOperator::CrossApply => (JoinType::Cross, &no_constraint),
            JoinOperator::OuterApply => (JoinType::Left, &no_constraint),
            JoinOperator::Join(constraint) | JoinOperator::Inner(constraint) => {
                (JoinType::Inner, constraint)
            }
            JoinOperator::Left(constraint) | JoinOperator::LeftOuter(constraint) => {
                (JoinType::Left, constraint)
            }
            JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint) => {
                (JoinType::Right, constraint)
            }
            JoinOperator::FullOuter(constraint) => (JoinType::Full, constraint),
            JoinOperator::CrossJoin(constraint) => (JoinType::Cross, constraint),
            other => {
                return Err(DbError::Unsupported(format!(
                    "join operator `{other:?}` is not supported"
                )));
            }
        };
        if let TableFactor::Derived {
            lateral: true,
            subquery,
            alias,
            ..
        } = &join.relation
        {
            let Some(joined) =
                bind_lateral_join(left, subquery, alias.as_ref(), join_type, constraint, ctx, binder)?
            else {
                return Ok(None);
            };
            left = joined;
            continue;
        }
        let right_candidate =
            bind_right_join_candidate(&left.scope, &join.relation, constraint, join_type, ctx, binder);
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
        let mut merged_scope = left.scope.merge(&right.scope);
        let using_columns: Vec<String> = match constraint {
            JoinConstraint::Using(columns) => columns
                .iter()
                .filter_map(|object| {
                    object_name_parts(object, ctx.config)
                        .ok()
                        .and_then(|mut parts| parts.pop())
                })
                .collect(),
            JoinConstraint::Natural => left
                .scope
                .columns
                .iter()
                .filter(|column| !column.hidden)
                .filter(|column| {
                    right
                        .scope
                        .columns
                        .iter()
                        .any(|right| !right.hidden && right.name == column.name)
                })
                .map(|column| column.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        let predicate = match constraint {
            JoinConstraint::On(expr) => Some(binder.bind(expr, &merged_scope)?),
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
            let mut columns =
                Vec::with_capacity(merged_scope.columns.len() + coalesce_pairs.len());
            for index in 0..merged_scope.columns.len() {
                if let Some((left_index, _)) = insert_before.get(&index) {
                    let mut common = merged_scope.columns[*left_index].clone();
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
            coalesce_pairs,
            left_width,
            right_width,
            left_scope: left.scope,
            merged_scope: merged_scope.clone(),
            output_schema: output_schema.clone(),
            right_candidate: Some(right_candidate),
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
    if !matches!(join_type, JoinType::Inner | JoinType::Cross | JoinType::Left) {
        return Err(DbError::Unsupported(
            "LATERAL supports only INNER, CROSS and LEFT joins".into(),
        ));
    }
    let dialect = ctx.config.dialect;
    // The shape of the subquery's rows, from a probe bind against the left scope.
    let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut probe_ctx = ctx.with_subquery_outer(Some((left.scope.clone(), None)));
    probe_ctx.explain_only = true;
    probe_ctx.outer_used_out = Some(used_outer);
    let usage = analyze_query_column_usage(subquery, dialect);
    let probe = bind_query_impl(subquery, &probe_ctx, &usage, false)?
        .ok_or_else(|| DbError::Internal("LATERAL probe produced no plan".into()))?;
    let mut right_schema = probe.output_schema.clone();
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
        right_scope.columns.push(ScopeColumn::new(
            normalize_derived_column_name(&column.name, dialect),
            qualifier.clone(),
            column.data_type.clone(),
            false,
        ));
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

    // Compiled once; a shape that cannot be is planned from its syntax tree
    // for each left row.
    let program = super::QueryProgram::compile_body(subquery, &probe_ctx, &usage)
        .ok()
        .flatten();
    let output_schema = merged_scope.column_meta(true);
    Ok(Some(BoundRelation {
        plan: LogicalPlan::Lateral {
            left: Box::new(left.plan),
            right: std::sync::Arc::new(super::recursive::Member {
                query: subquery.clone(),
                usage,
                program,
            }),
            left_scope: left.scope,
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
        let equality = BoundExpr::Binary {
            left: Box::new(BoundExpr::Column {
                index: l,
                data_type: left.columns[l].data_type.clone(),
                declared: left.columns[l].declared.clone(),
            }),
            op: trixdb_ir::BinaryOp::Eq,
            right: Box::new(BoundExpr::Column {
                index: r,
                data_type: right.columns[r - left_width].data_type.clone(),
                declared: right.columns[r - left_width].declared.clone(),
            }),
        };
        predicate = Some(match predicate {
            None => equality,
            Some(existing) => BoundExpr::Binary {
                left: Box::new(existing),
                op: trixdb_ir::BinaryOp::And,
                right: Box::new(equality),
            },
        });
    }
    predicate.ok_or_else(|| DbError::Syntax("empty USING column list".into()))
}

fn invalid_view_error(view: &ViewDef, error: DbError) -> DbError {
    match error {
        DbError::InvalidObject(_)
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
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = expr
    {
        collect_ast_conjuncts(left, out);
        collect_ast_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

fn ast_column_belongs_to_qualifier(expr: &Expr, qualifier: &str, dialect: trixdb_core::Dialect) -> bool {
    let Expr::CompoundIdentifier(parts) = expr else {
        return false;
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
        _ => false,
    }
}

fn simple_local_scan_predicate(expr: &Expr, qualifier: &str, dialect: trixdb_core::Dialect) -> bool {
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
            (ast_column_belongs_to_qualifier(left, qualifier, dialect) && constant_ast_expr(right))
                || (constant_ast_expr(left)
                    && ast_column_belongs_to_qualifier(right, qualifier, dialect))
        }
        Expr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            ast_column_belongs_to_qualifier(expr, qualifier, dialect)
                && constant_ast_expr(low)
                && constant_ast_expr(high)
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
) -> (Option<Expr>, Option<ConjunctId>) {
    let mut conjuncts = Vec::new();
    collect_ast_conjuncts(selection, &mut conjuncts);
    let mut extracted = None;
    let mut taken = 0usize;
    let mut only = None;
    for (position, conjunct) in conjuncts.into_iter().enumerate() {
        if simple_local_scan_predicate(conjunct, qualifier, dialect) {
            extracted = combine_ast_conjunct(extracted, conjunct.clone());
            taken += 1;
            only = Some(ConjunctId(position as u32));
        }
    }
    (extracted, only.filter(|_| taken == 1))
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
    if let Some(derived) = super::pivot::lower(factor, ctx)? {
        return bind_table_factor(&derived, ctx, binder, selection, mode, column_usage);
    }
    if let TableFactor::Derived {
        subquery,
        alias,
        lateral,
        ..
    } = factor
    {
        if *lateral {
            return Err(DbError::Unsupported(
                "LATERAL is only supported as the right side of a join".into(),
            ));
        }
        let qualifier = alias
            .as_ref()
            .map(|alias| normalize_ident(&alias.name, ctx.config.dialect));
        let usage = analyze_query_column_usage(subquery, ctx.config.dialect);
        let Some(inner) = bind_query_impl(subquery, ctx, &usage, binder.defer_binds)? else {
            binder.template_uncacheable = true;
            return Ok(None);
        };
        if inner.deferred_projection.is_some() {
            return Err(DbError::Unsupported(
                "sequence pseudocolumns in derived-table projections are not supported".into(),
            ));
        }
        let mut inner = inner;
        if let Some(alias) = alias
            && !alias.columns.is_empty()
        {
            if alias.columns.len() != inner.output_schema.len() {
                return Err(DbError::Rule(trixdb_core::Rule::AliasColumnCount));
            }
            for (column, name) in inner.output_schema.iter_mut().zip(&alias.columns) {
                column.name = normalize_ident(&name.name, ctx.config.dialect);
            }
        }
        let mut scope = Scope::default();
        for column in &inner.output_schema {
            scope.columns.push(
                ScopeColumn::new(
                    normalize_derived_column_name(&column.name, ctx.config.dialect),
                    qualifier.clone(),
                    column.data_type.clone(),
                    false,
                )
                .with_spelling(&column.name),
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
    let parts = object_name_parts(name, ctx.config)?;
    let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect))
        .unwrap_or_else(|| table_name.clone());
    let (extracted_selection, pushed_conjunct) = match selection {
        Some(expr) if !mode.owns_selection => {
            extract_scan_pushdown(expr, &qualifier, ctx.config.dialect)
        }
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
                    normalize_derived_column_name(&column.name, ctx.config.dialect),
                    Some(qualifier.clone()),
                    column.data_type.clone(),
                    false,
                )
                .with_spelling(&column.name),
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
        let view_config = view.creation.caller_binding_config(ctx.config);
        let parsed = crate::definitions::view_statement(ctx.catalog, &view)
            .map_err(|error| invalid_view_error(&view, error))?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::InvalidObject(format!(
                "view {} does not contain a SELECT query",
                view.qualified_name()
            )));
        };
        let mut view_path = ctx.view_path.to_vec();
        view_path.push(key);
        let child_ctx = ReadContext {
            txn: ctx.txn,
            frozen: ctx.frozen,
            catalog: ctx.catalog,
            config: &view_config,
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
            for_update: None,
            cte_rows: &[],
            // A view runs with its owner's rights: stored functions in its
            // body need EXECUTE for the owner, not for the caller.
            rights: ctx.rights.view_frame(&view)?,
            slots: None,
        };
        let view_usage = analyze_query_column_usage(query, child_ctx.config.dialect);
        let Some(inner) = bind_query_impl(query, &child_ctx, &view_usage, binder.defer_binds)
            .map_err(|error| {
                // Every kind of failure names the view it came out of.
                ctx.rights.output.note_origin(trixdb_core::DefinitionFrame {
                    definition: view.qualified_name(),
                    span: Some(crate::definitions::source_span(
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
        crate::dialect::Frontend::for_dialect(ctx.config.dialect).virtual_relation(&parts)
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
                })
                .collect(),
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
            pushable_filters(filter, &columns, &mut filters);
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
    filter: &BoundExpr,
    columns: &[ColumnMeta],
    out: &mut Vec<trixdb_catalog::ColumnFilter>,
) {
    let column = |expr: &BoundExpr| match expr {
        BoundExpr::Column { index, .. }
            if columns
                .get(*index)
                .is_some_and(|c| matches!(c.data_type, DataType::Varchar { .. })) =>
        {
            Some(*index)
        }
        _ => None,
    };
    let literal = |expr: &BoundExpr| match expr {
        BoundExpr::Literal(Value::Varchar(text)) if !text.is_empty() && !text.ends_with(' ') => {
            Some(text.clone())
        }
        _ => None,
    };
    match filter {
        BoundExpr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            pushable_filters(left, columns, out);
            pushable_filters(right, columns, out);
        }
        BoundExpr::Binary {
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
        BoundExpr::InList {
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
                    if column.hidden {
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
                        object_name_parts_for_dialect(object, binder.dialect())?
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
                    if column.hidden || column.qualifier.as_deref() != Some(qualifier.as_str()) {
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

/// The heading Oracle gives an expression column written as `text`.
pub(crate) fn oracle_heading_of(text: &str) -> String {
    oracle_heading(text, &crate::params::BindLayout::default())
}

/// A query that the lowering passes will rewrite (a stored function call, a
/// `ROWID`) heads its unaliased expression columns with the text the client
/// wrote, not the rewritten form. Give those columns the heading as an alias
/// before the rewrite so the heading survives it.
fn pin_headings<'a>(query: &'a Query, ctx: &ReadContext<'_, '_>) -> std::borrow::Cow<'a, Query> {
    use sqlparser::ast::{VisitMut, VisitorMut};
    if !ctx.config.semantics().source_text_headings {
        return std::borrow::Cow::Borrowed(query);
    }
    let mentions_rowid = sqlparser::ast::visit_expressions(query, |expr| {
        let is_rowid = match expr {
            Expr::Identifier(ident) => ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID"),
            Expr::CompoundIdentifier(parts) => parts
                .last()
                .is_some_and(|ident| ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID")),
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
    let mentions_with = sqlparser::ast::Visit::visit(query, &mut FindWith).is_break();
    if !mentions_rowid
        && !mentions_with
        && !crate::routine::mentions_stored_function(query, ctx.catalog, ctx.config)
    {
        return std::borrow::Cow::Borrowed(query);
    }
    struct Pin<'l> {
        layout: &'l crate::params::BindLayout,
    }
    fn pin_set(set: &mut SetExpr, layout: &crate::params::BindLayout) {
        match set {
            SetExpr::Select(select) => {
                for item in &mut select.projection {
                    if let SelectItem::UnnamedExpr(expr) = item
                        && !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                    {
                        let heading = oracle_heading(&expr.to_string(), layout);
                        let expr = expr.clone();
                        *item = SelectItem::ExprWithAlias {
                            expr,
                            alias: sqlparser::ast::Ident::with_quote('"', heading),
                        };
                    }
                }
            }
            SetExpr::SetOperation { left, .. } => pin_set(left, layout),
            _ => {}
        }
    }
    impl VisitorMut for Pin<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<()> {
            pin_set(query.body.as_mut(), self.layout);
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut owned = query.clone();
    let mut pin = Pin { layout: ctx.layout };
    let _ = VisitMut::visit(&mut owned, &mut pin);
    std::borrow::Cow::Owned(owned)
}

/// Oracle heads an unaliased expression column with its text, upper-cased and
/// without white space; only quoted identifiers keep theirs.
fn oracle_heading(text: &str, layout: &crate::params::BindLayout) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut literal, mut quoted) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !quoted => literal = !literal,
            '"' if !literal => quoted = !quoted,
            // A placeholder token stands for the bind as written.
            '\u{1}' => {
                let mut id = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    id.push(digit);
                }
                match id.parse().ok().and_then(|id| layout.occurrence(id)) {
                    Some(occurrence) => match &occurrence.label {
                        crate::params::BindLabel::Numbered(n) => out.push_str(&format!(":{n}")),
                        crate::params::BindLabel::Named { spelling, .. } => {
                            out.push(':');
                            out.push_str(spelling);
                        }
                        crate::params::BindLabel::Anonymous => out.push('?'),
                    },
                    None => out.push('?'),
                }
                continue;
            }
            _ => {}
        }
        if quoted {
            out.push(c);
        } else if !c.is_whitespace() {
            out.extend(c.to_uppercase());
        }
    }
    // Interval types were respelled for the parser; head them as Oracle does.
    for (token, spelled) in [
        (trixdb_core::sqltext::INTERVAL_DS_TYPE, "INTERVALDAYTOSECOND"),
        (trixdb_core::sqltext::INTERVAL_YM_TYPE, "INTERVALYEARTOMONTH"),
    ] {
        while let Some(at) = out.find(token) {
            let end = out[at..].find(')').map_or(out.len(), |close| at + close + 1);
            out.replace_range(at..end, spelled);
        }
    }
    out = out.replace("DBMS_LOB.\"SUBSTR\"", "DBMS_LOB.SUBSTR");
    out = trixdb_dialect_oracle::json_clause::unfold_heading(&out);
    unspell_keep(&out)
}

/// Undo the parser's respelling of `agg(x) KEEP (DENSE_RANK FIRST ORDER BY k)`
/// as `KEEP_FIRST_AGG(x) WITHIN GROUP (ORDER BY k)`, in an already
/// white-space-free heading.
fn unspell_keep(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    let mut rest = heading;
    'scan: while let Some(at) = rest.find("KEEP_") {
        let tail = &rest[at + 5..];
        let (rank, tail) = if let Some(t) = tail.strip_prefix("FIRST_") {
            ("FIRST", t)
        } else if let Some(t) = tail.strip_prefix("LAST_") {
            ("LAST", t)
        } else {
            out.push_str(&rest[..at + 5]);
            rest = &rest[at + 5..];
            continue;
        };
        let word_start = at == 0 || !rest.as_bytes()[at - 1].is_ascii_alphanumeric() && rest.as_bytes()[at - 1] != b'_';
        let Some(open) = tail.find('(') else { break };
        let close_of = |text: &str, open: usize| -> Option<usize> {
            let mut depth = 0i32;
            let (mut literal, mut quoted) = (false, false);
            for (i, c) in text.char_indices().skip_while(|(i, _)| *i < open) {
                match c {
                    '\'' if !quoted => literal = !literal,
                    '"' if !literal => quoted = !quoted,
                    '(' if !literal && !quoted => depth += 1,
                    ')' if !literal && !quoted => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            None
        };
        if let (true, Some(call_close)) = (word_start, close_of(tail, open)) {
            let after = &tail[call_close + 1..];
            if let Some(order) = after.strip_prefix("WITHINGROUP(")
                && let Some(clause_close) = close_of(after, "WITHINGROUP".len())
                && let Some(key) = order[..clause_close - "WITHINGROUP(".len()].strip_prefix("ORDERBY")
            {
                out.push_str(&rest[..at]);
                out.push_str(&tail[..=call_close]);
                out.push_str(&format!("KEEP(DENSE_RANK{rank}ORDERBY{key})"));
                rest = &after[clause_close + 1..];
                continue 'scan;
            }
        }
        out.push_str(&rest[..at + 5]);
        rest = &rest[at + 5..];
    }
    out.push_str(rest);
    out
}

fn infer_expression_name(expr: &Expr, binder: &Binder<'_>) -> String {
    let dialect = binder.dialect();
    match expr {
        Expr::Identifier(ident) => normalize_ident(ident, dialect),
        Expr::CompoundIdentifier(parts) => parts
            .last()
            .map(|part| normalize_ident(part, dialect))
            .unwrap_or_else(|| "EXPR".into()),
        other if crate::dialect::semantics_for(dialect).source_text_headings => oracle_heading(&other.to_string(), binder.layout()),
        other => fold_unquoted(&other.to_string(), dialect),
    }
}

fn scope_from_meta(meta: &[ColumnMeta]) -> Scope {
    Scope {
        columns: meta
            .iter()
            .map(|column| {
                ScopeColumn::new(column.name.clone(), None, column.data_type.clone(), false)
            })
            .collect(),
    }
}
