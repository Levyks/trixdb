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
        DataType::Bytes | DataType::Blob => (MYSQL_TYPE_BLOB, ColumnFlags::BINARY_FLAG),
        DataType::Timestamp { .. }
        | DataType::Date
        | DataType::TimestampTz { .. }
        | DataType::TimestampLtz { .. } => (MYSQL_TYPE_DATETIME, none),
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
    let decimals = match &meta.data_type {
        DataType::Decimal {
            scale: Some(scale), ..
        } => u8::try_from(*scale).unwrap_or(0),
        _ => 0,
    };
    Column {
        table: String::new(),
        column: meta.name.clone(),
        coltype,
        colflags,
        decimals,
    }
}

/// Which MySQL result encoding a connection is writing. The encoder checks
/// descriptor/encoder agreement for both text and binary result sets (G20.B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResultMode {
    Text,
    Binary,
}

/// One result value, encoded for either result protocol.
#[derive(Debug, Clone, PartialEq)]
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
        Value::IntervalYm(months) => {
            Cell::Text(trixdb_core::datetime::interval_ym_to_string(months))
        }
        Value::IntervalDs(micros) => {
            Cell::Text(trixdb_core::datetime::interval_ds_to_string(micros))
        }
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

/// Encoder compiled once per result column from the negotiated descriptor.
#[derive(Debug, Clone)]
pub(crate) struct ColumnEncoder {
    pub(crate) column: Column,
    data_type: DataType,
    nullable: bool,
}

impl ColumnEncoder {
    pub(crate) fn new(meta: &ColumnMeta) -> Result<Self, DbError> {
        if meta.name.len() > 64 * 1024 {
            return Err(DbError::Internal(
                "result column heading exceeds the MySQL metadata budget".into(),
            ));
        }
        let (coltype, flags) = column_type(&meta.data_type);
        let column = column(meta);
        let expected_flags = flags
            | if meta.nullable {
                ColumnFlags::empty()
            } else {
                ColumnFlags::NOT_NULL_FLAG
            };
        if column.coltype != coltype || column.colflags != expected_flags {
            return Err(DbError::Internal(
                "result descriptor disagrees with the column encoder".into(),
            ));
        }
        Ok(Self {
            column,
            data_type: meta.data_type.clone(),
            nullable: meta.nullable,
        })
    }

    /// Encode `value` as the described column type. Schema inference is not
    /// exact for every expression, so a value of a neighbouring type is
    /// converted to the described one; a value the column cannot carry is an
    /// error, never bytes in the wrong layout.
    pub(crate) fn encode(&self, value: Value) -> Result<Cell, DbError> {
        if value.is_null() {
            if self.nullable {
                return Ok(Cell::Null);
            }
            return Err(DbError::Internal(format!(
                "NULL value for NOT NULL result column {}",
                self.column.column
            )));
        }
        let found = value.clone();
        self.conform(value).ok_or_else(|| {
            DbError::Internal(format!(
                "value {found:?} does not fit the {:?} result column {}",
                self.data_type, self.column.column
            ))
        })
    }

