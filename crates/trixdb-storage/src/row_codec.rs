//! The stored form of a row.
//!
//! ```text
//! [width][column count][end of each column: width bytes LE][columns]
//! ```
//!
//! `width` is 1, 2 or 4, the smallest that holds the length of the columns
//! together, and the column count is one byte below 128, else two with the top
//! bit of the first set. Any column is reached without reading the ones before
//! it. A column is a tag and a payload that runs to the column's end, so no
//! payload repeats its length; NULL has neither, and a whole number from 0 to
//! 127 is a tag alone.
//!
//! These bytes are the on-disk format: changing them is a format break.

use trixdb_core::{DbError, Decimal, Value};

const FALSE: u8 = 1;
const TRUE: u8 = 2;
const INT: u8 = 3;
const FLOAT: u8 = 4;
const DECIMAL: u8 = 5;
const TEXT: u8 = 6;
const BYTES: u8 = 7;
/// Microseconds, or the coarser unit the instant is a whole number of.
const TIMESTAMP: u8 = 8;
const TIMESTAMP_SECONDS: u8 = 9;
const TIMESTAMP_DAYS: u8 = 10;
const TIMESTAMP_TZ: u8 = 11;
const TIME: u8 = 12;
const INTERVAL_YM: u8 = 13;
const INTERVAL_DS: u8 = 14;
const UUID: u8 = 15;
/// Set in the tag of a whole number that is the other seven bits.
const SMALL_INT: u8 = 0x80;

const SECOND: i64 = 1_000_000;
const DAY: i64 = 86_400 * SECOND;

const MAX_COLUMNS: usize = 0x7fff;

fn corrupt(what: &str) -> DbError {
    DbError::Storage(format!("corrupt row value: {what}"))
}

/// Encode a row into a vector of its own.
pub fn encode_row(values: &[Value]) -> Result<Vec<u8>, DbError> {
    let mut out = Vec::new();
    encode_row_into(values, &mut out)?;
    Ok(out)
}

/// Replace `out` with the encoded row, keeping its capacity.
pub fn encode_row_into(values: &[Value], out: &mut Vec<u8>) -> Result<(), DbError> {
    if values.len() > MAX_COLUMNS {
        return Err(DbError::Storage(format!(
            "row has {} columns, exceeding maximum {MAX_COLUMNS}",
            values.len(),
        )));
    }
    // The ends come first but are known last: reserve them by an upper bound
    // of the payload, and close the gap if the row turned out shorter.
    let bound = values.iter().fold(0usize, |sum, value| {
        sum.saturating_add(match value {
            Value::Null => 0,
            Value::Varchar(text) => 1 + text.len(),
            Value::Bytes(bytes) => 1 + bytes.len(),
            _ => 22,
        })
    });
    let reserved = width_for(bound)
        .ok_or_else(|| DbError::Storage("encoded row exceeds the 4 GiB row limit".into()))?;
    out.clear();
    out.reserve(3 + values.len() * reserved + bound);
    out.push(reserved as u8);
    if values.len() < 0x80 {
        out.push(values.len() as u8);
    } else {
        out.extend_from_slice(&(values.len() as u16 | 0x8000).to_be_bytes());
    }
    let ends = out.len();
    let data = ends + values.len() * reserved;
    out.resize(data, 0);
    for (at, value) in values.iter().enumerate() {
        encode_value(value, out);
        let end = (out.len() - data) as u32;
        let slot = ends + at * reserved;
        out[slot..slot + reserved].copy_from_slice(&end.to_le_bytes()[..reserved]);
    }
    let width = width_for(out.len() - data).expect("the bound is an upper bound");
    if width < reserved {
        out[0] = width as u8;
        for at in 0..values.len() {
            let from = ends + at * reserved;
            out.copy_within(from..from + width, ends + at * width);
        }
        out.drain(ends + values.len() * width..data);
    }
    Ok(())
}

/// Bytes an end needs in a row of `payload` bytes.
fn width_for(payload: usize) -> Option<usize> {
    match payload {
        0..=0xff => Some(1),
        0x100..=0xffff => Some(2),
        _ => u32::try_from(payload).is_ok().then_some(4),
    }
}

