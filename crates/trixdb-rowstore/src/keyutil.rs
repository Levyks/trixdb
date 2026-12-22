//! SQL-layer helpers around `trixdb_storage::key_codec`.
//!
//! The storage codec intentionally exposes encoding only. Index scans need to
//! locate the encoded primary-key suffix after a known list of index columns;
//! this module skips those self-delimiting encoded components without
//! interpreting their values.

use trixdb_core::{DataType, DbError, Value};
use trixdb_storage::key_codec;

/// Row/index key kinds `0x01` and `0x02` are owned by the storage codec. The
/// SQL layer uses kind `0x03`, still namespaced by table id, for cross-partition
/// primary-key uniqueness guards stored in metadata partition zero.
const KIND_PRIMARY_KEY_GUARD: u8 = 0x03;

/// Row/index guard kind `0x04` records values of unique secondary indexes in
/// metadata partition zero. Like the primary-key guard, it gives equal logical
/// values one shared OCC write key even when row/index entries are in separate
/// partitions. It also lets CREATE INDEX backfill conflict with concurrent
/// inserts that a stale snapshot scan would miss.
const KIND_UNIQUE_INDEX_GUARD: u8 = 0x04;

/// The lowest kind byte of a uniqueness guard key, after the table id.
pub const FIRST_GUARD_KIND: u8 = KIND_PRIMARY_KEY_GUARD;

/// Whether a partition-zero key with this kind byte is a uniqueness guard.
pub fn is_guard_kind(kind: u8) -> bool {
    matches!(kind, KIND_PRIMARY_KEY_GUARD | KIND_UNIQUE_INDEX_GUARD)
}

/// Deterministic partition-zero guard key for a user-defined primary key on a
/// partitioned table. Row keys live in separate partition files, so equal keys
/// in different partitions would not by themselves participate in the same OCC
/// conflict slot. This guard makes equal primary keys conflict globally while
/// distinct keys remain conflict-free.
pub fn partitioned_primary_key_guard_key(table_id: u32, pk_values: &[Value]) -> Vec<u8> {
    let mut out = primary_key_guard_prefix(table_id);
    out.extend_from_slice(&key_codec::encode_composite_key(pk_values, &[]));
    out
}

pub fn primary_key_guard_prefix(table_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    key_codec::push_table_prefix(table_id, &mut out);
    out.push(KIND_PRIMARY_KEY_GUARD);
    out
}

/// Deterministic partition-zero guard key for one non-null unique secondary
/// index value. Indexed values are encoded ascending irrespective of index
/// ordering because the guard represents logical equality, not sort order.
pub fn unique_index_guard_key(table_id: u32, index_id: u32, index_values: &[Value]) -> Vec<u8> {
    let mut out = unique_index_guard_prefix(table_id, index_id);
    out.extend_from_slice(&key_codec::encode_composite_key(index_values, &[]));
    out
}

pub fn unique_index_guard_prefix(table_id: u32, index_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(11);
    key_codec::push_table_prefix(table_id, &mut out);
    out.push(KIND_UNIQUE_INDEX_GUARD);
    key_codec::push_index_id(index_id, &mut out);
    out
}

/// Owner payload of a uniqueness guard (K3.3). Guards are no longer empty
/// markers: each carries the identity of the row that owns the constraint
/// slot, so validation can distinguish a live conflicting row from retired
/// owner debt (reclaimable) or corruption (fail closed) with point reads.
///
/// Layout: `[version u8 = 1][partition u64 BE][generation u64 BE][canonical
/// encoded PK suffix]`. The generation is the table-incarnation generation
/// reserved by the K1 format — always zero until incarnations land with the
/// C3-coupled slice; the field exists so the encoding never changes again.
pub const GUARD_OWNER_VERSION: u8 = 1;
const GUARD_OWNER_HEADER_LEN: usize = 1 + 8 + 8;

