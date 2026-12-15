//! SQL type conversion and value arithmetic.

use sqlparser::ast::{
    CharacterLength, DataType as AstDataType, ExactNumberInfo, IntervalFields, ObjectNamePart,
    TimezoneInfo,
};
use trixdb_core::{
    DEFAULT_TIMESTAMP_PRECISION, DataType, DbError, Decimal, LengthUnit, MAX_DIGITS, RangeDomain,
    RoundingStrategy, Value,
};

use trixdb_core::Dialect;
use trixdb_core::datetime::{
    parse_interval_ds, parse_interval_ym, parse_time, parse_timestamp, parse_timestamp_tz,
    round_to_precision,
};
use crate::ident::normalize_ident;
use trixdb_core::sqltext::{INTERVAL_DS_TYPE, INTERVAL_YM_TYPE};

pub fn convert_data_type(ast: &AstDataType, dialect: Dialect) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            decimal_type(*info, dialect)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => integer_type(dialect),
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
        // MySQL temporal types default to whole seconds, Oracle to six
        // fraction digits.
        Datetime(precision) => timestamp_type(*precision, false, dialect)?,
        Timestamp(precision, zone) => {
            let zoned = matches!(zone, TimezoneInfo::WithTimeZone | TimezoneInfo::Tz);
            // MySQL TIMESTAMP has no stored offset.
            timestamp_type(*precision, zoned && dialect == Dialect::Oracle, dialect)?
        }
        TimestampNtz(precision) => timestamp_type(*precision, false, dialect)?,
        Time(precision, _) if dialect == Dialect::MySql => {
            let precision = precision.unwrap_or(0);
            if precision > 6 {
                return Err(DbError::TypeMismatch(format!(
                    "datetime precision {precision} is out of range (0 to 6)"
                )));
            }
            DataType::Time {
                precision: precision as u8,
            }
        }
        Interval { fields, precision } if dialect == Dialect::Oracle => {
            interval_type(*fields, *precision)?
        }
        Binary(_) | Varbinary(_) | Blob(_) | TinyBlob | MediumBlob | LongBlob | Bytes(_)
        | Bytea => DataType::Bytes,
        Bool | Boolean => DataType::Bool,
        JSON => DataType::Json,
        Uuid => DataType::Uuid,
        TinyIntUnsigned(_) | UTinyInt => unsigned_type(8, dialect)?,
        SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt => unsigned_type(16, dialect)?,
        MediumIntUnsigned(_) => unsigned_type(24, dialect)?,
        IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_) => unsigned_type(32, dialect)?,
        BigIntUnsigned(_) | Int8Unsigned(_) | Unsigned | UnsignedInteger | UBigInt => {
            unsigned_type(64, dialect)?
        }
        Enum(members, _) if dialect == Dialect::MySql => DataType::Enum {
            members: members
                .iter()
                .map(|member| match member {
                    sqlparser::ast::EnumMember::Name(name)
                    | sqlparser::ast::EnumMember::NamedValue(name, _) => name.clone(),
                })
                .collect(),
        },
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            let type_name = normalize_ident(ident, dialect);
            match type_name.as_str() {
                "NUMBER" => {
                    let parse = |index: usize| {
                        modifiers
                            .get(index)
                            .filter(|v| v.as_str() != "*")
                            .map(|v| {
                                v.parse::<i64>().map_err(|_| {
                                    DbError::Syntax(format!("invalid NUMBER modifier `{v}`"))
                                })
                            })
                            .transpose()
                    };
                    number_type(parse(0)?, parse(1)?)?
                }
                "VARCHAR2" | "NVARCHAR2" | "NVARCHAR" => DataType::Varchar {
                    max_len: modifiers.first().and_then(|v| v.parse::<u32>().ok()),
                },
                "CHAR" | "NCHAR" => DataType::Varchar {
                    max_len: modifiers
                        .first()
                        .and_then(|v| v.parse::<u32>().ok())
                        .or(Some(1)),
                },
                "CLOB" | "NCLOB" | "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => {
                    DataType::Varchar { max_len: None }
                }
                "RAW" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "BINARY_DOUBLE" | "BINARY_FLOAT" => DataType::Float64,
                "JSON" => DataType::Json,
                "UUID" => DataType::Uuid,
                trixdb_core::sqltext::LOCAL_TIMESTAMP_TYPE if dialect == Dialect::Oracle => {
                    DataType::TimestampLtz {
                        precision: modifiers.first().and_then(|v| v.parse().ok()).unwrap_or(6),
                    }
                }
                "INTEGER" | "INT" => integer_type(dialect),
                "TINYINT" | "MEDIUMINT" | "YEAR" => DataType::Int64,
                INTERVAL_YM_TYPE | INTERVAL_DS_TYPE if dialect == Dialect::Oracle => {
                    let digits = |index: usize| {
                        modifiers.get(index).and_then(|v| v.parse::<u64>().ok())
                    };
                    let (fields, precision) = if type_name == INTERVAL_YM_TYPE {
                        (IntervalFields::YearToMonth, digits(0))
                    } else {
                        (IntervalFields::DayToSecond, digits(1))
                    };
                    let mut data_type = interval_type(Some(fields), precision)?;
                    if let DataType::IntervalDs { day_precision, .. } = &mut data_type {
                        *day_precision = digits(0).map_or(2, |v| v as u8);
                    }
                    if let DataType::IntervalYm { precision } = &mut data_type {
                        *precision = digits(0).map_or(2, |v| v as u8);
                    }
                    data_type
                }
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

