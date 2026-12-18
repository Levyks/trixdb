//! The implicit conversions between MySQL types, and the texts of numbers.

use trixdb_core::{Decimal, RoundingStrategy, Value};

use super::json::{Json, json_text};
use super::temporal::{self, Fields, Kind};
use super::{Class, Env, NOT_FIXED, Ty};
use trixdb_core::DbError;

type Result<T> = std::result::Result<T, DbError>;

/// The shortest text of a double, in MySQL's choice of notation: a point
/// within fifteen places, an exponent beyond.
pub fn double_text(value: f64) -> String {
    digits_text(&format!("{value:e}"))
}

/// The text of a `FLOAT`: six significant digits.
pub fn float_text(value: f64) -> String {
    digits_text(&format!("{value:.5e}"))
}

/// Lay out `d.ddde±n`.
fn digits_text(scientific: &str) -> String {
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((scientific, "0"));
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        // Negative zero keeps its sign in the text protocol.
        return format!("{sign}0");
    }
    let point = exponent + 1;
    if !(-14..=15).contains(&point) {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        return format!("{sign}{first}{dot}{rest}e{exponent}");
    }
    let body = if point <= 0 {
        format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
    } else if digits.len() <= point as usize {
        format!("{digits}{}", "0".repeat(point as usize - digits.len()))
    } else {
        let (whole, rest) = digits.split_at(point as usize);
        format!("{whole}.{rest}")
    };
    format!("{sign}{body}")
}

/// A decimal with exactly `scale` digits after the point.
pub fn decimal_text(value: &Decimal, scale: u8) -> String {
    let rounded = value
        .round_to_scale(i32::from(scale), RoundingStrategy::MidpointAwayFromZero)
        .unwrap_or(*value);
    let mut text = rounded.to_string();
    if text.contains(['e', 'E']) {
        return text;
    }
    let have = text.split_once('.').map_or(0, |(_, rest)| rest.len());
    let scale = usize::from(scale);
    if have < scale {
        if have == 0 {
            text.push('.');
        }
        text.push_str(&"0".repeat(scale - have));
    }
    text
}

/// A number at the start of a text, and whether all of the text is it.
pub struct Numeral<'a> {
    pub text: &'a str,
    pub whole: bool,
}

/// The longest prefix that is a number, white space around it allowed.
pub fn numeral(text: &str, exponent: bool) -> Numeral<'_> {
    let trimmed = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let bytes = trimmed.as_bytes();
    let mut at = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits = |from: usize| {
        bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let whole = digits(at);
    let mut end = at + whole;
    let mut any = whole > 0;
    if bytes.get(end) == Some(&b'.') {
        let fraction = digits(end + 1);
        if any || fraction > 0 {
            any = true;
            end += 1 + fraction;
        }
    }
    if !any {
        at = 0;
        end = 0;
    }
    let _ = at;
    if exponent && any && matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let power = digits(end + 1 + sign);
        if power > 0 {
            end += 1 + sign + power;
        }
    }
    let rest = &trimmed[end..];
    Numeral {
        text: &trimmed[..end],
        whole: any && rest.bytes().all(|b| b.is_ascii_whitespace()),
    }
}

/// Text quoted in a message is cut, and bytes are shown in hex.
pub fn shown(text: &str) -> String {
    text.chars().take(128).collect()
}

fn truncated(env: &Env, kind: &str, text: &str) -> Result<()> {
    env.warn(
        1292,
        format!("Truncated incorrect {kind} value: '{}'", shown(text)),
    )
}

/// Bytes read as text where a string is wanted; invalid bytes are replaced.
pub fn bytes_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

