//! Table row access paths, partition routing, and secondary-index access.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use trixdb_core::{DataType, DbError, PartitionId, PartitionMeta, Value};
use trixdb_storage::key_codec;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::catalog::{
    Catalog, IndexDef, TableDef, allocate_counter_range, commit_metadata_mutation,
    delete_partition_metadata, persist_partition, scan_partitions, scan_partitions_visible,
    write_partition_bucket_guard,
};
use crate::controls::PlanInstrumentation;
use crate::expr::BoundExpr;
use crate::keyutil::{
    decode_exact_key_component, index_key_pk_suffix, partitioned_primary_key_guard_key,
    row_key_for_pk_suffix, unique_index_guard_key,
};
use crate::partition::{
    CompareOp, TimestampComparison, anchored_bucket_bounds, bounds_from_comparisons,
    partition_name, prune_partitions,
};
use crate::values::coerce_value;

#[derive(Debug, Clone)]
pub struct LocatedRow {
    pub partition: PartitionId,
    pub key: Vec<u8>,
    pub values: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeOp {
    Eq,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Default)]
pub(crate) struct PredicateAnalysis {
    equalities: HashMap<usize, Value>,
    ranges: BTreeMap<usize, Vec<(RangeOp, Value)>>,
    partition_comparisons: Vec<TimestampComparison>,
}

pub(crate) fn analyze_predicate(
    predicate: Option<&BoundExpr>,
    table: &TableDef,
) -> PredicateAnalysis {
    let mut out = PredicateAnalysis::default();
    if let Some(predicate) = predicate {
        collect_predicate(predicate, table, &mut out);
    }
    out
}

fn collect_predicate(expr: &BoundExpr, table: &TableDef, out: &mut PredicateAnalysis) {
    use sqlparser::ast::BinaryOperator;
    match expr {
        BoundExpr::Binary {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_predicate(left, table, out);
            collect_predicate(right, table, out);
        }
        BoundExpr::Binary { left, op, right } => {
            let base = match op {
                BinaryOperator::Eq => RangeOp::Eq,
                BinaryOperator::Gt => RangeOp::Gt,
                BinaryOperator::GtEq => RangeOp::Gte,
                BinaryOperator::Lt => RangeOp::Lt,
                BinaryOperator::LtEq => RangeOp::Lte,
                _ => return,
            };
            if let Some((column, literal, range_op)) = normalize_bound_comparison(left, base, right)
            {
                record_column_comparison(table, column, literal, range_op, out);
            }
        }
        BoundExpr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            let BoundExpr::Column { index, .. } = expr.as_ref() else {
                return;
            };
            if let (BoundExpr::Literal(low), BoundExpr::Literal(high)) =
                (low.as_ref(), high.as_ref())
            {
                record_column_comparison(table, *index, low.clone(), RangeOp::Gte, out);
                record_column_comparison(table, *index, high.clone(), RangeOp::Lte, out);
            }
        }
        _ => {}
    }
}

fn normalize_bound_comparison(
    left: &BoundExpr,
    op: RangeOp,
    right: &BoundExpr,
) -> Option<(usize, Value, RangeOp)> {
    if let (BoundExpr::Column { index, .. }, BoundExpr::Literal(value)) = (left, right) {
        return Some((*index, value.clone(), op));
    }
    if let (BoundExpr::Literal(value), BoundExpr::Column { index, .. }) = (left, right) {
        let flipped = match op {
            RangeOp::Eq => RangeOp::Eq,
            RangeOp::Gt => RangeOp::Lt,
            RangeOp::Gte => RangeOp::Lte,
            RangeOp::Lt => RangeOp::Gt,
            RangeOp::Lte => RangeOp::Gte,
        };
        return Some((*index, value.clone(), flipped));
    }
    None
}

/// Whether a literal probe can be used as an exact key constraint for the
/// column: the SQL comparison domain for the pair must coincide with key
/// equality of the type-directed conversion.
///
/// - Integer/decimal columns compare exactly inside the decimal domain, so
///   integer and decimal probes are exact (non-integral decimal probes fail
///   conversion and fall back to a residual scan).
/// - Float columns compare inside the finite f64 domain after promotion, so
///   any numeric probe converts once to the probe's promoted f64 key.
/// - Float probes against integer/decimal columns are never exact: many
///   exact values promote to the same f64, so no single key implements the
///   comparison.
/// - Non-numeric types are exact only within the same type family; directed
///   cross-type conversion must never decide row visibility.
fn probe_exactly_comparable(column_type: &DataType, probe: &Value) -> bool {
    match column_type {
        DataType::Int64 | DataType::Decimal { .. } => {
            matches!(probe, Value::Int64(_) | Value::Decimal(_))
        }
        DataType::Float64 => matches!(
            probe,
            Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
        ),
        DataType::Varchar { .. } => matches!(probe, Value::Varchar(_)),
        DataType::Timestamp => matches!(probe, Value::Timestamp(_)),
        DataType::Bool => matches!(probe, Value::Bool(_)),
        DataType::Bytes => matches!(probe, Value::Bytes(_)),
    }
}

#[derive(Default)]
struct ExactPredicateStats {
    total: usize,
    equalities: usize,
    lower_bounds: usize,
    upper_bounds: usize,
    columns: BTreeSet<usize>,
}

/// Convert a probe literal for key extraction without lossy assignment
/// semantics. Assignment coercion rounds decimal input to the column scale;
/// comparison must never do that — `stored 1.23 = probe 1.234` is false in
/// the exact decimal domain, and rounding the probe to 1.23 would invent a
/// match. Probes therefore keep their exact decimal representation (decimal
/// key encoding is scale-normalized, so range and equality boundaries stay
/// correct across scales). Returns `None` when the probe cannot be represented
/// exactly, in which case the scan must fall back to residual evaluation.
pub(crate) fn convert_probe_value(probe: &Value, column_type: &DataType) -> Option<Value> {
    if probe.is_null() || !probe_exactly_comparable(column_type, probe) {
        return None;
    }
    match (column_type, probe) {
        // K2 canonical key encoding: probes must encode in the same canonical
        // representation as stored keys — decimal columns always encode the
        // decimal form regardless of the row payload's representation. The
        // Int64→Decimal lift is exact.
        (DataType::Decimal { .. }, Value::Decimal(v)) => Some(Value::Decimal(*v)),
        (DataType::Decimal { .. }, Value::Int64(v)) => {
            Some(Value::Decimal(rust_decimal::Decimal::from(*v)))
        }
        (DataType::Int64, Value::Int64(v)) => Some(Value::Int64(*v)),
        (DataType::Int64, Value::Decimal(v)) => {
            if !v.fract().is_zero() {
                return None;
            }
            v.trunc().to_string().parse::<i64>().ok().map(Value::Int64)
        }
        (DataType::Float64, Value::Float64(v)) if v.is_finite() => Some(Value::Float64(*v)),
        (DataType::Float64, Value::Int64(v)) => Some(Value::Float64(*v as f64)),
        (DataType::Float64, Value::Decimal(v)) => {
            use std::str::FromStr;
            let converted = f64::from_str(&v.to_string()).ok()?;
            converted.is_finite().then_some(Value::Float64(converted))
        }
        (DataType::Varchar { .. }, Value::Varchar(v)) => Some(Value::Varchar(v.clone())),
        (DataType::Timestamp, Value::Timestamp(v)) => Some(Value::Timestamp(*v)),
        (DataType::Bool, Value::Bool(v)) => Some(Value::Bool(*v)),
        (DataType::Bytes, Value::Bytes(v)) => Some(Value::Bytes(v.clone())),
        _ => None,
    }
}

fn exact_comparison_literal(table: &TableDef, column_idx: usize, value: &Value) -> bool {
    table
        .columns
        .get(column_idx)
        .is_some_and(|column| convert_probe_value(value, &column.data_type).is_some())
}

fn record_exact_comparison(stats: &mut ExactPredicateStats, column_idx: usize, op: RangeOp) {
    stats.total += 1;
    stats.columns.insert(column_idx);
    match op {
        RangeOp::Eq => stats.equalities += 1,
        RangeOp::Gt | RangeOp::Gte => stats.lower_bounds += 1,
        RangeOp::Lt | RangeOp::Lte => stats.upper_bounds += 1,
    }
}

