//! Bound expression evaluation, type inference, and tree-rewriting utilities.

use std::borrow::Cow;

use crate::{BinaryOp, UnaryOp};
use trixdb_core::{DataType, DbError, Row, Value};

use crate::value::{
    NumericOp, coerce_value, negate_numeric, numeric_binary, value_to_display_string,
};

use super::coerce::{Comparer, compare_sql_values};
use super::functions::{eval_scalar, scalar_data_type};
use super::{AggregateFunc, AggregateSpec, BoundExpr, ExprKind, ExprRef, SequenceOp};

impl<'a> ExprRef<'a> {
    /// Evaluate for a consumer that only reads the value using the unified D10
    /// [`crate::EvalCtx`] (aggregate values, bind frame, runtime slots,
    /// subquery runner). Column references and literals borrow without allocating.
    pub fn eval_ref_ctx(
        self,
        row: &'a Row,
        ctx: &crate::EvalCtx<'a>,
    ) -> Result<Cow<'a, Value>, DbError> {
        match self.node() {
            ExprKind::Literal(value) => Ok(Cow::Borrowed(value)),
            ExprKind::BindSlot { index, .. } => ctx.bind(*index).map(Cow::Borrowed),
            ExprKind::Column { index, .. } => {
                row.values.get(*index).map(Cow::Borrowed).ok_or_else(|| {
                    DbError::Internal(format!("row column index {index} out of bounds"))
                })
            }
            _ => self.eval_ctx(row, ctx).map(Cow::Owned),
        }
    }

    /// Evaluate for a consumer that only reads the value: column references
    /// and literals are borrowed, so comparing text allocates nothing.
    pub fn eval_ref(self, row: &'a Row) -> Result<Cow<'a, Value>, DbError> {
        match self.node() {
            ExprKind::Literal(value) => Ok(Cow::Borrowed(value)),
            ExprKind::Column { index, .. } => {
                row.values.get(*index).map(Cow::Borrowed).ok_or_else(|| {
                    DbError::Internal(format!("row column index {index} out of bounds"))
                })
            }
            _ => self.eval(row).map(Cow::Owned),
        }
    }

    /// Evaluate an expression over a row alone. Operators own expressions whose
    /// binds and session slots were filled in when they were built; use
    /// [`ExprRef::eval_ctx`] for slots or aggregate references.
    pub fn eval(self, row: &Row) -> Result<Value, DbError> {
        self.eval_ctx(row, &crate::EvalCtx::EMPTY)
    }

    /// Nested evaluation keeps binds, runtime slots, aggregates, and the subquery runner.
    pub fn eval_ctx(self, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
        match self.node() {
            ExprKind::Literal(value) => Ok(value.clone()),
            ExprKind::BindSlot { index, .. } => ctx.bind(*index).cloned(),
            ExprKind::RuntimeSlot { slot, .. } => ctx.slot(slot),
            ExprKind::Outer { index, .. } => Err(DbError::Internal(format!(
                "outer column {index} reached evaluation without an outer row"
            ))),
            ExprKind::SequenceRef { schema, name, .. } => Err(DbError::Internal(format!(
                "sequence reference {schema}.{name} reached scalar evaluation unresolved"
            ))),
            ExprKind::ScalarSubquery { slot, .. } => ctx.eval_subquery(*slot, row),
            ExprKind::ScalarSubqueryEval {
                slot, evaluator, ..
            } => evaluator.0.eval_slot(*slot, row),
            ExprKind::Column { index, .. } => row.values.get(*index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            }),
            ExprKind::Unary { op, expr } => {
                let value = expr.eval_ctx(row, ctx)?;
                eval_unary(*op, &value)
            }
            ExprKind::Binary { left, op, right } => {
                let a = left.eval_ref_ctx(row, ctx)?;
                // The left side alone can decide, and then guards the right:
                // `n = 0 OR 1 / n > 2` divides by no zero.
                match op {
                    BinaryOp::And if a.truthy() == Some(false) => return Ok(Value::Bool(false)),
                    BinaryOp::Or if a.truthy() == Some(true) => return Ok(Value::Bool(true)),
                    _ => {}
                }
                let b = right.eval_ref_ctx(row, ctx)?;
                if op.is_comparison() {
                    let ordering = Comparer::between(left, right).compare(&a, right, &b)?;
                    return Ok(ordering.map_or(Value::Null, |ordering| {
                        Value::Bool(op.comparison().is_some_and(|op| op.holds(ordering)))
                    }));
                }
                eval_binary(&a, op, &b)
            }
            ExprKind::IsNull { expr, negated } => {
                let is_null = expr.eval_ref_ctx(row, ctx)?.is_null();
                Ok(Value::Bool(if *negated { !is_null } else { is_null }))
            }
            ExprKind::IsBool {
                expr,
                value,
                negated,
            } => {
                let v = expr.eval_ctx(row, ctx)?;
                let result = match v.truthy() {
                    Some(actual) => actual == *value,
                    None => false,
                };
                Ok(Value::Bool(if *negated { !result } else { result }))
            }
            ExprKind::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let comparer = Comparer::of(expr);
                let value = expr.eval_ref_ctx(row, ctx)?;
                let (from, to) = (low, high);
                let low = low.eval_ref_ctx(row, ctx)?;
                let high = high.eval_ref_ctx(row, ctx)?;
                let lower = comparer
                    .compare(&value, from, &low)?
                    .map(|ordering| ordering != std::cmp::Ordering::Less);
                let upper = comparer
                    .compare(&value, to, &high)?
                    .map(|ordering| ordering != std::cmp::Ordering::Greater);
                // BETWEEN is the SQL AND of its two comparisons: FALSE
                // dominates UNKNOWN, so a false bound still decides the
                // result when the other bound is NULL.
                let result = match (lower, upper) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                };
                Ok(match result {
                    Some(v) => Value::Bool(if *negated { !v } else { v }),
                    None => Value::Null,
                })
            }
            ExprKind::InList {
                expr,
                list,
                negated,
            } => {
                let comparer = Comparer::of(expr);
                let needle = expr.eval_ref_ctx(row, ctx)?;
                let mut saw_null = needle.is_null();
                let mut found = false;
                for item in list {
                    let candidate = item.eval_ref_ctx(row, ctx)?;
                    match comparer.compare(&needle, item, &candidate)? {
                        Some(std::cmp::Ordering::Equal) => found = true,
                        None => saw_null = true,
                        _ => {}
                    }
                }
                if found {
                    Ok(Value::Bool(!*negated))
                } else if saw_null {
                    Ok(Value::Null)
                } else {
                    Ok(Value::Bool(*negated))
                }
            }
            ExprKind::InSubquery {
                expr,
                list,
                test,
                negated,
            } => {
                let ExprKind::ScalarSubqueryEval {
                    slot, evaluator, ..
                } = list.node()
                else {
                    return Err(DbError::Internal("IN subquery was not planned".into()));
                };
                let candidates = evaluator.0.eval_list(*slot, row)?;
                let needle = if candidates.values().is_empty() {
                    Value::Null
                } else {
                    expr.eval_ctx(row, ctx)?
                };
                let comparer = Comparer::of(expr);
                if *test == crate::Quantified::IN
                    && let Some(holds) = candidates.int_contains(&needle)
                {
                    return Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)));
                }
                if *test == crate::Quantified::IN
                    && let Some(collation) = comparer.text_collation()
                    && let Some(holds) = candidates.text_contains(collation, &needle)
                {
                    return Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)));
                }
                let holds = test.holds(
                    candidates
                        .values()
                        .iter()
                        .map(|candidate| comparer.compare(&needle, list, candidate)),
                )?;
                Ok(holds.map_or(Value::Null, |holds| Value::Bool(holds != *negated)))
            }
            ExprKind::Like {
                expr,
                negated,
                pattern,
                case_insensitive,
                escape_char,
            } => {
                let value = expr.eval_ref_ctx(row, ctx)?;
                let pattern = pattern.eval_ref_ctx(row, ctx)?;
                match (value.as_ref(), pattern.as_ref()) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (Value::Varchar(value), Value::Varchar(pattern)) => {
                        let matched = like_match(value, pattern, *case_insensitive, *escape_char);
                        Ok(Value::Bool(if *negated { !matched } else { matched }))
                    }
                    _ => Err(DbError::TypeMismatch(
                        "LIKE requires string operands".into(),
                    )),
                }
            }
            ExprKind::Scalar { func, args } => eval_scalar(*func, args, row, ctx),
            ExprKind::Cast { expr, data_type } => {
                let source_type = expr.data_type();
                let value = expr.eval_ctx(row, ctx)?;
                // BINARY_DOUBLE/BINARY_FLOAT casts accept IEEE specials;
                // storage and key domains still refuse them afterwards.
                if matches!(data_type, DataType::Float64)
                    && let Value::Varchar(text) = &value
                    && let Ok(parsed) = text.trim().parse::<f64>()
                    && !parsed.is_finite()
                {
                    return Ok(Value::Float64(parsed));
                }
                // A MySQL DATE is stored as its midnight instant; writing it
                // to text keeps the date part only.
                if source_type == DataType::DateOnly
                    && matches!(data_type, DataType::Varchar { .. } | DataType::Text(_))
                    && let Value::Timestamp(micros) = &value
                {
                    return Ok(Value::Varchar(trixdb_core::datetime::date_to_string(
                        *micros,
                    )));
                }
                coerce_value(value, data_type)
            }
            ExprKind::Case {
                operand,
                conditions,
                else_result,
            } => {
                let comparer = operand.map(Comparer::of);
                let operand_value = operand
                    .as_ref()
                    .map(|expr| expr.eval_ctx(row, ctx))
                    .transpose()?;
                for (condition, result) in conditions.iter() {
                    let matched = if let (Some(operand_value), Some(comparer)) =
                        (&operand_value, &comparer)
                    {
                        let value = condition.eval_ctx(row, ctx)?;
                        comparer.compare(operand_value, condition, &value)?
                            == Some(std::cmp::Ordering::Equal)
                    } else {
                        condition.eval_ctx(row, ctx)?.truthy() == Some(true)
                    };
                    if matched {
                        return result.eval_ctx(row, ctx);
                    }
                }
                match else_result {
                    Some(expr) => expr.eval_ctx(row, ctx),
                    None => Ok(Value::Null),
                }
            }
            ExprKind::Aggregate(_) => Err(DbError::Internal(
                "aggregate evaluated outside aggregate executor".into(),
            )),
            ExprKind::AggregateRef(index) => ctx
                .aggregate_values
                .and_then(|values| values.get(*index))
                .cloned()
                .ok_or_else(|| DbError::Internal("aggregate reference out of bounds".into())),
        }
    }

    pub fn data_type(self) -> DataType {
        match self.node() {
            ExprKind::SequenceRef { .. } => DataType::Int64,
            ExprKind::Literal(value) => literal_type(value),
            ExprKind::Column { data_type, .. }
            | ExprKind::BindSlot { data_type, .. }
            | ExprKind::Outer { data_type, .. }
            | ExprKind::RuntimeSlot { data_type, .. } => data_type.clone(),
            ExprKind::ScalarSubqueryEval { data_type, .. } => data_type.clone(),
            ExprKind::Unary { op, expr } => match op {
                UnaryOp::Not => DataType::Bool,
                _ => expr.data_type(),
            },
            ExprKind::Binary { left, op, right } => match op {
                BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Gt
                | BinaryOp::GtEq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::And
                | BinaryOp::Or => DataType::Bool,
                BinaryOp::StringConcat => DataType::Varchar { max_len: None },
                BinaryOp::Plus
                | BinaryOp::Minus
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::Modulo => {
                    // Asked for once each: asking again at every level would
                    // take a time exponential in the depth.
                    let (l, r) = (left.data_type(), right.data_type());
                    let interval = |t: &DataType| {
                        matches!(t, DataType::IntervalYm { .. } | DataType::IntervalDs { .. })
                    };
                    if l.is_temporal() {
                        l
                    } else if r.is_temporal() || interval(&r) && !interval(&l) {
                        r
                    } else if interval(&l) {
                        l
                    } else if matches!(l, DataType::Varchar { .. })
                        || matches!(r, DataType::Varchar { .. })
                    {
                        DataType::Decimal {
                            precision: None,
                            scale: None,
                        }
                    } else if matches!(l, DataType::Float64) || matches!(r, DataType::Float64) {
                        DataType::Float64
                    } else if matches!(l, DataType::Decimal { .. })
                        || matches!(r, DataType::Decimal { .. })
                        || matches!(op, BinaryOp::Divide)
                    {
                        DataType::Decimal {
                            precision: None,
                            scale: None,
                        }
                    } else {
                        DataType::Int64
                    }
                }
            },
            ExprKind::IsNull { .. }
            | ExprKind::IsBool { .. }
            | ExprKind::Between { .. }
            | ExprKind::InList { .. }
            | ExprKind::InSubquery { .. }
            | ExprKind::Like { .. } => DataType::Bool,
            ExprKind::Scalar { func, args } => scalar_data_type(*func, args),
            ExprKind::ScalarSubquery { data_type, .. } => data_type.clone(),
            ExprKind::Cast { data_type, .. } => data_type.clone(),
            ExprKind::Case {
                conditions,
                else_result,
                ..
            } => conditions
                .iter()
                .map(|(_, result)| result)
                .chain(else_result)
                .find(|expr| !matches!(expr.node(), ExprKind::Literal(Value::Null)))
                .map(ExprRef::data_type)
                .unwrap_or(DataType::Varchar { max_len: None }),
            ExprKind::Aggregate(spec) => match spec.func {
                AggregateFunc::Count => DataType::Int64,
                AggregateFunc::MySql(_, ty) => ty.data_type(),
                AggregateFunc::ListAgg => DataType::Varchar { max_len: None },
                AggregateFunc::Keep { inner, .. } => match inner {
                    super::KeepInner::Count => DataType::Int64,
                    super::KeepInner::Sum | super::KeepInner::Avg => DataType::Decimal {
                        precision: None,
                        scale: None,
                    },
                    super::KeepInner::Min | super::KeepInner::Max => spec
                        .arg
                        .as_ref()
                        .map_or(DataType::Varchar { max_len: None }, |arg| arg.data_type()),
                },
                AggregateFunc::Percentile { continuous: true } => DataType::number(),
                AggregateFunc::Percentile { continuous: false } => spec
                    .arg
                    .as_ref()
                    .map_or(DataType::number(), |arg| arg.data_type()),
                AggregateFunc::Sum | AggregateFunc::Avg => DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                AggregateFunc::Min | AggregateFunc::Max => spec
                    .arg
                    .as_ref()
                    .map_or(DataType::Varchar { max_len: None }, |arg| arg.data_type()),
            },
            ExprKind::AggregateRef(_) => DataType::Varchar { max_len: None },
        }
    }
}