fn bits_value(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// Whether a binary literal stands for a number: hexadecimal and bit literals
/// do where a number is wanted.
pub fn is_number_like_bytes(value: &Value, ty: &Ty) -> bool {
    matches!(value, Value::Bytes(_)) && ty.coercibility == super::coercibility::LITERAL
}

/// Text of a value of type `ty`. `None` for NULL.
pub fn to_text(value: &Value, ty: &Ty) -> Option<String> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(flag) => i64::from(*flag).to_string(),
        Value::Int64(v) if ty.class == Class::Bit => bytes_text(&bit_bytes(*v as u64, ty)),
        Value::Int64(v) if ty.class == Class::Year => format!("{v:04}"),
        Value::Int64(v) if ty.class == Class::Decimal && ty.dec != NOT_FIXED && ty.dec > 0 => {
            decimal_text(&Decimal::from(*v), ty.dec)
        }
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) if ty.class == Class::Float => float_text(*v),
        Value::Float64(v) => double_text(*v),
        Value::Decimal(v) if ty.class == Class::Bit => {
            bytes_text(&bit_bytes(v.to_u64().unwrap_or(0), ty))
        }
        Value::Decimal(v) if ty.class == Class::Decimal && ty.dec == NOT_FIXED => {
            v.normalize().to_string()
        }
        Value::Decimal(v) if ty.class == Class::Decimal => decimal_text(v, ty.dec),
        Value::Decimal(v) => v.to_string(),
        Value::Varchar(text) if ty.class == Class::Json => json_text(text),
        Value::Varchar(text) => text.clone(),
        Value::Bytes(bytes) => bytes_text(bytes),
        Value::Timestamp(_) | Value::TimestampTz { .. } | Value::Time(_) => {
            fields(value, ty)?.text(ty.dec.min(6))
        }
        Value::Uuid(id) => trixdb_core::Uuid::from_bytes(*id).to_string(),
        Value::IntervalYm(_) | Value::IntervalDs(_) => crate::value::value_to_display_string(value),
    })
}

/// The bytes a BIT value is sent as.
pub fn bit_bytes(value: u64, ty: &Ty) -> Vec<u8> {
    let width = (ty.len.clamp(1, 64) as usize).div_ceil(8);
    value.to_be_bytes()[8 - width..].to_vec()
}

/// The bytes of a value, in the character set of its type.
pub fn to_bytes(value: &Value, ty: &Ty) -> Option<Vec<u8>> {
    Some(match value {
        Value::Bytes(bytes) => bytes.clone(),
        Value::Uuid(id) => id.to_vec(),
        Value::Int64(v) if ty.class == Class::Bit => bit_bytes(*v as u64, ty),
        Value::Decimal(v) if ty.class == Class::Bit => bit_bytes(v.to_u64().unwrap_or(0), ty),
        _ => {
            let text = to_text(value, ty)?;
            if ty.is_textual() {
                ty.charset().encode(&text).0
            } else {
                text.into_bytes()
            }
        }
    })
}

/// The temporal fields of a value whose type is temporal.
pub fn fields(value: &Value, ty: &Ty) -> Option<Fields> {
    let kind = match ty.class {
        Class::Date => Kind::Date,
        Class::Time => Kind::Time,
        _ => Kind::DateTime,
    };
    Fields::of(value, kind)
}

pub fn to_double(value: &Value, ty: &Ty, env: &Env) -> Result<Option<f64>> {
    Ok(Some(match value {
        Value::Null => return Ok(None),
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Int64(v) => *v as f64,
        Value::Float64(v) => *v,
        Value::Decimal(v) => v.to_f64(),
        Value::Varchar(text) if ty.class == Class::Json => match Json::parse(text).ok() {
            Some(json) => return json.to_double(env).map(Some),
            None => 0.0,
        },
        Value::Varchar(text) => return text_to_double(text, env).map(Some),
        Value::Bytes(bytes) if is_number_like_bytes(value, ty) => bits_value(bytes) as f64,
        Value::Bytes(bytes) => return text_to_double(&bytes_text(bytes), env).map(Some),
        _ => match fields(value, ty) {
            Some(f) => {
                let whole = f.as_integer() as f64;
                let fraction = f.micros as f64 / 1e6;
                if whole < 0.0 || f.negative {
                    whole - fraction
                } else {
                    whole + fraction
                }
            }
            None => 0.0,
        },
    }))
}