fn collect_exact_covering_predicate(
    expr: &BoundExpr,
    table: &TableDef,
    stats: &mut ExactPredicateStats,
) -> bool {
    use sqlparser::ast::BinaryOperator;
    match expr {
        BoundExpr::Binary {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_exact_covering_predicate(left, table, stats)
                && collect_exact_covering_predicate(right, table, stats)
        }
        BoundExpr::Binary { left, op, right } => {
            let base = match op {
                BinaryOperator::Eq => RangeOp::Eq,
                BinaryOperator::Gt => RangeOp::Gt,
                BinaryOperator::GtEq => RangeOp::Gte,
                BinaryOperator::Lt => RangeOp::Lt,
                BinaryOperator::LtEq => RangeOp::Lte,
                _ => return false,
            };
            if let (BoundExpr::Column { index, .. }, BoundExpr::Literal(value)) =
                (left.as_ref(), right.as_ref())
                && exact_comparison_literal(table, *index, value)
            {
                record_exact_comparison(stats, *index, base);
                return true;
            }
            if let (BoundExpr::Literal(value), BoundExpr::Column { index, .. }) =
                (left.as_ref(), right.as_ref())
                && exact_comparison_literal(table, *index, value)
            {
                let flipped = match base {
                    RangeOp::Eq => RangeOp::Eq,
                    RangeOp::Gt => RangeOp::Lt,
                    RangeOp::Gte => RangeOp::Lte,
                    RangeOp::Lt => RangeOp::Gt,
                    RangeOp::Lte => RangeOp::Gte,
                };
                record_exact_comparison(stats, *index, flipped);
                return true;
            }
            false
        }
        BoundExpr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            let (
                BoundExpr::Column { index, .. },
                BoundExpr::Literal(low),
                BoundExpr::Literal(high),
            ) = (expr.as_ref(), low.as_ref(), high.as_ref())
            else {
                return false;
            };
            if !exact_comparison_literal(table, *index, low)
                || !exact_comparison_literal(table, *index, high)
            {
                return false;
            }
            record_exact_comparison(stats, *index, RangeOp::Gte);
            record_exact_comparison(stats, *index, RangeOp::Lte);
            true
        }
        _ => false,
    }
}

/// Conservative test for predicates whose KV access range is exactly the SQL
/// predicate, allowing the redundant executor residual filter to be omitted.
/// Only a single column with at most one lower and one upper bound qualifies;
/// contradictory or repeated bounds remain correct but residual-filtered.
pub(crate) fn predicate_exactly_enforced(predicate: &BoundExpr, table: &TableDef) -> bool {
    let mut stats = ExactPredicateStats::default();
    if !collect_exact_covering_predicate(predicate, table, &mut stats)
        || stats.total == 0
        || stats.columns.len() != 1
    {
        return false;
    }
    if stats.equalities > 0 {
        // Multiple equalities can be contradictory; the access-path analysis
        // intentionally keeps only one equality value, so those need residual
        // evaluation even though the result is usually empty.
        if stats.total != 1 {
            return false;
        }
    } else if stats.lower_bounds > 1
        || stats.upper_bounds > 1
        || stats.total != stats.lower_bounds + stats.upper_bounds
    {
        return false;
    }
    let column_idx = stats.columns.iter().next().copied().expect("one column");
    if table.primary_key.first().copied() == Some(column_idx) {
        return true;
    }
    stats.total == 1
        && stats.equalities == 1
        && table.physical_indexes().any(|index| {
            index
                .columns
                .first()
                .is_some_and(|column| column.column_idx == column_idx)
        })
}

/// Whether the scan that [`scan_table_rows_projected`] will actually perform
/// under these controls exactly enforces the predicate, so the executor may
/// skip residual filtering. This is the single decision point shared by the
/// scan operator and every residual-elimination caller: access selection is a
/// deterministic function of (table, predicate, controls), and a forced base
/// scan never enforces anything.
pub(crate) fn scan_exactly_enforces(
    predicate: &BoundExpr,
    table: &TableDef,
    instr: Option<&PlanInstrumentation>,
) -> bool {
    if instr.is_some_and(|instr| instr.controls.force_base_scan) {
        return false;
    }
    predicate_exactly_enforced(predicate, table)
}

fn record_column_comparison(
    table: &TableDef,
    column_idx: usize,
    literal: Value,
    op: RangeOp,
    out: &mut PredicateAnalysis,
) {
    let Some(column) = table.columns.get(column_idx) else {
        return;
    };
    let Some(value) = convert_probe_value(&literal, &column.data_type) else {
        return;
    };
    if value.is_null() {
        return;
    }
    if op == RangeOp::Eq {
        out.equalities.insert(column_idx, value.clone());
    }
    out.ranges
        .entry(column_idx)
        .or_default()
        .push((op, value.clone()));
    if table
        .partition
        .as_ref()
        .is_some_and(|spec| spec.column_idx == column_idx)
        && let Value::Timestamp(micros) = value
    {
        let compare = match op {
            RangeOp::Eq => CompareOp::Eq,
            RangeOp::Gt => CompareOp::Gt,
            RangeOp::Gte => CompareOp::GtEq,
            RangeOp::Lt => CompareOp::Lt,
            RangeOp::Lte => CompareOp::LtEq,
        };
        out.partition_comparisons
            .push(TimestampComparison::new(compare, micros));
    }
}

/// Load partition metadata visible to this transaction and apply deterministic
/// constant-predicate pruning. Partition zero represents an unpartitioned table.
pub fn partitions_for_scan(
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    table: &TableDef,
    predicate: Option<&BoundExpr>,
) -> Result<Vec<PartitionMeta>, DbError> {
    partitions_for_scan_controlled(txn, catalog, table, predicate, None)
}

/// Instrumented variant of [`partitions_for_scan`]. `disable_pruning` keeps
/// every partition; otherwise pruning is identical to production behavior and
/// the number of pruned partitions is counted.
pub(crate) fn partitions_for_scan_controlled(
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    table: &TableDef,
    predicate: Option<&BoundExpr>,
    instr: Option<&PlanInstrumentation>,
) -> Result<Vec<PartitionMeta>, DbError> {
    if table.partition.is_none() {
        return Ok(vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }]);
    }
    let parts = scan_partitions_visible(txn, catalog, table.id)?;
    let analysis = analyze_predicate(predicate, table);
    let bounds = bounds_from_comparisons(&analysis.partition_comparisons);
    if instr.is_some_and(|instr| instr.controls.disable_pruning) {
        return Ok(parts);
    }
    let pruned = prune_partitions(&parts, &bounds);
    if let Some(instr) = instr {
        let dropped = parts.len().saturating_sub(pruned.len()) as u64;
        instr
            .stats
            .partitions_pruned
            .fetch_add(dropped, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(pruned)
}

pub async fn find_or_create_partition(
    txn: &Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    live_catalog: &crate::catalog::Catalog,
    table: &TableDef,
    row: &[Value],
) -> Result<PartitionMeta, DbError> {
    let Some(spec) = &table.partition else {
        return Ok(PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        });
    };
    let value = row
        .get(spec.column_idx)
        .ok_or_else(|| DbError::Internal("partition column index outside row".into()))?;
    let Value::Timestamp(ts) = value else {
        return Err(DbError::Partition(format!(
            "partition column {} requires a non-null TIMESTAMP, got {value:?}",
            table.columns[spec.column_idx].name
        )));
    };
    let parts = scan_partitions_visible(txn, catalog, table.id)?;
    if let Some(part) = parts
        .iter()
        .find(|part| part.low_bound <= *ts && *ts < part.high_bound)
    {
        return Ok(part.clone());
    }
    let (low, high) = anchored_bucket_bounds(
        *ts,
        spec.interval_unit,
        spec.interval_count,
        spec.transition_bound,
    )?;
    if let Some(part) = parts
        .iter()
        .find(|part| part.low_bound == low && part.high_bound == high)
    {
        return Ok(part.clone());
    }
    create_interval_partition_committed(storage, live_catalog, table, spec, *ts, low, high).await
}

/// Create an interval partition in a committed metadata mini-transaction.
/// Keeping this catalog mutation out of the user transaction prevents the
/// monotonic partition-id counter from making unrelated inserts conflict. The
/// deterministic bucket guard serializes only creators of the *same* bucket;
/// losers retry internally and then use the winner's metadata.
async fn create_interval_partition_committed(
    storage: &Storage,
    live_catalog: &Catalog,
    table: &TableDef,
    spec: &trixdb_core::PartitionSpec,
    ts: i64,
    low: i64,
    high: i64,
) -> Result<PartitionMeta, DbError> {
    let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1).await?;
    // Create the physical partition before publishing metadata. If another
    // creator wins the bucket race this unused empty partition is removed
    // again below.
    storage.ensure_partition(id)?;
    let candidate = PartitionMeta {
        id,
        name: partition_name(low, spec.interval_unit),
        low_bound: low,
        high_bound: high,
    };
    let partition = commit_metadata_mutation(storage, Some(live_catalog), |meta_txn| {
        let committed = scan_partitions(meta_txn, table.id)?;
        if let Some(existing) = committed
            .iter()
            .find(|part| part.low_bound <= ts && ts < part.high_bound)
            .or_else(|| {
                committed
                    .iter()
                    .find(|part| part.low_bound == low && part.high_bound == high)
            })
        {
            return Ok(existing.clone());
        }
        write_partition_bucket_guard(meta_txn, table.id, &candidate);
        persist_partition(meta_txn, table.id, &candidate)?;
        Ok(candidate.clone())
    })
    .await?;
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

