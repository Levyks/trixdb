//! Constant folding and literal normalization over bound expressions.

use trixdb_core::{DataType, Row, Value};

use super::{
    BoundExpr, Evaluation, ExprKind, ExprRef, NullBehavior, ScalarFunc, is_discardable,
    map_bound_children,
};
use crate::BinaryOp;

/// Numeric Oracle models that supply the entire date without session or
/// current-calendar defaults. Other models remain runtime expressions.
pub fn fixed_oracle_calendar_model(model: &str) -> bool {
    model.eq_ignore_ascii_case("YYYY-MM-DD") || model.eq_ignore_ascii_case("YYYY-MM-DD HH24:MI:SS")
}

/// A fixed model and, when present, captured literal language settings.
pub fn fixed_oracle_calendar_args(args: super::ExprList<'_>) -> bool {
    (args.len() == 2 || args.len() == 3)
        && matches!(args.at(1).node(), ExprKind::Literal(Value::Varchar(model))
            if fixed_oracle_calendar_model(model))
        && (args.len() == 2 || matches!(args.at(2).node(), ExprKind::Literal(_)))
}

/// Conservative constant folding over deterministic closed literal trees.
/// Skips CASE (short-circuit error preservation such as `1/0` in dead branches),
/// columns, sequences, subqueries and aggregates; builtin calls fold by their
/// declared effects.
pub fn fold_constants(expr: BoundExpr) -> BoundExpr {
    match expr.node() {
        ExprKind::Literal(_)
        | ExprKind::BindSlot { .. }
        | ExprKind::RuntimeSlot { .. }
        | ExprKind::Outer { .. }
        | ExprKind::Column { .. }
        | ExprKind::SequenceRef { .. }
        | ExprKind::ScalarSubquery { .. }
        | ExprKind::ScalarSubqueryEval { .. }
        | ExprKind::InSubquery { .. }
        | ExprKind::Aggregate(_)
        | ExprKind::AggregateRef(_)
        | ExprKind::Case { .. } => return expr,
        _ => {}
    }
    let Ok(folded) = map_bound_children(&expr, |child| Ok(fold_constants(child.to_expr()))) else {
        return expr;
    };
    fold_node(folded.as_ref()).unwrap_or(folded)
}

/// The folded form of a node whose children are folded already, or `None` to
/// keep it.
pub(super) fn fold_node(expr: ExprRef<'_>) -> Option<BoundExpr> {
    if let ExprKind::Scalar { func, .. } = expr.node() {
        return fold_call(*func, expr);
    }
    // Children are folded, so a pure constant is at most one operator deep
    // over literals unless a deeper one refused to fold for good.
    let literal = |child: ExprRef<'_>| matches!(child.node(), ExprKind::Literal(_));
    let pure = match expr.node() {
        ExprKind::Unary { expr, .. }
        | ExprKind::IsNull { expr, .. }
        | ExprKind::IsBool { expr, .. } => literal(expr),
        ExprKind::Binary { left, op, right } => {
            !matches!(op, BinaryOp::Divide | BinaryOp::Modulo) && literal(left) && literal(right)
        }
        _ => false,
    };
    if !pure {
        return None;
    }
    let value = expr.eval(&Row::new(Vec::new())).ok()?;
    if !matches!(
        value,
        Value::Bool(_) | Value::Int64(_) | Value::Float64(_) | Value::Decimal(_)
    ) {
        return None;
    }
    let literal = BoundExpr::literal(value);
    (literal.data_type() == expr.data_type()).then_some(literal)
}

/// Fold a builtin call by its declared properties: its effects, NULL behavior,
/// evaluation order and parameter classes.
fn fold_call(func: ScalarFunc, call: ExprRef<'_>) -> Option<BoundExpr> {
    let ExprKind::Scalar { args, .. } = call.node() else {
        return None;
    };
    // What a MySQL call returns, and whether it warns, depends on the statement.
    if matches!(func, ScalarFunc::MySql(_)) {
        return None;
    }
    // JSON constructors keep their structured arguments so an enclosing
    // constructor can embed the result as JSON rather than as a string.
    if matches!(
        func,
        ScalarFunc::Json(super::JsonFunc::Object | super::JsonFunc::Array)
    ) {
        return None;
    }
    let effects = func.effects();
    if effects.draws_entropy || effects.reads_clock {
        return None;
    }
    let data_type = call.data_type();
    // These numeric models supply the complete calendar date and have no
    // language, zone or current-date defaults. Keep other models at runtime.
    // Failed conversions remain in the expression so an unused branch or an
    // empty scan does not acquire an error during planning or binding.
    if matches!(
        func,
        ScalarFunc::Oracle(super::OracleFunc::ToDate | super::OracleFunc::ToTimestamp)
    ) && fixed_oracle_calendar_args(args)
        && args
            .iter()
            .all(|arg| matches!(arg.node(), ExprKind::Literal(_)))
        && let Ok(value @ Value::Timestamp(_)) = call.eval(&Row::new(Vec::new()))
    {
        let literal = BoundExpr::literal(value);
        return Some(if literal.data_type() == data_type {
            literal
        } else {
            BoundExpr::cast(literal, data_type)
        });
    }
    // Later arguments of a short-circuit call are never reached once the
    // first one decides.
    if func.evaluation() == Evaluation::ShortCircuit
        && matches!(func, ScalarFunc::Nvl | ScalarFunc::Coalesce)
        && let Some(first) = args.first()
        && let ExprKind::Literal(value) = first.node()
        && !value.is_null()
        && first.data_type() == data_type
    {
        return Some(first.to_expr());
    }
    let any_null = args.iter().any(is_null_literal);
    let all_literal = args
        .iter()
        .all(|arg| matches!(arg.node(), ExprKind::Literal(_)));
    if !any_null && !all_literal {
        return None;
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
        && any_null
        && args.iter().all(is_discardable)
    {
        return Some(BoundExpr::cast(BoundExpr::literal(Value::Null), data_type));
    }
    if admitted
        && all_literal
        && let Ok(value @ (Value::Int64(_) | Value::Varchar(_) | Value::Uuid(_))) =
            call.eval(&Row::new(Vec::new()))
    {
        let literal = BoundExpr::literal(value);
        // The description of the call is the description of the result.
        if literal.data_type() == data_type {
            return Some(literal);
        }
    }
    None
}

fn is_null_literal(expr: ExprRef<'_>) -> bool {
    matches!(expr.node(), ExprKind::Literal(Value::Null))
}

/// Put a literal compared with `side` into the stored spelling: UUID case, ENUM
/// member spelling, two-digit YEAR, and MySQL booleans against integers. The
/// column's domain was resolved when it was defined; nothing is re-derived
/// here, and no value is padded, narrowed or range-checked, because a
/// comparison reads the literal as written.
pub fn normalize_literal<'a>(side: impl Into<ExprRef<'a>>, literal: &mut BoundExpr) {
    if let Some(value) = literal.literal_mut() {
        normalize_value(side, value);
    }
}

