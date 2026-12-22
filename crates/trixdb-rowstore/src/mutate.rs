//! Partition creation, row/index writes, constraint guards, and deletions.

use std::collections::BTreeSet;

use trixdb_core::{DataType, DbError, Dialect, PartitionId, PartitionMeta, UniqueKey, Value};
use trixdb_storage::{Storage, Transaction, Visit, WriteOp};
use trixdb_storage::{key_codec, row_codec};

use crate::keyutil::{
    index_key_pk_suffix_slice, partitioned_primary_key_guard_key, row_key_for_pk_suffix,
    unique_index_guard_key,
};
use trixdb_catalog::{
    Catalog, IndexDef, TableDef, allocate_counter_range, commit_metadata_mutation,
    delete_partition_metadata, persist_partition, scan_partitions, scan_partitions_visible,
    write_partition_bucket_guard,
};

use crate::encode::row_and_index_keys;

fn timestamp_contains(partition: &PartitionMeta, ts: i64) -> bool {
    partition
        .timestamp_bounds()
        .is_some_and(|(low, high)| low <= ts && ts < high)
}

fn timestamp_is(partition: &PartitionMeta, low: i64, high: i64) -> bool {
    partition
        .timestamp_bounds()
        .is_some_and(|bounds| bounds == (low, high))
}

pub fn find_or_create_partition(
    txn: &Transaction,
    storage: &Storage,
    catalog: &trixdb_catalog::CatalogState,
    live_catalog: &trixdb_catalog::Catalog,
    table: &TableDef,
    row: &[Value],
) -> Result<PartitionId, DbError> {
    let Some(spec) = &table.partition else {
        return Ok(0);
    };
    let interval_ts = if let Some(column_idx) = spec.interval_column() {
        let value = row
            .get(column_idx)
            .ok_or_else(|| DbError::Internal("partition column index outside row".into()))?;
        Some(trixdb_core::uuid_v7::interval_micros(value)?)
    } else {
        None
    };
    let parts = scan_partitions_visible(txn, catalog, table.id)?;
    let comparison_parts = table.partition_comparison_bounds(&parts)?;
    let comparison_row = table.partition_comparison_row(row)?;
    let (low, high, name) =
        match crate::partition_runtime::locate_partition(spec, &comparison_parts, &comparison_row)?
        {
            crate::partition_runtime::PartitionRoute::Existing(part) => return Ok(part.id),
            crate::partition_runtime::PartitionRoute::IntervalBucket { low, high, name } => {
                (low, high, name)
            }
            crate::partition_runtime::PartitionRoute::Missing => {
                let key = spec
                    .key_values(row)?
                    .first()
                    .cloned()
                    .unwrap_or(Value::Null);
                return Err(DbError::Partition(format!(
                    "Table has no partition for value {key:?}"
                )));
            }
        };
    let ts = interval_ts.ok_or_else(|| {
        DbError::Internal("fixed partition routing produced an interval bucket".into())
    })?;
    // Check live_catalog before opening a durable metadata write transaction:
    // an earlier row in the same transaction may have already created and
    // committed this interval partition in live_catalog even though the
    // transaction's pinned catalog cut predates it (fixes 92ms/row repeat
    // partition creation in partition_load_probe).
    if let Some(part) =
        PartitionMeta::containing_timestamp(live_catalog.pin().partitions(table.id), ts)
    {
        return Ok(part.id);
    }
    create_interval_partition_committed(storage, live_catalog, table, ts, low, high, name)
        .map(|partition| partition.id)
}

