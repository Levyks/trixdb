//! Algebraic `LogicalQuery -> LogicalQuery` rewrites.
//!
//! Constant folding over closed literal subexpressions, elimination of
//! filters that are trivially true, and of `DISTINCT` over rows already proven
//! unique.

use trixdb_core::{Row, Value};
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::{BoundExpr, map_bound_children};

use crate::logical::{LogicalPlan, LogicalQuery, PlanPayload};
use crate::properties::unique_keys;

pub fn optimize_logical<P: PlanPayload>(mut query: LogicalQuery<P>) -> LogicalQuery<P> {
    query.body = Box::new(optimize_node(*query.body));
    // A locking read over DISTINCT is refused, which removing it would hide.
    if query.locks.is_none() {
        query.body = Box::new(drop_redundant_distinct(*query.body));
    }
    query.deferred_projection = query.deferred_projection.map(|exprs| {
        exprs
            .into_iter()
            .map(fold_constants)
            .collect()
    });
    query
}

/// `DISTINCT` compares the first `width` columns. When those include a unique
/// key of its input, no two rows are equal and every row passes.
fn drop_redundant_distinct<P: PlanPayload>(plan: LogicalPlan<P>) -> LogicalPlan<P> {
    match plan {
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => {
            let compared = width.unwrap_or(output_schema.len());
            if unique_keys(&input)
                .iter()
                .any(|key| key.iter().all(|position| *position < compared))
            {
                *input
            } else {
                LogicalPlan::Distinct {
                    input,
                    width,
                    output_schema,
                }
            }
        }
        other => other,
    }
}

