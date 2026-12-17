//! Oracle scalar, datetime, conversion and regular-expression builtins.
//!
//! Format models cover the English-language NLS elements. An element outside
//! the implemented set is rejected rather than passed through as text.

use std::cell::RefCell;

use crate::value::{NumericOp, numeric_binary, value_to_display_string};
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, NaiveDateTime, Timelike};
use regex::{Regex, RegexBuilder};
use trixdb_core::{DbError, Decimal, FunctionFault, RoundingStrategy, Row, Value};

use super::coerce::{value_to_i64, value_to_timestamp_micros};
use super::{ExprList, OracleFunc};

fn fault(fault: FunctionFault) -> DbError {
    DbError::Function(fault)
}

fn datetime(micros: i64) -> Result<NaiveDateTime, DbError> {
    DateTime::from_timestamp_micros(micros)
        .map(|dt| dt.naive_utc())
        .ok_or_else(|| fault(FunctionFault::YearOutOfRange))
}

fn micros(dt: NaiveDateTime) -> Value {
    Value::Timestamp(dt.and_utc().timestamp_micros())
}

pub(super) fn eval(
    func: OracleFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let values = args
        .iter()
        .map(|arg| arg.eval_ctx(row, ctx))
        .collect::<Result<Vec<_>, _>>()?;
    // LNNVL and NANVL inspect NULL or unknown inputs themselves.
    match func {
        OracleFunc::SysGuid => {
            return Ok(Value::Bytes(
                trixdb_core::Uuid::new_v4().as_bytes().to_vec(),
            ));
        }
        OracleFunc::Lnnvl => return Ok(Value::Bool(values[0].truthy() != Some(true))),
        OracleFunc::RowidEnc => return rowid_encode(&values),
        OracleFunc::AtTimeZone => return at_time_zone(&values),
        OracleFunc::RowidDec => return rowid_decode(&values),
        OracleFunc::RowidToChar => return rowid_to_char(&values),
        OracleFunc::CharToRowid => return char_to_rowid(&values),
        OracleFunc::RegexpReplace => return regexp_replace(&values),
        // NULL optional arguments take their defaults.
        OracleFunc::RegexpSubstr | OracleFunc::RegexpInstr
            if !values[0].is_null() && !values[1].is_null() =>
        {
            return regexp_locate(&values, func == OracleFunc::RegexpInstr);
        }
        _ => {}
    }
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    match func {
        OracleFunc::SysGuid
        | OracleFunc::Lnnvl
        | OracleFunc::RegexpReplace
        | OracleFunc::RowidEnc
        | OracleFunc::RowidDec
        | OracleFunc::RowidToChar
        | OracleFunc::CharToRowid
        | OracleFunc::AtTimeZone => {
            unreachable!("handled above")
        }
        OracleFunc::MonthsBetween => months_between(&values),
        OracleFunc::NumToDsInterval => num_to_interval(&values, true),
        OracleFunc::NumToYmInterval => num_to_interval(&values, false),
        OracleFunc::ToClob => Ok(Value::Varchar(value_to_display_string(&values[0]))),
        OracleFunc::NextDay => next_day(&values),
        OracleFunc::Translate => translate(&values),
        OracleFunc::RegexpLike => {
            let regex = compile(&text(&values[1])?, &optional_text(&values, 2)?)?;
            Ok(Value::Bool(regex.is_match(&text(&values[0])?)))
        }
        OracleFunc::RegexpSubstr => regexp_locate(&values, false),
        OracleFunc::RegexpInstr => regexp_locate(&values, true),
        OracleFunc::RegexpCount => {
            let source = text(&values[0])?;
            let regex = compile(&text(&values[1])?, &optional_text(&values, 3)?)?;
            let start = start_byte(&source, optional_int(&values, 2, 1)?)?;
            let count = start.map_or(0, |start| regex.find_iter(&source[start..]).count());
            Ok(Value::Int64(count as i64))
        }
        OracleFunc::BitAnd => Ok(Value::Int64(
            value_to_i64(&values[0], "BITAND")? & value_to_i64(&values[1], "BITAND")?,
        )),
        OracleFunc::Remainder => remainder(&values),
        OracleFunc::Nanvl => match &values[0] {
            Value::Float64(v) if v.is_nan() => Ok(values[1].clone()),
            other => Ok(other.clone()),
        },
        OracleFunc::HexToRaw => hex_to_raw(&text(&values[0])?),
        OracleFunc::RawToHex => {
            let bytes = match &values[0] {
                Value::Bytes(bytes) => bytes.clone(),
                other => text(other)?.into_bytes(),
            };
            Ok(Value::Varchar(
                bytes.iter().map(|b| format!("{b:02X}")).collect(),
            ))
        }
    }
}

