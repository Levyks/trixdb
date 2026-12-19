//! Explicit conversion (`CAST`), the meeting of branches in a common type, and
//! storing a value in a column.

use trixdb_core::{CollationId, DataType, DbError, Decimal, RoundingStrategy, Value};

use super::convert::{self, DateRules, Int, int_value, shown};
use super::json::Json;
use super::temporal::{self, Fields, Kind};
use super::{Class, Env, Level, SqlModes, Ty, coercibility, error};

type Result<T> = std::result::Result<T, DbError>;

/// The largest number of `digits` digits, `scale` of them after the point.
fn decimal_bound(digits: u32, scale: u8) -> Decimal {
    let digits = digits.min(38);
    let nines: Decimal = "9".repeat(digits as usize).parse().unwrap_or_default();
    let unit: Decimal = format!("1e-{scale}").parse().unwrap_or(Decimal::ONE);
    nines * unit
}

/// `value` with the digits of a decimal type, and whether it fits.
fn fit_decimal(value: Decimal, digits: u32, scale: u8) -> (Decimal, bool) {
    let rounded = value
        .round_to_scale(i32::from(scale), RoundingStrategy::MidpointAwayFromZero)
        .unwrap_or(value);
    if !rounded.is_zero() && rounded.adjusted() > digits as i32 - i32::from(scale) {
        let bound = decimal_bound(digits, scale);
        return (
            if value.is_sign_negative() {
                -bound
            } else {
                bound
            },
            false,
        );
    }
    (rounded, true)
}

fn year_of(number: Int, written: bool) -> Option<i64> {
    Some(match number {
        0 if written => 2000,
        0 => 0,
        1..=69 => 2000 + number as i64,
        70..=99 => 1900 + number as i64,
        1901..=2155 => number as i64,
        _ => return None,
    })
}

/// `CAST(value AS to)`.
pub fn cast(value: &Value, from: &Ty, to: &Ty, env: &Env) -> Result<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    Ok(match to.class {
        Class::Int => {
            let Some(number) = convert::to_int(value, from, env)? else {
                return Ok(Value::Null);
            };
            if to.unsigned {
                if number < 0 && from.class == Class::Str {
                    env.warn(
                        1105,
                        "Cast to unsigned converted negative integer to its positive complement",
                    )?;
                }
                int_value(Int::from(number as u64))
            } else {
                if number > Int::from(i64::MAX) && from.class == Class::Str {
                    env.warn(
                        1105,
                        "Cast to signed converted positive out-of-range integer to its negative complement",
                    )?;
                }
                Value::Int64(number as u64 as i64)
            }
        }
        Class::Decimal => {
            let Some(number) = convert::to_decimal(value, from, env)? else {
                return Ok(Value::Null);
            };
            let (number, fits) = fit_decimal(number, to.digits(), to.dec);
            if !fits {
                env.warn(1264, "Out of range value for column 'cast' at row 1")?;
            }
            Value::Decimal(number)
        }
        Class::Double => convert::to_double(value, from, env)?.map_or(Value::Null, Value::Float64),
        Class::Float => match convert::to_double(value, from, env)? {
            Some(number) => {
                let narrow = number as f32;
                if narrow.is_infinite() {
                    return Err(error(1690, "FLOAT value is out of range in 'cast'"));
                }
                Value::Float64(f64::from(narrow))
            }
            None => Value::Null,
        },
        Class::Year => {
            let number = convert::to_int(value, from, env)?.unwrap_or(0);
            match year_of(number, from.is_textual()) {
                Some(year) => Value::Int64(year),
                None => {
                    env.warn(1292, format!("Truncated incorrect YEAR value: '{number}'"))?;
                    Value::Null
                }
            }
        }
        Class::Str => text_cast(value, from, to, env)?,
        Class::Date | Class::DateTime => {
            let Some(fields) = convert::to_datetime(value, from, DateRules::of(env), env)? else {
                return Ok(Value::Null);
            };
            if to.class == Class::Date {
                Fields {
                    kind: Kind::Date,
                    ..fields
                }
                .to_value()
            } else {
                limit_fraction(&fields.as_datetime(env.today()), to.dec, env).to_value()
            }
        }
        Class::Time => match convert::to_time(value, from, env)? {
            Some(fields) => Value::Time(limit_fraction(&fields, to.dec, env).to_time()),
            None => Value::Null,
        },
        Class::Json => Value::Varchar(Json::of(value, from)?.to_string()),
        _ => value.clone(),
    })
}