/// Scan a table using the best deterministic access path available for the
/// predicate: full-PK point lookup, PK prefix/range, secondary-index range, or
/// row-order sequential scan. Rows returned may be a superset of the predicate;
/// the executor always evaluates the residual SQL filter.
pub fn scan_table_rows(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<LocatedRow>, DbError> {
    scan_table_rows_projected(view, table, partitions, predicate, None, None, cancel)
}

/// Scan a table while decoding only columns proven needed by the query. The
/// row shape remains full-width; unused positions are SQL NULL placeholders.
/// Passing `None` retains full decoding and is used by mutation/catalog paths.
pub fn scan_table_rows_projected(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<LocatedRow>, DbError> {
    scan_table_rows_reachable(
        view,
        table,
        partitions,
        predicate,
        needed_columns,
        instr,
        cancel,
        None,
    )
}

/// [`scan_table_rows_projected`] with the planner's output-reachability
/// mask: columns the query never consumes outside comparison positions may
/// reconstruct canonically, which is what allows covering decimal keys.
#[allow(clippy::too_many_arguments)]
pub fn scan_table_rows_reachable(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
    output_reachable: Option<&[bool]>,
) -> Result<Vec<LocatedRow>, DbError> {
    if needed_columns.is_some_and(|needed| needed.len() != table.columns.len()) {
        return Err(DbError::Internal(format!(
            "projection mask width does not match table {}",
            table.qualified_name()
        )));
    }
    // Full-decode control: ignore the projection mask so scan rows decode
    // every column. This is strictly a representation change; the executor
    // receives the same logical values.
    let needed_columns = if instr.is_some_and(|instr| instr.controls.full_decode) {
        None
    } else {
        needed_columns
    };
    // Force-base control: point/index access paths are candidate-discovery
    // optimizations. Disabling them must leave every row visible exactly once,
    // which the sequential row scan below satisfies.
    let force_base = instr.is_some_and(|instr| instr.controls.force_base_scan);
    let analysis = analyze_predicate(predicate, table);
    let mut out = Vec::new();
    let mut examined = 0u64;
    for partition in partitions {
        // Cancellation is polled per partition batch and per scanned row in
        // the range helpers below; a point lookup examines one key.
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        if !force_base && let Some(key) = full_pk_lookup_key(table, &analysis) {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.point_scans, 1);
            }
            if let Some(bytes) = view.get(partition.id, &key)? {
                out.push(LocatedRow {
                    partition: partition.id,
                    key,
                    values: decode_scanned_row(&bytes, needed_columns, instr)?,
                });
            }
            continue;
        }

        if !force_base && let Some((start, end)) = pk_scan_range(table, &analysis) {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.index_scans, 1);
            }
            scan_row_range(
                view,
                partition.id,
                &start,
                &end,
                ScanRead {
                    needed_columns,
                    instr,
                    cancel,
                    output_reachable,
                },
                &mut out,
            )?;
            continue;
        }

        if !force_base && let Some((index, start, end)) = index_scan_range(table, &analysis) {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.index_scans, 1);
            }
            scan_index_range(
                view,
                table,
                partition.id,
                index,
                (&start, &end),
                ScanRead {
                    needed_columns,
                    instr,
                    cancel,
                    output_reachable,
                },
                &mut out,
            )?;
            continue;
        }

        if let Some(instr) = instr {
            instr.stats.count(&instr.stats.full_scans, 1);
        }
        scan_row_range(
            view,
            partition.id,
            &key_codec::row_prefix(table.id),
            &key_codec::row_prefix_end(table.id),
            ScanRead {
                needed_columns,
                instr,
                cancel,
                output_reachable,
            },
            &mut out,
        )?;
    }
    Ok(out)
}

fn full_pk_lookup_key(table: &TableDef, analysis: &PredicateAnalysis) -> Option<Vec<u8>> {
    if table.primary_key.is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(table.primary_key.len());
    for column in &table.primary_key {
        let value = analysis.equalities.get(column)?.clone();
        if value.is_null() {
            return None;
        }
        values.push(value);
    }
    Some(key_codec::row_key(table.id, &values))
}

fn pk_scan_range(table: &TableDef, analysis: &PredicateAnalysis) -> Option<(Vec<u8>, Vec<u8>)> {
    if table.primary_key.is_empty() {
        return None;
    }
    let mut prefix_values = Vec::new();
    let mut first_open_column = None;
    for (position, column_idx) in table.primary_key.iter().enumerate() {
        if let Some(value) = analysis.equalities.get(column_idx) {
            if value.is_null() {
                return None;
            }
            prefix_values.push(value.clone());
        } else {
            first_open_column = Some((position, *column_idx));
            break;
        }
    }
    first_open_column?;

    let equality_prefix = key_codec::encode_composite_key(&prefix_values, &[]);
    let mut lower = None;
    let mut upper = None;
    if let Some((position, column_idx)) = first_open_column
        && (position == 0 || !prefix_values.is_empty())
        && let Some(ranges) = analysis.ranges.get(&column_idx)
    {
        for (op, value) in ranges {
            match op {
                RangeOp::Eq => {
                    lower = Some((value.clone(), true));
                    upper = Some((value.clone(), true));
                }
                RangeOp::Gt => lower = Some((value.clone(), false)),
                RangeOp::Gte => lower = Some((value.clone(), true)),
                RangeOp::Lt => upper = Some((value.clone(), false)),
                RangeOp::Lte => upper = Some((value.clone(), true)),
            }
        }
    }

    let mut constrained_prefix = equality_prefix.clone();
    if let Some((lower, _)) = &lower {
        constrained_prefix.extend_from_slice(&key_codec::encode_key_component(lower, false));
    }
    let mut start = key_codec::row_prefix(table.id);
    start.extend_from_slice(&constrained_prefix);
    if let Some((_, false)) = lower {
        start = key_codec::prefix_successor(&start)
            .unwrap_or_else(|| key_codec::row_prefix_end(table.id));
    }

    let has_upper_target = upper.is_some();
    let end = if let Some((upper, inclusive)) = upper {
        let mut upper_prefix = key_codec::row_prefix(table.id);
        upper_prefix.extend_from_slice(&equality_prefix);
        upper_prefix.extend_from_slice(&key_codec::encode_key_component(&upper, false));
        if inclusive {
            key_codec::prefix_successor(&upper_prefix)
                .unwrap_or_else(|| key_codec::row_prefix_end(table.id))
        } else {
            upper_prefix
        }
    } else {
        let mut end_prefix = key_codec::row_prefix(table.id);
        end_prefix.extend_from_slice(&equality_prefix);
        key_codec::prefix_successor(&end_prefix)
            .unwrap_or_else(|| key_codec::row_prefix_end(table.id))
    };
    if start >= end {
        return Some((start, end));
    }
    if constrained_prefix.is_empty() && !has_upper_target {
        return None; // no usable PK predicate
    }
    Some((start, end))
}

