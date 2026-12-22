//! Test-only physical consistency checker (K3.5). Rebuilds every expected
//! entry from row payloads — row keys, secondary index entries, uniqueness
//! guards with owner values — and compares both directions against what is
//! physically present. Each divergence class is reported separately so a
//! failure localizes exactly which invariant broke. Compiled only with the
//! `test-support` feature; never part of production paths.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use trixdb_core::{DbError, PartitionMeta};
use trixdb_storage::Transaction;
use trixdb_storage::{key_codec, row_codec};

use crate::keyutil::{
    decode_guard_owner, encode_guard_owner, partitioned_primary_key_guard_key,
    row_key_for_pk_suffix, unique_index_guard_key,
};
use trixdb_catalog::TableDef;

/// Physical divergences found in one table, all in raw key form. Empty in
/// every field means the table is exactly consistent.
#[derive(Debug, Default)]
pub struct ConsistencyReport {
    /// Row keys expected from scanning row payloads but missing physically.
    /// (Always empty in practice: expectations derive FROM the row scan —
    /// kept for symmetric structure with secondary/guard checks.)
    pub missing_rows: Vec<Vec<u8>>,
    /// Row keys present in a partition that does not own them per the
    /// partitioning bounds.
    pub misplaced_rows: Vec<(Vec<u8>, u64)>,
    /// Secondary entries expected from row payloads but absent.
    pub missing_secondaries: Vec<Vec<u8>>,
    /// Secondary entries present that no row payload justifies.
    pub stale_secondaries: Vec<Vec<u8>>,
    /// Secondary entries whose PK suffix resolves to no live row key.
    pub dangling_secondaries: Vec<Vec<u8>>,
    /// Guards expected (with owner values) but absent or owner-mismatched.
    pub missing_guards: Vec<Vec<u8>>,
    /// Guards present that no live row justifies, beyond recorded retired
    /// owner debt.
    pub stale_guards: Vec<Vec<u8>>,
    /// Guards whose owner payload does not decode or points at a row whose
    /// own guard claim disagrees.
    pub corrupt_guard_owners: Vec<Vec<u8>>,
}

impl ConsistencyReport {
    pub fn is_consistent(&self) -> bool {
        self.missing_rows.is_empty()
            && self.misplaced_rows.is_empty()
            && self.missing_secondaries.is_empty()
            && self.stale_secondaries.is_empty()
            && self.dangling_secondaries.is_empty()
            && self.missing_guards.is_empty()
            && self.stale_guards.is_empty()
            && self.corrupt_guard_owners.is_empty()
    }

    pub fn summary(&self) -> String {
        format!(
            "missing_rows={} misplaced_rows={} missing_secondaries={} stale_secondaries={} \
             dangling_secondaries={} missing_guards={} stale_guards={} corrupt_guard_owners={}",
            self.missing_rows.len(),
            self.misplaced_rows.len(),
            self.missing_secondaries.len(),
            self.stale_secondaries.len(),
            self.dangling_secondaries.len(),
            self.missing_guards.len(),
            self.stale_guards.len(),
            self.corrupt_guard_owners.len(),
        )
    }
}

