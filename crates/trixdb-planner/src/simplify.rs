//! Algebraic `LogicalQuery -> LogicalQuery` rewrites.
//!
//! Constant folding over closed literal subexpressions, elimination of
//! filters that are trivially true, outer joins reduced by null-rejecting
//! filters, and of `DISTINCT` over rows already proven unique.

use trixdb_core::{Row, Value};
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::{
    BoundExpr, Evaluation, NullBehavior, ScalarFunc, is_discardable, map_bound_children,
};

use crate::logical::{LogicalPlan, LogicalQuery, PlanPayload};
use crate::nulls::reduce_outer_joins;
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
            let mut input = Box::new(optimize_node(*input));
            let direct_filter = direct_filter
                .map(fold_constants)
                .filter(|expr| !matches!(expr, BoundExpr::Literal(Value::Bool(true))));
            for c in &mut post_conjuncts {
                c.expr = fold_constants(c.expr.clone());
            }
            post_conjuncts.retain(|c| !matches!(c.expr, BoundExpr::Literal(Value::Bool(true))));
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
/// columns, sequences, subqueries and aggregates; builtin calls fold by their
/// declared effects (see [`fold_call`]).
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
    let folded = match folded {
        BoundExpr::Scalar { func, args } => fold_call(func, args),
        other => other,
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

/// Fold a builtin call by its declared properties: its effects, NULL behavior,
/// evaluation order and parameter classes.
fn fold_call(func: ScalarFunc, args: Vec<BoundExpr>) -> BoundExpr {
    let call = BoundExpr::Scalar { func, args };
    let BoundExpr::Scalar { func, args } = &call else {
        unreachable!("built above");
    };
    let effects = func.effects();
    if effects.draws_entropy || effects.reads_clock {
        return call;
    }
    let data_type = call.data_type();
    // Later arguments of a short-circuit call are never reached once the
    // first one decides.
    if func.evaluation() == Evaluation::ShortCircuit
        && matches!(func, ScalarFunc::Nvl | ScalarFunc::Coalesce)
        && let Some(first @ BoundExpr::Literal(value)) = args.first()
        && !value.is_null()
        && first.data_type() == data_type
    {
        return first.clone();
    }
    let params = func.parameters();
    let admitted = args.iter().enumerate().all(|(at, arg)| {
        params
            .get(at)
            .or(params.last())
            .is_some_and(|class| class.admits(&arg.data_type()) || is_null_literal(arg))
    });
    if func.null_behavior() == NullBehavior::Strict
        && admitted
        && args.iter().any(is_null_literal)
        && args.iter().all(is_discardable)
    {
        return BoundExpr::Cast {
            expr: Box::new(BoundExpr::Literal(Value::Null)),
            data_type,
        };
    }
    if admitted
        && args.iter().all(|arg| matches!(arg, BoundExpr::Literal(_)))
        && let Ok(value @ (Value::Int64(_) | Value::Varchar(_))) =
            call.eval(&Row::new(Vec::new()))
    {
        let literal = BoundExpr::Literal(value);
        // The description of the call is the description of the result.
        if literal.data_type() == data_type {
            return literal;
        }
    }
    call
}

fn is_null_literal(expr: &BoundExpr) -> bool {
    matches!(expr, BoundExpr::Literal(Value::Null))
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

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::DataType;

    fn call(func: ScalarFunc, args: Vec<BoundExpr>) -> BoundExpr {
        BoundExpr::Scalar { func, args }
    }

    fn text(value: &str) -> BoundExpr {
        BoundExpr::Literal(Value::Varchar(value.into()))
    }

    #[test]
    fn builtin_calls_fold_by_their_declared_properties() {
        assert_eq!(
            fold_constants(call(ScalarFunc::Upper, vec![text("a")])),
            text("A")
        );
        // Strict: a NULL argument decides, and the description is kept.
        let column = BoundExpr::Column {
            index: 0,
            data_type: DataType::Int64,
            declared: String::new(),
        };
        let folded = fold_constants(call(
            ScalarFunc::Substr,
            vec![BoundExpr::Literal(Value::Null), column],
        ));
        assert!(matches!(folded, BoundExpr::Cast { .. }), "{folded:?}");
        // Entropy is never folded.
        let guid = call(
            ScalarFunc::Oracle(trixdb_ir::expr::OracleFunc::SysGuid),
            Vec::new(),
        );
        assert_eq!(fold_constants(guid.clone()), guid);
    }
}