/// Create an interval partition in a committed metadata mini-transaction.
/// Keeping this catalog mutation out of the user transaction prevents the
/// monotonic partition-id counter from making unrelated inserts conflict. The
/// deterministic bucket guard serializes only creators of the *same* bucket;
/// losers retry internally and then use the winner's metadata.
fn create_interval_partition_committed(
    storage: &Storage,
    live_catalog: &Catalog,
    table: &TableDef,
    ts: i64,
    low: i64,
    high: i64,
    name: String,
) -> Result<PartitionMeta, DbError> {
    let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
    // Create the physical partition before publishing metadata. If another
    // creator wins the bucket race this unused empty partition is removed
    // again below.
    storage.ensure_partition(id)?;
    let candidate = PartitionMeta::timestamp(id, name, 0, low, high);
    let partition = commit_metadata_mutation(storage, Some(live_catalog), |meta_txn| {
        let committed = scan_partitions(meta_txn, table.id)?;
        if let Some(existing) = committed
            .iter()
            .find(|part| timestamp_contains(part, ts))
            .or_else(|| committed.iter().find(|part| timestamp_is(part, low, high)))
        {
            return Ok(existing.clone());
        }
        write_partition_bucket_guard(meta_txn, table.id, &candidate);
        persist_partition(meta_txn, table.id, &candidate)?;
        Ok(candidate.clone())
    })?;
    if partition.id != id {
        // The allocated id was never published because another creator won.
        // It is impossible for user data to exist in this private empty
        // partition, so dropping it only removes the redundant physical file.
        storage.mark_partition_dropped(id)?;
    }
    // The partition metadata published atomically with its commit through
    // the completion hook inside commit_metadata_mutation; no reload needed.
    Ok(partition)
}

/// Write one row without a catalog, for tables without partitions.
pub fn write_row_and_indexes(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
) -> Result<(), DbError> {
    let mut scratch = super::WriteScratch::default();
    super::encode_row_key_scratch(table, row, &mut scratch)?;
    write_keyed_row_and_indexes(txn, None, table, partition, row, &mut scratch)
}

/// Validate one guard claim before writing (K3.3). The guard key is read
/// from the merged snapshot plus pending writes — never the raw snapshot —
/// and every outcome is explicit:
/// - absent: the claim is free;
/// - owned by a row still live in this cut: UniqueViolation;
/// - owned by a retired row (no live row at the owner identity): reclaimable
///   debt, the new claim overwrites it;
/// - malformed owner bytes: corruption — fail closed, never treat as free.
fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(v) => v.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => v.to_string(),
        Value::Decimal(v) => v.to_string(),
        Value::Varchar(v) => v.clone(),
        Value::Timestamp(v) => trixdb_core::datetime::timestamp_to_string(*v),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => trixdb_core::datetime::timestamp_tz_to_string(*utc_micros, *offset_minutes),
        Value::Time(v) => trixdb_core::datetime::time_to_string(*v),
        Value::IntervalYm(v) => trixdb_core::datetime::interval_ym_to_string(*v),
        Value::IntervalDs(v) => trixdb_core::datetime::interval_ds_to_string(*v),
        Value::Uuid(id) => trixdb_core::Uuid::from_bytes(*id).to_string(),
        Value::Bytes(bytes) => bytes.iter().map(|b| format!("{b:02X}")).collect(),
    }
}

/// The unique-violation payload for the primary key (`index == None`) or a
/// unique index of `table`, as seen by `row`. Built only on the failure path:
/// the accepted-write path pays nothing for the display names.
fn unique_violation(table: &TableDef, index: Option<&IndexDef>, row: &[Value]) -> DbError {
    let (description, values) = match index {
        None => (
            format!("primary key on {}", table.qualified_name()),
            table
                .primary_key
                .iter()
                .map(|slot| display_value(&row[*slot]))
                .collect(),
        ),
        Some(index) => (
            format!("unique index {} on {}", index.name, table.qualified_name()),
            table
                .index_values(index, row)
                .iter()
                .map(display_value)
                .collect(),
        ),
    };
    DbError::UniqueViolation(UniqueKey {
        description,
        table: Some(table.display_spelling().to_string()),
        index: index.map(|index| {
            if index.spelling.is_empty() {
                index.name.clone()
            } else {
                index.spelling.clone()
            }
        }),
        values,
    })
}

