//! Scan, join and volcano operators, keyed point and index reads, and the
//! production row publish, payload rewrite and delete entry points.
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-ir`,
//! `trixdb-rowstore`, `trixdb-catalog`, and `trixdb-storage`. Zero `trixdb-syntax`,
//! zero `trixdb-planner`, zero dialect/session imports.

use trixdb_catalog::{CatalogState, IndexDef, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, Value};
use trixdb_storage::Transaction;

mod index_range;
mod inl;
pub mod join_cost;
mod narrowed;
pub mod operators;
mod physical;
mod raw;
mod read_ahead;
mod scan;
pub mod seqproj;
pub mod spill;
pub mod statistics;
pub mod volcano;

pub use inl::ScanInlAccess;
pub use narrowed::Narrowed;
pub use operators::{lock_point_row, lock_ranges_for_path, lock_scan_ranges};
pub use physical::{
    BuildContext, DeferredProjection, ForUpdateRuntime, PhysicalPlan, PhysicalQuery,
    PhysicalScanSpec, PlannedQuery, build_query_executor,
};
pub use raw::{RawTruth, compare_raw, compares_raw};
pub use scan::{
    LazyScan, LocatedRow, RowRead, ScanExec, UniqueKey, UniqueProbe, partitions_for_scan,
    scan_table_rows, secondary_lock_interval, visit_table_rows,
};

pub use spill::{SpillPolicy, SpillScope};

pub use index_range::{IndexRangeExec, IndexWalk, RangeBinding, RowDecoder, collect_index_range};

/// Where a point lookup reads. Unpartitioned production plans use partition 0.
#[derive(Clone, Copy)]
pub enum PointRead<'a> {
    Txn(&'a Transaction),
    Snapshot(&'a dyn trixdb_storage::KvSnapshot),
    Frozen(&'a trixdb_storage::FrozenReadView),
}

impl PointRead<'_> {
    fn get_with(
        &self,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        match self {
            Self::Txn(txn) => txn.get_with(partition, key, f),
            Self::Snapshot(snapshot) => snapshot.get_with(partition, key, f),
            Self::Frozen(view) => view.get_with(partition, key, f),
        }
    }

    fn scan_visit_reverse(
        &self,
        partition: trixdb_core::PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut trixdb_storage::Visitor<'_>,
    ) -> Result<(), DbError> {
        match self {
            Self::Txn(txn) => txn.scan_visit_reverse(partition, start, end, visitor),
            Self::Snapshot(snapshot) => snapshot.visit_reverse(partition, start, end, visitor),
            Self::Frozen(view) => view.scan_visit_reverse(partition, start, end, visitor),
        }
    }

    fn scan_visit(
        &self,
        partition: trixdb_core::PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut trixdb_storage::Visitor<'_>,
    ) -> Result<(), DbError> {
        match self {
            Self::Txn(txn) => txn.scan_visit(partition, start, end, visitor),
            Self::Snapshot(snapshot) => snapshot.visit(partition, start, end, visitor),
            Self::Frozen(view) => view.scan_visit(partition, start, end, visitor),
        }
    }
}

/// Fetch one primary-key row. The key encoding is the rowstore write codec.
/// Callers apply residuals and projection to the raw bytes.
pub fn read_primary_key_with(
    source: PointRead<'_>,
    table: &TableDef,
    pk_values: &[Value],
    partition: trixdb_core::PartitionId,
    cancel: &Cancel,
    f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
) -> Result<bool, DbError> {
    cancel.check()?;
    let key = trixdb_rowstore::encode::row_key_for_pk_values(table, pk_values)?;
    read_row_bytes_with(source, partition, &key, cancel, f)
}

/// The row key holding `key_values` in a unique physical index of an
/// unpartitioned table. `key_values` are the canonical key of each index column,
/// in index order.
pub fn unique_index_row_key(
    source: PointRead<'_>,
    table: &TableDef,
    index: &IndexDef,
    key_values: &[Value],
    cancel: &Cancel,
) -> Result<Option<Vec<u8>>, DbError> {
    if key_values.len() != index.columns.len() {
        return Err(DbError::Internal(format!(
            "unique index {} expects {} key values, got {}",
            index.id,
            index.columns.len(),
            key_values.len()
        )));
    }
    cancel.check()?;
    let mut start = Vec::new();
    trixdb_storage::key_codec::index_prefix_into(table.id, index.id, &mut start);
    for (value, index_column) in key_values.iter().zip(&index.columns) {
        trixdb_storage::key_codec::encode_key_component_into(value, index_column.desc, &mut start);
    }
    let mut end = Vec::new();
    if !trixdb_storage::key_codec::prefix_successor_into(&start, &mut end) {
        return Err(DbError::Internal(
            "unique index probe prefix has no successor".into(),
        ));
    }
    let index_columns: Vec<(trixdb_core::DataType, bool)> = index
        .columns
        .iter()
        .map(|column| {
            (
                table.columns[column.column_idx].key_data_type(),
                column.desc,
            )
        })
        .collect();
    let mut row_key = None;
    let mut failure = None;
    {
        let mut visitor = |key: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
            match trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                key,
                table.id,
                index.id,
                &index_columns,
            ) {
                Ok(suffix) => {
                    row_key = Some(trixdb_rowstore::keyutil::row_key_for_pk_suffix(
                        table.id, suffix,
                    ));
                }
                Err(error) => failure = Some(error),
            }
            Ok(trixdb_storage::Visit::Stop)
        };
        source.scan_visit(0, &start, &end, &mut visitor)?;
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(row_key),
    }
}

/// Point-read an already encoded row key. Unique-index probes and covering
/// misses resolve the primary row through this after they have the key.
pub fn read_row_bytes_with(
    source: PointRead<'_>,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    cancel: &Cancel,
    f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
) -> Result<bool, DbError> {
    cancel.check()?;
    source.get_with(partition, key, f)
}

/// Replace the base-row bytes at an existing key. UPDATE and DDL use this only
/// when the primary key, partition, secondary keys, and uniqueness guards are
/// unchanged, so index entries are not rewritten. The put still records a
/// write-write conflict on that key.
pub fn rewrite_visible_payload(
    txn: &mut Transaction,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    txn.intend_write(table.id)?;
    let encoded = trixdb_storage::row_codec::encode_row(row)?;
    txn.put(partition, row_key, encoded);
    Ok(())
}

/// Publish one row and its secondary indexes under the committed catalog cut.
pub fn publish_visible_row(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row: &[Value],
    scratch: &mut trixdb_rowstore::encode::WriteScratch,
) -> Result<(), DbError> {
    trixdb_rowstore::encode_row_key_scratch(table, row, scratch)?;
    publish_keyed_row(txn, catalog, table, partition, row, scratch)
}

/// Same publication as [`publish_visible_row`] of a row whose key
/// `encode_row_key_scratch` left in `scratch`.
pub fn publish_keyed_row(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row: &[Value],
    scratch: &mut trixdb_rowstore::encode::WriteScratch,
) -> Result<(), DbError> {
    trixdb_rowstore::mutate::write_keyed_row_and_indexes(
        txn,
        Some(catalog),
        table,
        partition,
        row,
        scratch,
    )
}

/// Delete one located row and its index entries. DELETE, MERGE, upsert
/// replacement and cascades share this.
pub fn remove_visible_row(
    txn: &mut Transaction,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    trixdb_rowstore::mutate::delete_row_and_indexes(txn, table, partition, row_key, row)
}
