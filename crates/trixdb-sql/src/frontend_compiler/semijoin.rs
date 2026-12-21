//! Decorrelation of `EXISTS` / `IN` predicates into hash semi-joins.

use crate::dialect::BindConfigExt as _;
use trixdb_syntax::ast::{BinaryOperator, Expr, GroupByExpr, SelectItem, SetExpr, TableFactor};
use trixdb_core::DataType;
use crate::frontend::CatalogScope;
use crate::frontend::expr_utils::{
    expr_has_subquery_syntax, lookup_types_exactly_compatible,
};

use crate::frontend::expr_bind::Binder;
use trixdb_ir::Scope;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};

use super::bind::collect_ast_conjuncts;
use super::subquery::{PlannedSubqueryCapture, SemiJoinPlan};
use super::{QueryProgram, ReadContext, analyze_query_column_usage};

/// Recognize a whole conjunct that is `[NOT] EXISTS (...)` or
/// `x [NOT] IN (...)` over one base table whose only references to the outer
/// row are column equalities.
pub(super) fn decorrelate(
    conjunct: &BoundExpr,
    captures: &[PlannedSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Option<std::sync::Arc<SemiJoinPlan>> {
    // A semi-join can bypass the subquery's locking operator.
    if ctx
        .for_update
        .as_ref()
        .is_some_and(|lock| lock.implicit_shared)
    {
        return None;
    }
    let (capture, needle, negated) = match conjunct.node() {
        // EXISTS is bound as `(SELECT 1 ...) IS NOT NULL`.
        ExprKind::IsNull { expr, negated } => {
            let ExprKind::ScalarSubquery { slot, .. } = expr.node() else {
                return None;
            };
            let capture = captures.get(*slot)?;
            if !capture.first_row_only {
                return None;
            }
            (capture, None, !*negated)
        }
        ExprKind::InSubquery {
            expr,
            list,
            test,
            negated,
        } => {
            if *test != trixdb_ir::Quantified::IN {
                return None;
            }
            let ExprKind::ScalarSubquery { slot, .. } = list.node() else {
                return None;
            };
            if !matches!(expr.node(), ExprKind::Column { .. }) {
                return None;
            }
            (captures.get(*slot)?, Some(expr), *negated)
        }
        _ => return None,
    };
    capture.semi_join(ctx.catalog.generation(), || {
        derive(capture, needle, negated, ctx)
    })
}

fn derive(
    capture: &PlannedSubqueryCapture,
    needle: Option<ExprRef<'_>>,
    negated: bool,
    ctx: &ReadContext<'_, '_>,
) -> Option<SemiJoinPlan> {
    let mut query = (*capture.query).clone();
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
    {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_mut() else {
        return None;
    };
    if select.from.len() != 1
        || !select.from[0].joins.is_empty()
        || select.distinct
        || select.having.is_some()
        || select.qualify.is_some()
        || !select.connect_by.is_empty()
        || !matches!(&select.group_by, GroupByExpr::Expressions(exprs, _) if exprs.is_empty())
        || select.projection.len() != 1
    {
        return None;
    }
    let TableFactor::Table {
        name, alias, args, ..
    } = &select.from[0].relation
    else {
        return None;
    };
    if args.is_some() {
        return None;
    }
    let parts = ctx.config.object_name_parts(name).ok()?;
    let (schema, table_name) = ctx.config.resolve_schema_name(&parts);
    let qualifier = alias
        .as_ref()
        .map(|alias| ctx.config.frontend().normalize_ident(&alias.name))
        .unwrap_or_else(|| table_name.clone());
    let (schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
    let table = ctx.catalog.table(&schema, &object)?;
    let inner = table.scope(Some(qualifier));
    let column_in = |expr: &Expr, scope: &Scope| -> Option<(usize, DataType)> {
        if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return None;
        }
        let bound = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout)
            .bind(expr, scope)
            .ok()?;
        match bound.node() {
            ExprKind::Column {
                index, data_type, ..
            } => Some((*index, data_type.clone())),
            _ => None,
        }
    };

    let mut conjuncts = Vec::new();
    if let Some(selection) = &select.selection {
        collect_ast_conjuncts(selection, &mut conjuncts);
    }
    let mut local: Option<Expr> = None;
    let mut columns = Vec::new();
    let mut probes = Vec::new();
    let mut types = Vec::new();
    let mut first_correlated = None;
    for conjunct in conjuncts {
        if expr_has_subquery_syntax(conjunct) {
            return None;
        }
        // Names resolve inner first, so a conjunct that binds against the
        // inner table alone does not correlate.
        if Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout)
            .bind(conjunct, &inner)
            .is_ok()
        {
            local = Some(match local {
                None => conjunct.clone(),
                Some(previous) => Expr::BinaryOp {
                    left: Box::new(previous),
                    op: BinaryOperator::And,
                    right: Box::new(conjunct.clone()),
                },
            });
            continue;
        }
        let mut equality = conjunct;
        while let Expr::Nested(nested) = equality {
            equality = nested;
        }
        let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = equality
        else {
            return None;
        };
        let (inner_expr, (inner_index, inner_type), (outer_index, outer_type)) =
            match (column_in(left, &inner), column_in(right, &inner)) {
                (Some(column), None) => (left, column, column_in(right, &capture.outer_scope)?),
                (None, Some(column)) => (right, column, column_in(left, &capture.outer_scope)?),
                _ => return None,
            };
        if !lookup_types_exactly_compatible(&outer_type, &inner_type) {
            return None;
        }
        first_correlated.get_or_insert(inner_index);
        columns.push(column_item((**inner_expr).clone()));
        probes.push(BoundExpr::column(
            outer_index,
            outer_type,
            capture.outer_scope.columns[outer_index].declared.clone(),
        ));
        let domain = table.columns.get(inner_index)?.domain.clone();
        types.push((inner_type, domain));
    }

    match needle {
        Some(needle) => {
            // A correlated NOT IN is unknown per correlation group; leave it
            // to per-row evaluation.
            if negated && !probes.is_empty() {
                return None;
            }
            let (SelectItem::UnnamedExpr { expr, .. } | SelectItem::ExprWithAlias { expr, .. }) =
                &select.projection[0]
            else {
                return None;
            };
            let (index, data_type) = column_in(expr, &inner)?;
            if !lookup_types_exactly_compatible(&needle.data_type(), &data_type) {
                return None;
            }
            columns.push(column_item(expr.clone()));
            probes.push(needle.to_expr());
            let domain = table.columns.get(index)?.domain.clone();
            types.push((data_type, domain));
        }
        // Without correlation EXISTS is one cached evaluation already, and a
        // projection that was not reduced to a constant affects cardinality.
        None => {
            if probes.is_empty()
                || !matches!(
                    &select.projection[0],
                    SelectItem::UnnamedExpr {
                        expr: Expr::Value(trixdb_syntax::ast::Value::Number(one)),
                        ..
                    } if one == "1"
                )
            {
                return None;
            }
        }
    }
    let indexed = first_correlated.is_some_and(|column| {
        table.primary_key.first() == Some(&column)
            || table.usable_indexes().any(|index| {
                index
                    .columns
                    .first()
                    .is_some_and(|c| c.column_idx == column)
            })
    });
    select.projection = columns;
    select.selection = local;
    let usage = analyze_query_column_usage(&query, ctx.config.dialect());
    // A compile error is reported by the bind of the execution that follows.
    let program = QueryProgram::compile_body(&query, ctx, &usage)
        .ok()
        .flatten();
    Some(SemiJoinPlan {
        query,
        program,
        usage,
        probes,
        types,
        negated,
        needle: needle.is_some(),
        indexed,
    })
}

/// A column of the rewritten subquery, which nothing reads by name.
fn column_item(expr: Expr) -> SelectItem {
    SelectItem::UnnamedExpr {
        expr,
        text: Default::default(),
    }
}