/// Round to the decimals of a type, or cut when the SQL mode says so.
fn limit_fraction(fields: &Fields, decimals: u8, env: &Env) -> Fields {
    if env.modes.has(SqlModes::TIME_TRUNCATE_FRACTIONAL) {
        fields.truncated(decimals)
    } else {
        fields.rounded(decimals)
    }
}

fn text_cast(value: &Value, from: &Ty, to: &Ty, env: &Env) -> Result<Value> {
    if to.is_binary_text() {
        let mut bytes = convert::to_bytes(value, from).unwrap_or_default();
        if to.len == u32::MAX {
            return Ok(Value::Bytes(bytes));
        }
        let limit = to.len as usize;
        if bytes.len() > limit {
            env.warn(
                1292,
                format!(
                    "Truncated incorrect BINARY({limit}) value: '{}'",
                    shown(&convert::bytes_text(&bytes))
                ),
            )?;
        }
        // BINARY(n) has exactly n bytes.
        bytes.resize(limit, 0);
        return Ok(Value::Bytes(bytes));
    }
    let text = match value {
        Value::Bytes(bytes) if from.class != Class::Bit => match decode(bytes, to, env)? {
            Some(text) => text,
            None => return Ok(Value::Null),
        },
        _ => convert::to_text(value, from).unwrap_or_default(),
    };
    let text = in_charset(text, to);
    if to.len != u32::MAX && text.chars().count() > to.len as usize {
        env.warn(
            1292,
            format!(
                "Truncated incorrect CHAR({}) value: '{}'",
                to.len,
                shown(&text)
            ),
        )?;
        return Ok(Value::Varchar(text.chars().take(to.len as usize).collect()));
    }
    Ok(Value::Varchar(text))
}

/// Bytes read in the character set of `to`; invalid ones give NULL.
fn decode(bytes: &[u8], to: &Ty, env: &Env) -> Result<Option<String>> {
    match to.charset().decode(bytes) {
        Ok(text) => Ok(Some(text)),
        Err(at) => {
            let rest: String = bytes[at.min(bytes.len())..]
                .iter()
                .take(6)
                .map(|byte| format!("\\x{byte:02X}"))
                .collect();
            env.warn(
                1300,
                format!("Invalid {} character string: '{rest}'", to.charset().name()),
            )?;
            Ok(None)
        }
    }
}

/// Text with the characters the target set lacks replaced.
fn in_charset(text: String, to: &Ty) -> String {
    let charset = to.charset();
    if text.is_ascii() || charset.first_missing(&text).is_none() {
        return text;
    }
    text.chars()
        .map(|c| if charset.contains(c) { c } else { '?' })
        .collect()
}

/// `CONVERT(value USING charset)`.
pub fn convert_charset(value: &Value, from: &Ty, to: &Ty, env: &Env) -> Result<Value> {
    Ok(match value {
        Value::Null => Value::Null,
        _ if to.is_binary_text() => {
            Value::Bytes(convert::to_bytes(value, from).unwrap_or_default())
        }
        Value::Bytes(bytes) if from.is_binary_text() => {
            decode(bytes, to, env)?.map_or(Value::Null, Value::Varchar)
        }
        _ => Value::Varchar(in_charset(
            convert::to_text(value, from).unwrap_or_default(),
            to,
        )),
    })
}

/// A branch value in the common type of its call.
pub fn adapt(value: &Value, from: &Ty, to: &Ty, env: &Env) -> Result<Value> {
    if value.is_null() || from.class == to.class && !to.is_textual() {
        return Ok(value.clone());
    }
    Ok(match to.class {
        Class::Str if to.is_binary_text() => {
            Value::Bytes(convert::to_bytes(value, from).unwrap_or_default())
        }
        Class::Str | Class::Enum | Class::Set => match value {
            Value::Varchar(_) if from.is_textual() => value.clone(),
            _ => Value::Varchar(convert::to_text(value, from).unwrap_or_default()),
        },
        Class::Double | Class::Float => {
            convert::to_double(value, from, env)?.map_or(Value::Null, Value::Float64)
        }
        Class::Decimal => {
            convert::to_decimal(value, from, env)?.map_or(Value::Null, Value::Decimal)
        }
        Class::DateTime => convert::to_datetime(value, from, DateRules::fuzzy(), env)?
            .map_or(Value::Null, |f| f.as_datetime(env.today()).to_value()),
        Class::Json => Value::Varchar(Json::of(value, from)?.to_string()),
        _ => value.clone(),
    })
}