pub fn encode_guard_owner(partition: u64, generation: u64, canonical_pk_key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(GUARD_OWNER_HEADER_LEN + canonical_pk_key.len());
    out.push(GUARD_OWNER_VERSION);
    out.extend_from_slice(&partition.to_be_bytes());
    out.extend_from_slice(&generation.to_be_bytes());
    out.extend_from_slice(canonical_pk_key);
    out
}

/// Decode a guard owner with checked bounds. Malformed owners are corruption:
/// callers must fail closed rather than treat the guard as absent or foreign.
pub fn decode_guard_owner(bytes: &[u8]) -> Result<(u64, u64, &[u8]), DbError> {
    if bytes.len() <= GUARD_OWNER_HEADER_LEN {
        return Err(DbError::Storage(format!(
            "malformed guard owner: {} bytes, need more than {GUARD_OWNER_HEADER_LEN}",
            bytes.len()
        )));
    }
    if bytes[0] != GUARD_OWNER_VERSION {
        return Err(DbError::Storage(format!(
            "unsupported guard owner version {}",
            bytes[0]
        )));
    }
    let mut partition_bytes = [0u8; 8];
    partition_bytes.copy_from_slice(&bytes[1..9]);
    let mut generation_bytes = [0u8; 8];
    generation_bytes.copy_from_slice(&bytes[9..17]);
    Ok((
        u64::from_be_bytes(partition_bytes),
        u64::from_be_bytes(generation_bytes),
        &bytes[GUARD_OWNER_HEADER_LEN..],
    ))
}

/// Half-open range containing every unique-index guard of one index.
pub fn unique_index_guard_range(table_id: u32, index_id: u32) -> (Vec<u8>, Vec<u8>) {
    let start = unique_index_guard_prefix(table_id, index_id);
    let end = key_codec::prefix_successor(&start).unwrap_or_else(|| {
        let mut end = start.clone();
        end.push(0xff);
        end
    });
    (start, end)
}

/// Half-open range containing unique-index guards for every index of a table.
pub fn all_unique_index_guard_range(table_id: u32) -> (Vec<u8>, Vec<u8>) {
    let mut start = Vec::with_capacity(6);
    key_codec::push_table_prefix(table_id, &mut start);
    start.push(KIND_UNIQUE_INDEX_GUARD);
    let end = key_codec::prefix_successor(&start).unwrap_or_else(|| {
        let mut end = start.clone();
        end.push(0xff);
        end
    });
    (start, end)
}

/// Half-open range containing every primary-key guard owned by `table_id`.
pub fn primary_key_guard_range(table_id: u32) -> (Vec<u8>, Vec<u8>) {
    let start = primary_key_guard_prefix(table_id);
    let end = key_codec::prefix_successor(&start).unwrap_or_else(|| {
        let mut end = start.clone();
        end.push(0xff);
        end
    });
    (start, end)
}

/// Return the encoded ascending primary-key suffix slice in an index key without allocating.
pub fn index_key_pk_suffix_slice<'a>(
    key: &'a [u8],
    table_id: u32,
    index_id: u32,
    index_columns: &[(DataType, bool)],
) -> Result<&'a [u8], DbError> {
    if key_codec::key_owner(key) != Some((table_id, Some(index_id))) {
        return Err(DbError::Storage(
            "index key does not match index prefix".into(),
        ));
    }
    let mut pos = key_codec::index_prefix_len(table_id, index_id);
    for (data_type, desc) in index_columns {
        pos = skip_key_component(key, pos, data_type, *desc)?;
    }
    if pos > key.len() {
        return Err(DbError::Storage("truncated index key".into()));
    }
    Ok(&key[pos..])
}

/// Construct the row key for an encoded ascending PK suffix copied from an
/// index key.
pub fn row_key_for_pk_suffix(table_id: u32, suffix: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + suffix.len());
    key_codec::row_prefix_into(table_id, &mut out);
    out.extend_from_slice(suffix);
    out
}