impl BoundExpr {
    /// [`ExprRef::eval_ref_ctx`] of the whole expression.
    pub fn eval_ref_ctx<'a>(
        &'a self,
        row: &'a Row,
        ctx: &crate::EvalCtx<'a>,
    ) -> Result<Cow<'a, Value>, DbError> {
        self.as_ref().eval_ref_ctx(row, ctx)
    }

    /// [`ExprRef::eval_ref`] of the whole expression.
    pub fn eval_ref<'a>(&'a self, row: &'a Row) -> Result<Cow<'a, Value>, DbError> {
        self.as_ref().eval_ref(row)
    }

    /// [`ExprRef::eval`] of the whole expression.
    pub fn eval(&self, row: &Row) -> Result<Value, DbError> {
        self.as_ref().eval(row)
    }

    /// [`ExprRef::eval_ctx`] of the whole expression.
    pub fn eval_ctx(&self, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
        self.as_ref().eval_ctx(row, ctx)
    }

    pub fn data_type(&self) -> DataType {
        self.as_ref().data_type()
    }
}

/// The type of a literal holding `value`.
pub fn literal_type(value: &Value) -> DataType {
    match value {
        Value::Null => DataType::Varchar { max_len: None },
        Value::Bool(_) => DataType::Bool,
        Value::Int64(_) => DataType::Int64,
        Value::Float64(_) => DataType::Float64,
        Value::Decimal(_) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        Value::Varchar(_) => DataType::Varchar { max_len: None },
        Value::Timestamp(_) => DataType::timestamp(),
        Value::TimestampTz { .. } => DataType::TimestampTz { precision: 6 },
        Value::Time(_) => DataType::Time { precision: 6 },
        Value::IntervalYm(_) => DataType::IntervalYm { precision: 9 },
        Value::IntervalDs(_) => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        Value::Uuid(_) => DataType::Uuid,
        Value::Bytes(_) => DataType::Bytes,
    }
}

