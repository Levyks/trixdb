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
    let mut out = Vec::with_capacity(5);
    out.extend_from_slice(&table_id.to_be_bytes());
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
    let mut out = Vec::with_capacity(9);
    out.extend_from_slice(&table_id.to_be_bytes());
    out.push(KIND_UNIQUE_INDEX_GUARD);
    out.extend_from_slice(&index_id.to_be_bytes());
    out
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
    let mut start = Vec::with_capacity(5);
    start.extend_from_slice(&table_id.to_be_bytes());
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

/// Return the encoded ascending primary-key suffix in an index key.
pub fn index_key_pk_suffix(
    key: &[u8],
    table_id: u32,
    index_id: u32,
    index_columns: &[(DataType, bool)],
) -> Result<Vec<u8>, DbError> {
    let prefix = key_codec::index_prefix(table_id, index_id);
    if !key.starts_with(&prefix) {
        return Err(DbError::Storage(
            "index key does not match index prefix".into(),
        ));
    }
    let mut pos = prefix.len();
    for (data_type, desc) in index_columns {
        pos = skip_key_component(key, pos, data_type, *desc)?;
    }
    if pos > key.len() {
        return Err(DbError::Storage("truncated index key".into()));
    }
    Ok(key[pos..].to_vec())
}

/// Construct the row key for an encoded ascending PK suffix copied from an
/// index key.
pub fn row_key_for_pk_suffix(table_id: u32, suffix: &[u8]) -> Vec<u8> {
    let mut out = key_codec::row_prefix(table_id);
    out.extend_from_slice(suffix);
    out
}

fn skip_key_component(
    key: &[u8],
    mut pos: usize,
    data_type: &DataType,
    desc: bool,
) -> Result<usize, DbError> {
    let Some(&tag) = key.get(pos) else {
        return Err(DbError::Storage("truncated key component tag".into()));
    };
    pos += 1;
    let null_tag = if desc { 0xff } else { 0x00 };
    let value_tag = if desc { 0xfe } else { 0x01 };
    if tag == null_tag {
        return Ok(pos);
    }
    if tag != value_tag {
        return Err(DbError::Storage(format!(
            "invalid key component tag 0x{tag:02x}"
        )));
    }

    match data_type {
        DataType::Bool => take_fixed(key, pos, 1),
        DataType::Int64 | DataType::Timestamp | DataType::Float64 => take_fixed(key, pos, 8),
        DataType::Decimal { .. } => {
            let Some(&first) = key.get(pos) else {
                return Err(DbError::Storage("truncated decimal key".into()));
            };
            // Decimal zero is the one-byte sentinel `0x80` ascending (`0x7f`
            // descending). Every non-zero value has sign + i16 exponent + 15
            // base-100 digits + terminator = 19 bytes.
            let zero = if desc { 0x7f } else { 0x80 };
            let len = if first == zero { 1 } else { 19 };
            take_fixed(key, pos, len)
        }
        DataType::Varchar { .. } | DataType::Bytes => skip_terminated(key, pos, desc),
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