/// A column a value is stored in.
pub struct Target<'a> {
    pub name: &'a str,
    pub data_type: &'a DataType,
    pub declared: &'a str,
}

impl Target<'_> {
    fn truncated(&self, env: &Env) -> Result<()> {
        env.warn(
            1265,
            format!(
                "Data truncated for column '{}' at row {}",
                self.name,
                env.row()
            ),
        )
    }

    fn truncated_note(&self, env: &Env) {
        env.note(
            Level::Note,
            1265,
            format!(
                "Data truncated for column '{}' at row {}",
                self.name,
                env.row()
            ),
        );
    }

    fn out_of_range(&self, env: &Env) -> Result<()> {
        if env.strict_write() {
            let domain = match self.data_type {
                DataType::Decimal {
                    precision: Some(precision),
                    scale,
                } => trixdb_core::RangeDomain::Decimal {
                    precision: *precision,
                    scale: *scale,
                },
                _ => trixdb_core::RangeDomain::DeclaredType {
                    declared: self.declared.to_string(),
                },
            };
            return Err(DbError::OutOfRange {
                domain,
                column: Some(self.name.to_string()),
            });
        }
        env.warn(
            1264,
            format!(
                "Out of range value for column '{}' at row {}",
                self.name,
                env.row()
            ),
        )
    }

    fn too_long(&self, env: &Env) -> Result<()> {
        if env.strict_write() {
            return Err(error(
                1406,
                format!(
                    "Data too long for column '{}' at row {}",
                    self.name,
                    env.row()
                ),
            ));
        }
        self.truncated(env)
    }

    fn incorrect(&self, kind: &str, code: u16, text: &str, env: &Env) -> Result<()> {
        env.warn(
            code,
            format!(
                "Incorrect {kind} value: '{}' for column '{}' at row {}",
                shown(text),
                self.name,
                env.row()
            ),
        )
    }

    /// The number in a text that is to be stored in a numeric column.
    fn number(&self, text: &str, kind: &str, env: &Env) -> Result<Decimal> {
        let numeral = convert::numeral(text, true);
        if numeral.text.is_empty() {
            if env.strict_write() {
                return Err(DbError::InvalidNumber {
                    text: text.to_string(),
                });
            }
            self.incorrect(kind, 1366, text, env)?;
            return Ok(Decimal::ZERO);
        }
        if !numeral.whole {
            self.truncated(env)?;
        }
        match trixdb_core::numeric::parse_exact_decimal(numeral.text) {
            Ok(number) => Ok(number),
            Err(_) => match convert::rounded_numeral(numeral.text) {
                Some(number) => Ok(number),
                None => {
                    self.out_of_range(env)?;
                    let sign = if numeral.text.starts_with('-') { -1 } else { 1 };
                    Ok(decimal_bound(38, 0) * Decimal::from(i64::from(sign)))
                }
            },
        }
    }
}

/// The type of a value about to be stored, which came with no type of its own.
fn type_of(value: &Value) -> Ty {
    Ty::of_value(value)
}

/// What a mandatory column without a default holds when nothing is given and
/// the mode lets that pass.
pub fn implicit_default(data_type: &DataType) -> Value {
    match data_type {
        DataType::Int64 | DataType::Year | DataType::Unsigned { .. } | DataType::Bit { .. } => {
            Value::Int64(0)
        }
        DataType::Bool => Value::Bool(false),
        DataType::Decimal { .. } => Value::Decimal(Decimal::ZERO),
        DataType::Float32 | DataType::Float64 => Value::Float64(0.0),
        DataType::Date
        | DataType::DateOnly
        | DataType::Timestamp { .. }
        | DataType::TimestampTz { .. }
        | DataType::TimestampLtz { .. } => Value::Timestamp(trixdb_core::datetime::ZERO_DATETIME),
        DataType::Time { .. } => Value::Time(0),
        DataType::Bytes | DataType::Blob | DataType::Geometry { .. } => Value::Bytes(Vec::new()),
        DataType::Json => Value::Varchar("null".into()),
        DataType::Enum { members } => Value::Varchar(members.first().cloned().unwrap_or_default()),
        DataType::Uuid => Value::Uuid([0; 16]),
        DataType::BinaryDecimal { .. } => Value::Decimal(Decimal::ZERO),
        DataType::Raw { .. } | DataType::LongRaw => Value::Bytes(Vec::new()),
        DataType::Varchar { .. }
        | DataType::Collated { .. }
        | DataType::Text(_)
        | DataType::RowId { .. }
        | DataType::Set { .. }
        | DataType::IntervalYm { .. }
        | DataType::IntervalDs { .. } => Value::Varchar(String::new()),
    }
}

