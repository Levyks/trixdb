//! The everyday MySQL scalar functions: string, numeric and date-part
//! builtins that are plain functions of their arguments.

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use trixdb_core::{DataType, DbError, Value};

use super::coerce::{value_to_f64, value_to_i64, value_to_timestamp_micros};
use crate::values::value_to_display_string;

const DAY: i64 = 86_400_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basic {
    CharLength,
    Repeat,
    Space,
    Hex,
    Unhex,
    Bin,
    Oct,
    Ord,
    Locate,
    InsertStr,
    SubstringIndex,
    Strcmp,
    Quote,
    Elt,
    Field,
    FindInSet,
    ConcatWs,
    Truncate,
    Exp,
    Ln,
    Log,
    Log10,
    Log2,
    Sin,
    Cos,
    Tan,
    Atan,
    Atan2,
    Pi,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    DayOfWeek,
    WeekDay,
    DayOfYear,
    DayName,
    MonthName,
    Quarter,
    Date,
    ToDays,
    FromDays,
    TimeToSec,
    MakeDate,
}

impl Basic {
    pub(super) fn lookup(name: &str) -> Option<(Basic, usize, usize)> {
        use Basic::*;
        Some(match name {
            "CHAR_LENGTH" | "CHARACTER_LENGTH" => (CharLength, 1, 1),
            "REPEAT" => (Repeat, 2, 2),
            "SPACE" => (Space, 1, 1),
            "HEX" => (Hex, 1, 1),
            "UNHEX" => (Unhex, 1, 1),
            "BIN" => (Bin, 1, 1),
            "OCT" => (Oct, 1, 1),
            "ORD" => (Ord, 1, 1),
            "LOCATE" => (Locate, 2, 3),
            "INSERT" => (InsertStr, 4, 4),
            "SUBSTRING_INDEX" => (SubstringIndex, 3, 3),
            "STRCMP" => (Strcmp, 2, 2),
            "QUOTE" => (Quote, 1, 1),
            "ELT" => (Elt, 2, usize::MAX),
            "FIELD" => (Field, 2, usize::MAX),
            "FIND_IN_SET" => (FindInSet, 2, 2),
            "CONCAT_WS" => (ConcatWs, 2, usize::MAX),
            "TRUNCATE" => (Truncate, 2, 2),
            "EXP" => (Exp, 1, 1),
            "LN" => (Ln, 1, 1),
            "LOG" => (Log, 1, 2),
            "LOG10" => (Log10, 1, 1),
            "LOG2" => (Log2, 1, 1),
            "SIN" => (Sin, 1, 1),
            "COS" => (Cos, 1, 1),
            "TAN" => (Tan, 1, 1),
            "ATAN" => (Atan, 1, 1),
            "ATAN2" => (Atan2, 2, 2),
            "PI" => (Pi, 0, 0),
            "YEAR" => (Year, 1, 1),
            "MONTH" => (Month, 1, 1),
            "DAY" | "DAYOFMONTH" => (Day, 1, 1),
            "HOUR" => (Hour, 1, 1),
            "MINUTE" => (Minute, 1, 1),
            "SECOND" => (Second, 1, 1),
            "DAYOFWEEK" => (DayOfWeek, 1, 1),
            "WEEKDAY" => (WeekDay, 1, 1),
            "DAYOFYEAR" => (DayOfYear, 1, 1),
            "DAYNAME" => (DayName, 1, 1),
            "MONTHNAME" => (MonthName, 1, 1),
            "QUARTER" => (Quarter, 1, 1),
            "DATE" => (Date, 1, 1),
            "TO_DAYS" => (ToDays, 1, 1),
            "FROM_DAYS" => (FromDays, 1, 1),
            "TIME_TO_SEC" => (TimeToSec, 1, 1),
            "MAKEDATE" => (MakeDate, 2, 2),
            _ => return None,
        })
    }

    pub(super) fn data_type(self) -> DataType {
        use Basic::*;
        match self {
            CharLength | Ord | Locate | Strcmp | Field | FindInSet | Year | Month | Day | Hour
            | Minute | Second | DayOfWeek | WeekDay | DayOfYear | Quarter | ToDays | TimeToSec
            => DataType::Int64,
            Unhex => DataType::Bytes,
            Exp | Ln | Log | Log10 | Log2 | Sin | Cos | Tan | Atan | Atan2 | Pi | Truncate => {
                DataType::Float64
            }
            Date | FromDays | MakeDate => DataType::DateOnly,
            _ => DataType::Varchar { max_len: None },
        }
    }
}

fn text(v: &Value) -> String {
    value_to_display_string(v)
}

fn datetime(v: &Value, name: &str) -> Result<NaiveDateTime, DbError> {
    chrono::DateTime::from_timestamp_micros(value_to_timestamp_micros(v, name)?)
        .map(|d| d.naive_utc())
        .ok_or_else(|| DbError::TypeMismatch("datetime value out of range".into()))
}

fn float(x: f64) -> Value {
    if x.is_finite() { Value::Float64(x) } else { Value::Null }
}

