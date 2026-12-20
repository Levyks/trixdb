//! Row value serialization, index key encoding, and projected decoding.

use trixdb_catalog::{ColumnDef, TableDef};
use trixdb_core::{DbError, Value};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_storage::key_codec;

fn column_key(column: &ColumnDef, value: &Value) -> Result<Value, DbError> {
    column.domain.canonical_key(value)
}

/// A NULL in a primary-key column: the NOT NULL condition, named by column.
fn pk_null(table: &TableDef, slot: usize) -> DbError {
    let column = &table.columns[slot];
    DbError::NotNullViolation(trixdb_core::NotNullColumn {
        description: format!("{}.{}", table.qualified_name(), column.name),
        column: Some(column.display_spelling().to_string()),
    })
}

/// Scratch-filling variant of [`decode_scanned_row`] used by the push-scan
/// walker: identical decode, instrumentation and poison behavior, but the
/// row memory is the caller's reused buffer (P3.2).
pub fn decode_scanned_row_into(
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
        if trixdb_core::stage::ENABLED {
            let decoded = needed.iter().filter(|needed| **needed).count() as u64;
            trixdb_core::stage::count(trixdb_core::stage::Counter::DecodedColumns, decoded);
        }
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
        key_codec::decode_row_into(bytes, out)?;
        trixdb_core::stage::count(
            trixdb_core::stage::Counter::DecodedColumns,
            out.len() as u64,
        );
        Ok(())
    }
}

/// Payload placed in omitted slots when `poison_decode` instrumentation is
/// active. Real user data cannot contain embedded NUL-and-0xFF frames in
/// normal test fixtures, so any appearance of this value in comparisons or
/// output proves an omitted-slot read.
#[cfg(feature = "test-support")]
pub const OMITTED_SLOT_POISON: &[u8] = b"TRIXDB_OMITTED_SLOT_POISON";

pub fn decode_scanned_row(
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
    // Keys are schema-directed canonical forms: a NUMBER column physically
    // mixing Int64 fast-path and Decimal row payloads must still produce one
    // key per numeric value, or probes, guards and ordering could each cover
    // only one representation. Payloads keep their representation; keys
    // canonicalize.
    let mut pk_buf = Vec::new();
    let pk_single: [Value; 1];
    let pk_values: &[Value] = if let [pk_idx] = table.primary_key.as_slice() {
        let v = &row[*pk_idx];
        if v.is_null() {
            return Err(pk_null(table, *pk_idx));
        }
        pk_single = [column_key(&table.columns[*pk_idx], v)?];
        &pk_single
    } else {
        pk_buf.reserve(table.primary_key.len());
        for &col_idx in &table.primary_key {
            let v = &row[col_idx];
            if v.is_null() {
                return Err(pk_null(table, col_idx));
            }
            pk_buf.push(column_key(&table.columns[col_idx], v)?);
        }
        &pk_buf
    };
    let row_key = key_codec::row_key(table.id, pk_values);
    let mut indexes = Vec::with_capacity(table.indexes.len());
    let mut idx_values = Vec::new();
    let mut desc = Vec::new();
    for index in table.physical_indexes() {
        indexes.push((
            encode_index_key(table, index, row, pk_values, &mut idx_values, &mut desc)?,
            index.unique,
        ));
    }
    Ok((row_key, indexes))
}

fn encode_index_key(
    table: &TableDef,
    index: &trixdb_catalog::IndexDef,
    row: &[Value],
    pk_values: &[Value],
    values: &mut Vec<Value>,
    desc: &mut Vec<bool>,
) -> Result<Vec<u8>, DbError> {
    if let [col] = index.columns.as_slice() {
        let canon = column_key(&table.columns[col.column_idx], &row[col.column_idx])?;
        return Ok(key_codec::index_key(
            table.id,
            index.id,
            std::slice::from_ref(&canon),
            std::slice::from_ref(&col.desc),
            pk_values,
        ));
    }
    values.clear();
    desc.clear();
    for column in &index.columns {
        values.push(column_key(
            &table.columns[column.column_idx],
            &row[column.column_idx],
        )?);
        desc.push(column.desc);
    }
    Ok(key_codec::index_key(
        table.id, index.id, values, desc, pk_values,
    ))
}

/// Encode one secondary entry using the same canonical keys as insertion.
pub fn index_key_for_row(
    table: &TableDef,
    index: &trixdb_catalog::IndexDef,
    row: &[Value],
) -> Result<Vec<u8>, DbError> {
    let pk = table.canonical_pk(&table.pk_values(row))?;
    encode_index_key(table, index, row, &pk, &mut Vec::new(), &mut Vec::new())
}

/// Reusable scratch buffers for batch row & key encoding.
#[derive(Default)]
pub struct WriteScratch {
    pub pk_buf: Vec<Value>,
    pub idx_vals: Vec<Value>,
    pub idx_desc: Vec<bool>,
    pub key_buf: Vec<u8>,
    pub row_bytes: Vec<u8>,
}