fn validate_guard_claim(
    txn: &Transaction,
    catalog: Option<&trixdb_catalog::CatalogState>,
    table: &TableDef,
    guard_key: &[u8],
    violation: impl FnOnce() -> DbError,
) -> Result<(), DbError> {
    let Some(bytes) = txn.get(0, guard_key)? else {
        return Ok(());
    };
    let (owner_partition, _generation, pk_suffix) = crate::keyutil::decode_guard_owner(&bytes)?;
    // Liveness is resolved in the reader's catalog cut (C4): when the owning
    // partition is not a live member of this table in the pinned state, the
    // owner is definitionally retired — reclaimable regardless of what
    // physical bytes linger in a not-yet-unlinked file. Physical existence
    // is only meaningful for partitions that are alive in this cut.
    if table.partition.is_some()
        && let Some(state) = catalog
        && !state
            .partitions(table.id)
            .iter()
            .any(|part| part.id == owner_partition)
    {
        return Ok(());
    }
    let owner_row_key = row_key_for_pk_suffix(table.id, pk_suffix);
    if txn.get(owner_partition, &owner_row_key)?.is_some() {
        return Err(violation());
    }
    // Retired-owner debt: the owning row is gone in this cut, so the claim is
    // reclaimable. The overwrite below is a real OCC write either way.
    Ok(())
}

/// Write `row`, whose key [`super::encode_row_key_scratch`] left in `scratch`.
pub fn write_keyed_row_and_indexes(
    txn: &mut Transaction,
    catalog: Option<&trixdb_catalog::CatalogState>,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
    scratch: &mut super::WriteScratch,
) -> Result<(), DbError> {
    txn.intend_write(table.id)?;
    if txn.contains_key(partition, &scratch.key_buf)? {
        return Err(unique_violation(table, None, row));
    }
    let pk_guard = insert_primary_key_guard(table, row)?;
    let unique_guards = unique_index_guards(table, row)?;
    let owner_value = if pk_guard.is_some() || !unique_guards.is_empty() {
        Some(crate::keyutil::encode_guard_owner(
            partition,
            0,
            &scratch.key_buf[key_codec::row_prefix_len(table.id)..],
        ))
    } else {
        None
    };
    if let Some(guard_key) = &pk_guard {
        validate_guard_claim(txn, catalog, table, guard_key, || {
            unique_violation(table, None, row)
        })?;
    }
    for (guard_key, index) in &unique_guards {
        validate_guard_claim(txn, catalog, table, guard_key, || {
            unique_violation(table, Some(index), row)
        })?;
    }
    enforce_unique_indexes_impl(txn, catalog, table, partition, row, None)?;
    row_codec::encode_row_into(row, &mut scratch.row_bytes)?;
    let encoded_row = scratch.row_bytes.to_vec();
    let row_key = scratch.key_buf.to_vec();
    if let Some(owner_value) = owner_value {
        if let Some(guard_key) = pk_guard {
            txn.put(0, guard_key, owner_value.clone());
        }
        for (guard_key, _) in &unique_guards {
            txn.put(0, guard_key.clone(), owner_value.clone());
        }
    }
    txn.put(partition, row_key, encoded_row);
    for index in table.physical_indexes() {
        encode_index_key_scratch(table, index, row, scratch)?;
        txn.put(partition, scratch.key_buf.to_vec(), Vec::new());
    }
    Ok(())
}

/// Leave in `scratch.key_buf` the entry of `row`, whose key is in
/// `scratch.pk_buf`, in `index`.
fn encode_index_key_scratch(
    table: &TableDef,
    index: &IndexDef,
    row: &[Value],
    scratch: &mut super::WriteScratch,
) -> Result<(), DbError> {
    scratch.idx_vals.clear();
    scratch.idx_desc.clear();
    for column in &index.columns {
        let column_def = &table.columns[column.column_idx];
        scratch
            .idx_vals
            .push(column_def.domain.canonical_key(&row[column.column_idx])?);
        scratch.idx_desc.push(column.desc);
    }
    key_codec::index_key_into(
        table.id,
        index.id,
        &scratch.idx_vals,
        &scratch.idx_desc,
        &scratch.pk_buf,
        &mut scratch.key_buf,
    );
    Ok(())
}