    fn conform(&self, value: Value) -> Option<Cell> {
        use ColumnType::*;
        Some(match self.column.coltype {
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG => {
                self.integer(value)?
            }
            MYSQL_TYPE_NEWDECIMAL => Cell::Text(match value {
                Value::Decimal(n) => n.to_string(),
                Value::Int64(v) => v.to_string(),
                Value::Bool(v) => i64::from(v).to_string(),
                Value::Float64(v) if v.is_finite() => v.to_string(),
                _ => return None,
            }),
            MYSQL_TYPE_DOUBLE => Cell::Float(match value {
                Value::Float64(v) => v,
                Value::Int64(v) => v as f64,
                Value::Decimal(n) => n.to_f64(),
                _ => return None,
            }),
            MYSQL_TYPE_BLOB => Cell::Bytes(match value {
                Value::Bytes(b) => b,
                Value::Varchar(s) => s.into_bytes(),
                _ => return None,
            }),
            MYSQL_TYPE_DATETIME => match cell(value, &self.data_type) {
                Cell::DateTime(dt) => Cell::DateTime(dt),
                Cell::Date(d) => Cell::DateTime(d.and_hms_opt(0, 0, 0)?),
                _ => return None,
            },
            MYSQL_TYPE_DATE => match cell(value, &self.data_type) {
                Cell::Date(d) => Cell::Date(d),
                _ => return None,
            },
            MYSQL_TYPE_TIME => match value {
                Value::Time(micros) => Cell::Time(micros),
                _ => return None,
            },
            // Character columns carry any value as its text.
            _ => match cell(value, &self.data_type) {
                Cell::Int(v) => Cell::Text(v.to_string()),
                Cell::UInt(v) => Cell::Text(v.to_string()),
                Cell::Float(v) => Cell::Text(v.to_string()),
                Cell::DateTime(dt) => Cell::Text(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
                Cell::Date(d) => Cell::Text(d.format("%Y-%m-%d").to_string()),
                Cell::Time(micros) => Cell::Text(time_text(micros)),
                other => other,
            },
        })
    }

    fn integer(&self, value: Value) -> Option<Cell> {
        let unsigned = self.column.colflags.contains(ColumnFlags::UNSIGNED_FLAG);
        let n: i128 = match value {
            // An unsigned column stores its upper half as the same 64 bits.
            Value::Int64(v) if unsigned => i128::from(v as u64),
            Value::Int64(v) => i128::from(v),
            Value::Bool(v) => i128::from(v),
            Value::Decimal(n) => n.to_i128()?,
            _ => return None,
        };
        let bits = match self.column.coltype {
            ColumnType::MYSQL_TYPE_TINY => 8,
            ColumnType::MYSQL_TYPE_SHORT => 16,
            ColumnType::MYSQL_TYPE_LONG => 32,
            _ => 64,
        };
        let (low, high) = if unsigned {
            (0, (1i128 << bits) - 1)
        } else {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        };
        if n < low || n > high {
            return None;
        }
        Some(match i64::try_from(n) {
            Ok(n) => Cell::Int(n),
            Err(_) => Cell::UInt(u64::try_from(n).ok()?),
        })
    }
}

/// Row encoder compiled from a result schema. Owns the column descriptors used
/// by the wire writer and validates each row width/type before a batch is
/// queued (G20.B).
#[derive(Debug, Clone)]
pub(crate) struct RowEncoder {
    columns: Vec<Column>,
    encoders: Vec<ColumnEncoder>,
}

impl RowEncoder {
    pub(crate) fn new(schema: &[ColumnMeta]) -> Result<Self, DbError> {
        let mut columns = Vec::with_capacity(schema.len());
        let mut encoders = Vec::with_capacity(schema.len());
        for meta in schema {
            let encoder = ColumnEncoder::new(meta)?;
            columns.push(encoder.column.clone());
            encoders.push(encoder);
        }
        Ok(Self { columns, encoders })
    }

    pub(crate) fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub(crate) fn encode_row(&self, values: Vec<Value>) -> Result<Vec<Cell>, DbError> {
        if values.len() != self.encoders.len() {
            return Err(DbError::Internal(format!(
                "result row has {} values for {} described columns",
                values.len(),
                self.encoders.len()
            )));
        }
        values
            .into_iter()
            .zip(&self.encoders)
            .map(|(value, encoder)| encoder.encode(value))
            .collect()
    }

    /// Exact bytes `opensrv-mysql` will write for this row (without the packet
    /// header), including the binary NULL bitmap. Used to enforce the protocol
    /// packet limit before the row reaches the socket (G20.B).
    pub(crate) fn wire_row_bytes(&self, row: &[Cell], mode: ResultMode) -> usize {
        struct Counter(usize);
        impl Write for Counter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0 += buf.len();
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut counter = Counter(0);
        match mode {
            ResultMode::Text => {
                for cell in row {
                    let _ = cell.to_mysql_text(&mut counter);
                }
                counter.0
            }
            ResultMode::Binary => {
                // 0x00 header + NULL bitmap ((columns + 7 + 2) / 8) + values.
                counter.0 += 1 + (self.columns.len() + 7 + 2) / 8;
                for (cell, column) in row.iter().zip(&self.columns) {
                    if !matches!(cell, Cell::Null) {
                        let _ = cell.to_mysql_bin(&mut counter, column);
                    }
                }
                counter.0
            }
        }
    }
}

/// The value of a parameter a client bound to a prepared statement.
pub(crate) fn param_value(param: ParamValue<'_>) -> Result<Value, DbError> {
    let blob = matches!(
        param.coltype,
        ColumnType::MYSQL_TYPE_BLOB
            | ColumnType::MYSQL_TYPE_TINY_BLOB
            | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
            | ColumnType::MYSQL_TYPE_LONG_BLOB
    );
    // The wire type that accompanies a NULL is the client library's buffer
    // type, not a declared domain: MySQL ignores it, so it is not asserted.
    Ok(match param.value.into_inner() {
        ValueInner::NULL => Value::Null,
        ValueInner::Int(v) => Value::Int64(v),
        ValueInner::UInt(v) => {
            match i64::try_from(v) {
                Ok(v) => Value::Int64(v),
                Err(_) => Value::Decimal(v.to_string().parse().map_err(|_| {
                    DbError::TypeMismatch("unsigned parameter out of range".into())
                })?),
            }
        }
        ValueInner::Double(v) => Value::Float64(v),
        ValueInner::Bytes(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if !blob => Value::Varchar(text.to_string()),
            _ => Value::Bytes(bytes.to_vec()),
        },
        ValueInner::Date(bytes) => Value::Timestamp(parse_datetime(bytes)?),
        ValueInner::Datetime(bytes) => Value::Timestamp(parse_datetime(bytes)?),
        ValueInner::Time(bytes) => Value::Time(parse_time(bytes)?),
    })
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
        (
            u32::from(bytes[4]),
            u32::from(bytes[5]),
            u32::from(bytes[6]),
        )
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
    let seconds =
        days * 86_400 + i64::from(bytes[5]) * 3600 + i64::from(bytes[6]) * 60 + i64::from(bytes[7]);
    let micros = if bytes.len() >= 12 {
        i64::from(u32::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11],
        ]))
    } else {
        0
    };
    let total = seconds * 1_000_000 + micros;
    Ok(if negative { -total } else { total })
}

