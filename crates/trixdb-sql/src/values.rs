//! SQL type conversion and value arithmetic.

use rust_decimal::{Decimal, RoundingStrategy};
use sqlparser::ast::{CharacterLength, DataType as AstDataType, ExactNumberInfo, ObjectNamePart};
use trixdb_core::{DataType, DbError, Value};

use crate::Dialect;
use crate::datetime::parse_timestamp;
use crate::ident::normalize_ident;

pub fn convert_data_type(ast: &AstDataType, dialect: Dialect) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            decimal_type(*info)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => DataType::Int64,
        Float(_) | Real | Float4 | Float32 | Float64 | Float8 | Double(_) | DoublePrecision => {
            DataType::Float64
        }
        Character(length) | Char(length) => DataType::Varchar {
            max_len: character_len(*length),
        },
        CharacterVarying(length) | CharVarying(length) | Varchar(length) | Nvarchar(length) => {
            DataType::Varchar {
                max_len: character_len(*length),
            }
        }
        Clob(_)
        | CharacterLargeObject(_)
        | CharLargeObject(_)
        | Text
        | TinyText
        | MediumText
        | LongText
        | String(_) => DataType::Varchar { max_len: None },
        // Temporal resolution is dialect semantics, not spelling: MySQL DATE
        // is calendar-date-only while Oracle DATE carries time-of-day to
        // seconds — the canonical types keep them irreversibly distinct.
        // MySQL DATETIME(fsp≤6) is exactly the microsecond Timestamp domain.
        Date => match dialect {
            Dialect::MySql => DataType::DateOnly,
            Dialect::Oracle => DataType::Date,
        },
        Datetime(_) => DataType::Timestamp,
        Timestamp(_, _) | TimestampNtz(_) => DataType::Timestamp,
        Binary(_) | Varbinary(_) | Blob(_) | TinyBlob | MediumBlob | LongBlob | Bytes(_)
        | Bytea => DataType::Bytes,
        Bool | Boolean => DataType::Bool,
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            let type_name = normalize_ident(ident, dialect);
            match type_name.as_str() {
                "NUMBER" => {
                    let precision = modifiers.first().and_then(|v| v.parse::<u8>().ok());
                    let scale = modifiers.get(1).and_then(|v| v.parse::<i8>().ok());
                    DataType::Decimal { precision, scale }
                }
                "VARCHAR2" | "NVARCHAR2" | "NVARCHAR" | "NCHAR" => DataType::Varchar {
                    max_len: modifiers.first().and_then(|v| v.parse::<u32>().ok()),
                },
                "CHAR" => DataType::Varchar {
                    max_len: modifiers
                        .first()
                        .and_then(|v| v.parse::<u32>().ok())
                        .or(Some(1)),
                },
                "NCLOB" | "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => {
                    DataType::Varchar { max_len: None }
                }
                "RAW" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "BINARY_DOUBLE" | "BINARY_FLOAT" => DataType::Float64,
                "INTEGER" | "INT" | "TINYINT" | "MEDIUMINT" | "YEAR" => DataType::Int64,
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

fn decimal_type(info: ExactNumberInfo) -> Result<DataType, DbError> {
    let (precision, scale) = match info {
        ExactNumberInfo::None => (None, None),
        ExactNumberInfo::Precision(p) => (Some(p), None),
        ExactNumberInfo::PrecisionAndScale(p, s) => (Some(p), Some(s)),
    };
    let precision = precision
        .map(u8::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("decimal precision exceeds u8".into()))?;
    let scale = scale
        .map(i8::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("decimal scale exceeds i8".into()))?;
    Ok(DataType::Decimal { precision, scale })
}

fn character_len(length: Option<CharacterLength>) -> Option<u32> {
    match length {
        Some(CharacterLength::IntegerLength { length, .. }) => u32::try_from(length).ok(),
        Some(CharacterLength::Max) | None => None,
    }
}