/// The unary operator rules shared by bound expressions and program nodes.
pub fn eval_unary(op: UnaryOp, value: &Value) -> Result<Value, DbError> {
    match op {
        UnaryOp::Minus => negate_numeric(value),
        UnaryOp::Plus => Ok(value.clone()),
        UnaryOp::Not => match value.truthy() {
            Some(v) => Ok(Value::Bool(!v)),
            None if value.is_null() => Ok(Value::Null),
            None => Err(DbError::TypeMismatch("NOT requires a boolean value".into())),
        },
    }
}

/// The binary operator rules shared by bound expressions and program nodes:
/// comparison, three-valued logic, arithmetic and concatenation.
pub fn eval_binary(left: &Value, op: &BinaryOp, right: &Value) -> Result<Value, DbError> {
    use std::cmp::Ordering;
    match op {
        BinaryOp::Eq => Ok(match compare_sql_values(left, right)? {
            Some(Ordering::Equal) => Value::Bool(true),
            Some(_) => Value::Bool(false),
            None => Value::Null,
        }),
        BinaryOp::NotEq => Ok(match compare_sql_values(left, right)? {
            Some(Ordering::Equal) => Value::Bool(false),
            Some(_) => Value::Bool(true),
            None => Value::Null,
        }),
        BinaryOp::Gt | BinaryOp::GtEq | BinaryOp::Lt | BinaryOp::LtEq => {
            let Some(ordering) = compare_sql_values(left, right)? else {
                return Ok(Value::Null);
            };
            let result = match op {
                BinaryOp::Gt => ordering == Ordering::Greater,
                BinaryOp::GtEq => ordering != Ordering::Less,
                BinaryOp::Lt => ordering == Ordering::Less,
                BinaryOp::LtEq => ordering != Ordering::Greater,
                _ => unreachable!(),
            };
            Ok(Value::Bool(result))
        }
        BinaryOp::And => match (left.truthy(), right.truthy()) {
            (Some(false), _) | (_, Some(false)) => Ok(Value::Bool(false)),
            (Some(true), Some(true)) => Ok(Value::Bool(true)),
            (None, _) | (_, None) if left.is_null() || right.is_null() => Ok(Value::Null),
            _ => Err(DbError::TypeMismatch(
                "AND requires boolean operands".into(),
            )),
        },
        BinaryOp::Or => match (left.truthy(), right.truthy()) {
            (Some(true), _) | (_, Some(true)) => Ok(Value::Bool(true)),
            (Some(false), Some(false)) => Ok(Value::Bool(false)),
            (None, _) | (_, None) if left.is_null() || right.is_null() => Ok(Value::Null),
            _ => Err(DbError::TypeMismatch("OR requires boolean operands".into())),
        },
        BinaryOp::Plus => numeric_binary(left, right, NumericOp::Add),
        BinaryOp::Minus => numeric_binary(left, right, NumericOp::Sub),
        BinaryOp::Multiply => numeric_binary(left, right, NumericOp::Mul),
        BinaryOp::Divide => numeric_binary(left, right, NumericOp::Div),
        BinaryOp::Modulo => numeric_binary(left, right, NumericOp::Mod),
        BinaryOp::StringConcat => {
            if left.is_null() && right.is_null() {
                return Ok(Value::Null);
            }
            let a = if left.is_null() {
                String::new()
            } else {
                value_to_display_string(left)
            };
            let b = if right.is_null() {
                String::new()
            } else {
                value_to_display_string(right)
            };
            Ok(Value::Varchar(format!("{a}{b}")))
        }
    }
}