fn encode_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => {}
        Value::Bool(value) => out.push(if *value { TRUE } else { FALSE }),
        Value::Int64(value @ 0..=0x7f) => out.push(SMALL_INT | *value as u8),
        Value::Int64(value) => {
            out.push(INT);
            push_int(*value, out);
        }
        Value::Float64(value) => {
            out.push(FLOAT);
            out.extend_from_slice(&value.to_le_bytes());
        }
        Value::Decimal(value) => {
            out.push(DECIMAL);
            value.write_compact(out);
        }
        Value::Varchar(text) => {
            out.push(TEXT);
            out.extend_from_slice(text.as_bytes());
        }
        Value::Bytes(bytes) => {
            out.push(BYTES);
            out.extend_from_slice(bytes);
        }
        Value::Timestamp(micros) => {
            let (tag, count) = if micros % DAY == 0 {
                (TIMESTAMP_DAYS, micros / DAY)
            } else if micros % SECOND == 0 {
                (TIMESTAMP_SECONDS, micros / SECOND)
            } else {
                (TIMESTAMP, *micros)
            };
            out.push(tag);
            push_int(count, out);
        }
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => {
            out.push(TIMESTAMP_TZ);
            out.extend_from_slice(&offset_minutes.to_le_bytes());
            push_int(*utc_micros, out);
        }
        Value::Time(value) => {
            out.push(TIME);
            push_int(*value, out);
        }
        Value::IntervalYm(value) => {
            out.push(INTERVAL_YM);
            push_int(i64::from(*value), out);
        }
        Value::IntervalDs(value) => {
            out.push(INTERVAL_DS);
            push_int(*value, out);
        }
        Value::Uuid(value) => {
            out.push(UUID);
            out.extend_from_slice(value);
        }
    }
}

/// The fewest low bytes that sign extend back to `value`; none for zero.
fn push_int(value: i64, out: &mut Vec<u8>) {
    if value != 0 {
        let significant = 65 - (value ^ (value >> 63)).leading_zeros() as usize;
        out.extend_from_slice(&value.to_le_bytes()[..significant.div_ceil(8)]);
    }
}

#[inline]
fn read_int(bytes: &[u8]) -> Result<i64, DbError> {
    // Two overlapping loads cover every length without a loop or a copy.
    let len = bytes.len();
    let raw = match bytes {
        [] => return Ok(0),
        [byte] => return Ok(i64::from(*byte as i8)),
        [a, b, ..] if len < 4 => {
            u64::from(u16::from_le_bytes([*a, *b]))
                | u64::from(u16::from_le_bytes([bytes[len - 2], bytes[len - 1]])) << (8 * (len - 2))
        }
        [a, b, c, d, ..] if len <= 8 => {
            let last = [
                bytes[len - 4],
                bytes[len - 3],
                bytes[len - 2],
                bytes[len - 1],
            ];
            u64::from(u32::from_le_bytes([*a, *b, *c, *d]))
                | u64::from(u32::from_le_bytes(last)) << (8 * (len - 4))
        }
        _ => return Err(corrupt("integer longer than 8 bytes")),
    };
    let unused = 64 - 8 * len as u32;
    Ok(((raw << unused) as i64) >> unused)
}

#[inline]
fn read_text(bytes: &[u8]) -> Result<&str, DbError> {
    std::str::from_utf8(bytes).map_err(|_| corrupt("text is not valid UTF-8"))
}

fn read_scaled(bytes: &[u8], unit: i64) -> Result<i64, DbError> {
    read_int(bytes)?
        .checked_mul(unit)
        .ok_or_else(|| corrupt("timestamp out of range"))
}

fn read_decimal(bytes: &[u8]) -> Result<Decimal, DbError> {
    Decimal::read_compact(bytes).ok_or_else(|| corrupt("invalid decimal"))
}