pub fn text_to_double(text: &str, env: &Env) -> Result<f64> {
    let numeral = numeral(text, true);
    if numeral.text.is_empty() && env.strict_write() {
        return Err(DbError::InvalidNumber {
            text: text.to_string(),
        });
    }
    let value: f64 = numeral.text.parse().unwrap_or(0.0);
    if value.is_infinite() {
        truncated(env, "DOUBLE", text)?;
        return Ok(f64::MAX.copysign(value));
    }
    if !numeral.whole {
        truncated(env, "DOUBLE", text)?;
    }
    Ok(value)
}

/// An integer that is either a `BIGINT` or a `BIGINT UNSIGNED`.
pub type Int = i128;

/// The integer of a value, rounded as MySQL rounds each type.
pub fn to_int(value: &Value, ty: &Ty, env: &Env) -> Result<Option<Int>> {
    Ok(Some(match value {
        Value::Null => return Ok(None),
        Value::Bool(flag) => Int::from(*flag),
        Value::Int64(v) => Int::from(*v),
        Value::Float64(v) => double_to_int(*v, env)?,
        Value::Decimal(v) => decimal_to_int(v, env)?,
        Value::Varchar(text) if ty.class == Class::Json => match Json::parse(text).ok() {
            Some(json) => return json.to_int(env).map(Some),
            None => 0,
        },
        Value::Varchar(text) => return text_to_int(text, env).map(Some),
        Value::Bytes(bytes) if is_number_like_bytes(value, ty) => Int::from(bits_value(bytes)),
        Value::Bytes(bytes) => return text_to_int(&bytes_text(bytes), env).map(Some),
        _ => match fields(value, ty) {
            Some(f) => Int::from(f.rounded(0).as_integer()),
            None => 0,
        },
    }))
}

pub fn double_to_int(value: f64, env: &Env) -> Result<Int> {
    let rounded = value.round_ties_even();
    if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&rounded) {
        truncated(env, "INTEGER", &double_text(value))?;
        return Ok(if rounded < 0.0 {
            Int::from(i64::MIN)
        } else {
            Int::from(i64::MAX)
        });
    }
    Ok(rounded as Int)
}

pub fn decimal_to_int(value: &Decimal, env: &Env) -> Result<Int> {
    let rounded = value
        .round_to_scale(0, RoundingStrategy::MidpointAwayFromZero)
        .unwrap_or(*value);
    match rounded.to_i128() {
        Some(v) if (Int::from(i64::MIN)..=Int::from(u64::MAX)).contains(&v) => Ok(v),
        _ => {
            truncated(env, "DECIMAL", &value.to_string())?;
            Ok(if value.is_sign_negative() {
                Int::from(i64::MIN)
            } else {
                Int::from(i64::MAX)
            })
        }
    }
}

