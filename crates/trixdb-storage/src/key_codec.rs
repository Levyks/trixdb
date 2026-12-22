//! Order-preserving binary key encoding.
//!
//! Keys in this module are never serialized with serde/postcard. Byte order is
//! SQL sort order for the column type, which lets range predicates and ORDER
//! BY map directly onto ordered KV scans.
//!
//! Row keys are `[table][0x01][encoded pk...]`; secondary index keys are
//! `[table][0x02][index][encoded index columns...][encoded ascending pk...]`.
//! Both ids are a length byte (1 to 4) and that many big-endian bytes, so
//! keys follow id order and never meet the catalog kinds below.
//!
//! Every component is self-delimiting. SQL NULL is `0x00` and sorts first; no
//! other component starts with `0x00` or `0xff`, which a descending NULL is.
//! Column types come from the catalog, so equal leading bytes of different
//! types are deliberate.
//!
//! - Signed integers, dates, times, intervals and timestamps: `0x80 + n` and
//!   the `n` significant big-endian bytes of a value from zero up, `0x7f - n`
//!   and the inverted bytes of `-1 - value` below zero.
//! - Decimals: a sign and exponent byte, then digit pairs whose low bit says
//!   whether another follows (`encode_decimal_order_into`).
//! - Floats, booleans, UUIDs: `0x01` and the fixed-width payload; floats use
//!   the IEEE-754 sign/magnitude total-order transform with `-0.0`
//!   canonicalized to `+0.0`.
//! - Bytes and strings: `0x01`, NUL escaped as `00 ff`, terminator `00 00`.
//!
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
use trixdb_core::{DbError, Decimal, Value};

pub const KIND_ROW: u8 = 0x01;
pub const KIND_INDEX: u8 = 0x02;

/// Split a key of a table's rows, indexes or guards into the table id and what
/// follows it, kind byte first. Catalog and storage-private keys have none.
pub fn split_table_key(key: &[u8]) -> Option<(u32, &[u8])> {
    split_id(key).filter(|(_, rest)| !rest.is_empty())
}

/// Identify the SQL object owning a physical row or secondary-index key.
/// Catalog, guard and storage-private keys have no SQL row owner.
pub fn key_owner(key: &[u8]) -> Option<(u32, Option<u32>)> {
    let (table, rest) = split_table_key(key)?;
    match rest[0] {
        KIND_ROW => Some((table, None)),
        KIND_INDEX => split_id(&rest[1..]).map(|(index, _)| (table, Some(index))),
        _ => None,
    }
}

const MAX_ID_LEN: usize = 5;

fn encode_id(id: u32) -> ([u8; MAX_ID_LEN], usize) {
    let bytes = id.to_be_bytes();
    let len = (4 - id.leading_zeros() as usize / 8).max(1);
    let mut out = [0; MAX_ID_LEN];
    out[0] = len as u8;
    out[1..=len].copy_from_slice(&bytes[4 - len..]);
    (out, len + 1)
}

fn split_id(key: &[u8]) -> Option<(u32, &[u8])> {
    let (&len, rest) = key.split_first()?;
    if !(1..=4).contains(&len) {
        return None;
    }
    let (id, rest) = rest.split_at_checked(usize::from(len))?;
    let id = id.iter().fold(0, |id, byte| (id << 8) | u32::from(*byte));
    Some((id, rest))
}

/// Append the prefix every key of `table_id` starts with.
pub fn push_table_prefix(table_id: u32, out: &mut Vec<u8>) {
    let (bytes, len) = encode_id(table_id);
    out.extend_from_slice(&bytes[..len]);
}

/// Append an index id as index and guard keys carry it.
pub fn push_index_id(index_id: u32, out: &mut Vec<u8>) {
    push_table_prefix(index_id, out);
}

/// Half-open range of every key of `table_id`: rows, indexes and guards.
pub fn table_range(table_id: u32) -> (Vec<u8>, Vec<u8>) {
    let mut start = Vec::with_capacity(MAX_ID_LEN);
    push_table_prefix(table_id, &mut start);
    let end = prefix_successor(&start).unwrap_or_default();
    (start, end)
}

/// Key tag for SQL NULL. It is deliberately smaller than every non-null key.
pub const KEY_TAG_NULL: u8 = 0x00;
/// Tag of fixed-width and terminated non-null values. Integers and decimals
/// start with a byte above it, so it is a lower bound of every value.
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
        Value::Int64(v)
        | Value::Timestamp(v)
        | Value::Time(v)
        | Value::IntervalDs(v)
        | Value::TimestampTz { utc_micros: v, .. } => push_int(*v, out),
        Value::IntervalYm(months) => push_int(i64::from(*months), out),
        Value::Float64(v) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(&encode_f64_order(*v));
        }
        Value::Varchar(v) => {
            out.push(KEY_TAG_NON_NULL);
            encode_terminated_bytes(v.as_bytes(), out);
        }
        Value::Uuid(id) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(id);
        }
        Value::Bytes(v) => {
            out.push(KEY_TAG_NON_NULL);
            encode_terminated_bytes(v, out);
        }
        Value::Decimal(v) => encode_decimal_order_into(v, out),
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
    trixdb_core::Domain::from_data_type(ty)?.canonical_key(value)
}