/// How the key codec lays out a column's non-null components.
enum KeyForm {
    Int,
    Decimal,
    /// A tag byte and a fixed-width or terminated payload.
    Tagged,
}

fn key_form(data_type: &DataType) -> KeyForm {
    match data_type {
        DataType::Int64
        | DataType::Year
        | DataType::Timestamp { .. }
        | DataType::TimestampTz { .. }
        | DataType::TimestampLtz { .. }
        | DataType::Date
        | DataType::DateOnly
        | DataType::Time { .. }
        | DataType::IntervalYm { .. }
        | DataType::IntervalDs { .. } => KeyForm::Int,
        DataType::Decimal { .. }
        | DataType::BinaryDecimal { .. }
        | DataType::Unsigned { .. }
        | DataType::Bit { .. }
        | DataType::Enum { .. }
        | DataType::Set { .. } => KeyForm::Decimal,
        DataType::Bool
        | DataType::Uuid
        | DataType::Float32
        | DataType::Float64
        | DataType::Varchar { .. }
        | DataType::Text(_)
        | DataType::RowId { .. }
        | DataType::Bytes
        | DataType::Blob
        | DataType::Raw { .. }
        | DataType::LongRaw
        | DataType::Json
        | DataType::Collated { .. }
        | DataType::Geometry { .. } => KeyForm::Tagged,
    }
}

pub fn skip_key_component(
    key: &[u8],
    mut pos: usize,
    data_type: &DataType,
    desc: bool,
) -> Result<usize, DbError> {
    let Some(&tag) = key.get(pos) else {
        return Err(DbError::Storage("truncated key component tag".into()));
    };
    let null_tag = if desc { 0xff } else { 0x00 };
    if tag == null_tag {
        return Ok(pos + 1);
    }
    let end_before = |rest: Option<&[u8]>| {
        rest.map(|rest| key.len() - rest.len())
            .ok_or_else(|| DbError::Storage("malformed numeric key component".into()))
    };
    match key_form(data_type) {
        KeyForm::Int => {
            return end_before(key_codec::split_int(&key[pos..], desc).map(|(_, rest)| rest));
        }
        KeyForm::Decimal => {
            return end_before(key_codec::split_decimal(&key[pos..], desc).map(|(_, rest)| rest));
        }
        KeyForm::Tagged => {}
    }
    let value_tag = if desc { 0xfe } else { 0x01 };
    if tag != value_tag {
        return Err(DbError::Storage(format!(
            "invalid key component tag 0x{tag:02x}"
        )));
    }
    pos += 1;
    match data_type {
        DataType::Uuid => take_fixed(key, pos, 16),
        DataType::Bool => take_fixed(key, pos, 1),
        DataType::Float32 | DataType::Float64 => take_fixed(key, pos, 8),
        DataType::Varchar { .. }
        | DataType::Text(_)
        | DataType::RowId { .. }
        | DataType::Bytes
        | DataType::Blob
        | DataType::Raw { .. }
        | DataType::LongRaw
        | DataType::Json
        | DataType::Collated { .. }
        | DataType::Geometry { .. } => skip_terminated(key, pos, desc),
        _ => Err(DbError::Internal(format!(
            "{data_type:?} keys carry no tag"
        ))),
    }
}

fn take_fixed(key: &[u8], pos: usize, len: usize) -> Result<usize, DbError> {
    if pos + len > key.len() {
        return Err(DbError::Storage(
            "truncated fixed-width key component".into(),
        ));
    }
    Ok(pos + len)
}