/// The integer at the start of a text. A fraction or exponent is left over.
pub fn text_to_int(text: &str, env: &Env) -> Result<Int> {
    let trimmed = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let sign = usize::from(trimmed.starts_with(['+', '-']));
    let digits = trimmed[sign..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let end = if digits == 0 { 0 } else { sign + digits };
    let rest = &trimmed[end..];
    let mut value: Int = match trimmed[..end].parse() {
        Ok(value) => value,
        Err(_) if end > 0 && trimmed.starts_with('-') => Int::MIN,
        Err(_) if end > 0 => Int::MAX,
        Err(_) => 0,
    };
    let clamped = value.clamp(Int::from(i64::MIN), Int::from(u64::MAX));
    if clamped != value || digits == 0 || !rest.bytes().all(|b| b.is_ascii_whitespace()) {
        value = clamped;
        truncated(env, "INTEGER", text)?;
    }
    Ok(value)
}

pub fn to_decimal(value: &Value, ty: &Ty, env: &Env) -> Result<Option<Decimal>> {
    Ok(Some(match value {
        Value::Null => return Ok(None),
        Value::Bool(flag) => Decimal::from(i64::from(*flag)),
        Value::Int64(v) => Decimal::from(*v),
        Value::Decimal(v) => *v,
        Value::Float64(v) => double_to_decimal(*v, env)?,
        Value::Varchar(text) if ty.class == Class::Json => match Json::parse(text).ok() {
            Some(json) => return json.to_decimal(env).map(Some),
            None => Decimal::ZERO,
        },
        Value::Varchar(text) => return text_to_decimal(text, env).map(Some),
        Value::Bytes(bytes) if is_number_like_bytes(value, ty) => Decimal::from(bits_value(bytes)),
        Value::Bytes(bytes) => return text_to_decimal(&bytes_text(bytes), env).map(Some),
        _ => match fields(value, ty) {
            Some(f) => {
                let whole = Decimal::from(f.as_integer());
                let fraction = Decimal::new(f.micros, 6);
                if f.negative {
                    whole - fraction
                } else {
                    whole + fraction
                }
            }
            None => Decimal::ZERO,
        },
    }))
}

/// The largest decimal MySQL holds, as far as this engine carries digits.
fn decimal_limit(negative: bool) -> Decimal {
    let limit: Decimal = "9".repeat(38).parse().unwrap_or_default();
    if negative { -limit } else { limit }
}

pub fn double_to_decimal(value: f64, env: &Env) -> Result<Decimal> {
    let text = double_text(value);
    match trixdb_core::numeric::parse_exact_decimal(&text) {
        Ok(number) => Ok(number),
        Err(_) => {
            truncated(env, "DECIMAL", &text)?;
            Ok(decimal_limit(value < 0.0))
        }
    }
}

pub fn text_to_decimal(text: &str, env: &Env) -> Result<Decimal> {
    let numeral = numeral(text, true);
    if numeral.text.is_empty() && env.strict_write() {
        return Err(DbError::InvalidNumber {
            text: text.to_string(),
        });
    }
    if !numeral.whole {
        truncated(env, "DECIMAL", text)?;
    }
    if numeral.text.is_empty() {
        return Ok(Decimal::ZERO);
    }
    if let Ok(number) = trixdb_core::numeric::parse_exact_decimal(numeral.text) {
        return Ok(number);
    }
    // More digits than fit: keep the leading ones.
    let cut: f64 = numeral.text.parse().unwrap_or(0.0);
    match rounded_numeral(numeral.text) {
        Some(number) => Ok(number),
        None => {
            truncated(env, "DECIMAL", text)?;
            Ok(decimal_limit(cut < 0.0))
        }
    }
}

/// A numeral of too many digits, cut to the ones a number holds.
pub fn rounded_numeral(text: &str) -> Option<Decimal> {
    let (whole, fraction) = text.split_once('.')?;
    if fraction.contains(['e', 'E']) {
        return None;
    }
    let digits = whole.trim_start_matches(['-', '+']).trim_start_matches('0');
    let keep = 38usize.checked_sub(digits.len())?;
    let shifted = format!("{whole}.{}", &fraction[..keep.min(fraction.len())]);
    trixdb_core::numeric::parse_exact_decimal(&shifted).ok()
}

/// The truth of a value.
pub fn to_truth(value: &Value, ty: &Ty, env: &Env) -> Result<Option<bool>> {
    Ok(match value {
        Value::Null => None,
        Value::Bool(flag) => Some(*flag),
        Value::Int64(v) => Some(*v != 0),
        Value::Decimal(v) => Some(!v.is_zero()),
        _ => to_double(value, ty, env)?.map(|v| v != 0.0),
    })
}

/// How strictly a date is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRules {
    /// Refuse `0000-00-00`.
    pub no_zero_date: bool,
    /// Refuse a zero month or day.
    pub no_zero_in_date: bool,
    /// Accept day 31 in every month.
    pub invalid_dates: bool,
}

impl DateRules {
    /// The rules of the session's SQL mode, as stores and casts apply them.
    pub fn of(env: &Env) -> Self {
        use super::SqlModes;
        Self {
            no_zero_date: env.modes.has(SqlModes::NO_ZERO_DATE),
            no_zero_in_date: env.modes.has(SqlModes::NO_ZERO_IN_DATE),
            invalid_dates: env.modes.has(SqlModes::ALLOW_INVALID_DATES),
        }
    }

    /// The rules of a function that takes a date apart.
    pub fn fuzzy() -> Self {
        Self {
            no_zero_date: false,
            no_zero_in_date: false,
            invalid_dates: false,
        }
    }

