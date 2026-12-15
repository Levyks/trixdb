//! Ordered row and index access, domain validation, and constraint enforcement (G08, G17).

use trixdb_catalog::{TableRecord, UniqueNullPolicy};
use trixdb_core::diagnostic::{Condition, Fault, Phase, Violation};
use trixdb_core::{Row, Value};
use trixdb_ir::{IndexId, TableId};
use trixdb_storage::{Transaction, key_codec};

/// Encode a table row key using the order-preserving codec: `[0x01, table_id, row_id]`.
pub fn encode_row_key(table_id: TableId, row_id: u64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(17);
    buf.push(0x01);
    buf.extend_from_slice(&table_id.to_be_bytes());
    buf.extend_from_slice(&row_id.to_be_bytes());
    buf
}

/// Encode a secondary index key using the order-preserving codec.
pub fn encode_index_key(
    table_id: TableId,
    index_id: IndexId,
    values: &[Value],
    row_id: u64,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    buf.push(0x02);
    buf.extend_from_slice(&table_id.to_be_bytes());
    buf.extend_from_slice(&index_id.to_be_bytes());
    for v in values {
        key_codec::encode_value_into(v, &mut buf);
    }
    buf.extend_from_slice(&row_id.to_be_bytes());
    buf
}

/// Validate all column domains and NOT NULL constraints on `row` against `table`.
pub fn validate_row(table: &TableRecord, row: &Row) -> Result<(), Fault> {
    if row.len() != table.columns.len() {
        return Err(Fault::new(
            Condition::Internal {
                detail: format!(
                    "row arity {} does not match table {} column count {}",
                    row.len(),
                    table.display_name,
                    table.columns.len()
                ),
            },
            Phase::Execute,
        ));
    }
    for (col, val) in table.columns.iter().zip(row.iter()) {
        if matches!(val, Value::Null) && !col.nullable {
            return Err(Fault::new(
                Condition::Constraint {
                    kind: Violation::NotNull,
                    object: table.id,
                    object_name: Some(table.display_name.clone()),
                    column: Some(col.id),
                    column_name: Some(col.display_name.clone()),
                },
                Phase::Execute,
            ));
        }
        col.domain.validate_value(col.id, val)?;
    }
    Ok(())
}

/// Write a validated row and its index entries into `txn`.
pub fn put_row(
    txn: &mut Transaction,
    bucket: u64,
    table: &TableRecord,
    row_id: u64,
    row: &Row,
) -> Result<(), Fault> {
    validate_row(table, row)?;
    let key = encode_row_key(table.id, row_id);
    let payload = postcard::to_allocvec(row).map_err(|e| {
        Fault::new(
            Condition::Internal {
                detail: format!("row encode failed: {e}"),
            },
            Phase::Execute,
        )
    })?;
    txn.put(bucket, key, payload).map_err(|e| {
        Fault::new(
            Condition::Internal {
                detail: e.to_string(),
            },
            Phase::Execute,
        )
    })?;

    for idx in table.indexes.iter() {
        let idx_vals: Vec<Value> = idx
            .column_ids
            .iter()
            .filter_map(|cid| row.get(*cid as usize).cloned())
            .collect();
        let all_null = idx_vals.iter().all(|v| matches!(v, Value::Null));
        if idx.unique == Some(UniqueNullPolicy::NullsDistinct) && all_null {
            continue;
        }
        let idx_key = encode_index_key(table.id, idx.id, &idx_vals, row_id);
        txn.put(bucket, idx_key, Vec::new()).map_err(|e| {
            Fault::new(
                Condition::Internal {
                    detail: e.to_string(),
                },
                Phase::Execute,
            )
        })?;
    }
    Ok(())
}

/// Delete a row and its index entries from `txn`.
pub fn delete_row(
    txn: &mut Transaction,
    bucket: u64,
    table: &TableRecord,
    row_id: u64,
    old_row: &Row,
) -> Result<(), Fault> {
    let key = encode_row_key(table.id, row_id);
    txn.delete(bucket, key).map_err(|e| {
        Fault::new(
            Condition::Internal {
                detail: e.to_string(),
            },
            Phase::Execute,
        )
    })?;
    for idx in table.indexes.iter() {
        let idx_vals: Vec<Value> = idx
            .column_ids
            .iter()
            .filter_map(|cid| old_row.get(*cid as usize).cloned())
            .collect();
        let idx_key = encode_index_key(table.id, idx.id, &idx_vals, row_id);
        txn.delete(bucket, idx_key).map_err(|e| {
            Fault::new(
                Condition::Internal {
                    detail: e.to_string(),
                },
                Phase::Execute,
            )
        })?;
    }
    Ok(())
}

/// Scan all rows of `table_id` in `txn` within `bucket`.
pub fn scan_table(
    txn: &Transaction,
    bucket: u64,
    table_id: TableId,
) -> Result<Vec<(u64, Row)>, Fault> {
    let mut start = Vec::with_capacity(9);
    start.push(0x01);
    start.extend_from_slice(&table_id.to_be_bytes());
    let mut end = Vec::with_capacity(9);
    end.push(0x01);
    end.extend_from_slice(&(table_id.saturating_add(1)).to_be_bytes());

    let pairs = txn.scan(bucket, &start, &end).map_err(|e| {
        Fault::new(
            Condition::Internal {
                detail: e.to_string(),
            },
            Phase::Execute,
        )
    })?;
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        if k.len() < 17 {
            continue;
        }
        let row_id = u64::from_be_bytes(k[9..17].try_into().unwrap_or([0; 8]));
        let row: Row = postcard::from_bytes(&v).map_err(|e| {
            Fault::new(
                Condition::Internal {
                    detail: format!("row decode failed: {e}"),
                },
                Phase::Execute,
            )
        })?;
        out.push((row_id, row));
    }
    Ok(out)
}
