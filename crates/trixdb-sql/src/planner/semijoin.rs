//! Decorrelation of `EXISTS` / `IN` predicates into hash semi-joins.

use crate::CatalogScope;
use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, Query, SelectItem, SetExpr, TableFactor,
};
use trixdb_core::{DataType, Domain};

use crate::catalog::ColumnDef;
use crate::expr::{Binder, ScalarSubqueryCapture};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::Scope;

use super::access_path::lookup_types_exactly_compatible;
use super::bind::collect_ast_conjuncts;
use super::subquery::expr_has_subquery_syntax;
use super::{
    QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage, object_name_parts,
    resolve_schema_name,
};

/// A subquery predicate expressed as "read `query` once, then look outer rows
/// up in the result".
pub(crate) struct SemiJoinPlan {
    /// The subquery without its correlation: it selects the correlated inner
    /// columns, then the `IN` column.
    pub(super) query: Query,
    /// `query` compiled once; `None` when each execution has to bind it.
    pub(super) program: Option<QueryProgram>,
    pub(super) usage: QueryColumnUsage,
    /// Outer values matched against those columns, position by position.
    pub(super) probes: Vec<BoundExpr>,
    pub(super) types: Vec<DataType>,
    pub(super) negated: bool,
    pub(super) needle: bool,
    /// Whether probing the inner table once per outer row is indexed, which
    /// makes it the better choice for the first few rows.
    pub(super) indexed: bool,
}

/// The type both sides of the semi-join are keyed under. It names only the
/// value family: an expression's reported type can be narrower than a value it
/// yields (a `CASE` typed from its first branch), and keying enforces declared
/// length and precision. A MySQL `BOOLEAN` column is typed `Bool` but stores
/// integers in its `tinyint(1)` domain.
fn key_type(column: Option<&ColumnDef>, data_type: DataType) -> DataType {
    match (&data_type, column.map(|column| &column.domain)) {
        (DataType::Bool, Some(Domain::Signed { .. })) => DataType::Int64,
        (DataType::Varchar { .. }, _) => DataType::Varchar { max_len: None },
        (DataType::Decimal { .. }, _) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        (DataType::Date | DataType::Timestamp { .. }, _) => {
            DataType::Timestamp { precision: 9 }
        }
        (DataType::TimestampTz { .. }, _) => DataType::TimestampTz { precision: 9 },
        (DataType::TimestampLtz { .. }, _) => DataType::TimestampLtz { precision: 9 },
        _ => data_type,
    }
}

/// Recognize a whole conjunct that is `[NOT] EXISTS (...)` or
/// `x [NOT] IN (...)` over one base table whose only references to the outer
/// row are column equalities.
pub(super) fn decorrelate(
    conjunct: &BoundExpr,
    captures: &[ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Option<std::sync::Arc<SemiJoinPlan>> {
    let (capture, needle, negated) = match conjunct {
        // EXISTS is bound as `(SELECT 1 ...) IS NOT NULL`.
        BoundExpr::IsNull { expr, negated } => {
            let BoundExpr::ScalarSubquery { slot, .. } = expr.as_ref() else {
                return None;
            };
            let capture = captures.get(*slot)?;
            if !capture.first_row_only {
                return None;
            }
            (capture, None, !*negated)
        }
        BoundExpr::InSubquery {
            expr,
            list,
            negated,
        } => {
            let BoundExpr::ScalarSubquery { slot, .. } = list.as_ref() else {
                return None;
            };
            if !matches!(expr.as_ref(), BoundExpr::Column { .. }) {
                return None;
            }
            (captures.get(*slot)?, Some(expr.as_ref()), *negated)
        }
        _ => return None,
    };
    capture
        .compiled
        .semi_join(ctx.catalog.generation(), || {
            derive(capture, needle, negated, ctx)
        })
}

fn derive(
    capture: &ScalarSubqueryCapture,
    needle: Option<&BoundExpr>,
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
        || select.distinct.is_some()
        || select.having.is_some()
        || select.top.is_some()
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
    let parts = object_name_parts(name, ctx.config).ok()?;
    let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
    let qualifier = alias
        .as_ref()
        .map(|alias| crate::ident::normalize_ident(&alias.name, ctx.config.dialect))
        .unwrap_or_else(|| table_name.clone());
    let (schema, object) = ctx.catalog.resolve_object_name(&schema, &table_name);
    let table = ctx.catalog.table(&schema, &object)?;
    let inner = table.scope(Some(qualifier));
    let column_in = |expr: &Expr, scope: &Scope| -> Option<(usize, DataType)> {
        if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return None;
        }
        match Binder::new(ctx.binds, ctx.config, ctx.layout).bind(expr, scope) {
            Ok(BoundExpr::Column { index, data_type, .. }) => Some((index, data_type)),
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
        if Binder::new(ctx.binds, ctx.config, ctx.layout)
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
        columns.push(SelectItem::UnnamedExpr((**inner_expr).clone()));
        probes.push(BoundExpr::Column {
            index: outer_index,
            data_type: outer_type,
            declared: capture.outer_scope.columns[outer_index].declared.clone(),
        });
        types.push(key_type(table.columns.get(inner_index), inner_type));
    }

    match needle {
        Some(needle) => {
            // A correlated NOT IN is unknown per correlation group; leave it
            // to per-row evaluation.
            if negated && !probes.is_empty() {
                return None;
            }
            let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
                &select.projection[0]
            else {
                return None;
            };
            let (index, data_type) = column_in(expr, &inner)?;
            if !lookup_types_exactly_compatible(&needle.data_type(), &data_type) {
                return None;
            }
            columns.push(SelectItem::UnnamedExpr(expr.clone()));
            probes.push(needle.clone());
            types.push(key_type(table.columns.get(index), data_type));
        }
        // Without correlation EXISTS is one cached evaluation already, and a
        // projection that was not reduced to a constant affects cardinality.
        None => {
            if probes.is_empty()
                || !matches!(
                    &select.projection[0],
                    SelectItem::UnnamedExpr(Expr::Value(value))
                        if value.value == sqlparser::ast::Value::Number("1".into(), false)
                )
            {
                return None;
            }
        }
    }
    let indexed = first_correlated.is_some_and(|column| {
        table.primary_key.first() == Some(&column)
            || table
                .physical_indexes()
                .any(|index| index.columns.first().is_some_and(|c| c.column_idx == column))
    });
    select.projection = columns;
    select.selection = local;
    let usage = analyze_query_column_usage(&query, ctx.config.dialect);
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