    pub fn accepts(self, fields: &Fields) -> bool {
        if fields.is_zero_date() {
            return !self.no_zero_date;
        }
        if fields.has_zero_part() {
            return !self.no_zero_in_date;
        }
        self.invalid_dates || fields.day <= temporal::days_in_month(fields.year, fields.month)
    }
}

/// A value read as a date or datetime; `None` with a warning when it is none.
pub fn to_datetime(value: &Value, ty: &Ty, rules: DateRules, env: &Env) -> Result<Option<Fields>> {
    let incorrect = |text: &str| -> Result<Option<Fields>> {
        env.warn(1292, format!("Incorrect datetime value: '{}'", shown(text)))?;
        Ok(None)
    };
    let from_text = |text: &str| -> Result<Option<Fields>> {
        let Some(parsed) = temporal::parse_datetime(text) else {
            return incorrect(text);
        };
        if !rules.accepts(&parsed.fields) {
            return incorrect(text);
        }
        if parsed.truncated {
            truncated(env, "datetime", text)?;
        }
        Ok(Some(match parsed.offset {
            Some(minutes) if !parsed.fields.has_zero_part() => {
                let utc = parsed.fields.to_micros() - minutes * 60 * temporal::SECOND;
                Fields::from_micros(env.to_local(utc), Kind::DateTime)
            }
            _ => parsed.fields,
        }))
    };
    match value {
        Value::Null => Ok(None),
        Value::Varchar(text) if ty.class == Class::Json => {
            match Json::parse(text).ok().map(Json::into_text) {
                Some(text) => from_text(&text),
                None => incorrect(text),
            }
        }
        Value::Varchar(text) => from_text(text),
        Value::Bytes(bytes) if !is_number_like_bytes(value, ty) => from_text(&bytes_text(bytes)),
        Value::Timestamp(_) | Value::TimestampTz { .. } => {
            let fields = fields(value, ty);
            match fields {
                Some(fields) if !rules.accepts(&fields) => incorrect(&fields.text(ty.dec.min(6))),
                fields => Ok(fields),
            }
        }
        Value::Time(_) => Ok(fields(value, ty).map(|time| time.as_datetime(env.today()))),
        _ => {
            let Some(number) = to_decimal(value, ty, env)? else {
                return Ok(None);
            };
            let whole = number.trunc().to_i64().unwrap_or(-1);
            let Some(fields) = temporal::datetime_of_number(whole).filter(|f| rules.accepts(f))
            else {
                return incorrect(&to_text(value, ty).unwrap_or_default());
            };
            let micros = (number.fract() * Decimal::from(1_000_000i64))
                .round_to_scale(0, RoundingStrategy::MidpointAwayFromZero)
                .and_then(|n| n.to_i64())
                .unwrap_or(0);
            Ok(Some(Fields { micros, ..fields }))
        }
    }
}

/// A value read as a time of day; `None` with a warning when it is none.
pub fn to_time(value: &Value, ty: &Ty, env: &Env) -> Result<Option<Fields>> {
    let incorrect = |text: &str| -> Result<Option<Fields>> {
        env.warn(
            1292,
            format!("Truncated incorrect time value: '{}'", shown(text)),
        )?;
        Ok(None)
    };
    let clamp = |fields: Fields, text: &dyn Fn() -> String| -> Result<Option<Fields>> {
        let micros = fields.to_time();
        if micros.abs() > temporal::MAX_TIME {
            incorrect(&text())?;
            return Ok(Some(Fields::from_time(
                temporal::MAX_TIME * micros.signum(),
            )));
        }
        Ok(Some(fields))
    };
    let from_text = |text: &str| -> Result<Option<Fields>> {
        let Some(parsed) = temporal::parse_time(text) else {
            return incorrect(text);
        };
        if parsed.truncated {
            incorrect(text)?;
        }
        clamp(parsed.fields, &|| text.to_string())
    };
    match value {
        Value::Null => Ok(None),
        Value::Time(_) => Ok(fields(value, ty)),
        Value::Timestamp(_) | Value::TimestampTz { .. } => Ok(fields(value, ty).map(|f| Fields {
            kind: Kind::Time,
            year: 0,
            month: 0,
            day: 0,
            ..f
        })),
        Value::Varchar(text) if ty.class == Class::Json => {
            match Json::parse(text).ok().map(Json::into_text) {
                Some(text) => from_text(&text),
                None => incorrect(text),
            }
        }
        Value::Varchar(text) => from_text(text),
        Value::Bytes(bytes) if !is_number_like_bytes(value, ty) => from_text(&bytes_text(bytes)),
        _ => {
            let Some(number) = to_decimal(value, ty, env)? else {
                return Ok(None);
            };
            let shown = || to_text(value, ty).unwrap_or_default();
            let whole = number.trunc().to_i64().unwrap_or(i64::MAX);
            let Some(fields) = temporal::time_of_number(whole) else {
                let limit = temporal::MAX_TIME * if number.is_sign_negative() { -1 } else { 1 };
                incorrect(&shown())?;
                return Ok((whole.abs() > 8_385_959).then(|| Fields::from_time(limit)));
            };
            let micros = (number.fract() * Decimal::from(1_000_000i64))
                .round_to_scale(0, RoundingStrategy::MidpointAwayFromZero)
                .and_then(|n| n.to_i64())
                .unwrap_or(0)
                .abs();
            clamp(
                Fields {
                    micros,
                    negative: number.is_sign_negative(),
                    ..fields
                },
                &shown,
            )
        }
    }
}