/// Populate `pk_buf` (or a single canonical slice), build `row_key` in
/// `scratch.key_buf` without allocating intermediates.
pub fn encode_row_key_scratch(
    table: &TableDef,
    row: &[Value],
    scratch: &mut WriteScratch,
) -> Result<(), DbError> {
    scratch.pk_buf.clear();
    if let [pk_idx] = table.primary_key.as_slice() {
        let v = &row[*pk_idx];
        if v.is_null() {
            return Err(pk_null(table, *pk_idx));
        }
        let canon = column_key(&table.columns[*pk_idx], v)?;
        if let Value::Int64(id) = canon {
            scratch.pk_buf.push(Value::Int64(id));
            scratch.key_buf.clear();
            scratch
                .key_buf
                .extend_from_slice(&key_codec::row_key_i64_buf(table.id, id));
            return Ok(());
        }
        scratch.pk_buf.push(canon);
    } else {
        scratch.pk_buf.reserve(table.primary_key.len());
        for &col_idx in &table.primary_key {
            let v = &row[col_idx];
            if v.is_null() {
                return Err(pk_null(table, col_idx));
            }
            scratch.pk_buf.push(column_key(&table.columns[col_idx], v)?);
        }
    }
    key_codec::row_key_into(table.id, &scratch.pk_buf, &mut scratch.key_buf);
    Ok(())
}

/// Encode a primary-key tuple (one value per primary-key column, in key
/// order) with the same canonicalization as a full-row write.
pub fn row_key_for_pk_values(table: &TableDef, pk_values: &[Value]) -> Result<Vec<u8>, DbError> {
    Ok(encode_pk_key(table, pk_values)?.into_vec())
}

/// Keep the common single signed key on the stack until the storage lookup.
/// Other key domains and composite keys retain the ordinary ordered encoding.
pub enum EncodedPkKey {
    Signed([u8; 14]),
    Other(Vec<u8>),
}

impl EncodedPkKey {
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Signed(bytes) => bytes,
            Self::Other(bytes) => bytes,
        }
    }

    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Signed(bytes) => bytes.to_vec(),
            Self::Other(bytes) => bytes,
        }
    }
}

pub fn encode_pk_key(table: &TableDef, pk_values: &[Value]) -> Result<EncodedPkKey, DbError> {
    if pk_values.len() != table.primary_key.len() {
        return Err(DbError::Internal(format!(
            "primary key of {} has {} columns, but {} values were supplied",
            table.qualified_name(),
            table.primary_key.len(),
            pk_values.len()
        )));
    }
    if let [pk_idx] = table.primary_key.as_slice() {
        let value = &pk_values[0];
        if value.is_null() {
            return Err(pk_null(table, *pk_idx));
        }
        let canon = column_key(&table.columns[*pk_idx], value)?;
        return encode_canonical_pk_key(table, std::slice::from_ref(&canon));
    }
    let mut canonical = Vec::with_capacity(pk_values.len());
    for (ordinal, &col_idx) in table.primary_key.iter().enumerate() {
        let value = &pk_values[ordinal];
        if value.is_null() {
            return Err(pk_null(table, col_idx));
        }
        canonical.push(column_key(&table.columns[col_idx], value)?);
    }
    encode_canonical_pk_key(table, &canonical)
}

/// Encode primary-key components already canonicalized by their column domains.
/// Collation weights are binary and must not be canonicalized a second time.
pub fn encode_canonical_pk_key(table: &TableDef, keys: &[Value]) -> Result<EncodedPkKey, DbError> {
    if keys.len() != table.primary_key.len() {
        return Err(DbError::Internal(format!(
            "primary key of {} has {} columns, but {} values were supplied",
            table.qualified_name(),
            table.primary_key.len(),
            keys.len()
        )));
    }
    for (&column, value) in table.primary_key.iter().zip(keys) {
        if value.is_null() {
            return Err(pk_null(table, column));
        }
    }
    if let [Value::Int64(id)] = keys {
        return Ok(EncodedPkKey::Signed(key_codec::row_key_i64_buf(
            table.id, *id,
        )));
    }
    let mut key = Vec::new();
    key_codec::row_key_into(table.id, keys, &mut key);
    Ok(EncodedPkKey::Other(key))
}

/// Decode only the specified `col_indices` (in the requested order) into `out`,
/// skipping deserialization of unused columns and reusing `out`'s existing
/// buffer capacity across rows.
pub fn decode_projected_into(
    bytes: &[u8],
    col_indices: &[usize],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    trixdb_core::stage::count(
        trixdb_core::stage::Counter::DecodedColumns,
        col_indices.len() as u64,
    );
    let col_count = key_codec::row_column_count(bytes)?;
    for &idx in col_indices {
        if idx >= col_count {
            return Err(DbError::Internal(format!(
                "projected column index {idx} out of bounds for {col_count}-column row"
            )));
        }
    }
    if col_indices.is_empty() {
        out.clear();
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

    key_codec::decode_row_projected_into(bytes, mask, out)?;
    let vals = out;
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

        let mut buf: Vec<Value> = Vec::with_capacity(4);
        decode_projected_into(&b1, &[0, 3], &mut buf).unwrap();
        assert_eq!(buf, [Value::Int64(10), Value::Varchar("keep-me".into())]);
        let cap_after_first = buf.capacity();
        assert!(cap_after_first >= 4);

        decode_projected_into(&b2, &[3, 0], &mut buf).unwrap();
        assert_eq!(buf, [Value::Varchar("keep-2".into()), Value::Int64(20)]);
        assert_eq!(buf.capacity(), cap_after_first);
    }
}