/// New rows of one statement, encoded and not yet in the transaction. Written
/// together, rows in key order need one search for a duplicate between them
/// and join the write buffer as one run.
///
/// The transaction cannot see the rows before [`Self::publish`], and nothing
/// has locked their keys: the statement locks what it wrote when it ends.
#[derive(Default)]
pub struct HeldRows {
    rows: Vec<(Vec<u8>, WriteOp)>,
    /// Entries of each physical index.
    entries: Vec<Vec<(Vec<u8>, WriteOp)>>,
}

impl HeldRows {
    /// Whether the rows of `table` can be held: they are in one partition and
    /// only their own key can be a duplicate.
    pub fn suits(table: &TableDef) -> bool {
        table.partition.is_none()
            && !table
                .physical_indexes()
                .any(|index| index.refuses_duplicates())
    }

    /// Add `row`, whose key is in `scratch`.
    pub fn push(
        &mut self,
        table: &TableDef,
        row: &[Value],
        scratch: &mut super::WriteScratch,
    ) -> Result<(), DbError> {
        row_codec::encode_row_into(row, &mut scratch.row_bytes)?;
        self.rows.push((
            scratch.key_buf.to_vec(),
            WriteOp::Put(scratch.row_bytes.to_vec()),
        ));
        for (at, index) in table.physical_indexes().enumerate() {
            encode_index_key_scratch(table, index, row, scratch)?;
            if self.entries.len() == at {
                self.entries.push(Vec::new());
            }
            self.entries[at].push((scratch.key_buf.to_vec(), WriteOp::Put(Vec::new())));
        }
        Ok(())
    }

    /// Write the rows held. `failed` learns the position of a duplicate.
    pub fn publish(
        &mut self,
        txn: &mut Transaction,
        table: &TableDef,
        partition: PartitionId,
        failed: impl FnOnce(usize),
    ) -> Result<(), DbError> {
        let rows = std::mem::take(&mut self.rows);
        let entries = std::mem::take(&mut self.entries);
        let (Some((first, _)), Some((last, _))) = (rows.first(), rows.last()) else {
            return Ok(());
        };
        txn.intend_write(table.id)?;
        let mut in_order = rows.is_sorted_by(|a, b| a.0 < b.0);
        if in_order {
            let mut end = last.clone();
            end.push(0);
            txn.scan_visit(partition, first, &end, &mut |_, _| {
                in_order = false;
                Ok(Visit::Stop)
            })?;
        }
        if in_order {
            txn.put_sorted(partition, rows);
        } else {
            for (at, (key, op)) in rows.into_iter().enumerate() {
                let WriteOp::Put(value) = op else {
                    continue;
                };
                if txn.contains_key(partition, &key)? {
                    failed(at);
                    return Err(unique_violation(
                        table,
                        None,
                        &row_codec::decode_row(&value)?,
                    ));
                }
                txn.put(partition, key, value);
            }
        }
        for mut entries in entries {
            entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            txn.put_sorted(partition, entries);
        }
        Ok(())
    }
}

/// Every partition-zero guard key `row` claims.
pub fn constraint_guard_keys(table: &TableDef, row: &[Value]) -> Result<Vec<Vec<u8>>, DbError> {
    let mut keys: Vec<Vec<u8>> = partitioned_user_primary_key_guard(table, row)?
        .into_iter()
        .collect();
    keys.extend(
        unique_index_guards(table, row)?
            .into_iter()
            .map(|(key, _)| key),
    );
    Ok(keys)
}