fn midnight(date: NaiveDate) -> Value {
    Value::Timestamp(date.and_hms_opt(0, 0, 0).map_or(0, |d| d.and_utc().timestamp_micros()))
}

pub(super) fn eval(func: Basic, values: &[Value]) -> Result<Value, DbError> {
    use Basic::*;
    match func {
        Pi => return Ok(Value::Float64(std::f64::consts::PI)),
        ConcatWs => {
            if values[0].is_null() {
                return Ok(Value::Null);
            }
            let parts: Vec<String> = values[1..].iter().filter(|v| !v.is_null()).map(text).collect();
            return Ok(Value::Varchar(parts.join(&text(&values[0]))));
        }
        Elt => {
            let at = value_to_i64(&values[0], "ELT")?;
            return Ok(usize::try_from(at)
                .ok()
                .and_then(|at| at.checked_sub(1))
                .and_then(|at| values[1..].get(at))
                .map_or(Value::Null, |v| Value::Varchar(text(v))));
        }
        Field => {
            if values[0].is_null() {
                return Ok(Value::Int64(0));
            }
            let needle = text(&values[0]);
            return Ok(Value::Int64(
                values[1..]
                    .iter()
                    .position(|v| !v.is_null() && text(v).eq_ignore_ascii_case(&needle))
                    .map_or(0, |at| at as i64 + 1),
            ));
        }
        _ => {}
    }
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let int = |i: usize| value_to_i64(&values[i], "argument");
    let num = |i: usize| value_to_f64(&values[i], "argument");
    Ok(match func {
        CharLength => Value::Int64(text(&values[0]).chars().count() as i64),
        Repeat => {
            let n = int(1)?.max(0) as usize;
            if n.saturating_mul(text(&values[0]).len()) > 1 << 26 {
                return Ok(Value::Null);
            }
            Value::Varchar(text(&values[0]).repeat(n))
        }
        Space => Value::Varchar(" ".repeat(int(0)?.clamp(0, 1 << 26) as usize)),
        Hex => match &values[0] {
            Value::Int64(n) => Value::Varchar(format!("{:X}", *n as u64)),
            Value::Bytes(b) => Value::Varchar(b.iter().map(|x| format!("{x:02X}")).collect()),
            other => Value::Varchar(text(other).bytes().map(|x| format!("{x:02X}")).collect()),
        },
        Unhex => {
            let digits = text(&values[0]);
            let digits = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits };
            let bytes: Option<Vec<u8>> = (0..digits.len() / 2)
                .map(|i| digits.get(i * 2..i * 2 + 2).and_then(|d| u8::from_str_radix(d, 16).ok()))
                .collect();
            bytes.map_or(Value::Null, Value::Bytes)
        }
        Bin => Value::Varchar(format!("{:b}", int(0)? as u64)),
        Oct => Value::Varchar(format!("{:o}", int(0)? as u64)),
        Ord => Value::Int64(text(&values[0]).chars().next().map_or(0, |c| {
            let mut buf = [0u8; 4];
            c.encode_utf8(&mut buf).bytes().fold(0i64, |acc, b| acc * 256 + i64::from(b))
        })),
        Locate => {
            let (needle, haystack) = (text(&values[0]).to_lowercase(), text(&values[1]).to_lowercase());
            let start = if values.len() > 2 { (int(2)? - 1).max(0) as usize } else { 0 };
            let chars: Vec<char> = haystack.chars().collect();
            let tail: String = chars.iter().skip(start).collect();
            Value::Int64(tail.find(&needle).map_or(0, |at| {
                (start + tail[..at].chars().count()) as i64 + 1
            }))
        }
        InsertStr => {
            let (s, pos, len, new) = (text(&values[0]), int(1)?, int(2)?, text(&values[3]));
            let chars: Vec<char> = s.chars().collect();
            if pos < 1 || pos as usize > chars.len() {
                Value::Varchar(s)
            } else {
                let from = pos as usize - 1;
                let to = if len < 0 { chars.len() } else { (from + len as usize).min(chars.len()) };
                let head: String = chars[..from].iter().collect();
                let tail: String = chars[to..].iter().collect();
                Value::Varchar(format!("{head}{new}{tail}"))
            }
        }
        SubstringIndex => {
            let (s, delim, count) = (text(&values[0]), text(&values[1]), int(2)?);
            if delim.is_empty() || count == 0 {
                Value::Varchar(String::new())
            } else {
                let parts: Vec<&str> = s.split(delim.as_str()).collect();
                let n = count.unsigned_abs() as usize;
                if n >= parts.len() {
                    Value::Varchar(s)
                } else if count > 0 {
                    Value::Varchar(parts[..n].join(&delim))
                } else {
                    Value::Varchar(parts[parts.len() - n..].join(&delim))
                }
            }
        }
        Strcmp => Value::Int64(match text(&values[0]).to_lowercase().cmp(&text(&values[1]).to_lowercase()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }),
        Quote => {
            let mut out = String::from("'");
            for c in text(&values[0]).chars() {
                match c {
                    '\'' => out.push_str("\\'"),
                    '\\' => out.push_str("\\\\"),
                    '\0' => out.push_str("\\0"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\u{1a}' => out.push_str("\\Z"),
                    c => out.push(c),
                }
            }
            out.push('\'');
            Value::Varchar(out)
        }
        FindInSet => {
            let needle = text(&values[0]).to_lowercase();
            Value::Int64(
                text(&values[1])
                    .to_lowercase()
                    .split(',')
                    .position(|p| p == needle)
                    .map_or(0, |at| at as i64 + 1),
            )
        }
        Truncate => {
            let scale = int(1)?.clamp(-30, 30) as i32;
            let factor = 10f64.powi(scale);
            Value::Float64((num(0)? * factor).trunc() / factor)
        }
        Exp => float(num(0)?.exp()),
        Ln => {
            let x = num(0)?;
            if x <= 0.0 { Value::Null } else { float(x.ln()) }
        }
        Log if values.len() == 2 => {
            let (b, x) = (num(0)?, num(1)?);
            if b <= 0.0 || b == 1.0 || x <= 0.0 { Value::Null } else { float(x.ln() / b.ln()) }
        }
        Log => {
            let x = num(0)?;
            if x <= 0.0 { Value::Null } else { float(x.ln()) }
        }
        Log10 => {
            let x = num(0)?;
            if x <= 0.0 { Value::Null } else { float(x.log10()) }
        }
        Log2 => {
            let x = num(0)?;
            if x <= 0.0 { Value::Null } else { float(x.log2()) }
        }
        Sin => float(num(0)?.sin()),
        Cos => float(num(0)?.cos()),
        Tan => float(num(0)?.tan()),
        Atan => float(num(0)?.atan()),
        Atan2 => float(num(0)?.atan2(num(1)?)),
        Year => Value::Int64(i64::from(datetime(&values[0], "YEAR")?.year())),
        Month => Value::Int64(i64::from(datetime(&values[0], "MONTH")?.month())),
        Day => Value::Int64(i64::from(datetime(&values[0], "DAY")?.day())),
        Hour => Value::Int64(i64::from(time_of(&values[0], "HOUR")?.0)),
        Minute => Value::Int64(i64::from(time_of(&values[0], "MINUTE")?.1)),
        Second => Value::Int64(i64::from(time_of(&values[0], "SECOND")?.2)),
        DayOfWeek => Value::Int64(i64::from(datetime(&values[0], "DAYOFWEEK")?.weekday().num_days_from_sunday()) + 1),
        WeekDay => Value::Int64(i64::from(datetime(&values[0], "WEEKDAY")?.weekday().num_days_from_monday())),
        DayOfYear => Value::Int64(i64::from(datetime(&values[0], "DAYOFYEAR")?.ordinal())),
        DayName => Value::Varchar(datetime(&values[0], "DAYNAME")?.format("%A").to_string()),
        MonthName => Value::Varchar(datetime(&values[0], "MONTHNAME")?.format("%B").to_string()),
        Quarter => Value::Int64(i64::from((datetime(&values[0], "QUARTER")?.month() - 1) / 3 + 1)),
        Date => midnight(datetime(&values[0], "DATE")?.date()),
        ToDays => Value::Int64(i64::from(datetime(&values[0], "TO_DAYS")?.date().num_days_from_ce()) + 365),
        FromDays => NaiveDate::from_num_days_from_ce_opt((int(0)? - 365) as i32)
            .map_or(Value::Null, midnight),
        TimeToSec => {
            let (h, m, s) = time_of(&values[0], "TIME_TO_SEC")?;
            Value::Int64(i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(s))
        }
        MakeDate => {
            let (year, day) = (int(0)?, int(1)?);
            if day < 1 || !(0..=9999).contains(&year) {
                Value::Null
            } else {
                NaiveDate::from_yo_opt(year as i32, 1)
                    .and_then(|d| d.checked_add_days(chrono::Days::new(day as u64 - 1)))
                    .map_or(Value::Null, midnight)
            }
        }
        Pi | ConcatWs | Elt | Field => unreachable!(),
    })
}

/// Hours, minutes and seconds of a time or datetime value; a `TIME` value
/// can exceed a day and so is read from its text.
fn time_of(value: &Value, name: &str) -> Result<(u32, u32, u32), DbError> {
    if let Value::Time(micros) = value {
        let s = micros.unsigned_abs() / 1_000_000;
        return Ok(((s / 3600) as u32, (s % 3600 / 60) as u32, (s % 60) as u32));
    }
    if let Value::Varchar(text) = value
        && !text.contains('-')
        && let Some(parts) = text.trim().split_once(':')
    {
        let h: u32 = parts.0.trim().parse().map_err(|_| DbError::TypeMismatch("bad time".into()))?;
        let mut rest = parts.1.split(':');
        let m: u32 = rest.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let s: u32 = rest
            .next()
            .and_then(|v| v.split('.').next().and_then(|v| v.parse().ok()))
            .unwrap_or(0);
        return Ok((h, m, s));
    }
    let dt = datetime(value, name)?;
    Ok((dt.hour(), dt.minute(), dt.second()))
}

#[allow(dead_code)]
const _: i64 = DAY;
