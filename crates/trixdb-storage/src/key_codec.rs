//! Order-preserving binary key encoding.
//!
//! Keys in this module are never serialized with serde/postcard. Byte order is
//! SQL sort order for the column type, which lets range predicates and ORDER
//! BY map directly onto ordered KV scans.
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
use trixdb_core::{DbError, Decimal, Value};

pub const KIND_ROW: u8 = 0x01;
pub const KIND_INDEX: u8 = 0x02;

/// Identify the SQL object owning a physical row or secondary-index key.
/// Catalog, guard and storage-private keys have no SQL row owner.
pub fn key_owner(key: &[u8]) -> Option<(u32, Option<u32>)> {
    let table = u32::from_be_bytes(key.get(..4)?.try_into().ok()?);
    match *key.get(4)? {
        KIND_ROW => Some((table, None)),
        KIND_INDEX => Some((
            table,
            Some(u32::from_be_bytes(key.get(5..9)?.try_into().ok()?)),
        )),
        _ => None,
    }
}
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
        Value::Uuid(id) => {
            out.push(KEY_TAG_NON_NULL);
            out.extend_from_slice(id);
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
    trixdb_core::Domain::from_data_type(ty)?.canonical_key(value)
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
    if coefficient.is_zero() {
        out.push(0x80);
        return;
    }
    let start = out.len();
    let mut digits = [0u8; 40];
    let mut len = 0usize;
    // Extract right to left, in the narrowest division that holds the rest.
    while coefficient
        .native()
        .is_none_or(|rest| rest > u128::from(u64::MAX))
    {
        digits[39 - len] = coefficient.div_rem_small(10) as u8;
        len += 1;
    }
    let mut low = coefficient.native().unwrap_or_default() as u64;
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
}
