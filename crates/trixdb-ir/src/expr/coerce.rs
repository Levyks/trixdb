//! SQL value comparison, numeric/string literal parsing, and type inference helpers.

use trixdb_core::{DataType, DbError, Decimal, Domain, Value};

use trixdb_core::datetime::{parse_timestamp, parse_timestamp_tz};

use super::{ExprKind, ExprList, ExprRef};

/// The domain a column operand is ordered in. ENUM compares by its text, so it
/// resolves none (and building its domain would copy the member list per row).
pub(super) fn column_domain(expr: ExprRef<'_>) -> Option<Domain> {
    match expr.node() {
        ExprKind::Column { data_type, .. }
            if !matches!(data_type, DataType::Enum { .. } | DataType::Set { .. }) =>
        {
            Domain::from_data_type(data_type).ok()
        }
        // MySQL text compares by the collation its expression settled on.
        ExprKind::Scalar {
            func: super::ScalarFunc::MySql(call),
            ..
        } if call.ty.class == crate::mysql::Class::Str && !call.ty.is_binary_text() => {
            Domain::from_data_type(&call.ty.data_type()).ok()
        }
        _ => None,
    }
}

/// Three-valued comparison of the values of one operand with others.
pub(super) struct Comparer<'a> {
    /// The domain of a column operand, which orders values that belong to it.
    domain: Option<Domain>,
    left: ExprRef<'a>,
}

impl<'a> Comparer<'a> {
    pub(super) fn of(left: ExprRef<'a>) -> Self {
        Self {
            domain: column_domain(left),
            left,
        }
    }

    /// For `left` against `right` alone, where either may be the column.
    pub(super) fn between(left: ExprRef<'a>, right: ExprRef<'a>) -> Self {
        Self {
            domain: column_domain(left).or_else(|| column_domain(right)),
            left,
        }
    }

    /// The text domain used by compare, when both values are text.
    pub(super) fn text_collation(&self) -> Option<trixdb_core::CollationId> {
        match self.domain.as_ref()? {
            Domain::Text { collation, .. } => Some(*collation),
            _ => None,
        }
    }

    /// Order the value `a` of the operand and the value `b` of `right`. Values
    /// of unlike types are converted by the rules of the statement's language.
    pub(super) fn compare(
        &self,
        a: &Value,
        right: ExprRef<'_>,
        b: &Value,
    ) -> Result<Option<std::cmp::Ordering>, DbError> {
        if let (Value::Int64(a), Value::Int64(b)) = (a, b) {
            return Ok(Some(a.cmp(b)));
        }
        if let Some(domain) = &self.domain
            && domain.orders(a, b)
        {
            return domain.compare_sql(a, b);
        }
        match self.left.env().or_else(|| right.env()) {
            Some(env) => crate::mysql::compare(
                crate::mysql::CompareMode::Dynamic,
                (a, &crate::mysql::Ty::of(self.left)),
                (b, &crate::mysql::Ty::of(right)),
                env,
            ),
            None => compare_sql_values(a, b),
        }
    }
}

pub fn compare_sql_values(
    left: &Value,
    right: &Value,
) -> Result<Option<std::cmp::Ordering>, DbError> {
    if let Some(ordering) = left.cmp_sql(right) {
        return Ok(Some(ordering));
    }
    if left.is_null() || right.is_null() {
        return Ok(None);
    }

    if matches!(left, Value::Uuid(_)) {
        return Ok(left.cmp_sql(&crate::value::coerce_value(right.clone(), &DataType::Uuid)?));
    }
    if matches!(right, Value::Uuid(_)) {
        return Ok(crate::value::coerce_value(left.clone(), &DataType::Uuid)?.cmp_sql(right));
    }

    let numeric_kind = |value: &Value| {
        matches!(
            value,
            Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
        )
    };
    if numeric_kind(left)
        && matches!(right, Value::Varchar(_))
        && let Some(converted) = parse_numeric_like(right, left)
    {
        return Ok(left.cmp_sql(&converted));
    }
    if numeric_kind(right)
        && matches!(left, Value::Varchar(_))
        && let Some(converted) = parse_numeric_like(left, right)
    {
        return Ok(converted.cmp_sql(right));
    }
    if matches!(left, Value::Timestamp(_))
        && matches!(right, Value::Varchar(_))
        && let Ok(ts) = parse_timestamp(match right {
            Value::Varchar(s) => s,
            _ => unreachable!(),
        })
    {
        return Ok(left.cmp_sql(&Value::Timestamp(ts)));
    }
    if matches!(right, Value::Timestamp(_))
        && matches!(left, Value::Varchar(_))
        && let Ok(ts) = parse_timestamp(match left {
            Value::Varchar(s) => s,
            _ => unreachable!(),
        })
    {
        return Ok(Value::Timestamp(ts).cmp_sql(right));
    }
    let zoned = |text: &str| {
        parse_timestamp_tz(text).map(|(utc_micros, offset_minutes)| Value::TimestampTz {
            utc_micros,
            offset_minutes,
        })
    };
    if let (Value::TimestampTz { .. }, Value::Varchar(s)) = (left, right) {
        return Ok(left.cmp_sql(&zoned(s)?));
    }
    if let (Value::Varchar(s), Value::TimestampTz { .. }) = (left, right) {
        return Ok(zoned(s)?.cmp_sql(right));
    }
    Err(DbError::TypeMismatch(format!(
        "cannot compare {left:?} with {right:?}"
    )))
}