fn unique_index_guards<'a>(
    table: &'a TableDef,
    row: &[Value],
) -> Result<Vec<(Vec<u8>, &'a IndexDef)>, DbError> {
    table
        .physical_indexes()
        .filter(|index| index.refuses_duplicates())
        .filter_map(|index| {
            let values = table.index_values(index, row);
            // The persisted constraint policy decides when NULL keys need a
            // guard: Oracle exempts only all-NULL keys, MySQL exempts any key
            // containing NULL. Writers always follow the definition.
            if !index.nulls.guard_required(&values) {
                return None;
            }
            // Canonicalize for the same reason as row keys: the guard
            // represents logical equality, so all representations of one
            // numeric value must share it. Post-coercion values are always
            // in-domain; a mismatch here is a coercion bug and must surface
            // rather than write or omit a wrong guard.
            Some(
                table
                    .canonical_index(index, &values)
                    .map(|values| (unique_index_guard_key(table.id, index.id, &values), index)),
            )
        })
        .collect()
}

fn partitioned_user_primary_key_guard(
    table: &TableDef,
    row: &[Value],
) -> Result<Option<Vec<u8>>, DbError> {
    if table.partition.is_none()
        || table.primary_key.is_empty()
        || table
            .primary_key
            .iter()
            .any(|index| table.columns.get(*index).is_none_or(|column| column.hidden))
    {
        return Ok(None);
    }
    let pk_values = table.pk_values(row);
    if pk_values.iter().any(Value::is_null) {
        return Ok(None);
    }
    let pk_values = table.canonical_pk(&pk_values)?;
    Ok(Some(partitioned_primary_key_guard_key(
        table.id, &pk_values,
    )))
}

/// An interval key included in the primary key fixes the destination partition
/// for any equal primary key. The row-key check and commit conflict detection
/// already enforce uniqueness there. Avoid a second, ever-growing global tree
/// of claims in this case. Deletion still removes claims made by older writers.
fn insert_primary_key_guard(table: &TableDef, row: &[Value]) -> Result<Option<Vec<u8>>, DbError> {
    if let Some(trixdb_core::PartitionSpec::Interval { column_idx, .. }) = &table.partition
        && table.primary_key.contains(column_idx)
    {
        return Ok(None);
    }
    partitioned_user_primary_key_guard(table, row)
}

/// Enforce unique secondary indexes by scanning the exact indexed-value
/// prefix. The full index key also contains the PK suffix, so a point lookup of
/// the new key cannot detect a duplicate value under another PK.
pub fn enforce_unique_indexes(
    txn: &Transaction,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
    ignore_row_key: Option<&[u8]>,
) -> Result<(), DbError> {
    enforce_unique_indexes_impl(txn, None, table, partition, row, ignore_row_key)
}