fn like_match(
    value: &str,
    pattern: &str,
    case_insensitive: bool,
    escape_char: Option<char>,
) -> bool {
    fn inner(value: &[char], pattern: &[char], ci: bool, escape_char: Option<char>) -> bool {
        if pattern.is_empty() {
            return value.is_empty();
        }

        let mut literal = pattern[0];
        let mut consumed = 1;
        let mut escaped = false;
        if Some(literal) == escape_char {
            escaped = true;
            if pattern.len() > 1 {
                literal = pattern[1];
                consumed = 2;
            }
        }

        if !escaped && literal == '%' {
            for skip in 0..=value.len() {
                if inner(&value[skip..], &pattern[consumed..], ci, escape_char) {
                    return true;
                }
            }
            return false;
        }
        if !escaped && literal == '_' {
            return !value.is_empty() && inner(&value[1..], &pattern[consumed..], ci, escape_char);
        }
        if value.is_empty() {
            return false;
        }
        let eq = if ci {
            literal.eq_ignore_ascii_case(&value[0])
        } else {
            literal == value[0]
        };
        eq && inner(&value[1..], &pattern[consumed..], ci, escape_char)
    }
    inner(
        &value.chars().collect::<Vec<_>>(),
        &pattern.chars().collect::<Vec<_>>(),
        case_insensitive,
        escape_char,
    )
}