fn text(value: &Value) -> Result<String, DbError> {
    match value {
        Value::Varchar(s) => Ok(s.clone()),
        Value::Int64(v) => Ok(v.to_string()),
        Value::Decimal(d) => Ok(d.normalize().to_string()),
        other => Err(DbError::TypeMismatch(format!(
            "string input required, got {other:?}"
        ))),
    }
}

/// `NUMTODSINTERVAL` / `NUMTOYMINTERVAL`.
fn num_to_interval(values: &[Value], day_second: bool) -> Result<Value, DbError> {
    let unit = text(&values[1])?.trim().to_ascii_uppercase();
    let scale: i64 = match (day_second, unit.as_str()) {
        (true, "DAY") => 86_400_000_000,
        (true, "HOUR") => 3_600_000_000,
        (true, "MINUTE") => 60_000_000,
        (true, "SECOND") => 1_000_000,
        (false, "YEAR") => 12,
        (false, "MONTH") => 1,
        _ => return Err(fault(FunctionFault::IllegalArgument)),
    };
    let amount = numeric_binary(&values[0], &Value::Int64(scale), NumericOp::Mul)?;
    let out_of_range = || DbError::OutOfRange {
        domain: trixdb_core::RangeDomain::IntervalLeading { precision: None },
        column: None,
    };
    let amount = match amount {
        Value::Int64(v) => v,
        Value::Decimal(v) => v
            .round_dp_with_strategy(0, trixdb_core::RoundingStrategy::MidpointAwayFromZero)
            .to_i128()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(out_of_range)?,
        Value::Float64(v) => v.round() as i64,
        _ => return Err(out_of_range()),
    };
    if day_second {
        Ok(Value::IntervalDs(amount))
    } else {
        i32::try_from(amount)
            .map(Value::IntervalYm)
            .map_err(|_| out_of_range())
    }
}

fn optional_text(values: &[Value], index: usize) -> Result<String, DbError> {
    match values.get(index) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(value) => text(value),
    }
}

fn optional_int(values: &[Value], index: usize, default: i64) -> Result<i64, DbError> {
    match values.get(index) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value_to_i64(value, "REGEXP argument"),
    }
}

fn months_between(values: &[Value]) -> Result<Value, DbError> {
    let a = datetime(value_to_timestamp_micros(&values[0], "MONTHS_BETWEEN")?)?;
    let b = datetime(value_to_timestamp_micros(&values[1], "MONTHS_BETWEEN")?)?;
    let months = i64::from(a.year() - b.year()) * 12 + i64::from(a.month()) - i64::from(b.month());
    let last = |d: NaiveDateTime| d.date().succ_opt().is_none_or(|next| next.day() == 1);
    if a.day() == b.day() || (last(a) && last(b)) {
        return Ok(Value::Int64(months));
    }
    let seconds =
        |d: NaiveDateTime| i64::from(d.day()) * 86_400 + i64::from(d.num_seconds_from_midnight());
    let fraction = Decimal::from(seconds(a) - seconds(b)) / Decimal::from(31 * 86_400);
    Ok(Value::Decimal(
        (Decimal::from(months) + fraction).normalize(),
    ))
}

const DAYS: [&str; 7] = [
    "MONDAY",
    "TUESDAY",
    "WEDNESDAY",
    "THURSDAY",
    "FRIDAY",
    "SATURDAY",
    "SUNDAY",
];
const MONTHS: [&str; 12] = [
    "JANUARY",
    "FEBRUARY",
    "MARCH",
    "APRIL",
    "MAY",
    "JUNE",
    "JULY",
    "AUGUST",
    "SEPTEMBER",
    "OCTOBER",
    "NOVEMBER",
    "DECEMBER",
];