fn skip_terminated(key: &[u8], mut pos: usize, desc: bool) -> Result<usize, DbError> {
    loop {
        let Some(&byte) = key.get(pos) else {
            return Err(DbError::Storage(
                "unterminated variable-width key component".into(),
            ));
        };
        pos += 1;
        if desc {
            // Inverted encoding: terminator 00 00 becomes ff ff, while the
            // embedded-NUL escape 00 ff becomes ff 00.
            if byte == 0xff {
                let Some(&next) = key.get(pos) else {
                    return Err(DbError::Storage("unterminated inverted key escape".into()));
                };
                pos += 1;
                if next == 0xff {
                    return Ok(pos);
                }
                if next != 0x00 {
                    return Err(DbError::Storage("invalid inverted key escape".into()));
                }
            }
        } else if byte == 0x00 {
            let Some(&next) = key.get(pos) else {
                return Err(DbError::Storage("unterminated key escape".into()));
            };
            pos += 1;
            if next == 0x00 {
                return Ok(pos);
            }
            if next != 0xff {
                return Err(DbError::Storage("invalid key escape".into()));
            }
        }
    }
}

/// Decode one exact-representation key component starting at `pos`, returning
/// the value and the position immediately after it. Decimal and float keys are
/// deliberately not decoded here: their order-preserving representations
/// canonicalize scale/sign details that are visible in the SQL value model, so
/// covering-index reconstruction is restricted to exact types.
pub fn decode_exact_key_component(
    key: &[u8],
    pos: usize,
    data_type: &DataType,
    desc: bool,
) -> Result<(Value, usize), DbError> {
    if !matches!(key_form(data_type), KeyForm::Tagged) {
        return decode_canonical_key_component(key, pos, data_type, desc);
    }
    let end = skip_key_component(key, pos, data_type, desc)?;
    let mut component = std::borrow::Cow::Borrowed(&key[pos..end]);
    if desc {
        for byte in component.to_mut() {
            *byte = !*byte;
        }
    }
    let Some((&tag, payload)) = component.split_first() else {
        return Err(DbError::Storage("empty key component".into()));
    };
    if tag == key_codec::KEY_TAG_NULL {
        return Ok((Value::Null, end));
    }
    if tag != key_codec::KEY_TAG_NON_NULL {
        return Err(DbError::Storage(format!(
            "invalid key component tag 0x{tag:02x}"
        )));
    }
    let value = match data_type {
        DataType::Bool => {
            if payload.len() != 1 || payload[0] > 1 {
                return Err(DbError::Storage("invalid boolean key payload".into()));
            }
            Value::Bool(payload[0] != 0)
        }
        DataType::Uuid => Value::Uuid(
            payload
                .try_into()
                .map_err(|_| DbError::Storage("invalid UUID key".into()))?,
        ),
        DataType::Varchar { .. } | DataType::Text(_) | DataType::RowId { .. } => Value::Varchar(
            String::from_utf8(decode_terminated_key_bytes(payload)?)
                .map_err(|_| DbError::Storage("varchar key payload is not valid UTF-8".into()))?,
        ),
        DataType::Bytes | DataType::Blob | DataType::Raw { .. } | DataType::LongRaw => {
            Value::Bytes(decode_terminated_key_bytes(payload)?)
        }
        // Collated text is keyed by what it compares as.
        _ => {
            return Err(DbError::Internal(
                "lossy key representation cannot reconstruct exact SQL value".into(),
            ));
        }
    };
    Ok((value, end))
}

