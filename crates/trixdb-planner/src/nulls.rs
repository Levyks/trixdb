//! Null rejection, and the outer-join reductions it proves.
//!
//! A predicate rejects a set of input columns when it cannot be TRUE while all
//! of them are NULL. A `WHERE` conjunct that rejects the null-extended side of
//! an outer join discards every row the extension added, so the join may stop
//! adding them.

use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, NullBehavior};
use trixdb_ir::spec::JoinType;
use trixdb_ir::{BinaryOp, UnaryOp};

use crate::logical::{LogicalPlan, PlanPayload};

/// Whether `expr` is NULL whenever every column `is_null` names is NULL.
///
/// `false` means "not proven".
fn null_result<'a>(expr: impl Into<ExprRef<'a>>, is_null: &dyn Fn(usize) -> bool) -> bool {
    let inner = |expr: ExprRef<'_>| null_result(expr, is_null);
    match expr.into().node() {
        ExprKind::Column { index, .. } => is_null(*index),
        ExprKind::Unary {
            op: UnaryOp::Not | UnaryOp::Minus | UnaryOp::Plus,
            expr,
        } => inner(expr),
        ExprKind::Cast { expr, .. } => inner(expr),
        ExprKind::Binary { left, op, right } => match op {
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::Plus
            | BinaryOp::Minus
            | BinaryOp::Multiply
            | BinaryOp::Divide
            | BinaryOp::Modulo => inner(left) || inner(right),
            // NULL AND FALSE is FALSE and NULL OR TRUE is TRUE.
            BinaryOp::And | BinaryOp::Or => inner(left) && inner(right),
            // Oracle concatenation reads NULL as the empty string.
            BinaryOp::StringConcat => false,
        },
        // BETWEEN is xpr >= low AND expr <= high. It is NULL when the
        // operand is NULL (both comparisons are NULL) or when both bounds are
        // NULL (both comparisons are NULL).
        ExprKind::Between {
            expr, low, high, ..
        } => inner(expr) || (inner(low) && inner(high)),
        ExprKind::Like { expr, pattern, .. } => inner(expr) || inner(pattern),
        ExprKind::InList { expr, list, .. } => !list.is_empty() && inner(expr),
        ExprKind::Scalar { func, args } => {
            func.null_behavior() == NullBehavior::Strict && args.iter().any(inner)
        }
        _ => false,
    }
}

/// Whether `expr` cannot be TRUE while every column `is_null` names is NULL.
pub fn rejects_nulls<'a>(
    expr: impl Into<ExprRef<'a>>,
    is_null: &dyn Fn(usize) -> bool,
) -> bool {
    let expr = expr.into();
    if null_result(expr, is_null) {
        return true;
    }
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => rejects_nulls(left, is_null) || rejects_nulls(right, is_null),
        ExprKind::Binary {
            left,
            op: BinaryOp::Or,
            right,
        } => rejects_nulls(left, is_null) && rejects_nulls(right, is_null),
        ExprKind::IsNull {
            expr,
            negated: true,
        }
        | ExprKind::IsBool {
            expr,
            negated: false,
            ..
        } => null_result(expr, is_null),
        // For non-negated BETWEEN a NULL in any operand makes at least one
        // comparison UNKNOWN, and UNKNOWN AND anything is never TRUE.
        // Negated BETWEEN is handled only through null_result above: a single
        // NULL bound can leave BETWEEN FALSE, which makes NOT BETWEEN TRUE.
        ExprKind::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            null_result(expr, is_null)
                || null_result(low, is_null)
                || null_result(high, is_null)
        }
        _ => false,
    }
}