fn decode_value(column: &[u8]) -> Result<Value, DbError> {
    let Some((&tag, payload)) = column.split_first() else {
        return Ok(Value::Null);
    };
    let bare = |value| {
        if payload.is_empty() {
            Ok(value)
        } else {
            Err(corrupt("bytes after a value"))
        }
    };
    Ok(match tag {
        SMALL_INT.. => return bare(Value::Int64(i64::from(tag & !SMALL_INT))),
        FALSE => return bare(Value::Bool(false)),
        TRUE => return bare(Value::Bool(true)),
        INT => Value::Int64(read_int(payload)?),
        FLOAT => Value::Float64(f64::from_le_bytes(
            payload.try_into().map_err(|_| corrupt("float length"))?,
        )),
        DECIMAL => Value::Decimal(read_decimal(payload)?),
        TEXT => Value::Varchar(read_text(payload)?.to_string()),
        BYTES => Value::Bytes(payload.to_vec()),
        TIMESTAMP => Value::Timestamp(read_int(payload)?),
        TIMESTAMP_SECONDS => Value::Timestamp(read_scaled(payload, SECOND)?),
        TIMESTAMP_DAYS => Value::Timestamp(read_scaled(payload, DAY)?),
        TIMESTAMP_TZ => {
            let (offset, micros) = payload
                .split_first_chunk::<2>()
                .ok_or_else(|| corrupt("time zone offset"))?;
            Value::TimestampTz {
                utc_micros: read_int(micros)?,
                offset_minutes: i16::from_le_bytes(*offset),
            }
        }
        TIME => Value::Time(read_int(payload)?),
        INTERVAL_YM => Value::IntervalYm(
            i32::try_from(read_int(payload)?).map_err(|_| corrupt("month interval"))?,
        ),
        INTERVAL_DS => Value::IntervalDs(read_int(payload)?),
        UUID => Value::Uuid(payload.try_into().map_err(|_| corrupt("uuid length"))?),
        other => return Err(corrupt(&format!("unknown tag {other}"))),
    })
}

/// Decode one column into `slot`. Text into a slot that already holds text
/// reuses its allocation, so a scan that decodes into one row buffer does not
/// allocate a string per row.
#[inline]
fn decode_value_into(slot: &mut Value, column: &[u8]) -> Result<(), DbError> {
    *slot = match (&mut *slot, column) {
        (Value::Varchar(text), [TEXT, payload @ ..]) => {
            text.clear();
            text.push_str(read_text(payload)?);
            return Ok(());
        }
        (_, [tag @ SMALL_INT..=u8::MAX]) => Value::Int64(i64::from(tag & !SMALL_INT)),
        (_, [INT, payload @ ..]) => Value::Int64(read_int(payload)?),
        _ => decode_value(column)?,
    };
    Ok(())
}

/// A typed look at one column that decodes nothing else.
pub enum RawCol<T> {
    Null,
    Value(T),
    /// The column holds another type; the caller evaluates the whole value.
    Fallback,
}

impl<T> RawCol<T> {
    fn of(value: Result<T, DbError>) -> Result<Self, DbError> {
        value.map(Self::Value)
    }
}

/// A validated encoded row, read in place.
pub struct RawRow<'a> {
    width: usize,
    count: usize,
    ends: &'a [u8],
    data: &'a [u8],
}

impl<'a> RawRow<'a> {
    #[inline]
    pub fn parse(bytes: &'a [u8]) -> Result<Self, DbError> {
        let (width, count, rest) = Self::header(bytes)?;
        let (ends, data) = rest
            .split_at_checked(count * width)
            .ok_or_else(|| corrupt("truncated column ends"))?;
        let row = Self {
            width,
            count,
            ends,
            data,
        };
        let mut last = 0;
        for at in 0..count {
            let end = row.end(at);
            if end < last {
                return Err(corrupt("column ends out of order"));
            }
            last = end;
        }
        if last != data.len() {
            return Err(corrupt("column ends do not match the row length"));
        }
        Ok(row)
    }

    #[inline]
    fn header(bytes: &'a [u8]) -> Result<(usize, usize, &'a [u8]), DbError> {
        let (width, count, rest) = match bytes {
            [width, count, rest @ ..] if *count < 0x80 => (*width, usize::from(*count), rest),
            [width, high, low, rest @ ..] => (
                *width,
                usize::from(u16::from_be_bytes([high & 0x7f, *low])),
                rest,
            ),
            _ => return Err(corrupt("truncated header")),
        };
        if !matches!(width, 1 | 2 | 4) {
            return Err(corrupt("unknown row format"));
        }
        Ok((usize::from(width), count, rest))
    }

    #[inline]
    fn end(&self, at: usize) -> usize {
        match self.width {
            1 => usize::from(self.ends[at]),
            2 => usize::from(u16::from_le_bytes([
                self.ends[2 * at],
                self.ends[2 * at + 1],
            ])),
            _ => {
                let end = &self.ends[4 * at..4 * at + 4];
                u32::from_le_bytes([end[0], end[1], end[2], end[3]]) as usize
            }
        }
    }

    #[inline]
    pub fn col_count(&self) -> usize {
        self.count
    }