/// Decode one key component in canonical comparison form (J1). Unlike
/// [`decode_exact_key_component`] this supports every type: decimal keys
/// decode to the normalized numeric value the encoder canonicalized — the
/// numeric value is exact but scale is the normalized scale, so the result
/// is sound for comparisons and domain coercion, never for representation-
/// sensitive output. Float keys invert the order encoding bitwise, which is
/// exact except that the encoder collapses -0.0 to +0.0. Covering scans use
/// this only for columns the planner proved are never consumed in
/// representation-sensitive positions.
pub fn decode_canonical_key_component(
    key: &[u8],
    pos: usize,
    data_type: &DataType,
    desc: bool,
) -> Result<(Value, usize), DbError> {
    let null = if desc { 0xff } else { key_codec::KEY_TAG_NULL };
    if key.get(pos) == Some(&null) {
        return Ok((Value::Null, pos + 1));
    }
    let malformed = || DbError::Storage("malformed numeric key component".into());
    let form = key_form(data_type);
    match (form, data_type) {
        (KeyForm::Int, _) => {
            let (value, rest) = key
                .get(pos..)
                .and_then(|key| key_codec::split_int(key, desc))
                .ok_or_else(malformed)?;
            let end = key.len() - rest.len();
            let value = match data_type {
                DataType::Int64 | DataType::Year => Value::Int64(value),
                DataType::Time { .. } => Value::Time(value),
                DataType::IntervalDs { .. } => Value::IntervalDs(value),
                DataType::IntervalYm { .. } => Value::IntervalYm(
                    i32::try_from(value)
                        .map_err(|_| DbError::Storage("invalid month interval key".into()))?,
                ),
                DataType::TimestampTz { .. } => Value::TimestampTz {
                    utc_micros: value,
                    offset_minutes: 0,
                },
                _ => Value::Timestamp(value),
            };
            Ok((value, end))
        }
        // A member's key is its position, not its text.
        (KeyForm::Decimal, DataType::Enum { .. } | DataType::Set { .. }) => Err(DbError::Internal(
            "lossy key representation cannot reconstruct exact SQL value".into(),
        )),
        (KeyForm::Decimal, _) => {
            let (component, rest) = key
                .get(pos..)
                .and_then(|key| key_codec::split_decimal(key, desc))
                .ok_or_else(malformed)?;
            let value = key_codec::decode_decimal(component, desc).ok_or_else(malformed)?;
            Ok((
                trixdb_core::numeric::number_value(value),
                key.len() - rest.len(),
            ))
        }
        (KeyForm::Tagged, DataType::Float32 | DataType::Float64) => {
            let end = skip_key_component(key, pos, data_type, desc)?;
            let bytes: [u8; 8] = key[pos + 1..end]
                .try_into()
                .map_err(|_| DbError::Storage("invalid float key payload width".into()))?;
            let encoded = u64::from_be_bytes(bytes) ^ if desc { u64::MAX } else { 0 };
            // Positive values have the sign bit flipped on, negative values
            // are inverted whole.
            let bits = if (encoded >> 63) == 1 {
                encoded ^ (1u64 << 63)
            } else {
                !encoded
            };
            Ok((Value::Float64(f64::from_bits(bits)), end))
        }
        (KeyForm::Tagged, _) => decode_exact_key_component(key, pos, data_type, desc),
    }
}

