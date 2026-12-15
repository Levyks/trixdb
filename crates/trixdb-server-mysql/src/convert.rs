//! Value, type and error conversion between TrixDB and the MySQL protocol.

use std::io::{self, Write};

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use opensrv_mysql::{
    Column, ColumnFlags, ColumnType, ErrorKind, ParamValue, ToMysqlValue, ValueInner,
};
use trixdb_core::{ColumnMeta, DataType, DbError, FaultContext, Phase, Value};

/// The protocol type and flags a column of `data_type` is described with.
pub(crate) fn column_type(data_type: &DataType) -> (ColumnType, ColumnFlags) {
    use ColumnType::*;
    let none = ColumnFlags::empty();
    match data_type {
        DataType::Int64 => (MYSQL_TYPE_LONGLONG, none),
        DataType::Unsigned { bits } => (
            match bits {
                0..=8 => MYSQL_TYPE_TINY,
                9..=16 => MYSQL_TYPE_SHORT,
                17..=32 => MYSQL_TYPE_LONG,
                _ => MYSQL_TYPE_LONGLONG,
            },
            ColumnFlags::UNSIGNED_FLAG,
        ),
        DataType::Decimal { .. } => (MYSQL_TYPE_NEWDECIMAL, none),
        DataType::Float64 => (MYSQL_TYPE_DOUBLE, none),
        DataType::Bool => (MYSQL_TYPE_TINY, none),
        DataType::Bytes => (MYSQL_TYPE_BLOB, ColumnFlags::BINARY_FLAG),
        DataType::Timestamp { .. } | DataType::Date | DataType::TimestampTz { .. } => {
            (MYSQL_TYPE_DATETIME, none)
        }
        DataType::DateOnly => (MYSQL_TYPE_DATE, none),
        DataType::Time { .. } => (MYSQL_TYPE_TIME, none),
        DataType::Json => (MYSQL_TYPE_JSON, none),
        _ => (MYSQL_TYPE_VAR_STRING, none),
    }
}

pub(crate) fn column(meta: &ColumnMeta) -> Column {
    let (coltype, mut colflags) = column_type(&meta.data_type);
    if !meta.nullable {
        colflags |= ColumnFlags::NOT_NULL_FLAG;
    }
    Column {
        table: String::new(),
        column: meta.name.clone(),
        coltype,
        colflags,
    }
}

/// One result value, encoded for either result protocol.
pub(crate) enum Cell {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    DateTime(NaiveDateTime),
    Date(NaiveDate),
    /// Signed microseconds of a `TIME`.
    Time(i64),
}

fn datetime(micros: i64) -> Option<NaiveDateTime> {
    DateTime::from_timestamp_micros(micros).map(|dt| dt.naive_utc())
}

pub(crate) fn cell(value: Value, data_type: &DataType) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Int(i64::from(b)),
        Value::Int64(v) if matches!(data_type, DataType::Unsigned { .. }) && v < 0 => {
            Cell::UInt(v as u64)
        }
        Value::Int64(v) => Cell::Int(v),
        Value::Float64(v) => Cell::Float(v),
        Value::Decimal(n) => Cell::Text(n.to_string()),
        Value::Varchar(s) => Cell::Text(s),
        Value::Bytes(b) => Cell::Bytes(b),
        Value::Timestamp(micros) => match data_type {
            DataType::DateOnly => datetime(micros).map_or(Cell::Null, |dt| Cell::Date(dt.date())),
            _ => datetime(micros).map_or(Cell::Null, Cell::DateTime),
        },
        Value::TimestampTz { utc_micros, .. } => {
            datetime(utc_micros).map_or(Cell::Null, Cell::DateTime)
        }
        Value::Time(micros) => Cell::Time(micros),
        Value::IntervalYm(months) => Cell::Text(trixdb_core::datetime::interval_ym_to_string(months)),
        Value::IntervalDs(micros) => Cell::Text(trixdb_core::datetime::interval_ds_to_string(micros)),
    }
}