fn next_day(values: &[Value]) -> Result<Value, DbError> {
    let from = datetime(value_to_timestamp_micros(&values[0], "NEXT_DAY")?)?;
    let name = text(&values[1])?.to_uppercase();
    let target = DAYS
        .iter()
        .position(|day| name == *day || name == day[..3])
        .ok_or_else(|| fault(FunctionFault::NotDayOfWeek))?;
    let today = from.weekday().num_days_from_monday() as usize;
    let ahead = (target + 6 - today) % 7 + 1;
    from.checked_add_days(Days::new(ahead as u64))
        .map(micros)
        .ok_or_else(|| fault(FunctionFault::YearOutOfRange))
}

fn translate(values: &[Value]) -> Result<Value, DbError> {
    let source = text(&values[0])?;
    let from: Vec<char> = text(&values[1])?.chars().collect();
    let to: Vec<char> = text(&values[2])?.chars().collect();
    let out: String = source
        .chars()
        .filter_map(|c| match from.iter().position(|f| *f == c) {
            Some(i) => to.get(i).copied(),
            None => Some(c),
        })
        .collect();
    Ok(if out.is_empty() {
        Value::Null
    } else {
        Value::Varchar(out)
    })
}

fn remainder(values: &[Value]) -> Result<Value, DbError> {
    let number = |v: &Value| match v {
        Value::Int64(n) => Ok(Decimal::from(*n)),
        Value::Decimal(d) => Ok(*d),
        other => Err(DbError::TypeMismatch(format!(
            "REMAINDER requires numeric input, got {other:?}"
        ))),
    };
    let (a, b) = (number(&values[0])?, number(&values[1])?);
    let exact = a.checked_div(b).ok_or(DbError::DivisionByZero)?;
    let overflow = || DbError::NumericOverflow {
        operation: "remainder".into(),
    };
    let result = b
        .checked_mul(round_half_even(exact).ok_or_else(overflow)?)
        .and_then(|product| a.checked_sub(product))
        .ok_or_else(overflow)?;
    Ok(Value::Decimal(result.normalize()))
}

/// Nearest integer with ties going to the even neighbour, as REMAINDER rounds.
fn round_half_even(value: Decimal) -> Option<Decimal> {
    let truncated = value.trunc();
    let fraction = value.fract().abs();
    let half = Decimal::new(5, 1);
    let odd = !truncated.checked_rem(Decimal::from(2_i64))?.is_zero();
    if fraction < half || (fraction == half && !odd) {
        return Some(truncated);
    }
    let step = if value.is_sign_negative() { -1_i64 } else { 1 };
    truncated.checked_add(Decimal::from(step))
}

fn hex_to_raw(hex: &str) -> Result<Value, DbError> {
    let invalid = || fault(FunctionFault::InvalidHex);
    let padded = if hex.len() % 2 == 1 {
        format!("0{hex}")
    } else {
        hex.to_string()
    };
    if !padded.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    (0..padded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&padded[i..i + 2], 16).map_err(|_| invalid()))
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Bytes)
}

thread_local! {
    static REGEXES: RefCell<Vec<(String, String, Regex)>> = const { RefCell::new(Vec::new()) };
}

/// Compile an Oracle pattern with its match parameter, caching the few
/// patterns a statement evaluates per row.
fn compile(pattern: &str, flags: &str) -> Result<Regex, DbError> {
    REGEXES.with_borrow_mut(|cache| {
        if let Some((_, _, regex)) = cache.iter().find(|(p, f, _)| p == pattern && f == flags) {
            return Ok(regex.clone());
        }
        let mut builder = RegexBuilder::new(pattern);
        builder.size_limit(1 << 20);
        for flag in flags.chars() {
            match flag {
                'i' => builder.case_insensitive(true),
                'c' => builder.case_insensitive(false),
                'n' => builder.dot_matches_new_line(true),
                'm' => builder.multi_line(true),
                'x' => builder.ignore_whitespace(true),
                _ => return Err(fault(FunctionFault::IllegalArgument)),
            };
        }
        let regex = builder
            .build()
            .map_err(|_| fault(FunctionFault::UnsupportedRegex))?;
        if cache.len() == 8 {
            cache.remove(0);
        }
        cache.push((pattern.to_string(), flags.to_string(), regex.clone()));
        Ok(regex)
    })
}

/// Byte offset of a one-based character position, `None` when past the end.
fn start_byte(source: &str, position: i64) -> Result<Option<usize>, DbError> {
    if position < 1 {
        return Err(fault(FunctionFault::ArgumentOutOfRange));
    }
    Ok(source
        .char_indices()
        .nth(position as usize - 1)
        .map(|(i, _)| i))
}