/// The protocol error for a condition surfaced in `phase`: number, SQLSTATE
/// and text all come from the MySQL renderer.
pub(crate) fn wire_error(error: &DbError, phase: Phase) -> (ErrorKind, Vec<u8>) {
    let diagnostic =
        trixdb_engine::mysql::diagnose(error, &FaultContext::in_phase(phase), &Default::default());
    (kind_for(diagnostic.code), diagnostic.text.into_bytes())
}

/// The protocol error for a fault: the condition rendered with the phase and
/// failing row it carries.
pub(crate) fn wire_fault(fault: &trixdb_core::Fault) -> (ErrorKind, Vec<u8>) {
    let diagnostic = trixdb_engine::mysql::render(fault, &Default::default());
    (kind_for(diagnostic.code), diagnostic.text.into_bytes())
}

fn kind_for(code: u32) -> ErrorKind {
    match u16::try_from(code) {
        Ok(code) if trixdb_engine::mysql::EMITTED_CODES.contains(&code) => ErrorKind::from(code),
        _ => ErrorKind::ER_UNKNOWN_ERROR,
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    fn emitted() -> &'static [u16] {
        trixdb_engine::mysql::EMITTED_CODES
    }

    #[test]
    fn every_emitted_code_is_supported() {
        for code in emitted() {
            // `ErrorKind::from` panics on a number the library lacks.
            let kind = ErrorKind::from(*code);
            assert_eq!(kind as u16, *code);
            assert_eq!(kind_for(u32::from(*code)) as u16, *code);
        }
    }

    #[test]
    fn library_sqlstate_agrees_with_the_renderer() {
        for code in emitted() {
            let ours = trixdb_engine::mysql::sqlstate(*code);
            let library = std::str::from_utf8(ErrorKind::from(*code).sqlstate()).unwrap();
            assert_eq!(ours, library, "SQLSTATE for {code}");
        }
    }
}

#[cfg(test)]
mod encoder_tests {
    use super::*;

    fn meta(name: &str, data_type: DataType, nullable: bool) -> ColumnMeta {
        ColumnMeta::new(name, data_type, nullable)
    }

    #[test]
    fn descriptor_and_encoder_agree_on_null_map_and_binary_width() {
        let schema = vec![
            meta("id", DataType::Int64, false),
            meta("note", DataType::Varchar { max_len: Some(20) }, true),
        ];
        let encoder = RowEncoder::new(&schema).unwrap();
        let cells = encoder
            .encode_row(vec![Value::Int64(7), Value::Null])
            .unwrap();
        assert_eq!(cells[0], Cell::Int(7));
        assert_eq!(cells[1], Cell::Null);
        // Binary row: 0x00 header, one NULL-map byte for two columns, 8-byte
        // little-endian integer; the NULL column contributes no payload bytes.
        assert_eq!(
            encoder.wire_row_bytes(&cells, ResultMode::Binary),
            1 + 1 + 8
        );
        let mut binary = Vec::new();
        cells[0]
            .to_mysql_bin(&mut binary, &encoder.columns()[0])
            .unwrap();
        assert_eq!(binary, 7i64.to_le_bytes());
        let mut null_text = Vec::new();
        cells[1].to_mysql_text(&mut null_text).unwrap();
        assert_eq!(null_text, [0xFB]);
    }