pub fn coerce_value(value: Value, target: &DataType) -> Result<Value, DbError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let out = match target {
        DataType::Int64 => match value {
            Value::Int64(v) => Value::Int64(v),
            Value::Decimal(v) if v.fract().is_zero() => v
                .trunc()
                .to_string()
                .parse::<i64>()
                .map(Value::Int64)
                .map_err(|_| DbError::TypeMismatch("decimal is outside Int64 range".into()))?,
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
            let integer_input = match value {
                Value::Int64(v) => Some(v),
                _ => None,
            };
            let decimal = match value {
                Value::Int64(v) => Decimal::from(v),
                Value::Decimal(v) => v,
                Value::Float64(v) => Decimal::try_from(v).map_err(|_| {
                    DbError::TypeMismatch(format!("cannot cast float `{v}` to DECIMAL"))
                })?,
                Value::Varchar(s) => {
                    crate::numeric::parse_exact_decimal(s.trim()).map_err(|_| {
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
            let decimal = if let Some(scale) = effective_scale {
                round_decimal_to_scale(decimal, scale)?
            } else {
                decimal
            };
            validate_decimal_precision(decimal, *precision, effective_scale)?;
            // NUMBER is exact decimal semantically, but the canonical value
            // representation has an Int64 fast path. Keep integer input in
            // that fast path when the column scale does not require fixed
            // decimal places; arithmetic over integer NUMBERs then remains
            // integer arithmetic, matching the embedded API contract.
            match (integer_input, scale) {
                (Some(v), None | Some(0)) => Value::Int64(v),
                _ => Value::Decimal(decimal),
            }
        }
        DataType::Float64 => {
            let converted = match value {
                Value::Float64(v) => v,
                Value::Int64(v) => v as f64,
                Value::Decimal(v) => v.to_string().parse::<f64>().map_err(|_| {
                    DbError::TypeMismatch("decimal cannot be represented as FLOAT".into())
                })?,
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
                Value::Timestamp(v) => crate::datetime::timestamp_to_string(v),
                other => return type_err(&other, target),
            };
            if let Some(max_len) = max_len
                && s.chars().count() > *max_len as usize
            {
                return Err(DbError::Constraint(format!(
                    "value exceeds VARCHAR length {max_len}"
                )));
            }
            Value::Varchar(s)
        }
        DataType::Timestamp => match value {
            Value::Timestamp(v) => Value::Timestamp(v),
            Value::Varchar(s) => Value::Timestamp(parse_timestamp(&s)?),
            other => return type_err(&other, target),
        },
        DataType::Date => match value {
            // Oracle DATE precision is one second; fractional microseconds
            // of a TIMESTAMP source are truncated, never rounded.
            Value::Timestamp(v) => Value::Timestamp(v - v.rem_euclid(1_000_000)),
            Value::Varchar(s) => {
                let v = parse_timestamp(&s)?;
                Value::Timestamp(v - v.rem_euclid(1_000_000))
            }
            other => return type_err(&other, target),
        },
        DataType::DateOnly => match value {
            // MySQL DATE discards time-of-day entirely: the stored value is
            // midnight-aligned — truncated toward the calendar day, never
            // rounded. Negative (pre-epoch) instants floor correctly through
            // rem_euclid because the remainder is always non-negative.
            Value::Timestamp(v) => Value::Timestamp(v - v.rem_euclid(86_400_000_000)),
            Value::Varchar(s) => {
                let v = parse_timestamp(&s)?;
                Value::Timestamp(v - v.rem_euclid(86_400_000_000))
            }
            other => return type_err(&other, target),
        },
        DataType::Bytes => match value {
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

fn round_decimal_to_scale(value: Decimal, scale: i8) -> Result<Decimal, DbError> {
    if scale >= 0 {
        return Ok(value.round_dp_with_strategy(
            u32::try_from(scale).unwrap_or(28),
            RoundingStrategy::MidpointAwayFromZero,
        ));
    }

    // Negative scale rounds left of the decimal point: NUMBER(5,-2) rounds to
    // hundreds. rust_decimal's public rounding API is fractional-digit based,
    // so rescale, round to an integer, and scale back with checked arithmetic.
    let places = u32::from(scale.unsigned_abs());
    if places > 28 {
        return Err(DbError::TypeMismatch(format!(
            "negative NUMBER scale {scale} exceeds the exact decimal representation"
        )));
    }
    let mut factor = Decimal::from(1u32);
    for _ in 0..places {
        factor = factor
            .checked_mul(Decimal::from(10u32))
            .ok_or_else(|| DbError::TypeMismatch("negative-scale rounding overflow".into()))?;
    }
    let scaled = value
        .checked_div(factor)
        .ok_or_else(|| DbError::TypeMismatch("negative-scale rounding overflow".into()))?
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    scaled
        .checked_mul(factor)
        .ok_or_else(|| DbError::TypeMismatch("negative-scale rounding overflow".into()))
}

fn validate_decimal_precision(
    value: Decimal,
    precision: Option<u8>,
    scale: Option<i8>,
) -> Result<(), DbError> {
    let Some(precision) = precision else {
        return Ok(());
    };
    let digits = value.mantissa().unsigned_abs().to_string().len() as u32;
    let integer_digits = digits.saturating_sub(value.scale());
    // Precision counts digits on both sides of the decimal point. Thus the
    // integer-digit budget is `p - s`: NUMBER(5,2) permits at most three
    // integer digits, while NUMBER(5,-2) permits seven (five significant
    // digits followed by the two zeroes implied by negative scale). Clamp at
    // zero for the unusual `s > p` case; sub-unit values remain subject to
    // rust_decimal's exact representation limits.
    let max_integer_digits = (i32::from(precision) - i32::from(scale.unwrap_or(0))).max(0);
    if i32::try_from(integer_digits).unwrap_or(i32::MAX) > max_integer_digits {
        return Err(DbError::Constraint(format!(
            "NUMBER precision {precision} exceeded"
        )));
    }
    Ok(())
}

fn type_err<T>(value: &Value, target: &DataType) -> Result<T, DbError> {
    Err(DbError::TypeMismatch(format!(
        "cannot cast {value:?} to {target:?}"
    )))
}

pub fn type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Decimal { precision, scale } => match (precision, scale) {
            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
            (Some(p), None) => format!("NUMBER({p})"),
            _ => "NUMBER".into(),
        },
        DataType::Int64 => "INTEGER".into(),
        DataType::Float64 => "BINARY_DOUBLE".into(),
        DataType::Varchar { max_len } => {
            max_len.map_or_else(|| "VARCHAR2".into(), |len| format!("VARCHAR2({len})"))
        }
        DataType::Timestamp => "TIMESTAMP".into(),
        DataType::Date => "DATE".into(),
        DataType::DateOnly => "DATE".into(),
        DataType::Bytes => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
    }
}

pub fn value_to_display_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(v) => v.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => v.to_string(),
        Value::Decimal(v) => v.to_string(),
        Value::Varchar(v) => v.clone(),
        Value::Timestamp(v) => crate::datetime::timestamp_to_string(*v),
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

pub fn numeric_binary(left: &Value, right: &Value, op: NumericOp) -> Result<Value, DbError> {
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    if matches!(left, Value::Float64(_)) || matches!(right, Value::Float64(_)) {
        let a = numeric_to_f64(left)?;
        let b = numeric_to_f64(right)?;
        let result = match op {
            NumericOp::Add => a + b,
            NumericOp::Sub => a - b,
            NumericOp::Mul => a * b,
            NumericOp::Div => {
                if b == 0.0 {
                    return Err(DbError::TypeMismatch("division by zero".into()));
                }
                a / b
            }
            NumericOp::Mod => {
                if b == 0.0 {
                    return Err(DbError::TypeMismatch("division by zero".into()));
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
                    return Err(DbError::TypeMismatch("division by zero".into()));
                }
                a.checked_div(b)
            }
            NumericOp::Mod => {
                if b.is_zero() {
                    return Err(DbError::TypeMismatch("division by zero".into()));
                }
                a.checked_rem(b)
            }
        }
        .ok_or_else(|| DbError::TypeMismatch("numeric arithmetic overflow".into()))?;
        return Ok(Value::Decimal(result));
    }
    match (left, right) {
        (Value::Int64(a), Value::Int64(b)) => {
            let result = match op {
                NumericOp::Add => a.checked_add(*b),
                NumericOp::Sub => a.checked_sub(*b),
                NumericOp::Mul => a.checked_mul(*b),
                NumericOp::Mod => {
                    if *b == 0 {
                        return Err(DbError::TypeMismatch("division by zero".into()));
                    }
                    a.checked_rem(*b)
                }
                NumericOp::Div => unreachable!("integer division is decimal division above"),
            }
            .ok_or_else(|| DbError::TypeMismatch("integer arithmetic overflow".into()))?;
            Ok(Value::Int64(result))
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
        Value::Decimal(v) => v
            .to_string()
            .parse::<f64>()
            .map_err(|_| DbError::TypeMismatch("decimal is outside float range".into())),
        Value::Float64(v) => Ok(*v),
        other => Err(DbError::TypeMismatch(format!(
            "expected numeric value, got {other:?}"
        ))),
    }
}

pub fn negate_numeric(value: &Value) -> Result<Value, DbError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => v
            .checked_neg()
            .map(Value::Int64)
            .ok_or_else(|| DbError::TypeMismatch("integer negation overflow".into())),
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
    use sqlparser::ast::{Ident, ObjectName, ObjectNamePart, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;

    fn parse_column_type(sql: &str, dialect: Dialect) -> DataType {
        let statements = match dialect {
            Dialect::Oracle => Parser::parse_sql(&OracleDialect {}, sql).unwrap(),
            Dialect::MySql => Parser::parse_sql(&MySqlDialect {}, sql).unwrap(),
        };
        let Statement::CreateTable(create) = &statements[0] else {
            panic!("expected CREATE TABLE for `{sql}`");
        };
        convert_data_type(&create.columns[0].data_type, dialect).unwrap()
    }

    #[test]
    fn converts_wave1_mysql_type_aliases() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c TINYINT)", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c TINYINT(1))", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c MEDIUMINT(9))", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c YEAR)", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c YEAR(4))", Dialect::MySql),
            DataType::Int64
        );
        for ty in ["TINYTEXT", "MEDIUMTEXT", "LONGTEXT"] {
            assert_eq!(
                parse_column_type(&format!("CREATE TABLE t (c {ty})"), Dialect::MySql),
                DataType::Varchar { max_len: None }
            );
        }
        for ty in ["TINYBLOB", "MEDIUMBLOB", "LONGBLOB"] {
            assert_eq!(
                parse_column_type(&format!("CREATE TABLE t (c {ty})"), Dialect::MySql),
                DataType::Bytes
            );
        }
    }

    #[test]
    fn converts_wave1_oracle_type_aliases() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCHAR(10))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(10) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NVARCHAR(25))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(25) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCLOB)", Dialect::Oracle),
            DataType::Varchar { max_len: None }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c LONG)", Dialect::Oracle),
            DataType::Varchar { max_len: None }
        );
    }

    #[test]
    fn converts_wave1_custom_fallback_aliases() {
        let custom = |name: &str, mods: Vec<&str>| {
            AstDataType::Custom(
                ObjectName(vec![ObjectNamePart::Identifier(Ident::new(name))]),
                mods.into_iter().map(String::from).collect(),
            )
        };
        assert_eq!(
            convert_data_type(&custom("tinyint", vec!["1"]), Dialect::MySql).unwrap(),
            DataType::Int64
        );
        assert_eq!(
            convert_data_type(&custom("mediumint", vec![]), Dialect::MySql).unwrap(),
            DataType::Int64
        );
        assert_eq!(
            convert_data_type(&custom("longtext", vec![]), Dialect::MySql).unwrap(),
            DataType::Varchar { max_len: None }
        );
        assert_eq!(
            convert_data_type(&custom("longblob", vec![]), Dialect::MySql).unwrap(),
            DataType::Bytes
        );
        assert_eq!(
            convert_data_type(&custom("nvarchar", vec!["32"]), Dialect::Oracle).unwrap(),
            DataType::Varchar { max_len: Some(32) }
        );
    }
}