/// An integer as a value: a small one, or a decimal beyond `i64`.
pub fn int_value(value: Int) -> Value {
    i64::try_from(value).map_or_else(
        |_| Value::Decimal(Decimal::from(u64::try_from(value).unwrap_or(u64::MAX))),
        Value::Int64,
    )
}

/// The value of text under a type that may be binary.
pub fn text_value(text: String, ty: &Ty) -> Value {
    if ty.is_binary_text() {
        Value::Bytes(text.into_bytes())
    } else {
        Value::Varchar(text)
    }
}

/// A floating-point result rounded to a fixed number of decimals.
pub fn fixed_double(value: f64, ty: &Ty) -> f64 {
    if ty.dec >= NOT_FIXED {
        value
    } else {
        let unit = 10f64.powi(i32::from(ty.dec));
        let scaled = value * unit;
        if scaled.is_finite() {
            scaled.round_ties_even() / unit
        } else {
            value
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconstrained_number_does_not_pad_like_declared_decimal() {
        let value = Value::Decimal("1.20".parse().unwrap());
        let number = Ty::of_column(
            &trixdb_core::DataType::Decimal {
                precision: None,
                scale: None,
            },
            "number",
        );
        let decimal = Ty::of_column(
            &trixdb_core::DataType::Decimal {
                precision: Some(8),
                scale: Some(4),
            },
            "decimal(8,4)",
        );
        assert_eq!(to_text(&value, &number).as_deref(), Some("1.2"));
        assert_eq!(to_text(&value, &decimal).as_deref(), Some("1.2000"));
    }

    #[test]
    fn doubles_print_as_the_server_prints_them() {
        for (value, text) in [
            (1.5, "1.5"),
            (1e15, "1e15"),
            (1e14, "100000000000000"),
            (1e-15, "0.000000000000001"),
            (1e-16, "1e-16"),
            (0.1 + 0.2, "0.30000000000000004"),
            (2.0 / 3.0, "0.6666666666666666"),
            (-1234.5, "-1234.5"),
            (0.0, "0"),
        ] {
            assert_eq!(double_text(value), text);
        }
        assert_eq!(float_text(f64::from(123_456.789_f32)), "123457");
        assert_eq!(float_text(f64::from(1.1_f32)), "1.1");
    }

    #[test]
    fn numerals_stop_at_the_first_foreign_character() {
        let read = |text: &str| {
            let numeral = numeral(text, true);
            (numeral.text.to_string(), numeral.whole)
        };
        assert_eq!(read(" 12.5e3abc"), ("12.5e3".into(), false));
        assert_eq!(read("1e"), ("1".into(), false));
        assert_eq!(read(".5 "), (".5".into(), true));
        assert_eq!(read("abc"), (String::new(), false));
        assert_eq!(read("-"), (String::new(), false));
    }
}