fn enforce_unique_indexes_impl(
    txn: &Transaction,
    catalog: Option<&trixdb_catalog::CatalogState>,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
    ignore_row_key: Option<&[u8]>,
) -> Result<(), DbError> {
    if !table
        .physical_indexes()
        .any(|index| index.refuses_duplicates())
    {
        return Ok(());
    }
    // Most MySQL indexes cover the partition key. Load the complete directory
    // only if an index actually needs a global scan, including legacy tables
    // created before interval coverage was enforced.
    let mut all_partitions: Option<Vec<PartitionId>> = None;
    for index in table
        .physical_indexes()
        .filter(|index| index.refuses_duplicates())
    {
        let index_values = table.index_values(index, row);
        // The persisted NULL policy decides when a key participates in
        // uniqueness validation at all.
        if !index.nulls.guard_required(&index_values) {
            continue;
        }
        let desc = index
            .columns
            .iter()
            .map(|column| column.desc)
            .collect::<Vec<_>>();
        let index_values = table.canonical_index(index, &index_values)?;
        let mut start = key_codec::index_prefix(table.id, index.id);
        start.extend_from_slice(&key_codec::encode_composite_key(&index_values, &desc));
        let end = trixdb_catalog::prefix_successor(&start)
            .ok_or_else(|| DbError::Internal("unique index prefix has no successor".into()))?;
        let partitions: &[PartitionId] = if unique_index_partition_local(table, index) {
            std::slice::from_ref(&partition)
        } else {
            if all_partitions.is_none() {
                let mut ids = BTreeSet::new();
                ids.insert(partition);
                if table.partition.is_some() {
                    let metadata = match catalog {
                        Some(catalog) => scan_partitions_visible(txn, catalog, table.id)?,
                        None => scan_partitions(txn, table.id)?.into(),
                    };
                    ids.extend(metadata.iter().map(|part| part.id));
                }
                all_partitions = Some(ids.into_iter().collect());
            }
            all_partitions
                .as_deref()
                .expect("partition directory loaded")
        };
        for scan_partition in partitions {
            #[cfg(feature = "test-support")]
            UNIQUE_PARTITION_PROBES.with(|count| count.set(count.get() + 1));
            for (key, _) in txn.scan(*scan_partition, &start, &end)? {
                let index_columns = index
                    .columns
                    .iter()
                    .map(|column| {
                        (
                            table.columns[column.column_idx].key_data_type(),
                            column.desc,
                        )
                    })
                    .collect::<Vec<_>>();
                let suffix = index_key_pk_suffix_slice(&key, table.id, index.id, &index_columns)?;
                let existing_row_key = row_key_for_pk_suffix(table.id, suffix);
                if Some(existing_row_key.as_slice()) != ignore_row_key {
                    return Err(unique_violation(table, Some(index), row));
                }
            }
        }
    }
    Ok(())
}

// Equal canonical unique keys must imply identical routing. For floating
// partition inputs, KEY hashing can distinguish the two signed zeros even
// though the ordered unique key treats them as equal. Retain global scans
// for these and any other unproven domain.
fn unique_index_partition_local(table: &TableDef, index: &IndexDef) -> bool {
    if table.creation.dialect != Dialect::MySql {
        return false;
    }
    let Some(spec) = &table.partition else {
        return false;
    };
    let slots = spec.key_columns();
    !slots.is_empty() && slots.iter().all(|slot| {
        let column = &table.columns[*slot];
        let compatible = match column.data_type {
            DataType::Int64 | DataType::Unsigned { .. } | DataType::Bool
            | DataType::Year | DataType::Date | DataType::DateOnly
            | DataType::Timestamp { .. } | DataType::Uuid | DataType::Decimal { .. } => true,
            // Varchar routing uses the stored spelling. Only use it when the
            // unique domain also preserves that spelling. Collated routing
            // normalizes through the column domain for fixed partitions.
            DataType::Varchar { .. } => matches!(column.domain, trixdb_core::Domain::Text { collation, .. } if collation.key_is_text()),
            DataType::Collated { collation, .. } => matches!(column.domain, trixdb_core::Domain::Text { collation: domain_collation, .. } if domain_collation == collation),
            _ => false,
        };
        compatible && index.columns.iter().any(|column| column.column_idx == *slot)
    })
}