/// Drop the null extension of every outer join in `plan` that `filters`, all
/// applied above it over columns starting at `base`, discard.
///
/// A `USING` or `NATURAL` join repeats its key columns in its output, so its
/// column positions are not those of its inputs: it and everything below it is
/// left as written.
pub(crate) fn reduce_outer_joins<P: PlanPayload>(
    plan: &mut LogicalPlan<P>,
    base: usize,
    filters: &[&BoundExpr],
) {
    let LogicalPlan::Join {
        left,
        right,
        join_type,
        coalesce_pairs,
        left_width,
        right_width,
        ..
    } = plan
    else {
        return;
    };
    if !coalesce_pairs.is_empty() {
        return;
    }
    let middle = base + *left_width;
    let end = middle + *right_width;
    let rejected = |from: usize, to: usize| {
        filters
            .iter()
            .any(|filter| rejects_nulls(*filter, &|column| (from..to).contains(&column)))
    };
    *join_type = match *join_type {
        JoinType::Left if rejected(middle, end) => JoinType::Inner,
        JoinType::Right if rejected(base, middle) => JoinType::Inner,
        // Rejecting one side removes the rows that null-extended it, which are
        // the unmatched rows of the other side.
        JoinType::Full => match (rejected(base, middle), rejected(middle, end)) {
            (true, true) => JoinType::Inner,
            (true, false) => JoinType::Left,
            (false, true) => JoinType::Right,
            (false, false) => JoinType::Full,
        },
        other => other,
    };
    reduce_outer_joins(left, base, filters);
    reduce_outer_joins(right, middle, filters);
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::{DataType, Value};

    fn column(index: usize) -> Box<BoundExpr> {
        Box::new(BoundExpr::column(index, DataType::Int64, String::new()))
    }

    fn one() -> Box<BoundExpr> {
        Box::new(BoundExpr::literal(Value::Int64(1)))
    }

    fn binary(left: Box<BoundExpr>, op: BinaryOp, right: Box<BoundExpr>) -> BoundExpr {
        BoundExpr::binary(left, op, right)
    }

    #[test]
    fn only_predicates_that_cannot_hold_over_nulls_reject() {
        let second = |index: usize| index == 1;
        let equals = binary(column(1), BinaryOp::Eq, one());
        assert!(rejects_nulls(&equals, &second));
        assert!(!rejects_nulls(
            &binary(column(0), BinaryOp::Eq, one()),
            &second
        ));
        assert!(!rejects_nulls(
            &BoundExpr::is_null(column(1), false),
            &second
        ));
        assert!(rejects_nulls(
            &BoundExpr::is_null(column(1), true),
            &second
        ));
        let either = binary(
            Box::new(equals.clone()),
            BinaryOp::Or,
            Box::new(binary(column(0), BinaryOp::Eq, one())),
        );
        assert!(!rejects_nulls(&either, &second));
        // NOT over an OR that may be FALSE for NULL inputs proves nothing.
        let negated = BoundExpr::unary(UnaryOp::Not, binary(
                Box::new(equals),
                BinaryOp::And,
                Box::new(binary(column(0), BinaryOp::Eq, one())),
            ));
        assert!(!rejects_nulls(&negated, &second));
    }

    #[test]
    fn between_null_rejection_matches_sql_and_for_not() {
        let second = |index: usize| index == 1;
        // expr >= NULL makes the non-negated BETWEEN never TRUE.
        let low_null = BoundExpr::between(column(0), false, column(1), one());
        assert!(rejects_nulls(&low_null, &second));
        // NOT BETWEEN can be TRUE when the upper comparison is FALSE.
        let low_null_not = BoundExpr::between(column(0), true, column(1), one());
        assert!(!rejects_nulls(&low_null_not, &second));
        // A NULL operand makes both comparisons NULL, hence NOT BETWEEN NULL.
        let value_null = BoundExpr::between(column(1), true, column(0), one());
        assert!(rejects_nulls(&value_null, &second));
        // Both bounds NULL also yields NULL through AND.
        let bounds_null = BoundExpr::between(
            column(0),
            true,
            column(1),
            column(1),
        );
        assert!(rejects_nulls(&bounds_null, &second));
        // Non-negated BETWEEN with either bound NULL cannot be TRUE.
        let high_null = BoundExpr::between(column(0), false, one(), column(1));
        assert!(rejects_nulls(&high_null, &second));
    }
}
