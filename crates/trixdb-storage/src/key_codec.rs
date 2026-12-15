//! Order-preserving binary key encoding and row value encoding.
//!
//! Keys in this module are never serialized with serde/postcard. Byte order is
//! SQL sort order for the column type, which lets range predicates and ORDER
//! BY map directly onto ordered KV scans. Postcard is used only for row values.
//!
//! Row keys are `[table_id: u32 BE][0x01][encoded pk...]`; secondary index
//! keys are `[table_id][0x02][index_id: u32 BE][encoded index columns...]
//! [encoded ascending pk...]`. SQL NULL is tag `0x00` and sorts first. Every
//! non-null payload starts with tag `0x01`; distinct type tags are deliberately
//! unnecessary because the catalog fixes one type per key column. Signed
//! integers/timestamps use sign-bit-flipped big-endian u64, floats use the
//! standard IEEE-754 sign/magnitude total-order transform with `-0.0`
//! canonicalized to `+0.0`, bytes/strings escape NUL as `00 ff` and terminate
//! with `00 00`, and decimals use normalized scientific notation: sign byte,
//! order-preserving exponent, base-100 digits (at most 19) and a terminator.
//! Zone-aware timestamps order by instant alone, so their offset lives only in
//! the row. A descending column bitwise-inverts only that
//! column's complete encoding before composite concatenation.
//!
//! Catalog/meta keys are single-byte kinds (`0x10..=0x14`) in partition zero,
//! followed by fixed-width ids or name payloads. The `0x14` range stores the
//! multi-partition roll-forward commit WAL. SQL catalog counters/sequences use
//! `0x15`/`0x16`; higher SQL catalog extensions use `0x18..=0x19` and `0x1B`.
//! `0x1a` is the storage format marker (kv.rs). Storage-private
//! partition lifecycle metadata uses `0x17` and is not part of
//! the SQL catalog key namespace.

use trixdb_core::DataType;
use trixdb_core::{DbError, Decimal, Row, Value};

pub const ROW_FORMAT_V1: u8 = 0x01;
pub const ROW_FORMAT_V2: u8 = 0x02;
pub const KIND_ROW: u8 = 0x01;
pub const KIND_INDEX: u8 = 0x02;
/// Alias using namespace terminology from the storage specification.
pub const NAMESPACE_ROW: u8 = KIND_ROW;
/// Alias using namespace terminology from the storage specification.
pub const NAMESPACE_INDEX: u8 = KIND_INDEX;

/// Key tag for SQL NULL. It is deliberately smaller than every non-null key.
pub const KEY_TAG_NULL: u8 = 0x00;
/// Common tag for non-null values. Column type is supplied by the catalog, so
/// type tags are not needed to separate int/string/etc. within one key column.
pub const KEY_TAG_NON_NULL: u8 = 0x01;

pub const META_TABLE_CATALOG: u8 = 0x10;
pub const META_NAME_INDEX: u8 = 0x11;
pub const META_PARTITION: u8 = 0x12;
pub const META_SEQUENCE: u8 = 0x13;
pub const META_2PC_WAL: u8 = 0x14;

/// Encode one key column. `desc` bitwise-inverts the column bytes, reversing
/// its order while preserving composite-key concatenation.
/// Encode one key column. Allocating convenience wrapper around
/// [`encode_key_component_into`] for tests and one-off key construction;
/// hot paths write into caller buffers.
pub fn encode_key_component(value: &Value, desc: bool) -> Vec<u8> {
    let mut out = Vec::new();
    encode_key_component_into(value, desc, &mut out);
    out
}

/// Write one key component into `out`. Descending inversion covers exactly
/// the bytes of this component, tag included — the ordering contract is
/// unchanged from the allocating predecessor.
pub fn encode_key_component_into(value: &Value, desc: bool, out: &mut Vec<u8>) {
    let start = out.len();
    match value {
        Value::Null => out.push(KEY_TAG_NULL),
        Value::Bool(v) => {
            out.push(KEY_TAG_NON_NULL);
            out.push(u8::from(*v));
        }
        Value::Int64(v) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_i64_order(*v));
        }
        Value::Timestamp(v) | Value::Time(v) | Value::IntervalDs(v) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_i64_order(*v));
        }
        Value::IntervalYm(months) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_i64_order(i64::from(*months)));
        }
        Value::Float64(v) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_f64_order(*v));
        }
        Value::Varchar(v) => {
            out.push(KEY_TAG_NON_NULL);
            encode_terminated_bytes(v.as_bytes(), out);
        }
        Value::Bytes(v) => {
            out.push(KEY_TAG_NON_NULL);
            encode_terminated_bytes(v, out);
        }
        Value::Decimal(v) => {
            out.push(KEY_TAG_NON_NULL);
            encode_decimal_order_into(v, out);
        }
        Value::TimestampTz { utc_micros, .. } => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_i64_order(*utc_micros));
        }
    }
    if desc {
        for byte in &mut out[start..] {
            *byte = !*byte;
        }
    }
}

/// Encode a composite key. Missing `desc` entries default to ascending.
pub fn encode_composite_key(values: &[Value], desc: &[bool]) -> Vec<u8> {
    // Capacity estimate: fixed-width components are 9 bytes, varchar/bytes
    // grow the vec amortized — the common numeric/small-key case allocates
    // exactly once.
    let mut out = Vec::with_capacity(values.len() * 9 + 2);
    encode_composite_key_into(values, desc, &mut out);
    out
}

/// Write a composite key into a caller-provided buffer: zero intermediate
/// allocations regardless of component count.
pub fn encode_composite_key_into(values: &[Value], desc: &[bool], out: &mut Vec<u8>) {
    for (i, value) in values.iter().enumerate() {
        encode_key_component_into(value, desc.get(i).copied().unwrap_or(false), out);
    }
}

/// Canonicalize one value for key encoding under its declared column type.
///
/// NUMBER columns physically store either the Int64 fast-path representation
/// or Decimal in row payloads, but their keys must be one canonical form or
/// no probe, uniqueness guard or index ordering could cover both. Keys
/// therefore always encode the Decimal representation for decimal columns.
/// This conversion is exact — integer-to-decimal never rounds — and must
/// never be applied to unvalidated search values; probe exactness is proven
/// upstream in the scan analysis.
pub fn canonical_key_value(ty: &DataType, value: &Value) -> Result<Value, DbError> {
    match (ty, value) {
        (_, Value::Null) => Ok(value.clone()),
        (DataType::Decimal { .. } | DataType::Unsigned { .. }, Value::Int64(n)) => {
            Ok(Value::Decimal(Decimal::from(*n)))
        }
        (DataType::Decimal { .. } | DataType::Unsigned { .. }, Value::Decimal(_))
        | (DataType::Uuid | DataType::Enum { .. }, Value::Varchar(_))
        | (DataType::TimestampLtz { .. }, Value::Timestamp(_))
        | (DataType::Int64, Value::Int64(_))
        | (DataType::Bool, Value::Bool(_))
        | (DataType::Varchar { .. }, Value::Varchar(_))
        | (DataType::Bytes, Value::Bytes(_))
        | (DataType::Timestamp { .. } | DataType::Date | DataType::DateOnly, Value::Timestamp(_))
        | (DataType::TimestampTz { .. }, Value::TimestampTz { .. })
        | (DataType::Time { .. }, Value::Time(_))
        | (DataType::IntervalYm { .. }, Value::IntervalYm(_))
        | (DataType::IntervalDs { .. }, Value::IntervalDs(_)) => Ok(value.clone()),
        (DataType::Float64, Value::Float64(x)) if x.is_finite() => Ok(value.clone()),
        _ => Err(DbError::TypeMismatch(format!(
            "key domain mismatch: value {value:?} is not in the domain of {ty:?}"
        ))),
    }
}

