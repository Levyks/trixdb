//! Null rejection, and the outer-join reductions it proves.
//!
//! A predicate rejects a set of input columns when it cannot be TRUE while all
//! of them are NULL. A `WHERE` conjunct that rejects the null-extended side of
//! an outer join discards every row the extension added, so the join may stop
//! adding them.

use trixdb_ir::expr::{BoundExpr, NullBehavior};
use trixdb_ir::spec::JoinType;
use trixdb_ir::{BinaryOp, UnaryOp};

use crate::logical::{LogicalPlan, PlanPayload};

/// Whether `expr` is NULL whenever every column `is_null` names is NULL.
///
/// `false` means "not proven".
fn null_result(expr: &BoundExpr, is_null: &dyn Fn(usize) -> bool) -> bool {
    let inner = |expr: &BoundExpr| null_result(expr, is_null);
    match expr {
        BoundExpr::Column { index, .. } => is_null(*index),
        BoundExpr::Unary {
            op: UnaryOp::Not | UnaryOp::Minus | UnaryOp::Plus,
            expr,
        } => inner(expr),
        BoundExpr::Cast { expr, .. } => inner(expr),
        BoundExpr::Binary { left, op, right } => match op {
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
        BoundExpr::Between {
            expr, low, high, ..
        } => inner(expr) || inner(low) || inner(high),
        BoundExpr::Like { expr, pattern, .. } => inner(expr) || inner(pattern),
        BoundExpr::InList { expr, list, .. } => !list.is_empty() && inner(expr),
        BoundExpr::Scalar { func, args } => {
            func.null_behavior() == NullBehavior::Strict && args.iter().any(inner)
        }
        _ => false,
    }
}

/// Whether `expr` cannot be TRUE while every column `is_null` names is NULL.
pub fn rejects_nulls(expr: &BoundExpr, is_null: &dyn Fn(usize) -> bool) -> bool {
    if null_result(expr, is_null) {
        return true;
    }
    match expr {
        BoundExpr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => rejects_nulls(left, is_null) || rejects_nulls(right, is_null),
        BoundExpr::Binary {
            left,
            op: BinaryOp::Or,
            right,
        } => rejects_nulls(left, is_null) && rejects_nulls(right, is_null),
        BoundExpr::IsNull {
            expr,
            negated: true,
        }
        | BoundExpr::IsBool {
            expr,
            negated: false,
            ..
        } => null_result(expr, is_null),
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
            .any(|filter| rejects_nulls(filter, &|column| (from..to).contains(&column)))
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
        Box::new(BoundExpr::Column {
            index,
            data_type: DataType::Int64,
            declared: String::new(),
        })
    }

    fn one() -> Box<BoundExpr> {
        Box::new(BoundExpr::Literal(Value::Int64(1)))
    }

    fn binary(left: Box<BoundExpr>, op: BinaryOp, right: Box<BoundExpr>) -> BoundExpr {
        BoundExpr::Binary { left, op, right }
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
            &BoundExpr::IsNull {
                expr: column(1),
                negated: false,
            },
            &second
        ));
        assert!(rejects_nulls(
            &BoundExpr::IsNull {
                expr: column(1),
                negated: true,
            },
            &second
        ));
        let either = binary(
            Box::new(equals.clone()),
            BinaryOp::Or,
            Box::new(binary(column(0), BinaryOp::Eq, one())),
        );
        assert!(!rejects_nulls(&either, &second));
        // NOT over an OR that may be FALSE for NULL inputs proves nothing.
        let negated = BoundExpr::Unary {
            op: UnaryOp::Not,
            expr: Box::new(binary(
                Box::new(equals),
                BinaryOp::And,
                Box::new(binary(column(0), BinaryOp::Eq, one())),
            )),
        };
        assert!(!rejects_nulls(&negated, &second));
    }
}