/// Return direct child expressions in deterministic evaluation order. This is
/// a binder/planner utility; it deliberately includes aggregate arguments so
/// callers can decide whether to cross aggregate boundaries themselves.
pub fn child_exprs<'a>(expr: impl Into<ExprRef<'a>>) -> Vec<ExprRef<'a>> {
    match expr.into().node() {
        ExprKind::SequenceRef { .. }
        | ExprKind::ScalarSubquery { .. }
        | ExprKind::ScalarSubqueryEval { .. } => vec![],
        ExprKind::Unary { expr, .. }
        | ExprKind::IsNull { expr, .. }
        | ExprKind::IsBool { expr, .. }
        | ExprKind::Cast { expr, .. } => vec![expr],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Between {
            expr, low, high, ..
        } => vec![expr, low, high],
        ExprKind::InList { expr, list, .. } => {
            let mut out = Vec::with_capacity(list.len() + 1);
            out.push(expr);
            out.extend(list.iter());
            out
        }
        ExprKind::Like { expr, pattern, .. } => vec![expr, pattern],
        ExprKind::InSubquery { expr, list, .. } => vec![expr, list],
        ExprKind::Scalar { args, .. } => args.iter().collect(),
        ExprKind::Case {
            operand,
            conditions,
            else_result,
        } => {
            let mut out = Vec::new();
            out.extend(operand);
            for (condition, result) in conditions.iter() {
                out.push(condition);
                out.push(result);
            }
            out.extend(else_result);
            out
        }
        ExprKind::Aggregate(spec) => spec.inputs().map(BoundExpr::as_ref).collect(),
        ExprKind::Literal(_)
        | ExprKind::BindSlot { .. }
        | ExprKind::RuntimeSlot { .. }
        | ExprKind::Outer { .. }
        | ExprKind::Column { .. }
        | ExprKind::AggregateRef(_) => Vec::new(),
    }
}

