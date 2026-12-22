//! SQL value conversion and arithmetic: the one set of domain rules shared by
//! assignment coercion, casts and expression evaluation.

use trixdb_core::datetime::{
    parse_interval_ds, parse_interval_ym, parse_time, parse_timestamp, parse_timestamp_tz,
    round_to_precision,
};
use trixdb_core::{DataType, DbError, Decimal, LengthUnit, RangeDomain, RoundingStrategy, Value};

/// An integer in `0..2^bits`; fractions round as MySQL rounds them.
fn coerce_unsigned(value: Value, bits: u8, target: &DataType) -> Result<Value, DbError> {
    // Check the width through the domain constructor: an invalid width must
    // fail instead of underflowing a shift.
    let domain = trixdb_core::Domain::unsigned(bits)?;
    let integer = DataType::Decimal {
        precision: None,
        scale: Some(0),
    };
    let rounded = coerce_value(value, &integer)?;
    let number = match &rounded {
        Value::Int64(v) => Decimal::from(*v),
        Value::Decimal(v) => *v,
        _ => return type_err(&rounded, target),
    };
    let max = trixdb_core::Domain::unsigned_max(bits)
        .ok_or_else(|| DbError::TypeMismatch(format!("invalid unsigned width {bits}")))?;
    let max = Decimal::from(max as u64);
    if number.is_sign_negative() || !number.is_integer() || number > max {
        return Err(DbError::OutOfRange {
            domain: RangeDomain::Unsigned,
            column: None,
        });
    }
    // Validate once against the stored domain without re-rounding.
    domain.enforce(
        "",
        number.to_i64().map_or(Value::Decimal(number), Value::Int64),
    )
}

fn coerce_uuid(value: Value, target: &DataType) -> Result<Value, DbError> {
    match &value {
        Value::Uuid(_) => Ok(value),
        Value::Varchar(s) => trixdb_core::Uuid::try_parse(s)
            .map(|id| Value::Uuid(id.into_bytes()))
            .or_else(|_| type_err(&value, target)),
        Value::Bytes(bytes) => bytes
            .as_slice()
            .try_into()
            .map(Value::Uuid)
            .or_else(|_| type_err(&value, target)),
        _ => type_err(&value, target),
    }
}

/// The session-local reading a zone-less value written to a `WITH LOCAL TIME
/// ZONE` column stands for, `offset_minutes` east of UTC.
pub fn number_value(decimal: Decimal) -> Value {
    match decimal.to_i64() {
        Some(small) if decimal.is_integer() => Value::Int64(small),
        _ => Value::Decimal(decimal),
    }
}

