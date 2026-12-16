//! Structural rewrites of bound expression trees.

use trixdb_core::{DataType, DbError};

use super::{BoundExpr, ExprKind, ExprRef, SubqueryHandle};

/// Rebuild a node with every direct child transformed. Aggregate arguments are
/// left in place.
pub fn map_bound_children<'a>(
    expr: impl Into<ExprRef<'a>>,
    transform: impl Fn(ExprRef<'a>) -> Result<BoundExpr, DbError>,
) -> Result<BoundExpr, DbError> {
    expr.into().try_rebuild(transform)
}

/// Shift every column index in a bound subtree by a constant. Used exactly
/// once: PRIOR operands bind against the parent half of the CONNECT BY
/// concatenated evaluation row, whose base is the child half's width. The
/// transform is total over the tree because the operand's column references
/// can only mean parent columns — every other leaf kind carries no row index.
pub fn shift_bound_columns<'a>(
    expr: impl Into<ExprRef<'a>>,
    shift: usize,
) -> Result<BoundExpr, DbError> {
    let expr = expr.into();
    if let ExprKind::Column {
        index,
        data_type,
        declared,
    } = expr.node()
    {
        return Ok(BoundExpr::column(
            *index + shift,
            data_type.clone(),
            declared.clone(),
        ));
    }
    expr.try_rebuild(|child| shift_bound_columns(child, shift))
}

/// Demand-driven variant of the scalar-subquery rewrite: placeholders
/// become self-contained `ScalarSubqueryEval` nodes sharing one evaluator,
/// so each subquery runs exactly when a consuming expression demands its
/// value — never for rows or branches that never read it. No row-layout
/// surgery is involved, which is the point: CASE/COALESCE short-circuit
/// semantics (Oracle-verified) fall out of ordinary expression evaluation.
pub fn rewrite_scalar_subqueries_lazy<'a>(
    expr: impl Into<ExprRef<'a>>,
    slot_types: &[DataType],
    evaluator: &SubqueryHandle,
) -> Result<BoundExpr, DbError> {
    let expr = expr.into();
    if let ExprKind::ScalarSubquery { slot, data_type } = expr.node() {
        return Ok(BoundExpr::scalar_subquery_eval(
            *slot,
            slot_types
                .get(*slot)
                .cloned()
                .unwrap_or_else(|| data_type.clone()),
            evaluator.clone(),
        ));
    }
    expr.try_rebuild(|child| rewrite_scalar_subqueries_lazy(child, slot_types, evaluator))
}