pub fn row_key(table_id: u32, pk_values: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + pk_values.len() * 9 + 2);
    row_key_into(table_id, pk_values, &mut out);
    out
}

/// Write a row key into a caller-owned buffer after clearing it.
pub fn row_key_into(table_id: u32, pk_values: &[Value], out: &mut Vec<u8>) {
    row_prefix_into(table_id, out);
    encode_composite_key_into(pk_values, &[], out);
}

/// Row key of a single ascending `Int64` primary key, held inline.
#[derive(Clone, Copy)]
pub struct IntRowKey {
    bytes: [u8; MAX_ID_LEN + 1 + MAX_INT_LEN],
    len: u8,
}

impl IntRowKey {
    #[inline]
    pub fn new(table_id: u32, id: i64) -> Self {
        let mut bytes = [0; MAX_ID_LEN + 1 + MAX_INT_LEN];
        let (table, table_len) = encode_id(table_id);
        bytes[..table_len].copy_from_slice(&table[..table_len]);
        bytes[table_len] = KIND_ROW;
        let (int, int_len) = encode_int(id);
        let len = table_len + 1 + int_len;
        bytes[table_len + 1..len].copy_from_slice(&int[..int_len]);
        Self {
            bytes,
            len: len as u8,
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

pub fn row_prefix(table_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    row_prefix_into(table_id, &mut out);
    out
}

/// Length of [`row_prefix`].
pub fn row_prefix_len(table_id: u32) -> usize {
    encode_id(table_id).1 + 1
}

/// Write `[table][KIND_ROW]` into `out` after clearing it.
pub fn row_prefix_into(table_id: u32, out: &mut Vec<u8>) {
    out.clear();
    push_table_prefix(table_id, out);
    out.push(KIND_ROW);
}

/// Exclusive end prefix covering every row key but no secondary-index key.
pub fn row_prefix_end(table_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAX_ID_LEN + 1);
    push_table_prefix(table_id, &mut out);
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

/// Length of [`index_prefix`].
pub fn index_prefix_len(table_id: u32, index_id: u32) -> usize {
    encode_id(table_id).1 + 1 + encode_id(index_id).1
}

/// Write `[table][KIND_INDEX][index]` into `out` after clearing it.
pub fn index_prefix_into(table_id: u32, index_id: u32, out: &mut Vec<u8>) {
    out.clear();
    push_table_prefix(table_id, out);
    out.push(KIND_INDEX);
    push_index_id(index_id, out);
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
pub fn row_range(table_id: u32) -> (Vec<u8>, Vec<u8>) {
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

const MAX_INT_LEN: usize = 9;

#[inline]
fn encode_int(value: i64) -> ([u8; MAX_INT_LEN], usize) {
    // `!value` is `-1 - value`: the distance below zero without overflow.
    let mask = value >> 63;
    let magnitude = (value ^ mask) as u64;
    let len = 8 - magnitude.leading_zeros() as usize / 8;
    let mut out = [0; MAX_INT_LEN];
    out[0] = if mask == 0 {
        0x80 + len as u8
    } else {
        0x7f - len as u8
    };
    out[1..=len].copy_from_slice(&value.to_be_bytes()[8 - len..]);
    (out, len + 1)
}

fn push_int(value: i64, out: &mut Vec<u8>) {
    let (bytes, len) = encode_int(value);
    out.extend_from_slice(&bytes[..len]);
}

/// Split the integer component `key` starts with, inverted when `desc`, from
/// what follows it. `None` when the bytes are not one.
#[inline]
pub fn split_int(key: &[u8], desc: bool) -> Option<(i64, &[u8])> {
    let flip = if desc { 0xff } else { 0 };
    let (&head, rest) = key.split_first()?;
    let head = head ^ flip;
    let (len, sign) = if head >= 0x80 {
        (head - 0x80, 0)
    } else {
        (0x7f - head, 0xff)
    };
    if len > 8 {
        return None;
    }
    let (payload, rest) = rest.split_at_checked(usize::from(len))?;
    let mut bytes = [sign; 8];
    for (to, from) in bytes[8 - usize::from(len)..].iter_mut().zip(payload) {
        *to = from ^ flip;
    }
    Some((i64::from_be_bytes(bytes), rest))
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

/// `encode_decimal_order_into` writes at most this many digit pairs.
const MAX_DECIMAL_PAIRS: usize = 20;
const DECIMAL_ZERO: u8 = 0x80;
/// Leading bytes of a positive value: an exponent of `1..=DECIMAL_INLINE` is
/// part of the byte, others follow it in a byte of their own.
const DECIMAL_LOW: u8 = 0x81;
const DECIMAL_INLINE: i32 = 40;
const DECIMAL_HIGH: u8 = DECIMAL_LOW + DECIMAL_INLINE as u8 + 1;
/// Exponents of a `NUMBER` are `-129..=126`.
const DECIMAL_BIAS: i32 = 129;

/// Decimal order encoding. A nonzero value is `0.<digits> * 10^exponent`: the
/// exponent, then the digits in pairs as `pair * 2`, plus one when another
/// pair follows, so a digit prefix sorts first. Negative values invert every
/// byte of the positive encoding, which puts them below zero's `0x80`.
fn encode_decimal_order_into(value: &Decimal, out: &mut Vec<u8>) {
    let (negative, mut coefficient, power) = value.parts();
    if coefficient.is_zero() {
        out.push(DECIMAL_ZERO);
        return;
    }
    let start = out.len();
    let mut pairs = [0u8; MAX_DECIMAL_PAIRS];
    let mut first = MAX_DECIMAL_PAIRS;
    let digits;
    if let Some(small) = coefficient
        .native()
        .and_then(|native| u64::try_from(native).ok())
        .filter(|small| *small < 10u64.pow(18))
    {
        digits = small.ilog10() as i32 + 1;
        let mut rest = if digits % 2 == 0 { small } else { small * 10 };
        while rest > 0 {
            first -= 1;
            pairs[first] = (rest % 100) as u8;
            rest /= 100;
        }
    } else {
        let mut reversed = [0u8; 2 * MAX_DECIMAL_PAIRS];
        let mut len = 0usize;
        while !coefficient.is_zero() {
            reversed[len] = coefficient.div_rem_small(10) as u8;
            len += 1;
        }
        digits = len as i32;
        first -= len.div_ceil(2);
        for (index, digit) in reversed[..len].iter().rev().enumerate() {
            pairs[first + index / 2] += if index % 2 == 0 { digit * 10 } else { *digit };
        }
    }
    let exponent = digits + power;
    if (1..=DECIMAL_INLINE).contains(&exponent) {
        out.push(DECIMAL_LOW + exponent as u8);
    } else {
        out.push(if exponent < 1 {
            DECIMAL_LOW
        } else {
            DECIMAL_HIGH
        });
        out.push((exponent + DECIMAL_BIAS) as u8);
    }
    out.extend(pairs[first..].iter().map(|pair| pair * 2 + 1));
    if let Some(last) = out.last_mut() {
        *last -= 1;
    }
    if negative {
        for byte in &mut out[start..] {
            *byte = !*byte;
        }
    }
}

/// Split the decimal component `key` starts with, inverted when `desc`, from
/// what follows it: the bytes alone, without computing the value.
pub fn split_decimal(key: &[u8], desc: bool) -> Option<(&[u8], &[u8])> {
    let head = *key.first()?;
    if head == if desc { !DECIMAL_ZERO } else { DECIMAL_ZERO } {
        return Some(key.split_at(1));
    }
    // A leading byte in the upper half is stored as a positive value is.
    let flip = if head >= 0x80 { 0 } else { 0xff };
    let digits = match head ^ flip {
        DECIMAL_LOW | DECIMAL_HIGH => 2,
        DECIMAL_LOW..DECIMAL_HIGH => 1,
        _ => return None,
    };
    let last = key
        .get(digits..)?
        .iter()
        .take(MAX_DECIMAL_PAIRS)
        .position(|pair| (pair ^ flip) & 1 == 0)?;
    Some(key.split_at(digits + last + 1))
}

/// The value of one component [`split_decimal`] returned.
pub fn decode_decimal(component: &[u8], desc: bool) -> Option<Decimal> {
    let head = *component.first()?;
    let zero = if desc { !DECIMAL_ZERO } else { DECIMAL_ZERO };
    if head == zero {
        return Some(Decimal::ZERO);
    }
    let flip = if head >= 0x80 { 0 } else { 0xff };
    let (exponent, pairs) = match head ^ flip {
        DECIMAL_LOW | DECIMAL_HIGH => (
            i32::from(component.get(1)? ^ flip) - DECIMAL_BIAS,
            component.get(2..)?,
        ),
        head @ DECIMAL_LOW..DECIMAL_HIGH => (i32::from(head - DECIMAL_LOW), &component[1..]),
        _ => return None,
    };
    let pair = |byte: u8| Some((byte ^ flip) >> 1).filter(|pair| *pair < 100);
    let negative = (flip == 0xff) != desc;
    let power = exponent - 2 * pairs.len() as i32;
    if pairs.len() <= 9 {
        let mut coefficient = 0u64;
        for byte in pairs {
            coefficient = coefficient * 100 + u64::from(pair(*byte)?);
        }
        return Decimal::try_from_parts(negative, u128::from(coefficient), power).ok();
    }
    let mut coefficient = trixdb_core::Wide::from(0);
    for byte in pairs {
        coefficient.mul_pow10(2);
        coefficient.add(&trixdb_core::Wide::from(u128::from(pair(*byte)?)));
    }
    Decimal::try_from_parts(negative, coefficient, power).ok()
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
        for (text, bytes) in [
            ("5", &[0x82, 100][..]),
            ("0", &[0x80]),
            ("-5", &[0x7d, !100]),
            ("1234.5", &[0x85, 25, 69, 100]),
            ("0.05", &[0x81, 128, 100]),
            ("1E100", &[0xaa, 230, 20]),
        ] {
            let value = Value::Decimal(text.parse().unwrap());
            assert_eq!(encode_key_component(&value, false), bytes, "{text}");
        }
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

    /// Every component stops at its own end, is a value when read back, and
    /// is no value when cut short.
    #[test]
    fn numeric_components_split_and_decode() {
        let mut ints = vec![0, 1, -1, i64::MAX, i64::MIN];
        for shift in 1..63 {
            let power = 1i64 << shift;
            ints.extend([power, power - 1, power + 1, -power, -power - 1, 1 - power]);
        }
        ints.sort_unstable();
        ints.dedup();
        let mut decimals: Vec<Decimal> = ints.iter().map(|v| Decimal::from(*v)).collect();
        for digits in ["1", "12", "123", "99999999999999999999999999999999999999"] {
            for exp in [-130, -129, -100, -41, -7, -1, 0, 3, 39, 40, 41, 80, 88, 125] {
                for sign in ["", "-"] {
                    decimals.extend(format!("{sign}{digits}E{exp}").parse::<Decimal>());
                }
            }
        }
        decimals.sort();
        decimals.dedup();
        for desc in [false, true] {
            let keys: Vec<_> = ints
                .iter()
                .map(|v| encode_key_component(&Value::Int64(*v), desc))
                .collect();
            assert!(keys.is_sorted_by(|a, b| if desc { a > b } else { a < b }));
            for (value, key) in ints.iter().zip(&keys) {
                assert!(!matches!(key[0], 0x00 | 0x01 | 0xff | 0xfe));
                let followed = [key.as_slice(), &[7, 7]].concat();
                assert_eq!(split_int(&followed, desc), Some((*value, &[7u8, 7][..])));
                for len in 0..key.len() {
                    assert_eq!(split_int(&key[..len], desc), None);
                }
            }
            let keys: Vec<_> = decimals
                .iter()
                .map(|v| encode_key_component(&Value::Decimal(*v), desc))
                .collect();
            assert!(keys.is_sorted_by(|a, b| if desc { a > b } else { a < b }));
            for (value, key) in decimals.iter().zip(&keys) {
                assert!(!matches!(key[0], 0x00 | 0x01 | 0xff | 0xfe));
                let followed = [key.as_slice(), &[7, 8]].concat();
                assert_eq!(
                    split_decimal(&followed, desc),
                    Some((key.as_slice(), &[7u8, 8][..])),
                    "{value}"
                );
                assert_eq!(decode_decimal(key, desc), Some(*value));
                for len in 0..key.len() {
                    assert_eq!(split_decimal(&key[..len], desc), None, "{value}");
                }
            }
        }
    }

    #[test]
    fn object_keys_follow_id_order_and_name_their_owner() {
        let ids = [0, 1, 255, 256, 65_535, 65_536, 1 << 24, u32::MAX];
        let mut previous = Vec::new();
        for table in ids {
            let (start, end) = table_range(table);
            let row = row_key(table, &[Value::Int64(9)]);
            assert_eq!(row, IntRowKey::new(table, 9).as_bytes());
            assert_eq!(key_owner(&row), Some((table, None)));
            assert!(previous <= start && start < row && row < end);
            assert!(end.as_slice() <= &[META_TABLE_CATALOG][..]);
            for index in ids {
                let entry = index_key(table, index, &[Value::Int64(3)], &[], &[Value::Int64(9)]);
                assert_eq!(key_owner(&entry), Some((table, Some(index))));
                assert!(row < entry && entry < end);
            }
            previous = end;
        }
        assert_eq!(key_owner(&meta_partition_key(1, 0)), None);
    }
}
