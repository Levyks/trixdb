//! MySQL date, UUID and string builtins of the embedded MySQL dialect.

use chrono::{DateTime, Months, NaiveDateTime};
use trixdb_core::{DbError, Row, Value};

use super::ExprList;
use super::coerce::{value_to_i64, value_to_timestamp_micros};
use crate::value::value_to_display_string;

const DAY: i64 = 86_400_000_000;

/// The calendar or clock unit of `DATE_ADD` and `TIMESTAMPDIFF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeUnit {
    Months(i64),
    Micros(i64),
}

impl TimeUnit {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_uppercase().as_str() {
            "YEAR" => Self::Months(12),
            "QUARTER" => Self::Months(3),
            "MONTH" => Self::Months(1),
            "WEEK" => Self::Micros(7 * DAY),
            "DAY" => Self::Micros(DAY),
            "HOUR" => Self::Micros(3_600_000_000),
            "MINUTE" => Self::Micros(60_000_000),
            "SECOND" => Self::Micros(1_000_000),
            "MICROSECOND" => Self::Micros(1),
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MySqlFunc {
    /// (date, count): `sign * count` units later.
    DateAdd {
        unit: TimeUnit,
        sign: i64,
    },
    DateDiff,
    TimestampDiff(TimeUnit),
    DateFormat,
    StrToDate,
    UnixTimestamp,
    FromUnixtime,
    Uuid,
    UuidToBin,
    BinToUuid,
    Basic(super::mysql_basic::Basic),
}

fn out_of_range() -> DbError {
    DbError::TypeMismatch("datetime value out of range".into())
}

fn datetime(value: &Value, name: &str) -> Result<NaiveDateTime, DbError> {
    DateTime::from_timestamp_micros(value_to_timestamp_micros(value, name)?)
        .map(|dt| dt.naive_utc())
        .ok_or_else(out_of_range)
}

fn timestamp(dt: NaiveDateTime) -> Value {
    Value::Timestamp(dt.and_utc().timestamp_micros())
}

/// Calendar months; a day the target month lacks becomes its last day.
fn add_months(dt: NaiveDateTime, months: i64) -> Result<NaiveDateTime, DbError> {
    let amount = Months::new(u32::try_from(months.unsigned_abs()).map_err(|_| out_of_range())?);
    if months < 0 {
        dt.checked_sub_months(amount)
    } else {
        dt.checked_add_months(amount)
    }
    .ok_or_else(out_of_range)
}

/// Whole units from `from` to `to`, truncated toward zero.
fn difference(unit: TimeUnit, from: NaiveDateTime, to: NaiveDateTime) -> Result<i64, DbError> {
    use chrono::Datelike;
    Ok(match unit {
        TimeUnit::Micros(size) => {
            (to.and_utc().timestamp_micros() - from.and_utc().timestamp_micros()) / size
        }
        TimeUnit::Months(size) => {
            let mut months = i64::from(to.year() - from.year()) * 12 + i64::from(to.month())
                - i64::from(from.month());
            // The last month counts only once its day and time are reached.
            let place = |d: NaiveDateTime| (d.day(), d.time());
            if months > 0 && place(to) < place(from) {
                months -= 1;
            } else if months < 0 && place(to) > place(from) {
                months += 1;
            }
            months / size
        }
    })
}

/// Translate a MySQL `%` format to the chrono one.
fn chrono_format(format: &str) -> Result<String, DbError> {
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        out.push_str(match chars.next() {
            Some('Y') => "%Y",
            Some('y') => "%y",
            Some('m') => "%m",
            Some('c') => "%-m",
            Some('d') => "%d",
            Some('e') => "%-d",
            Some('H') => "%H",
            Some('k') => "%-H",
            Some('h' | 'I') => "%I",
            Some('l') => "%-I",
            Some('i') => "%M",
            Some('s' | 'S') => "%S",
            Some('f') => "%6f",
            Some('p') => "%p",
            Some('M') => "%B",
            Some('b') => "%b",
            Some('W') => "%A",
            Some('a') => "%a",
            Some('j') => "%j",
            Some('T') => "%H:%M:%S",
            Some('%') => "%%",
            other => {
                return Err(DbError::Unsupported(format!(
                    "date format element `%{}` is not supported",
                    other.map(String::from).unwrap_or_default()
                )));
            }
        });
    }
    Ok(out)
}

/// Accept the 36-character hyphenated or 32-digit form.
fn uuid_bytes(text: &str) -> Result<Vec<u8>, DbError> {
    let digits: String = text.chars().filter(|c| *c != '-').collect();
    let invalid = || DbError::TypeMismatch(format!("`{text}` is not a UUID"));
    if digits.len() != 32 || !digits.is_ascii() {
        return Err(invalid());
    }
    (0..16)
        .map(|at| u8::from_str_radix(&digits[at * 2..at * 2 + 2], 16).map_err(|_| invalid()))
        .collect()
}

fn uuid_text(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// `swap_flag` moves the time-high and time-mid groups to the front.
fn swap_time(bytes: &[u8], to_binary: bool) -> Vec<u8> {
    let order: [usize; 8] = if to_binary {
        [6, 7, 4, 5, 0, 1, 2, 3]
    } else {
        [4, 5, 6, 7, 2, 3, 0, 1]
    };
    order
        .iter()
        .map(|&at| bytes[at])
        .chain(bytes[8..].iter().copied())
        .collect()
}

pub(super) fn eval(
    func: MySqlFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let values = args
        .iter()
        .map(|arg| arg.eval_ctx(row, ctx))
        .collect::<Result<Vec<_>, _>>()?;
    if let MySqlFunc::Basic(basic) = func {
        return super::mysql_basic::eval(basic, &values);
    }
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let swap = |index: usize| -> Result<bool, DbError> {
        values
            .get(index)
            .map_or(Ok(false), |v| Ok(value_to_i64(v, "UUID swap flag")? != 0))
    };
    Ok(match func {
        MySqlFunc::DateAdd { unit, sign } => {
            let date = datetime(&values[0], "DATE_ADD")?;
            let count = value_to_i64(&values[1], "INTERVAL")?
                .checked_mul(sign)
                .ok_or_else(out_of_range)?;
            match unit {
                TimeUnit::Months(size) => timestamp(add_months(
                    date,
                    count.checked_mul(size).ok_or_else(out_of_range)?,
                )?),
                TimeUnit::Micros(size) => count
                    .checked_mul(size)
                    .and_then(|delta| date.and_utc().timestamp_micros().checked_add(delta))
                    .map(Value::Timestamp)
                    .ok_or_else(out_of_range)?,
            }
        }
        MySqlFunc::DateDiff => {
            let day = |v: &Value| {
                value_to_timestamp_micros(v, "DATEDIFF").map(|micros| micros.div_euclid(DAY))
            };
            Value::Int64(day(&values[0])? - day(&values[1])?)
        }
        MySqlFunc::TimestampDiff(unit) => Value::Int64(difference(
            unit,
            datetime(&values[0], "TIMESTAMPDIFF")?,
            datetime(&values[1], "TIMESTAMPDIFF")?,
        )?),
        MySqlFunc::DateFormat => {
            use std::fmt::Write;
            let mut text = String::new();
            write!(
                text,
                "{}",
                datetime(&values[0], "DATE_FORMAT")?
                    .format(&chrono_format(&value_to_display_string(&values[1]))?)
            )
            .map_err(|_| out_of_range())?;
            Value::Varchar(text)
        }
        MySqlFunc::StrToDate => {
            let text = value_to_display_string(&values[0]);
            let format = chrono_format(&value_to_display_string(&values[1]))?;
            // MySQL answers NULL for text that does not match the format.
            NaiveDateTime::parse_from_str(&text, &format)
                .ok()
                .or_else(|| {
                    chrono::NaiveDate::parse_from_str(&text, &format)
                        .ok()
                        .and_then(|date| date.and_hms_opt(0, 0, 0))
                })
                .map_or(Value::Null, timestamp)
        }
        MySqlFunc::UnixTimestamp => Value::Int64(
            value_to_timestamp_micros(&values[0], "UNIX_TIMESTAMP")?.div_euclid(1_000_000),
        ),
        MySqlFunc::FromUnixtime => Value::Timestamp(
            value_to_i64(&values[0], "FROM_UNIXTIME")?
                .checked_mul(1_000_000)
                .ok_or_else(out_of_range)?,
        ),
        MySqlFunc::Basic(_) => unreachable!("handled above"),
        MySqlFunc::Uuid => Value::Varchar(version_one_uuid().to_string()),
        MySqlFunc::UuidToBin => {
            let bytes = uuid_bytes(&value_to_display_string(&values[0]))?;
            Value::Bytes(if swap(1)? {
                swap_time(&bytes, true)
            } else {
                bytes
            })
        }
        MySqlFunc::BinToUuid => {
            let Value::Bytes(bytes) = &values[0] else {
                return Err(DbError::TypeMismatch("BIN_TO_UUID requires bytes".into()));
            };
            if bytes.len() != 16 {
                return Err(DbError::TypeMismatch(
                    "BIN_TO_UUID requires 16 bytes".into(),
                ));
            }
            Value::Varchar(uuid_text(&if swap(1)? {
                swap_time(bytes, false)
            } else {
                bytes.clone()
            }))
        }
    })
}

/// `UUID()`: a version 1 value, as MySQL generates. Like MySQL without a
/// readable network address, the node is random for the process, marked
/// multicast so that it can never equal a real one (RFC 9562, 6.10).
fn version_one_uuid() -> trixdb_core::Uuid {
    static NODE: std::sync::OnceLock<[u8; 6]> = std::sync::OnceLock::new();
    let node = NODE.get_or_init(|| {
        let random = trixdb_core::Uuid::new_v4().into_bytes();
        let mut node = [0; 6];
        node.copy_from_slice(&random[..6]);
        node[0] |= 1;
        node
    });
    trixdb_core::Uuid::now_v1(node)
}