/// Rebuild expected physical state from row payloads and compare both
/// directions against actual entries for one table. `partitions` must cover
/// every partition the table can hold rows in (partition zero for
/// unpartitioned tables).
pub fn check_table_consistency(
    txn: &Transaction,
    table: &TableDef,
    partitions: &[PartitionMeta],
) -> Result<ConsistencyReport, DbError> {
    let mut report = ConsistencyReport::default();
    let row_prefix = key_codec::row_prefix(table.id);
    let row_end = key_codec::row_prefix_end(table.id);

    // 1. Scan every row physically present in each partition. Rows are the
    // source of truth: expectations derive from their payloads.
    let mut actual_rows: BTreeMap<Vec<u8>, (u64, Vec<u8>)> = BTreeMap::new();
    for partition in partitions {
        for (key, value) in txn.scan(partition.id, &row_prefix, &row_end)? {
            actual_rows.insert(key, (partition.id, value));
        }
    }

    // 2. Rebuild expected secondaries and guards from row payloads.
    let mut expected_secondaries: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
    let mut expected_guards: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    for (row_key, (partition, payload)) in &actual_rows {
        let row = row_codec::decode_row(payload)?;
        let (expected_row_key, index_keys) = crate::encode::row_and_index_keys(table, &row)?;
        if &expected_row_key != row_key {
            // The physical row key disagrees with the key its payload would
            // produce — the row is misplaced or doubly represented.
            report.missing_rows.push(row_key.clone());
        }
        for (index_key, _) in index_keys {
            expected_secondaries.insert(index_key, *partition);
        }
        // Expected unique guards with owner values.
        let pk_suffix = row_key[key_codec::row_prefix(table.id).len()..].to_vec();
        let owner = encode_guard_owner(*partition, 0, &pk_suffix);
        for index in table
            .physical_indexes()
            .filter(|index| index.refuses_duplicates())
        {
            let values = table.index_values(index, &row);
            if !index.nulls.guard_required(&values) {
                continue;
            }
            let values = table.canonical_index(index, &values)?;
            expected_guards.insert(
                unique_index_guard_key(table.id, index.id, &values),
                owner.clone(),
            );
        }
        // Partitioned user-PK global guard.
        if table.partition.is_some()
            && !table.primary_key.is_empty()
            && !table
                .primary_key
                .iter()
                .any(|idx| table.columns.get(*idx).is_none_or(|column| column.hidden))
        {
            let pk_values = table.pk_values(&row);
            if !pk_values.iter().any(trixdb_core::Value::is_null) {
                let pk_values = table.canonical_pk(&pk_values)?;
                expected_guards.insert(
                    partitioned_primary_key_guard_key(table.id, &pk_values),
                    owner.clone(),
                );
            }
        }
    }

    // 3. Partition placement: rows of a partitioned table must live in the
    // partition their key routes to. Interval buckets and static metadata use
    // the same physical ownership rule here as writers use at insert time.
    if let Some(spec) = &table.partition {
        for (row_key, (partition, payload)) in &actual_rows {
            let row = row_codec::decode_row(payload)?;
            match crate::partition_runtime::locate_partition(spec, partitions, &row)? {
                crate::partition_runtime::PartitionRoute::Existing(meta)
                    if meta.id == *partition => {}
                _ => report.misplaced_rows.push((row_key.clone(), *partition)),
            }
        }
    }

    // 4. Scan every physical secondary entry for this table in every
    // partition and compare against expectations, both directions.
    let mut actual_secondaries: BTreeSet<Vec<u8>> = BTreeSet::new();
    let row_keys: BTreeSet<Vec<u8>> = actual_rows.keys().cloned().collect();
    for index in table.physical_indexes() {
        let (start, end) = key_codec::index_range(table.id, index.id);
        for partition in partitions {
            for (key, _) in txn.scan(partition.id, &start, &end)? {
                actual_secondaries.insert(key.clone());
                if !expected_secondaries.contains_key(&key) {
                    report.stale_secondaries.push(key.clone());
                }
                // Dangling: the PK suffix must resolve to a live row key.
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
                let suffix = crate::keyutil::index_key_pk_suffix_slice(
                    &key,
                    table.id,
                    index.id,
                    &index_columns,
                )?;
                let row_key = row_key_for_pk_suffix(table.id, suffix);
                if !row_keys.contains(&row_key) {
                    report.dangling_secondaries.push(key.clone());
                }
            }
        }
    }
    for key in expected_secondaries.keys() {
        if !actual_secondaries.contains(key) {
            report.missing_secondaries.push(key.clone());
        }
    }

    // 5. Guards in partition zero, both directions.
    let mut actual_guards: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let (guard_start, guard_end) = crate::keyutil::all_unique_index_guard_range(table.id);
    for (key, value) in txn.scan(0, &guard_start, &guard_end)? {
        actual_guards.insert(key, value);
    }
    let (pk_start, pk_end) = crate::keyutil::primary_key_guard_range(table.id);
    for (key, value) in txn.scan(0, &pk_start, &pk_end)? {
        actual_guards.insert(key, value);
    }
    for (key, value) in &actual_guards {
        match expected_guards.get(key) {
            Some(expected_owner) if expected_owner == value => {}
            Some(_) => {
                report.corrupt_guard_owners.push(key.clone());
            }
            None => {
                report.stale_guards.push(key.clone());
            }
        }
        // Owner payload must decode and resolve to a live row.
        match decode_guard_owner(value) {
            Ok((owner_partition, _, pk_suffix)) => {
                let owner_row_key = row_key_for_pk_suffix(table.id, pk_suffix);
                if !row_keys.contains(&owner_row_key) {
                    // The owner row itself is gone: retired-owner debt is only
                    // legitimate when the guard is also stale (expected empty);
                    // a guard we expected to be live with a dead owner is
                    // corrupt.
                    if expected_guards.contains_key(key) {
                        report.corrupt_guard_owners.push(key.clone());
                    }
                } else {
                    // Owner partition recorded must match where the row lives.
                    let owner_key_partition = actual_rows.get(&owner_row_key).map(|(p, _)| *p);
                    if owner_key_partition != Some(owner_partition) {
                        report.corrupt_guard_owners.push(key.clone());
                    }
                }
            }
            Err(_) => {
                report.corrupt_guard_owners.push(key.clone());
            }
        }
    }
    for (key, owner) in &expected_guards {
        match actual_guards.get(key) {
            None => report.missing_guards.push(key.clone()),
            Some(actual) if actual != owner && !report.corrupt_guard_owners.contains(key) => {
                report.corrupt_guard_owners.push(key.clone());
            }
            _ => {}
        }
    }

    Ok(report)
}