/// [`normalize_literal`] of a value that is not in an expression.
pub fn normalize_value<'a>(side: impl Into<ExprRef<'a>>, value: &mut Value) {
    if let Some(stored) = stored_spelling(side.into(), value) {
        *value = stored;
    }
}

/// The value [`normalize_literal`] replaces `value` by, if it differs.
pub(super) fn stored_spelling(side: ExprRef<'_>, value: &Value) -> Option<Value> {
    let declared = match side.node() {
        ExprKind::Column { declared, .. } => declared.as_str(),
        _ => "",
    };
    let coerces = |value: &Value| {
        matches!(value, Value::Varchar(_))
            .then(|| side.data_type())
            .filter(|data_type| matches!(data_type, DataType::Uuid | DataType::Enum { .. }))
            .and_then(|data_type| crate::value::coerce_value(value.clone(), &data_type).ok())
    };
    if declared.is_empty() {
        return coerces(value);
    }
    if let Value::Bool(flag) = value
        && matches!(
            side.data_type(),
            DataType::Int64 | DataType::Unsigned { .. }
        )
    {
        return Some(Value::Int64(i64::from(*flag)));
    }
    if declared.starts_with("year") {
        return trixdb_core::Domain::year(1901, 2155, true)
            .ok()
            .and_then(|domain| domain.normalize_input("", value.clone()).ok());
    }
    coerces(value)
}

/// A bind value under the type its caller declared, when the value alone would
/// be read as another type.
pub fn typed_bind(value: Value, declared: Option<&DataType>) -> BoundExpr {
    let literal = BoundExpr::literal(value);
    match declared {
        Some(data_type) if literal.data_type() != *data_type => {
            BoundExpr::cast(literal, data_type.clone())
        }
        _ => literal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(func: ScalarFunc, args: Vec<BoundExpr>) -> BoundExpr {
        BoundExpr::scalar(func, args)
    }

    fn text(value: &str) -> BoundExpr {
        BoundExpr::literal(Value::Varchar(value.into()))
    }

    #[test]
    fn builtin_calls_fold_by_their_declared_properties() {
        assert_eq!(
            fold_constants(call(ScalarFunc::Upper, vec![text("a")])),
            text("A")
        );
        // Strict: a NULL argument decides, and the description is kept.
        let column = BoundExpr::column(0, DataType::Int64, String::new());
        let folded = fold_constants(call(
            ScalarFunc::Substr,
            vec![BoundExpr::literal(Value::Null), column],
        ));
        assert!(matches!(folded.node(), ExprKind::Cast { .. }), "{folded:?}");
        // Entropy is never folded.
        let guid = call(
            ScalarFunc::Oracle(crate::expr::OracleFunc::SysGuid),
            Vec::new(),
        );
        assert_eq!(fold_constants(guid.clone()), guid);
    }

    #[test]
    fn fixed_calendar_models_fold_without_eager_errors() {
        for func in [crate::expr::OracleFunc::ToDate, crate::expr::OracleFunc::ToTimestamp] {
            let make = |value: &str, model: &str| {
                call(
                    ScalarFunc::Oracle(func),
                    vec![text(value), text(model), BoundExpr::literal(Value::Null)],
                )
            };
            let valid = make("2026-11-04 12:34:56", "YYYY-MM-DD HH24:MI:SS");
            let folded = fold_constants(valid.clone());
            let row = Row::new(Vec::new());
            assert_eq!(folded.data_type(), valid.data_type());
            assert_eq!(folded.eval(&row).unwrap(), valid.eval(&row).unwrap());
            assert!(!matches!(folded.node(), ExprKind::Scalar { .. }));
            let invalid = make("not a date", "YYYY-MM-DD");
            assert_eq!(fold_constants(invalid.clone()), invalid);
            let incomplete = make("11-04", "MM-DD");
            assert_eq!(fold_constants(incomplete.clone()), incomplete);
        }
    }
}