fn decode_terminated_key_bytes(bytes: &[u8]) -> Result<Vec<u8>, DbError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let byte = bytes[pos];
        pos += 1;
        if byte != 0 {
            out.push(byte);
            continue;
        }
        let Some(&escape) = bytes.get(pos) else {
            return Err(DbError::Storage("unterminated key byte escape".into()));
        };
        pos += 1;
        match escape {
            0x00 => {
                if pos != bytes.len() {
                    return Err(DbError::Storage(
                        "key byte terminator is not at the component end".into(),
                    ));
                }
                return Ok(out);
            }
            0xff => out.push(0),
            _ => return Err(DbError::Storage("invalid key byte escape".into())),
        }
    }
    Err(DbError::Storage("unterminated key byte payload".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::Decimal;

    fn roundtrip(value: Value, data_type: DataType, desc: bool) {
        let encoded = key_codec::encode_key_component(&value, desc);
        let (decoded, end) =
            decode_exact_key_component(&encoded, 0, &data_type, desc).expect("decode");
        assert_eq!(end, encoded.len());
        assert_eq!(decoded, value);
    }

    /// Truncated canonical decimal keys must error at every prefix length —
    /// covering-index decode reads storage bytes directly and must never
    /// panic or silently misread corruption.
    #[test]
    fn truncated_decimal_keys_error_at_every_prefix() {
        use trixdb_core::Value;
        let ty = DataType::Decimal {
            precision: None,
            scale: None,
        };
        let encoded = key_codec::encode_key_component(&Value::Decimal(Decimal::from(5)), false);
        assert!(encoded.len() > 1);
        for len in 0..encoded.len() {
            assert!(
                decode_exact_key_component(&encoded[..len], 0, &ty, false).is_err(),
                "truncated decimal key of len {len} must error"
            );
        }
        // NUMBER keeps no trailing zeros, so a complete key is the value.
        let (value, _) = decode_exact_key_component(&encoded, 0, &ty, false).unwrap();
        assert_eq!(value, Value::Int64(5));
    }

    #[test]
    fn exact_key_components_roundtrip_in_both_directions() {
        for desc in [false, true] {
            roundtrip(Value::Int64(0), DataType::Int64, desc);
            roundtrip(Value::Int64(i64::MIN), DataType::Int64, desc);
            roundtrip(Value::Int64(i64::MAX), DataType::Int64, desc);
            roundtrip(Value::Int64(-42), DataType::Int64, desc);
            roundtrip(
                Value::Timestamp(1_700_000_000_000_000),
                DataType::timestamp(),
                desc,
            );
            roundtrip(Value::Bool(true), DataType::Bool, desc);
            roundtrip(Value::Bool(false), DataType::Bool, desc);
            roundtrip(
                Value::Varchar("héllo".into()),
                DataType::Varchar { max_len: None },
                desc,
            );
            roundtrip(
                Value::Varchar("with\u{0}nul".into()),
                DataType::Varchar { max_len: None },
                desc,
            );
            roundtrip(Value::Bytes(vec![0, 1, 0, 255, 0]), DataType::Bytes, desc);
            roundtrip(Value::Uuid([0; 16]), DataType::Uuid, desc);
            roundtrip(Value::Null, DataType::Int64, desc);
        }
    }

    #[test]
    fn decoder_rejects_lossy_types_and_truncation() {
        let encoded = key_codec::encode_key_component(&Value::Float64(1.5), false);
        assert!(decode_exact_key_component(&encoded, 0, &DataType::Float64, false).is_err());
        let encoded = key_codec::encode_key_component(&Value::Int64(1), false);
        assert!(
            decode_exact_key_component(&encoded[..encoded.len() - 1], 0, &DataType::Int64, false)
                .is_err()
        );
    }

    #[test]
    fn decimal_canonical_key_roundtrip() {
        use crate::keyutil::decode_canonical_key_component;
        let ty = DataType::Decimal {
            precision: None,
            scale: None,
        };
        for text in [
            "1",
            "1.0",
            "1.00",
            "1.5",
            "100",
            "0.001",
            "-42.75",
            "0",
            "123456789.987654321",
            "-0.0001",
            "9999999999999999999999999999",
        ] {
            let original: Decimal = text.parse().unwrap();
            let value = Value::Decimal(original);
            for desc in [false, true] {
                let key = trixdb_storage::key_codec::encode_key_component(&value, desc);
                let (decoded, end) = decode_canonical_key_component(&key, 0, &ty, desc).unwrap();
                assert_eq!(end, key.len());
                assert_eq!(
                    decoded,
                    trixdb_core::numeric::number_value(original),
                    "numeric mismatch for {text} desc={desc}"
                );
            }
        }
        let fty = DataType::Float64;
        for f in [
            0.0f64,
            1.5,
            -42.75,
            1e300,
            -1e-300,
            f64::MAX,
            f64::MIN_POSITIVE,
        ] {
            let key = trixdb_storage::key_codec::encode_key_component(&Value::Float64(f), false);
            let (decoded, _) = decode_canonical_key_component(&key, 0, &fty, false).unwrap();
            let Value::Float64(d) = decoded else {
                panic!("wrong variant")
            };
            assert_eq!(d, f);
        }
    }
}
