//! Scan execution: encode an [`AccessPath`] into physical key bounds and read
//! the rows it selects. Which path to take is decided by planning; nothing
//! here inspects a predicate except to apply it to rows.

use trixdb_catalog::catalog::scan_partitions_visible;
use trixdb_catalog::{IndexDef, TableDef};
use trixdb_core::{DataType, DbError, PartitionId, PartitionMeta, Value};
use trixdb_ir::CompareOp;
use trixdb_ir::access::{AccessPath, KeyBound};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};
use trixdb_rowstore::encode::{decode_scanned_row, decode_scanned_row_into};
use trixdb_rowstore::keyutil::{index_key_pk_suffix_slice, row_key_for_pk_suffix};
use trixdb_rowstore::partition_runtime::{
    TimestampComparison, bounds_from_comparisons, bounds_from_uuid_comparisons,
    prune_fixed_partitions, prune_sorted_timestamp_partitions,
};
use trixdb_storage::key_codec;
use trixdb_storage::{FrozenReadView, Transaction};

use crate::volcano::{Executor, READ_AHEAD_BYTES, RowBuf};

#[derive(Debug, Clone)]
pub struct LocatedRow {
    pub partition: PartitionId,
    pub key: Vec<u8>,
    pub values: Vec<Value>,
}