/// Canonicalize a tuple of values against their declared types for key
/// encoding. Arity is enforced: a missing or extra component is a bug in the
/// key-construction path, not a partial key.
pub fn canonical_key_tuple(types: &[DataType], values: &[Value]) -> Result<Vec<Value>, DbError> {
    if types.len() != values.len() {
        return Err(DbError::TypeMismatch(format!(
            "key tuple arity mismatch: {} types for {} values",
            types.len(),
            values.len()
        )));
    }
    types
        .iter()
        .zip(values)
        .map(|(ty, value)| canonical_key_value(ty, value))
        .collect()
}

pub fn row_key(table_id: u32, pk_values: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + pk_values.len() * 9 + 2);
    row_key_into(table_id, pk_values, &mut out);
    out
}

/// Write a row key into a caller-owned buffer after clearing it.
pub fn row_key_into(table_id: u32, pk_values: &[Value], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&table_id.to_be_bytes());
    out.push(KIND_ROW);
    encode_composite_key_into(pk_values, &[], out);
}

/// Stack-allocated row key for a single ascending `Int64` primary key.
#[inline]
pub fn row_key_i64_buf(table_id: u32, id: i64) -> [u8; 14] {
    let tb = table_id.to_be_bytes();
    let ib = encode_i64_order(id);
    [
        tb[0],
        tb[1],
        tb[2],
        tb[3],
        KIND_ROW,
        KEY_TAG_NON_NULL,
        ib[0],
        ib[1],
        ib[2],
        ib[3],
        ib[4],
        ib[5],
        ib[6],
        ib[7],
    ]
}

pub fn row_prefix(table_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    row_prefix_into(table_id, &mut out);
    out
}

/// Write `[table_id BE][KIND_ROW]` into `out` after clearing it.
pub fn row_prefix_into(table_id: u32, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&table_id.to_be_bytes());
    out.push(KIND_ROW);
}

/// Alias for [`row_prefix`], using table terminology.
pub fn table_prefix(table_id: u32) -> Vec<u8> {
    row_prefix(table_id)
}

/// Exclusive end prefix covering every row key but no secondary-index key.
pub fn row_prefix_end(table_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.extend_from_slice(&table_id.to_be_bytes());
    out.push(KIND_INDEX);
    out
}

pub fn index_key(
    table_id: u32,
    index_id: u32,
    index_values: &[Value],
    index_desc: &[bool],
    pk_values: &[Value],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + (index_values.len() + pk_values.len()) * 9 + 4);
    index_key_into(
        table_id,
        index_id,
        index_values,
        index_desc,
        pk_values,
        &mut out,
    );
    out
}

/// Write a secondary-index key into `out` after clearing it.
pub fn index_key_into(
    table_id: u32,
    index_id: u32,
    index_values: &[Value],
    index_desc: &[bool],
    pk_values: &[Value],
    out: &mut Vec<u8>,
) {
    index_prefix_into(table_id, index_id, out);
    encode_composite_key_into(index_values, index_desc, out);
    // The primary-key suffix makes every index entry unique and provides the
    // row lookup key payload. It is always ascending: uniqueness/order of the
    // suffix is independent of the indexed column directions.
    encode_composite_key_into(pk_values, &[], out);
}

pub fn index_prefix(table_id: u32, index_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    index_prefix_into(table_id, index_id, &mut out);
    out
}

/// Write `[table_id BE][KIND_INDEX][index_id BE]` into `out` after clearing it.
pub fn index_prefix_into(table_id: u32, index_id: u32, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&table_id.to_be_bytes());
    out.push(KIND_INDEX);
    out.extend_from_slice(&index_id.to_be_bytes());
}

/// Smallest strict byte-string successor of `prefix`, or `None` for a prefix
/// consisting entirely of `0xff` bytes.
pub fn prefix_successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(prefix.len());
    if prefix_successor_into(prefix, &mut out) {
        Some(out)
    } else {
        None
    }
}

/// Write the strict byte-string successor of `prefix` into `out` after clearing it.
/// Returns `false` when `prefix` consists entirely of `0xff` bytes.
pub fn prefix_successor_into(prefix: &[u8], out: &mut Vec<u8>) -> bool {
    out.clear();
    out.extend_from_slice(prefix);
    while let Some(last) = out.last_mut() {
        if *last == 0xff {
            out.pop();
        } else {
            *last += 1;
            return true;
        }
    }
    false
}

/// Half-open scan range containing every row of `table_id`.
pub fn table_range(table_id: u32) -> (Vec<u8>, Vec<u8>) {
    (row_prefix(table_id), row_prefix_end(table_id))
}

/// Half-open scan range containing every entry of one index.  The finite
/// prefixes generated here always have a successor.
pub fn index_range(table_id: u32, index_id: u32) -> (Vec<u8>, Vec<u8>) {
    let start = index_prefix(table_id, index_id);
    let end = prefix_successor(&start).unwrap_or_default();
    (start, end)
}

pub fn meta_table_catalog_key(table_id: u32) -> Vec<u8> {
    prefixed_u32(META_TABLE_CATALOG, table_id)
}

pub fn meta_table_catalog_prefix() -> Vec<u8> {
    vec![META_TABLE_CATALOG]
}

pub fn meta_name_index_key(schema: &str, name: &str) -> Vec<u8> {
    let mut out = vec![META_NAME_INDEX];
    out.extend_from_slice(schema.as_bytes());
    out.push(0);
    out.extend_from_slice(name.as_bytes());
    out
}

pub fn meta_partition_key(table_id: u32, partition_id: u64) -> Vec<u8> {
    let mut out = prefixed_u32(META_PARTITION, table_id);
    out.extend_from_slice(&partition_id.to_be_bytes());
    out
}

pub fn meta_partition_prefix(table_id: u32) -> Vec<u8> {
    prefixed_u32(META_PARTITION, table_id)
}

pub fn meta_sequence_key(sequence_id: u32) -> Vec<u8> {
    prefixed_u32(META_SEQUENCE, sequence_id)
}

pub fn meta_sequence_prefix() -> Vec<u8> {
    vec![META_SEQUENCE]
}

pub fn meta_2pc_key(txn_id: u64) -> Vec<u8> {
    let mut out = vec![META_2PC_WAL];
    out.extend_from_slice(&txn_id.to_be_bytes());
    out
}

fn prefixed_u32(tag: u8, value: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(tag);
    out.extend_from_slice(&value.to_be_bytes());
    out
}

/// Encode a full row value using `ROW_FORMAT_V2`:
/// `[0x02][col_count: u16 LE][offsets: (col_count + 1) * u32 LE][payload]`.
pub fn encode_row(values: &[Value]) -> Result<Vec<u8>, DbError> {
    let mut out = Vec::with_capacity(1 + 2 + (values.len() + 1) * 4 + values.len() * 12);
    encode_row_into(values, &mut out)?;
    Ok(out)
}

/// Scratch-buffer variant of [`encode_row`]: clears `out`, encodes the row in
/// `ROW_FORMAT_V2`, and retains capacity across repeated calls.
pub fn encode_row_into(values: &[Value], out: &mut Vec<u8>) -> Result<(), DbError> {
    if values.len() > u16::MAX as usize {
        return Err(DbError::Storage(format!(
            "row has {} columns, exceeding maximum {}",
            values.len(),
            u16::MAX
        )));
    }
    let col_count = values.len();
    let header_len = 1 + 2 + (col_count + 1) * 4;
    out.clear();
    out.resize(header_len, 0);
    out[0] = ROW_FORMAT_V2;
    out[1..3].copy_from_slice(&(col_count as u16).to_le_bytes());
    for (i, val) in values.iter().enumerate() {
        let rel = u32::try_from(out.len() - header_len).map_err(|_| {
            DbError::Storage("encoded row exceeds u32 column offset limit".into())
        })?;
        let slot = 3 + i * 4;
        out[slot..slot + 4].copy_from_slice(&rel.to_le_bytes());
        encode_value_into(val, out);
    }
    let end_rel = u32::try_from(out.len() - header_len)
        .map_err(|_| DbError::Storage("encoded row exceeds u32 payload size limit".into()))?;
    let end_slot = 3 + col_count * 4;
    out[end_slot..end_slot + 4].copy_from_slice(&end_rel.to_le_bytes());
    Ok(())
}