/// `UNSIGNED` exists only in MySQL.
fn unsigned_type(bits: u8, dialect: Dialect) -> Result<DataType, DbError> {
    match dialect {
        Dialect::MySql => Ok(DataType::Unsigned { bits }),
        Dialect::Oracle => Err(DbError::Unsupported("UNSIGNED is MySQL syntax".into())),
    }
}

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
    domain.enforce("", number.to_i64().map_or(Value::Decimal(number), Value::Int64))
}

fn coerce_uuid(value: Value, target: &DataType) -> Result<Value, DbError> {
    let hex = match &value {
        Value::Varchar(text) => text.replace('-', "").to_ascii_lowercase(),
        Value::Bytes(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        _ => return type_err(&value, target),
    };
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return type_err(&value, target);
    }
    Ok(Value::Varchar(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )))
}

/// The session-local reading a zone-less value written to a `WITH LOCAL TIME
/// ZONE` column stands for, `offset_minutes` east of UTC.
pub(crate) fn localize(
    value: Value,
    target: &DataType,
    offset_minutes: i16,
) -> Result<Value, DbError> {
    if offset_minutes == 0
        || !matches!(target, DataType::TimestampLtz { .. })
        || !matches!(value, Value::Timestamp(_) | Value::Varchar(_))
    {
        return Ok(value);
    }
    let local = local_datetime(value, target)?;
    Ok(Value::TimestampTz {
        utc_micros: local - i64::from(offset_minutes) * 60_000_000,
        offset_minutes,
    })
}

/// The one compiled assignment coercion path for every write (literal, bind,
/// default, generated column, CTAS/backfill, trigger NEW, cascade, upsert and
/// ALTER): canonical type conversion first, then the column's pre-resolved
/// [`trixdb_core::Domain`] through [`trixdb_core::domain::CoercionPlan`].
/// The declaration string supplies diagnostics only and is never re-parsed on
/// a hot assignment path (G10.B).
pub fn coerce_column(
    value: Value,
    column: &crate::catalog::ColumnDef,
) -> Result<Value, DbError> {
    let plan = trixdb_core::domain::CoercionPlan::compile(
        column.display_spelling(),
        column.data_type.clone(),
        column.domain.clone(),
        column.declared.clone(),
        false,
    )?;
    let normalized_input = normalize_column_input(value, &column.data_type)
        .map_err(|error| error.with_column(column.display_spelling()))?;
    plan.validate(normalized_input)
}

/// Expression casts/input parsing remain separate from stored-domain
/// validation; this helper is the canonical type conversion half of the
/// assignment plan.
fn normalize_column_input(value: Value, data_type: &DataType) -> Result<Value, DbError> {
    coerce_value(value, data_type)
}

/// Oracle integer spellings are `NUMBER(38,0)`; MySQL integers are machine
/// integers.
fn integer_type(dialect: Dialect) -> DataType {
    match dialect {
        Dialect::Oracle => DataType::Decimal {
            precision: Some(MAX_DIGITS as u8),
            scale: Some(0),
        },
        Dialect::MySql => DataType::Int64,
    }
}