/// REGEXP_SUBSTR(source, pattern, position, occurrence, flags, group) and
/// REGEXP_INSTR(source, pattern, position, occurrence, option, flags, group).
fn regexp_locate(values: &[Value], instr: bool) -> Result<Value, DbError> {
    let source = text(&values[0])?;
    let shift = usize::from(instr);
    let regex = compile(&text(&values[1])?, &optional_text(values, 4 + shift)?)?;
    let position = optional_int(values, 2, 1)?;
    let occurrence = optional_int(values, 3, 1)?;
    let group = optional_int(values, 5 + shift, 0)?;
    if occurrence < 1 || group < 0 {
        return Err(fault(FunctionFault::ArgumentOutOfRange));
    }
    let found = start_byte(&source, position)?.and_then(|start| {
        regex
            .captures_iter(&source[start..])
            .nth(occurrence as usize - 1)
            .and_then(|captures| captures.get(group as usize))
            .map(|m| (start + m.start(), start + m.end()))
    });
    if instr {
        let after = optional_int(values, 4, 0)? != 0;
        let Some((begin, end)) = found else {
            return Ok(Value::Int64(0));
        };
        let at = if after { end } else { begin };
        return Ok(Value::Int64(source[..at].chars().count() as i64 + 1));
    }
    Ok(match found {
        Some((begin, end)) if end > begin => Value::Varchar(source[begin..end].to_string()),
        _ => Value::Null,
    })
}

/// REGEXP_REPLACE(source, pattern, replacement, position, occurrence, flags).
fn regexp_replace(values: &[Value]) -> Result<Value, DbError> {
    if values[0].is_null() || values[1].is_null() {
        return Ok(values[0].clone());
    }
    let source = text(&values[0])?;
    let replacement = match values.get(2) {
        None | Some(Value::Null) => String::new(),
        Some(v) => text(v)?,
    };
    // Oracle writes back-references as \1; `$` is literal text.
    let mut template = String::new();
    let mut chars = replacement.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(d) if d.is_ascii_digit() => template.push_str(&format!("${{{d}}}")),
                Some('$') => template.push_str("$$"),
                Some(other) => template.push(other),
                None => template.push('\\'),
            },
            '$' => template.push_str("$$"),
            other => template.push(other),
        }
    }
    let regex = compile(&text(&values[1])?, &optional_text(values, 5)?)?;
    let position = optional_int(values, 3, 1)?;
    let occurrence = optional_int(values, 4, 0)?;
    let Some(start) = start_byte(&source, position)? else {
        return Ok(Value::Varchar(source));
    };
    let mut out = source[..start].to_string();
    let tail = &source[start..];
    let mut copied = 0;
    for (index, captures) in regex.captures_iter(tail).enumerate() {
        if occurrence != 0 && index as i64 + 1 != occurrence {
            continue;
        }
        let whole = captures.get(0).expect("group zero always matches");
        out.push_str(&tail[copied..whole.start()]);
        captures.expand(&template, &mut out);
        copied = whole.end();
    }
    out.push_str(&tail[copied..]);
    Ok(if out.is_empty() {
        Value::Null
    } else {
        Value::Varchar(out)
    })
}

