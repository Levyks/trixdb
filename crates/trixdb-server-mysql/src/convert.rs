//! Value, type and error conversion between TrixDB and the MySQL protocol.

#[allow(unused_imports)]
use std::io::{self, Write};

use opensrv_mysql::{
    Column, ColumnFlags, ColumnType, ErrorCode, ErrorKind, ParamValue, ToMysqlValue, ValueInner,
};
use trixdb_core::{
    CharsetId, CollationId, ColumnMeta, DataType, DbError, FaultContext, Phase, Value,
};
use trixdb_engine::mysql_values::temporal::{Fields, Kind};
use trixdb_engine::mysql_values::{Class, NOT_FIXED, Ty, convert};

/// The protocol type and flags a column of `data_type` is described with.
pub(crate) fn column_type(data_type: &DataType) -> (ColumnType, ColumnFlags) {
    use ColumnType::*;
    let none = ColumnFlags::empty();
    let binary = ColumnFlags::BINARY_FLAG;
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
        DataType::Float32 => (MYSQL_TYPE_FLOAT, none),
        DataType::Year => (
            MYSQL_TYPE_YEAR,
            ColumnFlags::UNSIGNED_FLAG | ColumnFlags::ZEROFILL_FLAG,
        ),
        DataType::Bit { .. } => (MYSQL_TYPE_BIT, ColumnFlags::UNSIGNED_FLAG),
        DataType::Bool => (MYSQL_TYPE_TINY, none),
        DataType::Bytes | DataType::Blob => (MYSQL_TYPE_BLOB, binary | ColumnFlags::BLOB_FLAG),
        DataType::Geometry { .. } => (MYSQL_TYPE_GEOMETRY, binary | ColumnFlags::BLOB_FLAG),
        DataType::Timestamp { .. } | DataType::Date | DataType::TimestampTz { .. } => {
            (MYSQL_TYPE_DATETIME, binary)
        }
        DataType::TimestampLtz { .. } => (MYSQL_TYPE_TIMESTAMP, binary),
        DataType::DateOnly => (MYSQL_TYPE_DATE, binary),
        DataType::Time { .. } => (MYSQL_TYPE_TIME, binary),
        DataType::Json => (MYSQL_TYPE_JSON, binary | ColumnFlags::BLOB_FLAG),
        DataType::Enum { .. } => (MYSQL_TYPE_STRING, ColumnFlags::ENUM_FLAG),
        DataType::Set { .. } => (MYSQL_TYPE_STRING, ColumnFlags::SET_FLAG),
        // TEXT columns have no declared length.
        DataType::Collated { max_len: None, .. } => (MYSQL_TYPE_BLOB, ColumnFlags::BLOB_FLAG),
        _ => (MYSQL_TYPE_VAR_STRING, none),
    }
}

/// The type MySQL's conversions give the values of `data_type`.
fn value_type(data_type: &DataType) -> Ty {
    Ty::of_column(data_type, "")
}

pub(crate) fn column(meta: &ColumnMeta) -> Column {
    let (coltype, mut colflags) = column_type(&meta.data_type);
    if !meta.nullable {
        colflags |= ColumnFlags::NOT_NULL_FLAG;
    }
    let ty = value_type(&meta.data_type);
    let text = ty.is_textual() && !ty.is_binary_text()
        || matches!(
            meta.data_type,
            DataType::Varchar { .. } | DataType::Enum { .. } | DataType::Set { .. }
        );
    let (collation, length) = if text {
        let collation = match &meta.data_type {
            DataType::Collated { collation, .. }
                if collation.charset() == CollationId::UTF8MB4_0900_AI_CI.charset() =>
            {
                *collation
            }
            _ => CollationId::UTF8MB4_0900_AI_CI,
        };
        (collation.id(), ty.len.saturating_mul(4))
    } else {
        (CollationId::BINARY.id(), ty.len)
    };
    Column {
        table: String::new(),
        column: meta.name.clone(),
        coltype,
        colflags,
        decimals: match ty.class {
            Class::Str | Class::Enum | Class::Set | Class::Json | Class::Geometry => 0,
            _ => ty.dec.min(NOT_FIXED),
        },
        collation,
        length,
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
    /// A `FLOAT`, whose text shows fewer digits.
    Single(f64),
    Text(String),
    Bytes(Vec<u8>),
    /// A date, or a date and time with that many decimals shown.
    DateTime(Fields, u8),
    /// Signed microseconds of a `TIME` and the decimals shown.
    Time(i64, u8),
    /// Bytes at `start..start + len` of the batch's byte arena, sent as they
    /// are; written through [`WireCell`], which holds the arena.
    Span {
        start: u32,
        len: u32,
    },
}

/// A cell with the byte arena its batch wrote spans into.
#[derive(Clone, Copy)]
pub(crate) struct WireCell<'a> {
    pub(crate) cell: &'a Cell,
    pub(crate) arena: &'a [u8],
}