fn number_type(precision: Option<i64>, scale: Option<i64>) -> Result<DataType, DbError> {
    let precision = precision
        .map(|p| {
            u8::try_from(p)
                .ok()
                .filter(|p| (1..=MAX_DIGITS as u8).contains(p))
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!(
                        "numeric precision {p} is out of range (1 to {MAX_DIGITS})"
                    ))
                })
        })
        .transpose()?;
    let scale = scale
        .map(|s| {
            i8::try_from(s)
                .ok()
                .filter(|s| *s >= -84)
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!(
                        "numeric scale {s} is out of range (-84 to 127)"
                    ))
                })
        })
        .transpose()?;
    Ok(DataType::Decimal { precision, scale })
}

fn decimal_type(info: ExactNumberInfo, dialect: Dialect) -> Result<DataType, DbError> {
    let (precision, scale) = match info {
        ExactNumberInfo::None => (None, None),
        ExactNumberInfo::Precision(p) => (Some(p), None),
        ExactNumberInfo::PrecisionAndScale(p, s) => (Some(p), Some(s)),
    };
    // MySQL DECIMAL without arguments is DECIMAL(10,0).
    let precision = match dialect {
        Dialect::MySql => Some(precision.unwrap_or(10)),
        Dialect::Oracle => precision,
    };
    let precision = precision
        .map(i64::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("numeric precision is out of range".into()))?;
    number_type(precision, scale)
}

fn timestamp_type(
    precision: Option<u64>,
    zoned: bool,
    dialect: Dialect,
) -> Result<DataType, DbError> {
    let default = match dialect {
        Dialect::Oracle => u64::from(DEFAULT_TIMESTAMP_PRECISION),
        Dialect::MySql => 0,
    };
    let limit = match dialect {
        Dialect::Oracle => 9,
        Dialect::MySql => 6,
    };
    let precision = precision.unwrap_or(default);
    if precision > limit {
        return Err(DbError::TypeMismatch(format!(
            "datetime precision {precision} is out of range (0 to {limit})"
        )));
    }
    let precision = precision as u8;
    Ok(if zoned {
        DataType::TimestampTz { precision }
    } else {
        DataType::Timestamp { precision }
    })
}

fn interval_type(
    fields: Option<IntervalFields>,
    precision: Option<u64>,
) -> Result<DataType, DbError> {
    let digits = |value: Option<u64>, default: u64| {
        u8::try_from(value.unwrap_or(default))
            .ok()
            .filter(|v| *v <= 9)
            .ok_or_else(|| DbError::TypeMismatch("interval precision is out of range".into()))
    };
    match fields {
        Some(IntervalFields::YearToMonth) => Ok(DataType::IntervalYm {
            precision: digits(precision, 2)?,
        }),
        Some(IntervalFields::DayToSecond) => Ok(DataType::IntervalDs {
            day_precision: digits(None, 2)?,
            fraction_precision: digits(precision, 6)?,
        }),
        _ => Err(DbError::Unsupported(
            "only INTERVAL YEAR TO MONTH and DAY TO SECOND columns are supported".into(),
        )),
    }
}

fn character_len(length: Option<CharacterLength>) -> Option<u32> {
    match length {
        Some(CharacterLength::IntegerLength { length, .. }) => u32::try_from(length).ok(),
        Some(CharacterLength::Max) | None => None,
    }
}