#[cfg(test)]
fn encode_row_v1(values: &[Value]) -> Result<Vec<u8>, DbError> {
    let payload = postcard::to_allocvec(values)
        .map_err(|e| DbError::Storage(format!("row value encoding failed: {e}")))?;
    let mut out = Vec::with_capacity(payload.len() + 1);
    out.push(ROW_FORMAT_V1);
    out.extend_from_slice(&payload);
    Ok(out)
}

#[inline]
fn push_varint_u64(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

#[inline]
fn push_zigzag_i64(out: &mut Vec<u8>, n: i64) {
    let zz = ((n << 1) ^ (n >> 63)) as u64;
    push_varint_u64(out, zz);
}

fn encode_value_into(val: &Value, out: &mut Vec<u8>) {
    use std::fmt::Write;
    struct StackStr {
        buf: [u8; 128],
        len: usize,
        overflow: Option<String>,
    }
    impl StackStr {
        fn new() -> Self {
            Self {
                buf: [0u8; 128],
                len: 0,
                overflow: None,
            }
        }
        fn as_bytes(&self) -> &[u8] {
            match &self.overflow {
                Some(s) => s.as_bytes(),
                None => &self.buf[..self.len],
            }
        }
    }
    impl std::fmt::Write for StackStr {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            if let Some(ov) = &mut self.overflow {
                ov.push_str(s);
                return Ok(());
            }
            let bytes = s.as_bytes();
            if self.len + bytes.len() <= self.buf.len() {
                self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
                self.len += bytes.len();
            } else {
                let mut ov = String::with_capacity(self.len + bytes.len());
                // Safety invariant: everything written so far came from valid UTF-8 `s`.
                let prefix = std::str::from_utf8(&self.buf[..self.len]).map_err(|_| std::fmt::Error)?;
                ov.push_str(prefix);
                ov.push_str(s);
                self.overflow = Some(ov);
            }
            Ok(())
        }
    }

    match val {
        Value::Null => out.push(0),
        Value::Bool(b) => {
            out.push(1);
            out.push(u8::from(*b));
        }
        Value::Int64(n) => {
            out.push(2);
            push_zigzag_i64(out, *n);
        }
        Value::Float64(f) => {
            out.push(3);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Value::Decimal(d) => {
            out.push(4);
            let mut writer = StackStr::new();
            let _ = write!(&mut writer, "{d}");
            let bytes = writer.as_bytes();
            push_varint_u64(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
        Value::Varchar(s) => {
            out.push(5);
            let bytes = s.as_bytes();
            push_varint_u64(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
        Value::Timestamp(v) => {
            out.push(6);
            push_zigzag_i64(out, *v);
        }
        Value::Bytes(b) => {
            out.push(7);
            push_varint_u64(out, b.len() as u64);
            out.extend_from_slice(b);
        }
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => {
            out.push(8);
            push_zigzag_i64(out, *utc_micros);
            push_zigzag_i64(out, i64::from(*offset_minutes));
        }
        Value::Time(v) => {
            out.push(9);
            push_zigzag_i64(out, *v);
        }
        Value::IntervalYm(m) => {
            out.push(10);
            push_zigzag_i64(out, i64::from(*m));
        }
        Value::IntervalDs(v) => {
            out.push(11);
            push_zigzag_i64(out, *v);
        }
    }
}

struct V2RowView<'a> {
    col_count: usize,
    offsets: &'a [u8],
    data: &'a [u8],
}

impl<'a> V2RowView<'a> {
    fn parse(payload: &'a [u8]) -> Result<Self, DbError> {
        if payload.len() < 2 {
            return Err(DbError::Storage("truncated v2 row header".into()));
        }
        let col_count = u16::from_le_bytes([payload[0], payload[1]]) as usize;
        let offsets_len = (col_count + 1) * 4;
        let data_start = 2usize
            .checked_add(offsets_len)
            .ok_or_else(|| DbError::Storage("v2 row header overflow".into()))?;
        if payload.len() < data_start {
            return Err(DbError::Storage(format!(
                "truncated v2 row offset table for {col_count} columns in {} payload bytes",
                payload.len()
            )));
        }
        let offsets = &payload[2..data_start];
        let data = &payload[data_start..];
        if Self::offset_at(offsets, 0) != 0 {
            return Err(DbError::Storage("v2 row initial offset must be 0".into()));
        }
        let mut prev = 0usize;
        for i in 1..=col_count {
            let next = Self::offset_at(offsets, i);
            if next < prev || next > data.len() {
                return Err(DbError::Storage("corrupt v2 row column offset".into()));
            }
            prev = next;
        }
        if prev != data.len() {
            return Err(DbError::Storage(format!(
                "v2 row value has {} trailing bytes",
                data.len() - prev
            )));
        }
        Ok(Self {
            col_count,
            offsets,
            data,
        })
    }

    #[inline]
    fn offset_at(offsets: &[u8], idx: usize) -> usize {
        let base = idx * 4;
        u32::from_le_bytes([
            offsets[base],
            offsets[base + 1],
            offsets[base + 2],
            offsets[base + 3],
        ]) as usize
    }

    #[inline]
    fn col_slice(&self, idx: usize) -> &'a [u8] {
        let start = Self::offset_at(self.offsets, idx);
        let end = Self::offset_at(self.offsets, idx + 1);
        &self.data[start..end]
    }
}

/// Result of zero-copy typed inspection of a `ROW_FORMAT_V2` column slice.
pub enum RawCol<T> {
    Null,
    Value(T),
    /// Stored value has a different wire tag (e.g. `Decimal` in an `Int64`
    /// comparison or NaN/unsupported variant); caller falls back to full eval.
    Fallback,
}

/// Zero-copy reader over a validated `ROW_FORMAT_V2` encoded row.
pub struct RawV2Row<'a> {
    view: V2RowView<'a>,
}

impl<'a> RawV2Row<'a> {
    /// Parse a `ROW_FORMAT_V2` byte slice, returning `Ok(None)` for `V1` rows.
    #[inline]
    pub fn parse(bytes: &'a [u8]) -> Result<Option<Self>, DbError> {
        let Some((&version, payload)) = bytes.split_first() else {
            return Err(DbError::Storage("empty encoded row".into()));
        };
        if version != ROW_FORMAT_V2 {
            return Ok(None);
        }
        Ok(Some(Self {
            view: V2RowView::parse(payload)?,
        }))
    }

    #[inline]
    pub fn col_count(&self) -> usize {
        self.view.col_count
    }

    #[inline]
    pub fn col_is_null(&self, idx: usize) -> Result<bool, DbError> {
        if idx >= self.view.col_count {
            return Err(DbError::Storage(format!(
                "v2 column index {idx} out of bounds for {} columns",
                self.view.col_count
            )));
        }
        let slice = self.view.col_slice(idx);
        if slice.is_empty() {
            return Err(DbError::Storage("empty v2 column slice".into()));
        }
        Ok(slice[0] == 0)
    }

    #[inline]
    pub fn col_i64(&self, idx: usize) -> Result<RawCol<i64>, DbError> {
        self.read_zigzag_tag(idx, 2)
    }

    #[inline]
    pub fn col_timestamp(&self, idx: usize) -> Result<RawCol<i64>, DbError> {
        self.read_zigzag_tag(idx, 6)
    }

    #[inline]
    fn read_zigzag_tag(&self, idx: usize, expected_tag: u8) -> Result<RawCol<i64>, DbError> {
        if idx >= self.view.col_count {
            return Err(DbError::Storage(format!(
                "v2 column index {idx} out of bounds for {} columns",
                self.view.col_count
            )));
        }
        let slice = self.view.col_slice(idx);
        let Some((&tag, rest)) = slice.split_first() else {
            return Err(DbError::Storage("empty v2 column slice".into()));
        };
        if tag == 0 {
            return Ok(RawCol::Null);
        }
        if tag != expected_tag {
            return Ok(RawCol::Fallback);
        }
        let mut cursor = PostcardValueCursor {
            bytes: rest,
            pos: 0,
        };
        let v = cursor.zigzag_i64()?;
        if cursor.pos != rest.len() {
            return Err(DbError::Storage(format!(
                "v2 column value has {} trailing bytes",
                rest.len() - cursor.pos
            )));
        }
        Ok(RawCol::Value(v))
    }

    #[inline]
    pub fn col_bool(&self, idx: usize) -> Result<RawCol<bool>, DbError> {
        if idx >= self.view.col_count {
            return Err(DbError::Storage(format!(
                "v2 column index {idx} out of bounds for {} columns",
                self.view.col_count
            )));
        }
        let slice = self.view.col_slice(idx);
        match slice {
            [0] => Ok(RawCol::Null),
            [1, 0] => Ok(RawCol::Value(false)),
            [1, 1] => Ok(RawCol::Value(true)),
            [1, ..] => Err(DbError::Storage("invalid boolean row value".into())),
            [] => Err(DbError::Storage("empty v2 column slice".into())),
            _ => Ok(RawCol::Fallback),
        }
    }

    #[inline]
    pub fn col_f64(&self, idx: usize) -> Result<RawCol<f64>, DbError> {
        if idx >= self.view.col_count {
            return Err(DbError::Storage(format!(
                "v2 column index {idx} out of bounds for {} columns",
                self.view.col_count
            )));
        }
        let slice = self.view.col_slice(idx);
        let Some((&tag, rest)) = slice.split_first() else {
            return Err(DbError::Storage("empty v2 column slice".into()));
        };
        if tag == 0 {
            return Ok(RawCol::Null);
        }
        if tag != 3 {
            return Ok(RawCol::Fallback);
        }
        if rest.len() != 8 {
            return Err(DbError::Storage("invalid f64 row value length".into()));
        }
        let mut raw = [0u8; 8];
        raw.copy_from_slice(rest);
        let v = f64::from_le_bytes(raw);
        if !v.is_finite() {
            return Ok(RawCol::Fallback);
        }
        Ok(RawCol::Value(v))
    }

    #[inline]
    pub fn col_str(&self, idx: usize) -> Result<RawCol<&'a str>, DbError> {
        if idx >= self.view.col_count {
            return Err(DbError::Storage(format!(
                "v2 column index {idx} out of bounds for {} columns",
                self.view.col_count
            )));
        }
        let slice = self.view.col_slice(idx);
        let Some((&tag, rest)) = slice.split_first() else {
            return Err(DbError::Storage("empty v2 column slice".into()));
        };
        if tag == 0 {
            return Ok(RawCol::Null);
        }
        if tag != 5 {
            return Ok(RawCol::Fallback);
        }
        let mut cursor = PostcardValueCursor {
            bytes: rest,
            pos: 0,
        };
        let len = cursor.varint_usize()?;
        if cursor.pos.saturating_add(len) != rest.len() {
            return Err(DbError::Storage(format!(
                "v2 varchar slice length mismatch: {} remaining vs {len}",
                rest.len().saturating_sub(cursor.pos)
            )));
        }
        let bytes = &rest[cursor.pos..];
        let s = std::str::from_utf8(bytes)
            .map_err(|_| DbError::Storage("varchar row value is not valid UTF-8".into()))?;
        Ok(RawCol::Value(s))
    }

    /// Decode either all columns (`needed == None`) or only `needed` columns into `out`
    /// without re-parsing the V2 header.
    pub fn decode_into(
        &self,
        needed: Option<&[bool]>,
        out: &mut Vec<Value>,
    ) -> Result<(), DbError> {
        if let Some(needed) = needed {
            if self.view.col_count != needed.len() {
                return Err(DbError::Storage(format!(
                    "row value has {} columns, expected {}",
                    self.view.col_count,
                    needed.len()
                )));
            }
            if !needed.iter().any(|n| *n) {
                out.clear();
                return Ok(());
            }
            out.clear();
            out.reserve(self.view.col_count);
            for (i, &need) in needed.iter().enumerate() {
                if need {
                    out.push(decode_v2_column(self.view.col_slice(i))?);
                } else {
                    out.push(Value::Null);
                }
            }
        } else {
            out.clear();
            out.reserve(self.view.col_count);
            for i in 0..self.view.col_count {
                out.push(decode_v2_column(self.view.col_slice(i))?);
            }
        }
        Ok(())
    }
}

fn decode_v2_column(slice: &[u8]) -> Result<Value, DbError> {
    let mut cursor = PostcardValueCursor {
        bytes: slice,
        pos: 0,
    };
    let val = cursor.value(true)?;
    if cursor.pos != slice.len() {
        return Err(DbError::Storage(format!(
            "v2 column value has {} trailing bytes",
            slice.len() - cursor.pos
        )));
    }
    Ok(val)
}

/// Inspect the encoded row's column count without decoding column values.
pub fn row_column_count(bytes: &[u8]) -> Result<usize, DbError> {
    let (version, payload) = bytes
        .split_first()
        .ok_or_else(|| DbError::Storage("empty encoded row".into()))?;
    match *version {
        ROW_FORMAT_V1 => {
            let mut cursor = PostcardValueCursor {
                bytes: payload,
                pos: 0,
            };
            let len = cursor.varint_usize()?;
            if len > payload.len() {
                return Err(DbError::Storage("malformed row column count".into()));
            }
            Ok(len)
        }
        ROW_FORMAT_V2 => {
            if payload.len() < 2 {
                return Err(DbError::Storage("truncated v2 row header".into()));
            }
            let col_count = u16::from_le_bytes([payload[0], payload[1]]) as usize;
            let data_start = 2 + (col_count + 1) * 4;
            if payload.len() < data_start {
                return Err(DbError::Storage("truncated v2 row offset table".into()));
            }
            Ok(col_count)
        }
        other => Err(DbError::Storage(format!(
            "unsupported row format version 0x{other:02x}"
        ))),
    }
}

/// Fast-path V2 decode when `ScanFilter` has already decoded and validated
/// `already_mask` columns into `already_values`: copies those values instead
/// of re-parsing them and decodes only remaining `needed` columns directly by offset.
/// Returns `Ok(false)` on V1 rows so the caller falls back cleanly.
pub fn decode_row_v2_complement_into(
    bytes: &[u8],
    needed: Option<&[bool]>,
    already_mask: &[bool],
    already_values: &[Value],
    out: &mut Vec<Value>,
) -> Result<bool, DbError> {
    let Some((&version, payload)) = bytes.split_first() else {
        return Err(DbError::Storage("empty encoded row".into()));
    };
    if version != ROW_FORMAT_V2 {
        return Ok(false);
    }
    let view = V2RowView::parse(payload)?;
    if view.col_count != already_mask.len() || view.col_count != already_values.len() {
        return Err(DbError::Storage(format!(
            "v2 row value has {} columns, expected {}",
            view.col_count,
            already_mask.len()
        )));
    }
    if let Some(needed) = needed
        && needed.len() != view.col_count
    {
        return Err(DbError::Storage(format!(
            "v2 row value has {} columns, expected {}",
            view.col_count,
            needed.len()
        )));
    }
    out.clear();
    out.reserve(view.col_count);
    for i in 0..view.col_count {
        let want = needed.is_none_or(|n| n[i]);
        if !want {
            out.push(Value::Null);
        } else if already_mask[i] {
            out.push(already_values[i].clone());
        } else {
            out.push(decode_v2_column(view.col_slice(i))?);
        }
    }
    Ok(true)
}

/// Decode a full row value. Malformed persisted bytes are a storage error,
/// never a panic. Trailing bytes are rejected so schema/version mistakes do
/// not silently decode to a prefix row.
pub fn decode_row(bytes: &[u8]) -> Result<Vec<Value>, DbError> {
    let (version, payload) = bytes
        .split_first()
        .ok_or_else(|| DbError::Storage("empty encoded row".into()))?;
    match *version {
        ROW_FORMAT_V1 => {
            let (values, trailing) = postcard::take_from_bytes::<Vec<Value>>(payload)
                .map_err(|e| DbError::Storage(format!("row value decoding failed: {e}")))?;
            if !trailing.is_empty() {
                return Err(DbError::Storage(format!(
                    "row value has {} trailing bytes",
                    trailing.len()
                )));
            }
            Ok(values)
        }
        ROW_FORMAT_V2 => {
            let mut out = Vec::new();
            decode_row_into(bytes, &mut out)?;
            Ok(out)
        }
        other => Err(DbError::Storage(format!(
            "unsupported row format version 0x{other:02x}"
        ))),
    }
}

/// Scratch-reusing full-row decode (P3.2): same format validation as the
/// projected walker with every column decoded. Used by the push-scan path
/// so scan memory is allocated once per scan, not once per row.
pub fn decode_row_into(bytes: &[u8], out: &mut Vec<Value>) -> Result<(), DbError> {
    let (version, payload) = bytes
        .split_first()
        .ok_or_else(|| DbError::Storage("empty encoded row".into()))?;
    if *version == ROW_FORMAT_V2 {
        let view = V2RowView::parse(payload)?;
        out.clear();
        out.reserve(view.col_count);
        for i in 0..view.col_count {
            out.push(decode_v2_column(view.col_slice(i))?);
        }
        return Ok(());
    }
    if *version != ROW_FORMAT_V1 {
        return Err(DbError::Storage(format!(
            "unsupported row format version 0x{version:02x}"
        )));
    }
    let mut cursor = PostcardValueCursor {
        bytes: payload,
        pos: 0,
    };
    let len = cursor.varint_usize()?;
    // Bounded decode (E5): the column count is persisted data and must never
    // drive an unvalidated allocation. Every encoded value occupies at least
    // one payload byte (the variant varint), so a count exceeding the payload
    // size is impossible for valid rows — corruption is rejected before the
    // reserve, never after a multi-gigabyte allocation attempt.
    if len > payload.len() {
        return Err(DbError::Storage(format!(
            "row value claims {len} columns in {} payload bytes",
            payload.len()
        )));
    }
    out.clear();
    out.reserve(len);
    for _ in 0..len {
        out.push(cursor.value(true)?);
    }
    if cursor.pos != payload.len() {
        return Err(DbError::Storage(format!(
            "row value has {} trailing bytes",
            payload.len() - cursor.pos
        )));
    }
    Ok(())
}

/// Decode a full row while omitting values whose column positions are false in
/// `needed`. Omitted positions are returned as SQL NULL so row width and column
/// indexes remain stable for the executor. This is a storage CPU optimization
/// only; callers must prove that omitted columns are never semantically used.
///
/// Postcard does not implement `IgnoredAny`, so this uses a small parser for
/// the exact `Vec<Value>` representation written by [`encode_row`]. Regression
/// tests compare it with full serde decoding for every value variant.
pub fn decode_row_projected(bytes: &[u8], needed: &[bool]) -> Result<Vec<Value>, DbError> {
    let mut values = Vec::with_capacity(needed.len());
    decode_row_projected_into(bytes, needed, &mut values)?;
    Ok(values)
}

/// Scratch-reusing variant of [`decode_row_projected`]: fills `out` instead
/// of allocating a fresh vector per row. Decode walks are the scan hot
/// path; with a reused buffer a scan allocates row memory once per scan
/// rather than once per row (P3.2). Semantics — validation, placeholder
/// Nulls for unneeded slots, trailing-byte rejection — are identical.
pub fn decode_row_projected_into(
    bytes: &[u8],
    needed: &[bool],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    let (version, payload) = bytes
        .split_first()
        .ok_or_else(|| DbError::Storage("empty encoded row".into()))?;
    if *version == ROW_FORMAT_V2 {
        let view = V2RowView::parse(payload)?;
        if view.col_count != needed.len() {
            return Err(DbError::Storage(format!(
                "row value has {} columns, expected {}",
                view.col_count,
                needed.len()
            )));
        }
        out.clear();
        out.reserve(view.col_count);
        for (i, &need) in needed.iter().enumerate() {
            if need {
                out.push(decode_v2_column(view.col_slice(i))?);
            } else {
                out.push(Value::Null);
            }
        }
        return Ok(());
    }
    if *version != ROW_FORMAT_V1 {
        return Err(DbError::Storage(format!(
            "unsupported row format version 0x{version:02x}"
        )));
    }
    let mut cursor = PostcardValueCursor {
        bytes: payload,
        pos: 0,
    };
    let len = cursor.varint_usize()?;
    // Bounded decode (E5): schema-exact validation before any allocation —
    // rows encode exactly the schema width, so a mismatch is corruption, and
    // the count can never exceed the payload size (one byte minimum per
    // value). Both checks precede the reserve.
    if len != needed.len() {
        return Err(DbError::Storage(format!(
            "row value has {len} columns, expected {}",
            needed.len()
        )));
    }
    if len > payload.len() {
        return Err(DbError::Storage(format!(
            "row value claims {len} columns in {} payload bytes",
            payload.len()
        )));
    }
    out.clear();
    out.reserve(len);
    for index in 0..len {
        if needed.get(index).copied().unwrap_or(true) {
            out.push(cursor.value(true)?);
        } else {
            cursor.skip()?;
            out.push(Value::Null);
        }
    }
    if cursor.pos != payload.len() {
        return Err(DbError::Storage(format!(
            "row value has {} trailing bytes",
            payload.len() - cursor.pos
        )));
    }
    Ok(())
}

/// Projected decode into a slot vector that persists across rows: a text
/// slot keeps its allocation, so a scan that rejects most rows on a string
/// comparison does not allocate per row. Slots not in `needed` become NULL.
pub fn decode_row_projected_reuse(
    bytes: &[u8],
    needed: &[bool],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    if out.len() != needed.len() {
        out.clear();
        out.resize(needed.len(), Value::Null);
    }
    let (version, payload) = bytes
        .split_first()
        .ok_or_else(|| DbError::Storage("empty encoded row".into()))?;
    if *version == ROW_FORMAT_V2 {
        let view = V2RowView::parse(payload)?;
        if view.col_count != needed.len() {
            return Err(DbError::Storage(format!(
                "row value has {} columns, expected {}",
                view.col_count,
                needed.len()
            )));
        }
        for (i, (slot, &need)) in out.iter_mut().zip(needed.iter()).enumerate() {
            if need {
                let slice = view.col_slice(i);
                if let Value::Varchar(text) = slot
                    && slice.first() == Some(&5)
                {
                    let mut cursor = PostcardValueCursor {
                        bytes: slice,
                        pos: 1,
                    };
                    let len = cursor.varint_usize()?;
                    if cursor.pos.saturating_add(len) != slice.len() {
                        return Err(DbError::Storage(format!(
                            "v2 column value length mismatch: {} remaining vs {len}",
                            slice.len().saturating_sub(cursor.pos)
                        )));
                    }
                    let str_bytes = cursor.take(len)?;
                    let value = std::str::from_utf8(str_bytes).map_err(|_| {
                        DbError::Storage("varchar row value is not valid UTF-8".into())
                    })?;
                    text.clear();
                    text.push_str(value);
                } else {
                    *slot = decode_v2_column(slice)?;
                }
            } else if !matches!(slot, Value::Null) {
                *slot = Value::Null;
            }
        }
        return Ok(());
    }
    if *version != ROW_FORMAT_V1 {
        return Err(DbError::Storage(format!(
            "unsupported row format version 0x{version:02x}"
        )));
    }
    let mut cursor = PostcardValueCursor {
        bytes: payload,
        pos: 0,
    };
    let len = cursor.varint_usize()?;
    if len != needed.len() {
        return Err(DbError::Storage(format!(
            "row value has {len} columns, expected {}",
            needed.len()
        )));
    }
    for (slot, needed) in out.iter_mut().zip(needed.iter().copied()) {
        // Variant 5 is VARCHAR: refill the existing buffer in place.
        if needed
            && let Value::Varchar(text) = slot
            && cursor.bytes.get(cursor.pos) == Some(&5)
        {
            cursor.pos += 1;
            let bytes = cursor.bytes_with_len()?;
            let value = std::str::from_utf8(bytes)
                .map_err(|_| DbError::Storage("varchar row value is not valid UTF-8".into()))?;
            text.clear();
            text.push_str(value);
            continue;
        }
        if needed {
            *slot = cursor.value(true)?;
        } else {
            cursor.skip()?;
            if !matches!(slot, Value::Null) {
                *slot = Value::Null;
            }
        }
    }
    if cursor.pos != payload.len() {
        return Err(DbError::Storage(format!(
            "row value has {} trailing bytes",
            payload.len() - cursor.pos
        )));
    }
    Ok(())
}

struct PostcardValueCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl PostcardValueCursor<'_> {
    fn byte(&mut self) -> Result<u8, DbError> {
        let Some(byte) = self.bytes.get(self.pos).copied() else {
            return Err(DbError::Storage("truncated row value".into()));
        };
        self.pos += 1;
        Ok(byte)
    }

    fn take(&mut self, len: usize) -> Result<&[u8], DbError> {
        if self.pos + len > self.bytes.len() {
            return Err(DbError::Storage("truncated row value payload".into()));
        }
        let out = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(out)
    }

    fn varint_u64(&mut self) -> Result<u64, DbError> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
        }
        Err(DbError::Storage("invalid row value varint".into()))
    }

    fn varint_usize(&mut self) -> Result<usize, DbError> {
        usize::try_from(self.varint_u64()?)
            .map_err(|_| DbError::Storage("row value length does not fit usize".into()))
    }

    fn zigzag_i64(&mut self) -> Result<i64, DbError> {
        let encoded = self.varint_u64()?;
        Ok(((encoded >> 1) as i64) ^ -((encoded & 1) as i64))
    }

    fn bytes_with_len(&mut self) -> Result<&[u8], DbError> {
        let len = self.varint_usize()?;
        self.take(len)
    }

    /// Advance past one value without building it. Booleans and text are
    /// still validated, so a damaged row fails whichever columns are read.
    fn skip(&mut self) -> Result<(), DbError> {
        let variant = self.byte()?;
        match variant {
            0 => Ok(()),
            1 => match self.byte()? {
                0 | 1 => Ok(()),
                _ => Err(DbError::Storage("invalid boolean row value".into())),
            },
            2 | 6 | 9 | 10 | 11 => self.skip_varint(),
            3 => self.take(8).map(drop),
            4 => std::str::from_utf8(self.bytes_with_len()?)
                .map(drop)
                .map_err(|_| DbError::Storage("decimal row value is not valid UTF-8".into())),
            5 => std::str::from_utf8(self.bytes_with_len()?)
                .map(drop)
                .map_err(|_| DbError::Storage("varchar row value is not valid UTF-8".into())),
            7 => self.bytes_with_len().map(drop),
            8 => {
                self.skip_varint()?;
                self.skip_varint()
            }
            other => Err(DbError::Storage(format!(
                "unknown row value variant {other}"
            ))),
        }
    }

    fn skip_varint(&mut self) -> Result<(), DbError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        match rest.iter().take(10).position(|byte| byte & 0x80 == 0) {
            Some(last) => {
                self.pos += last + 1;
                Ok(())
            }
            None => Err(DbError::Storage("truncated row value".into())),
        }
    }

    fn value(&mut self, decode: bool) -> Result<Value, DbError> {
        // Serde enum discriminants are unsigned varints. This order is the
        // declaration order of trixdb_core::Value and is pinned by codec tests.
        let variant = self.varint_u64()?;
        match variant {
            0 => Ok(Value::Null),
            1 => {
                let byte = self.byte()?;
                if byte > 1 {
                    return Err(DbError::Storage("invalid boolean row value".into()));
                }
                Ok(if decode {
                    Value::Bool(byte != 0)
                } else {
                    Value::Null
                })
            }
            2 => {
                let value = self.zigzag_i64()?;
                Ok(if decode {
                    Value::Int64(value)
                } else {
                    Value::Null
                })
            }
            3 => {
                let bytes = self.take(8)?;
                let mut raw = [0u8; 8];
                raw.copy_from_slice(bytes);
                Ok(if decode {
                    Value::Float64(f64::from_le_bytes(raw))
                } else {
                    Value::Null
                })
            }
            4 => {
                let bytes = self.bytes_with_len()?;
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| DbError::Storage("decimal row value is not valid UTF-8".into()))?;
                if !decode {
                    return Ok(Value::Null);
                }
                let decimal = text.parse().map_err(|_| {
                    DbError::Storage("decimal row value is not a valid decimal".into())
                })?;
                Ok(Value::Decimal(decimal))
            }
            5 => {
                let bytes = self.bytes_with_len()?;
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| DbError::Storage("varchar row value is not valid UTF-8".into()))?;
                Ok(if decode {
                    Value::Varchar(text.to_string())
                } else {
                    Value::Null
                })
            }
            6 => {
                let value = self.zigzag_i64()?;
                Ok(if decode {
                    Value::Timestamp(value)
                } else {
                    Value::Null
                })
            }
            7 => {
                let bytes = self.bytes_with_len()?;
                Ok(if decode {
                    Value::Bytes(bytes.to_vec())
                } else {
                    Value::Null
                })
            }
            8 => {
                let utc_micros = self.zigzag_i64()?;
                let offset_minutes = i16::try_from(self.zigzag_i64()?)
                    .map_err(|_| DbError::Storage("invalid time zone offset".into()))?;
                Ok(if decode {
                    Value::TimestampTz {
                        utc_micros,
                        offset_minutes,
                    }
                } else {
                    Value::Null
                })
            }
            9 => {
                let value = self.zigzag_i64()?;
                Ok(if decode {
                    Value::Time(value)
                } else {
                    Value::Null
                })
            }
            10 => {
                let months = i32::try_from(self.zigzag_i64()?)
                    .map_err(|_| DbError::Storage("invalid month interval".into()))?;
                Ok(if decode {
                    Value::IntervalYm(months)
                } else {
                    Value::Null
                })
            }
            11 => {
                let value = self.zigzag_i64()?;
                Ok(if decode {
                    Value::IntervalDs(value)
                } else {
                    Value::Null
                })
            }
            other => Err(DbError::Storage(format!(
                "unknown row value variant {other}"
            ))),
        }
    }
}