/// Whether a decimal type has no declared precision or scale and so shows
/// values in their canonical form rather than padded to a fixed scale.
fn unbounded_decimal(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Decimal {
            precision: None,
            scale: None
        } | DataType::BinaryDecimal { .. }
    )
}

fn decimal_text(value: &Value, data_type: &DataType, ty: &Ty) -> Option<String> {
    if !unbounded_decimal(data_type) {
        return convert::to_text(value, ty);
    }
    Some(match value {
        Value::Decimal(v) => v.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Bool(flag) => i64::from(*flag).to_string(),
        Value::Float64(v) if v.is_finite() => trixdb_engine::mysql_values::double_text(*v),
        _ => return None,
    })
}

pub(crate) fn cell(value: Value, data_type: &DataType) -> Cell {
    let ty = value_type(data_type);
    match value {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Int(i64::from(b)),
        Value::Int64(v) if matches!(data_type, DataType::Unsigned { .. }) && v < 0 => {
            Cell::UInt(v as u64)
        }
        Value::Int64(_) | Value::Decimal(_) if ty.class == Class::Bit => {
            Cell::Bytes(convert::to_bytes(&value, &ty).unwrap_or_default())
        }
        Value::Int64(v) => Cell::Int(v),
        Value::Float64(v) if ty.class == Class::Float => Cell::Single(v),
        Value::Float64(v) => Cell::Float(v),
        Value::Decimal(_) => Cell::Text(decimal_text(&value, data_type, &ty).unwrap_or_default()),
        Value::Varchar(s) => Cell::Text(match data_type {
            DataType::Text(text) if text.is_fixed() => s.trim_end_matches(' ').to_string(),
            _ => s,
        }),
        Value::Uuid(id) => Cell::Text(trixdb_core::Uuid::from_bytes(id).to_string()),
        Value::Bytes(b) => Cell::Bytes(b),
        Value::Timestamp(micros) => {
            let kind = match data_type {
                DataType::DateOnly => Kind::Date,
                _ => Kind::DateTime,
            };
            Cell::DateTime(Fields::from_micros(micros, kind), ty.dec.min(6))
        }
        Value::TimestampTz { utc_micros, .. } => Cell::DateTime(
            Fields::from_micros(utc_micros, Kind::DateTime),
            ty.dec.min(6),
        ),
        Value::Time(micros) => Cell::Time(micros, ty.dec.min(6)),
        Value::IntervalYm(months) => {
            Cell::Text(trixdb_core::datetime::interval_ym_to_string(months))
        }
        Value::IntervalDs(micros) => {
            Cell::Text(trixdb_core::datetime::interval_ds_to_string(micros))
        }
    }
}

/// The kind of `value`, for an error message that does not copy it.
fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "NULL",
        Value::Bool(_) => "boolean",
        Value::Int64(_) => "integer",
        Value::Float64(_) => "double",
        Value::Decimal(_) => "decimal",
        Value::Varchar(_) => "text",
        Value::Bytes(_) => "binary",
        Value::Uuid(_) => "UUID",
        Value::Timestamp(_) | Value::TimestampTz { .. } => "datetime",
        Value::Time(_) => "time",
        Value::IntervalYm(_) | Value::IntervalDs(_) => "interval",
    }
}

/// Write an integer as its decimal text, length-encoded, formatted on the
/// stack.
fn write_lenenc_integer<W: Write>(w: &mut W, value: impl std::fmt::Display) -> io::Result<()> {
    let mut digits = [0u8; 24];
    let free = {
        let mut rest = &mut digits[..];
        write!(rest, "{value}")?;
        rest.len()
    };
    write_lenenc(w, &digits[..digits.len() - free])
}

impl Cell {
    /// [`Self::text`], moving text the cell already holds.
    fn into_text(self) -> Option<String> {
        match self {
            Cell::Text(text) => Some(text),
            other => other.text(),
        }
    }

    /// The value as the text protocol sends it.
    fn text(&self) -> Option<String> {
        Some(match self {
            // A span's bytes are in its batch's arena, written by `WireCell`.
            Cell::Null | Cell::Bytes(_) | Cell::Span { .. } => return None,
            Cell::Int(v) => v.to_string(),
            Cell::UInt(v) => v.to_string(),
            Cell::Float(v) => trixdb_engine::mysql_values::double_text(*v),
            Cell::Single(v) => trixdb_engine::mysql_values::float_text(*v),
            Cell::Text(s) => s.clone(),
            Cell::DateTime(fields, decimals) => {
                if fields.micros == 0 {
                    fields.text(0)
                } else {
                    fields.text(*decimals)
                }
            }
            Cell::Time(micros, decimals) => Fields::from_time(*micros).text(*decimals),
        })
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
        WireCell {
            cell: self,
            arena: &[],
        }
        .to_mysql_text(w)
    }