fn optimize_node<P: PlanPayload>(plan: LogicalPlan<P>) -> LogicalPlan<P> {
    match plan {
        LogicalPlan::TableScan(mut scan) => {
            scan.scan_predicate = scan.scan_predicate.map(fold_constants);
            scan.bound_filter = scan.bound_filter.map(fold_constants);
            LogicalPlan::TableScan(scan)
        }
        LogicalPlan::SysRelScan(mut sys) => {
            sys.bound_filter = sys.bound_filter.map(fold_constants);
            LogicalPlan::SysRelScan(sys)
        }
        LogicalPlan::Derived {
            query,
            output_schema,
        } => LogicalPlan::Derived {
            query: Box::new(optimize_logical(*query)),
            output_schema,
        },
        LogicalPlan::View(mut view) => {
            view.query = Box::new(optimize_logical(*view.query));
            view.bound_filter = view.bound_filter.map(fold_constants);
            LogicalPlan::View(view)
        }
        LogicalPlan::ConnectBy {
            input,
            condition,
            start_with,
            nocycle,
            has_prior,
            scan_width,
            extras,
            output_schema,
        } => LogicalPlan::ConnectBy {
            input: Box::new(optimize_node(*input)),
            condition: fold_constants(condition),
            start_with: start_with.map(fold_constants),
            nocycle,
            has_prior,
            scan_width,
            extras,
            output_schema,
        },
        LogicalPlan::Join {
            left,
            right,
            join_type,
            predicate,
            coalesce_pairs,
            left_width,
            right_width,
            left_scope,
            merged_scope,
            output_schema,
            mut right_candidate,
            propagate_enforced,
        } => {
            if let Some(cand) = &mut right_candidate {
                cand.constraint_on = cand.constraint_on.take().map(fold_constants);
            }
            LogicalPlan::Join {
                left: Box::new(optimize_node(*left)),
                right: Box::new(optimize_node(*right)),
                join_type,
                predicate: predicate.map(fold_constants),
                coalesce_pairs,
                left_width,
                right_width,
                left_scope,
                merged_scope,
                output_schema,
                right_candidate,
                propagate_enforced,
            }
        }
        LogicalPlan::Selection {
            input,
            scope,
            direct_filter,
            mut post_conjuncts,
            subqueries,
            has_rownum,
        } => {
            let input = Box::new(optimize_node(*input));
            let direct_filter = direct_filter
                .map(fold_constants)
                .filter(|expr| !matches!(expr, BoundExpr::Literal(Value::Bool(true))));
            for c in &mut post_conjuncts {
                c.expr = fold_constants(c.expr.clone());
            }
            post_conjuncts.retain(|c| !matches!(c.expr, BoundExpr::Literal(Value::Bool(true))));
            // Push non-subquery, non-ROWNUM selection filter into empty-filter View/SysRel?
            // TableScan already received direct_filter / scan_predicate during bind; if a pure
            // local filter wraps a TableScan with no existing bound_filter and no ROWNUM/subquery,
            // leave ROWNUM ordering exact by keeping Selection intact.
            LogicalPlan::Selection {
                input,
                scope,
                direct_filter,
                post_conjuncts,
                subqueries,
                has_rownum,
            }
        }
        LogicalPlan::Aggregate {
            input,
            input_width,
            group_exprs,
            specs,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => LogicalPlan::Aggregate {
            input: Box::new(optimize_node(*input)),
            input_width,
            group_exprs: group_exprs.into_iter().map(fold_constants).collect(),
            specs,
            output_exprs: output_exprs.into_iter().map(fold_constants).collect(),
            having: having.map(fold_constants),
            physical_schema,
            carry_input_for_order,
        },
        LogicalPlan::Project {
            input,
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        } => LogicalPlan::Project {
            input: Box::new(optimize_node(*input)),
            exprs: exprs.into_iter().map(fold_constants).collect(),
            subqueries,
            physical_schema,
            carry_input_for_order,
        },
        LogicalPlan::Window {
            input,
            specs,
            output_schema,
        } => LogicalPlan::Window {
            input: Box::new(optimize_node(*input)),
            specs,
            output_schema,
        },
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => LogicalPlan::Distinct {
            input: Box::new(optimize_node(*input)),
            width,
            output_schema,
        },
        LogicalPlan::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => LogicalPlan::SetOp {
            left: Box::new(optimize_node(*left)),
            right: Box::new(optimize_node(*right)),
            op,
            left_coercions,
            right_coercions,
            output_schema,
        },
        LogicalPlan::Lateral {
            left,
            right,
            left_scope,
            predicate,
            keep_unmatched,
            right_width,
            output_schema,
        } => LogicalPlan::Lateral {
            left: Box::new(optimize_node(*left)),
            right,
            left_scope,
            predicate: predicate.map(fold_constants),
            keep_unmatched,
            right_width,
            output_schema,
        },
        other @ (LogicalPlan::Dual { .. } | LogicalPlan::WorkingTable { .. }) => other,
    }
}

/// Conservative constant folding over deterministic closed literal trees.
/// Skips CASE (short-circuit error preservation such as `1/0` in dead branches),
/// columns, sequences, subqueries, aggregates, and non-deterministic scalar calls.
pub fn fold_constants(expr: BoundExpr) -> BoundExpr {
    match &expr {
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Outer { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::ScalarSubqueryEval { .. }
        | BoundExpr::InSubquery { .. }
        | BoundExpr::Aggregate(_)
        | BoundExpr::AggregateRef(_)
        | BoundExpr::Case { .. } => return expr,
        _ => {}
    }

    let folded = map_bound_children(expr.clone(), |child| Ok(fold_constants(child)));
    let Ok(folded) = folded else {
        return expr;
    };

    if is_pure_constant(&folded)
        && let Ok(value) = folded.eval(&Row::new(Vec::new()))
    {
        match &value {
            Value::Bool(_) | Value::Int64(_) | Value::Float64(_) | Value::Decimal(_) => {
                let is_null = value.is_null();
                let lit = BoundExpr::Literal(value);
                if is_null || lit.data_type() == folded.data_type() {
                    return lit;
                }
            }
            _ => {}
        }
    }
    folded
}

fn is_pure_constant(expr: &BoundExpr) -> bool {
    match expr {
        BoundExpr::Literal(_) => true,
        BoundExpr::Unary { expr, .. } => is_pure_constant(expr),
        BoundExpr::Binary { left, op, right } => {
            !matches!(op, BinaryOp::Divide | BinaryOp::Modulo)
                && is_pure_constant(left)
                && is_pure_constant(right)
        }
        BoundExpr::IsNull { expr, .. } | BoundExpr::IsBool { expr, .. } => is_pure_constant(expr),
        _ => false,
    }
}