fn index_scan_range<'a>(
    table: &'a TableDef,
    analysis: &PredicateAnalysis,
) -> Option<(&'a crate::catalog::IndexDef, Vec<u8>, Vec<u8>)> {
    for index in table.physical_indexes() {
        let Some(first_column) = index.columns.first() else {
            continue;
        };
        let column_idx = first_column.column_idx;
        let mut lower = analysis
            .equalities
            .get(&column_idx)
            .cloned()
            .map(|value| (value, true));
        let mut upper = lower.clone();
        if lower.is_none()
            && let Some(ranges) = analysis.ranges.get(&column_idx)
        {
            for (op, value) in ranges {
                match op {
                    RangeOp::Eq => {
                        lower = Some((value.clone(), true));
                        upper = Some((value.clone(), true));
                    }
                    RangeOp::Gt => {
                        if lower.is_none() {
                            lower = Some((value.clone(), false));
                        }
                    }
                    RangeOp::Gte => {
                        if lower.is_none() {
                            lower = Some((value.clone(), true));
                        }
                    }
                    RangeOp::Lt => {
                        if upper.is_none() {
                            upper = Some((value.clone(), false));
                        }
                    }
                    RangeOp::Lte => {
                        if upper.is_none() {
                            upper = Some((value.clone(), true));
                        }
                    }
                }
            }
        }
        if lower.is_none() && upper.is_none() {
            continue;
        }
        // Range ordering is only byte-order-preserving for ascending leading
        // columns. Equality remains exact for DESC because the inverted bytes
        // are deterministic.
        if first_column.desc
            && !matches!((&lower, &upper), (Some((lower, _)), Some((upper, _))) if lower == upper)
        {
            continue;
        }
        let base = key_codec::index_prefix(table.id, index.id);
        let mut start = base.clone();
        if let Some((lower, inclusive)) = lower {
            start.extend_from_slice(&key_codec::encode_key_component(&lower, first_column.desc));
            if !inclusive {
                start = key_codec::prefix_successor(&start)
                    .unwrap_or_else(|| key_codec::row_prefix_end(table.id));
            }
        }
        let end = if let Some((upper, inclusive)) = upper {
            let mut upper_prefix = base.clone();
            upper_prefix
                .extend_from_slice(&key_codec::encode_key_component(&upper, first_column.desc));
            if inclusive {
                key_codec::prefix_successor(&upper_prefix)
                    .unwrap_or_else(|| key_codec::row_prefix_end(table.id))
            } else {
                upper_prefix
            }
        } else {
            key_codec::prefix_successor(&base)?
        };
        if start < end {
            return Some((index, start, end));
        }
    }
    None
}