    fn to_mysql_bin<W: Write>(&self, w: &mut W, c: &Column) -> io::Result<()> {
        WireCell {
            cell: self,
            arena: &[],
        }
        .to_mysql_bin(w, c)
    }

    fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
}

impl WireCell<'_> {
    fn span(&self, start: u32, len: u32) -> io::Result<&[u8]> {
        let start = start as usize;
        self.arena
            .get(start..start + len as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "cell outside its arena"))
    }
}

impl ToMysqlValue for WireCell<'_> {
    fn to_mysql_text<W: Write>(&self, w: &mut W) -> io::Result<()> {
        match self.cell {
            Cell::Span { start, len } => write_lenenc(w, self.span(*start, *len)?),
            Cell::Null => w.write_all(&[0xFB]),
            Cell::Text(s) => write_lenenc(w, s.as_bytes()),
            Cell::Bytes(b) => write_lenenc(w, b),
            Cell::Int(v) => write_lenenc_integer(w, v),
            Cell::UInt(v) => write_lenenc_integer(w, v),
            other => write_lenenc(w, other.text().unwrap_or_default().as_bytes()),
        }
    }

    fn to_mysql_bin<W: Write>(&self, w: &mut W, c: &Column) -> io::Result<()> {
        match self.cell {
            Cell::Span { start, len } => write_lenenc(w, self.span(*start, *len)?),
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
            Cell::Float(v) | Cell::Single(v) => match c.coltype {
                ColumnType::MYSQL_TYPE_DOUBLE => w.write_all(&v.to_le_bytes()),
                ColumnType::MYSQL_TYPE_FLOAT => w.write_all(&(*v as f32).to_le_bytes()),
                _ => write_lenenc(w, v.to_string().as_bytes()),
            },
            Cell::Text(s) => write_lenenc(w, s.as_bytes()),
            Cell::Bytes(b) => write_lenenc(w, b),
            Cell::DateTime(fields, _) => match c.coltype {
                ColumnType::MYSQL_TYPE_DATETIME
                | ColumnType::MYSQL_TYPE_TIMESTAMP
                | ColumnType::MYSQL_TYPE_DATE => {
                    let time = [fields.hour, fields.minute, fields.second].map(|part| part as u8);
                    // Trailing zero parts are left out.
                    let len = if fields.micros != 0 {
                        11
                    } else if time != [0; 3] {
                        7
                    } else if fields.is_zero_date() {
                        0
                    } else {
                        4
                    };
                    w.write_all(&[len])?;
                    if len >= 4 {
                        w.write_all(&(fields.year as u16).to_le_bytes())?;
                        w.write_all(&[fields.month as u8, fields.day as u8])?;
                    }
                    if len >= 7 {
                        w.write_all(&time)?;
                    }
                    if len == 11 {
                        w.write_all(&(fields.micros as u32).to_le_bytes())?;
                    }
                    Ok(())
                }
                _ => Err(bad("a datetime", c)),
            },
            Cell::Time(micros, _) => match c.coltype {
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
        matches!(self.cell, Cell::Null)
    }
}

/// Encoder compiled once per result column from the negotiated descriptor.
#[derive(Debug, Clone)]
pub(crate) struct ColumnEncoder {
    pub(crate) column: Column,
    data_type: DataType,
    nullable: bool,
    /// The character set text is sent in, when it is not UTF-8.
    results: Option<CharsetId>,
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
            results: None,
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
        // The value moves into the cell; an error names only its kind.
        let found = value_kind(&value);
        self.conform(value).ok_or_else(|| {
            DbError::Internal(format!(
                "a {found} value does not fit the {:?} result column {}",
                self.data_type, self.column.column
            ))
        })
    }

    /// [`Self::encode`] without taking `value`: text that a character column
    /// sends as it is goes into `arena` as a span, so the caller keeps its
    /// value buffers. Other values take the owned path on a copy.
    pub(crate) fn encode_ref(&self, value: &Value, arena: &mut Vec<u8>) -> Result<Cell, DbError> {
        if let Value::Varchar(text) = value
            && self.sends_text_as_is()
            && let (Ok(start), Ok(len)) = (u32::try_from(arena.len()), u32::try_from(text.len()))
            && start.checked_add(len).is_some()
        {
            arena.extend_from_slice(text.as_bytes());
            return Ok(Cell::Span { start, len });
        }
        self.encode(value.clone())
    }

    /// Whether [`Self::conform`] sends a text value's own bytes: a character
    /// column, not CHAR (whose trailing blanks are trimmed), in a result
    /// character set that needs no transcoding.
    fn sends_text_as_is(&self) -> bool {
        use ColumnType::*;
        let character = !matches!(
            self.column.coltype,
            MYSQL_TYPE_TINY
                | MYSQL_TYPE_SHORT
                | MYSQL_TYPE_LONG
                | MYSQL_TYPE_LONGLONG
                | MYSQL_TYPE_YEAR
                | MYSQL_TYPE_NEWDECIMAL
                | MYSQL_TYPE_DOUBLE
                | MYSQL_TYPE_FLOAT
                | MYSQL_TYPE_BIT
                | MYSQL_TYPE_GEOMETRY
                | MYSQL_TYPE_DATETIME
                | MYSQL_TYPE_TIMESTAMP
                | MYSQL_TYPE_DATE
                | MYSQL_TYPE_TIME
        );
        character
            && !matches!(&self.data_type, DataType::Text(text) if text.is_fixed())
            && !matches!(self.results, Some(charset) if !charset.is_unicode() || charset.max_bytes() < 3)
    }

    fn conform(&self, value: Value) -> Option<Cell> {
        use ColumnType::*;
        let ty = value_type(&self.data_type);
        Some(match self.column.coltype {
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_YEAR => self.integer(value)?,
            MYSQL_TYPE_NEWDECIMAL => Cell::Text(decimal_text(&value, &self.data_type, &ty)?),
            MYSQL_TYPE_DOUBLE | MYSQL_TYPE_FLOAT => {
                let number = match value {
                    Value::Float64(v) => v,
                    Value::Int64(v) => v as f64,
                    Value::Bool(v) => f64::from(u8::from(v)),
                    Value::Decimal(n) => n.to_f64(),
                    _ => return None,
                };
                if self.column.coltype == MYSQL_TYPE_FLOAT {
                    Cell::Single(number)
                } else {
                    Cell::Float(number)
                }
            }
            MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY => match cell(value, &self.data_type) {
                bytes @ Cell::Bytes(_) => bytes,
                _ => return None,
            },
            MYSQL_TYPE_DATETIME | MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_DATE => {
                match cell(value, &self.data_type) {
                    date @ Cell::DateTime(..) => date,
                    _ => return None,
                }
            }
            MYSQL_TYPE_TIME => match value {
                Value::Time(_) => cell(value, &self.data_type),
                _ => return None,
            },
            // Character columns carry any value as its text, in the character
            // set the client asked for.
            _ => match cell(value, &self.data_type) {
                Cell::Bytes(bytes) => Cell::Bytes(bytes),
                other => {
                    let text = other.into_text()?;
                    match self.results {
                        Some(charset) if !charset.is_unicode() || charset.max_bytes() < 3 => {
                            Cell::Bytes(charset.encode(&text).0)
                        }
                        _ => Cell::Text(text),
                    }
                }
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

    /// Send text in `results`, the session's `character_set_results`.
    pub(crate) fn with_results(mut self, results: Option<CharsetId>) -> Self {
        let results = results.filter(|charset| !charset.name().starts_with("utf8"));
        for encoder in &mut self.encoders {
            encoder.results = results;
            if let Some(charset) = results
                && encoder.column.collation != CollationId::BINARY.id()
            {
                encoder.column.collation = charset.default_collation().id();
            }
        }
        for (column, encoder) in self.columns.iter_mut().zip(&self.encoders) {
            column.clone_from(&encoder.column);
        }
        self
    }

    pub(crate) fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Encode a row, taking its values and leaving the vector empty for the
    /// cursor to reuse.
    pub(crate) fn encode_row(&self, values: &mut Vec<Value>) -> Result<Vec<Cell>, DbError> {
        let mut cells = Vec::with_capacity(values.len());
        self.encode_row_into(values, &mut cells)?;
        Ok(cells)
    }

    /// Append a row's cells to `out`, which may hold earlier rows of the same
    /// batch, reading the values in place (see [`ColumnEncoder::encode_ref`]).
    /// On error `out` keeps only the earlier rows.
    pub(crate) fn encode_row_ref(
        &self,
        values: &[Value],
        arena: &mut Vec<u8>,
        out: &mut Vec<Cell>,
    ) -> Result<(), DbError> {
        if values.len() != self.encoders.len() {
            return Err(DbError::Internal(format!(
                "result row has {} values for {} described columns",
                values.len(),
                self.encoders.len()
            )));
        }
        let start = out.len();
        for (value, encoder) in values.iter().zip(&self.encoders) {
            match encoder.encode_ref(value, arena) {
                Ok(cell) => out.push(cell),
                Err(error) => {
                    out.truncate(start);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Append a row's cells to `out`, which may hold earlier rows of the same
    /// batch. On error `out` keeps only the earlier rows.
    pub(crate) fn encode_row_into(
        &self,
        values: &mut Vec<Value>,
        out: &mut Vec<Cell>,
    ) -> Result<(), DbError> {
        if values.len() != self.encoders.len() {
            return Err(DbError::Internal(format!(
                "result row has {} values for {} described columns",
                values.len(),
                self.encoders.len()
            )));
        }
        let start = out.len();
        for (value, encoder) in values.drain(..).zip(&self.encoders) {
            match encoder.encode(value) {
                Ok(cell) => out.push(cell),
                Err(error) => {
                    out.truncate(start);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Exact bytes `opensrv-mysql` will write for this row (without the packet
    /// header), including the binary NULL bitmap. Used to enforce the protocol
    /// packet limit before the row reaches the socket (G20.B).
    pub(crate) fn wire_row_bytes(&self, row: &[Cell], arena: &[u8], mode: ResultMode) -> usize {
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
                    let _ = WireCell { cell, arena }.to_mysql_text(&mut counter);
                }
                counter.0
            }
            ResultMode::Binary => {
                // 0x00 header + NULL bitmap ((columns + 7 + 2) / 8) + values.
                counter.0 += 1 + (self.columns.len() + 7 + 2) / 8;
                for (cell, column) in row.iter().zip(&self.columns) {
                    if !matches!(cell, Cell::Null) {
                        let _ = WireCell { cell, arena }.to_mysql_bin(&mut counter, column);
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
    // MySQL binary DATE/DATETIME payloads are the fixed 0, 4, 7 or 11 byte
    // forms.
    if !matches!(bytes.len(), 0 | 4 | 7 | 11) {
        return Err(DbError::TypeMismatch("malformed date parameter".into()));
    }
    let byte = |at: usize| i64::from(bytes.get(at).copied().unwrap_or(0));
    let micros = byte(7) | byte(8) << 8 | byte(9) << 16 | byte(10) << 24;
    let fields = Fields {
        kind: Kind::DateTime,
        year: byte(0) | byte(1) << 8,
        month: byte(2),
        day: byte(3),
        hour: byte(4),
        minute: byte(5),
        second: byte(6),
        micros,
        negative: false,
    };
    if fields.month > 12
        || fields.day > 31
        || fields.hour > 23
        || fields.minute > 59
        || fields.second > 59
        || fields.micros > 999_999
    {
        return Err(DbError::TypeMismatch("malformed date parameter".into()));
    }
    Ok(fields.to_micros())
}

fn parse_time(bytes: &[u8]) -> Result<i64, DbError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    // MySQL binary TIME payloads are the 8 or 12 byte forms only.
    if !matches!(bytes.len(), 8 | 12) {
        return Err(DbError::TypeMismatch("malformed time parameter".into()));
    }
    let negative = bytes[0] != 0;
    let days = i64::from(u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]));
    let (hour, minute, second) = (bytes[5], bytes[6], bytes[7]);
    if hour > 23 || minute > 59 || second > 59 {
        return Err(DbError::TypeMismatch("malformed time parameter".into()));
    }
    let micros = if bytes.len() == 12 {
        u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]])
    } else {
        0
    };
    if micros >= 1_000_000 {
        return Err(DbError::TypeMismatch("malformed time parameter".into()));
    }
    let out_of_range = || DbError::TypeMismatch("time parameter out of range".into());
    let seconds = days
        .checked_mul(86_400)
        .and_then(|value| {
            value.checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))
        })
        .ok_or_else(out_of_range)?;
    let total = seconds
        .checked_mul(1_000_000)
        .and_then(|value| value.checked_add(i64::from(micros)))
        .ok_or_else(out_of_range)?;
    Ok(if negative { -total } else { total })
}

/// The protocol error for a condition surfaced in `phase`: number, SQLSTATE
/// and text all come from the MySQL renderer.
pub(crate) fn wire_error(error: &DbError, phase: Phase) -> (ErrorCode, Vec<u8>) {
    let diagnostic =
        trixdb_sql::mysql::diagnose(error, &FaultContext::in_phase(phase), &Default::default());
    (error_code(&diagnostic), diagnostic.text.into_bytes())
}

/// The protocol error for a fault: the condition rendered with the phase and
/// failing row it carries.
pub(crate) fn wire_fault(fault: &trixdb_core::Fault) -> (ErrorCode, Vec<u8>) {
    let diagnostic = trixdb_sql::mysql::render(fault, &Default::default());
    (error_code(&diagnostic), diagnostic.text.into_bytes())
}

fn error_code(diagnostic: &trixdb_core::Diagnostic) -> ErrorCode {
    ErrorCode {
        code: u16::try_from(diagnostic.code).unwrap_or(ErrorKind::ER_UNKNOWN_ERROR as u16),
        state: diagnostic
            .state
            .as_deref()
            .and_then(|state| state.as_bytes().try_into().ok())
            .unwrap_or(*b"HY000"),
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    fn emitted() -> &'static [u16] {
        trixdb_sql::mysql::EMITTED_CODES
    }

    #[test]
    fn every_emitted_code_is_supported() {
        for code in emitted() {
            // `ErrorKind::from` panics on a number the library lacks.
            let kind = ErrorKind::from(*code);
            assert_eq!(kind as u16, *code);
        }
    }

    #[test]
    fn library_sqlstate_agrees_with_the_renderer() {
        for code in emitted() {
            let ours = trixdb_sql::mysql::sqlstate(*code);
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

    /// Encoding a row in place, with its text in a batch arena, writes the
    /// bytes the owned encoding writes, in both protocols, for text that is
    /// sent as it is, text that is converted (CHAR trimming, a non-Unicode
    /// result character set) and values of other types.
    #[test]
    fn in_place_encoding_writes_the_owned_bytes() {
        let schema = vec![
            meta("v", DataType::Varchar { max_len: None }, true),
            meta("c", DataType::char(6), true),
            meta("n", DataType::Int64, true),
            meta("d", DataType::number(), true),
            meta("e", DataType::Varchar { max_len: Some(3) }, true),
        ];
        let rows = [
            vec![
                Value::Varchar("ação".into()),
                Value::Varchar("ab  ".into()),
                Value::Int64(12),
                Value::Int64(1),
                Value::Varchar(String::new()),
            ],
            vec![
                Value::Varchar("x".repeat(300)),
                Value::Null,
                Value::Int64(-4),
                Value::Int64(3),
                Value::Int64(9),
            ],
        ];
        for results in [None, Some(CharsetId::LATIN1)] {
            let encoder = RowEncoder::new(&schema).unwrap().with_results(results);
            let mut cells = Vec::new();
            let mut arena = Vec::new();
            for row in &rows {
                encoder.encode_row_ref(row, &mut arena, &mut cells).unwrap();
            }
            for (index, row) in rows.iter().enumerate() {
                let owned = encoder.encode_row(&mut row.clone()).unwrap();
                let width = schema.len();
                let in_place = &cells[index * width..(index + 1) * width];
                for mode in [ResultMode::Text, ResultMode::Binary] {
                    assert_eq!(
                        encoder.wire_row_bytes(in_place, &arena, mode),
                        encoder.wire_row_bytes(&owned, &[], mode),
                    );
                }
                for ((cell, owned), column) in in_place.iter().zip(&owned).zip(&encoder.columns) {
                    let (mut a, mut b) = (Vec::new(), Vec::new());
                    WireCell {
                        cell,
                        arena: &arena,
                    }
                    .to_mysql_text(&mut a)
                    .unwrap();
                    owned.to_mysql_text(&mut b).unwrap();
                    assert_eq!(a, b, "{results:?} text {}", column.column);
                    if !matches!(owned, Cell::Null) {
                        let (mut a, mut b) = (Vec::new(), Vec::new());
                        WireCell {
                            cell,
                            arena: &arena,
                        }
                        .to_mysql_bin(&mut a, column)
                        .unwrap();
                        owned.to_mysql_bin(&mut b, column).unwrap();
                        assert_eq!(a, b, "{results:?} binary {}", column.column);
                    }
                }
            }
            // Text sent as it is was not copied into a cell of its own.
            if results.is_none() {
                assert!(matches!(cells[0], Cell::Span { .. }));
                assert!(!matches!(cells[1], Cell::Span { .. }), "CHAR is trimmed");
            } else {
                assert!(!cells.iter().any(|cell| matches!(cell, Cell::Span { .. })));
            }
        }
    }

    #[test]
    fn descriptor_and_encoder_agree_on_null_map_and_binary_width() {
        let schema = vec![
            meta("id", DataType::Int64, false),
            meta("note", DataType::Varchar { max_len: Some(20) }, true),
        ];
        let encoder = RowEncoder::new(&schema).unwrap();
        let cells = encoder
            .encode_row(&mut vec![Value::Int64(7), Value::Null])
            .unwrap();
        assert_eq!(cells[0], Cell::Int(7));
        assert_eq!(cells[1], Cell::Null);
        // Binary row: 0x00 header, one NULL-map byte for two columns, 8-byte
        // little-endian integer; the NULL column contributes no payload bytes.
        assert_eq!(
            encoder.wire_row_bytes(&cells, &[], ResultMode::Binary),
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
            .encode_row(&mut vec![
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
            encoder.wire_row_bytes(&cells, &[], ResultMode::Text),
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
            .encode_row(&mut vec![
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
                .encode_row(&mut vec![
                    Value::Decimal("1.5".parse().unwrap()),
                    Value::Null,
                    Value::Null
                ])
                .is_err()
        );
        let tiny = RowEncoder::new(&[meta("t", DataType::Unsigned { bits: 8 }, true)]).unwrap();
        assert_eq!(
            tiny.encode_row(&mut vec![Value::Int64(255)]).unwrap(),
            [Cell::Int(255)]
        );
        assert!(tiny.encode_row(&mut vec![Value::Int64(256)]).is_err());
    }

    #[test]
    fn encoder_rejects_row_width_type_and_not_null_disagreements() {
        let schema = vec![meta("id", DataType::Int64, false)];
        let encoder = RowEncoder::new(&schema).unwrap();
        assert!(encoder.encode_row(&mut vec![]).is_err());
        assert!(encoder.encode_row(&mut vec![Value::Null]).is_err());
        let nullable = RowEncoder::new(&[meta("id", DataType::Int64, true)]).unwrap();
        assert!(
            nullable
                .encode_row(&mut vec![Value::Varchar("7".into())])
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
            .encode_row(&mut vec![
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

        let null = encoder
            .encode_row(&mut vec![Value::Null, Value::Null])
            .unwrap();
        let mut bytes = Vec::new();
        for cell in &null {
            cell.to_mysql_text(&mut bytes).unwrap();
        }
        assert_eq!(bytes, [0xFB, 0xFB]);
    }
}

#[cfg(test)]
mod fuzz_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    /// Fixed xorshift seed so every malformed input reproduces exactly.
    const SEED: u64 = 0x6a09_e667_f3bc_c909;
    /// Minimized regression: all-ones day count used to overflow `seconds * 1e6`.
    const TIME_DAY_OVERFLOW: [u8; 8] = [0, 0xff, 0xff, 0xff, 0xff, 0, 0, 0];

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn bytes(&mut self, max: usize) -> Vec<u8> {
            let len = (self.next() as usize) % (max + 1);
            (0..len).map(|_| (self.next() >> 24) as u8).collect()
        }

        fn value(&mut self) -> Value {
            match self.next() % 14 {
                0 => Value::Null,
                1 => Value::Bool(self.next() & 1 == 0),
                2 => Value::Int64(match self.next() % 5 {
                    0 => i64::MIN,
                    1 => i64::MAX,
                    2 => -1,
                    3 => 0,
                    _ => self.next() as i64,
                }),
                3 => Value::Float64(f64::from_bits(match self.next() % 5 {
                    0 => f64::NAN.to_bits(),
                    1 => f64::INFINITY.to_bits(),
                    2 => (-0.0f64).to_bits(),
                    3 => f64::MIN.to_bits(),
                    _ => self.next(),
                })),
                4 => Value::Decimal(
                    ["0", "-1", "1.5", "99999999999999999999999999999999999999"]
                        [self.next() as usize % 4]
                        .parse()
                        .unwrap(),
                ),
                5 => Value::Varchar(match self.next() % 4 {
                    0 => String::new(),
                    1 => "a\0b".into(),
                    2 => "é".repeat(40),
                    _ => format!("value-{}", self.next()),
                }),
                6 => Value::Timestamp(self.next() as i64),
                7 => Value::Bytes(vec![(self.next() >> 24) as u8; self.next() as usize % 32]),
                8 => Value::TimestampTz {
                    utc_micros: self.next() as i64,
                    offset_minutes: self.next() as i16,
                },
                9 => Value::Time(self.next() as i64),
                10 => Value::IntervalYm(self.next() as i32),
                11 => Value::IntervalDs(self.next() as i64),
                12 => Value::Varchar(format!("{}", self.next() as i64)),
                _ => Value::Null,
            }
        }
    }

    fn no_panic<T>(what: &str, input: &[u8], f: impl FnOnce() -> T) {
        let result = catch_unwind(AssertUnwindSafe(f));
        assert!(
            result.is_ok(),
            "{what} panicked for malformed input {input:02x?}"
        );
    }

    #[test]
    fn binary_temporal_parameters_reject_malformed_input_without_panicking() {
        let mut rng = Rng(SEED);
        for _ in 0..3000 {
            let bytes = rng.bytes(16);
            no_panic("parse_datetime", &bytes, || {
                let _ = parse_datetime(&bytes);
            });
            no_panic("parse_time", &bytes, || {
                let _ = parse_time(&bytes);
            });
        }

        // Characterized minimized regressions, not just panic-freedom.
        assert!(parse_time(&TIME_DAY_OVERFLOW).is_err());
        let mut negative_overflow = TIME_DAY_OVERFLOW;
        negative_overflow[0] = 1;
        assert!(parse_time(&negative_overflow).is_err());
        for len in [1usize, 2, 3, 5, 6, 9, 10, 11, 13, 16, 255] {
            if !matches!(len, 4 | 7 | 11) {
                assert!(
                    parse_datetime(&vec![0u8; len]).is_err(),
                    "date length {len}"
                );
            }
            if !matches!(len, 8 | 12) {
                assert!(parse_time(&vec![0u8; len]).is_err(), "time length {len}");
            }
        }
        assert_eq!(
            parse_datetime(&[0xb2, 0x07, 1, 1]).unwrap(),
            0,
            "1970-01-01 binary DATE"
        );
        assert!(
            parse_datetime(&[0xb2, 0x07, 1, 1, 0, 0, 0, 0, 0]).is_err(),
            "non-canonical DATETIME length"
        );
        assert!(parse_datetime(&[0xb2, 0x07, 1, 1, 24, 0, 0]).is_err());
        let mut bad_time = [0u8; 8];
        bad_time[5] = 24;
        assert!(parse_time(&bad_time).is_err());
        bad_time[5] = 0;
        bad_time[6] = 60;
        assert!(parse_time(&bad_time).is_err());
        bad_time[6] = 0;
        bad_time[7] = 60;
        assert!(parse_time(&bad_time).is_err());
        let mut bad_micros = [0u8; 12];
        bad_micros[8..].copy_from_slice(&1_000_000u32.to_le_bytes());
        assert!(parse_time(&bad_micros).is_err());
        bad_micros[8..].copy_from_slice(&999_999u32.to_le_bytes());
        assert_eq!(parse_time(&bad_micros).unwrap(), 999_999);
        assert_eq!(parse_time(&[]).unwrap(), 0);
    }

    #[test]
    fn row_encoder_never_panics_on_fuzzed_values_and_types() {
        let types = [
            DataType::Int64,
            DataType::Unsigned { bits: 0 },
            DataType::Unsigned { bits: 8 },
            DataType::Unsigned { bits: 16 },
            DataType::Unsigned { bits: 32 },
            DataType::Unsigned { bits: 64 },
            DataType::Decimal {
                precision: None,
                scale: None,
            },
            DataType::Decimal {
                precision: Some(38),
                scale: Some(18),
            },
            DataType::Decimal {
                precision: Some(5),
                scale: Some(-3),
            },
            DataType::Float64,
            DataType::Bool,
            DataType::Bytes,
            DataType::Blob,
            DataType::Varchar { max_len: None },
            DataType::Varchar { max_len: Some(1) },
            DataType::Varchar {
                max_len: Some(DataType::CLOB_LENGTH),
            },
            DataType::Date,
            DataType::DateOnly,
            DataType::Timestamp { precision: 6 },
            DataType::TimestampTz { precision: 6 },
            DataType::TimestampLtz { precision: 6 },
            DataType::Time { precision: 6 },
            DataType::IntervalYm { precision: 2 },
            DataType::IntervalDs {
                day_precision: 4,
                fraction_precision: 6,
            },
            DataType::Json,
            DataType::Uuid,
            DataType::Enum {
                members: vec!["a".into(), "b".into()],
            },
        ];
        let mut rng = Rng(SEED ^ 0xbb67_ae85_84ca_a73b);
        for ty in &types {
            let meta = ColumnMeta::new("c", ty.clone(), true);
            let encoder = RowEncoder::new(std::slice::from_ref(&meta)).unwrap();
            for _ in 0..120 {
                let value = rng.value();
                no_panic("mysql row encoding", &[], || {
                    if let Ok(cells) = encoder.encode_row(&mut vec![value]) {
                        let cell = &cells[0];
                        let _ = encoder.wire_row_bytes(&cells, &[], ResultMode::Text);
                        let _ = encoder.wire_row_bytes(&cells, &[], ResultMode::Binary);
                        let mut text = Vec::new();
                        let _ = cell.to_mysql_text(&mut text);
                        if !matches!(cell, Cell::Null) {
                            let mut binary = Vec::new();
                            let _ = cell.to_mysql_bin(&mut binary, &encoder.columns()[0]);
                        }
                    }
                });
            }
        }
    }
}