pub fn coerce_value(value: Value, target: &DataType) -> Result<Value, DbError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let out = match target {
        DataType::Int64 => match value {
            Value::Int64(v) => Value::Int64(v),
            Value::Decimal(v) if v.is_integer() => v
                .to_i64()
                .map(Value::Int64)
                .ok_or_else(|| DbError::TypeMismatch("decimal is outside Int64 range".into()))?,
            Value::Float64(v)
                if v.is_finite()
                    && v.fract() == 0.0
                    && (-9223372036854775808.0..9223372036854775808.0).contains(&v) =>
            {
                // Half-open bounds: `i64::MAX as f64` rounds up to exactly
                // 2^63, so an inclusive comparison would admit 2^63 itself
                // and the saturating cast would silently produce i64::MAX —
                // a wrong key. -2^63 is exactly representable and included;
                // +2^63 is excluded.
                Value::Int64(v as i64)
            }
            Value::Varchar(s) => s
                .trim()
                .parse::<i64>()
                .map(Value::Int64)
                .map_err(|_| DbError::TypeMismatch(format!("cannot cast `{s}` to INTEGER")))?,
            other => return type_err(&other, target),
        },
        DataType::Decimal { precision, scale } => {
            let decimal = match value {
                Value::Int64(v)
                    if trixdb_core::numeric::whole_number_fits(
                        v,
                        *precision,
                        scale.map(i16::from),
                    ) =>
                {
                    return Ok(value);
                }
                Value::Int64(v) => Decimal::from(v),
                Value::Decimal(v) => v,
                Value::Float64(v) => Decimal::try_from(v).map_err(|_| {
                    DbError::TypeMismatch(format!("cannot cast float `{v}` to NUMBER"))
                })?,
                Value::Varchar(s) => {
                    trixdb_core::numeric::parse_exact_decimal(s.trim()).map_err(|_| {
                        DbError::TypeMismatch(format!(
                            "cannot cast `{s}` to DECIMAL without losing nonzero digits"
                        ))
                    })?
                }
                other => return type_err(&other, target),
            };
            // In Oracle, `NUMBER(p)` is `NUMBER(p,0)` while unconstrained
            // `NUMBER` has no fixed scale. The internal type stores only two
            // optional fields, so infer the scale-zero case from the presence
            // of precision.
            let effective_scale = (*scale).or((*precision).map(|_| 0));
            let decimal = match effective_scale {
                Some(scale) => decimal
                    .round_to_scale(i32::from(scale), RoundingStrategy::MidpointAwayFromZero)
                    .ok_or_else(|| DbError::NumericOverflow {
                        operation: "rounding".into(),
                    })?,
                None => decimal,
            };
            validate_decimal_precision(decimal, *precision, effective_scale)?;
            number_value(decimal)
        }
        DataType::Float64 => {
            let converted = match value {
                Value::Float64(v) => v,
                Value::Int64(v) => v as f64,
                Value::Decimal(v) => v.to_f64(),
                Value::Varchar(s) => s
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| DbError::TypeMismatch(format!("cannot cast `{s}` to FLOAT")))?,
                other => return type_err(&other, target),
            };
            if !converted.is_finite() {
                return Err(DbError::TypeMismatch(
                    "non-finite FLOAT value is not representable in SQL comparison domains".into(),
                ));
            }
            Value::Float64(converted)
        }
        DataType::Varchar { max_len } => {
            let s = match value {
                Value::Uuid(id) => trixdb_core::Uuid::from_bytes(id).to_string(),
                Value::Varchar(s) => s,
                Value::Int64(v) => v.to_string(),
                Value::Decimal(v) => v.to_string(),
                Value::Float64(v) => v.to_string(),
                Value::Bool(v) => {
                    if v {
                        "TRUE".into()
                    } else {
                        "FALSE".into()
                    }
                }
                Value::Timestamp(v) => trixdb_core::datetime::timestamp_to_string(v),
                Value::TimestampTz {
                    utc_micros,
                    offset_minutes,
                } => trixdb_core::datetime::timestamp_tz_to_string(utc_micros, offset_minutes),
                Value::Time(v) => trixdb_core::datetime::time_to_string(v),
                Value::IntervalYm(v) => trixdb_core::datetime::interval_ym_to_string(v),
                Value::IntervalDs(v) => trixdb_core::datetime::interval_ds_to_string(v),
                other => return type_err(&other, target),
            };
            if let Some(max_len) = max_len
                && s.chars().count() > *max_len as usize
            {
                return Err(DbError::ValueTooLong {
                    column: None,
                    actual: s.chars().count() as u64,
                    limit: u64::from(*max_len),
                    unit: LengthUnit::Characters,
                });
            }
            Value::Varchar(s)
        }
        DataType::Text(text) => {
            let converted = coerce_value(value, &DataType::Varchar { max_len: None })?;
            let Value::Varchar(s) = converted else {
                return Ok(converted);
            };
            if let Some(max_len) = text.max_len
                && text.measure(&s) > max_len as usize
            {
                return Err(DbError::ValueTooLong {
                    column: None,
                    actual: text.measure(&s) as u64,
                    limit: u64::from(max_len),
                    unit: if text.bytes {
                        LengthUnit::Bytes
                    } else {
                        LengthUnit::Characters
                    },
                });
            }
            Value::Varchar(text.pad(s))
        }
        DataType::RowId { .. } => coerce_value(value, &DataType::Varchar { max_len: None })?,
        DataType::Float32 => {
            let wide = coerce_value(value, &DataType::Float64)?;
            let Value::Float64(v) = wide else {
                return Ok(wide);
            };
            let narrow = v as f32;
            if v.is_finite() && !narrow.is_finite() {
                return Err(DbError::NumericOverflow {
                    operation: "BINARY_FLOAT conversion".into(),
                });
            }
            Value::Float64(f64::from(narrow))
        }
        DataType::BinaryDecimal { bits } => {
            let exact = coerce_value(value, &DataType::number())?;
            match exact {
                Value::Int64(v) => number_value(Decimal::from(v).round_to_binary_precision(*bits)),
                Value::Decimal(v) => number_value(v.round_to_binary_precision(*bits)),
                other => other,
            }
        }
        DataType::Raw { max_len } => {
            let raw = coerce_value(value, &DataType::Bytes)?;
            if let Value::Bytes(bytes) = &raw
                && bytes.len() > *max_len as usize
            {
                return Err(DbError::ValueTooLong {
                    column: None,
                    actual: bytes.len() as u64,
                    limit: u64::from(*max_len),
                    unit: LengthUnit::Bytes,
                });
            }
            raw
        }
        DataType::Timestamp { precision } => {
            let micros = local_datetime(value, target)?;
            Value::Timestamp(round_to_precision(micros, *precision)?)
        }
        DataType::TimestampTz { precision } => {
            let (utc_micros, offset_minutes) = match value {
                Value::TimestampTz {
                    utc_micros,
                    offset_minutes,
                } => (utc_micros, offset_minutes),
                // A zone-less value takes the session zone, UTC.
                Value::Timestamp(v) => (v, 0),
                Value::Varchar(s) => parse_timestamp_tz(&s)?,
                other => return type_err(&other, target),
            };
            Value::TimestampTz {
                utc_micros: round_to_precision(utc_micros, *precision)?,
                offset_minutes,
            }
        }
        // Oracle DATE precision is one second; fractional microseconds of a
        // TIMESTAMP source are truncated, never rounded.
        DataType::Date => {
            let v = local_datetime(value, target)?;
            Value::Timestamp(v - v.rem_euclid(1_000_000))
        }
        // MySQL DATE discards time-of-day entirely: the stored value is
        // midnight-aligned — truncated toward the calendar day, never
        // rounded. Negative (pre-epoch) instants floor correctly through
        // rem_euclid because the remainder is always non-negative.
        DataType::DateOnly => {
            let v = local_datetime(value, target)?;
            Value::Timestamp(v - v.rem_euclid(86_400_000_000))
        }
        DataType::Time { precision } => {
            let micros = match value {
                Value::Time(v) => v,
                Value::Varchar(s) => parse_time(&s)?,
                other => return type_err(&other, target),
            };
            Value::Time(round_to_precision(micros, *precision)?)
        }
        DataType::IntervalYm { precision } => {
            let months = match value {
                Value::IntervalYm(v) => v,
                Value::Varchar(s) => parse_interval_ym(&s)?,
                other => return type_err(&other, target),
            };
            check_leading(u64::from(months.unsigned_abs() / 12), *precision)?;
            Value::IntervalYm(months)
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => {
            let micros = match value {
                Value::IntervalDs(v) => v,
                Value::Varchar(s) => parse_interval_ds(&s)?,
                other => return type_err(&other, target),
            };
            let micros = round_to_precision(micros, *fraction_precision)?;
            check_leading(micros.unsigned_abs() / 86_400_000_000, *day_precision)?;
            Value::IntervalDs(micros)
        }
        DataType::Json => match value {
            Value::Varchar(text) => Value::Varchar(crate::expr::json::canonical(&text)?),
            other => return type_err(&other, target),
        },
        // Types only MySQL declares, assigned from the other language.
        DataType::Collated { max_len, .. } => {
            return coerce_value(value, &DataType::Varchar { max_len: *max_len });
        }
        DataType::Year => match coerce_value(value, &DataType::Int64)? {
            // YEAR input accepts two-digit spellings: 1..=69 becomes 2001..=2069
            // and 70..=99 becomes 1970..=1999, matching assignment.
            Value::Int64(v @ 1..=69) => Value::Int64(2000 + v),
            Value::Int64(v @ 70..=99) => Value::Int64(1900 + v),
            other => other,
        },
        DataType::Bit { .. } => coerce_unsigned(value, 64, target)?,
        DataType::Set { .. } => match value {
            Value::Varchar(_) => value,
            other => return type_err(&other, target),
        },
        DataType::Geometry { .. } => match value {
            Value::Bytes(_) => value,
            other => return type_err(&other, target),
        },
        DataType::Uuid => coerce_uuid(value, target)?,
        DataType::Unsigned { bits } => coerce_unsigned(value, *bits, target)?,
        DataType::Enum { members } => {
            let member = match &value {
                Value::Varchar(text) => members.iter().find(|m| m.eq_ignore_ascii_case(text)),
                other => other
                    .as_i64_lossless()
                    .and_then(|n| usize::try_from(n - 1).ok())
                    .and_then(|at| members.get(at)),
            };
            match member {
                Some(member) => Value::Varchar(member.clone()),
                None => return type_err(&value, target),
            }
        }
        DataType::TimestampLtz { precision } => {
            let utc = match value {
                Value::TimestampTz { utc_micros, .. } => utc_micros,
                other => local_datetime(other, target)?,
            };
            Value::Timestamp(round_to_precision(utc, *precision)?)
        }
        DataType::Bytes | DataType::Blob | DataType::LongRaw => match value {
            Value::Uuid(id) => Value::Bytes(id.to_vec()),
            Value::Bytes(v) => Value::Bytes(v),
            Value::Varchar(s) => Value::Bytes(s.into_bytes()),
            other => return type_err(&other, target),
        },
        DataType::Bool => match value {
            Value::Bool(v) => Value::Bool(v),
            Value::Int64(0) => Value::Bool(false),
            Value::Int64(1) => Value::Bool(true),
            Value::Varchar(s) if s.eq_ignore_ascii_case("true") => Value::Bool(true),
            Value::Varchar(s) if s.eq_ignore_ascii_case("false") => Value::Bool(false),
            other => return type_err(&other, target),
        },
    };
    Ok(out)
}