    #[inline]
    fn column(&self, at: usize) -> &'a [u8] {
        let start = if at == 0 { 0 } else { self.end(at - 1) };
        &self.data[start..self.end(at)]
    }

    #[inline]
    fn checked(&self, at: usize) -> Result<&'a [u8], DbError> {
        if at >= self.count {
            return Err(DbError::Storage(format!(
                "column index {at} out of bounds for {} columns",
                self.count
            )));
        }
        Ok(self.column(at))
    }

    fn expect(&self, columns: usize) -> Result<(), DbError> {
        if self.count == columns {
            return Ok(());
        }
        Err(DbError::Storage(format!(
            "row value has {} columns, expected {columns}",
            self.count
        )))
    }

    #[inline]
    pub fn col_is_null(&self, at: usize) -> Result<bool, DbError> {
        Ok(self.checked(at)?.is_empty())
    }

    #[inline]
    pub fn col_i64(&self, at: usize) -> Result<RawCol<i64>, DbError> {
        match self.checked(at)? {
            [] => Ok(RawCol::Null),
            [tag @ SMALL_INT..=u8::MAX] => Ok(RawCol::Value(i64::from(tag & !SMALL_INT))),
            [INT, payload @ ..] => RawCol::of(read_int(payload)),
            _ => Ok(RawCol::Fallback),
        }
    }

    #[inline]
    pub fn col_decimal(&self, at: usize) -> Result<RawCol<Decimal>, DbError> {
        match self.checked(at)? {
            [] => Ok(RawCol::Null),
            [DECIMAL, payload @ ..] => RawCol::of(read_decimal(payload)),
            _ => Ok(RawCol::Fallback),
        }
    }

    #[inline]
    pub fn col_timestamp(&self, at: usize) -> Result<RawCol<i64>, DbError> {
        match self.checked(at)? {
            [] => Ok(RawCol::Null),
            [TIMESTAMP, payload @ ..] => RawCol::of(read_int(payload)),
            [TIMESTAMP_SECONDS, payload @ ..] => RawCol::of(read_scaled(payload, SECOND)),
            [TIMESTAMP_DAYS, payload @ ..] => RawCol::of(read_scaled(payload, DAY)),
            _ => Ok(RawCol::Fallback),
        }
    }

    #[inline]
    pub fn col_bool(&self, at: usize) -> Result<RawCol<bool>, DbError> {
        Ok(match self.checked(at)? {
            [] => RawCol::Null,
            [FALSE] => RawCol::Value(false),
            [TRUE] => RawCol::Value(true),
            _ => RawCol::Fallback,
        })
    }

    /// Finite floats only; the others compare by rules of their own.
    #[inline]
    pub fn col_f64(&self, at: usize) -> Result<RawCol<f64>, DbError> {
        match self.checked(at)? {
            [] => Ok(RawCol::Null),
            [FLOAT, payload @ ..] => {
                let raw = payload.try_into().map_err(|_| corrupt("float length"))?;
                let value = f64::from_le_bytes(raw);
                Ok(if value.is_finite() {
                    RawCol::Value(value)
                } else {
                    RawCol::Fallback
                })
            }
            _ => Ok(RawCol::Fallback),
        }
    }

    #[inline]
    pub fn col_str(&self, at: usize) -> Result<RawCol<&'a str>, DbError> {
        match self.checked(at)? {
            [] => Ok(RawCol::Null),
            [TEXT, payload @ ..] => RawCol::of(read_text(payload)),
            _ => Ok(RawCol::Fallback),
        }
    }

    /// Fill `out` with the row: every column, or the `needed` ones with NULL
    /// in the place of the rest, so that width and positions stay the same.
    pub fn decode_into(
        &self,
        needed: Option<&[bool]>,
        out: &mut Vec<Value>,
    ) -> Result<(), DbError> {
        if let Some(needed) = needed {
            self.expect(needed.len())?;
        }
        // Resizing keeps the column slots (and their text) of a row that a
        // consumer extended, as Oracle's ROWNUM does.
        out.resize(self.count, Value::Null);
        for (at, slot) in out.iter_mut().enumerate() {
            if needed.is_none_or(|needed| needed[at]) {
                decode_value_into(slot, self.column(at))?;
            } else if !matches!(slot, Value::Null) {
                *slot = Value::Null;
            }
        }
        Ok(())
    }

    /// Decode one column into `slot`, reusing text it holds.
    pub fn decode_column_into(&self, at: usize, slot: &mut Value) -> Result<(), DbError> {
        decode_value_into(slot, self.checked(at)?)
    }

    /// Like [`Self::decode_into`] for a row whose `known` columns a filter
    /// has already decoded into `values`.
    pub fn decode_rest_into(
        &self,
        needed: Option<&[bool]>,
        known: &[bool],
        values: &[Value],
        out: &mut Vec<Value>,
    ) -> Result<(), DbError> {
        self.expect(known.len())?;
        self.expect(values.len())?;
        if let Some(needed) = needed {
            self.expect(needed.len())?;
        }
        out.resize(self.count, Value::Null);
        for (at, slot) in out.iter_mut().enumerate() {
            if needed.is_some_and(|needed| !needed[at]) {
                *slot = Value::Null;
            } else if known[at] {
                slot.clone_from(&values[at]);
            } else {
                decode_value_into(slot, self.column(at))?;
            }
        }
        Ok(())
    }
}

