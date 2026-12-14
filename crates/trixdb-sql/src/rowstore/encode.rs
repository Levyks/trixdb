//! Row value serialization, index key encoding, and projected decoding.


use trixdb_core::{DbError, Value};
use trixdb_storage::key_codec;

use crate::catalog::TableDef;
use crate::controls::PlanInstrumentation;

/// Scratch-filling variant of [`decode_scanned_row`] used by the push-scan
/// walker: identical decode, instrumentation and poison behavior, but the
/// row memory is the caller's reused buffer (P3.2).
pub(super) fn decode_scanned_row_into(
    bytes: &[u8],
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    if let Some(needed) = needed_columns {
        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.projected_row_decodes, 1);
        }
        if !needed.iter().any(|needed| *needed) {
            out.clear();
            return Ok(());
        }
        key_codec::decode_row_projected_into(bytes, needed, out)?;
        #[cfg(feature = "test-support")]
        if instr.is_some_and(|instr| instr.controls.poison_decode) {
            for (value, needed) in out.iter_mut().zip(needed.iter().copied()) {
                if !needed {
                    *value = Value::Bytes(OMITTED_SLOT_POISON.to_vec());
                }
            }
        }
        Ok(())
    } else {
        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.full_row_decodes, 1);
        }
        key_codec::decode_row_into(bytes, out)
    }
}

/// Payload placed in omitted slots when `poison_decode` instrumentation is
/// active. Real user data cannot contain embedded NUL-and-0xFF frames in
/// normal test fixtures, so any appearance of this value in comparisons or
/// output proves an omitted-slot read.
#[cfg(feature = "test-support")]
pub(crate) const OMITTED_SLOT_POISON: &[u8] = b"TRIXDB_OMITTED_SLOT_POISON";

pub(super) fn decode_scanned_row(
    bytes: &[u8],
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
) -> Result<Vec<Value>, DbError> {
    if let Some(needed) = needed_columns {
        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.projected_row_decodes, 1);
        }
        if !needed.iter().any(|needed| *needed) {
            // No consumer reads any column of this row (COUNT(*) shape):
            // the bytes never decode and the row carries no values at all.
            // Byte accounting is unaffected — the payload never entered
            // memory, so there is nothing to account.
            return Ok(Vec::new());
        }
        #[allow(unused_mut)]
        let mut row = key_codec::decode_row_projected(bytes, needed)?;
        #[cfg(feature = "test-support")]
        if instr.is_some_and(|instr| instr.controls.poison_decode) {
            for (value, needed) in row.iter_mut().zip(needed.iter().copied()) {
                if !needed {
                    *value = Value::Bytes(OMITTED_SLOT_POISON.to_vec());
                }
            }
        }
        Ok(row)
    } else {
        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.full_row_decodes, 1);
        }
        key_codec::decode_row(bytes)
    }
}

pub type RowAndIndexKeys = (Vec<u8>, Vec<(Vec<u8>, bool)>);

pub fn row_and_index_keys(table: &TableDef, row: &[Value]) -> Result<RowAndIndexKeys, DbError> {
    let pk_values = table.pk_values(row);
    if pk_values.iter().any(Value::is_null) {
        return Err(DbError::Constraint(
            "primary key columns cannot contain NULL".into(),
        ));
    }
    // Keys are schema-directed canonical forms: a NUMBER column physically
    // mixing Int64 fast-path and Decimal row payloads must still produce one
    // key per numeric value, or probes, guards and ordering could each cover
    // only one representation. Payloads keep their representation; keys
    // canonicalize.
    let pk_values = key_codec::canonical_key_tuple(&table.pk_types(), &pk_values)?;
    let row_key = key_codec::row_key(table.id, &pk_values);
    let mut indexes = Vec::new();
    for index in table.physical_indexes() {
        let index_values = table.index_values(index, row);
        let index_values =
            key_codec::canonical_key_tuple(&table.index_types(index), &index_values)?;
        let desc = index
            .columns
            .iter()
            .map(|column| column.desc)
            .collect::<Vec<_>>();
        indexes.push((
            key_codec::index_key(table.id, index.id, &index_values, &desc, &pk_values),
            index.unique,
        ));
    }
    Ok((row_key, indexes))
}