/// Scratch-filling variant of [`decode_scanned_row`] used by the push-scan
/// walker: identical decode, instrumentation and poison behavior, but the
/// row memory is the caller's reused buffer (P3.2).
fn decode_scanned_row_into(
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

fn decode_scanned_row(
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

/// Decode/instrumentation context shared by scan loops.
#[derive(Clone, Copy)]
struct ScanRead<'a> {
    needed_columns: Option<&'a [bool]>,
    instr: Option<&'a PlanInstrumentation>,
    cancel: &'a crate::cancel::Cancel,
    output_reachable: Option<&'a [bool]>,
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
    Ok(())
}

fn scan_index_range(
    view: &FrozenReadView,
    table: &TableDef,
    partition: PartitionId,
    index: &crate::catalog::IndexDef,
    range: (&[u8], &[u8]),
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let index_columns = index
        .columns
        .iter()
        .map(|column| {
            (
                table.columns[column.column_idx].data_type.clone(),
                column.desc,
            )
        })
        .collect::<Vec<_>>();
    // Covering reconstruction in the eager path exactly as in the streaming
    // scan (J1): when every needed column decodes from the index key the
    // base-row probe disappears — this path materializes join outer sides,
    // where the probe-per-entry cost dominated the whole join.
    let covering = analyze_covering(
        table,
        index,
        &index_columns,
        read.needed_columns,
        read.output_reachable,
    );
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
                let values = LazyScan::decode_covering_row_impl(
                    layout,
                    column_count,
                    needed,
                    instr,
                    key,
                )?;
                // The row key is derivable but unused by every covering
                // consumer; carrying an empty key matches the row-range
                // scan's treatment of unread keys.
                out.push(LocatedRow {
                    partition,
                    key: Vec::new(),
                    values,
                });
                return Ok(());
            }
            let suffix = index_key_pk_suffix(key, table_id, index_id, &index_columns)?;
            let row_key = row_key_for_pk_suffix(table_id, &suffix);
            if let Some(bytes) = view.get(partition, &row_key)? {
                out.push(LocatedRow {
                    partition,
                    key: row_key,
                    values: decode_scanned_row(&bytes, needed, instr)?,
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
    if let Some(error) = walk_error {
        return Err(error);
    }
    Ok(())
}

/// Batch equality lookup through one single-column secondary index whose key
/// columns cover every column the caller needs. Rows are reconstructed from
/// the index keys alone, so no base-row probes happen at all. Returns `None`
/// when the covering rewrite does not apply and the caller should fall back
/// to row-probing scans.
///
/// Only exact-representation types qualify: decimal keys normalize scale and
/// float keys canonicalize signed zero, so reconstructing those from the key
/// would lose SQL-visible representation details.
pub(crate) fn scan_covering_index_values(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    column_idx: usize,
    values: &[Value],
    needed_columns: Option<&[bool]>,
) -> Result<Option<Vec<LocatedRow>>, DbError> {
    let Some(needed) = needed_columns else {
        return Ok(None);
    };
    if needed.len() != table.columns.len()
        || needed
            .iter()
            .enumerate()
            .any(|(idx, needed)| *needed && idx != column_idx)
    {
        return Ok(None);
    }
    let column = &table.columns[column_idx];
    if !matches!(
        column.data_type,
        trixdb_core::DataType::Int64
            | trixdb_core::DataType::Timestamp
            | trixdb_core::DataType::Bool
            | trixdb_core::DataType::Varchar { .. }
            | trixdb_core::DataType::Bytes
    ) {
        return Ok(None);
    }
    let Some(index) = table
        .physical_indexes()
        .find(|index| index.columns.len() == 1 && index.columns[0].column_idx == column_idx)
    else {
        return Ok(None);
    };
    let desc = index.columns[0].desc;
    let prefix_len = key_codec::index_prefix(table.id, index.id).len();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for partition in partitions {
        for value in values {
            // A coercion failure means no exact-type stored value can equal
            // this lookup key (for example a fractional decimal compared to an
            // integer column), so skipping it preserves join semantics.
            let Ok(coerced) = coerce_value(value.clone(), &column.data_type) else {
                continue;
            };
            if coerced.is_null() {
                continue;
            }
            let mut start = key_codec::index_prefix(table.id, index.id);
            start.extend_from_slice(&key_codec::encode_key_component(&coerced, desc));
            let Some(end) = key_codec::prefix_successor(&start) else {
                continue;
            };
            for (key, _) in view.scan(partition.id, &start, &end)? {
                let (decoded, pos) =
                    decode_exact_key_component(&key, prefix_len, &column.data_type, desc)?;
                let row_key = row_key_for_pk_suffix(table.id, &key[pos..]);
                if !seen.insert(row_key.clone()) {
                    continue;
                }
                let mut row_values = vec![Value::Null; table.columns.len()];
                row_values[column_idx] = decoded;
                out.push(LocatedRow {
                    partition: partition.id,
                    key: row_key,
                    values: row_values,
                });
            }
        }
    }
    Ok(Some(out))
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

pub fn write_row_and_indexes(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
) -> Result<(), DbError> {
    write_row_and_indexes_impl(txn, None, table, partition, row)
}

/// Write a row using committed-current partition metadata for constraint
/// enforcement. DML uses this variant; the catalog-free wrapper remains for
/// low-level planner smoke tests and unpartitioned manual construction.
pub(crate) fn write_row_and_indexes_visible(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
) -> Result<(), DbError> {
    write_row_and_indexes_impl(txn, Some(catalog), table, partition, row)
}

/// Validate one guard claim before writing (K3.3). The guard key is read
/// from the merged snapshot plus pending writes — never the raw snapshot —
/// and every outcome is explicit:
/// - absent: the claim is free;
/// - owned by a row still live in this cut: UniqueViolation;
/// - owned by a retired row (no live row at the owner identity): reclaimable
///   debt, the new claim overwrites it;
/// - malformed owner bytes: corruption — fail closed, never treat as free.
fn validate_guard_claim(
    txn: &Transaction,
    catalog: Option<&crate::catalog::CatalogState>,
    table: &TableDef,
    guard_key: &[u8],
    what: &str,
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
        return Err(DbError::UniqueViolation(what.to_string()));
    }
    // Retired-owner debt: the owning row is gone in this cut, so the claim is
    // reclaimable. The overwrite below is a real OCC write either way.
    Ok(())
}

fn write_row_and_indexes_impl(
    txn: &mut Transaction,
    catalog: Option<&crate::catalog::CatalogState>,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
) -> Result<(), DbError> {
    let (row_key, index_keys) = row_and_index_keys(table, row)?;
    if txn.get(partition, &row_key)?.is_some() {
        return Err(DbError::UniqueViolation(format!(
            "primary key on {}",
            table.qualified_name()
        )));
    }
    // Owner-bearing guards (K3.3): every guard this row writes carries its
    // identity — partition, incarnation generation (zero until incarnations
    // exist) and canonical PK key bytes — so conflicts distinguish a live
    // owner row from retired owner debt, and corruption fails closed.
    let owner_value = crate::keyutil::encode_guard_owner(
        partition,
        0,
        &row_key[key_codec::row_prefix(table.id).len()..],
    );
    let pk_guard = partitioned_user_primary_key_guard(table, row)?;
    if let Some(guard_key) = &pk_guard {
        validate_guard_claim(
            txn,
            catalog,
            table,
            guard_key,
            &format!("primary key on {}", table.qualified_name()),
        )?;
    }
    let unique_guards = unique_index_guards(table, row)?;
    for (guard_key, index) in &unique_guards {
        validate_guard_claim(
            txn,
            catalog,
            table,
            guard_key,
            &format!("unique index {} on {}", index.name, table.qualified_name()),
        )?;
    }
    enforce_unique_indexes_impl(txn, catalog, table, partition, row, None)?;
    let encoded_row = key_codec::encode_row(row)?;
    if let Some(guard_key) = pk_guard {
        txn.put(0, guard_key, owner_value.clone());
    }
    for (guard_key, _) in &unique_guards {
        txn.put(0, guard_key.clone(), owner_value.clone());
    }
    txn.put(partition, row_key, encoded_row);
    for (index_key, _) in index_keys {
        txn.put(partition, index_key, Vec::new());
    }
    Ok(())
}

fn unique_index_guards<'a>(
    table: &'a TableDef,
    row: &[Value],
) -> Result<Vec<(Vec<u8>, &'a IndexDef)>, DbError> {
    table
        .physical_indexes()
        .filter(|index| index.unique)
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
                key_codec::canonical_key_tuple(&table.index_types(index), &values)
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
    let pk_values = key_codec::canonical_key_tuple(&table.pk_types(), &pk_values)?;
    Ok(Some(partitioned_primary_key_guard_key(
        table.id, &pk_values,
    )))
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
    catalog: Option<&crate::catalog::CatalogState>,
    table: &TableDef,
    partition: PartitionId,
    row: &[Value],
    ignore_row_key: Option<&[u8]>,
) -> Result<(), DbError> {
    let mut partition_ids = BTreeSet::new();
    partition_ids.insert(partition);
    if table.partition.is_some() {
        let metadata_partitions = match catalog {
            Some(catalog) => scan_partitions_visible(txn, catalog, table.id)?,
            None => scan_partitions(txn, table.id)?,
        };
        partition_ids.extend(metadata_partitions.into_iter().map(|part| part.id));
    }
    let partitions: Vec<_> = partition_ids.into_iter().collect();
    for index in table.physical_indexes().filter(|index| index.unique) {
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
        let index_values =
            key_codec::canonical_key_tuple(&table.index_types(index), &index_values)?;
        let mut start = key_codec::index_prefix(table.id, index.id);
        start.extend_from_slice(&key_codec::encode_composite_key(&index_values, &desc));
        let end = crate::catalog::prefix_successor(&start)
            .ok_or_else(|| DbError::Internal("unique index prefix has no successor".into()))?;
        for scan_partition in &partitions {
            for (key, _) in txn.scan(*scan_partition, &start, &end)? {
                let index_columns = index
                    .columns
                    .iter()
                    .map(|column| {
                        (
                            table.columns[column.column_idx].data_type.clone(),
                            column.desc,
                        )
                    })
                    .collect::<Vec<_>>();
                let suffix = index_key_pk_suffix(&key, table.id, index.id, &index_columns)?;
                let existing_row_key = row_key_for_pk_suffix(table.id, &suffix);
                if Some(existing_row_key.as_slice()) != ignore_row_key {
                    return Err(DbError::UniqueViolation(format!(
                        "unique index {} on {}",
                        index.name,
                        table.qualified_name()
                    )));
                }
            }
        }
    }
    Ok(())
}

pub fn delete_row_and_indexes(
    txn: &mut Transaction,
    table: &TableDef,
    partition: PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    let (_, index_keys) = row_and_index_keys(table, row)?;
    delete_constraint_guards(txn, table, row)?;
    for (index_key, _) in index_keys {
        txn.delete(partition, index_key);
    }
    txn.delete(partition, row_key);
    Ok(())
}

/// Remove partition-zero uniqueness guards belonging to one row. Whole-partition
/// retention/drop operations must call this before physically discarding the
/// partition because these guard keys intentionally live outside it.
pub(crate) fn delete_constraint_guards(
    txn: &mut Transaction,
    table: &TableDef,
    row: &[Value],
) -> Result<(), DbError> {
    if let Some(guard_key) = partitioned_user_primary_key_guard(table, row)? {
        txn.delete(0, guard_key);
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
        crate::catalog::delete_partition_bucket_guard(txn, table.id, &meta);
    }
    delete_partition_metadata(txn, table.id, partition);
    Ok(())
}

// ---------------------------------------------------------------------------
// Lazy streaming scans (P3.3)
// ---------------------------------------------------------------------------

/// Access-path decision for one lazy scan, shared across partitions. The
/// decision uses only catalog and predicate metadata, never row data, and is
/// identical to what the eager scan paths choose.
pub enum AccessDecision {
    /// Full-PK equality: one point lookup per partition.
    Point { key: Vec<u8> },
    /// PK-prefix or full row-order range scan.
    RowRange { start: Vec<u8>, end: Vec<u8> },
    /// Secondary-index range scan with row probes per entry.
    IndexRange {
        index: crate::catalog::IndexDef,
        start: Vec<u8>,
        end: Vec<u8>,
        index_columns: Vec<(trixdb_core::DataType, bool)>,
    },
}

/// Structural ordering proof shared by lazy and eager scans (J3): when an
/// access decision is a single-column secondary-index range whose bounds
/// are exactly one equality class — the start encodes the value and the
/// end is its prefix successor — every entry in the range shares that
/// first-column value, so rows physically arrive in ascending primary-key
/// suffix order. The proof inspects only the encoded bounds, never the
/// predicate shape, so range constructions that do not match the exact
/// equality envelope are conservatively rejected. The pk suffix is unique
/// by definition, making the returned ordering a uniqueness proof as well.
pub(crate) fn equality_pk_ordering_of(
    access: &AccessDecision,
    table: &TableDef,
) -> Option<Vec<usize>> {
    let AccessDecision::IndexRange {
        index, start, end, ..
    } = access
    else {
        return None;
    };
    if index.columns.len() != 1 || index.columns[0].desc {
        return None;
    }
    let base = key_codec::index_prefix(table.id, index.id);
    if start.len() <= base.len() {
        return None;
    }
    if key_codec::prefix_successor(start).as_ref() != Some(end) {
        return None;
    }
    if table.primary_key.is_empty() {
        return None;
    }
    Some(table.primary_key.clone())
}

/// Decide the access path exactly as the eager scan does. Ordering matches:
/// point lookup beats PK range beats secondary index beats sequential rows.
pub(crate) fn decide_access(
    table: &TableDef,
    predicate: Option<&BoundExpr>,
    force_base: bool,
) -> AccessDecision {
    let analysis = analyze_predicate(predicate, table);
    if !force_base {
        if let Some(key) = full_pk_lookup_key(table, &analysis) {
            return AccessDecision::Point { key };
        }
        if let Some((start, end)) = pk_scan_range(table, &analysis) {
            return AccessDecision::RowRange { start, end };
        }
        if let Some((index, start, end)) = index_scan_range(table, &analysis) {
            let index_columns = index
                .columns
                .iter()
                .map(|column| {
                    (
                        table.columns[column.column_idx].data_type.clone(),
                        column.desc,
                    )
                })
                .collect::<Vec<_>>();
            return AccessDecision::IndexRange {
                index: index.clone(),
                start,
                end,
                index_columns,
            };
        }
    }
    AccessDecision::RowRange {
        start: key_codec::row_prefix(table.id),
        end: key_codec::row_prefix_end(table.id),
    }
}

/// Rows pulled per resume cycle. Bounded memory with amortized seek cost:
/// a scan re-enters the ordered store at the exclusive successor of the last
/// consumed physical key, never materializing more than one chunk.
const SCAN_CHUNK: usize = 128;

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
#[doc(hidden)]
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
            | trixdb_core::DataType::Timestamp
            | trixdb_core::DataType::Bool
            | trixdb_core::DataType::Varchar { .. }
            | trixdb_core::DataType::Bytes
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
    index: &crate::catalog::IndexDef,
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
        let data_type = &table.columns[position].data_type;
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
        .map(|position| table.columns[*position].data_type.clone())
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
    current_partition: Option<PartitionMeta>,
    access: AccessDecision,
    needed_columns: Option<Vec<bool>>,
    instr: Option<std::sync::Arc<PlanInstrumentation>>,
    /// Whether any consumer reads a column value. When false (COUNT(*)
    /// shape) chunk rows store no value bytes at all.
    copy_values: bool,
    /// Reverse row-range scans walk each partition descending, resuming by
    /// exclusive upper bound (P3.1.3). Only the planner's ordering analysis
    /// may set this; scan order is otherwise the forward physical order.
    desc: bool,
    /// Reusable scratch holding the last visited scan key — the resume
    /// position source. Reused across chunks so resume tracking never
    /// allocates per row (P3.2 scratch reuse).
    key_scratch: Vec<u8>,
    /// Buffered raw row (key, bytes) pairs of the current chunk. Row-range
    /// scans store EMPTY keys: ScanExec is the only consumer of this scan
    /// and never reads them, so copying them per row would be pure waste.
    row_chunk: std::collections::VecDeque<(Vec<u8>, Vec<u8>)>,
    /// Buffered index keys of the current chunk awaiting row probes.
    index_chunk: std::collections::VecDeque<Vec<u8>>,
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
    phase: ScanPhase,
    point_done: bool,
}

impl LazyScan {
    /// Constructor with explicit scan direction. `desc` reverses only
    /// row-range scans — point lookups are direction-neutral and index
    /// scans never reverse (their order is index order either way).
    #[doc(hidden)]
    pub fn with_direction(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        predicate: Option<&BoundExpr>,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
        desc: bool,
    ) -> Self {
        let partition_list = std::sync::Arc::new(partitions);
        // Full-decode control: ignore the projection mask so scan rows
        // decode every column — the same representation-only override the
        // eager scan path applies. The lazy path is the dominant scan path;
        // without this the control is silently inert almost everywhere.
        let instr_ref = instr.as_deref();
        let needed_columns = if instr_ref.is_some_and(|instr| instr.controls.full_decode) {
            None
        } else {
            needed_columns
        };
        let force_base = instr_ref.is_some_and(|instr| instr.controls.force_base_scan);
        let access = decide_access(&table, predicate, force_base);
        match &access {
            AccessDecision::Point { .. } => {
                if let Some(instr) = instr_ref {
                    instr.stats.count(&instr.stats.point_scans, 1);
                }
            }
            AccessDecision::RowRange { start, end } => {
                if let Some(instr) = instr_ref {
                    let is_full = *start == key_codec::row_prefix(table.id)
                        && *end == key_codec::row_prefix_end(table.id);
                    if is_full {
                        instr.stats.count(&instr.stats.full_scans, 1);
                    } else {
                        instr.stats.count(&instr.stats.index_scans, 1);
                    }
                }
            }
            AccessDecision::IndexRange { .. } => {
                if let Some(instr) = instr_ref {
                    instr.stats.count(&instr.stats.index_scans, 1);
                }
            }
        }
        let copy_values = needed_columns
            .as_ref()
            .is_none_or(|needed| needed.iter().any(|needed| *needed));
        let desc = desc && matches!(access, AccessDecision::RowRange { .. });
        // Covering probes are exact-type-only here (J1): no planner
        // permission means decimal/float columns conservatively count as
        // representation-sensitive and fall back to base-row probes.
        let covering = match &access {
            AccessDecision::IndexRange {
                index,
                index_columns,
                ..
            } => analyze_covering(
                &table,
                index,
                index_columns,
                needed_columns.as_deref(),
                None,
            )
            .map(std::sync::Arc::new),
            _ => None,
        };
        if covering.is_some()
            && let Some(instr) = instr_ref
        {
            instr.stats.count(&instr.stats.covering_index_scans, 1);
        }
        Self {
            covering_rows: std::collections::VecDeque::new(),
            covering,
            read,
            table,
            partition_list,
            partition_pos: 0,
            current_partition: None,
            access,
            needed_columns,
            copy_values,
            desc,
            instr,
            key_scratch: Vec::new(),
            row_chunk: std::collections::VecDeque::new(),
            index_chunk: std::collections::VecDeque::new(),
            index_range_done: false,
            resume: None,
            range_start: None,
            range_end: Vec::new(),
            phase: ScanPhase::PartitionDone,
            point_done: false,
        }
    }

    /// Constructor with a pre-decided access path (J2): callers that probe
    /// the same predicate shape repeatedly — the indexed nested loop above
    /// all — pay the analysis once and re-encode only the value-dependent
    /// key bytes per probe. The decision must be exactly what
    /// `decide_access` would produce for the probe's predicate; encoding
    /// parity is the caller's contract.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn with_access_decision(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        access: AccessDecision,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
    ) -> Self {
        Self::with_access_decision_covering(
            read,
            table,
            partitions,
            access,
            needed_columns,
            instr,
            None,
        )
    }

    /// Full constructor with covering permission (J1). `output_reachable`
    /// mirrors the needed mask; see [`analyze_covering`] for the exactness
    /// contract. `None` is conservative — only exact-representation columns
    /// cover, which is always sound.
    #[allow(clippy::too_many_arguments)]
    pub fn with_access_decision_covering(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        access: AccessDecision,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
        output_reachable: Option<Vec<bool>>,
    ) -> Self {
        Self::with_covering_layout(
            read,
            table,
            partitions,
            access,
            needed_columns,
            instr,
            output_reachable,
            None,
        )
    }

    /// Constructor with a caller-supplied covering layout (J1/J2): the
    /// indexed nested loop computes coverage once per operator and hands
    /// the shared plan to every probe scan, so per-probe construction pays
    /// an Arc clone instead of the analysis. `layout_override` must be
    /// exactly what [`analyze_covering`] would compute for these arguments;
    /// `None` runs the analysis here.
    #[allow(clippy::too_many_arguments)]
    pub fn with_covering_layout(
        read: std::sync::Arc<FrozenReadView>,
        table: std::sync::Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        access: AccessDecision,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<PlanInstrumentation>>,
        output_reachable: Option<Vec<bool>>,
        layout_override: Option<std::sync::Arc<CoveringLayout>>,
    ) -> Self {
        let partition_list = std::sync::Arc::new(partitions);
        let instr_ref = instr.as_deref();
        let needed_columns = if instr_ref.is_some_and(|instr| instr.controls.full_decode) {
            None
        } else {
            needed_columns
        };
        if let Some(instr) = instr_ref {
            match &access {
                AccessDecision::Point { .. } => instr.stats.count(&instr.stats.point_scans, 1),
                AccessDecision::RowRange { start, end } => {
                    let is_full = *start == key_codec::row_prefix(table.id)
                        && *end == key_codec::row_prefix_end(table.id);
                    if is_full {
                        instr.stats.count(&instr.stats.full_scans, 1);
                    } else {
                        instr.stats.count(&instr.stats.index_scans, 1);
                    }
                }
                AccessDecision::IndexRange { .. } => {
                    instr.stats.count(&instr.stats.index_scans, 1);
                }
            }
        }
        let copy_values = needed_columns
            .as_ref()
            .is_none_or(|needed| needed.iter().any(|needed| *needed));
        let covering = layout_override.or_else(|| match &access {
            AccessDecision::IndexRange {
                index,
                index_columns,
                ..
            } => analyze_covering(
                &table,
                index,
                index_columns,
                needed_columns.as_deref(),
                output_reachable.as_deref(),
            )
            .map(std::sync::Arc::new),
            _ => None,
        });
        if covering.is_some()
            && let Some(instr) = instr_ref
        {
            instr.stats.count(&instr.stats.covering_index_scans, 1);
        }
        Self {
            covering_rows: std::collections::VecDeque::new(),
            covering,
            read,
            table,
            partition_list,
            partition_pos: 0,
            current_partition: None,
            access,
            needed_columns,
            copy_values,
            desc: false,
            instr,
            key_scratch: Vec::new(),
            row_chunk: std::collections::VecDeque::new(),
            index_chunk: std::collections::VecDeque::new(),
            index_range_done: false,
            resume: None,
            range_start: None,
            range_end: Vec::new(),
            phase: ScanPhase::PartitionDone,
            point_done: false,
        }
    }

    /// Whether this scan yields rows in descending physical key order.
    pub(crate) fn is_desc(&self) -> bool {
        self.desc
    }

    /// Pull the next row in scan order, or `None` at end of the last
    /// partition. All storage access is chunked and resumable.
    #[doc(hidden)]
    pub fn next_row(&mut self) -> Result<Option<LocatedRow>, DbError> {
        loop {
            // Drain covering rows first — they carry values directly (J1).
            if let Some((key, values)) = self.covering_rows.pop_front() {
                let partition = self
                    .current_partition
                    .as_ref()
                    .expect("active partition")
                    .id;
                return Ok(Some(LocatedRow {
                    partition,
                    key,
                    values,
                }));
            }
            // Drain buffered row bytes first.
            if let Some((key, bytes)) = self.row_chunk.pop_front() {
                let partition = self
                    .current_partition
                    .as_ref()
                    .expect("active partition")
                    .id;
                let values = decode_scanned_row(
                    &bytes,
                    self.needed_columns.as_deref(),
                    self.instr.as_deref(),
                )?;
                return Ok(Some(LocatedRow {
                    partition,
                    key,
                    values,
                }));
            }
            match self.phase {
                ScanPhase::PartitionDone => {
                    let Some(partition) = self
                        .partition_list
                        .get(self.partition_pos)
                        .cloned()
                    else {
                        return Ok(None);
                    };
                    self.partition_pos += 1;
                    self.begin_partition(partition)?;
                }
                ScanPhase::Rows => {
                    self.refill_rows()?;
                }
                ScanPhase::IndexEntries => {
                    self.refill_index_probe()?;
                }
            }
        }
    }

    fn begin_partition(&mut self, partition: PartitionMeta) -> Result<(), DbError> {
        self.current_partition = Some(partition);
        self.resume = None;
        self.point_done = false;
        // Index range exhaustion is per-partition state: a partial chunk in
        // one partition says nothing about the next.
        self.index_range_done = false;
        match &self.access {
            AccessDecision::Point { key } => {
                let key = key.clone();
                let partition_id = self.current_partition.as_ref().expect("partition").id;
                if let Some(bytes) = self.read.get(partition_id, &key)? {
                    self.row_chunk.push_back((key, bytes));
                }
                self.phase = ScanPhase::PartitionDone;
            }
            AccessDecision::RowRange { start, end } => {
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
            AccessDecision::IndexRange { start, end, .. } => {
                self.resume = Some(start.clone());
                self.range_end = end.clone();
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
    pub(crate) fn reset_index_range(
        &mut self,
        start: Vec<u8>,
        end: Vec<u8>,
    ) -> Result<(), DbError> {
        let AccessDecision::IndexRange {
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
        access_start.extend_from_slice(&start);
        access_end.clear();
        access_end.extend_from_slice(&end);
        self.partition_pos = 0;
        self.current_partition = None;
        self.row_chunk.clear();
        self.index_chunk.clear();
        self.index_range_done = false;
        self.covering_rows.clear();
        self.resume = None;
        self.range_end = Vec::new();
        self.range_start = None;
        self.point_done = false;
        // PartitionDone restarts iteration: the next pull opens the first
        // partition fresh, which seeds resume/range/phase from the access
        // range exactly like a newly constructed scan.
        self.phase = ScanPhase::PartitionDone;
        Ok(())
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
            Point(Vec<u8>),
            RowRange(Vec<u8>, Vec<u8>),
            IndexRange(Vec<u8>, Vec<u8>, Vec<(trixdb_core::DataType, bool)>),
        }
        let shape = match &self.access {
            AccessDecision::Point { key } => AccessShape::Point(key.clone()),
            AccessDecision::RowRange { start, end } => {
                AccessShape::RowRange(start.clone(), end.clone())
            }
            AccessDecision::IndexRange {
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
        while let Some(partition) = self.partition_list.get(self.partition_pos).cloned() {
            self.partition_pos += 1;
            let partition_id = partition.id;
            match &shape {
                AccessShape::Point(key) => {
                    if let Some(bytes) = self.read.get(partition_id, key)? {
                        decode_scanned_row_into(
                            &bytes,
                            needed.as_deref(),
                            instr_ref,
                            &mut row.values,
                        )?;
                        sink(row)?;
                    }
                }
                AccessShape::RowRange(start, end) => {
                    let mut visitor = |key: &[u8], value: &[u8]| {
                        let _ = key;
                        decode_scanned_row_into(
                            value,
                            needed.as_deref(),
                            instr_ref,
                            &mut row.values,
                        )?;
                        sink(row)?;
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
                }
                AccessShape::IndexRange(start, end, index_columns) => {
                    let index_id = self.index_id()?;
                    // Mirror the pull path exactly: walk index entries in
                    // index order, probe the row by its primary key, skip
                    // entries whose row is gone.
                    let mut probe_error: Option<DbError> = None;
                    if let Some(instr) = instr_ref {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    self.read
                        .scan_visit(partition_id, start, end, &mut |index_key, _value| {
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
                                    sink(row)?;
                                    return Ok(true);
                                }
                                let suffix = index_key_pk_suffix(
                                    index_key,
                                    table_id,
                                    index_id,
                                    index_columns,
                                )?;
                                let row_key = row_key_for_pk_suffix(table_id, &suffix);
                                if let Some(bytes) = self.read.get(partition_id, &row_key)? {
                                    decode_scanned_row_into(
                                        &bytes,
                                        needed.as_deref(),
                                        instr_ref,
                                        &mut row.values,
                                    )?;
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
                        })?;
                    if let Some(error) = probe_error {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }

    /// Pull one chunk of row bytes for the current row-range scan. Fewer
    /// than a full chunk means the range is exhausted.
    fn refill_rows(&mut self) -> Result<(), DbError> {
        if self.desc {
            return self.refill_rows_reverse();
        }
        let partition = self.current_partition.as_ref().expect("partition").id;
        let start = self.resume.clone().expect("resume position");
        let end = self.range_end.clone();
        if start >= end {
            self.phase = ScanPhase::PartitionDone;
            return Ok(());
        }
        let mut count = 0usize;
        let copy_values = self.copy_values;
        let mut key_scratch = std::mem::take(&mut self.key_scratch);
        key_scratch.clear();
        let mut chunk: std::collections::VecDeque<(Vec<u8>, Vec<u8>)> =
            std::collections::VecDeque::new();
        self.read
            .scan_visit(partition, &start, &end, &mut |key, value| {
                key_scratch.clear();
                key_scratch.extend_from_slice(key);
                chunk.push_back((
                    Vec::new(),
                    if copy_values {
                        value.to_vec()
                    } else {
                        Vec::new()
                    },
                ));
                count += 1;
                if count >= SCAN_CHUNK {
                    Ok(trixdb_storage::Visit::Stop)
                } else {
                    Ok(trixdb_storage::Visit::Continue)
                }
            })?;
        let last_key = if count > 0 {
            Some(key_scratch.clone())
        } else {
            None
        };
        self.key_scratch = key_scratch;
        self.row_chunk = chunk;
        match last_key {
            Some(key) if count >= SCAN_CHUNK => {
                // Exclusive resume: key + zero byte skips exactly this key.
                let mut next = key;
                next.push(0);
                self.resume = Some(next);
            }
            _ => {
                self.phase = ScanPhase::PartitionDone;
            }
        }
        if self.row_chunk.is_empty() {
            self.phase = ScanPhase::PartitionDone;
        }
        Ok(())
    }

    /// Reverse counterpart of [`LazyScan::refill_rows`]: pulls one chunk in
    /// descending key order. The resume position is an EXCLUSIVE upper
    /// bound — after a chunk stops at its smallest yielded key K the next
    /// chunk scans `[start, K)`, so K is never re-emitted and no valid key
    /// is skipped (P3.1.3).
    fn refill_rows_reverse(&mut self) -> Result<(), DbError> {
        let partition = self.current_partition.as_ref().expect("partition").id;
        let start = self.range_start.clone().expect("range start");
        let end = self.resume.clone().expect("resume position");
        if start >= end {
            self.phase = ScanPhase::PartitionDone;
            return Ok(());
        }
        let mut count = 0usize;
        let copy_values = self.copy_values;
        let mut key_scratch = std::mem::take(&mut self.key_scratch);
        key_scratch.clear();
        let mut chunk: std::collections::VecDeque<(Vec<u8>, Vec<u8>)> =
            std::collections::VecDeque::new();
        // Keys arrive descending; the chunk drains in that same order. The
        // smallest key of the chunk is the LAST one visited — the scratch
        // therefore ends holding exactly the exclusive resume bound.
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
        self.read
            .scan_visit_reverse(partition, &start, &end, &mut |key, value| {
                key_scratch.clear();
                key_scratch.extend_from_slice(key);
                chunk.push_back((
                    Vec::new(),
                    if copy_values {
                        value.to_vec()
                    } else {
                        Vec::new()
                    },
                ));
                count += 1;
                if count >= SCAN_CHUNK {
                    Ok(trixdb_storage::Visit::Stop)
                } else {
                    Ok(trixdb_storage::Visit::Continue)
                }
            })?;
        let last_key = if count > 0 {
            Some(key_scratch.clone())
        } else {
            None
        };
        self.key_scratch = key_scratch;
        self.row_chunk = chunk;
        match last_key {
            Some(key) if count >= SCAN_CHUNK => {
                // Exclusive upper bound resume: [start, key) never re-emits
                // this key and never skips a valid one.
                self.resume = Some(key);
            }
            _ => {
                self.phase = ScanPhase::PartitionDone;
            }
        }
        if self.row_chunk.is_empty() {
            self.phase = ScanPhase::PartitionDone;
        }
        Ok(())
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
            let (value, next) = crate::keyutil::decode_canonical_key_component(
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
            let (value, next) = crate::keyutil::decode_canonical_key_component(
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
            if let Some(index_key) = self.index_chunk.pop_front() {
                // Record resume progress by the consumed index key. The
                // popped key's own allocation becomes the resume position —
                // every decode use of it finishes in the statements below
                // before the move, so tracking never clones (J2).
                macro_rules! track_resume {
                    ($key:expr) => {{
                        let mut next = $key;
                        next.push(0);
                        self.resume = Some(next);
                    }};
                }
                let AccessDecision::IndexRange { index_columns, .. } = &self.access else {
                    return Err(DbError::Internal(
                        "index scan phase without index access".into(),
                    ));
                };
                let suffix = index_key_pk_suffix(
                    &index_key,
                    self.table.id,
                    self.index_id()?,
                    index_columns,
                )?;
                let row_key = row_key_for_pk_suffix(self.table.id, &suffix);
                if self.covering.is_some() {
                    // Covering probe (J1): the row reconstructs from the
                    // index key itself — no base-row visit, no row-bytes
                    // copy, no payload decode. Index entries are written in
                    // the same commit as their base rows, so snapshot
                    // visibility is identical either way.
                    let values = self.decode_covering_row(&index_key)?;
                    track_resume!(index_key);
                    self.covering_rows.push_back((row_key, values));
                    return Ok(());
                }
                let partition = self.current_partition.as_ref().expect("partition").id;
                let probe_bytes = self.read.get(partition, &row_key)?;
                track_resume!(index_key);
                if let Some(bytes) = probe_bytes {
                    self.row_chunk.push_back((row_key, bytes));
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
            let partition = self.current_partition.as_ref().expect("partition").id;
            // Take the resume buffer rather than cloning it: the scan only
            // borrows the bounds for the duration of the visit, and the
            // per-entry progress update reassigns `resume` anyway — so the
            // clone was one allocation per probe for no benefit (J2).
            let start = self.resume.take().expect("resume position");
            let end = std::mem::take(&mut self.range_end);
            if start >= end {
                self.range_end = end;
                self.phase = ScanPhase::PartitionDone;
                return Ok(());
            }
            let mut count = 0usize;
            let mut entries: std::collections::VecDeque<Vec<u8>> =
                std::collections::VecDeque::new();
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let scan_outcome = self.read
                .scan_visit(partition, &start, &end, &mut |key, _value| {
                    entries.push_back(key.to_vec());
                    count += 1;
                    if count >= SCAN_CHUNK {
                        Ok(trixdb_storage::Visit::Stop)
                    } else {
                        Ok(trixdb_storage::Visit::Continue)
                    }
                });
            self.range_end = end;
            scan_outcome?;
            if count < SCAN_CHUNK {
                self.index_range_done = true;
            }
            if entries.is_empty() {
                self.phase = ScanPhase::PartitionDone;
                return Ok(());
            }
            self.index_chunk = entries;
            // Termination: consumed entries advance the resume position past
            // themselves; a partial chunk means the range is exhausted, so
            // the next refill finishes the partition without scanning.
            let _ = count;
        }
    }

    /// Count exactly the rows this scan would yield, without decoding any
    /// of them (J2 scan count). Visibility is identical to row production
    /// because the same merged-view visitors walk the same ranges — entries
    /// are counted as they arrive instead of decoded. Secondary-index scans
    /// replicate the pull path's base-row existence probe unless the scan
    /// is covering, where the atomic index/base commit invariant makes the
    /// entry count exactly the row count.
    pub(crate) fn count_rows_exact(&mut self) -> Result<u64, DbError> {
        enum AccessShape {
            Point(Vec<u8>),
            RowRange(Vec<u8>, Vec<u8>),
            IndexRange(Vec<u8>, Vec<u8>, Vec<(trixdb_core::DataType, bool)>),
        }
        let shape = match &self.access {
            AccessDecision::Point { key } => AccessShape::Point(key.clone()),
            AccessDecision::RowRange { start, end } => {
                AccessShape::RowRange(start.clone(), end.clone())
            }
            AccessDecision::IndexRange {
                start,
                end,
                index_columns,
                ..
            } => AccessShape::IndexRange(start.clone(), end.clone(), index_columns.clone()),
        };
        let instr = self.instr.clone();
        let desc = self.desc;
        let mut total: u64 = 0;
        while let Some(partition) = self.partition_list.get(self.partition_pos).cloned() {
            self.partition_pos += 1;
            let partition_id = partition.id;
            match &shape {
                AccessShape::Point(key) => {
                    if self.read.get(partition_id, key)?.is_some() {
                        total += 1;
                    }
                }
                AccessShape::RowRange(start, end) => {
                    let mut visitor = |_key: &[u8], _value: &[u8]| {
                        total += 1;
                        Ok(trixdb_storage::Visit::Continue)
                    };
                    if let Some(instr) = instr.as_deref() {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    if desc {
                        self.read
                            .scan_visit_reverse(partition_id, start, end, &mut visitor)?;
                    } else {
                        self.read
                            .scan_visit(partition_id, start, end, &mut visitor)?;
                    }
                }
                AccessShape::IndexRange(start, end, _index_columns) => {
                    // Counting needs neither values nor existence probes:
                    // index entries commit atomically with their base rows
                    // (the same invariant covering reconstruction depends
                    // on), so an entry inside the scanned range exists in
                    // this snapshot exactly when its row does. The base-row
                    // probe this replaces cost ~250ns per entry — several
                    // times the scan iteration itself.
                    if let Some(instr) = instr.as_deref() {
                        instr.stats.count(&instr.stats.scan_visit_calls, 1);
                    }
                    self.read
                        .scan_visit(partition_id, start, end, &mut |_index_key, _value| {
                            total += 1;
                            Ok(trixdb_storage::Visit::Continue)
                        })?;
                }
            }
        }
        Ok(total)
    }

    /// Ordering proof for merge joins (J3): when this scan is a
    /// single-column secondary-index range whose bounds are exactly one
    /// equality class — the start encodes the value and the end is its
    /// prefix successor — every entry in the range shares that first-column
    /// value, so the scan physically yields rows in ascending primary-key
    /// suffix order. The proof is structural over the encoded bounds, never
    /// inferred from predicate shape: range constructions that do not match
    /// the exact equality envelope are conservatively rejected. The pk
    /// suffix is unique by definition, so the returned ordering is a
    /// uniqueness proof as well. Multi-column and DESC-leading indexes are
    /// out of scope for v1 and return None.
    pub(crate) fn equality_pk_ordering(&self) -> Option<Vec<usize>> {
        equality_pk_ordering_of(&self.access, &self.table)
    }

    /// Whether this scan physically yields rows in ascending row-key order.
    /// Row-range and point scans do; secondary-index scans yield index order
    /// and must never back a sort-elimination claim.
    pub(crate) fn produces_row_order(&self) -> bool {
        matches!(
            self.access,
            AccessDecision::RowRange { .. } | AccessDecision::Point { .. }
        )
    }

    fn index_id(&self) -> Result<u32, DbError> {
        match &self.access {
            AccessDecision::IndexRange { index, .. } => Ok(index.id),
            _ => Err(DbError::Internal("not an index scan".into())),
        }
    }
}

/// Executor adapter over [`LazyScan`] (P3.3): yields decoded rows in scan
/// order with the table's schema. Pulling one row never materializes more
/// than a bounded chunk of the range behind it.
pub(crate) struct ScanExec {
    scan: LazyScan,
    schema: Vec<trixdb_core::ColumnMeta>,
    cancel: crate::cancel::Cancel,
    examined: u64,
}

impl ScanExec {
    pub(crate) fn new(
        scan: LazyScan,
        schema: Vec<trixdb_core::ColumnMeta>,
        cancel: crate::cancel::Cancel,
    ) -> Self {
        Self {
            scan,
            schema,
            cancel,
            examined: 0,
        }
    }
}

impl crate::executor::Executor for ScanExec {
    fn schema(&self) -> &[trixdb_core::ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<trixdb_core::Row>, DbError> {
        // Cancellation is polled at least every 256 examined rows, counting
        // every consumed input row — including ones a parent filter will
        // drop, since the scan itself does the examining here.
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        Ok(self
            .scan
            .next_row()?
            .map(|located| trixdb_core::Row::new(located.values)))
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
        let count = self.scan.count_rows_exact()?;
        self.examined = self.examined.saturating_add(count);
        self.cancel.check()?;
        Ok(Some(count))
    }
}