fn time_text(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let micros = micros.unsigned_abs();
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let text = format!(
        "{sign}{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    );
    if fraction == 0 {
        text
    } else {
        format!("{text}.{fraction:06}")
    }
}

fn write_lenenc(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let len = bytes.len();
    if len < 251 {
        w.write_all(&[len as u8])?;
    } else if len < 1 << 16 {
        w.write_all(&[0xFC])?;
        w.write_all(&(len as u16).to_le_bytes())?;
    } else if len < 1 << 24 {
        w.write_all(&[0xFD])?;
        w.write_all(&(len as u32).to_le_bytes()[..3])?;
    } else {
        w.write_all(&[0xFE])?;
        w.write_all(&(len as u64).to_le_bytes())?;
    }
    w.write_all(bytes)
}

fn bad(cell: &str, c: &Column) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("tried to use {cell} as {:?}", c.coltype),
    )
}

impl ToMysqlValue for Cell {
    fn to_mysql_text<W: Write>(&self, w: &mut W) -> io::Result<()> {
        match self {
            Cell::Null => w.write_all(&[0xFB]),
            Cell::Int(v) => write_lenenc(w, v.to_string().as_bytes()),
            Cell::UInt(v) => write_lenenc(w, v.to_string().as_bytes()),
            Cell::Float(v) => write_lenenc(w, v.to_string().as_bytes()),
            Cell::Text(s) => write_lenenc(w, s.as_bytes()),
            Cell::Bytes(b) => write_lenenc(w, b),
            Cell::DateTime(dt) => dt.to_mysql_text(w),
            Cell::Date(d) => d.to_mysql_text(w),
            Cell::Time(micros) => write_lenenc(w, time_text(*micros).as_bytes()),
        }
    }