    #[test]
    fn exact_numeric_timezone_embedded_nul_and_long_heading_bytes() {
        let long_name = "c".repeat(300);
        let schema = vec![
            meta(
                &long_name,
                DataType::Decimal {
                    precision: Some(38),
                    scale: Some(18),
                },
                false,
            ),
            meta("tz", DataType::TimestampTz { precision: 6 }, true),
            meta("text", DataType::Varchar { max_len: None }, true),
        ];
        let encoder = RowEncoder::new(&schema).unwrap();
        assert_eq!(encoder.columns()[0].column, long_name);
        assert_eq!(
            encoder.columns()[0].coltype,
            ColumnType::MYSQL_TYPE_NEWDECIMAL
        );
        assert_eq!(
            encoder.columns()[1].coltype,
            ColumnType::MYSQL_TYPE_DATETIME
        );

        let decimal = "-12345678901234567890.123456789012345678";
        let cells = encoder
            .encode_row(vec![
                Value::Decimal(decimal.parse().unwrap()),
                Value::TimestampTz {
                    utc_micros: 0,
                    offset_minutes: -210,
                },
                Value::Varchar("a\0b".into()),
            ])
            .unwrap();
        let mut decimal_text = Vec::new();
        cells[0].to_mysql_text(&mut decimal_text).unwrap();
        assert_eq!(decimal_text[0] as usize, decimal.len());
        assert_eq!(&decimal_text[1..], decimal.as_bytes());

        let mut tz_text = Vec::new();
        cells[1].to_mysql_text(&mut tz_text).unwrap();
        assert_eq!(&tz_text[1..], b"1970-01-01 00:00:00");

        let mut nul_text = Vec::new();
        cells[2].to_mysql_text(&mut nul_text).unwrap();
        assert_eq!(nul_text, vec![3, b'a', 0, b'b']);
        assert_eq!(
            encoder.wire_row_bytes(&cells, ResultMode::Text),
            decimal_text.len() + tz_text.len() + nul_text.len()
        );
    }

    #[test]
    fn loosely_inferred_values_are_converted_to_the_described_type() {
        let schema = vec![
            meta("total", DataType::Int64, true),
            meta(
                "price",
                DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                true,
            ),
            meta("label", DataType::Varchar { max_len: None }, true),
        ];
        let encoder = RowEncoder::new(&schema).unwrap();
        let cells = encoder
            .encode_row(vec![
                Value::Decimal("42".parse().unwrap()),
                Value::Int64(7),
                Value::Int64(9),
            ])
            .unwrap();
        assert_eq!(
            cells,
            [
                Cell::Int(42),
                Cell::Text("7".into()),
                Cell::Text("9".into())
            ]
        );
        // A fraction cannot travel in an 8-byte integer slot.
        assert!(
            encoder
                .encode_row(vec![
                    Value::Decimal("1.5".parse().unwrap()),
                    Value::Null,
                    Value::Null
                ])
                .is_err()
        );
        let tiny = RowEncoder::new(&[meta("t", DataType::Unsigned { bits: 8 }, true)]).unwrap();
        assert_eq!(
            tiny.encode_row(vec![Value::Int64(255)]).unwrap(),
            [Cell::Int(255)]
        );
        assert!(tiny.encode_row(vec![Value::Int64(256)]).is_err());
    }

    #[test]
    fn encoder_rejects_row_width_type_and_not_null_disagreements() {
        let schema = vec![meta("id", DataType::Int64, false)];
        let encoder = RowEncoder::new(&schema).unwrap();
        assert!(encoder.encode_row(vec![]).is_err());
        assert!(encoder.encode_row(vec![Value::Null]).is_err());
        let nullable = RowEncoder::new(&[meta("id", DataType::Int64, true)]).unwrap();
        assert!(
            nullable
                .encode_row(vec![Value::Varchar("7".into())])
                .is_err()
        );
        assert!(
            ColumnEncoder::new(&meta(&"x".repeat(64 * 1024 + 1), DataType::Int64, true)).is_err()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte fixtures for NULL, exact numerics, embedded zeros and a long
    /// heading (G20.B).
    #[test]
    fn descriptors_and_encoded_values_agree_byte_for_byte() {
        let heading = "h".repeat(300);
        let schema = [
            ColumnMeta::new(
                heading.clone(),
                DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                true,
            ),
            ColumnMeta::new("b", DataType::Bytes, true),
        ];
        let encoder = RowEncoder::new(&schema).unwrap();
        assert_eq!(encoder.columns()[0].column, heading);
        assert_eq!(
            encoder.columns()[0].coltype,
            ColumnType::MYSQL_TYPE_NEWDECIMAL
        );

        let exact = "12345678901234567890.000000001";
        let cells = encoder
            .encode_row(vec![
                Value::Decimal(exact.parse().unwrap()),
                Value::Bytes(vec![0, 1, 0]),
            ])
            .unwrap();
        let mut text = Vec::new();
        for cell in &cells {
            cell.to_mysql_text(&mut text).unwrap();
        }
        let mut expected = vec![exact.len() as u8];
        expected.extend_from_slice(exact.as_bytes());
        expected.extend_from_slice(&[3, 0, 1, 0]);
        assert_eq!(text, expected);

        let null = encoder.encode_row(vec![Value::Null, Value::Null]).unwrap();
        let mut bytes = Vec::new();
        for cell in &null {
            cell.to_mysql_text(&mut bytes).unwrap();
        }
        assert_eq!(bytes, [0xFB, 0xFB]);
    }
}