/// First instant of the unit containing `dt`, for TRUNC and ROUND.
fn unit_floor(dt: NaiveDateTime, unit: &str) -> Option<(NaiveDateTime, NaiveDateTime)> {
    let date = dt.date();
    let midnight = |d: NaiveDate| d.and_hms_opt(0, 0, 0);
    let days_from = |start: NaiveDate, span: u64| {
        Some((
            midnight(start)?,
            midnight(start.checked_add_days(Days::new(span))?)?,
        ))
    };
    let months_from = |year: i32, month: u32, span: u32| {
        let start = NaiveDate::from_ymd_opt(year, month, 1)?;
        Some((
            midnight(start)?,
            midnight(start.checked_add_months(Months::new(span))?)?,
        ))
    };
    let weekly_from = |anchor: NaiveDate| {
        let behind = (date - anchor).num_days().rem_euclid(7) as u64;
        days_from(date.checked_sub_days(Days::new(behind))?, 7)
    };
    let iso_year_start = |year: i32| NaiveDate::from_isoywd_opt(year, 1, chrono::Weekday::Mon);
    match unit {
        "CC" | "SCC" => months_from((date.year() - 1) / 100 * 100 + 1, 1, 1200),
        "SYYYY" | "YYYY" | "YEAR" | "SYEAR" | "YYY" | "YY" | "Y" => months_from(date.year(), 1, 12),
        "IYYY" | "IYY" | "IY" | "I" => {
            let year = date.iso_week().year();
            Some((
                midnight(iso_year_start(year)?)?,
                midnight(iso_year_start(year + 1)?)?,
            ))
        }
        "Q" => months_from(date.year(), (date.month() - 1) / 3 * 3 + 1, 3),
        "MONTH" | "MON" | "MM" | "RM" => months_from(date.year(), date.month(), 1),
        "WW" => weekly_from(NaiveDate::from_ymd_opt(date.year(), 1, 1)?),
        "IW" => weekly_from(NaiveDate::from_isoywd_opt(2000, 1, chrono::Weekday::Mon)?),
        "W" => weekly_from(date.with_day(1)?),
        // The American territory week starts on Sunday.
        "DAY" | "DY" | "D" => weekly_from(NaiveDate::from_ymd_opt(2000, 1, 2)?),
        "DDD" | "DD" | "J" => days_from(date, 1),
        "HH" | "HH12" | "HH24" => {
            let start = date.and_hms_opt(dt.hour(), 0, 0)?;
            Some((start, start + chrono::Duration::hours(1)))
        }
        "MI" => {
            let start = date.and_hms_opt(dt.hour(), dt.minute(), 0)?;
            Some((start, start + chrono::Duration::minutes(1)))
        }
        _ => None,
    }
}

pub(super) fn trunc_datetime(value: i64, unit: Option<&str>) -> Result<i64, DbError> {
    let unit = unit.unwrap_or("DD").to_uppercase();
    let (floor, _) = unit_floor(datetime(value)?, &unit)
        .ok_or_else(|| fault(FunctionFault::PrecisionSpecifier))?;
    Ok(floor.and_utc().timestamp_micros())
}

pub(super) fn round_datetime(value: i64, unit: Option<&str>) -> Result<i64, DbError> {
    let unit = unit.unwrap_or("DD").to_uppercase();
    let dt = datetime(value)?;
    let (floor, next) =
        unit_floor(dt, &unit).ok_or_else(|| fault(FunctionFault::PrecisionSpecifier))?;
    // Oracle rounds calendar units at fixed calendar points.
    let up = match unit.as_str() {
        "SYYYY" | "YYYY" | "YEAR" | "SYEAR" | "YYY" | "YY" | "Y" => dt.month() >= 7,
        "Q" => (dt.month() - 1) % 3 > 1 || ((dt.month() - 1) % 3 == 1 && dt.day() >= 16),
        "MONTH" | "MON" | "MM" | "RM" => dt.day() >= 16,
        _ => dt - floor >= next - dt,
    };
    Ok(if up { next } else { floor }.and_utc().timestamp_micros())
}