    fn to_mysql_bin<W: Write>(&self, w: &mut W, c: &Column) -> io::Result<()> {
        match self {
            Cell::Null => unreachable!("NULL is carried by the null bitmap"),
            Cell::Int(v) => match c.coltype {
                ColumnType::MYSQL_TYPE_LONGLONG => w.write_all(&v.to_le_bytes()),
                ColumnType::MYSQL_TYPE_LONG | ColumnType::MYSQL_TYPE_INT24 => {
                    w.write_all(&(*v as i32).to_le_bytes())
                }
                ColumnType::MYSQL_TYPE_SHORT | ColumnType::MYSQL_TYPE_YEAR => {
                    w.write_all(&(*v as i16).to_le_bytes())
                }
                ColumnType::MYSQL_TYPE_TINY => w.write_all(&(*v as i8).to_le_bytes()),
                _ => write_lenenc(w, v.to_string().as_bytes()),
            },
            Cell::UInt(v) => match c.coltype {
                ColumnType::MYSQL_TYPE_LONGLONG => w.write_all(&v.to_le_bytes()),
                ColumnType::MYSQL_TYPE_LONG | ColumnType::MYSQL_TYPE_INT24 => {
                    w.write_all(&(*v as u32).to_le_bytes())
                }
                ColumnType::MYSQL_TYPE_SHORT | ColumnType::MYSQL_TYPE_YEAR => {
                    w.write_all(&(*v as u16).to_le_bytes())
                }
                ColumnType::MYSQL_TYPE_TINY => w.write_all(&(*v as u8).to_le_bytes()),
                _ => write_lenenc(w, v.to_string().as_bytes()),
            },
            Cell::Float(v) => match c.coltype {
                ColumnType::MYSQL_TYPE_DOUBLE => w.write_all(&v.to_le_bytes()),
                ColumnType::MYSQL_TYPE_FLOAT => w.write_all(&(*v as f32).to_le_bytes()),
                _ => write_lenenc(w, v.to_string().as_bytes()),
            },
            Cell::Text(s) => write_lenenc(w, s.as_bytes()),
            Cell::Bytes(b) => write_lenenc(w, b),
            Cell::DateTime(dt) => match c.coltype {
                ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_TIMESTAMP => {
                    dt.to_mysql_bin(w, c)
                }
                _ => Err(bad("a datetime", c)),
            },
            Cell::Date(d) => d.to_mysql_bin(w, c),
            Cell::Time(micros) => match c.coltype {
                ColumnType::MYSQL_TYPE_TIME => {
                    let negative = *micros < 0;
                    let micros = micros.unsigned_abs();
                    let (seconds, fraction) = (micros / 1_000_000, (micros % 1_000_000) as u32);
                    if seconds == 0 && fraction == 0 {
                        return w.write_all(&[0]);
                    }
                    w.write_all(&[if fraction != 0 { 12 } else { 8 }, u8::from(negative)])?;
                    w.write_all(&((seconds / 86_400) as u32).to_le_bytes())?;
                    w.write_all(&[
                        (seconds % 86_400 / 3600) as u8,
                        (seconds % 3600 / 60) as u8,
                        (seconds % 60) as u8,
                    ])?;
                    if fraction != 0 {
                        w.write_all(&fraction.to_le_bytes())?;
                    }
                    Ok(())
                }
                _ => Err(bad("a time", c)),
            },
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
}

/// The value of a parameter a client bound to a prepared statement.
pub(crate) fn param_value(param: ParamValue<'_>) -> Result<trixdb_core::OwnedBind, DbError> {
    let blob = matches!(
        param.coltype,
        ColumnType::MYSQL_TYPE_BLOB
            | ColumnType::MYSQL_TYPE_TINY_BLOB
            | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
            | ColumnType::MYSQL_TYPE_LONG_BLOB
    );
    let coltype = param.coltype;
    Ok(match param.value.into_inner() {
        ValueInner::NULL => trixdb_core::OwnedBind {
            value: Value::Null,
            null_domain: mysql_null_domain(coltype),
        },
        ValueInner::Int(v) => trixdb_core::OwnedBind::value(Value::Int64(v)),
        ValueInner::UInt(v) => trixdb_core::OwnedBind::value(match i64::try_from(v) {
            Ok(v) => Value::Int64(v),
            Err(_) => Value::Decimal(
                v.to_string()
                    .parse()
                    .map_err(|_| DbError::TypeMismatch("unsigned parameter out of range".into()))?,
            ),
        }),
        ValueInner::Double(v) => trixdb_core::OwnedBind::value(Value::Float64(v)),
        ValueInner::Bytes(bytes) => trixdb_core::OwnedBind::value(match std::str::from_utf8(bytes) {
            Ok(text) if !blob => Value::Varchar(text.to_string()),
            _ => Value::Bytes(bytes.to_vec()),
        }),
        ValueInner::Date(bytes) => {
            trixdb_core::OwnedBind::value(Value::Timestamp(parse_datetime(bytes)?))
        }
        ValueInner::Datetime(bytes) => {
            trixdb_core::OwnedBind::value(Value::Timestamp(parse_datetime(bytes)?))
        }
        ValueInner::Time(bytes) => trixdb_core::OwnedBind::value(Value::Time(parse_time(bytes)?)),
    })
}

fn mysql_null_domain(coltype: ColumnType) -> Option<trixdb_core::Domain> {
    use trixdb_core::{DataType, Domain};
    let data_type = match coltype {
        ColumnType::MYSQL_TYPE_TINY
        | ColumnType::MYSQL_TYPE_SHORT
        | ColumnType::MYSQL_TYPE_INT24
        | ColumnType::MYSQL_TYPE_LONG
        | ColumnType::MYSQL_TYPE_LONGLONG => DataType::Int64,
        ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => DataType::Float64,
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => DataType::Decimal {
            precision: None,
            scale: None,
        },
        ColumnType::MYSQL_TYPE_VARCHAR
        | ColumnType::MYSQL_TYPE_VAR_STRING
        | ColumnType::MYSQL_TYPE_STRING
        | ColumnType::MYSQL_TYPE_ENUM
        | ColumnType::MYSQL_TYPE_SET => DataType::Varchar { max_len: None },
        ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BIT => DataType::Bytes,
        ColumnType::MYSQL_TYPE_DATE => DataType::DateOnly,
        ColumnType::MYSQL_TYPE_TIMESTAMP
        | ColumnType::MYSQL_TYPE_DATETIME => DataType::Timestamp { precision: 0 },
        ColumnType::MYSQL_TYPE_TIME => DataType::Time { precision: 0 },
        _ => return None,
    };
    Some(Domain::from_data_type(&data_type))
}

fn parse_datetime(bytes: &[u8]) -> Result<i64, DbError> {
    let bad = || DbError::TypeMismatch("malformed date parameter".into());
    if bytes.is_empty() {
        return Err(DbError::TypeMismatch("zero date parameter".into()));
    }
    if bytes.len() < 4 {
        return Err(bad());
    }
    let year = i32::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let (month, day) = (u32::from(bytes[2]), u32::from(bytes[3]));
    let (hour, minute, second) = if bytes.len() >= 7 {
        (u32::from(bytes[4]), u32::from(bytes[5]), u32::from(bytes[6]))
    } else {
        (0, 0, 0)
    };
    let micros = if bytes.len() >= 11 {
        u32::from_le_bytes([bytes[7], bytes[8], bytes[9], bytes[10]])
    } else {
        0
    };
    let dt = NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|d| d.and_hms_micro_opt(hour, minute, second, micros))
        .ok_or_else(bad)?;
    Ok(dt.and_utc().timestamp_micros())
}

fn parse_time(bytes: &[u8]) -> Result<i64, DbError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes.len() < 8 {
        return Err(DbError::TypeMismatch("malformed time parameter".into()));
    }
    let negative = bytes[0] != 0;
    let days = i64::from(u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]));
    let seconds = days * 86_400
        + i64::from(bytes[5]) * 3600
        + i64::from(bytes[6]) * 60
        + i64::from(bytes[7]);
    let micros = if bytes.len() >= 12 {
        i64::from(u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]))
    } else {
        0
    };
    let total = seconds * 1_000_000 + micros;
    Ok(if negative { -total } else { total })
}

