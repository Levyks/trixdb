//! Copy upgrade of a whole database (G11.C): `trixdb-catalog` copies and
//! verifies the records, this module rebuilds every key derived from a row
//! with the current checked encoders.

use std::collections::{BTreeMap, BTreeSet};

use trixdb_catalog::{CatalogInspection, CatalogState, TableDef};
use trixdb_core::{DbError, PartitionId};
use trixdb_rowstore::{
    all_unique_index_guard_range, constraint_guard_keys, encode_guard_owner,
    primary_key_guard_range, row_and_index_keys,
};
use trixdb_storage::{Storage, Transaction, key_codec};

/// Upgrade `source` into the empty `dest`, leaving `source` unmodified.
pub fn upgrade_database_catalog(
    source: &Storage,
    dest: &Storage,
) -> Result<CatalogInspection, DbError> {
    trixdb_catalog::upgrade_catalog_copy(source, dest, rebuild_derived_keys)
}

fn failed(table: &TableDef, detail: &str) -> DbError {
    DbError::Storage(format!(
        "catalog upgrade failed: table {}: {detail}; the source was not modified",
        table.qualified_name()
    ))
}

/// Re-derive row keys, index entries and uniqueness guards from row payloads.
fn rebuild_derived_keys(
    catalog: &CatalogState,
    txn: &mut Transaction,
    partitions: &[PartitionId],
) -> Result<(), DbError> {
    for table in catalog.tables() {
        rebuild_table(table, txn, partitions)?;
    }
    Ok(())
}

fn rebuild_table(
    table: &TableDef,
    txn: &mut Transaction,
    partitions: &[PartitionId],
) -> Result<(), DbError> {
    let row_start = key_codec::row_prefix(table.id);
    let row_end = key_codec::row_prefix_end(table.id);
    let mut guards: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    for &partition in partitions {
        let mut rows = BTreeMap::new();
        let mut entries = BTreeSet::new();
        let stored_rows = txn.scan(partition, &row_start, &row_end)?;
        for (_, payload) in &stored_rows {
            let values = key_codec::decode_row(payload)?;
            if values.len() != table.columns.len() {
                return Err(failed(table, "a row does not match the column count"));
            }
            let (row_key, index_keys) = row_and_index_keys(table, &values)?;
            let owner = encode_guard_owner(partition, 0, &row_key[5..]);
            for guard in constraint_guard_keys(table, &values)? {
                if guards.insert(guard, owner.clone()).is_some() {
                    return Err(failed(table, "two rows collide on a unique key"));
                }
            }
            entries.extend(index_keys.into_iter().map(|(key, _)| key));
            if rows.insert(row_key, payload.clone()).is_some() {
                return Err(failed(table, "two rows collide on the primary key"));
            }
        }
        let mut stored_entries = Vec::new();
        for index in table.physical_indexes() {
            let (start, end) = key_codec::index_range(table.id, index.id);
            stored_entries.extend(txn.scan(partition, &start, &end)?.into_iter().map(|e| e.0));
        }
        if stored_entries.len() != entries.len() {
            return Err(failed(table, "index entries do not match the rows"));
        }
        for (key, _) in stored_rows {
            txn.delete(partition, key);
        }
        for key in stored_entries {
            txn.delete(partition, key);
        }
        for (key, payload) in rows {
            txn.put(partition, key, payload);
        }
        for key in entries {
            txn.put(partition, key, Vec::new());
        }
    }
    // Guards of retired owners are reclaimable debt and are not carried over.
    for (start, end) in [
        primary_key_guard_range(table.id),
        all_unique_index_guard_range(table.id),
    ] {
        for (key, _) in txn.scan(0, &start, &end)? {
            txn.delete(0, key);
        }
    }
    for (key, owner) in guards {
        txn.put(0, key, owner);
    }
    Ok(())
}

/// Open the persistent store at `path`, which must already exist.
#[cfg(feature = "redb")]
fn open_existing(path: &std::path::Path) -> Result<Storage, DbError> {
    if !path.join("meta.redb").is_file() {
        return Err(DbError::Storage(format!(
            "no database at {}",
            path.display()
        )));
    }
    Storage::redb(path)
}

#[cfg(feature = "redb")]
pub fn inspect_database_directory(path: &std::path::Path) -> Result<CatalogInspection, DbError> {
    let storage = open_existing(path)?;
    let report = trixdb_catalog::inspect_catalog(&storage);
    storage.close()?;
    report
}

/// Upgrade the database directory `source` into the new directory `dest`.
///
/// The copy is built beside `dest` and renamed into place only after it has
/// been verified, closed, reopened and loaded, so `dest` is never partial. A
/// leftover from an interrupted upgrade is reported, not reused.
#[cfg(feature = "redb")]
pub fn upgrade_database_directory(
    source: &std::path::Path,
    dest: &std::path::Path,
) -> Result<CatalogInspection, DbError> {
    let Some(name) = dest.file_name() else {
        return Err(DbError::Storage("upgrade destination has no name".into()));
    };
    let mut partial_name = name.to_os_string();
    partial_name.push(".upgrade-partial");
    let partial = dest.with_file_name(partial_name);
    if dest.exists() {
        return Err(DbError::Storage(format!(
            "upgrade destination {} already exists",
            dest.display()
        )));
    }
    if partial.exists() {
        return Err(DbError::Storage(format!(
            "an incomplete upgrade copy exists at {}; remove it and retry",
            partial.display()
        )));
    }
    let from = open_existing(source)?;
    let built = build_copy(&from, &partial);
    let closed = from.close();
    let report = match built.and_then(|report| closed.map(|()| report)) {
        Ok(report) => report,
        Err(error) => {
            // Best effort: a leftover is detected by the next attempt.
            let _ = std::fs::remove_dir_all(&partial);
            return Err(error);
        }
    };
    std::fs::rename(&partial, dest)?;
    Ok(report)
}

#[cfg(feature = "redb")]
fn build_copy(
    source: &Storage,
    partial: &std::path::Path,
) -> Result<CatalogInspection, DbError> {
    let target = Storage::redb(partial)?;
    let report = upgrade_database_catalog(source, &target);
    target.close()?;
    let report = report?;
    // The files, not the handles just used, are what gets published.
    let reopened = Storage::redb(partial)?;
    let loaded = trixdb_catalog::Catalog::load(&reopened).map(drop);
    reopened.close()?;
    loaded?;
    Ok(report)
}