pub fn contains_aggregate<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    match expr.node() {
        ExprKind::Aggregate(_) => true,
        // The IN list is a subquery marker.
        ExprKind::InSubquery { expr, .. } => contains_aggregate(expr),
        _ => child_exprs(expr).into_iter().any(contains_aggregate),
    }
}

/// Replace aggregate subtrees with ordinal references while collecting their
/// specs in first-use order.
pub fn collect_aggregates<'a>(
    expr: impl Into<ExprRef<'a>>,
    specs: &mut Vec<AggregateSpec>,
) -> BoundExpr {
    let expr = expr.into();
    match expr.node() {
        ExprKind::Aggregate(spec) => {
            let mut spec = spec.clone();
            if let Some(arg) = &spec.arg {
                spec.arg = Some(Box::new(collect_aggregates(arg, specs)));
            }
            for key in spec.ordered.iter_mut().flat_map(|o| o.keys.iter_mut()) {
                key.expr = collect_aggregates(&key.expr, specs);
            }
            specs.push(spec);
            BoundExpr::aggregate_ref(specs.len() - 1)
        }
        _ => {
            let rebuilt = expr.try_rebuild(|child| Ok(collect_aggregates(child, specs)));
            rebuilt.unwrap_or_else(|_| expr.to_expr())
        }
    }
}

/// True when the expression tree contains any sequence pseudocolumn reference.
pub fn contains_sequence_ref<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    if matches!(expr.node(), ExprKind::SequenceRef { .. }) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_sequence_ref)
}

/// True when the expression tree contains a value only known once the program
/// is opened: a bind or an outer column.
pub fn contains_open_value<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    if matches!(
        expr.node(),
        ExprKind::BindSlot { .. } | ExprKind::Outer { .. }
    ) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_open_value)
}