/// Encode a [`Row`]. This is a convenience wrapper around [`encode_row`];
/// the wire bytes are exactly `ROW_FORMAT_V1` plus `postcard(row.values)`.
pub fn encode_row_struct(row: &Row) -> Result<Vec<u8>, DbError> {
    encode_row(&row.values)
}

/// Decode directly into a [`Row`].
pub fn decode_row_struct(bytes: &[u8]) -> Result<Row, DbError> {
    decode_row(bytes).map(Row::new)
}

fn encode_i64_order(value: i64) -> [u8; 8] {
    ((value as u64) ^ (1u64 << 63)).to_be_bytes()
}

fn encode_f64_order(value: f64) -> [u8; 8] {
    let value = if value == 0.0 { 0.0 } else { value };
    let bits = value.to_bits();
    if (bits >> 63) == 1 {
        (!bits).to_be_bytes()
    } else {
        (bits ^ (1u64 << 63)).to_be_bytes()
    }
}

fn encode_terminated_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    for byte in bytes {
        if *byte == 0 {
            out.extend_from_slice(&[0x00, 0xFF]);
        } else {
            out.push(*byte);
        }
    }
    out.extend_from_slice(&[0x00, 0x00]);
}

/// Decimal order encoding. A nonzero value is `0.<digits> * 10^exponent`:
/// sign byte `0xC0`, order-preserving i16 exponent, the digits packed in pairs
/// as `pair + 1`, and a zero terminator, so a digit prefix sorts first. Zero
/// is the sentinel `0x80`; negative values invert every byte of the positive
/// encoding (the sign byte becomes `0x3F`).
fn encode_decimal_order_into(value: &Decimal, out: &mut Vec<u8>) {
    let (negative, mut coefficient, power) = value.parts();
    if coefficient == 0 {
        out.push(0x80);
        return;
    }
    let start = out.len();
    let mut digits = [0u8; 40];
    let mut len = 0usize;
    // Extract right to left; small coefficients use native division.
    while coefficient > u128::from(u64::MAX) {
        digits[39 - len] = (coefficient % 10) as u8;
        coefficient /= 10;
        len += 1;
    }
    let mut low = coefficient as u64;
    while low > 0 {
        digits[39 - len] = (low % 10) as u8;
        low /= 10;
        len += 1;
    }
    let exponent = len as i32 + power;
    out.push(0xC0);
    out.extend_from_slice(&(((exponent as i16) as u16) ^ 0x8000).to_be_bytes());
    for pair in digits[40 - len..].chunks(2) {
        out.push(pair[0] * 10 + pair.get(1).copied().unwrap_or(0) + 1);
    }
    out.push(0x00);
    if negative {
        for byte in &mut out[start..] {
            *byte = !*byte;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    /// Test-local shorthand matching the pre-refactor per-component API;
    /// production code writes into caller buffers directly.
    fn encode_key_component(value: &Value, desc: bool) -> Vec<u8> {
        let mut out = Vec::new();
        super::encode_key_component_into(value, desc, &mut out);
        out
    }

    /// Golden bytes: canonical decimal key forms. NUMBER keys must be
    /// representation-independent — Int64 fast-path payloads, integral
    /// decimals and scaled decimals of the same numeric value encode
    /// identically. These bytes are the on-disk format; changing them is a
    /// format break and must be deliberate.
    #[test]
    fn golden_canonical_decimal_key_bytes() {
        let decimal_ty = DataType::Decimal {
            precision: None,
            scale: None,
        };
        let five = canonical_key_value(&decimal_ty, &Value::Int64(5)).unwrap();
        assert_eq!(five, Value::Decimal(Decimal::from(5)));
        // All representations of numeric 5 share one key encoding.
        let lifted = encode_key_component(&five, false);
        let integral = encode_key_component(&Value::Decimal("5".parse().unwrap()), false);
        let scaled = encode_key_component(&Value::Decimal("5.0".parse().unwrap()), false);
        let scaled2 = encode_key_component(&Value::Decimal("5.00".parse().unwrap()), false);
        assert_eq!(lifted, integral);
        assert_eq!(integral, scaled);
        assert_eq!(scaled, scaled2);
        // Decimal zero is the single-byte special case 0x80 after the tags;
        // nonzero values carry sign/exponent/digit payloads and must be
        // longer — probes rely on this ordering shape.
        let zero = encode_key_component(&Value::Decimal(Decimal::ZERO), false);
        assert_eq!(zero, vec![KEY_TAG_NON_NULL, 0x80]);
        assert!(lifted.len() > zero.len());
    }

    /// Golden ordering: canonical numeric keys sort numerically across
    /// signs, magnitudes and scales — the property every range probe assumes.
    #[test]
    fn golden_numeric_key_ordering() {
        use std::str::FromStr;
        let ordered = [
            "-1000000", "-5.5", "-5", "-0.001", "0", "0.001", "4.999", "5", "5.001", "1000000",
        ];
        let keys: Vec<Vec<u8>> = ordered
            .iter()
            .map(|text| {
                encode_key_component(&Value::Decimal(Decimal::from_str(text).unwrap()), false)
            })
            .collect();
        for pair in keys.windows(2) {
            assert!(pair[0] < pair[1], "key ordering must be numeric: {pair:?}");
        }
        // And the Int64 fast path interleaves correctly once canonicalized.
        let decimal_ty = DataType::Decimal {
            precision: None,
            scale: None,
        };
        let minus_five = canonical_key_value(&decimal_ty, &Value::Int64(-5)).unwrap();
        assert_eq!(
            encode_key_component(&minus_five, false),
            keys[2],
            "canonicalized Int64(-5) must share the decimal key bytes"
        );
    }

    /// Signed float zero encodes canonically: -0.0 and 0.0 are the same key.
    #[test]
    fn golden_signed_zero_float_keys() {
        let pos = encode_key_component(&Value::Float64(0.0), false);
        let neg = encode_key_component(&Value::Float64(-0.0), false);
        assert_eq!(pos, neg, "signed zeros must share key bytes");
    }

    #[test]
    fn row_round_trip() {
        let values = vec![
            Value::Null,
            Value::Int64(-4),
            Value::Varchar("a\0b".into()),
            Value::Bytes(vec![0, 1, 255]),
        ];
        let decoded = decode_row(&encode_row(&values).unwrap()).unwrap();
        assert_eq!(decoded, values);
    }

    #[test]
    fn projected_row_decoding_matches_full_serde_decoding() {
        let values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Bool(false),
            Value::Int64(-123_456_789),
            Value::Float64(-42.5),
            Value::Decimal("12345678901234567890.1234".parse().unwrap()),
            Value::Decimal("-0.000000000000000001".parse().unwrap()),
            Value::Varchar("unicode é𝄞 and nul   payload".into()),
            Value::Timestamp(-1_234_567_890),
            Value::Bytes(vec![0, 1, 2, 127, 128, 255]),
        ];
        let encoded = encode_row(&values).unwrap();
        assert_eq!(
            decode_row_projected(&encoded, &vec![true; values.len()]).unwrap(),
            decode_row(&encoded).unwrap()
        );

        for needed in [
            vec![false; values.len()],
            values.iter().enumerate().map(|(i, _)| i % 2 == 0).collect(),
            values.iter().enumerate().map(|(i, _)| i % 3 != 1).collect(),
        ] {
            let projected = decode_row_projected(&encoded, &needed).unwrap();
            assert_eq!(projected.len(), values.len());
            for (index, value) in projected.iter().enumerate() {
                if needed[index] {
                    assert_eq!(value, &values[index], "index {index}");
                } else {
                    assert_eq!(value, &Value::Null, "index {index}");
                }
            }
        }
    }

    #[test]
    fn projected_row_decoding_rejects_width_mismatch_and_trailing_bytes() {
        let encoded = encode_row(&[Value::Int64(1), Value::Int64(2)]).unwrap();
        assert!(decode_row_projected(&encoded, &[true]).is_err());
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_row_projected(&trailing, &[true, true]).is_err());
    }

    #[test]
    fn signed_ints_sort_by_bytes() {
        let values = [i64::MIN, -2, -1, 0, 1, 2, i64::MAX];
        for pair in values.windows(2) {
            assert!(
                encode_key_component(&Value::Int64(pair[0]), false)
                    < encode_key_component(&Value::Int64(pair[1]), false)
            );
        }
    }

    #[test]
    fn decimal_examples_sort_by_bytes() {
        let ordered = [
            "-20", "-2", "-1.5", "-0.01", "0", "0.01", "0.2", "1", "2", "20",
        ];
        for pair in ordered.windows(2) {
            let a: Decimal = pair[0].parse().unwrap();
            let b: Decimal = pair[1].parse().unwrap();
            assert_eq!(a.cmp(&b), Ordering::Less);
            assert!(
                encode_key_component(&Value::Decimal(a), false)
                    < encode_key_component(&Value::Decimal(b), false),
                "{} < {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn deterministic_numeric_ordering_sample() {
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..1_000 {
            let a = next() as i64;
            let b = next() as i64;
            assert_eq!(
                a.cmp(&b),
                encode_key_component(&Value::Int64(a), false)
                    .cmp(&encode_key_component(&Value::Int64(b), false))
            );
        }
    }

    #[test]
    fn null_and_descending_order() {
        assert!(
            encode_key_component(&Value::Null, false)
                < encode_key_component(&Value::Int64(i64::MIN), false)
        );
        assert!(
            encode_key_component(&Value::Int64(2), true)
                < encode_key_component(&Value::Int64(1), true)
        );
    }

    #[test]
    fn strings_escape_nul_and_preserve_order() {
        for (a, b) in [("", "a"), ("a", "a\0"), ("a\0", "a\0b"), ("ab", "b")] {
            assert_eq!(
                a.cmp(b),
                encode_key_component(&Value::Varchar(a.into()), false)
                    .cmp(&encode_key_component(&Value::Varchar(b.into()), false)),
                "{a:?} vs {b:?}"
            );
        }
    }

    #[test]
    fn corrupt_column_count_is_structured_error_not_huge_allocation() {
        // E5 bounded decode: a row claiming billions of columns in a handful
        // of payload bytes must fail with a structured storage error BEFORE
        // any reserve — never an allocation abort.
        let mut row = vec![ROW_FORMAT_V1];
        let mut n: u64 = 1 << 32;
        loop {
            let mut byte = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                byte |= 0x80;
            }
            row.push(byte);
            if n == 0 {
                break;
            }
        }
        row.extend_from_slice(&[0, 0, 0]);
        let mut out = Vec::new();
        let err = decode_row_into(&row, &mut out).expect_err("corrupt count must error");
        assert!(
            matches!(err, DbError::Storage(_)),
            "structured storage error, got {err:?}"
        );
        assert!(out.is_empty(), "no partial allocation survives");

        let needed = [true, true];
        let err = decode_row_projected_into(&row, &needed, &mut out)
            .expect_err("schema mismatch must error before decode");
        assert!(matches!(err, DbError::Storage(_)));
    }

    #[test]
    fn corrupt_truncated_and_versioned_rows_are_structured_errors() {
        let mut out = Vec::new();
        let err = decode_row_into(&[0xEE, 1, 0], &mut out).expect_err("bad version");
        assert!(matches!(err, DbError::Storage(_)));
        let err = decode_row_into(&[], &mut out).expect_err("empty row");
        assert!(matches!(err, DbError::Storage(_)));
        let err = decode_row_into(&[ROW_FORMAT_V1, 3, 0], &mut out).expect_err("truncated");
        assert!(matches!(err, DbError::Storage(_)));
    }

    #[test]
    fn reused_slot_decode_matches_fresh_decode_across_rows() {
        let rows = [
            vec![Value::Int64(1), Value::Varchar("long text value".into()), Value::Null],
            vec![Value::Null, Value::Varchar("ab".into()), Value::Varchar("x".into())],
            vec![Value::Int64(3), Value::Null, Value::Bytes(vec![1, 2])],
            vec![Value::Int64(4), Value::Varchar("again".into()), Value::Bool(true)],
        ];
        for needed in [[true, true, true], [false, true, false], [true, false, true]] {
            let mut reused = Vec::new();
            for row in &rows {
                let encoded = encode_row(row).unwrap();
                decode_row_projected_reuse(&encoded, &needed, &mut reused).unwrap();
                assert_eq!(reused, decode_row_projected(&encoded, &needed).unwrap());
            }
        }
    }

    #[test]
    fn skipped_columns_are_still_validated() {
        let mut text = encode_row_v1(&[Value::Varchar("ab".into()), Value::Int64(1)]).unwrap();
        // version, column count, variant, length, then the first text byte.
        text[4] = 0xff;
        let mut boolean = encode_row_v1(&[Value::Bool(true), Value::Int64(1)]).unwrap();
        boolean[3] = 7;
        for damaged in [text, boolean] {
            let needed = [false, true];
            assert!(decode_row_projected(&damaged, &needed).is_err());
            assert!(decode_row_projected_reuse(&damaged, &needed, &mut Vec::new()).is_err());
        }
    }

    #[test]
    fn v1_and_v2_compatibility_and_corrupt_header_errors() {
        let values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Int64(-99),
            Value::Float64(3.5),
            Value::Decimal("12345678901234567890.00123".parse().unwrap()),
            Value::Varchar("hello v2".into()),
            Value::Timestamp(1_700_000_000_000_000),
            Value::Bytes(vec![9, 8, 7]),
            Value::TimestampTz {
                utc_micros: 123,
                offset_minutes: -180,
            },
            Value::Time(456),
            Value::IntervalYm(14),
            Value::IntervalDs(-999),
        ];
        let v1 = encode_row_v1(&values).unwrap();
        let v2 = encode_row(&values).unwrap();
        assert_eq!(v2[0], ROW_FORMAT_V2);
        assert_eq!(decode_row(&v1).unwrap(), values);
        assert_eq!(decode_row(&v2).unwrap(), values);
        assert_eq!(row_column_count(&v1).unwrap(), values.len());
        assert_eq!(row_column_count(&v2).unwrap(), values.len());

        // Corrupt V2 offset (non-zero start / out of bounds / non-monotonic / trailing).
        let mut bad_start = v2.clone();
        bad_start[3] = 1;
        assert!(decode_row(&bad_start).is_err());
        let mut bad_mono = v2.clone();
        bad_mono[7] = 0xff;
        bad_mono[8] = 0xff;
        assert!(decode_row(&bad_mono).is_err());
        let mut trailing = v2.clone();
        trailing.push(0x42);
        assert!(decode_row(&trailing).is_err());
    }

    #[test]
    fn valid_rows_still_decode_exactly() {
        let values = vec![
            Value::Int64(42),
            Value::Varchar("hello".into()),
            Value::Null,
        ];
        let encoded = encode_row(&values).unwrap();
        let mut out = Vec::new();
        decode_row_into(&encoded, &mut out).expect("valid row decodes");
        assert_eq!(out, values);
        let needed = [true, false, true];
        let mut projected = Vec::new();
        decode_row_projected_into(&encoded, &needed, &mut projected).expect("projected decode");
        assert_eq!(projected[0], Value::Int64(42));
        assert_eq!(projected[2], Value::Null);
    }

}