fn parse_numeric_like(value: &Value, model: &Value) -> Option<Value> {
    let Value::Varchar(text) = value else {
        return None;
    };
    match model {
        Value::Int64(_) => text.trim().parse::<i64>().ok().map(Value::Int64),
        Value::Decimal(_) => text.trim().parse::<Decimal>().ok().map(Value::Decimal),
        Value::Float64(_) => text.trim().parse::<f64>().ok().map(Value::Float64),
        _ => None,
    }
}

pub(super) fn trunc_digit_count(second: &Option<Value>) -> Result<i64, DbError> {
    let raw = match second {
        None => 0,
        Some(Value::Int64(v)) => *v,
        Some(Value::Decimal(v)) => {
            // Fractional counts truncate toward zero before use, and counts
            // beyond the clamp range saturate rather than narrow.
            let truncated = v.trunc();
            if truncated > Decimal::from(64i64) {
                return Ok(64);
            }
            if truncated < Decimal::from(-64i64) {
                return Ok(-64);
            }
            truncated.to_i64().ok_or_else(|| {
                DbError::TypeMismatch("TRUNC digit count is outside the integer domain".into())
            })?
        }
        Some(Value::Float64(v)) if v.is_finite() => {
            if *v > 64.0 {
                return Ok(64);
            }
            if *v < -64.0 {
                return Ok(-64);
            }
            v.trunc() as i64
        }
        Some(other) => {
            return Err(DbError::TypeMismatch(format!(
                "TRUNC numeric digit count must be numeric, got {other:?}"
            )));
        }
    };
    Ok(raw.clamp(-64, 64))
}

pub fn value_to_i64(value: &Value, fn_name: &str) -> Result<i64, DbError> {
    match value {
        Value::Int64(v) => Ok(*v),
        Value::Decimal(v) => v.trunc().to_i64().ok_or_else(|| {
            DbError::TypeMismatch(format!("{fn_name} numeric argument is outside i64 range"))
        }),
        Value::Float64(v)
            if v.is_finite()
                && (-9223372036854775808.0..9223372036854775808.0).contains(&v.trunc()) =>
        {
            Ok(v.trunc() as i64)
        }
        other => Err(DbError::TypeMismatch(format!(
            "{fn_name} numeric argument must be numeric, got {other:?}"
        ))),
    }
}

pub fn value_to_f64(value: &Value, fn_name: &str) -> Result<f64, DbError> {
    let out = match value {
        Value::Int64(v) => *v as f64,
        Value::Decimal(v) => v.to_f64(),
        Value::Float64(v) => *v,
        other => {
            return Err(DbError::TypeMismatch(format!(
                "{fn_name} argument must be numeric, got {other:?}"
            )));
        }
    };
    if !out.is_finite() {
        return Err(DbError::TypeMismatch(format!(
            "{fn_name} requires finite numeric input"
        )));
    }
    Ok(out)
}

pub(super) fn value_to_timestamp_micros(value: &Value, fn_name: &str) -> Result<i64, DbError> {
    match value {
        Value::Timestamp(micros) => Ok(*micros),
        // Oracle reads datetime fields of a zone-aware value in UTC.
        Value::TimestampTz { utc_micros, .. } => Ok(*utc_micros),
        Value::Varchar(text) => parse_timestamp(text),
        other => Err(DbError::TypeMismatch(format!(
            "{fn_name} requires a datetime input, got {other:?}"
        ))),
    }
}

pub(super) fn widened_numeric_type(types: impl Iterator<Item = DataType>) -> DataType {
    let mut has_decimal = false;
    for ty in types {
        match ty {
            DataType::Float64 | DataType::Float32 => return DataType::Float64,
            DataType::Decimal { .. } | DataType::BinaryDecimal { .. } => has_decimal = true,
            _ => {}
        }
    }
    if has_decimal {
        DataType::Decimal {
            precision: None,
            scale: None,
        }
    } else {
        DataType::Int64
    }
}

pub(super) fn common_extremum_type(args: ExprList<'_>) -> DataType {
    let mut non_null_types = Vec::new();
    for arg in args {
        if !matches!(arg.node(), ExprKind::Literal(Value::Null)) {
            non_null_types.push(arg.data_type());
        }
    }
    if non_null_types.is_empty() {
        return DataType::Varchar { max_len: None };
    }
    let all_numeric = non_null_types
        .iter()
        .all(|ty| *ty == DataType::Int64 || ty.is_decimal() || ty.is_float());
    if all_numeric {
        widened_numeric_type(non_null_types.into_iter())
    } else {
        non_null_types.into_iter().next().unwrap()
    }
}