/// Load partition metadata visible to this transaction and prune it by the
/// comparisons on the partitioning column. `disable_pruning` keeps every
/// partition. Partition zero represents an unpartitioned table.
pub fn partitions_for_scan(
    txn: &Transaction,
    catalog: &trixdb_catalog::CatalogState,
    table: &TableDef,
    bounds: &[(usize, CompareOp, Value)],
    instr: Option<&PlanInstrumentation>,
) -> Result<Vec<PartitionMeta>, DbError> {
    let Some(spec) = &table.partition else {
        return Ok(vec![PartitionMeta::unpartitioned()]);
    };
    let parts = scan_partitions_visible(txn, catalog, table.id)?;
    if instr.is_some_and(|instr| instr.controls.disable_pruning) {
        return Ok(parts.into_owned());
    }
    let pruned = match spec {
        trixdb_core::PartitionSpec::Interval { column_idx, .. }
            if table.columns[*column_idx].data_type == DataType::Uuid =>
        {
            let comparisons: Vec<_> = bounds
                .iter()
                .filter_map(|(column, op, value)| match value {
                    Value::Uuid(bytes) if column == column_idx => Some((*op, *bytes)),
                    _ => None,
                })
                .collect();
            prune_sorted_timestamp_partitions(&parts, &bounds_from_uuid_comparisons(&comparisons))
        }
        trixdb_core::PartitionSpec::Interval { column_idx, .. } => {
            let comparisons: Vec<TimestampComparison> = bounds
                .iter()
                .filter_map(|(column, op, value)| {
                    if *column != *column_idx {
                        return None;
                    }
                    let Value::Timestamp(micros) = value else {
                        return None;
                    };
                    Some(TimestampComparison::new(*op, *micros))
                })
                .collect();
            prune_sorted_timestamp_partitions(&parts, &bounds_from_comparisons(&comparisons))
        }
        trixdb_core::PartitionSpec::Fixed { .. } => {
            let comparison_parts = table.partition_comparison_bounds(&parts)?;
            let selected = prune_fixed_partitions(spec, &comparison_parts, bounds)?;
            // Both lists use catalog scan order. Keep original bounds when
            // comparison-only collation normalization produced a copy.
            let mut selected = selected.iter().peekable();
            parts
                .iter()
                .filter(|part| {
                    if selected.peek().is_some_and(|next| next.id == part.id) {
                        selected.next();
                        true
                    } else {
                        false
                    }
                })
                .cloned()
                .collect()
        }
    };
    if let Some(instr) = instr {
        let dropped = parts.len().saturating_sub(pruned.len()) as u64;
        instr
            .stats
            .partitions_pruned
            .fetch_add(dropped, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(pruned)
}

/// An [`AccessPath`] encoded into the key bytes of one table.
pub(crate) enum KeyAccess {
    Point {
        key: Vec<u8>,
    },
    /// Row keys in ascending order, each once.
    Points {
        keys: Vec<Vec<u8>>,
    },
    RowRanges {
        ranges: Vec<(Vec<u8>, Vec<u8>)>,
    },
    RowRange {
        start: Vec<u8>,
        end: Vec<u8>,
    },
    IndexRange {
        index: IndexDef,
        start: Vec<u8>,
        end: Vec<u8>,
        index_columns: Vec<(trixdb_core::DataType, bool)>,
    },
}

pub(crate) fn index_column_types(
    table: &TableDef,
    index: &IndexDef,
) -> Vec<(trixdb_core::DataType, bool)> {
    index
        .columns
        .iter()
        .map(|column| {
            (
                table.columns[column.column_idx].key_data_type(),
                column.desc,
            )
        })
        .collect()
}

/// `start` plus the component of `bound`, moved past it when `past` says so.
fn bound_key(
    mut start: Vec<u8>,
    table: &TableDef,
    bound: &KeyBound,
    desc: bool,
    past: bool,
) -> Vec<u8> {
    start.extend_from_slice(&key_codec::encode_key_component(&bound.value, desc));
    if past {
        key_codec::prefix_successor(&start).unwrap_or_else(|| key_codec::row_prefix_end(table.id))
    } else {
        start
    }
}

fn successor_or_end(prefix: &[u8], table: &TableDef) -> Vec<u8> {
    key_codec::prefix_successor(prefix).unwrap_or_else(|| key_codec::row_prefix_end(table.id))
}

/// Contradictory bounds select nothing, so a range never ends before it starts.
fn ordered(start: Vec<u8>, end: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
    let end = if end < start { start.clone() } else { end };
    (start, end)
}

pub(crate) fn encode_access(table: &TableDef, path: &AccessPath) -> Result<KeyAccess, DbError> {
    Ok(match path {
        AccessPath::Point(values) => KeyAccess::Point {
            key: key_codec::row_key(table.id, values),
        },
        AccessPath::Points(values) => {
            let mut keys: Vec<Vec<u8>> = values
                .iter()
                .map(|value| key_codec::row_key(table.id, std::slice::from_ref(value)))
                .collect();
            keys.sort_unstable();
            keys.dedup();
            KeyAccess::Points { keys }
        }
        AccessPath::Full => KeyAccess::RowRange {
            start: key_codec::row_prefix(table.id),
            end: key_codec::row_prefix_end(table.id),
        },
        AccessPath::PrimaryRange {
            prefix,
            lower,
            upper,
        } => {
            let mut base = key_codec::row_prefix(table.id);
            base.extend_from_slice(&key_codec::encode_composite_key(prefix, &[]));
            let start = match lower {
                Some(lower) => bound_key(base.clone(), table, lower, false, !lower.inclusive),
                None => base.clone(),
            };
            let end = match upper {
                Some(upper) => bound_key(base, table, upper, false, upper.inclusive),
                None => successor_or_end(&base, table),
            };
            let (start, end) = ordered(start, end);
            KeyAccess::RowRange { start, end }
        }
        AccessPath::PrimaryRanges(ranges) => {
            let mut encoded = Vec::with_capacity(ranges.len());
            for range in ranges {
                let path = AccessPath::PrimaryRange {
                    prefix: range.prefix.clone(),
                    lower: range.lower.clone(),
                    upper: range.upper.clone(),
                };
                let KeyAccess::RowRange { start, end } = encode_access(table, &path)? else {
                    unreachable!()
                };
                if start < end {
                    encoded.push((start, end));
                }
            }
            encoded.sort_unstable();
            encoded.dedup();
            KeyAccess::RowRanges { ranges: encoded }
        }
        AccessPath::IndexRange {
            index_id,
            prefix,
            lower,
            upper,
        } => {
            let index = table
                .physical_indexes()
                .find(|index| index.id == *index_id)
                .ok_or_else(|| {
                    DbError::Internal(format!(
                        "access path names unknown index {index_id} of {}",
                        table.qualified_name()
                    ))
                })?;
            if prefix.len() > index.columns.len() {
                return Err(DbError::Internal("index prefix exceeds index width".into()));
            }
            let desc = index
                .columns
                .get(prefix.len())
                .is_some_and(|column| column.desc);
            let mut base = key_codec::index_prefix(table.id, index.id);
            for (value, column) in prefix.iter().zip(&index.columns) {
                base.extend_from_slice(&key_codec::encode_key_component(value, column.desc));
            }
            let start = match lower {
                Some(lower) => bound_key(base.clone(), table, lower, desc, !lower.inclusive),
                None => base.clone(),
            };
            let end = match upper {
                Some(upper) => bound_key(base, table, upper, desc, upper.inclusive),
                None => successor_or_end(&base, table),
            };
            let (start, end) = ordered(start, end);
            KeyAccess::IndexRange {
                index: index.clone(),
                start,
                end,
                index_columns: index_column_types(table, index),
            }
        }
    })
}

/// Encoded bounds of a secondary scan, shared with locking reads so their
/// intervals cover exactly the entries visited by the scan.
pub fn secondary_lock_interval(
    table: &TableDef,
    path: &AccessPath,
) -> Result<Option<(Vec<u8>, Vec<u8>, bool)>, DbError> {
    let AccessPath::IndexRange {
        prefix,
        lower,
        upper,
        ..
    } = path
    else {
        return Ok(None);
    };
    let KeyAccess::IndexRange {
        index, start, end, ..
    } = encode_access(table, path)?
    else {
        unreachable!()
    };
    // A unique single-column equality on a non-NULL value needs no gap
    // when its record exists. A missing value still requires the interval.
    let unique_point = index.unique
        && prefix.len() == index.columns.len()
        && prefix.iter().all(|value| !value.is_null())
        && lower.is_none()
        && upper.is_none();
    Ok(Some((start, end, unique_point)))
}

/// Read every row `path` selects in `partitions`, decoding only `needed_columns`
/// (the row stays full width; `None` decodes everything). Rows are not
/// filtered: a caller with a predicate applies it.
pub fn scan_table_rows(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    path: &AccessPath,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Vec<LocatedRow>, DbError> {
    if needed_columns.is_some_and(|needed| needed.len() != table.columns.len()) {
        return Err(DbError::Internal(format!(
            "projection mask width does not match table {}",
            table.qualified_name()
        )));
    }
    // Full-decode control: ignore the projection mask so scan rows decode
    // every column. This is strictly a representation change.
    let needed_columns = if instr.is_some_and(|instr| instr.controls.full_decode) {
        None
    } else {
        needed_columns
    };
    let access = encode_access(table, path)?;
    let mut out = Vec::new();
    let mut examined = 0u64;
    for partition in partitions {
        // Cancellation is polled per partition batch and per scanned row in
        // the range helpers below; a point lookup examines one key.
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let read = ScanRead {
            needed_columns,
            instr,
            cancel,
        };
        match &access {
            KeyAccess::Point { key } => {
                if let Some(instr) = instr {
                    instr.stats.count(&instr.stats.point_scans, 1);
                }
                point_row(view, partition.id, key, read, &mut out)?;
            }
            KeyAccess::Points { keys } => {
                if let Some(instr) = instr {
                    instr.stats.count(&instr.stats.point_scans, 1);
                }
                for key in keys {
                    point_row(view, partition.id, key, read, &mut out)?;
                }
            }
            KeyAccess::RowRange { start, end } => {
                if let Some(instr) = instr {
                    if matches!(path, AccessPath::Full) {
                        instr.stats.count(&instr.stats.full_scans, 1);
                    } else {
                        instr.stats.count(&instr.stats.index_scans, 1);
                    }
                }
                scan_row_range(view, partition.id, start, end, read, &mut out)?;
            }
            KeyAccess::RowRanges { ranges } => {
                for (start, end) in ranges {
                    if let Some(instr) = instr {
                        instr.stats.count(&instr.stats.index_scans, 1);
                    }
                    scan_row_range(view, partition.id, start, end, read, &mut out)?;
                }
            }
            KeyAccess::IndexRange {
                index, start, end, ..
            } => {
                if let Some(instr) = instr {
                    instr.stats.count(&instr.stats.index_scans, 1);
                }
                let range = (start.as_slice(), end.as_slice());
                scan_index_range(view, table, partition.id, index, range, read, &mut out)?;
            }
        }
    }
    Ok(out)
}

/// The row stored at `key`, if any.
fn point_row(
    view: &FrozenReadView,
    partition: PartitionId,
    key: &[u8],
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let mut decoded: Option<Vec<Value>> = None;
    let found = view.get_with(partition, key, &mut |bytes| {
        decoded = Some(decode_scanned_row(bytes, read.needed_columns, read.instr)?);
        Ok(())
    })?;
    if found && let Some(values) = decoded {
        if let Some(instr) = read.instr {
            instr.examined(1);
        }
        out.push(LocatedRow {
            partition,
            key: key.to_vec(),
            values,
        });
    }
    Ok(())
}

/// Decode/instrumentation context shared by scan loops.
#[derive(Clone, Copy)]
struct ScanRead<'a> {
    needed_columns: Option<&'a [bool]>,
    instr: Option<&'a PlanInstrumentation>,
    cancel: &'a trixdb_core::cancel::Cancel,
}

fn scan_row_range(
    view: &FrozenReadView,
    partition: PartitionId,
    start: &[u8],
    end: &[u8],
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let mut examined = 0u64;
    for (key, bytes) in view.scan(partition, start, end)? {
        examined += 1;
        if examined.is_multiple_of(256) {
            read.cancel.check()?;
        }
        out.push(LocatedRow {
            partition,
            key,
            values: decode_scanned_row(&bytes, read.needed_columns, read.instr)?,
        });
    }
    if let Some(instr) = read.instr {
        instr.examined(examined);
    }
    Ok(())
}

fn scan_index_range(
    view: &FrozenReadView,
    table: &TableDef,
    partition: PartitionId,
    index: &IndexDef,
    range: (&[u8], &[u8]),
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let index_columns = index_column_types(table, index);
    // Covering reconstruction in the eager path exactly as in the streaming
    // scan (J1): when every needed column decodes from the index key the
    // base-row probe disappears — this path materializes join outer sides,
    // where the probe-per-entry cost dominated the whole join.
    let covering = analyze_covering(table, index, &index_columns, read.needed_columns, None);
    let column_count = table.columns.len();
    let table_id = table.id;
    let index_id = index.id;
    let needed = read.needed_columns;
    let instr = read.instr;
    let cancel = read.cancel;
    let mut examined = 0u64;
    let mut walk_error: Option<DbError> = None;
    let mut visitor = |key: &[u8], _value: &[u8]| {
        if walk_error.is_some() {
            return Ok(trixdb_storage::Visit::Stop);
        }
        let outcome = (|| -> Result<(), DbError> {
            examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            if let Some(layout) = &covering {
                let values =
                    LazyScan::decode_covering_row_impl(layout, column_count, needed, instr, key)?;
                // Mutation consumers (UPDATE/DELETE) locate rows through
                // this scan and delete by `key`, so the row key must always
                // be reconstructed. Deriving it is byte slicing plus a
                // prefix concatenation — the covering win is avoiding the
                // base-row fetch, which is unaffected.
                let suffix = index_key_pk_suffix_slice(key, table_id, index_id, &index_columns)?;
                out.push(LocatedRow {
                    partition,
                    key: row_key_for_pk_suffix(table_id, suffix),
                    values,
                });
                return Ok(());
            }
            let suffix = index_key_pk_suffix_slice(key, table_id, index_id, &index_columns)?;
            let row_key = row_key_for_pk_suffix(table_id, suffix);
            let mut decoded: Option<Vec<Value>> = None;
            view.get_with(partition, &row_key, &mut |bytes| {
                decoded = Some(decode_scanned_row(bytes, needed, instr)?);
                Ok(())
            })?;
            if let Some(values) = decoded {
                out.push(LocatedRow {
                    partition,
                    key: row_key,
                    values,
                });
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => Ok(trixdb_storage::Visit::Continue),
            Err(error) => {
                walk_error = Some(error);
                Ok(trixdb_storage::Visit::Stop)
            }
        }
    };
    view.scan_visit(partition, range.0, range.1, &mut visitor)?;
    if let Some(instr) = instr {
        instr.examined(examined);
    }
    if let Some(error) = walk_error {
        return Err(error);
    }
    Ok(())
}

/// Rows pulled per resume cycle. Bounded memory with amortized seek cost: a
/// scan re-enters the ordered store at the exclusive successor of the last
/// consumed physical key, never materializing more than one chunk. Chunks
/// grow from the first size to the maximum, so short consumers stay cheap and
/// long ones amortize the re-seek.
const FIRST_CHUNK: usize = 16;
const MAX_CHUNK: usize = 256;

enum ScanPhase {
    /// Currently draining buffered row bytes.
    Rows,
    /// Draining buffered index entries, probing one row per entry.
    IndexEntries,
    /// This partition is exhausted; advance to the next.
    PartitionDone,
}

/// A lazily streaming table scan (P3.3): rows are pulled through the storage
/// visitor in chunks of at most [`SCAN_CHUNK`], resumed by exclusive physical
/// key bounds, and decoded one at a time as downstream operators pull. A
/// `FETCH FIRST 1` pipeline therefore touches only a bounded prefix of the
/// first partition regardless of table size. State is plain data — no
/// self-referential iterators, no borrowed KV slices retained.
/// Where a covered column's bytes live inside an index key (J1).
#[derive(Debug, Clone, Copy)]
enum CoveringSource {
    /// Index column position in key order.
    Index(usize),
    /// Primary-key column position within the trailing pk suffix.
    Pk(usize),
}

/// Decode plan for a covering index probe: every scan-needed column has a
/// proven source inside the index key, so probe rows reconstruct without
/// ever visiting the base row (J1). Construction proves exactness per
/// column — exact-representation types reconstruct perfectly for any use;
/// decimal/float columns reconstruct canonically (numerically exact,
/// normalized scale) and are only covered when the planner proved the
/// column is never consumed in a representation-sensitive position.
#[derive(Debug)]
pub struct CoveringLayout {
    /// Per index-key position (in key order), the table column that position
    /// decodes into — precomputed so row decode never builds a lookup map
    /// per row (E9c). `None` positions are key components no needed column
    /// uses; they are skipped without decoding.
    index_slot_column: Vec<Option<usize>>,
    /// Per primary-key suffix position (in suffix order), the table column.
    pk_slot_column: Vec<Option<usize>>,
    /// Index column types/directions in key order, copied for decode.
    index_columns: Vec<(trixdb_core::DataType, bool)>,
    /// Primary-key column types in suffix order.
    pk_types: Vec<trixdb_core::DataType>,
    /// Byte length of the index prefix the components follow.
    prefix_len: usize,
}

/// Column types whose key encoding round-trips representation-exactly.
fn exact_reconstruction_type(data_type: &trixdb_core::DataType) -> bool {
    matches!(
        data_type,
        trixdb_core::DataType::Int64
            | trixdb_core::DataType::Timestamp { .. }
            | trixdb_core::DataType::Date
            | trixdb_core::DataType::Bool
            | trixdb_core::DataType::Varchar { .. }
            | trixdb_core::DataType::Collated { .. }
            | trixdb_core::DataType::Year
            | trixdb_core::DataType::Text(_)
            | trixdb_core::DataType::Raw { .. }
            | trixdb_core::DataType::Bytes
            | trixdb_core::DataType::Blob
            | trixdb_core::DataType::Decimal { .. }
    )
}

/// Coverage analysis for one index scan. Returns the decode layout when
/// every scan-needed column is provably reconstructable from the index key:
/// covered by the index columns or the trailing primary-key suffix, and
/// either exact-representation or planner-cleared for canonical use.
/// `output_reachable` mirrors the needed mask — `true` at a position means
/// the query consumes the column outside the scan/join machinery, where a
/// scale-shifted canonical decimal would be observable. `None` means
/// unknown, which is conservative: only exact types cover.
pub(crate) fn analyze_covering(
    table: &TableDef,
    index: &IndexDef,
    index_columns: &[(trixdb_core::DataType, bool)],
    needed_columns: Option<&[bool]>,
    output_reachable: Option<&[bool]>,
) -> Option<CoveringLayout> {
    let column_needed = |position: usize| -> bool {
        match needed_columns {
            None => true,
            Some(mask) => mask.get(position).copied().unwrap_or(false),
        }
    };
    let column_output_reachable = |position: usize| -> bool {
        match output_reachable {
            None => true,
            Some(mask) => mask.get(position).copied().unwrap_or(true),
        }
    };
    let mut entries = Vec::new();
    for position in 0..table.columns.len() {
        if !column_needed(position) {
            continue;
        }
        // Locate the column in the index key: a leading position among the
        // index columns, or a primary-key position in the suffix.
        let source = index
            .columns
            .iter()
            .position(|column| column.column_idx == position)
            .map(CoveringSource::Index)
            .or_else(|| {
                table
                    .primary_key
                    .iter()
                    .position(|pk| *pk == position)
                    .map(CoveringSource::Pk)
            })?;
        let column = &table.columns[position];
        if !column.key_holds_value() {
            return None;
        }
        let data_type = &column.data_type;
        if !exact_reconstruction_type(data_type) && column_output_reachable(position) {
            // Canonical decimal/float reconstruction is scale-shifted;
            // output-sensitive consumption forbids covering this column.
            return None;
        }
        entries.push((position, source));
    }
    let pk_types = table
        .primary_key
        .iter()
        .map(|position| table.columns[*position].key_data_type())
        .collect();
    let mut index_slot_column = vec![None; index_columns.len()];
    let mut pk_slot_column = vec![None; table.primary_key.len()];
    for (column, source) in entries {
        match source {
            CoveringSource::Index(position) => index_slot_column[position] = Some(column),
            CoveringSource::Pk(position) => pk_slot_column[position] = Some(column),
        }
    }
    Some(CoveringLayout {
        index_slot_column,
        pk_slot_column,
        index_columns: index_columns.to_vec(),
        pk_types,
        prefix_len: key_codec::index_prefix(table.id, index.id).len(),
    })
}

pub struct LazyScan {
    read: std::sync::Arc<FrozenReadView>,
    /// Shared immutable table metadata (J2): scans never mutate it, and the
    /// indexed nested loop builds one scan per probe — cloning the definition
    /// (columns, defaults, index metadata) per probe was a measurable share
    /// of per-probe cost.
    table: std::sync::Arc<TableDef>,
    /// Shared partition list plus the iteration cursor (J2): resetting the
    /// scan for the next probe key restarts at position zero instead of
    /// rebuilding the scan — the list is invariant for a scan shape.
    partition_list: std::sync::Arc<Vec<PartitionMeta>>,
    partition_pos: usize,
    /// The partition being read.
    current_partition: Option<PartitionId>,
    access: KeyAccess,
    needed_columns: Option<Vec<bool>>,
    instr: Option<std::sync::Arc<PlanInstrumentation>>,
    /// Reverse row-range scans walk each partition descending, resuming by
    /// exclusive upper bound (P3.1.3). Only the planner's ordering analysis
    /// may set this; scan order is otherwise the forward physical order.
    desc: bool,
    /// Reusable scratch holding the last visited scan key — the resume
    /// position source. Reused across chunks so resume tracking never
    /// allocates per row (P3.2 scratch reuse).
    key_scratch: Vec<u8>,
    /// Rows of the current chunk as stored, copied out of the storage
    /// visitor so its borrow ends with the visit. Each is filtered and
    /// decoded when handed out, straight into the consumer's row, whose
    /// values (and their text) the decode reuses.
    row_chunk: RawChunk,
    /// Rows the next chunk may read. Starts small so an early-stopping
    /// consumer does not pay for rows it never reads.
    chunk_limit: usize,
    /// Residual predicate evaluated by the scan itself.
    filter: Option<ScanFilter>,
    /// Whether chunk rows must carry their physical key.
    keep_keys: bool,
    /// Buffered index keys of the current chunk awaiting row probes.
    /// Index entries of the current chunk, end to end, and their spans.
    index_arena: Vec<u8>,
    index_spans: std::collections::VecDeque<(usize, usize)>,
    /// The entry being probed and its row key, kept across entries.
    index_key: Vec<u8>,
    row_key: Vec<u8>,
    /// Set when the last index scan returned fewer entries than the chunk
    /// size, proving the range is exhausted: the next refill must finish the
    /// partition instead of scanning an empty tail (one full storage scan
    /// per probe saved on point/range probes, E9c/J2).
    index_range_done: bool,
    /// Covering decode plan when every needed column reconstructs from the
    /// index key (J1) — probe rows never visit the base row at all. Shared
    /// by Arc because the indexed nested loop builds one scan per probe
    /// against an operator-invariant layout.
    covering: Option<std::sync::Arc<CoveringLayout>>,
    /// Pre-decoded covering rows of the current chunk, in scan order. These
    /// carry values directly instead of row bytes, so they drain ahead of
    /// the byte-oriented row chunk (the phases never mix within a scan).
    covering_rows: std::collections::VecDeque<(Vec<u8>, Vec<Value>)>,
    /// Exclusive resume position: for forward scans the inclusive scan
    /// start of the next chunk, for reverse scans the exclusive upper
    /// bound of the next chunk.
    resume: Option<Vec<u8>>,
    /// Range start of the current partition scan (reverse iteration needs
    /// both bounds; forward scans rebuild it into `resume` anyway).
    range_start: Option<Vec<u8>>,
    /// Range end of the current partition scan.
    range_end: Vec<u8>,
    range_pos: usize,
    /// The resume buffer while no resume position is set, kept for reuse.
    resume_spare: Vec<u8>,
    phase: ScanPhase,
    point_done: bool,
}

/// A byte range of a [`RawChunk`]'s buffer.
type Span = (usize, usize);

/// Stored rows end to end in one reused buffer. A row larger than the
/// read-ahead is not copied: only its key is kept, and it is read again when
/// handed out, so a large value is never held twice.
#[derive(Default)]
struct RawChunk {
    bytes: Vec<u8>,
    /// Per row, its key's span, its stored bytes' span, and whether those
    /// bytes were left in storage.
    rows: std::collections::VecDeque<(Span, Span, bool)>,
}

enum ChunkEntry<'a> {
    Stored { key: &'a [u8], row: &'a [u8] },
    Deferred { key: &'a [u8] },
}

impl RawChunk {
    fn start(&mut self) {
        if self.rows.is_empty() {
            self.bytes.clear();
        }
    }

    fn push(&mut self, key: Option<&[u8]>, row: &[u8]) {
        self.start();
        let key_start = self.bytes.len();
        if let Some(key) = key {
            self.bytes.extend_from_slice(key);
        }
        let row_start = self.bytes.len();
        self.bytes.extend_from_slice(row);
        self.rows
            .push_back(((key_start, row_start), (row_start, self.bytes.len()), false));
    }

    fn push_deferred(&mut self, key: &[u8]) {
        self.start();
        let key_start = self.bytes.len();
        self.bytes.extend_from_slice(key);
        let end = self.bytes.len();
        self.rows.push_back(((key_start, end), (end, end), true));
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    fn discard(&mut self, count: u64) -> u64 {
        let n = count.min(self.rows.len() as u64) as usize;
        self.rows.drain(..n);
        n as u64
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.bytes.clear();
    }

    /// The next row; its spans stay readable until the next push.
    fn pop(&mut self) -> Option<ChunkEntry<'_>> {
        let (key, row, deferred) = self.rows.pop_front()?;
        let key = &self.bytes[key.0..key.1];
        Some(if deferred {
            ChunkEntry::Deferred { key }
        } else {
            ChunkEntry::Stored {
                key,
                row: &self.bytes[row.0..row.1],
            }
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RawSlicePred {
    AlwaysFalse,
    IsNull {
        col: usize,
        negated: bool,
    },
    Int64 {
        col: usize,
        op: CompareOp,
        rhs: i64,
    },
    Timestamp {
        col: usize,
        op: CompareOp,
        rhs: i64,
    },
    Varchar {
        col: usize,
        op: CompareOp,
        rhs: String,
    },
    Bool {
        col: usize,
        op: CompareOp,
        rhs: bool,
    },
    Float64 {
        col: usize,
        op: CompareOp,
        rhs: f64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RawEvalResult {
    Accept,
    Reject,
    Fallback,
}

fn compile_raw_preds(expr: &BoundExpr) -> Option<Vec<RawSlicePred>> {
    fn flip_op(op: &trixdb_ir::BinaryOp) -> Option<CompareOp> {
        op.comparison().map(CompareOp::flip)
    }
    fn norm_op(op: &trixdb_ir::BinaryOp) -> Option<CompareOp> {
        op.comparison()
    }
    fn push_cmp(
        col: usize,
        ty: &DataType,
        op: CompareOp,
        val: &Value,
        out: &mut Vec<RawSlicePred>,
    ) -> bool {
        match (ty, val) {
            (_, Value::Null) => {
                out.push(RawSlicePred::AlwaysFalse);
                true
            }
            (DataType::Int64, Value::Int64(rhs)) => {
                out.push(RawSlicePred::Int64 { col, op, rhs: *rhs });
                true
            }
            (DataType::Timestamp { .. } | DataType::Date, Value::Timestamp(rhs)) => {
                out.push(RawSlicePred::Timestamp { col, op, rhs: *rhs });
                true
            }
            (DataType::Varchar { .. } | DataType::Text(_), Value::Varchar(rhs)) => {
                out.push(RawSlicePred::Varchar {
                    col,
                    op,
                    rhs: rhs.clone(),
                });
                true
            }
            (DataType::Bool, Value::Bool(rhs)) => {
                out.push(RawSlicePred::Bool { col, op, rhs: *rhs });
                true
            }
            (DataType::Float64, Value::Float64(rhs)) if rhs.is_finite() => {
                out.push(RawSlicePred::Float64 { col, op, rhs: *rhs });
                true
            }
            _ => false,
        }
    }
    fn collect(e: ExprRef<'_>, out: &mut Vec<RawSlicePred>) -> bool {
        match e.node() {
            ExprKind::Binary {
                left,
                op: trixdb_ir::BinaryOp::And,
                right,
            } => collect(left, out) && collect(right, out),
            ExprKind::IsNull { expr, negated } => {
                if let ExprKind::Column { index, .. } = expr.node() {
                    out.push(RawSlicePred::IsNull {
                        col: *index,
                        negated: *negated,
                    });
                    true
                } else {
                    false
                }
            }
            ExprKind::Binary { left, op, right } => match (left.node(), right.node()) {
                (
                    ExprKind::Column {
                        index, data_type, ..
                    },
                    ExprKind::Literal(val),
                ) => {
                    let Some(raw_op) = norm_op(op) else {
                        return false;
                    };
                    push_cmp(*index, data_type, raw_op, val, out)
                }
                (
                    ExprKind::Literal(val),
                    ExprKind::Column {
                        index, data_type, ..
                    },
                ) => {
                    let Some(raw_op) = flip_op(op) else {
                        return false;
                    };
                    push_cmp(*index, data_type, raw_op, val, out)
                }
                _ => false,
            },
            ExprKind::Between {
                expr,
                negated: false,
                low,
                high,
            } => {
                if let (
                    ExprKind::Column {
                        index, data_type, ..
                    },
                    ExprKind::Literal(lo),
                    ExprKind::Literal(hi),
                ) = (expr.node(), low.node(), high.node())
                {
                    push_cmp(*index, data_type, CompareOp::GtEq, lo, out)
                        && push_cmp(*index, data_type, CompareOp::LtEq, hi, out)
                } else {
                    false
                }
            }
            _ => false,
        }
    }
    let mut out = Vec::new();
    if collect(expr.as_ref(), &mut out) && !out.is_empty() {
        Some(out)
    } else {
        None
    }
}

#[inline]
pub(crate) fn eval_raw_preds(
    raw: &key_codec::RawV2Row<'_>,
    preds: &[RawSlicePred],
) -> Result<RawEvalResult, DbError> {
    use key_codec::RawCol;
    for pred in preds {
        let passed = match pred {
            RawSlicePred::AlwaysFalse => false,
            RawSlicePred::IsNull { col, negated } => raw.col_is_null(*col)? != *negated,
            RawSlicePred::Int64 { col, op, rhs } => match raw.col_i64(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.holds(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Timestamp { col, op, rhs } => match raw.col_timestamp(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.holds(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Varchar { col, op, rhs } => match raw.col_str(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.holds(v.cmp(rhs.as_str())),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Bool { col, op, rhs } => match raw.col_bool(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.holds(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Float64 { col, op, rhs } => match raw.col_f64(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => match v.partial_cmp(rhs) {
                    Some(ord) => op.holds(ord),
                    None => return Ok(RawEvalResult::Fallback),
                },
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
        };
        if !passed {
            return Ok(RawEvalResult::Reject);
        }
    }
    Ok(RawEvalResult::Accept)
}

/// A predicate the scan applies while reading: rows it rejects are decoded
/// only as far as the columns the predicate reads, into a reused buffer.
struct ScanFilter {
    predicate: BoundExpr,
    raw_preds: Option<Vec<RawSlicePred>>,
    mask: Vec<bool>,
    /// Whether the columns in `mask` are every column the query needs, so an
    /// accepted row needs no second decode.
    complete: bool,
    cancel: trixdb_core::cancel::Cancel,
    scratch: trixdb_core::Row,
    examined: u64,
}

impl ScanFilter {
    fn new(
        predicate: BoundExpr,
        width: usize,
        needed_columns: Option<&[bool]>,
        cancel: trixdb_core::cancel::Cancel,
    ) -> Self {
        let mut referenced = Vec::new();
        trixdb_ir::expr::collect_expr_columns(&predicate, &mut referenced);
        let mut mask = vec![false; width];
        for column in referenced {
            if let Some(slot) = mask.get_mut(column) {
                *slot = true;
            }
        }
        let complete = needed_columns.is_some_and(|needed| {
            needed
                .iter()
                .zip(&mask)
                .all(|(needed, have)| !needed || *have)
        });
        let raw_preds = compile_raw_preds(&predicate);
        Self {
            predicate,
            raw_preds,
            mask,
            complete,
            cancel,
            scratch: trixdb_core::Row::new(Vec::new()),
            examined: 0,
        }
    }

    fn poll(&mut self) -> Result<(), DbError> {
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        Ok(())
    }

    fn accepts_row(&self, row: &trixdb_core::Row) -> Result<bool, DbError> {
        Ok(self.predicate.eval(row)?.truthy() == Some(true))
    }

    fn accepts_values(&mut self, values: &mut Vec<Value>) -> Result<bool, DbError> {
        self.poll()?;
        let row = trixdb_core::Row::new(std::mem::take(values));
        let accepted = self.accepts_row(&row);
        *values = row.values;
        accepted
    }
}

/// Apply the filter and decode an accepted row into `out`.
fn decode_accepted(
    filter: Option<&mut ScanFilter>,
    bytes: &[u8],
    needed: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    out: &mut Vec<Value>,
) -> Result<bool, DbError> {
    if let Some(filter) = filter {
        if instr.is_some_and(|instr| instr.controls.full_decode) {
            decode_scanned_row_into(bytes, None, instr, out)?;
            return filter.accepts_values(out);
        }
        filter.poll()?;
        if let Some(raw_preds) = &filter.raw_preds
            && let Some(raw_row) = key_codec::RawV2Row::parse(bytes)?
        {
            match eval_raw_preds(&raw_row, raw_preds)? {
                RawEvalResult::Reject => {
                    trixdb_core::stage::count(trixdb_core::stage::Counter::RawPredicateFailed, 1);
                    if let Some(instr) = instr {
                        instr.stats.count(&instr.stats.projected_row_decodes, 1);
                    }
                    return Ok(false);
                }
                RawEvalResult::Accept => {
                    trixdb_core::stage::count(trixdb_core::stage::Counter::RawPredicatePassed, 1);
                    if let Some(instr) = instr {
                        if needed.is_some() {
                            instr.stats.count(&instr.stats.projected_row_decodes, 1);
                        } else {
                            instr.stats.count(&instr.stats.full_row_decodes, 1);
                        }
                    }
                    raw_row.decode_into(needed, out)?;
                    #[cfg(feature = "test-support")]
                    if let Some(needed_slice) = needed
                        && instr.is_some_and(|i| i.controls.poison_decode)
                    {
                        for (value, is_needed) in out.iter_mut().zip(needed_slice.iter().copied()) {
                            if !is_needed {
                                *value = Value::Bytes(
                                    trixdb_rowstore::encode::OMITTED_SLOT_POISON.to_vec(),
                                );
                            }
                        }
                    }
                    return Ok(true);
                }
                RawEvalResult::Fallback => {}
            }
        }
        key_codec::decode_row_projected_reuse(bytes, &filter.mask, &mut filter.scratch.values)?;
        if !filter.accepts_row(&filter.scratch)? {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.projected_row_decodes, 1);
            }
            return Ok(false);
        }
        if filter.complete {
            out.clone_from(&filter.scratch.values);
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.projected_row_decodes, 1);
            }
            return Ok(true);
        }
        if !instr.is_some_and(|i| i.controls.poison_decode)
            && key_codec::decode_row_v2_complement_into(
                bytes,
                needed,
                &filter.mask,
                &filter.scratch.values,
                out,
            )?
        {
            if let Some(instr) = instr {
                if needed.is_some() {
                    instr.stats.count(&instr.stats.projected_row_decodes, 1);
                } else {
                    instr.stats.count(&instr.stats.full_row_decodes, 1);
                }
            }
            return Ok(true);
        }
    }
    decode_scanned_row_into(bytes, needed, instr, out)?;
    Ok(true)
}

/// The unique key a [`UniqueProbe`] looks rows up by.
#[derive(Clone)]
pub enum UniqueKey {
    Primary,
    Index(IndexDef),
}

/// Point lookups of one unpartitioned table by a unique key, without building
/// a predicate or a scan per key.
pub struct UniqueProbe {
    read: std::sync::Arc<FrozenReadView>,
    table: std::sync::Arc<TableDef>,
    key: UniqueKey,
    partition: PartitionId,
    needed_columns: Option<Vec<bool>>,
    filter: Option<ScanFilter>,
    instr: Option<std::sync::Arc<PlanInstrumentation>>,
}

impl UniqueProbe {
    pub fn new(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        key: UniqueKey,
        partition: PartitionId,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
    ) -> Self {
        let needed_columns =
            needed_columns.filter(|_| !instr.as_ref().is_some_and(|i| i.controls.full_decode));
        Self {
            read,
            table,
            key,
            partition,
            needed_columns,
            filter: None,
            instr,
        }
    }

    /// Drop probed rows `predicate` (bound over this table) does not accept.
    pub fn push_filter(&mut self, predicate: BoundExpr, cancel: trixdb_core::cancel::Cancel) {
        self.filter = Some(ScanFilter::new(
            predicate,
            self.table.columns.len(),
            self.needed_columns.as_deref(),
            cancel,
        ));
    }

    /// Encode the lookup key for `values` (one per key column) into `out`.
    /// False when some value equals no stored value: NULL, or not exactly
    /// representable in the column's type.
    pub(crate) fn encode(&self, values: &[&Value], out: &mut Vec<u8>) -> bool {
        out.clear();
        let columns: &[trixdb_catalog::IndexColumnDef] = match &self.key {
            UniqueKey::Primary => {
                out.extend_from_slice(&self.table.id.to_be_bytes());
                out.push(key_codec::KIND_ROW);
                &[]
            }
            UniqueKey::Index(index) => {
                out.extend_from_slice(&key_codec::index_prefix(self.table.id, index.id));
                &index.columns
            }
        };
        for (position, value) in values.iter().enumerate() {
            let (column, desc) = match columns.get(position) {
                Some(column) => (column.column_idx, column.desc),
                None => (self.table.primary_key[position], false),
            };
            let column = &self.table.columns[column];
            let Some(value) = column.probe_key(value) else {
                return false;
            };
            key_codec::encode_composite_key_into(std::slice::from_ref(&value), &[desc], out);
        }
        true
    }

    /// Read the row under an encoded key into `out`; false if there is none or
    /// the filter rejects it.
    pub(crate) fn fetch(&mut self, key: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError> {
        let row_key;
        let row_key = match &self.key {
            UniqueKey::Primary => key,
            UniqueKey::Index(index) => {
                let Some(end) = key_codec::prefix_successor(key) else {
                    return Ok(false);
                };
                let mut entry = None;
                self.read
                    .scan_visit(self.partition, key, &end, &mut |found, _| {
                        entry = Some(found.to_vec());
                        Ok(trixdb_storage::Visit::Stop)
                    })?;
                let Some(entry) = entry else {
                    return Ok(false);
                };
                let index_columns = index
                    .columns
                    .iter()
                    .map(|column| {
                        (
                            self.table.columns[column.column_idx].key_data_type(),
                            column.desc,
                        )
                    })
                    .collect::<Vec<_>>();
                let suffix =
                    index_key_pk_suffix_slice(&entry, self.table.id, index.id, &index_columns)?;
                row_key = row_key_for_pk_suffix(self.table.id, suffix);
                &row_key
            }
        };
        let mut accepted = false;
        self.read.get_with(self.partition, row_key, &mut |bytes| {
            accepted = decode_accepted(
                self.filter.as_mut(),
                bytes,
                self.needed_columns.as_deref(),
                self.instr.as_deref(),
                out,
            )?;
            Ok(())
        })?;
        Ok(accepted)
    }
}

impl LazyScan {
    /// Have the scan drop rows `predicate` does not accept. The predicate is
    /// bound over this table's columns and must not need anything beyond the
    /// row (no subqueries or sequences). Adds to any predicate already set.
    pub fn push_filter(&mut self, predicate: BoundExpr, cancel: trixdb_core::cancel::Cancel) {
        let predicate = match self.filter.take() {
            Some(filter) => {
                BoundExpr::binary(filter.predicate, trixdb_ir::BinaryOp::And, predicate)
            }
            None => predicate,
        };
        self.filter = Some(ScanFilter::new(
            predicate,
            self.table.columns.len(),
            self.needed_columns.as_deref(),
            cancel,
        ));
    }

    fn has_filter(&self) -> bool {
        self.filter.is_some()
    }

    /// A scan of the keys `path` selects. `reverse` walks each partition
    /// descending; a point lookup ignores it. `output_reachable` mirrors the
    /// needed mask and permits canonical covering decode.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        path: &AccessPath,
        reverse: bool,
        needed_columns: Option<Vec<bool>>,
        output_reachable: Option<&[bool]>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
    ) -> Result<Self, DbError> {
        // Full-decode control: ignore the projection mask so scan rows
        // decode every column, a representation-only override.
        let needed_columns =
            needed_columns.filter(|_| !instr.as_ref().is_some_and(|i| i.controls.full_decode));
        let access = encode_access(&table, path)?;
        let covering = match &access {
            KeyAccess::IndexRange {
                index,
                index_columns,
                ..
            } => analyze_covering(
                &table,
                index,
                index_columns,
                needed_columns.as_deref(),
                output_reachable,
            )
            .map(std::sync::Arc::new),
            _ => None,
        };
        Ok(Self::from_access(
            read,
            table,
            partitions,
            access,
            reverse,
            needed_columns,
            instr,
            covering,
        ))
    }

    /// A scan over an encoded access with its covering plan, counted once.
    /// `needed_columns` already reflects the full-decode control.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_access(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        access: KeyAccess,
        reverse: bool,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
        covering: Option<std::sync::Arc<CoveringLayout>>,
    ) -> Self {
        if let Some(instr) = instr.as_deref() {
            match &access {
                KeyAccess::Point { .. } | KeyAccess::Points { .. } => {
                    instr.stats.count(&instr.stats.point_scans, 1)
                }
                KeyAccess::RowRange { start, end } => {
                    let is_full = *start == key_codec::row_prefix(table.id)
                        && *end == key_codec::row_prefix_end(table.id);
                    if is_full {
                        instr.stats.count(&instr.stats.full_scans, 1);
                    } else {
                        instr.stats.count(&instr.stats.index_scans, 1);
                    }
                }
                KeyAccess::RowRanges { .. } | KeyAccess::IndexRange { .. } => {
                    instr.stats.count(&instr.stats.index_scans, 1)
                }
            }
            if covering.is_some() {
                instr.stats.count(&instr.stats.covering_index_scans, 1);
            }
        }
        Self {
            covering_rows: std::collections::VecDeque::new(),
            covering,
            read,
            table,
            partition_list: std::sync::Arc::new(partitions),
            partition_pos: 0,
            current_partition: None,
            access,
            needed_columns,
            desc: reverse,
            instr,
            key_scratch: Vec::new(),
            row_chunk: RawChunk::default(),
            chunk_limit: FIRST_CHUNK,
            filter: None,
            keep_keys: false,
            index_arena: Vec::new(),
            index_spans: std::collections::VecDeque::new(),
            index_key: Vec::new(),
            row_key: Vec::new(),
            index_range_done: false,
            resume: None,
            range_start: None,
            range_end: Vec::new(),
            range_pos: 0,
            resume_spare: Vec::new(),
            phase: ScanPhase::PartitionDone,
            point_done: false,
        }
    }

    /// Pull the next row in scan order, or `None` at end of the last
    /// partition. All storage access is chunked and resumable.
    #[doc(hidden)]
    pub fn next_row(&mut self) -> Result<Option<LocatedRow>, DbError> {
        self.keep_keys = true;
        loop {
            if let Some((key, values)) = self.covering_rows.pop_front() {
                let partition = self.current_partition.expect("active partition");
                return Ok(Some(LocatedRow {
                    partition,
                    key,
                    values,
                }));
            }
            loop {
                let mut values = Vec::new();
                let mut key = Vec::new();
                let Some(accepted) = self.next_chunk_row(&mut values, Some(&mut key))? else {
                    break;
                };
                if accepted {
                    let partition = self.current_partition.expect("active partition");
                    return Ok(Some(LocatedRow {
                        partition,
                        key,
                        values,
                    }));
                }
            }
            match self.phase {
                ScanPhase::PartitionDone => {
                    if self.next_primary_range() {
                        continue;
                    }
                    let Some(partition) = self
                        .partition_list
                        .get(self.partition_pos)
                        .map(|partition| partition.id)
                    else {
                        return Ok(None);
                    };
                    self.partition_pos += 1;
                    self.begin_partition(partition)?;
                }
                ScanPhase::Rows => {
                    self.refill_rows(0)?;
                }
                ScanPhase::IndexEntries => {
                    self.refill_index_probe()?;
                }
            }
        }
    }

    /// Scratch-reusing variant of [`LazyScan::next_row`] that decodes directly
    /// into caller-owned `out` without allocating a fresh `Vec<Value>` per row.
    pub fn next_row_into(&mut self, out: &mut Vec<Value>) -> Result<bool, DbError> {
        loop {
            if let Some((_key, values)) = self.covering_rows.pop_front() {
                out.clear();
                out.extend(values);
                return Ok(true);
            }
            while let Some(accepted) = self.next_chunk_row(out, None)? {
                if accepted {
                    return Ok(true);
                }
            }
            match self.phase {
                ScanPhase::PartitionDone => {
                    if self.next_primary_range() {
                        continue;
                    }
                    let Some(partition) = self
                        .partition_list
                        .get(self.partition_pos)
                        .map(|partition| partition.id)
                    else {
                        return Ok(false);
                    };
                    self.partition_pos += 1;
                    self.begin_partition(partition)?;
                }
                ScanPhase::Rows => {
                    self.refill_rows(0)?;
                }
                ScanPhase::IndexEntries => {
                    self.refill_index_probe()?;
                }
            }
        }
    }

    /// Consume buffered base rows without decoding them. Only called for an
    /// unfiltered row-range scan, where each visible entry is one output row.
    fn skip_unfiltered_rows(&mut self, count: u64) -> Result<u64, DbError> {
        let mut skipped = 0;
        while skipped < count {
            skipped += self.row_chunk.discard(count - skipped);
            if skipped == count {
                break;
            }
            match self.phase {
                ScanPhase::PartitionDone => {
                    if self.next_primary_range() {
                        continue;
                    }
                    let Some(partition) = self
                        .partition_list
                        .get(self.partition_pos)
                        .map(|partition| partition.id)
                    else {
                        break;
                    };
                    self.partition_pos += 1;
                    self.begin_partition(partition)?;
                }
                ScanPhase::Rows => {
                    skipped += self.refill_rows(count - skipped)?;
                }
                ScanPhase::IndexEntries => unreachable!("base row range cannot enter index scan"),
            }
        }
        Ok(skipped)
    }

    /// Advance within a partition after exhausting a disjoint primary range.
    fn next_primary_range(&mut self) -> bool {
        let KeyAccess::RowRanges { ranges } = &self.access else {
            return false;
        };
        if self.current_partition.is_none() || self.range_pos + 1 >= ranges.len() {
            return false;
        }
        self.range_pos += 1;
        let index = if self.desc {
            ranges.len() - 1 - self.range_pos
        } else {
            self.range_pos
        };
        let (start, end) = &ranges[index];
        self.range_start = Some(start.clone());
        self.range_end = end.clone();
        self.resume = Some(if self.desc {
            end.clone()
        } else {
            start.clone()
        });
        self.phase = ScanPhase::Rows;
        true
    }

    fn begin_partition(&mut self, partition: PartitionId) -> Result<(), DbError> {
        self.current_partition = Some(partition);
        self.range_pos = 0;
        self.resume = None;
        self.point_done = false;
        // Index range exhaustion is per-partition state: a partial chunk in
        // one partition says nothing about the next.
        self.index_range_done = false;
        match &self.access {
            KeyAccess::Point { .. } => {
                // The key is taken out of the access for the read and put
                // back, rather than copied.
                let KeyAccess::Point { key } = &mut self.access else {
                    unreachable!("matched a point access")
                };
                let key = std::mem::take(key);
                let partition_id = self.current_partition.expect("partition");
                let read = std::sync::Arc::clone(&self.read);
                let mut buffered: Result<(), DbError> = Ok(());
                let found = read.get_with(partition_id, &key, &mut |bytes| {
                    buffered = self.buffer_row_slice(&key, bytes);
                    Ok(())
                });
                if let KeyAccess::Point { key: slot } = &mut self.access {
                    *slot = key;
                }
                if found? {
                    buffered?;
                }
                self.phase = ScanPhase::PartitionDone;
            }
            KeyAccess::Points { .. } => {
                // As for one point, the keys are taken out for the reads and
                // put back, every partition reading the same keys.
                let KeyAccess::Points { keys } = &mut self.access else {
                    unreachable!("matched a points access")
                };
                let keys = std::mem::take(keys);
                let partition_id = self.current_partition.expect("partition");
                let read = std::sync::Arc::clone(&self.read);
                let desc = self.desc;
                let mut read_key = |key: &Vec<u8>| {
                    let mut buffered: Result<(), DbError> = Ok(());
                    let found = read.get_with(partition_id, key, &mut |bytes| {
                        buffered = self.buffer_row_slice(key, bytes);
                        Ok(())
                    })?;
                    if found { buffered } else { Ok(()) }
                };
                let result = if desc {
                    keys.iter().rev().try_for_each(&mut read_key)
                } else {
                    keys.iter().try_for_each(&mut read_key)
                };
                if let KeyAccess::Points { keys: slot } = &mut self.access {
                    *slot = keys;
                }
                result?;
                self.phase = ScanPhase::PartitionDone;
            }
            KeyAccess::RowRanges { ranges } => {
                let Some((start, end)) = (if self.desc {
                    ranges.last()
                } else {
                    ranges.first()
                }) else {
                    self.phase = ScanPhase::PartitionDone;
                    return Ok(());
                };
                self.resume = Some(if self.desc {
                    end.clone()
                } else {
                    start.clone()
                });
                self.range_start = Some(start.clone());
                self.range_end = end.clone();
                self.phase = ScanPhase::Rows;
            }
            KeyAccess::RowRange { start, end } => {
                if self.desc {
                    // Reverse chunks resume downward from the range end.
                    self.resume = Some(end.clone());
                } else {
                    self.resume = Some(start.clone());
                }
                self.range_start = Some(start.clone());
                self.range_end = end.clone();
                self.phase = ScanPhase::Rows;
            }
            KeyAccess::IndexRange { start, end, .. } => {
                let mut resume = std::mem::take(&mut self.resume_spare);
                resume.clear();
                if self.desc {
                    resume.extend_from_slice(end);
                    self.range_start = Some(start.clone());
                } else {
                    resume.extend_from_slice(start);
                }
                self.resume = Some(resume);
                self.range_end.clear();
                self.range_end.extend_from_slice(end);
                self.phase = ScanPhase::IndexEntries;
            }
        }
        Ok(())
    }

    /// Reset an exhausted index-range scan for the next probe key group
    /// (J2): same table, partitions, index and coverage — only the equality
    /// range bytes change. Every allocation the construction would make —
    /// partition list, decode layout, instrumentation wiring — survives.
    /// The scan must be fully consumed (chunks empty, iteration done); the
    /// indexed nested loop exhausts every probe before advancing groups,
    /// so this is a state reset, never a truncation.
    pub(crate) fn reset_index_range(&mut self, start: &[u8], end: &[u8]) -> Result<(), DbError> {
        let KeyAccess::IndexRange {
            start: access_start,
            end: access_end,
            ..
        } = &mut self.access
        else {
            return Err(DbError::Internal(
                "probe reuse requires an index-range scan".into(),
            ));
        };
        // Buffer reuse across probes: the scan is reset per probe group, so
        // writing the new bounds into the existing allocations keeps the
        // per-probe reset allocation-free (J2).
        access_start.clear();
        access_start.extend_from_slice(start);
        access_end.clear();
        access_end.extend_from_slice(end);
        self.restart();
        Ok(())
    }

    /// Whether this scan reads one primary key, so a probe can aim it at
    /// another with [`Self::reset_point`].
    pub(crate) fn reads_point(&self) -> bool {
        matches!(self.access, KeyAccess::Point { .. }) && self.covering.is_none()
    }

    /// Aim a point scan at the key `write` puts into its (cleared) key
    /// buffer, reusing the scan and its buffers.
    pub(crate) fn reset_point(&mut self, write: impl FnOnce(&mut Vec<u8>)) -> Result<(), DbError> {
        let KeyAccess::Point { key } = &mut self.access else {
            return Err(DbError::Internal(
                "point probe reuse requires a point scan".into(),
            ));
        };
        key.clear();
        write(key);
        // Counted as the point scan a new scan would have been.
        if let Some(instr) = self.instr.as_deref() {
            instr.stats.count(&instr.stats.point_scans, 1);
        }
        self.restart();
        Ok(())
    }

    /// Start reading the access from its first partition again.
    fn restart(&mut self) {
        self.partition_pos = 0;
        self.current_partition = None;
        self.chunk_limit = FIRST_CHUNK;
        self.row_chunk.clear();
        self.index_arena.clear();
        self.index_spans.clear();
        self.index_range_done = false;
        self.covering_rows.clear();
        if let Some(resume) = self.resume.take() {
            self.resume_spare = resume;
        }
        self.range_end.clear();
        self.range_start = None;
        self.point_done = false;
        // PartitionDone restarts iteration: the next pull opens the first
        // partition fresh, which seeds resume/range/phase from the access
        // range exactly like a newly constructed scan.
        self.phase = ScanPhase::PartitionDone;
    }

    /// Push-consumption variant of the scan (P3.2): walks every remaining
    /// row exactly once, decoding each into one caller-owned scratch buffer
    /// and invoking `sink` with the decoded values. Unlike the chunked pull
    /// path this never copies row bytes into an intermediate chunk — the
    /// decode reads the storage visitor's borrowed slices directly — and
    /// row memory is allocated once per scan instead of once per row.
    ///
    /// Contract: the scan must be unconsumed (the aggregate drain fast path
    /// is the only caller and drains fresh inputs); sink borrows the values
    /// only for the duration of the call and must clone anything it keeps.
    /// Instrumentation — decode counters, poison slots — is identical to
    /// the pull path, one decode per row either way.
    #[doc(hidden)]
    pub fn scan_each(
        &mut self,
        sink: &mut dyn FnMut(&mut trixdb_core::Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let mut row = trixdb_core::Row::new(Vec::new());
        self.scan_each_inner(&mut row, sink)
    }

    fn scan_each_inner(
        &mut self,
        row: &mut trixdb_core::Row,
        sink: &mut dyn FnMut(&mut trixdb_core::Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Access parameters are fixed for the whole scan; copy them once up
        // front so the per-partition visitors never borrow self.access while
        // self.txn is in use.
        enum AccessShape {
            Point(Vec<Vec<u8>>),
            RowRange(Vec<u8>, Vec<u8>),
            RowRanges(Vec<(Vec<u8>, Vec<u8>)>),
            IndexRange(Vec<u8>, Vec<u8>, Vec<(trixdb_core::DataType, bool)>),
        }
        let shape = match &self.access {
            KeyAccess::Point { key } => AccessShape::Point(vec![key.clone()]),
            KeyAccess::Points { keys } => AccessShape::Point(keys.clone()),
            KeyAccess::RowRange { start, end } => AccessShape::RowRange(start.clone(), end.clone()),
            KeyAccess::RowRanges { ranges } => AccessShape::RowRanges(ranges.clone()),
            KeyAccess::IndexRange {
                start,
                end,
                index_columns,
                ..
            } => AccessShape::IndexRange(start.clone(), end.clone(), index_columns.clone()),
        };
        let needed = self.needed_columns.clone();
        let instr = self.instr.clone();
        let instr_ref = instr.as_deref();
        let table_id = self.table.id;
        let desc = self.desc;
        let covering = self.covering.clone();
        let column_count = self.table.columns.len();
        let index_id = self.index_id();
        let filter = &mut self.filter;
        while let Some(partition) = self
            .partition_list
            .get(self.partition_pos)
            .map(|partition| partition.id)
        {
            self.partition_pos += 1;
            let partition_id = partition;
            match &shape {
                AccessShape::Point(keys) => {
                    for key in keys.iter() {
                        let mut accepted = false;
                        let found = self.read.get_with(partition_id, key, &mut |bytes| {
                            accepted = decode_accepted(
                                filter.as_mut(),
                                bytes,
                                needed.as_deref(),
                                instr_ref,
                                &mut row.values,
                            )?;
                            Ok(())
                        })?;
                        if found && let Some(instr) = instr_ref {
                            instr.examined(1);
                        }
                        if accepted {
                            sink(row)?;
                        }
                    }
                }
                AccessShape::RowRange(start, end) => {
                    let mut examined = 0;
                    let mut visitor = |key: &[u8], value: &[u8]| {
                        examined += 1;
                        let _ = key;
                        if decode_accepted(
                            filter.as_mut(),
                            value,
                            needed.as_deref(),
                            instr_ref,
                            &mut row.values,
                        )? {
                            sink(row)?;
                        }
                        Ok(trixdb_storage::Visit::Continue)
                    };
                    if let Some(instr) = instr_ref {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    if desc {
                        self.read
                            .scan_visit_reverse(partition_id, start, end, &mut visitor)?;
                    } else {
                        self.read
                            .scan_visit(partition_id, start, end, &mut visitor)?;
                    }
                    if let Some(instr) = instr_ref {
                        instr.examined(examined);
                    }
                }
                AccessShape::RowRanges(ranges) => {
                    let mut visit_range = |start: &[u8], end: &[u8]| -> Result<(), DbError> {
                        let mut examined = 0;
                        let mut visitor = |_: &[u8], value: &[u8]| {
                            examined += 1;
                            if decode_accepted(
                                filter.as_mut(),
                                value,
                                needed.as_deref(),
                                instr_ref,
                                &mut row.values,
                            )? {
                                sink(row)?;
                            }
                            Ok(trixdb_storage::Visit::Continue)
                        };
                        if let Some(instr) = instr_ref {
                            instr.stats.count(&instr.stats.scan_visit_calls, 1);
                        }
                        if desc {
                            self.read
                                .scan_visit_reverse(partition_id, start, end, &mut visitor)?;
                        } else {
                            self.read
                                .scan_visit(partition_id, start, end, &mut visitor)?;
                        }
                        if let Some(instr) = instr_ref {
                            instr.examined(examined);
                        }
                        Ok(())
                    };
                    if desc {
                        for (start, end) in ranges.iter().rev() {
                            visit_range(start, end)?;
                        }
                    } else {
                        for (start, end) in ranges {
                            visit_range(start, end)?;
                        }
                    }
                }
                AccessShape::IndexRange(start, end, index_columns) => {
                    let index_id = match &index_id {
                        Ok(id) => *id,
                        Err(_) => return Err(DbError::Internal("not an index scan".into())),
                    };
                    // Mirror the pull path exactly: walk index entries in
                    // index order, probe the row by its primary key, skip
                    // entries whose row is gone.
                    let mut probe_error: Option<DbError> = None;
                    if let Some(instr) = instr_ref {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    // Each entry's row key is built in one buffer, not per entry.
                    let mut row_key = Vec::new();
                    let mut examined = 0;
                    let mut visitor = |index_key: &[u8], _value: &[u8]| {
                        examined += 1;
                        if probe_error.is_some() {
                            return Ok(trixdb_storage::Visit::Stop);
                        }
                        let outcome = (|| -> Result<bool, DbError> {
                            if let Some(layout) = &covering {
                                // Covering drain (J1): the row
                                // reconstructs from the index key — no
                                // base-row probe in the hot aggregate
                                // path either.
                                let values = Self::decode_covering_row_impl(
                                    layout,
                                    column_count,
                                    needed.as_deref(),
                                    instr_ref,
                                    index_key,
                                )?;
                                row.values = values;
                                if match filter.as_mut() {
                                    Some(filter) => filter.accepts_values(&mut row.values)?,
                                    None => true,
                                } {
                                    sink(row)?;
                                }
                                return Ok(true);
                            }
                            let suffix = index_key_pk_suffix_slice(
                                index_key,
                                table_id,
                                index_id,
                                index_columns,
                            )?;
                            key_codec::row_prefix_into(table_id, &mut row_key);
                            row_key.extend_from_slice(suffix);
                            let mut accepted = false;
                            self.read.get_with(partition_id, &row_key, &mut |bytes| {
                                accepted = decode_accepted(
                                    filter.as_mut(),
                                    bytes,
                                    needed.as_deref(),
                                    instr_ref,
                                    &mut row.values,
                                )?;
                                Ok(())
                            })?;
                            if accepted {
                                sink(row)?;
                            }
                            Ok(true)
                        })();
                        match outcome {
                            Ok(_) => Ok(trixdb_storage::Visit::Continue),
                            Err(error) => {
                                probe_error = Some(error);
                                Ok(trixdb_storage::Visit::Stop)
                            }
                        }
                    };
                    if desc {
                        self.read
                            .scan_visit_reverse(partition_id, start, end, &mut visitor)?;
                    } else {
                        self.read
                            .scan_visit(partition_id, start, end, &mut visitor)?;
                    }
                    if let Some(instr) = instr_ref {
                        instr.examined(examined);
                    }
                    if let Some(error) = probe_error {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }

    /// Filter and decode the chunk's next row into `out`, with its key into
    /// `key` when given: `Some(accepted)`, or `None` once the chunk is empty.
    fn next_chunk_row(
        &mut self,
        out: &mut Vec<Value>,
        key: Option<&mut Vec<u8>>,
    ) -> Result<Option<bool>, DbError> {
        let filter = self.filter.as_mut();
        let needed = self.needed_columns.as_deref();
        let instr = self.instr.as_deref();
        let Some(entry) = self.row_chunk.pop() else {
            return Ok(None);
        };
        let row_key = match entry {
            ChunkEntry::Stored { key, .. } | ChunkEntry::Deferred { key } => key,
        };
        if let Some(out_key) = key {
            out_key.clear();
            out_key.extend_from_slice(row_key);
        }
        let accepted = match entry {
            ChunkEntry::Stored { row, .. } => decode_accepted(filter, row, needed, instr, out)?,
            ChunkEntry::Deferred { key } => {
                let partition = self.current_partition.expect("active partition");
                let mut accepted = false;
                let mut filter = filter;
                self.read.get_with(partition, key, &mut |bytes| {
                    accepted = decode_accepted(filter.as_deref_mut(), bytes, needed, instr, out)?;
                    Ok(())
                })?;
                accepted
            }
        };
        Ok(Some(accepted))
    }

    /// Return the bounds a row refill took: the fixed one to its field, the
    /// one that was the resume position to the spare buffer.
    fn give_back_bounds(&mut self, start: Vec<u8>, end: Vec<u8>) {
        if self.desc {
            self.range_start = Some(start);
            self.resume_spare = end;
        } else {
            self.range_end = end;
            self.resume_spare = start;
        }
    }

    /// Keep one fetched base row slice in the chunk.
    fn buffer_row_slice(&mut self, key: &[u8], bytes: &[u8]) -> Result<(), DbError> {
        if bytes.len() > READ_AHEAD_BYTES {
            self.row_chunk.push_deferred(key);
        } else {
            self.row_chunk.push(self.keep_keys.then_some(key), bytes);
        }
        Ok(())
    }

    /// Fill the chunk from the current row-range scan, keeping the stored rows
    /// inside the visitor. A reverse scan resumes from an EXCLUSIVE upper
    /// bound — the smallest key visited — so no key is repeated or skipped
    /// (P3.1.3); a forward scan resumes just past the largest.
    fn refill_rows(&mut self, discard: u64) -> Result<u64, DbError> {
        let partition = self.current_partition.expect("partition");
        // The bounds are taken for the visit and given back after it, so a
        // refill copies no key.
        let (start, end) = if self.desc {
            (
                self.range_start.take().expect("range start"),
                self.resume.take().expect("resume position"),
            )
        } else {
            (
                self.resume.take().expect("resume position"),
                std::mem::take(&mut self.range_end),
            )
        };
        if start >= end {
            self.give_back_bounds(start, end);
            self.phase = ScanPhase::PartitionDone;
            return Ok(0);
        }
        if self.desc
            && let Some(instr) = &self.instr
        {
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
        let limit = self.chunk_limit;
        // Discarding rows does not populate the read-ahead buffer. Grow only
        // when actually fetching rows for the consumer.
        if discard == 0 {
            self.chunk_limit = (limit * 4).min(MAX_CHUNK);
        }
        let keep_keys = self.keep_keys;
        let mut last = std::mem::take(&mut self.key_scratch);
        let mut stopped = false;
        let mut read_ahead = 0usize;
        let mut discarded = 0u64;
        let chunk = &mut self.row_chunk;
        let mut visitor = |key: &[u8], bytes: &[u8]| {
            // OFFSET can discard visible rows without copying or decoding their
            // payloads. Save only the last key to resume the same ordered scan.
            if discarded < discard {
                discarded += 1;
                if discarded == discard {
                    last.clear();
                    last.extend_from_slice(key);
                    stopped = true;
                    return Ok(trixdb_storage::Visit::Stop);
                }
                return Ok(trixdb_storage::Visit::Continue);
            }
            if bytes.len() > READ_AHEAD_BYTES {
                chunk.push_deferred(key);
            } else {
                chunk.push(keep_keys.then_some(key), bytes);
            }
            read_ahead = read_ahead.saturating_add(bytes.len());
            if chunk.len() >= limit || read_ahead >= READ_AHEAD_BYTES {
                last.clear();
                last.extend_from_slice(key);
                stopped = true;
                return Ok(trixdb_storage::Visit::Stop);
            }
            Ok(trixdb_storage::Visit::Continue)
        };
        if self.desc {
            self.read
                .scan_visit_reverse(partition, &start, &end, &mut visitor)?;
        } else {
            self.read
                .scan_visit(partition, &start, &end, &mut visitor)?;
        }
        self.give_back_bounds(start, end);
        if stopped {
            let mut next = std::mem::take(&mut self.resume_spare);
            next.clear();
            next.extend_from_slice(&last);
            if !self.desc {
                // Exclusive resume: key + zero byte skips exactly this key.
                next.push(0);
            }
            self.resume = Some(next);
        } else {
            self.phase = ScanPhase::PartitionDone;
        }
        self.key_scratch = last;
        if let Some(instr) = &self.instr {
            instr.examined(self.row_chunk.len() as u64 + discarded);
            instr
                .stats
                .count(&instr.stats.scan_buffered_rows, self.row_chunk.len() as u64);
        }
        Ok(discarded)
    }

    /// Probe rows for buffered index entries, refilling the entry chunk when
    /// it runs dry. Each entry maps to at most one base row; missing rows
    /// are skipped exactly as the eager scan skips them.
    /// Reconstruct one probe row from its index key under the covering
    /// layout. The row shape mirrors the projected base decode exactly:
    /// every-needed-column-empty yields no values at all, otherwise a
    /// full-length vector with `Null` in positions no consumer reads.
    /// Decode failures are storage corruption and propagate — the base
    /// probe path fails on the same malformed keys.
    fn decode_covering_row(&mut self, index_key: &[u8]) -> Result<Vec<Value>, DbError> {
        let Some(layout) = &self.covering else {
            return Err(DbError::Internal("covering decode without layout".into()));
        };
        Self::decode_covering_row_impl(
            layout,
            self.table.columns.len(),
            self.needed_columns.as_deref(),
            self.instr.as_deref(),
            index_key,
        )
    }

    /// Free-form covering decode shared by the pull and drain paths: the
    /// drain visitor cannot borrow the scan while storage holds it, so the
    /// pieces it needs arrive as parameters.
    fn decode_covering_row_impl(
        layout: &CoveringLayout,
        column_count: usize,
        needed_columns: Option<&[bool]>,
        instr: Option<&PlanInstrumentation>,
        index_key: &[u8],
    ) -> Result<Vec<Value>, DbError> {
        if let Some(needed) = needed_columns
            && !needed.iter().any(|needed| *needed)
        {
            return Ok(Vec::new());
        }
        let mut values = vec![Value::Null; column_count];
        let mut pos = layout.prefix_len;
        // Walk the key in physical order once: index columns in key order,
        // then the primary-key suffix columns in their order. Positions the
        // layout does not need are skipped without decoding; dispatch is the
        // precomputed flat slot maps — no per-row lookup construction.
        for (position, (data_type, desc)) in layout.index_columns.iter().enumerate() {
            let (value, next) = trixdb_rowstore::keyutil::decode_canonical_key_component(
                index_key, pos, data_type, *desc,
            )?;
            if let Some(column) = layout.index_slot_column[position] {
                values[column] = value;
            }
            pos = next;
        }
        for (position, data_type) in layout.pk_types.iter().enumerate() {
            // The suffix encodes ascending regardless of index column
            // directions — the pk key order is the row key order.
            let (value, next) = trixdb_rowstore::keyutil::decode_canonical_key_component(
                index_key, pos, data_type, false,
            )?;
            if let Some(column) = layout.pk_slot_column[position] {
                values[column] = value;
            }
            pos = next;
        }
        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.projected_row_decodes, 1);
        }
        Ok(values)
    }

    fn refill_index_probe(&mut self) -> Result<(), DbError> {
        loop {
            if let Some((entry_start, entry_end)) = self.index_spans.pop_front() {
                // The entry is copied out of the chunk into a buffer the scan
                // keeps, and the row key is built in another: probing an
                // entry allocates nothing. Both go back before any exit.
                let mut index_key = std::mem::take(&mut self.index_key);
                index_key.clear();
                index_key.extend_from_slice(&self.index_arena[entry_start..entry_end]);
                let mut row_key = std::mem::take(&mut self.row_key);
                let outcome = self.probe_index_entry(&index_key, &mut row_key);
                // Record resume progress by the consumed index key. A reverse
                // scan resumes from the key itself, its exclusive upper bound.
                let spare = &mut self.resume_spare;
                let resume = self.resume.get_or_insert_with(|| std::mem::take(spare));
                resume.clear();
                resume.extend_from_slice(&index_key);
                if !self.desc {
                    resume.push(0);
                }
                self.index_key = index_key;
                self.row_key = row_key;
                if outcome? {
                    return Ok(());
                }
                continue;
            }
            // Refill the index entry chunk — unless the previous scan
            // already proved the range exhausted by returning a partial
            // chunk, in which case no empty tail scan is needed.
            if self.index_range_done {
                self.phase = ScanPhase::PartitionDone;
                return Ok(());
            }
            let partition = self.current_partition.expect("partition");
            // Take the resume buffer rather than cloning it: the scan only
            // borrows the bounds for the duration of the visit, and the
            // per-entry progress update reassigns `resume` anyway — so the
            // clone was one allocation per probe for no benefit (J2).
            let (start, end) = if self.desc {
                (
                    self.range_start.clone().expect("range start"),
                    self.resume.take().expect("resume position"),
                )
            } else {
                (
                    self.resume.take().expect("resume position"),
                    std::mem::take(&mut self.range_end),
                )
            };
            if start >= end {
                if !self.desc {
                    self.range_end = end;
                }
                self.phase = ScanPhase::PartitionDone;
                return Ok(());
            }
            let limit = self.chunk_limit;
            self.chunk_limit = (limit * 4).min(MAX_CHUNK);
            let mut count = 0usize;
            // Entries are laid end to end in one buffer the scan reuses.
            let mut arena = std::mem::take(&mut self.index_arena);
            let mut spans = std::mem::take(&mut self.index_spans);
            arena.clear();
            spans.clear();
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let mut visitor = |key: &[u8], _value: &[u8]| {
                let at = arena.len();
                arena.extend_from_slice(key);
                spans.push_back((at, arena.len()));
                count += 1;
                if count >= limit {
                    Ok(trixdb_storage::Visit::Stop)
                } else {
                    Ok(trixdb_storage::Visit::Continue)
                }
            };
            let scan_outcome = if self.desc {
                self.read
                    .scan_visit_reverse(partition, &start, &end, &mut visitor)
            } else {
                self.read.scan_visit(partition, &start, &end, &mut visitor)
            };
            // The bound taken from `resume` goes back for reuse.
            if self.desc {
                self.resume_spare = end;
            } else {
                self.range_end = end;
                self.resume_spare = start;
            }
            let found = !spans.is_empty();
            self.index_arena = arena;
            self.index_spans = spans;
            scan_outcome?;
            if let Some(instr) = &self.instr {
                instr.examined(count as u64);
            }
            if count < limit {
                self.index_range_done = true;
            }
            if !found {
                self.phase = ScanPhase::PartitionDone;
                return Ok(());
            }
            // Termination: consumed entries advance the resume position past
            // themselves; a partial chunk means the range is exhausted, so
            // the next refill finishes the partition without scanning.
        }
    }

    /// Read the row of one index entry into the chunk. `true` when a row was
    /// buffered.
    fn probe_index_entry(
        &mut self,
        index_key: &[u8],
        row_key: &mut Vec<u8>,
    ) -> Result<bool, DbError> {
        let KeyAccess::IndexRange { index_columns, .. } = &self.access else {
            return Err(DbError::Internal(
                "index scan phase without index access".into(),
            ));
        };
        let suffix =
            index_key_pk_suffix_slice(index_key, self.table.id, self.index_id()?, index_columns)?;
        key_codec::row_prefix_into(self.table.id, row_key);
        row_key.extend_from_slice(suffix);
        if self.covering.is_some() {
            // Covering probe (J1): the row reconstructs from the index key
            // itself — no base-row visit, no row-bytes copy, no payload
            // decode. Index entries are written in the same commit as their
            // base rows, so snapshot visibility is identical either way.
            let mut values =
                trixdb_storage::profile::timed(trixdb_storage::profile::Phase::KeyDecode, || {
                    self.decode_covering_row(index_key)
                })?;
            if let Some(filter) = self.filter.as_mut()
                && !filter.accepts_values(&mut values)?
            {
                return Ok(false);
            }
            self.covering_rows.push_back((row_key.clone(), values));
            return Ok(true);
        }
        let partition = self.current_partition.expect("partition");
        let read = std::sync::Arc::clone(&self.read);
        let mut buffered = false;
        let mut buf_err: Result<(), DbError> = Ok(());
        let found =
            trixdb_storage::profile::timed(trixdb_storage::profile::Phase::BaseGet, || {
                read.get_with(partition, row_key, &mut |bytes| {
                    let len_before = self.row_chunk.len();
                    buf_err = self.buffer_row_slice(row_key, bytes);
                    buffered = self.row_chunk.len() > len_before;
                    Ok(())
                })
            })?;
        if found {
            buf_err?;
        }
        Ok(found && buffered)
    }

    /// Count exactly the rows this scan would yield, without decoding any
    /// of them (J2 scan count). Visibility is identical to row production
    /// because the same merged-view ranges are counted. Index entries commit
    /// atomically with their base rows, so their count needs no base-row probe.
    fn count_rows_exact(&mut self, cancel: &trixdb_core::cancel::Cancel) -> Result<u64, DbError> {
        enum AccessShape {
            Point(Vec<Vec<u8>>),
            RowRange(Vec<u8>, Vec<u8>),
            RowRanges(Vec<(Vec<u8>, Vec<u8>)>),
            IndexRange(Vec<u8>, Vec<u8>),
        }
        let shape = match &self.access {
            KeyAccess::Point { key } => AccessShape::Point(vec![key.clone()]),
            KeyAccess::Points { keys } => AccessShape::Point(keys.clone()),
            KeyAccess::RowRange { start, end } => AccessShape::RowRange(start.clone(), end.clone()),
            KeyAccess::RowRanges { ranges } => AccessShape::RowRanges(ranges.clone()),
            KeyAccess::IndexRange { start, end, .. } => {
                AccessShape::IndexRange(start.clone(), end.clone())
            }
        };
        let instr = self.instr.clone();
        let mut total: u64 = 0;
        while let Some(partition) = self
            .partition_list
            .get(self.partition_pos)
            .map(|partition| partition.id)
        {
            self.partition_pos += 1;
            let partition_id = partition;
            match &shape {
                AccessShape::Point(keys) => {
                    for (i, key) in keys.iter().enumerate() {
                        if i.is_multiple_of(256) {
                            cancel.check()?;
                        }
                        if self.read.get(partition_id, key)?.is_some() {
                            total += 1;
                        }
                    }
                }
                AccessShape::RowRanges(ranges) => {
                    for (start, end) in ranges {
                        if let Some(instr) = instr.as_deref() {
                            instr.stats.count(&instr.stats.scan_visit_calls, 1);
                        }
                        total += self.read.count_range(partition_id, start, end, cancel)?;
                    }
                }
                AccessShape::RowRange(start, end) | AccessShape::IndexRange(start, end) => {
                    // Index entries and their base rows are committed atomically.
                    // Counting either range therefore needs only visible keys.
                    if let Some(instr) = instr.as_deref() {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    total += self.read.count_range(partition_id, start, end, cancel)?;
                }
            }
        }
        Ok(total)
    }

    /// Whether this scan walks secondary index `id`.
    pub(crate) fn walks_index(&self, id: u32) -> bool {
        matches!(&self.access, KeyAccess::IndexRange { index, .. } if index.id == id)
    }

    fn index_id(&self) -> Result<u32, DbError> {
        match &self.access {
            KeyAccess::IndexRange { index, .. } => Ok(index.id),
            _ => Err(DbError::Internal("not an index scan".into())),
        }
    }
}

impl crate::volcano::UniqueLookup for UniqueProbe {
    fn encode_key(&self, values: &[&Value], out: &mut Vec<u8>) -> bool {
        UniqueProbe::encode(self, values, out)
    }

    fn fetch_row(&mut self, key: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError> {
        UniqueProbe::fetch(self, key, out)
    }
}

/// Executor adapter over [`LazyScan`] (P3.3): yields decoded rows in scan
/// order with the table's schema. Pulling one row never materializes more
/// than a bounded chunk of the range behind it.
pub struct ScanExec {
    scan: LazyScan,
    schema: std::sync::Arc<[trixdb_core::ColumnMeta]>,
    cancel: trixdb_core::cancel::Cancel,
    examined: u64,
}

impl ScanExec {
    pub fn new(
        scan: LazyScan,
        schema: impl Into<std::sync::Arc<[trixdb_core::ColumnMeta]>>,
        cancel: trixdb_core::cancel::Cancel,
    ) -> Self {
        Self {
            scan,
            schema: schema.into(),
            cancel,
            examined: 0,
        }
    }
}

impl Executor for ScanExec {
    fn schema(&self) -> &[trixdb_core::ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        // Cancellation is polled at least every 256 examined rows, counting
        // every consumed input row — including ones a parent filter will
        // drop, since the scan itself does the examining here.
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        self.scan.next_row_into(out.values_mut())
    }

    fn skip_rows(&mut self, count: u64) -> Result<Option<u64>, DbError> {
        if self.scan.has_filter() || !matches!(self.scan.access, KeyAccess::RowRange { .. }) {
            return Ok(None);
        }
        let mut skipped = 0;
        while skipped < count {
            // Keep cancellation polling bounded just as in the pull path.
            let batch = (count - skipped).min(256 - self.examined % 256);
            let n = self.scan.skip_unfiltered_rows(batch)?;
            self.examined += n;
            skipped += n;
            if self.examined.is_multiple_of(256) {
                self.cancel.check()?;
            }
            if n < batch {
                break;
            }
        }
        Ok(Some(skipped))
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut trixdb_core::Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Scratch-reusing push walk (P3.2): one row buffer for the whole
        // scan — no per-row allocation, no chunked intermediate copies, no
        // per-row virtual dispatch layers. Cancellation counting is
        // identical to the pull path: every examined row, checked every 256.
        let mut examined = self.examined;
        let cancel = self.cancel.clone();
        self.scan.scan_each(&mut |row: &mut trixdb_core::Row| {
            examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            sink(row)
        })?;
        self.examined = examined;
        Ok(())
    }

    /// Scan output counting needs no decode at all (J2): rows the scan
    /// yields are exactly the visible entries in its ranges — the scan
    /// count walks them with the same visitors and visibility, counting
    /// instead of materializing. Predicates the range does not enforce
    /// never reach this operator as residuals — the planner keeps those in
    /// a filter above, which does not forward the count.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        if self.scan.has_filter() {
            return Ok(None);
        }
        let count = self.scan.count_rows_exact(&self.cancel)?;
        self.examined = self.examined.saturating_add(count);
        self.cancel.check()?;
        Ok(Some(count))
    }
}