/// Numbers the renderer emits that `opensrv-mysql` has no `ErrorKind` for
/// (using one would panic). They travel as the generic error carrying the
/// rendered text. Every other emitted number is put on the wire as itself.
const UNSUPPORTED_CODES: &[u16] = &[3105, 3730, 3819];

/// The protocol error for a condition surfaced in `phase`: number, SQLSTATE
/// and text all come from the MySQL renderer.
pub(crate) fn wire_error(error: &DbError, phase: Phase) -> (ErrorKind, Vec<u8>) {
    let diagnostic = trixdb_dialect_mysql::diagnose(
        error,
        &FaultContext::in_phase(phase),
        &Default::default(),
    );
    (kind_for(diagnostic.code), diagnostic.text.into_bytes())
}

/// The protocol error for a fault: the condition rendered with the phase and
/// failing row it carries.
pub(crate) fn wire_fault(fault: &trixdb_core::Fault) -> (ErrorKind, Vec<u8>) {
    let diagnostic = trixdb_dialect_mysql::render(fault, &Default::default());
    (kind_for(diagnostic.code), diagnostic.text.into_bytes())
}

fn kind_for(code: u32) -> ErrorKind {
    match u16::try_from(code) {
        Ok(code)
            if !UNSUPPORTED_CODES.contains(&code)
                && trixdb_dialect_mysql::EMITTED_CODES.contains(&code) =>
        {
            ErrorKind::from(code)
        }
        _ => ErrorKind::ER_UNKNOWN_ERROR,
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    fn emitted() -> &'static [u16] {
        trixdb_dialect_mysql::EMITTED_CODES
    }

    #[test]
    fn every_emitted_code_is_supported_or_explicitly_unsupported() {
        for code in emitted() {
            if UNSUPPORTED_CODES.contains(code) {
                assert!(matches!(kind_for(u32::from(*code)), ErrorKind::ER_UNKNOWN_ERROR));
            } else {
                // `ErrorKind::from` panics on a number the library lacks.
                let kind = ErrorKind::from(*code);
                assert_eq!(kind as u16, *code);
                assert_eq!(kind_for(u32::from(*code)) as u16, *code);
            }
        }
    }

    #[test]
    fn library_sqlstate_agrees_with_the_renderer() {
        for code in emitted().iter().filter(|c| !UNSUPPORTED_CODES.contains(c)) {
            let ours = trixdb_dialect_mysql::sqlstate(*code);
            let library = std::str::from_utf8(ErrorKind::from(*code).sqlstate()).unwrap();
            assert_eq!(ours, library, "SQLSTATE for {code}");
        }
    }
}