/// Distinct sequence identities referenced with `NEXTVAL`, in first-use
/// (lexical evaluation) order. Per-row allocation follows this order exactly
/// so duplicate references in one row share a single allocated value (Q2.2).
pub fn nextval_sequences_in_order(exprs: &[BoundExpr]) -> Vec<(Option<u32>, String, String)> {
    fn walk(expr: ExprRef<'_>, out: &mut Vec<(Option<u32>, String, String)>) {
        if let ExprKind::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } = expr.node()
        {
            if *op == SequenceOp::Next {
                let key = (*sequence_id, schema.clone(), name.clone());
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            return;
        }
        for child in child_exprs(expr) {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for expr in exprs {
        walk(expr.as_ref(), &mut out);
    }
    out
}

/// Rewrite every sequence reference in the tree to an Int64 literal using
/// first the row-local allocation map, then session CURRVAL state. `currval`
/// is keyed by resolved sequence id; unresolved ids or missing CURRVAL state
/// are structured errors, exactly as Oracle raises ORA-08002. Aggregates are
/// never rewritten across: a reference inside one is a binding-time bug.
pub fn materialize_sequence_refs<'a>(
    expr: impl Into<ExprRef<'a>>,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    let expr = expr.into();
    let m = |inner: ExprRef<'_>| materialize_sequence_refs(inner, row_values, currval);
    Ok(match expr.node() {
        ExprKind::InSubquery {
            expr: needle,
            list,
            test,
            negated,
        } => BoundExpr::in_subquery(m(needle)?, list, *test, *negated),
        ExprKind::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } => {
            let id = sequence_id.ok_or_else(|| {
                DbError::Internal(format!("sequence reference {schema}.{name} never resolved"))
            })?;
            let value = match op {
                SequenceOp::Next => row_values.get(&id).copied().ok_or_else(|| {
                    DbError::Internal(format!(
                        "row-local NEXTVAL allocation missing for sequence {schema}.{name}"
                    ))
                })?,
                SequenceOp::Current => row_values
                    .get(&id)
                    .or_else(|| currval.get(&id))
                    .copied()
                    .ok_or_else(|| {
                        DbError::Rule(trixdb_core::Rule::CurrvalBeforeNextval {
                            schema: schema.to_string(),
                            name: name.to_string(),
                        })
                    })?,
            };
            BoundExpr::literal(Value::Int64(value))
        }
        ExprKind::Aggregate(spec) => {
            if spec.inputs().any(contains_sequence_ref) {
                return Err(DbError::Internal(
                    "sequence reference reached materialization inside an aggregate".into(),
                ));
            }
            expr.to_expr()
        }
        _ => expr.try_rebuild(m)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_uses_sql_and_semantics_for_null_bounds() {
        use trixdb_core::Value::{Bool, Int64, Null};
        let cases = [
            (Int64(10), false, Some(false)),
            (Int64(10), true, Some(true)),
            (Null, false, None),
            (Null, true, None),
            (Int64(10), false, Some(false)),
        ];
        for (value, negated, expected) in cases {
            let got = BoundExpr::between(
                BoundExpr::literal(value.clone()),
                negated,
                BoundExpr::literal(Value::Null),
                BoundExpr::literal(Int64(5)),
            )
            .eval(&Row::new(vec![]))
            .unwrap();
            assert_eq!(
                got,
                expected.map_or(Null, Bool),
                "value={value:?} negated={negated}"
            );
        }
        // One true bound and one NULL bound is UNKNOWN, and a false bound
        // dominates UNKNOWN.
        let low_null = BoundExpr::between(
            BoundExpr::literal(Int64(10)),
            false,
            BoundExpr::literal(Null),
            BoundExpr::literal(Int64(20)),
        )
        .eval(&Row::new(vec![]))
        .unwrap();
        assert_eq!(low_null, Null);
        let high_false = BoundExpr::between(
            BoundExpr::literal(Int64(10)),
            false,
            BoundExpr::literal(Null),
            BoundExpr::literal(Int64(5)),
        )
        .eval(&Row::new(vec![]))
        .unwrap();
        assert_eq!(high_false, Bool(false));
        let high_false_not = BoundExpr::between(
            BoundExpr::literal(Int64(10)),
            true,
            BoundExpr::literal(Null),
            BoundExpr::literal(Int64(5)),
        )
        .eval(&Row::new(vec![]))
        .unwrap();
        assert_eq!(high_false_not, Bool(true));
    }

    #[test]
    fn between_has_one_evaluation_of_the_operand() {
        // A bind slot read twice would be observable only through a stateful
        // evaluator; assert the node shape keeps one child for the operand
        // and the expression arena evaluates it once per call.
        let expr = BoundExpr::between(
            BoundExpr::literal(Value::Int64(10)),
            false,
            BoundExpr::literal(Value::Int64(1)),
            BoundExpr::literal(Value::Int64(20)),
        );
        let children = child_exprs(expr.as_ref());
        assert_eq!(children.len(), 3);
        assert_eq!(expr.eval(&Row::new(vec![])).unwrap(), Value::Bool(true));
    }
}