/// An interval's leading field must fit its declared digits.
fn check_leading(leading: u64, precision: u8) -> Result<(), DbError> {
    if leading >= 10u64.pow(u32::from(precision)) {
        return Err(DbError::OutOfRange {
            domain: RangeDomain::IntervalLeading {
                precision: Some(precision),
            },
            column: None,
        });
    }
    Ok(())
}

/// The wall-clock reading of a temporal or textual value.
pub fn local_datetime(value: Value, target: &DataType) -> Result<i64, DbError> {
    match value {
        Value::Timestamp(v) => Ok(v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => Ok(trixdb_core::datetime::local_micros(
            utc_micros,
            offset_minutes,
        )),
        Value::Varchar(s) => parse_timestamp(&s),
        other => type_err(&other, target),
    }
}

fn validate_decimal_precision(
    value: Decimal,
    precision: Option<u8>,
    scale: Option<i8>,
) -> Result<(), DbError> {
    let Some(precision) = precision else {
        return Ok(());
    };
    // NUMBER(p,s) holds |x| < 10^(p-s); rounding to `s` already happened.
    if !value.is_zero() && value.adjusted() > i32::from(precision) - i32::from(scale.unwrap_or(0)) {
        return Err(DbError::OutOfRange {
            domain: RangeDomain::Decimal { precision, scale },
            column: None,
        });
    }
    Ok(())
}

fn type_err<T>(value: &Value, target: &DataType) -> Result<T, DbError> {
    Err(DbError::TypeMismatch(format!(
        "cannot cast {value:?} to {target:?}"
    )))
}

pub fn value_to_display_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(v) => v.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => v.to_string(),
        Value::Decimal(v) => v.to_string(),
        Value::Varchar(v) => v.clone(),
        Value::Timestamp(v) => trixdb_core::datetime::timestamp_to_string(*v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => trixdb_core::datetime::timestamp_tz_to_string(*utc_micros, *offset_minutes),
        Value::Time(v) => trixdb_core::datetime::time_to_string(*v),
        Value::IntervalYm(v) => trixdb_core::datetime::interval_ym_to_string(*v),
        Value::IntervalDs(v) => trixdb_core::datetime::interval_ds_to_string(*v),
        Value::Uuid(id) => trixdb_core::Uuid::from_bytes(*id).to_string(),
        Value::Bytes(v) => hex_encode(v),
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, DbError> {
    if !text.len().is_multiple_of(2) {
        return Err(DbError::TypeMismatch("hex literal has odd length".into()));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Result<u8, DbError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(DbError::TypeMismatch("invalid hex literal digit".into())),
    }
}

fn divisor_is_zero() -> DbError {
    DbError::DivisionByZero
}

/// A string operand of arithmetic converts to `NUMBER` (ORA-01722).
fn implicit_number(value: &Value) -> Result<Option<Value>, DbError> {
    let Value::Varchar(text) = value else {
        return Ok(None);
    };
    Ok(Some(match text.trim().parse::<i64>() {
        Ok(integer) => Value::Int64(integer),
        Err(_) => Value::Decimal(trixdb_core::numeric::parse_exact_decimal(text)?),
    }))
}

/// Datetime and interval arithmetic; `None` when neither operand pairs that way.
fn temporal_binary(left: &Value, right: &Value, op: NumericOp) -> Result<Option<Value>, DbError> {
    use Value::{IntervalDs, IntervalYm, Timestamp, TimestampTz};
    let sign: i64 = match op {
        NumericOp::Add => 1,
        NumericOp::Sub => -1,
        _ => return Ok(None),
    };
    let overflow = || DbError::OutOfRange {
        domain: RangeDomain::IntervalLeading { precision: None },
        column: None,
    };
    let shift_micros = |micros: i64, delta: i64| {
        delta
            .checked_mul(sign)
            .and_then(|delta| micros.checked_add(delta))
            .ok_or_else(overflow)
    };
    let shift_months = |micros: i64, months: i32| {
        trixdb_core::datetime::shift_months(micros, i64::from(months) * sign)
    };
    Ok(Some(match (left, right) {
        (Timestamp(t), IntervalDs(d)) => Timestamp(shift_micros(*t, *d)?),
        (Timestamp(t), IntervalYm(m)) => Timestamp(shift_months(*t, *m)?),
        (IntervalDs(d), Timestamp(t)) if sign == 1 => Timestamp(shift_micros(*t, *d)?),
        (IntervalYm(m), Timestamp(t)) if sign == 1 => Timestamp(shift_months(*t, *m)?),
        (
            TimestampTz {
                utc_micros,
                offset_minutes,
            },
            IntervalDs(d),
        ) => TimestampTz {
            utc_micros: shift_micros(*utc_micros, *d)?,
            offset_minutes: *offset_minutes,
        },
        (
            TimestampTz {
                utc_micros,
                offset_minutes,
            },
            IntervalYm(m),
        ) => {
            // Months are counted on the local calendar.
            let offset = i64::from(*offset_minutes) * 60_000_000;
            TimestampTz {
                utc_micros: shift_months(utc_micros + offset, *m)? - offset,
                offset_minutes: *offset_minutes,
            }
        }
        (IntervalDs(a), IntervalDs(b)) => IntervalDs(shift_micros(*a, *b)?),
        (IntervalYm(a), IntervalYm(b)) => IntervalYm(
            i64::from(*b)
                .checked_mul(sign)
                .and_then(|b| i32::try_from(i64::from(*a) + b).ok())
                .ok_or_else(overflow)?,
        ),
        _ => return Ok(None),
    }))
}

pub fn numeric_binary(left: &Value, right: &Value, op: NumericOp) -> Result<Value, DbError> {
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    if let Some(value) = temporal_binary(left, right, op)? {
        return Ok(value);
    }
    let converted = (implicit_number(left)?, implicit_number(right)?);
    let left = converted.0.as_ref().unwrap_or(left);
    let right = converted.1.as_ref().unwrap_or(right);
    if matches!(left, Value::Float64(_)) || matches!(right, Value::Float64(_)) {
        let a = numeric_to_f64(left)?;
        let b = numeric_to_f64(right)?;
        let result = match op {
            NumericOp::Add => a + b,
            NumericOp::Sub => a - b,
            NumericOp::Mul => a * b,
            NumericOp::Div => {
                if b == 0.0 {
                    return Err(divisor_is_zero());
                }
                a / b
            }
            NumericOp::Mod => {
                if b == 0.0 {
                    return Err(divisor_is_zero());
                }
                a % b
            }
        };
        if !result.is_finite() {
            return Err(DbError::TypeMismatch(
                "floating-point arithmetic produced a non-finite result".into(),
            ));
        }
        return Ok(Value::Float64(result));
    }
    if matches!(left, Value::Decimal(_))
        || matches!(right, Value::Decimal(_))
        || op == NumericOp::Div
    {
        let a = numeric_to_decimal(left)?;
        let b = numeric_to_decimal(right)?;
        let result = match op {
            NumericOp::Add => a.checked_add(b),
            NumericOp::Sub => a.checked_sub(b),
            NumericOp::Mul => a.checked_mul(b),
            NumericOp::Div => {
                if b.is_zero() {
                    return Err(divisor_is_zero());
                }
                a.checked_div(b)
            }
            NumericOp::Mod => {
                if b.is_zero() {
                    return Err(divisor_is_zero());
                }
                a.checked_rem(b)
            }
        }
        .ok_or_else(|| DbError::NumericOverflow {
            operation: "arithmetic".into(),
        })?;
        return Ok(Value::Decimal(result));
    }
    match (left, right) {
        (Value::Int64(a), Value::Int64(b)) => {
            let exact = |r: Option<i64>, wide: fn(Decimal, Decimal) -> Option<Decimal>| {
                r.map(Value::Int64)
                    .or_else(|| wide(Decimal::from(*a), Decimal::from(*b)).map(Value::Decimal))
                    .ok_or_else(|| DbError::NumericOverflow {
                        operation: "arithmetic".into(),
                    })
            };
            match op {
                NumericOp::Add => exact(a.checked_add(*b), Decimal::checked_add),
                NumericOp::Sub => exact(a.checked_sub(*b), Decimal::checked_sub),
                NumericOp::Mul => exact(a.checked_mul(*b), Decimal::checked_mul),
                NumericOp::Mod => {
                    if *b == 0 {
                        return Err(divisor_is_zero());
                    }
                    // Only `i64::MIN % -1` wraps, and it is zero.
                    Ok(Value::Int64(a.wrapping_rem(*b)))
                }
                NumericOp::Div => unreachable!("integer division is decimal division above"),
            }
        }
        _ => Err(DbError::TypeMismatch(format!(
            "arithmetic requires numeric operands, got {left:?} and {right:?}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

fn numeric_to_decimal(value: &Value) -> Result<Decimal, DbError> {
    match value {
        Value::Int64(v) => Ok(Decimal::from(*v)),
        Value::Decimal(v) => Ok(*v),
        other => Err(DbError::TypeMismatch(format!(
            "expected numeric value, got {other:?}"
        ))),
    }
}

fn numeric_to_f64(value: &Value) -> Result<f64, DbError> {
    match value {
        Value::Int64(v) => Ok(*v as f64),
        Value::Decimal(v) => Ok(v.to_f64()),
        Value::Float64(v) => Ok(*v),
        other => Err(DbError::TypeMismatch(format!(
            "expected numeric value, got {other:?}"
        ))),
    }
}

pub fn negate_numeric(value: &Value) -> Result<Value, DbError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => Ok(v
            .checked_neg()
            .map_or_else(|| Value::Decimal(-Decimal::from(*v)), Value::Int64)),
        Value::Decimal(v) => Ok(Value::Decimal(-*v)),
        Value::Float64(v) => Ok(Value::Float64(-*v)),
        other => Err(DbError::TypeMismatch(format!(
            "cannot negate non-numeric value {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole numbers stored without decimal arithmetic come out as they would
    /// with it, which a decimal of the same value goes through.
    #[test]
    fn whole_numbers_coerce_as_their_decimals_do() {
        let mut numbers = vec![0, i64::MAX, i64::MIN];
        for exponent in 0..19 {
            let power = 10i64.pow(exponent);
            numbers.extend([power - 1, power, power + 1, 1 - power, -power, -power - 1]);
        }
        let precisions = [
            None,
            Some(1),
            Some(2),
            Some(5),
            Some(18),
            Some(19),
            Some(38),
        ];
        let scales = [None, Some(-3), Some(0), Some(2), Some(20)];
        for precision in precisions {
            for scale in scales {
                let target = DataType::Decimal { precision, scale };
                let domain = trixdb_core::Domain::decimal(precision, scale.map(i16::from));
                for &number in &numbers {
                    let context = format!("{number} as {target:?}");
                    let whole = coerce_value(Value::Int64(number), &target);
                    let decimal = coerce_value(Value::Decimal(Decimal::from(number)), &target);
                    match (whole, decimal) {
                        (Ok(whole), Ok(decimal)) => assert_eq!(whole, decimal, "{context}"),
                        (whole, decimal) => {
                            assert_eq!(whole.is_err(), decimal.is_err(), "{context}");
                        }
                    }
                    if let Ok(domain) = &domain {
                        assert_eq!(
                            domain.enforce("n", Value::Int64(number)).is_err(),
                            domain
                                .enforce("n", Value::Decimal(Decimal::from(number)))
                                .is_err(),
                            "{context}"
                        );
                    }
                }
            }
        }
    }
}