/// Apply the letter case of the element as written to an English name.
fn cased(name: &str, written: &str) -> String {
    let mut letters = written.chars();
    let first = letters.next().is_some_and(char::is_uppercase);
    let second = letters.next().is_some_and(char::is_uppercase);
    match (first, second) {
        (true, true) => name.to_uppercase(),
        (true, false) => {
            let lower = name.to_lowercase();
            let mut chars = lower.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
        _ => name.to_lowercase(),
    }
}

const DATE_ELEMENTS: [&str; 41] = [
    "SYYYY", "SSSSS", "MONTH", "IYYY", "YYYY", "RRRR", "HH24", "HH12", "A.M.", "P.M.", "DDD",
    "DAY", "MON", "IYY", "YYY", "FF1", "FF2", "FF3", "FF4", "FF5", "FF6", "FF7", "FF8", "FF9",
    "MM", "MI", "DD", "DY", "HH", "SS", "IW", "WW", "IY", "YY", "RR", "AM", "PM", "CC", "FM",
    "TZH", "TZM",
];
const DATE_SHORT_ELEMENTS: [&str; 8] = ["FF", "D", "J", "Q", "W", "I", "Y", "X"];

/// `zone` is the offset in minutes of a zone-aware value; `TZH`/`TZM` require it.
pub(super) fn format_datetime(
    value: i64,
    zone: Option<i16>,
    format: &str,
) -> Result<String, DbError> {
    let dt = datetime(value)?;
    let date = dt.date();
    let mut out = String::new();
    let mut fill = false;
    let mut rest = format;
    while let Some(first) = rest.chars().next() {
        if first == '"' {
            let body = &rest[1..];
            let end = body.find('"').unwrap_or(body.len());
            out.push_str(&body[..end]);
            rest = body.get(end + 1..).unwrap_or("");
            continue;
        }
        if !first.is_ascii_alphabetic() {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let element = DATE_ELEMENTS
            .iter()
            .chain(&DATE_SHORT_ELEMENTS)
            .find(|e| {
                rest.get(..e.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(e))
            })
            .ok_or_else(|| fault(FunctionFault::DateFormat))?;
        let written = &rest[..element.len()];
        rest = &rest[element.len()..];
        let number = |v: i64, width: usize, fill: bool| {
            if fill {
                v.to_string()
            } else {
                format!("{v:0width$}")
            }
        };
        let name = |name: &str, width: usize, fill: bool| {
            let name = cased(name, written);
            if fill { name } else { format!("{name:width$}") }
        };
        let year = i64::from(date.year());
        let iso_year = i64::from(date.iso_week().year());
        let weekday = DAYS[date.weekday().num_days_from_monday() as usize];
        let month = MONTHS[date.month0() as usize];
        let hour12 = i64::from((dt.hour() + 11) % 12 + 1);
        match *element {
            "FM" => fill = !fill,
            "TZH" | "TZM" => {
                let zone = zone.ok_or_else(|| fault(FunctionFault::DateFormat))?;
                let minutes = zone.unsigned_abs();
                if *element == "TZH" {
                    out.push(if zone < 0 { '-' } else { '+' });
                    out.push_str(&number(i64::from(minutes / 60), 2, false));
                } else {
                    out.push_str(&number(i64::from(minutes % 60), 2, false));
                }
            }
            "SYYYY" | "YYYY" | "RRRR" => out.push_str(&number(year, 4, fill)),
            "YYY" => out.push_str(&number(year % 1000, 3, fill)),
            "YY" | "RR" => out.push_str(&number(year % 100, 2, fill)),
            "Y" => out.push_str(&number(year % 10, 1, fill)),
            "IYYY" => out.push_str(&number(iso_year, 4, fill)),
            "IYY" => out.push_str(&number(iso_year % 1000, 3, fill)),
            "IY" => out.push_str(&number(iso_year % 100, 2, fill)),
            "I" => out.push_str(&number(iso_year % 10, 1, fill)),
            "CC" => out.push_str(&number((year - 1) / 100 + 1, 2, fill)),
            "Q" => out.push_str(&number(i64::from(date.month0() / 3 + 1), 1, fill)),
            "MONTH" => out.push_str(&name(month, 9, fill)),
            "MON" => out.push_str(&name(&month[..3], 3, fill)),
            "MM" => out.push_str(&number(i64::from(date.month()), 2, fill)),
            "IW" => out.push_str(&number(i64::from(date.iso_week().week()), 2, fill)),
            "WW" => out.push_str(&number(i64::from(date.ordinal0() / 7 + 1), 2, fill)),
            "W" => out.push_str(&number(i64::from(date.day0() / 7 + 1), 1, fill)),
            "DDD" => out.push_str(&number(i64::from(date.ordinal()), 3, fill)),
            "DD" => out.push_str(&number(i64::from(date.day()), 2, fill)),
            "D" => out.push_str(&number(
                i64::from(date.weekday().num_days_from_sunday() + 1),
                1,
                fill,
            )),
            "DAY" => out.push_str(&name(weekday, 9, fill)),
            "DY" => out.push_str(&name(&weekday[..3], 3, fill)),
            "J" => out.push_str(&number(
                i64::from(date.num_days_from_ce()) + 1_721_425,
                7,
                fill,
            )),
            "HH24" => out.push_str(&number(i64::from(dt.hour()), 2, fill)),
            "HH" | "HH12" => out.push_str(&number(hour12, 2, fill)),
            "MI" => out.push_str(&number(i64::from(dt.minute()), 2, fill)),
            "SS" => out.push_str(&number(i64::from(dt.second()), 2, fill)),
            "SSSSS" => out.push_str(&number(i64::from(dt.num_seconds_from_midnight()), 5, fill)),
            "AM" | "PM" => out.push_str(&cased(if dt.hour() < 12 { "AM" } else { "PM" }, written)),
            "A.M." | "P.M." => {
                out.push_str(&cased(
                    if dt.hour() < 12 { "A.M." } else { "P.M." },
                    written,
                ));
            }
            "X" => out.push('.'),
            fraction => {
                let digits = fraction[2..].parse::<usize>().unwrap_or(6);
                let full = format!("{:06}000", dt.nanosecond() / 1000);
                out.push_str(&full[..digits]);
            }
        }
    }
    Ok(out)
}

/// TO_CHAR(number, format) for the `9 0 . D , G $ S MI PR FM` elements.
pub(super) fn format_number(value: Decimal, format: &str) -> Result<String, DbError> {
    let invalid = || fault(FunctionFault::NumberFormat);
    let mut model = format.to_ascii_uppercase();
    let take = |model: &mut String, prefix: &str, suffix: &str| {
        let at_start = !prefix.is_empty() && model.starts_with(prefix);
        if at_start {
            model.drain(..prefix.len());
            return true;
        }
        if !suffix.is_empty() && model.ends_with(suffix) {
            model.truncate(model.len() - suffix.len());
            return true;
        }
        false
    };
    let fill = take(&mut model, "FM", "");
    let leading_sign = take(&mut model, "S", "");
    let trailing_sign = !leading_sign && take(&mut model, "", "S");
    let minus = take(&mut model, "", "MI");
    let brackets = take(&mut model, "", "PR");
    let dollar = take(&mut model, "$", "$");
    let (integer, fraction) = match model.find(['.', 'D']) {
        Some(at) => (&model[..at], &model[at + 1..]),
        None => (model.as_str(), ""),
    };
    if !integer.chars().all(|c| matches!(c, '9' | '0' | ',' | 'G'))
        || !fraction.chars().all(|c| matches!(c, '9' | '0'))
        || integer.len() + fraction.len() == 0
        || fraction.len() > 28
    {
        return Err(invalid());
    }
    let negative = value.is_sign_negative() && !value.is_zero();
    let rounded = value.abs().round_dp_with_strategy(
        fraction.len() as u32,
        RoundingStrategy::MidpointAwayFromZero,
    );
    let whole = rounded.trunc().to_i128().ok_or_else(invalid)?;
    let mut digits: Vec<char> = if whole == 0 {
        Vec::new()
    } else {
        whole.to_string().chars().collect()
    };
    let positions = integer.chars().filter(|c| matches!(c, '9' | '0')).count();
    // Width counts every model character plus the sign column.
    let width = integer.len()
        + usize::from(model.len() > integer.len())
        + fraction.len()
        + usize::from(dollar)
        + if brackets { 2 } else { 1 };
    if digits.len() > positions {
        return Ok("#".repeat(width));
    }
    let mut body = Vec::new();
    let forced_from = integer
        .chars()
        .filter(|c| matches!(c, '9' | '0'))
        .position(|c| c == '0');
    let mut slot = positions;
    for element in integer.chars().rev() {
        match element {
            '9' | '0' => {
                slot -= 1;
                if let Some(d) = digits.pop() {
                    body.push(d);
                } else if forced_from.is_some_and(|from| slot >= from) {
                    body.push('0');
                }
            }
            _ => {
                if !digits.is_empty() || forced_from.is_some_and(|from| slot > from) {
                    body.push(',');
                }
            }
        }
    }
    body.reverse();
    let mut body: String = body.into_iter().collect();
    if !fraction.is_empty() {
        // `Number` displays without trailing zeros; the model sets the width.
        let text = rounded.to_string();
        let digits = text.split_once('.').map_or("", |(_, digits)| digits);
        let mut decimals = format!("{digits:0<width$}", width = fraction.len());
        if fill {
            let keep = fraction.rfind('0').map_or(0, |at| at + 1);
            while decimals.len() > keep && decimals.ends_with('0') {
                decimals.pop();
            }
        }
        body.push('.');
        body.push_str(&decimals);
    } else if body.is_empty() {
        body.push('0');
    }
    if dollar {
        body.insert(0, '$');
    }
    let signed = if brackets {
        if negative {
            format!("<{body}>")
        } else if fill {
            body
        } else {
            format!(" {body} ")
        }
    } else if minus || trailing_sign {
        let mark = match (negative, trailing_sign) {
            (true, _) => "-",
            (false, true) => "+",
            (false, false) if fill => "",
            (false, false) => " ",
        };
        format!("{body}{mark}")
    } else if leading_sign {
        format!("{}{body}", if negative { '-' } else { '+' })
    } else if negative {
        format!("-{body}")
    } else {
        body
    };
    Ok(if fill {
        signed
    } else {
        format!("{signed:>width$}")
    })
}

/// `ROWID` text: the primary-key values, each tagged with its type.
fn rowid_encode(values: &[Value]) -> Result<Value, DbError> {
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let mut parts = Vec::with_capacity(values.len());
    for value in values {
        parts.push(match value {
            Value::Int64(n) => format!("i{n}"),
            Value::Decimal(d) => format!("d{d}"),
            Value::Timestamp(t) => format!("t{t}"),
            Value::Varchar(s) => format!(
                "s{}",
                s.bytes().map(|b| format!("{b:02X}")).collect::<String>()
            ),
            other => {
                return Err(DbError::Unsupported(format!(
                    "ROWID over a {other:?} key column"
                )));
            }
        });
    }
    let encoded = format!("AAA{}", parts.join("."));
    // Oracle heap ROWIDs are 18 characters. Pad shorter encodings with a
    // non-key sentinel the decoder strips.
    if encoded.len() < 18 {
        Ok(Value::Varchar(format!(
            "{encoded}{}",
            "+".repeat(18 - encoded.len())
        )))
    } else {
        Ok(Value::Varchar(encoded))
    }
}

fn rowid_decode(values: &[Value]) -> Result<Value, DbError> {
    let invalid = || DbError::Function(FunctionFault::InvalidRowId);
    if values[0].is_null() {
        return Ok(Value::Null);
    }
    let text = text(&values[0])?;
    let index = usize::try_from(value_to_i64(&values[1], "ROWID")?).map_err(|_| invalid())?;
    let body = text.strip_prefix("AAA").ok_or_else(invalid)?;
    let body = body.trim_end_matches('+');
    let part = body.split('.').nth(index).ok_or_else(invalid)?;
    let (tag, rest) = part.split_at_checked(1).ok_or_else(invalid)?;
    match tag {
        "i" => rest.parse().map(Value::Int64).map_err(|_| invalid()),
        "t" => rest.parse().map(Value::Timestamp).map_err(|_| invalid()),
        "d" => rest.parse().map(Value::Decimal).map_err(|_| invalid()),
        "s" => {
            let bytes: Option<Vec<u8>> = (0..rest.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(rest.get(i..i + 2)?, 16).ok())
                .collect();
            String::from_utf8(bytes.ok_or_else(invalid)?)
                .map(Value::Varchar)
                .map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

fn rowid_to_char(values: &[Value]) -> Result<Value, DbError> {
    if values[0].is_null() {
        return Ok(Value::Null);
    }
    let text = text(&values[0])?;
    if !text.starts_with("AAA") {
        return Err(DbError::Function(FunctionFault::InvalidRowId));
    }
    Ok(Value::Varchar(text.to_string()))
}

fn char_to_rowid(values: &[Value]) -> Result<Value, DbError> {
    rowid_to_char(values)
}

/// `ts AT TIME ZONE zone`: the same instant, expressed in `zone` (a region
/// name or a `+HH:MM` offset). A zone-less timestamp is read as UTC.
fn at_time_zone(values: &[Value]) -> Result<Value, DbError> {
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let utc_micros = match &values[0] {
        Value::TimestampTz { utc_micros, .. } => *utc_micros,
        Value::Timestamp(micros) => *micros,
        other => {
            return Err(fault(FunctionFault::NotDatetime(format!("{other:?}"))));
        }
    };
    let zone = text(&values[1])?;
    let offset_minutes = if zone.eq_ignore_ascii_case("UTC") {
        0
    } else if let Some(minutes) = crate::zone::zone_offset(&zone) {
        minutes
    } else {
        crate::zone::region_offset_minutes(&zone, utc_micros)
            .ok_or_else(|| fault(FunctionFault::UnknownRegion))?
    };
    Ok(Value::TimestampTz {
        utc_micros,
        offset_minutes,
    })
}