/// Decode only the specified `col_indices` (in the requested order) into `out`,
/// skipping deserialization of unused columns and reusing `out`'s existing
/// buffer capacity across rows.
pub fn decode_projected_into(
    bytes: &[u8],
    col_indices: &[usize],
    out: &mut crate::executor::RowBuf,
) -> Result<(), DbError> {
    let payload = bytes
        .strip_prefix(&[key_codec::ROW_FORMAT_V1])
        .ok_or_else(|| DbError::Storage("invalid or unsupported encoded row header".into()))?;
    // Decode postcard varint column count (LEB128).
    let mut col_count = 0usize;
    let mut shift = 0u32;
    let mut ok = false;
    for &byte in payload.iter().take(10) {
        col_count |= ((byte & 0x7f) as usize) << shift;
        if (byte & 0x80) == 0 {
            ok = true;
            break;
        }
        shift += 7;
    }
    if !ok || col_count > payload.len() {
        return Err(DbError::Storage("malformed row column count".into()));
    }
    for &idx in col_indices {
        if idx >= col_count {
            return Err(DbError::Internal(format!(
                "projected column index {idx} out of bounds for {col_count}-column row"
            )));
        }
    }
    if col_indices.is_empty() {
        out.values_mut().clear();
        return Ok(());
    }

    let sorted_unique = col_indices.windows(2).all(|w| w[0] < w[1]);
    let mut mask_stack = [false; 64];
    let mut mask_heap: Vec<bool>;
    let mask: &mut [bool] = if col_count <= mask_stack.len() {
        for &idx in col_indices {
            mask_stack[idx] = true;
        }
        &mut mask_stack[..col_count]
    } else {
        mask_heap = vec![false; col_count];
        for &idx in col_indices {
            mask_heap[idx] = true;
        }
        &mut mask_heap
    };

    key_codec::decode_row_projected_into(bytes, mask, out.values_mut())?;
    let vals = out.values_mut();
    if sorted_unique {
        for (dst, &src) in col_indices.iter().enumerate() {
            if dst != src {
                vals.swap(dst, src);
            }
        }
        vals.truncate(col_indices.len());
    } else {
        let mut reordered = Vec::with_capacity(col_indices.len());
        for &src in col_indices {
            reordered.push(vals[src].clone());
        }
        vals.clear();
        vals.extend(reordered);
    }
    Ok(())
}

#[cfg(test)]
mod projected_decode_tests {
    use super::*;
    use crate::executor::RowBuf;

    #[test]
    fn decode_projected_into_skips_unused_and_reuses_capacity() {
        let row1 = vec![
            Value::Int64(10),
            Value::Varchar("ignored-big-string-1".into()),
            Value::Bool(true),
            Value::Varchar("keep-me".into()),
        ];
        let row2 = vec![
            Value::Int64(20),
            Value::Varchar("ignored-big-string-2".into()),
            Value::Bool(false),
            Value::Varchar("keep-2".into()),
        ];
        let b1 = key_codec::encode_row(&row1).unwrap();
        let b2 = key_codec::encode_row(&row2).unwrap();

        let mut buf = RowBuf::with_capacity(4);
        decode_projected_into(&b1, &[0, 3], &mut buf).unwrap();
        assert_eq!(buf.values(), &[Value::Int64(10), Value::Varchar("keep-me".into())]);
        let cap_after_first = buf.values_mut().capacity();
        assert!(cap_after_first >= 4);

        decode_projected_into(&b2, &[3, 0], &mut buf).unwrap();
        assert_eq!(buf.values(), &[Value::Varchar("keep-2".into()), Value::Int64(20)]);
        assert_eq!(buf.values_mut().capacity(), cap_after_first);
    }
}