#[cfg(feature = "test-support")]
thread_local! {
    static UNIQUE_PARTITION_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Reset and return the number of unique-index partition scans on this thread.
#[cfg(feature = "test-support")]
pub fn take_unique_partition_probes() -> u64 {
    UNIQUE_PARTITION_PROBES.with(|count| count.replace(0))
}

pub fn delete_row_and_indexes(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    txn.intend_write(table.id)?;
    let (_, index_keys) = row_and_index_keys(table, row)?;
    delete_constraint_guards(txn, table, row)?;
    for (index_key, _) in index_keys {
        txn.delete(partition, index_key);
    }
    txn.delete(partition, row_key);
    Ok(())
}

/// Replace only changed non-unique entries while the row identity and all
/// uniqueness keys remain fixed. Unique changes require the full write path.
pub fn replace_secondary_entries(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
    old: &[Value],
    new: &[Value],
    indexes: &[&IndexDef],
) -> Result<(), DbError> {
    if indexes
        .iter()
        .any(|index| index.unique || !index.is_physical_secondary())
    {
        return Err(DbError::Internal("invalid secondary replacement".into()));
    }
    for index in indexes {
        let before = crate::encode::index_key_for_row(table, index, old)?;
        let after = crate::encode::index_key_for_row(table, index, new)?;
        if before != after {
            txn.delete(partition, before);
            txn.put(partition, after, Vec::new());
        }
    }
    Ok(())
}

/// Remove partition-zero uniqueness guards belonging to one row. Whole-partition
/// retention/drop operations must call this before physically discarding the
/// partition because these guard keys intentionally live outside it.
pub fn delete_constraint_guards(
    txn: &mut Transaction,
    table: &TableDef,
    row: &[Value],
) -> Result<(), DbError> {
    if let Some(guard_key) = partitioned_user_primary_key_guard(table, row)? {
        // Interval rows may have been written without a global claim. Remove
        // legacy claims, avoiding a global tombstone for every such row.
        if txn.contains_key(0, &guard_key)? {
            txn.delete(0, guard_key);
        }
    }
    for (guard_key, _) in unique_index_guards(table, row)? {
        txn.delete(0, guard_key);
    }
    Ok(())
}

/// Delete all row/index data and metadata for a partition. Physical redb
/// removal is delegated to `mark_partition_dropped` by the caller.
pub fn drop_partition_data_and_metadata(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
) -> Result<(), DbError> {
    // Retention/drop removes whole partitions, so scanning and deleting every
    // key is unnecessary for redb. For the in-memory backend the partition map
    // is likewise removed atomically by mark_partition_dropped. Remove the
    // deterministic bucket guard with the catalog metadata so a later insert
    // into the same logical bucket can create a fresh partition.
    if let Some(meta) = scan_partitions(txn, table.id)?
        .into_iter()
        .find(|meta| meta.id == partition)
    {
        trixdb_catalog::delete_partition_bucket_guard(txn, table.id, &meta);
    }
    delete_partition_metadata(txn, table.id, partition);
    Ok(())
}

/// A stored row that stands in the way of an insert.
pub struct ConflictingRow {
    pub partition: PartitionId,
    pub key: Vec<u8>,
    pub values: Vec<Value>,
}

/// The row holding `row`'s primary key or one of its unique keys, if any: the
/// rows `write_row_and_indexes` would refuse to duplicate.
pub fn find_conflicting_row(
    txn: &Transaction,
    catalog: &trixdb_catalog::CatalogState,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
) -> Result<Option<ConflictingRow>, DbError> {
    let load = |partition: PartitionId, key: Vec<u8>| {
        let Some(bytes) = txn.get(partition, &key)? else {
            return Ok::<_, DbError>(None);
        };
        Ok(Some(ConflictingRow {
            partition,
            key,
            values: row_codec::decode_row(&bytes)?,
        }))
    };
    let (row_key, _) = row_and_index_keys(table, row)?;
    if let Some(found) = load(partition, row_key)? {
        return Ok(Some(found));
    }
    let guards = partitioned_user_primary_key_guard(table, row)?
        .into_iter()
        .chain(
            unique_index_guards(table, row)?
                .into_iter()
                .map(|(key, _)| key),
        );
    for guard_key in guards {
        let Some(bytes) = txn.get(0, &guard_key)? else {
            continue;
        };
        let (owner, _, pk_suffix) = crate::keyutil::decode_guard_owner(&bytes)?;
        if table.partition.is_some()
            && !catalog
                .partitions(table.id)
                .iter()
                .any(|part| part.id == owner)
        {
            continue;
        }
        if let Some(found) = load(owner, row_key_for_pk_suffix(table.id, pk_suffix))? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}