/// The number of columns, read from the header alone.
pub fn row_column_count(bytes: &[u8]) -> Result<usize, DbError> {
    RawRow::header(bytes).map(|(_, count, _)| count)
}

/// Decode a whole row. Damaged bytes are a storage error, never a panic.
pub fn decode_row(bytes: &[u8]) -> Result<Vec<Value>, DbError> {
    let mut out = Vec::new();
    decode_row_into(bytes, &mut out)?;
    Ok(out)
}

/// Decode a whole row into `out`, reusing what it holds.
pub fn decode_row_into(bytes: &[u8], out: &mut Vec<Value>) -> Result<(), DbError> {
    RawRow::parse(bytes)?.decode_into(None, out)
}

/// Decode the `needed` columns, with NULL in the place of the others. Callers
/// must know that nothing reads the omitted ones.
pub fn decode_row_projected(bytes: &[u8], needed: &[bool]) -> Result<Vec<Value>, DbError> {
    let mut out = Vec::new();
    decode_row_projected_into(bytes, needed, &mut out)?;
    Ok(out)
}

/// [`decode_row_projected`] into `out`, reusing what it holds.
pub fn decode_row_projected_into(
    bytes: &[u8],
    needed: &[bool],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    RawRow::parse(bytes)?.decode_into(Some(needed), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse().unwrap())
    }

    fn every_kind() -> Vec<Value> {
        let mut values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Bool(false),
            Value::Float64(-42.5),
            Value::Float64(-0.0),
            decimal("0"),
            decimal("12345678901234567890.1234"),
            decimal("-0.000000000000000001"),
            decimal("9999999999999999999999999999999999999999"),
            decimal("1e125"),
            decimal("-1e-130"),
            Value::Varchar(String::new()),
            Value::Varchar("unicode é𝄞 and nul \0 payload".into()),
            Value::Bytes(Vec::new()),
            Value::Bytes(vec![0, 1, 2, 127, 128, 255]),
            Value::Timestamp(-1_234_567_890),
            Value::Timestamp(1_700_000_000 * SECOND),
            Value::Timestamp(-20_000 * DAY),
            Value::TimestampTz {
                utc_micros: 1_700_000_000_123_456,
                offset_minutes: -180,
            },
            Value::Time(456),
            Value::IntervalYm(-14),
            Value::IntervalDs(-999),
            Value::Uuid([0x42; 16]),
        ];
        for shift in 0..64 {
            let edge = 1i64 << shift;
            for value in [edge, edge.wrapping_sub(1), edge.wrapping_neg(), !edge] {
                values.push(Value::Int64(value));
                values.push(Value::Timestamp(value));
            }
        }
        values
    }

    /// The bytes are the on-disk format.
    #[test]
    fn golden_row() {
        let row = [
            Value::Int64(7),
            Value::Int64(-300),
            Value::Null,
            Value::Varchar("ab".into()),
            decimal("-12.5"),
            Value::Timestamp(3 * DAY),
        ];
        let expected = [
            1,
            6, // one byte an end, six columns
            1,
            4,
            4,
            7,
            10,
            12,   // the ends
            0x87, // 7
            INT,
            0xd4,
            0xfe, // -300
            TEXT,
            b'a',
            b'b', //
            DECIMAL,
            0x80 | 63,
            125, // -125 * 10^-1
            TIMESTAMP_DAYS,
            3,
        ];
        assert_eq!(encode_row(&row).unwrap(), expected);
        assert_eq!(decode_row(&expected).unwrap(), row);
    }

    #[test]
    fn every_kind_of_value_round_trips() {
        let values = every_kind();
        assert_eq!(decode_row(&encode_row(&values).unwrap()).unwrap(), values);
        for value in values {
            let row = [value];
            assert_eq!(decode_row(&encode_row(&row).unwrap()).unwrap(), row);
        }
    }

    #[test]
    fn rows_of_every_size_use_the_narrowest_ends() {
        for (columns, text, width) in [
            (0, 0, 1),
            (1, 254, 1),
            (1, 255, 2),
            (100, 1, 1),
            (127, 3, 2),
            (128, 0, 1),
            (1_000, 2, 2),
            (3, 40_000, 4),
        ] {
            let row = vec![Value::Varchar("x".repeat(text)); columns];
            let encoded = encode_row(&row).unwrap();
            assert_eq!(encoded[0], width, "{columns} columns of {text}");
            assert_eq!(row_column_count(&encoded).unwrap(), columns);
            assert_eq!(decode_row(&encoded).unwrap(), row);
        }
        // Reserved by the bound of a number, then narrowed.
        let row = vec![Value::Int64(1_000); 60];
        let encoded = encode_row(&row).unwrap();
        assert_eq!(encoded.len(), 2 + 60 * 4);
        assert_eq!(decode_row(&encoded).unwrap(), row);
    }

    #[test]
    fn projection_keeps_width_and_reuses_slots() {
        let values = every_kind();
        let encoded = encode_row(&values).unwrap();
        let mut reused = vec![Value::Varchar("left over".into()); 3];
        for step in 1..4 {
            let needed: Vec<bool> = (0..values.len()).map(|at| at % step == 0).collect();
            let expected: Vec<Value> = values
                .iter()
                .zip(&needed)
                .map(|(value, needed)| if *needed { value.clone() } else { Value::Null })
                .collect();
            decode_row_projected_into(&encoded, &needed, &mut reused).unwrap();
            assert_eq!(reused, expected);
            // A filter that already read every fifth column.
            let known: Vec<bool> = (0..values.len()).map(|at| at % 5 == 0).collect();
            let read = decode_row_projected(&encoded, &known).unwrap();
            RawRow::parse(&encoded)
                .unwrap()
                .decode_rest_into(Some(&needed), &known, &read, &mut reused)
                .unwrap();
            assert_eq!(reused, expected);
        }
        assert!(decode_row_projected(&encoded, &[true]).is_err());
    }

    #[test]
    fn typed_columns_agree_with_decoding() {
        let values = every_kind();
        let encoded = encode_row(&values).unwrap();
        let row = RawRow::parse(&encoded).unwrap();
        for (at, value) in values.iter().enumerate() {
            assert_eq!(row.col_is_null(at).unwrap(), *value == Value::Null);
            macro_rules! check {
                ($method:ident, $variant:ident, $wrap:expr) => {
                    match row.$method(at).unwrap() {
                        RawCol::Null => assert_eq!(*value, Value::Null),
                        RawCol::Value(read) => assert_eq!(*value, Value::$variant($wrap(read))),
                        RawCol::Fallback => {
                            assert!(!matches!(value, Value::Null | Value::$variant(_)))
                        }
                    }
                };
            }
            check!(col_i64, Int64, |v| v);
            check!(col_decimal, Decimal, |v| v);
            check!(col_timestamp, Timestamp, |v| v);
            check!(col_bool, Bool, |v| v);
            check!(col_f64, Float64, |v| v);
            check!(col_str, Varchar, str::to_string);
        }
        assert!(row.col_i64(values.len()).is_err());
    }

    /// No damage panics or allocates by what the damaged bytes claim.
    #[test]
    fn damaged_rows_are_errors() {
        let row = [
            Value::Int64(1_000),
            Value::Varchar("text".into()),
            decimal("12.34"),
            Value::Bool(true),
        ];
        let encoded = encode_row(&row).unwrap();
        for cut in 0..encoded.len() {
            assert!(decode_row(&encoded[..cut]).is_err(), "cut at {cut}");
        }
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_row(&trailing).is_err());
        for at in 0..encoded.len() {
            for byte in 0..=u8::MAX {
                let mut damaged = encoded.clone();
                damaged[at] = byte;
                let _ = decode_row(&damaged);
            }
        }
        for damaged in [
            &[][..],
            &[3, 1, 0],
            &[1, 0xff, 0xff, 0],
            &[1, 2, 2, 1, FALSE, FALSE],
            &[1, 1, 2, TEXT, 0xff],
            &[1, 1, 2, TRUE, 0],
            &[1, 1, 10, INT, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            // Ten, which the canonical form writes as 1 * 10^1.
            &[1, 1, 3, DECIMAL, 64, 10],
        ] {
            assert!(decode_row(damaged).is_err(), "{damaged:?}");
        }
    }
}
