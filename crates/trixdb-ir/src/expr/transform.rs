//! Structural rewrites of bound expression trees.

use trixdb_core::{DataType, DbError};

use super::{BoundExpr, SubqueryHandle};

/// Rebuild a node with every direct child transformed. Aggregate arguments are
/// left in place.
pub fn map_bound_children(
    expr: BoundExpr,
    transform: impl Fn(BoundExpr) -> Result<BoundExpr, DbError> + Copy,
) -> Result<BoundExpr, DbError> {
    let t = transform;
    Ok(match expr {
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Outer { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::ScalarSubqueryEval { .. }
        | BoundExpr::AggregateRef(_) => expr,
        BoundExpr::Unary { op, expr } => BoundExpr::Unary {
            op,
            expr: Box::new(t(*expr)?),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(t(*left)?),
            op,
            right: Box::new(t(*right)?),
        },
        BoundExpr::IsNull { expr, negated } => BoundExpr::IsNull {
            expr: Box::new(t(*expr)?),
            negated,
        },
        BoundExpr::IsBool {
            expr,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: Box::new(t(*expr)?),
            value,
            negated,
        },
        BoundExpr::Between {
            expr,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: Box::new(t(*expr)?),
            negated,
            low: Box::new(t(*low)?),
            high: Box::new(t(*high)?),
        },
        BoundExpr::InList {
            expr,
            list,
            negated,
        } => BoundExpr::InList {
            expr: Box::new(t(*expr)?),
            list: list.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
            negated,
        },
        BoundExpr::InSubquery {
            expr,
            list,
            negated,
        } => BoundExpr::InSubquery {
            expr: Box::new(t(*expr)?),
            list: Box::new(t(*list)?),
            negated,
        },
        BoundExpr::Like {
            expr,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: Box::new(t(*expr)?),
            negated,
            pattern: Box::new(t(*pattern)?),
            case_insensitive,
            escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func,
            args: args.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast { expr, data_type } => BoundExpr::Cast {
            expr: Box::new(t(*expr)?),
            data_type,
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.map(|o| t(*o).map(Box::new)).transpose()?,
            conditions: conditions
                .into_iter()
                .map(|(condition, result)| Ok((t(condition)?, t(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.map(|e| t(*e).map(Box::new)).transpose()?,
        },
        BoundExpr::Aggregate(spec) => BoundExpr::Aggregate(spec),
    })
}

/// Shift every column index in a bound subtree by a constant. Used exactly
/// once: PRIOR operands bind against the parent half of the CONNECT BY
/// concatenated evaluation row, whose base is the child half's width. The
/// transform is total over the tree because the operand's column references
/// can only mean parent columns — every other leaf kind carries no row index.
pub fn shift_bound_columns(expr: BoundExpr, shift: usize) -> Result<BoundExpr, DbError> {
    if let BoundExpr::Column {
        index,
        data_type,
        declared,
    } = expr
    {
        return Ok(BoundExpr::Column {
            index: index + shift,
            data_type,
            declared,
        });
    }
    map_bound_children(expr, |child| shift_bound_columns(child, shift))
}

/// Demand-driven variant of the scalar-subquery rewrite: placeholders
/// become self-contained `ScalarSubqueryEval` nodes sharing one evaluator,
/// so each subquery runs exactly when a consuming expression demands its
/// value — never for rows or branches that never read it. No row-layout
/// surgery is involved, which is the point: CASE/COALESCE short-circuit
/// semantics (Oracle-verified) fall out of ordinary expression evaluation.
pub fn rewrite_scalar_subqueries_lazy(
    expr: &BoundExpr,
    slot_types: &[DataType],
    evaluator: &SubqueryHandle,
) -> Result<BoundExpr, DbError> {
    if let BoundExpr::ScalarSubquery { slot, data_type } = expr {
        return Ok(BoundExpr::ScalarSubqueryEval {
            slot: *slot,
            data_type: slot_types
                .get(*slot)
                .cloned()
                .unwrap_or_else(|| data_type.clone()),
            evaluator: evaluator.clone(),
        });
    }
    map_bound_children(expr.clone(), |child| {
        rewrite_scalar_subqueries_lazy(&child, slot_types, evaluator)
    })
}