/// The value column `target` holds after `value` is assigned to it. What does
/// not fit is an error in a strict write, and adjusted with a warning in
/// another.
pub fn assign(value: Value, target: &Target<'_>, env: &Env) -> Result<Value> {
    if value.is_null() {
        return Ok(value);
    }
    let quiet = || env.quiet();
    let from = type_of(&value);
    let column = Ty::of_column(target.data_type, target.declared);
    Ok(match target.data_type {
        // These belong to another dialect, whose rules store them.
        DataType::Text(_)
        | DataType::RowId { .. }
        | DataType::BinaryDecimal { .. }
        | DataType::Raw { .. }
        | DataType::LongRaw => value,
        DataType::Int64 | DataType::Unsigned { .. } | DataType::Bool => {
            store_integer(&value, &from, target, env)?
        }
        DataType::Bit { bits } => {
            let number = match &value {
                Value::Varchar(_) | Value::Bytes(_) => {
                    let bytes = convert::to_bytes(&value, &from).unwrap_or_default();
                    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
                    if bytes.len() - start > 8 {
                        target.too_long(env)?;
                        u128::MAX
                    } else {
                        bytes[start..]
                            .iter()
                            .fold(0, |n, b| n << 8 | u128::from(*b))
                    }
                }
                _ => {
                    let number = convert::to_int(&value, &from, env)?.unwrap_or(0);
                    // A negative number has all its upper bits set.
                    u128::from(number as u64)
                }
            };
            let limit = if *bits == 64 {
                u128::from(u64::MAX)
            } else {
                (1 << bits) - 1
            };
            if number > limit {
                target.too_long(env)?;
            }
            int_value(number.min(limit) as Int)
        }
        DataType::Year => store_year(&value, &from, target, env)?,
        DataType::Decimal { .. } => {
            let number = match &value {
                Value::Varchar(text) => target.number(text, "decimal", env)?,
                Value::Bytes(bytes) if from.coercibility != coercibility::LITERAL => {
                    target.number(&convert::bytes_text(bytes), "decimal", env)?
                }
                _ => convert::to_decimal(&value, &from, env)?.unwrap_or_default(),
            };
            let unsigned = target.declared.contains("unsigned");
            if unsigned && number.is_sign_negative() {
                target.out_of_range(env)?;
                return Ok(Value::Decimal(Decimal::ZERO));
            }
            let (stored, fits) = fit_decimal(number, column.digits(), column.dec);
            if !fits {
                target.out_of_range(env)?;
            } else if stored != number {
                target.truncated_note(env);
            }
            trixdb_core::numeric::number_value(stored)
        }
        DataType::Float32 | DataType::Float64 => {
            let number = match &value {
                Value::Varchar(text) => {
                    let numeral = convert::numeral(text, true);
                    if !numeral.whole {
                        target.truncated(env)?;
                    }
                    numeral.text.parse().unwrap_or(0.0)
                }
                _ => convert::to_double(&value, &from, env)?.unwrap_or(0.0),
            };
            store_float(number, target, env)?
        }
        DataType::Collated { max_len, collation } => {
            store_text(&value, &from, *max_len, *collation, target, env)?
        }
        DataType::Bytes | DataType::Blob => {
            let mut bytes = convert::to_bytes(&value, &from).unwrap_or_default();
            let limit = byte_limit(target.declared);
            if bytes.len() > limit {
                let zeros = bytes[limit..].iter().all(|byte| *byte == 0);
                if !zeros || !target.declared.starts_with("binary") {
                    target.too_long(env)?;
                }
                bytes.truncate(limit);
            }
            if target.declared.starts_with("binary") {
                bytes.resize(limit, 0);
            }
            Value::Bytes(bytes)
        }
        DataType::Enum { members } => store_member(&value, &from, members, target, env)?,
        DataType::Set { members } => store_set(&value, &from, members, target, env)?,
        DataType::DateOnly
        | DataType::Date
        | DataType::Timestamp { .. }
        | DataType::TimestampLtz { .. } => store_datetime(&value, &from, target, env)?,
        DataType::Time { precision } => {
            let parsed = convert::to_time(&value, &from, &quiet())?;
            match parsed {
                Some(fields) => {
                    let written = convert::to_text(&value, &from).unwrap_or_default();
                    match &value {
                        Value::Varchar(text) => {
                            let parsed = temporal::parse_time(text);
                            if !parsed.as_ref().is_some_and(|p| !p.truncated) {
                                target.truncated(env)?;
                            } else if parsed
                                .as_ref()
                                .is_some_and(|p| p.fields.to_time().abs() > temporal::MAX_TIME)
                            {
                                target.incorrect("time", 1292, &written, env)?;
                            }
                        }
                        _ if fields.to_time().abs() == temporal::MAX_TIME
                            && Fields::from_time(fields.to_time()).text(0) != written.trim()
                            && !matches!(value, Value::Time(_)) =>
                        {
                            target.out_of_range(env)?;
                        }
                        _ => {}
                    }
                    Value::Time(limit_fraction(&fields, *precision, env).to_time())
                }
                None => {
                    let written = convert::to_text(&value, &from).unwrap_or_default();
                    target.incorrect("time", 1292, &written, env)?;
                    Value::Time(0)
                }
            }
        }
        DataType::Json => match &value {
            Value::Varchar(text) => match Json::parse(text) {
                Ok(json) => Value::Varchar(json.to_string()),
                Err(why) => {
                    return Err(error(
                        3140,
                        format!(
                            "Invalid JSON text: \"{}\" at position {} in value for column '{}'.",
                            why.reason, why.at, target.name
                        ),
                    ));
                }
            },
            Value::Bytes(_) => {
                return Err(error(
                    3144,
                    "Cannot create a JSON value from a string with CHARACTER SET 'binary'.",
                ));
            }
            _ => Value::Varchar(Json::of(&value, &from)?.to_string()),
        },
        DataType::Geometry { shape, srid } => {
            super::geometry::check_stored(&value, *shape, *srid, target.name)?;
            value
        }
        DataType::Uuid => match value {
            Value::Uuid(id) => Value::Uuid(id),
            Value::Varchar(text) => trixdb_core::Uuid::try_parse(&text)
                .map(|id| Value::Uuid(id.into_bytes()))
                .map_err(|_| {
                    DbError::TypeMismatch(format!(
                        "value Varchar({text:?}) does not belong to stored domain Uuid"
                    ))
                })?,
            Value::Bytes(bytes) => {
                let id: [u8; 16] = bytes.as_slice().try_into().map_err(|_| {
                    DbError::TypeMismatch(format!(
                        "value Bytes({}) does not belong to stored domain Uuid",
                        bytes.len()
                    ))
                })?;
                Value::Uuid(id)
            }
            other => {
                return Err(DbError::TypeMismatch(format!(
                    "value {other:?} does not belong to stored domain Uuid"
                )));
            }
        },
        _ => value,
    })
}

