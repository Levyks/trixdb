//! Bound expression evaluation, type inference, and tree-rewriting utilities.

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

use trixdb_ir::{BinaryOp, UnaryOp};
use trixdb_core::{DataType, DbError, Domain, Row, Value};

use crate::values::{NumericOp, coerce_value, negate_numeric, numeric_binary, value_to_display_string};

use super::coerce::{compare_sql_values, compare_sql_values_in_domain};

fn bound_domain(expr: &BoundExpr) -> Option<Domain> {
    match expr {
        BoundExpr::Column {
            data_type,
            declared,
            ..
        } => Domain::from_data_type_and_declared(data_type, declared).ok(),
        BoundExpr::Cast { data_type, .. } => Domain::from_data_type(data_type).ok(),
        _ => None,
    }
}

fn compare_with_domain(
    domain: Option<&Domain>,
    left: &Value,
    right: &Value,
) -> Result<Option<std::cmp::Ordering>, DbError> {
    match domain {
        Some(domain) => compare_sql_values_in_domain(domain, left, right),
        None => compare_sql_values(left, right),
    }
}
use super::functions::{eval_scalar, scalar_data_type};
use super::{AggregateFunc, AggregateSpec, BoundExpr, SequenceOp};


struct StatementEvalFrame {
    binds: Arc<[Value]>,
    slots: Arc<trixdb_ir::RuntimeSlotFrame>,
}

thread_local! {
    static STATEMENT_EVAL: RefCell<Vec<Arc<StatementEvalFrame>>> = const { RefCell::new(Vec::new()) };
}

/// Pins binds and runtime slots for every [`BoundExpr::eval`] on this thread.
/// Nested statements push another frame and restore the parent on drop.
pub struct StatementEvalGuard;

impl StatementEvalGuard {
    pub fn install(binds: &[Value], slots: &trixdb_ir::RuntimeSlotFrame) -> Self {
        STATEMENT_EVAL.with(|stack| {
            stack.borrow_mut().push(Arc::new(StatementEvalFrame {
                binds: Arc::from(binds),
                slots: Arc::new(slots.clone()),
            }));
        });
        Self
    }
}

impl Drop for StatementEvalGuard {
    fn drop(&mut self) {
        STATEMENT_EVAL.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

impl BoundExpr {
    /// Evaluate for a consumer that only reads the value using the unified D10
    /// [`trixdb_ir::EvalCtx`] (aggregate values, bind frame, runtime slots,
    /// subquery runner). Column references and literals borrow without allocating.
    pub fn eval_ref_ctx<'a>(
        &'a self,
        row: &'a Row,
        ctx: &trixdb_ir::EvalCtx<'a>,
    ) -> Result<Cow<'a, Value>, DbError> {
        match self {
            Self::Literal(value) => Ok(Cow::Borrowed(value)),
            Self::BindSlot { index, .. } => ctx.bind(*index).map(Cow::Borrowed),
            Self::Column { index, .. } => {
                row.values.get(*index).map(Cow::Borrowed).ok_or_else(|| {
                    DbError::Internal(format!("row column index {index} out of bounds"))
                })
            }
            _ => self.eval_ctx(row, ctx).map(Cow::Owned),
        }
    }