/// The one representation of a `NUMBER` column value: integers that fit
/// `i64` take the small form, so a value's key bytes determine it exactly.
pub(crate) fn number_value(decimal: Decimal) -> Value {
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
                    .ok_or_else(|| DbError::NumericOverflow { operation: "rounding".into() })?,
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
            Value::Varchar(text) => Value::Varchar(crate::expr::canonical_json(&text)?),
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

/// An interval's leading field must fit its declared digits.
fn check_leading(leading: u64, precision: u8) -> Result<(), DbError> {
    if leading >= 10u64.pow(u32::from(precision)) {
        return Err(DbError::OutOfRange {
            domain: RangeDomain::IntervalLeading { precision: Some(precision) },
            column: None,
        });
    }
    Ok(())
}

/// The wall-clock reading of a temporal or textual value.
fn local_datetime(value: Value, target: &DataType) -> Result<i64, DbError> {
    match value {
        Value::Timestamp(v) => Ok(v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => Ok(trixdb_core::datetime::local_micros(utc_micros, offset_minutes)),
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
        DataType::Timestamp { precision } => format!("TIMESTAMP({precision})"),
        DataType::TimestampTz { precision } => {
            format!("TIMESTAMP({precision}) WITH TIME ZONE")
        }
        DataType::Time { precision } => format!("TIME({precision})"),
        DataType::IntervalYm { precision } => {
            format!("INTERVAL YEAR({precision}) TO MONTH")
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => format!("INTERVAL DAY({day_precision}) TO SECOND({fraction_precision})"),
        DataType::Date => "DATE".into(),
        DataType::DateOnly => "DATE".into(),
        DataType::Bytes => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
        DataType::Json => "JSON".into(),
        DataType::Uuid => "UUID".into(),
        DataType::Unsigned { bits } => format!("UNSIGNED({bits})"),
        DataType::Enum { .. } => "ENUM".into(),
        DataType::TimestampLtz { precision } => {
            format!("TIMESTAMP({precision}) WITH LOCAL TIME ZONE")
        }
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
        Value::Timestamp(v) => trixdb_core::datetime::timestamp_to_string(*v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => trixdb_core::datetime::timestamp_tz_to_string(*utc_micros, *offset_minutes),
        Value::Time(v) => trixdb_core::datetime::time_to_string(*v),
        Value::IntervalYm(v) => trixdb_core::datetime::interval_ym_to_string(*v),
        Value::IntervalDs(v) => trixdb_core::datetime::interval_ds_to_string(*v),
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
        .ok_or_else(|| DbError::NumericOverflow { operation: "arithmetic".into() })?;
        return Ok(Value::Decimal(result));
    }
    match (left, right) {
        (Value::Int64(a), Value::Int64(b)) => {
            let exact = |r: Option<i64>, wide: fn(Decimal, Decimal) -> Option<Decimal>| {
                r.map(Value::Int64)
                    .or_else(|| wide(Decimal::from(*a), Decimal::from(*b)).map(Value::Decimal))
                    .ok_or_else(|| DbError::NumericOverflow { operation: "arithmetic".into() })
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

    // The Oracle grammar in sqlparser does not yet produce this node for a
    // column, so the mapping is checked directly.
    #[test]
    fn interval_column_types_carry_their_precisions() {
        let interval = |fields, precision| {
            convert_data_type(
                &AstDataType::Interval { fields, precision },
                Dialect::Oracle,
            )
        };
        assert_eq!(
            interval(Some(IntervalFields::YearToMonth), None).unwrap(),
            DataType::IntervalYm { precision: 2 }
        );
        assert_eq!(
            interval(Some(IntervalFields::DayToSecond), Some(3)).unwrap(),
            DataType::IntervalDs {
                day_precision: 2,
                fraction_precision: 3
            }
        );
        assert!(interval(Some(IntervalFields::Year), None).is_err());
        let ym = DataType::IntervalYm { precision: 1 };
        assert!(coerce_value(Value::Varchar("9-11".into()), &ym).is_ok());
        assert!(coerce_value(Value::Varchar("10-0".into()), &ym).is_err());
        let ds = DataType::IntervalDs {
            day_precision: 1,
            fraction_precision: 0,
        };
        assert_eq!(
            coerce_value(Value::Varchar("1 00:00:00.5".into()), &ds).unwrap(),
            Value::IntervalDs(86_401_000_000)
        );
        assert!(coerce_value(Value::Varchar("10 00:00".into()), &ds).is_err());
    }

    #[test]
    fn converts_oracle_ddl_types_and_enforces_varchar_length_ora_12899() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c CLOB)", Dialect::Oracle),
            DataType::Varchar { max_len: None }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c RAW(16))", Dialect::Oracle),
            DataType::Bytes
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NVARCHAR2(20))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(20) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCHAR)", Dialect::Oracle),
            DataType::Varchar { max_len: Some(1) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c BINARY_FLOAT)", Dialect::Oracle),
            DataType::Float64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c BINARY_DOUBLE)", Dialect::Oracle),
            DataType::Float64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c VARCHAR2(5 CHAR))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(5) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c VARCHAR2(5 BYTE))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(5) }
        );
        let err = coerce_value(
            Value::Varchar("toolong".into()),
            &DataType::Varchar { max_len: Some(4) },
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                DbError::ValueTooLong { actual: 7, limit: 4, unit: LengthUnit::Characters, .. }
            ),
            "got {err:?}"
        );
    }
}
