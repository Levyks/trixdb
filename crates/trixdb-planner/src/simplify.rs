//! Algebraic `LogicalQuery -> LogicalQuery` rewrites.
//!
//! Constant folding over closed literal subexpressions, elimination of
//! filters that are trivially true, outer joins reduced by null-rejecting
//! filters, and of `DISTINCT` over rows already proven unique.

use trixdb_core::Value;
use trixdb_ir::expr::{BoundExpr, ExprKind, fold_constants};

use crate::logical::{LogicalPlan, LogicalQuery, PlanPayload};
use crate::nulls::reduce_outer_joins;
use crate::properties::unique_keys;

pub fn optimize_logical<P: PlanPayload>(mut query: LogicalQuery<P>) -> LogicalQuery<P> {
    query.body = Box::new(optimize_node(*query.body));
    query.body = Box::new(drop_redundant_distinct(*query.body));
    query.deferred_projection = query
        .deferred_projection
        .map(|exprs| exprs.into_iter().map(fold_constants).collect());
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
        LogicalPlan::TableFunction(mut function) => {
            function.args = function.args.into_iter().map(fold_constants).collect();
            LogicalPlan::TableFunction(function)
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
            subqueries,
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
                subqueries,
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
            let mut input = Box::new(optimize_node(*input));
            let direct_filter = direct_filter
                .map(fold_constants)
                .filter(|expr| !matches!(expr.node(), ExprKind::Literal(Value::Bool(true))));
            for c in &mut post_conjuncts {
                c.expr = fold_constants(c.expr.clone());
            }
            post_conjuncts
                .retain(|c| !matches!(c.expr.node(), ExprKind::Literal(Value::Bool(true))));
            // Every filter here applies above the joins of `input`. A row number
            // is appended after their columns and counts only surviving rows.
            let filters: Vec<&BoundExpr> = direct_filter
                .iter()
                .chain(post_conjuncts.iter().map(|conjunct| &conjunct.expr))
                .collect();
            reduce_outer_joins(&mut input, 0, &filters);
            LogicalPlan::Selection {
                input,
                scope,
                direct_filter,
                post_conjuncts,
                subqueries,
                has_rownum,
            }
        }
        LogicalPlan::LockRows { input, targets } => LogicalPlan::LockRows {
            input: Box::new(optimize_node(*input)),
            targets,
        },
        LogicalPlan::Aggregate {
            input,
            input_width,
            group_exprs,
            grouping_sets,
            specs,
            subqueries,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => LogicalPlan::Aggregate {
            input: Box::new(optimize_node(*input)),
            input_width,
            group_exprs: group_exprs.into_iter().map(fold_constants).collect(),
            grouping_sets,
            specs,
            subqueries,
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