    /// Evaluate for a consumer that only reads the value: column references
    /// and literals are borrowed, so comparing text allocates nothing.
    pub fn eval_ref<'a>(
        &'a self,
        row: &'a Row,
        aggregate_values: Option<&[Value]>,
    ) -> Result<Cow<'a, Value>, DbError> {
        match self {
            Self::Literal(value) => Ok(Cow::Borrowed(value)),
            Self::Column { index, .. } => {
                row.values.get(*index).map(Cow::Borrowed).ok_or_else(|| {
                    DbError::Internal(format!("row column index {index} out of bounds"))
                })
            }
            _ => self.eval(row, aggregate_values).map(Cow::Owned),
        }
    }

    /// Evaluate with aggregate inputs only. Binds and runtime slots come from
    /// the active [`StatementEvalGuard`] when one is installed on this thread.
    pub fn eval(&self, row: &Row, aggregate_values: Option<&[Value]>) -> Result<Value, DbError> {
        let frame = STATEMENT_EVAL.with(|stack| stack.borrow().last().cloned());
        match &frame {
            Some(frame) => {
                let ctx = trixdb_ir::EvalCtx {
                    aggregate_values,
                    binds: Some(frame.binds.as_ref()),
                    slots: Some(frame.slots.as_ref()),
                    subquery_runner: None,
                };
                self.eval_ctx(row, &ctx)
            }
            None => self.eval_ctx(row, &trixdb_ir::EvalCtx::from_aggregates(aggregate_values)),
        }
    }

    /// Nested evaluation keeps binds, runtime slots, aggregates, and the subquery runner.
    pub fn eval_ctx(&self, row: &Row, ctx: &trixdb_ir::EvalCtx<'_>) -> Result<Value, DbError> {
        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::BindSlot { index, .. } => ctx.bind(*index).cloned(),
            Self::RuntimeSlot { slot, .. } => ctx.slot(slot),
            Self::SequenceRef { schema, name, .. } => Err(DbError::Internal(format!(
                "sequence reference {schema}.{name} reached scalar evaluation unresolved"
            ))),
            Self::ScalarSubquery { slot, .. } => ctx.eval_subquery(*slot, row),
            Self::ScalarSubqueryEval {
                slot, evaluator, ..
            } => evaluator.eval_slot(*slot, row),
            Self::Column { index, .. } => row.values.get(*index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            }),
            Self::Unary { op, expr } => {
                let value = expr.eval_ctx(row, ctx)?;
                eval_unary(*op, &value)
            }
            Self::Binary { left, op, right } => {
                let a = left.eval_ref_ctx(row, ctx)?;
                let b = right.eval_ref_ctx(row, ctx)?;
                let domain = bound_domain(left).or_else(|| bound_domain(right));
                eval_binary(&a, op, &b, domain.as_ref())
            }
            Self::IsNull { expr, negated } => {
                let is_null = expr.eval_ref_ctx(row, ctx)?.is_null();
                Ok(Value::Bool(if *negated { !is_null } else { is_null }))
            }
            Self::IsBool {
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
            Self::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let value = expr.eval_ref_ctx(row, ctx)?;
                let low = low.eval_ref_ctx(row, ctx)?;
                let high = high.eval_ref_ctx(row, ctx)?;
                let domain = bound_domain(expr);
                let lower = compare_with_domain(domain.as_ref(), &value, &low)?;
                let upper = compare_with_domain(domain.as_ref(), &value, &high)?;
                let result = match (lower, upper) {
                    (Some(lo), Some(hi)) => {
                        Some(lo != std::cmp::Ordering::Less && hi != std::cmp::Ordering::Greater)
                    }
                    _ => None,
                };
                Ok(match result {
                    Some(v) => Value::Bool(if *negated { !v } else { v }),
                    None => Value::Null,
                })
            }
            Self::InList {
                expr,
                list,
                negated,
            } => {
                let needle = expr.eval_ref_ctx(row, ctx)?;
                let domain = bound_domain(expr);
                let mut saw_null = needle.is_null();
                let mut found = false;
                for item in list {
                    let candidate = item.eval_ref_ctx(row, ctx)?;
                    match compare_with_domain(domain.as_ref(), &needle, &candidate)? {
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
            Self::InSubquery {
                expr,
                list,
                negated,
            } => {
                let Self::ScalarSubqueryEval {
                    slot, evaluator, ..
                } = list.as_ref()
                else {
                    return Err(DbError::Internal("IN subquery was not planned".into()));
                };
                let candidates = evaluator.eval_list(*slot, row)?;
                if candidates.is_empty() {
                    return Ok(Value::Bool(*negated));
                }
                let needle = expr.eval_ctx(row, ctx)?;
                let domain = bound_domain(expr);
                let mut saw_null = needle.is_null();
                for candidate in candidates.iter() {
                    match compare_with_domain(domain.as_ref(), &needle, candidate)? {
                        Some(std::cmp::Ordering::Equal) => return Ok(Value::Bool(!*negated)),
                        None => saw_null = true,
                        _ => {}
                    }
                }
                Ok(if saw_null {
                    Value::Null
                } else {
                    Value::Bool(*negated)
                })
            }
            Self::Like {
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
            Self::Scalar { func, args } => eval_scalar(*func, args, row, ctx),
            Self::Cast { expr, data_type } => {
                coerce_value(expr.eval_ctx(row, ctx)?, data_type)
            }
            Self::Case {
                operand,
                conditions,
                else_result,
            } => {
                let operand_value = operand
                    .as_ref()
                    .map(|expr| expr.eval_ctx(row, ctx))
                    .transpose()?;
                let domain = operand.as_ref().and_then(|expr| bound_domain(expr));
                for (condition, result) in conditions {
                    let matched = if let Some(operand_value) = &operand_value {
                        let condition = condition.eval_ctx(row, ctx)?;
                        compare_with_domain(domain.as_ref(), operand_value, &condition)?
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
            Self::Aggregate(_) => Err(DbError::Internal(
                "aggregate evaluated outside aggregate executor".into(),
            )),
            Self::AggregateRef(index) => ctx.aggregate_values
                .and_then(|values| values.get(*index))
                .cloned()
                .ok_or_else(|| DbError::Internal("aggregate reference out of bounds".into())),
        }
    }

    pub fn data_type(&self) -> DataType {
        match self {
            Self::SequenceRef { .. } => DataType::Int64,
            Self::Literal(value) => match value {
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
                Value::Bytes(_) => DataType::Bytes,
            },
            Self::Column { data_type, .. }
            | Self::BindSlot { data_type, .. }
            | Self::RuntimeSlot { data_type, .. } => data_type.clone(),
            Self::ScalarSubqueryEval { data_type, .. } => data_type.clone(),
            Self::Unary { op, expr } => match op {
                UnaryOp::Not => DataType::Bool,
                _ => expr.data_type(),
            },
            Self::Binary { left, op, right } => match op {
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
                    } else if matches!(left.data_type(), DataType::Float64)
                        || matches!(right.data_type(), DataType::Float64)
                    {
                        DataType::Float64
                    } else if matches!(left.data_type(), DataType::Decimal { .. })
                        || matches!(right.data_type(), DataType::Decimal { .. })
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
            Self::IsNull { .. }
            | Self::IsBool { .. }
            | Self::Between { .. }
            | Self::InList { .. }
            | Self::InSubquery { .. }
            | Self::Like { .. } => DataType::Bool,
            Self::Scalar { func, args } => scalar_data_type(*func, args),
            Self::ScalarSubquery { data_type, .. } => data_type.clone(),
            Self::Cast { data_type, .. } => data_type.clone(),
            Self::Case {
                conditions,
                else_result,
                ..
            } => conditions
                .iter()
                .map(|(_, result)| result)
                .chain(else_result.as_deref())
                .find(|expr| !matches!(expr, Self::Literal(Value::Null)))
                .map(Self::data_type)
                .unwrap_or(DataType::Varchar { max_len: None }),
            Self::Aggregate(spec) => match spec.func {
                AggregateFunc::Count => DataType::Int64,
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
            Self::AggregateRef(_) => DataType::Varchar { max_len: None },
        }
    }
}

fn eval_unary(op: UnaryOp, value: &Value) -> Result<Value, DbError> {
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

pub(super) fn eval_binary(
    left: &Value,
    op: &BinaryOp,
    right: &Value,
    domain: Option<&Domain>,
) -> Result<Value, DbError> {
    use std::cmp::Ordering;
    match op {
        BinaryOp::Eq => Ok(match compare_with_domain(domain, left, right)? {
            Some(Ordering::Equal) => Value::Bool(true),
            Some(_) => Value::Bool(false),
            None => Value::Null,
        }),
        BinaryOp::NotEq => Ok(match compare_with_domain(domain, left, right)? {
            Some(Ordering::Equal) => Value::Bool(false),
            Some(_) => Value::Bool(true),
            None => Value::Null,
        }),
        BinaryOp::Gt | BinaryOp::GtEq | BinaryOp::Lt | BinaryOp::LtEq => {
            let Some(ordering) = compare_with_domain(domain, left, right)? else {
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
    crate::planner::map_bound_children_pub(expr, |child| shift_bound_columns(child, shift))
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
    evaluator: &std::sync::Arc<crate::executor::ScalarSubqueryEvaluator>,
) -> Result<BoundExpr, DbError> {
    if let BoundExpr::ScalarSubquery { slot, data_type } = expr {
        return Ok(BoundExpr::ScalarSubqueryEval {
            slot: *slot,
            data_type: slot_types
                .get(*slot)
                .cloned()
                .unwrap_or_else(|| data_type.clone()),
            evaluator: std::sync::Arc::clone(evaluator),
        });
    }
    crate::planner::map_bound_children_pub(expr.clone(), |child| {
        rewrite_scalar_subqueries_lazy(&child, slot_types, evaluator)
    })
}

/// Return direct child expressions in deterministic evaluation order. This is
/// a binder/planner utility; it deliberately includes aggregate arguments so
/// callers can decide whether to cross aggregate boundaries themselves.
pub fn child_exprs(expr: &BoundExpr) -> Vec<&BoundExpr> {
    match expr {
        BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::ScalarSubqueryEval { .. } => vec![],
        BoundExpr::Unary { expr, .. }
        | BoundExpr::IsNull { expr, .. }
        | BoundExpr::IsBool { expr, .. }
        | BoundExpr::Cast { expr, .. } => vec![expr],
        BoundExpr::Binary { left, right, .. } => vec![left, right],
        BoundExpr::Between {
            expr, low, high, ..
        } => vec![expr, low, high],
        BoundExpr::InList { expr, list, .. } => {
            let mut out = Vec::with_capacity(list.len() + 1);
            out.push(expr.as_ref());
            out.extend(list.iter());
            out
        }
        BoundExpr::Like { expr, pattern, .. } => vec![expr, pattern],
        BoundExpr::InSubquery { expr, list, .. } => vec![expr, list],
        BoundExpr::Scalar { args, .. } => args.iter().collect(),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            let mut out = Vec::new();
            if let Some(operand) = operand {
                out.push(operand.as_ref());
            }
            for (condition, result) in conditions {
                out.push(condition);
                out.push(result);
            }
            if let Some(else_result) = else_result {
                out.push(else_result.as_ref());
            }
            out
        }
        BoundExpr::Aggregate(spec) => spec.inputs().collect(),
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::AggregateRef(_) => Vec::new(),
    }
}

pub fn contains_aggregate(expr: &BoundExpr) -> bool {
    match expr {
        BoundExpr::Aggregate(_) => true,
        BoundExpr::Unary { expr, .. }
        | BoundExpr::IsNull { expr, .. }
        | BoundExpr::IsBool { expr, .. }
        | BoundExpr::Cast { expr, .. } => contains_aggregate(expr),
        BoundExpr::Binary { left, right, .. } => {
            contains_aggregate(left) || contains_aggregate(right)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => contains_aggregate(expr) || contains_aggregate(low) || contains_aggregate(high),
        BoundExpr::InList { expr, list, .. } => {
            contains_aggregate(expr) || list.iter().any(contains_aggregate)
        }
        BoundExpr::Like { expr, pattern, .. } => {
            contains_aggregate(expr) || contains_aggregate(pattern)
        }
        BoundExpr::InSubquery { expr, .. } => contains_aggregate(expr),
        BoundExpr::Scalar { args, .. } => args.iter().any(contains_aggregate),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            operand
                .as_ref()
                .is_some_and(|expr| contains_aggregate(expr))
                || conditions.iter().any(|(condition, result)| {
                    contains_aggregate(condition) || contains_aggregate(result)
                })
                || else_result
                    .as_ref()
                    .is_some_and(|expr| contains_aggregate(expr))
        }
        _ => false,
    }
}

/// Replace aggregate subtrees with ordinal references while collecting their
/// specs in first-use order.
pub fn collect_aggregates(expr: &BoundExpr, specs: &mut Vec<AggregateSpec>) -> BoundExpr {
    match expr {
        BoundExpr::Aggregate(spec) => {
            let mut spec = spec.clone();
            if let Some(arg) = &spec.arg {
                spec.arg = Some(Box::new(collect_aggregates(arg, specs)));
            }
            for key in spec.ordered.iter_mut().flat_map(|o| o.keys.iter_mut()) {
                key.expr = collect_aggregates(&key.expr, specs);
            }
            specs.push(spec);
            BoundExpr::AggregateRef(specs.len() - 1)
        }
        BoundExpr::Unary { op, expr } => BoundExpr::Unary {
            op: *op,
            expr: Box::new(collect_aggregates(expr, specs)),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(collect_aggregates(left, specs)),
            op: op.clone(),
            right: Box::new(collect_aggregates(right, specs)),
        },
        BoundExpr::IsNull { expr, negated } => BoundExpr::IsNull {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
        },
        BoundExpr::IsBool {
            expr,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: Box::new(collect_aggregates(expr, specs)),
            value: *value,
            negated: *negated,
        },
        BoundExpr::Between {
            expr,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
            low: Box::new(collect_aggregates(low, specs)),
            high: Box::new(collect_aggregates(high, specs)),
        },
        BoundExpr::InList {
            expr,
            list,
            negated,
        } => BoundExpr::InList {
            expr: Box::new(collect_aggregates(expr, specs)),
            list: list
                .iter()
                .map(|item| collect_aggregates(item, specs))
                .collect(),
            negated: *negated,
        },
        BoundExpr::Like {
            expr,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: Box::new(collect_aggregates(expr, specs)),
            negated: *negated,
            pattern: Box::new(collect_aggregates(pattern, specs)),
            case_insensitive: *case_insensitive,
            escape_char: *escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func: *func,
            args: args
                .iter()
                .map(|arg| collect_aggregates(arg, specs))
                .collect(),
        },
        BoundExpr::Cast { expr, data_type } => BoundExpr::Cast {
            expr: Box::new(collect_aggregates(expr, specs)),
            data_type: data_type.clone(),
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand
                .as_ref()
                .map(|expr| Box::new(collect_aggregates(expr, specs))),
            conditions: conditions
                .iter()
                .map(|(condition, result)| {
                    (
                        collect_aggregates(condition, specs),
                        collect_aggregates(result, specs),
                    )
                })
                .collect(),
            else_result: else_result
                .as_ref()
                .map(|expr| Box::new(collect_aggregates(expr, specs))),
        },
        other => other.clone(),
    }
}

/// True when the expression tree contains any sequence pseudocolumn reference.
pub fn contains_sequence_ref(expr: &BoundExpr) -> bool {
    if matches!(expr, BoundExpr::SequenceRef { .. }) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_sequence_ref)
}

/// True when the expression tree contains any deferred `BindSlot` reference.
pub fn contains_bind_slot(expr: &BoundExpr) -> bool {
    if matches!(expr, BoundExpr::BindSlot { .. }) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_bind_slot)
}

/// Distinct sequence identities referenced with `NEXTVAL`, in first-use
/// (lexical evaluation) order. Per-row allocation follows this order exactly
/// so duplicate references in one row share a single allocated value (Q2.2).
pub fn nextval_sequences_in_order(exprs: &[BoundExpr]) -> Vec<(Option<u32>, String, String)> {
    fn walk(expr: &BoundExpr, out: &mut Vec<(Option<u32>, String, String)>) {
        if let BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } = expr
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
        walk(expr, &mut out);
    }
    out
}

/// Rewrite every sequence reference in the tree to an Int64 literal using
/// first the row-local allocation map, then session CURRVAL state. `currval`
/// is keyed by resolved sequence id; unresolved ids or missing CURRVAL state
/// are structured errors, exactly as Oracle raises ORA-08002. Aggregates are
/// never rewritten across: a reference inside one is a binding-time bug.
pub fn materialize_sequence_refs(
    expr: &BoundExpr,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    let m = |inner: &BoundExpr| materialize_sequence_refs(inner, row_values, currval);
    let b = |inner: &BoundExpr| -> Result<Box<BoundExpr>, DbError> { Ok(Box::new(m(inner)?)) };
    Ok(match expr {
        BoundExpr::ScalarSubquery { .. } => expr.clone(),
        BoundExpr::ScalarSubqueryEval { .. } => expr.clone(),
        BoundExpr::InSubquery {
            expr: needle,
            list,
            negated,
        } => BoundExpr::InSubquery {
            expr: b(needle)?,
            list: list.clone(),
            negated: *negated,
        },
        BoundExpr::SequenceRef {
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
                        DbError::Rule(trixdb_core::Rule::CurrvalBeforeNextval { schema: schema.to_string(), name: name.to_string() })
                    })?,
            };
            BoundExpr::Literal(Value::Int64(value))
        }
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::AggregateRef(_) => {
            expr.clone()
        }
        BoundExpr::Unary { op, expr: inner } => BoundExpr::Unary {
            op: *op,
            expr: b(inner)?,
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: b(left)?,
            op: op.clone(),
            right: b(right)?,
        },
        BoundExpr::IsNull {
            expr: inner,
            negated,
        } => BoundExpr::IsNull {
            expr: b(inner)?,
            negated: *negated,
        },
        BoundExpr::IsBool {
            expr: inner,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: b(inner)?,
            value: *value,
            negated: *negated,
        },
        BoundExpr::Between {
            expr: inner,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: b(inner)?,
            negated: *negated,
            low: b(low)?,
            high: b(high)?,
        },
        BoundExpr::InList {
            expr: inner,
            list,
            negated,
        } => BoundExpr::InList {
            expr: b(inner)?,
            list: list.iter().map(&m).collect::<Result<Vec<_>, _>>()?,
            negated: *negated,
        },
        BoundExpr::Like {
            expr: inner,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: b(inner)?,
            negated: *negated,
            pattern: b(pattern)?,
            case_insensitive: *case_insensitive,
            escape_char: *escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func: *func,
            args: args.iter().map(&m).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast {
            expr: inner,
            data_type,
        } => BoundExpr::Cast {
            expr: b(inner)?,
            data_type: data_type.clone(),
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.as_deref().map(m).transpose()?.map(Box::new),
            conditions: conditions
                .iter()
                .map(|(condition, result)| Ok((m(condition)?, m(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.as_deref().map(m).transpose()?.map(Box::new),
        },
        BoundExpr::Aggregate(spec) => {
            if spec.inputs().any(contains_sequence_ref) {
                return Err(DbError::Internal(
                    "sequence reference reached materialization inside an aggregate".into(),
                ));
            }
            BoundExpr::Aggregate(spec.clone())
        }
    })
}

impl trixdb_executor::volcano::VolcanoExpr for BoundExpr {
    fn eval_row(
        &self,
        row: &Row,
        aggregates: Option<&[Value]>,
    ) -> Result<Value, DbError> {
        self.eval(row, aggregates)
    }

    fn eval_borrow<'a>(
        &'a self,
        row: &'a Row,
        aggregates: Option<&[Value]>,
    ) -> Result<std::borrow::Cow<'a, Value>, DbError> {
        self.eval_ref(row, aggregates)
    }

    fn convert_probe(value: &Value, data_type: &DataType) -> Option<Value> {
        crate::rowstore::convert_probe_value(value, data_type)
    }

    fn expr_type(&self) -> DataType {
        BoundExpr::data_type(self)
    }

    fn column_index(&self) -> Option<usize> {
        match self {
            BoundExpr::Column { index, .. } => Some(*index),
            _ => None,
        }
    }

    fn literal_value(&self) -> Option<&Value> {
        match self {
            BoundExpr::Literal(value) => Some(value),
            _ => None,
        }
    }

    fn is_aggregate_ref(&self) -> bool {
        matches!(self, BoundExpr::AggregateRef(_))
    }

    fn collect_columns(&self, out: &mut Vec<usize>) {
        super::collect_expr_columns(self, out);
    }

    fn null_test(&self) -> Option<(&Self, bool)> {
        match self {
            BoundExpr::IsNull { expr, negated } => Some((expr.as_ref(), *negated)),
            _ => None,
        }
    }

    fn logical_and(&self) -> Option<(&Self, &Self)> {
        match self {
            BoundExpr::Binary {
                left,
                op: BinaryOp::And,
                right,
            } => Some((left.as_ref(), right.as_ref())),
            _ => None,
        }
    }

    fn logical_or(&self) -> Option<(&Self, &Self)> {
        match self {
            BoundExpr::Binary {
                left,
                op: BinaryOp::Or,
                right,
            } => Some((left.as_ref(), right.as_ref())),
            _ => None,
        }
    }

    fn comparison(&self) -> Option<(&Self, trixdb_ir::CompareOp, &Self)> {
        match self {
            BoundExpr::Binary { left, op, right } if op.is_comparison() => {
                Some((left.as_ref(), op.comparison().expect("comparison"), right.as_ref()))
            }
            _ => None,
        }
    }

    fn compare_sql(
        left: &Value,
        right: &Value,
    ) -> Result<Option<std::cmp::Ordering>, DbError> {
        compare_sql_values(left, right)
    }

    fn value_to_i64(value: &Value, fn_name: &str) -> Result<i64, DbError> {
        super::value_to_i64(value, fn_name)
    }

    fn value_to_f64(value: &Value, fn_name: &str) -> Result<f64, DbError> {
        super::value_to_f64(value, fn_name)
    }

    fn display(value: &Value) -> String {
        value_to_display_string(value)
    }

    fn num_add(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Add)
    }

    fn num_sub(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Sub)
    }

    fn num_mul(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Mul)
    }

    fn num_div(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Div)
    }
}