/// Bytes a binary or BLOB column holds.
fn byte_limit(declared: &str) -> usize {
    if let Some(len) = declared
        .split(['(', ')'])
        .nth(1)
        .and_then(|len| len.parse().ok())
    {
        return len;
    }
    match declared {
        "tinyblob" => 255,
        "blob" => 65_535,
        "mediumblob" => (1 << 24) - 1,
        "binary" => 1,
        _ => u32::MAX as usize,
    }
}

fn store_integer(value: &Value, from: &Ty, target: &Target<'_>, env: &Env) -> Result<Value> {
    let number: Int = match value {
        Value::Varchar(text) => rounded(target.number(text, "integer", env)?),
        Value::Float64(v) => {
            let whole = v.round_ties_even();
            if whole.abs() < 1e20 {
                whole as Int
            } else if whole > 0.0 {
                Int::MAX
            } else {
                Int::MIN
            }
        }
        Value::Decimal(v) => rounded(*v),
        _ => convert::to_int(value, from, env)?.unwrap_or(0),
    };
    let unsigned = matches!(target.data_type, DataType::Unsigned { .. });
    let bits = match target.declared.split(['(', ' ']).next().unwrap_or("") {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" => 32,
        _ => match target.data_type {
            DataType::Unsigned { bits } => u32::from(*bits),
            DataType::Bool => 8,
            _ => 64,
        },
    };
    let (low, high) = if unsigned {
        (0, (1 << bits) - 1)
    } else {
        (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
    };
    if !(low..=high).contains(&number) {
        target.out_of_range(env)?;
    }
    Ok(int_value(number.clamp(low, high)))
}

fn rounded(value: Decimal) -> Int {
    value
        .round_to_scale(0, RoundingStrategy::MidpointAwayFromZero)
        .and_then(|v| v.to_i128())
        .unwrap_or(if value.is_sign_negative() {
            Int::MIN
        } else {
            Int::MAX
        })
}

fn store_year(value: &Value, from: &Ty, target: &Target<'_>, env: &Env) -> Result<Value> {
    let (number, written) = match value {
        Value::Varchar(text) => {
            let number = rounded(target.number(text, "integer", env)?);
            // '0' to '0000' differ: four digits are a year already.
            let digits = text.trim().len();
            (number, digits < 4)
        }
        Value::Timestamp(_) => {
            let year = convert::fields(value, from).map_or(0, |f| f.year);
            (Int::from(year), false)
        }
        _ => (convert::to_int(value, from, env)?.unwrap_or(0), false),
    };
    Ok(match year_of(number, written) {
        Some(year) => Value::Int64(year),
        None => {
            target.out_of_range(env)?;
            Value::Int64(0)
        }
    })
}

fn store_float(number: f64, target: &Target<'_>, env: &Env) -> Result<Value> {
    let mut number = number;
    if target.declared.contains("unsigned") && number < 0.0 {
        target.out_of_range(env)?;
        return Ok(Value::Float64(0.0));
    }
    // FLOAT(m, d) and DOUBLE(m, d) keep d decimals.
    if let Some((digits, scale)) = target
        .declared
        .split(['(', ')'])
        .nth(1)
        .and_then(|parts| parts.split_once(','))
        && let (Ok(digits), Ok(scale)) = (digits.trim().parse::<i32>(), scale.trim().parse::<i32>())
    {
        let unit = 10f64.powi(scale);
        number = (number * unit).round_ties_even() / unit;
        let limit = 10f64.powi(digits - scale) - 1.0 / unit;
        if number.abs() > limit {
            target.out_of_range(env)?;
            number = limit.copysign(number);
        }
    }
    if *target.data_type == DataType::Float32 {
        let narrow = number as f32;
        if narrow.is_infinite() || number.is_infinite() {
            target.out_of_range(env)?;
            return Ok(Value::Float64(f64::from(f32::MAX).copysign(number)));
        }
        return Ok(Value::Float64(f64::from(narrow)));
    }
    if number.is_infinite() {
        target.out_of_range(env)?;
        return Ok(Value::Float64(f64::MAX.copysign(number)));
    }
    Ok(Value::Float64(number))
}

fn store_text(
    value: &Value,
    from: &Ty,
    max_len: Option<u32>,
    collation: CollationId,
    target: &Target<'_>,
    env: &Env,
) -> Result<Value> {
    let charset = collation.charset();
    let bad = |bytes: &[u8]| -> Result<()> {
        let shown: String = bytes
            .iter()
            .take(6)
            .map(|byte| {
                if byte.is_ascii_graphic() || *byte == b' ' {
                    char::from(*byte).to_string()
                } else {
                    format!("\\x{byte:02X}")
                }
            })
            .collect();
        let more = if bytes.len() > 6 { "..." } else { "" };
        target.incorrect("string", 1366, &format!("{shown}{more}"), env)
    };
    let mut text = match value {
        Value::Bytes(bytes) => match charset.decode(bytes) {
            Ok(text) => text,
            Err(at) => {
                bad(&bytes[at.min(bytes.len())..])?;
                charset.decode(&bytes[..at]).unwrap_or_default()
            }
        },
        _ => convert::to_text(value, from).unwrap_or_default(),
    };
    if let Some(at) = charset.first_missing(&text) {
        bad(&text.as_bytes()[at..])?;
        text = text
            .chars()
            .map(|c| if charset.contains(c) { c } else { '?' })
            .collect();
    }
    let fixed = target.declared.starts_with("char");
    if let Some(limit) = max_len {
        let limit = limit as usize;
        if let Some((at, _)) = text.char_indices().nth(limit) {
            // Only spaces past the end are no loss.
            if text[at..].bytes().all(|byte| byte == b' ') {
                if !fixed {
                    target.truncated_note(env);
                }
            } else {
                target.too_long(env)?;
            }
            text.truncate(at);
        }
    } else {
        let limit = match target.declared {
            "tinytext" => 255,
            "text" => 65_535,
            "mediumtext" => (1 << 24) - 1,
            _ => u32::MAX as usize,
        };
        if charset.byte_len(&text) > limit {
            target.too_long(env)?;
            let mut used = 0;
            text = text
                .chars()
                .take_while(|c| {
                    used += charset.byte_len(c.encode_utf8(&mut [0; 4]));
                    used <= limit
                })
                .collect();
        }
    }
    if fixed {
        text.truncate(text.trim_end_matches(' ').len());
    }
    Ok(Value::Varchar(text))
}

fn store_member(
    value: &Value,
    from: &Ty,
    members: &[String],
    target: &Target<'_>,
    env: &Env,
) -> Result<Value> {
    let by_number = |number: Int| {
        usize::try_from(number - 1)
            .ok()
            .and_then(|at| members.get(at))
    };
    let found = match value {
        Value::Varchar(_) | Value::Bytes(_) => {
            let text = convert::to_text(value, from).unwrap_or_default();
            let text = text.trim_end_matches(' ');
            members
                .iter()
                .find(|member| {
                    CollationId::UTF8MB4_0900_AI_CI
                        .compare(member, text)
                        .is_eq()
                })
                .or_else(|| by_number(text.parse().ok()?))
        }
        _ => by_number(convert::to_int(value, from, env)?.unwrap_or(0)),
    };
    Ok(Value::Varchar(match found {
        Some(member) => member.clone(),
        None => {
            target.truncated(env)?;
            String::new()
        }
    }))
}

fn store_set(
    value: &Value,
    from: &Ty,
    members: &[String],
    target: &Target<'_>,
    env: &Env,
) -> Result<Value> {
    let all: u64 = if members.len() >= 64 {
        u64::MAX
    } else {
        (1 << members.len()) - 1
    };
    let mut lost = false;
    let mut bits = 0u64;
    match value {
        Value::Varchar(_) | Value::Bytes(_) => {
            let text = convert::to_text(value, from).unwrap_or_default();
            for name in text.split(',').filter(|_| !text.is_empty()) {
                let name = name.trim_end_matches(' ');
                match members.iter().position(|member| {
                    CollationId::UTF8MB4_0900_AI_CI
                        .compare(member, name)
                        .is_eq()
                }) {
                    Some(at) => bits |= 1 << at,
                    None => lost = true,
                }
            }
            if lost && let Ok(number) = text.trim().parse::<u64>() {
                (bits, lost) = (number, false);
            }
        }
        _ => bits = convert::to_int(value, from, env)?.unwrap_or(0) as u64,
    }
    if lost || bits & !all != 0 {
        target.truncated(env)?;
    }
    let chosen: Vec<&str> = members
        .iter()
        .enumerate()
        .filter(|(at, _)| bits >> at & 1 == 1)
        .map(|(_, member)| member.as_str())
        .collect();
    Ok(Value::Varchar(chosen.join(",")))
}

fn store_datetime(value: &Value, from: &Ty, target: &Target<'_>, env: &Env) -> Result<Value> {
    let (kind, name, decimals) = match target.data_type {
        DataType::Timestamp { precision } | DataType::TimestampLtz { precision } => {
            (Kind::DateTime, "datetime", *precision)
        }
        _ => (Kind::Date, "date", 0),
    };
    let instant = matches!(target.data_type, DataType::TimestampLtz { .. });
    let quiet = env.quiet();
    let written = || convert::to_text(value, from).unwrap_or_default();
    let refused = || -> Result<Value> {
        target.incorrect(name, 1292, &written(), env)?;
        Ok(Fields {
            kind,
            ..Fields::ZERO
        }
        .to_value())
    };
    // Zero parts are checked below, by what the mode makes of them.
    let rules = DateRules {
        invalid_dates: DateRules::of(env).invalid_dates,
        ..DateRules::fuzzy()
    };
    let Some(fields) = convert::to_datetime(value, from, rules, &quiet)? else {
        return refused();
    };
    if let Value::Varchar(text) = value
        && temporal::parse_datetime(text).is_some_and(|parsed| parsed.truncated)
    {
        target.truncated(env)?;
    }
    let modes = DateRules::of(env);
    if fields.is_zero_date() && modes.no_zero_date && fields.time_of_day() == 0
        || !fields.is_zero_date() && fields.has_zero_part() && (modes.no_zero_in_date || instant)
    {
        return refused();
    }
    if kind == Kind::Date {
        if fields.time_of_day() != 0 {
            env.note(
                Level::Note,
                1292,
                format!(
                    "Incorrect date value: '{}' for column '{}' at row {}",
                    shown(&written()),
                    target.name,
                    env.row()
                ),
            );
        }
        return Ok(Fields { kind, ..fields }.to_value());
    }
    let fields = limit_fraction(&fields.as_datetime(env.today()), decimals, env);
    if !instant || fields.is_zero_date() {
        return Ok(fields.to_value());
    }
    let (utc, skipped) = env.to_utc(fields.to_micros());
    if skipped || !(temporal::SECOND..2_147_483_648 * temporal::SECOND).contains(&utc) {
        return refused();
    }
    Ok(Value::Timestamp(utc))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::mysql::{Diagnostics, Zone};

    fn store(
        value: Value,
        data_type: DataType,
        declared: &str,
        strict: bool,
    ) -> (Result<Value>, u64) {
        let diagnostics = Arc::new(Diagnostics::default());
        let env = Env::new(
            Arc::default(),
            Zone::Offset(0),
            0,
            Arc::clone(&diagnostics),
            Arc::default(),
        );
        env.set_strict_write(strict);
        let target = Target {
            name: "c",
            data_type: &data_type,
            declared,
        };
        (assign(value, &target, &env), diagnostics.total())
    }

    fn text(value: &str) -> Value {
        Value::Varchar(value.to_string())
    }

    fn code(result: Result<Value>) -> u16 {
        match result {
            Err(DbError::Evaluator(fault)) => fault.code,
            Err(DbError::OutOfRange { .. }) => 1264,
            Err(DbError::InvalidNumber { .. }) => 1366,
            Err(DbError::DivisionByZero) => 1365,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn strict_writes_refuse_what_others_adjust() {
        let tiny = || (DataType::Int64, "tinyint");
        let (data_type, declared) = tiny();
        assert_eq!(
            code(store(Value::Int64(300), data_type, declared, true).0),
            1264
        );
        let (data_type, declared) = tiny();
        let (value, warnings) = store(Value::Int64(300), data_type, declared, false);
        assert_eq!((value.unwrap(), warnings), (Value::Int64(127), 1));
        let (data_type, declared) = tiny();
        assert_eq!(code(store(text("abc"), data_type, declared, true).0), 1366);
        let (data_type, declared) = tiny();
        assert_eq!(code(store(text("1x"), data_type, declared, true).0), 1265);
        assert_eq!(
            code(store(text("abc"), DataType::DateOnly, "date", true).0),
            1292
        );
        assert_eq!(
            code(store(text("2024-02-30"), DataType::DateOnly, "date", true).0),
            1292
        );
        let words = DataType::Collated {
            max_len: Some(2),
            collation: CollationId::UTF8MB4_0900_AI_CI,
        };
        assert_eq!(
            code(store(text("abc"), words.clone(), "varchar(2)", true).0),
            1406
        );
        assert_eq!(
            store(text("abc"), words, "varchar(2)", false).0.unwrap(),
            text("ab")
        );
    }

    #[test]
    fn members_are_found_by_name_and_number() {
        let members = vec!["small".to_string(), "large".to_string()];
        let kind = || DataType::Enum {
            members: members.clone(),
        };
        assert_eq!(
            store(text("LARGE"), kind(), "", true).0.unwrap(),
            text("large")
        );
        assert_eq!(
            store(Value::Int64(1), kind(), "", true).0.unwrap(),
            text("small")
        );
        assert_eq!(code(store(text("huge"), kind(), "", true).0), 1265);
        let set = || DataType::Set {
            members: members.clone(),
        };
        assert_eq!(
            store(text("large,small,large"), set(), "", true).0.unwrap(),
            text("small,large")
        );
        assert_eq!(
            store(Value::Int64(3), set(), "", true).0.unwrap(),
            text("small,large")
        );
    }
}
