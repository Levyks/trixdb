//! Access-path analysis, covering layouts, partition pruning, and LazyScan/ScanExec.

use std::collections::BTreeSet;

use trixdb_core::{DataType, DbError, PartitionId, PartitionMeta, Value};
use trixdb_storage::key_codec;
use trixdb_storage::{FrozenReadView, Transaction};

use crate::catalog::{
    TableDef, scan_partitions_visible,
};
use crate::controls::PlanInstrumentation;
use crate::expr::BoundExpr;
use crate::keyutil::{
    index_key_pk_suffix,
    row_key_for_pk_suffix,
};
use crate::partition::{
    CompareOp, TimestampComparison, bounds_from_comparisons, prune_partitions,
};

use super::{decode_scanned_row, decode_scanned_row_into};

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
    // Linear-scan small vectors, not hash maps: predicates in practice carry
    // zero to three column comparisons, where a Vec scan is several times
    // cheaper than SipHash insert+lookup and never allocates per entry. The
    // containers are only ever accessed per-column, never iterated as maps.
    equalities: Vec<(usize, Value)>,
    ranges: Vec<(usize, Vec<(RangeOp, Value)>)>,
    partition_comparisons: Vec<TimestampComparison>,
}

impl PredicateAnalysis {
    fn equality(&self, column: usize) -> Option<&Value> {
        self.equalities
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, v)| v)
    }

    fn insert_equality(&mut self, column: usize, value: Value) {
        if let Some(slot) = self.equalities.iter_mut().find(|(c, _)| *c == column) {
            slot.1 = value;
        } else {
            self.equalities.push((column, value));
        }
    }

    fn ranges_for(&self, column: usize) -> Option<&Vec<(RangeOp, Value)>> {
        self.ranges
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, r)| r)
    }

    fn push_range(&mut self, column: usize, item: (RangeOp, Value)) {
        if let Some(slot) = self.ranges.iter_mut().find(|(c, _)| *c == column) {
            slot.1.push(item);
        } else {
            self.ranges.push((column, vec![item]));
        }
    }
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
        DataType::Unsigned { .. } => matches!(probe, Value::Int64(_) | Value::Decimal(_)),
        DataType::Uuid => matches!(probe, Value::Varchar(_)),
        // Compared through their text forms, never probed.
        DataType::Json | DataType::Enum { .. } | DataType::TimestampLtz { .. } => false,
        DataType::Int64 | DataType::Decimal { .. } => {
            matches!(probe, Value::Int64(_) | Value::Decimal(_))
        }
        DataType::Float64 => matches!(
            probe,
            Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
        ),
        DataType::Varchar { .. } => matches!(probe, Value::Varchar(_)),
        DataType::Timestamp { .. } | DataType::Date | DataType::DateOnly => {
            matches!(probe, Value::Timestamp(_))
        }
        DataType::TimestampTz { .. } => matches!(probe, Value::TimestampTz { .. }),
        DataType::Time { .. } => matches!(probe, Value::Time(_)),
        DataType::IntervalYm { .. } => matches!(probe, Value::IntervalYm(_)),
        DataType::IntervalDs { .. } => matches!(probe, Value::IntervalDs(_)),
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
            Some(Value::Decimal(trixdb_core::Decimal::from(*v)))
        }
        (DataType::Unsigned { .. }, Value::Decimal(v)) => Some(Value::Decimal(*v)),
        (DataType::Unsigned { .. }, Value::Int64(v)) => {
            Some(Value::Decimal(trixdb_core::Decimal::from(*v)))
        }
        (DataType::Uuid, Value::Varchar(v)) => Some(Value::Varchar(v.to_ascii_lowercase())),
        (DataType::Int64, Value::Int64(v)) => Some(Value::Int64(*v)),
        (DataType::Int64, Value::Decimal(v)) => {
            if !v.fract().is_zero() {
                return None;
            }
            v.to_i64().map(Value::Int64)
        }
        (DataType::Float64, Value::Float64(v)) if v.is_finite() => Some(Value::Float64(*v)),
        (DataType::Float64, Value::Int64(v)) => Some(Value::Float64(*v as f64)),
        (DataType::Float64, Value::Decimal(v)) => {
            let converted = v.to_f64();
            converted.is_finite().then_some(Value::Float64(converted))
        }
        (DataType::Varchar { .. }, Value::Varchar(v)) => Some(Value::Varchar(v.clone())),
        // Temporal probes keep full microsecond precision. Stored DATE values
        // are second-aligned by assignment coercion, but exactness must not
        // rely on that: a fractional probe compares exactly in the index,
        // which is what makes indexed and unindexed results agree.
        (DataType::Timestamp { .. } | DataType::Date, Value::Timestamp(v)) => {
            Some(Value::Timestamp(*v))
        }
        // The key orders by instant alone, so the probe offset is immaterial.
        (DataType::TimestampTz { .. }, Value::TimestampTz { .. })
        | (DataType::Time { .. }, Value::Time(_))
        | (DataType::IntervalYm { .. }, Value::IntervalYm(_))
        | (DataType::IntervalDs { .. }, Value::IntervalDs(_)) => Some(probe.clone()),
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
        out.insert_equality(column_idx, value.clone());
    }
    out.push_range(column_idx, (op, value.clone()));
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
    let sc = crate::session::st_clock_pub();
    let analysis = analyze_predicate(predicate, table);
    crate::session::st_add_extra(7, crate::session::st_elapsed_pub(sc));
    let mut out = Vec::new();
    let mut examined = 0u64;
    for partition in partitions {
        // Cancellation is polled per partition batch and per scanned row in
        // the range helpers below; a point lookup examines one key.
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let sc = crate::session::st_clock_pub();
        let lookup_key = full_pk_lookup_key(table, &analysis);
        crate::session::st_add_extra(8, crate::session::st_elapsed_pub(sc));
        if !force_base && let Some(key) = lookup_key {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.point_scans, 1);
            }
            let sc = crate::session::st_clock_pub();
            let mut decoded: Option<Vec<Value>> = None;
            let found = view.get_with(partition.id, &key, &mut |bytes| {
                let sc_dec = crate::session::st_clock_pub();
                decoded = Some(decode_scanned_row(bytes, needed_columns, instr)?);
                crate::session::st_add_extra(6, crate::session::st_elapsed_pub(sc_dec));
                Ok(())
            })?;
            crate::session::st_add_extra(5, crate::session::st_elapsed_pub(sc));
            if found && let Some(values) = decoded {
                out.push(LocatedRow {
                    partition: partition.id,
                    key,
                    values,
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

/// One ORDER BY term over a table column.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScanOrderKey {
    pub column: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

/// Whether reading row keys forward (`false`) or backward (`true`) satisfies
/// `keys`, which must be a primary-key prefix in one direction.
fn pk_order_direction(table: &TableDef, keys: &[ScanOrderKey]) -> Option<bool> {
    if keys.len() > table.primary_key.len() {
        return None;
    }
    let reverse = keys.first()?.desc;
    keys.iter()
        .zip(&table.primary_key)
        .all(|(key, column)| key.column == *column && key.desc == reverse)
        .then_some(reverse)
}

/// Whether walking `index` forward or backward satisfies `keys`. Leading
/// index columns pinned by an equality are constants and may be skipped; past
/// the last index column, entries order by primary key ascending.
fn index_order_direction(
    table: &TableDef,
    index: &crate::catalog::IndexDef,
    keys: &[ScanOrderKey],
    analysis: &PredicateAnalysis,
) -> Option<bool> {
    let mut position = 0;
    while position < index.columns.len()
        && analysis.equality(index.columns[position].column_idx).is_some()
        && keys
            .first()
            .is_some_and(|key| key.column != index.columns[position].column_idx)
    {
        position += 1;
    }
    let mut pk = table.primary_key.iter();
    let mut reverse = None;
    for key in keys {
        let (column, stored_desc) = match index.columns.get(position) {
            Some(column) => (column.column_idx, column.desc),
            None => (*pk.next()?, false),
        };
        position += 1;
        if column != key.column {
            return None;
        }
        let direction = key.desc != stored_desc;
        if *reverse.get_or_insert(direction) != direction {
            return None;
        }
        // NULL encodes below every value, and a descending column inverts the
        // bytes, so the scan meets NULLs first exactly when this holds.
        let definition = table.columns.get(column)?;
        let never_null = !definition.nullable
            || analysis.equality(column).is_some()
            || analysis.ranges_for(column).is_some();
        if !never_null && key.nulls_first != (stored_desc == direction) {
            return None;
        }
    }
    reverse
}

fn full_pk_lookup_key(table: &TableDef, analysis: &PredicateAnalysis) -> Option<Vec<u8>> {
    if table.primary_key.is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(table.primary_key.len());
    for column in &table.primary_key {
        let value = analysis.equality(*column)?.clone();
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
        if let Some(value) = analysis.equality(*column_idx) {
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
        && let Some(ranges) = analysis.ranges_for(column_idx)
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
            .equality(column_idx)
            .cloned()
            .map(|value| (value, true));
        let mut upper = lower.clone();
        if lower.is_none()
            && let Some(ranges) = analysis.ranges_for(column_idx)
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
                // Mutation consumers (UPDATE/DELETE) locate rows through
                // this scan and delete by `key`, so the row key must always
                // be reconstructed. Deriving it is byte slicing plus a
                // prefix concatenation — the covering win is avoiding the
                // base-row fetch, which is unaffected.
                let suffix = index_key_pk_suffix(key, table_id, index_id, &index_columns)?;
                out.push(LocatedRow {
                    partition,
                    key: row_key_for_pk_suffix(table_id, &suffix),
                    values,
                });
                return Ok(());
            }
            let suffix = index_key_pk_suffix(key, table_id, index_id, &index_columns)?;
            let row_key = row_key_for_pk_suffix(table_id, &suffix);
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
    if let Some(error) = walk_error {
        return Err(error);
    }
    Ok(())
}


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
            | trixdb_core::DataType::Timestamp { .. }
            | trixdb_core::DataType::Date
            | trixdb_core::DataType::Bool
            | trixdb_core::DataType::Varchar { .. }
            | trixdb_core::DataType::Bytes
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
    /// Reverse row-range scans walk each partition descending, resuming by
    /// exclusive upper bound (P3.1.3). Only the planner's ordering analysis
    /// may set this; scan order is otherwise the forward physical order.
    desc: bool,
    /// Reusable scratch holding the last visited scan key — the resume
    /// position source. Reused across chunks so resume tracking never
    /// allocates per row (P3.2 scratch reuse).
    key_scratch: Vec<u8>,
    /// Decoded rows of the current chunk that passed the filter. Row bytes
    /// are decoded inside the storage visitor, straight from its borrowed
    /// slices; keys and raw bytes are retained only for callers that need
    /// the physical row (mutation and `FOR UPDATE`).
    row_chunk: std::collections::VecDeque<ChunkRow>,
    /// Row buffers handed back by consumers, reused by later chunks so a
    /// scan settles on a bounded set of allocations.
    spare: Vec<Vec<Value>>,
    /// Rows the next chunk may hold. Starts small so an early-stopping
    /// consumer does not pay for rows it never reads.
    chunk_limit: usize,
    /// Residual predicate evaluated by the scan itself.
    filter: Option<ScanFilter>,
    /// Whether chunk rows must carry their physical key.
    keep_keys: bool,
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
    /// Optional tracker populated with `(partition_id, row_key, raw_bytes)` for
    /// `SELECT ... FOR UPDATE` row locking without altering row schemas.
    last_row_loc: Option<std::sync::Arc<std::sync::Mutex<Option<RowLocation>>>>,
}

pub(crate) type RowLocation = (trixdb_core::PartitionId, Vec<u8>, Vec<u8>);

struct ChunkRow {
    key: Vec<u8>,
    bytes: Vec<u8>,
    values: Vec<Value>,
}

#[derive(Debug, Clone)]
pub(crate) enum RawCmpOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

impl RawCmpOp {
    #[inline]
    pub(crate) fn matches_ord(&self, ord: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering;
        match self {
            Self::Eq => ord == Ordering::Equal,
            Self::NotEq => ord != Ordering::Equal,
            Self::Lt => ord == Ordering::Less,
            Self::LtEq => ord != Ordering::Greater,
            Self::Gt => ord == Ordering::Greater,
            Self::GtEq => ord != Ordering::Less,
        }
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
        op: RawCmpOp,
        rhs: i64,
    },
    Timestamp {
        col: usize,
        op: RawCmpOp,
        rhs: i64,
    },
    Varchar {
        col: usize,
        op: RawCmpOp,
        rhs: String,
    },
    Bool {
        col: usize,
        op: RawCmpOp,
        rhs: bool,
    },
    Float64 {
        col: usize,
        op: RawCmpOp,
        rhs: f64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawEvalResult {
    Accept,
    Reject,
    Fallback,
}

fn compile_raw_preds(expr: &BoundExpr) -> Option<Vec<RawSlicePred>> {
    fn flip_op(op: &sqlparser::ast::BinaryOperator) -> Option<RawCmpOp> {
        use sqlparser::ast::BinaryOperator;
        match op {
            BinaryOperator::Eq => Some(RawCmpOp::Eq),
            BinaryOperator::NotEq => Some(RawCmpOp::NotEq),
            BinaryOperator::Lt => Some(RawCmpOp::Gt),
            BinaryOperator::LtEq => Some(RawCmpOp::GtEq),
            BinaryOperator::Gt => Some(RawCmpOp::Lt),
            BinaryOperator::GtEq => Some(RawCmpOp::LtEq),
            _ => None,
        }
    }
    fn norm_op(op: &sqlparser::ast::BinaryOperator) -> Option<RawCmpOp> {
        use sqlparser::ast::BinaryOperator;
        match op {
            BinaryOperator::Eq => Some(RawCmpOp::Eq),
            BinaryOperator::NotEq => Some(RawCmpOp::NotEq),
            BinaryOperator::Lt => Some(RawCmpOp::Lt),
            BinaryOperator::LtEq => Some(RawCmpOp::LtEq),
            BinaryOperator::Gt => Some(RawCmpOp::Gt),
            BinaryOperator::GtEq => Some(RawCmpOp::GtEq),
            _ => None,
        }
    }
    fn push_cmp(
        col: usize,
        ty: &DataType,
        op: RawCmpOp,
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
            (DataType::Varchar { .. }, Value::Varchar(rhs)) => {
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
    fn collect(e: &BoundExpr, out: &mut Vec<RawSlicePred>) -> bool {
        match e {
            BoundExpr::Binary {
                left,
                op: sqlparser::ast::BinaryOperator::And,
                right,
            } => collect(left, out) && collect(right, out),
            BoundExpr::IsNull { expr, negated } => {
                if let BoundExpr::Column { index, .. } = expr.as_ref() {
                    out.push(RawSlicePred::IsNull {
                        col: *index,
                        negated: *negated,
                    });
                    true
                } else {
                    false
                }
            }
            BoundExpr::Binary { left, op, right } => {
                match (left.as_ref(), right.as_ref()) {
                    (BoundExpr::Column { index, data_type }, BoundExpr::Literal(val)) => {
                        let Some(raw_op) = norm_op(op) else {
                            return false;
                        };
                        push_cmp(*index, data_type, raw_op, val, out)
                    }
                    (BoundExpr::Literal(val), BoundExpr::Column { index, data_type }) => {
                        let Some(raw_op) = flip_op(op) else {
                            return false;
                        };
                        push_cmp(*index, data_type, raw_op, val, out)
                    }
                    _ => false,
                }
            }
            BoundExpr::Between {
                expr,
                negated: false,
                low,
                high,
            } => {
                if let (
                    BoundExpr::Column { index, data_type },
                    BoundExpr::Literal(lo),
                    BoundExpr::Literal(hi),
                ) = (expr.as_ref(), low.as_ref(), high.as_ref())
                {
                    push_cmp(*index, data_type, RawCmpOp::GtEq, lo, out)
                        && push_cmp(*index, data_type, RawCmpOp::LtEq, hi, out)
                } else {
                    false
                }
            }
            _ => false,
        }
    }
    let mut out = Vec::new();
    if collect(expr, &mut out) && !out.is_empty() {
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
                RawCol::Value(v) => op.matches_ord(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Timestamp { col, op, rhs } => match raw.col_timestamp(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.matches_ord(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Varchar { col, op, rhs } => match raw.col_str(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.matches_ord(v.cmp(rhs.as_str())),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Bool { col, op, rhs } => match raw.col_bool(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => op.matches_ord(v.cmp(rhs)),
                RawCol::Fallback => return Ok(RawEvalResult::Fallback),
            },
            RawSlicePred::Float64 { col, op, rhs } => match raw.col_f64(*col)? {
                RawCol::Null => false,
                RawCol::Value(v) => match v.partial_cmp(rhs) {
                    Some(ord) => op.matches_ord(ord),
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
    cancel: crate::cancel::Cancel,
    scratch: trixdb_core::Row,
    examined: u64,
}

impl ScanFilter {
    fn new(
        predicate: BoundExpr,
        width: usize,
        needed_columns: Option<&[bool]>,
        cancel: crate::cancel::Cancel,
    ) -> Self {
        let mut referenced = Vec::new();
        crate::executor::collect_expr_columns(&predicate, &mut referenced);
        let mut mask = vec![false; width];
        for column in referenced {
            if let Some(slot) = mask.get_mut(column) {
                *slot = true;
            }
        }
        let complete = needed_columns
            .is_some_and(|needed| needed.iter().zip(&mask).all(|(needed, have)| !needed || *have));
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
        Ok(self.predicate.eval(row, None)?.truthy() == Some(true))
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
                    if let Some(instr) = instr {
                        instr.stats.count(&instr.stats.projected_row_decodes, 1);
                    }
                    return Ok(false);
                }
                RawEvalResult::Accept => {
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
                                *value = Value::Bytes(super::OMITTED_SLOT_POISON.to_vec());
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
pub(crate) enum UniqueKey {
    Primary,
    Index(crate::catalog::IndexDef),
}

/// Point lookups of one unpartitioned table by a unique key, without building
/// a predicate or a scan per key.
pub(crate) struct UniqueProbe {
    read: std::sync::Arc<FrozenReadView>,
    table: std::sync::Arc<TableDef>,
    key: UniqueKey,
    partition: PartitionId,
    needed_columns: Option<Vec<bool>>,
    filter: Option<ScanFilter>,
    instr: Option<std::sync::Arc<PlanInstrumentation>>,
}

impl UniqueProbe {
    pub(crate) fn new(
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
    pub(crate) fn push_filter(&mut self, predicate: BoundExpr, cancel: crate::cancel::Cancel) {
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
        let columns: &[crate::catalog::IndexColumnDef] = match &self.key {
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
            let data_type = &self.table.columns[column].data_type;
            let Some(value) = convert_probe_value(value, data_type) else {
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
                            self.table.columns[column.column_idx].data_type.clone(),
                            column.desc,
                        )
                    })
                    .collect::<Vec<_>>();
                let suffix =
                    index_key_pk_suffix(&entry, self.table.id, index.id, &index_columns)?;
                row_key = row_key_for_pk_suffix(self.table.id, &suffix);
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
    pub(crate) fn push_filter(&mut self, predicate: BoundExpr, cancel: crate::cancel::Cancel) {
        let predicate = match self.filter.take() {
            Some(filter) => BoundExpr::Binary {
                left: Box::new(filter.predicate),
                op: sqlparser::ast::BinaryOperator::And,
                right: Box::new(predicate),
            },
            None => predicate,
        };
        self.filter = Some(ScanFilter::new(
            predicate,
            self.table.columns.len(),
            self.needed_columns.as_deref(),
            cancel,
        ));
    }

    pub(crate) fn has_filter(&self) -> bool {
        self.filter.is_some()
    }

    /// Make the scan yield rows in `keys` order, if a key or index order
    /// provides it. `predicate` is what the scan's rows are filtered by;
    /// `limited` says the consumer stops early, which is what makes walking a
    /// whole index (one row probe per entry) cheaper than scanning and
    /// sorting. Returns false, leaving the scan unchanged, when it cannot.
    pub(crate) fn order_by(
        &mut self,
        keys: &[ScanOrderKey],
        predicate: Option<&BoundExpr>,
        limited: bool,
    ) -> bool {
        if keys.is_empty() || self.partition_list.len() != 1 || self.last_row_loc.is_some() {
            return false;
        }
        if self
            .instr
            .as_ref()
            .is_some_and(|instr| instr.controls.force_base_scan)
        {
            return false;
        }
        let analysis = analyze_predicate(predicate, &self.table);
        match &self.access {
            AccessDecision::Point { .. } => true,
            AccessDecision::RowRange { start, end } => {
                if let Some(reverse) = pk_order_direction(&self.table, keys) {
                    self.desc = reverse;
                    return true;
                }
                let full = *start == key_codec::row_prefix(self.table.id)
                    && *end == key_codec::row_prefix_end(self.table.id);
                if !full || !limited {
                    return false;
                }
                let found = self.table.physical_indexes().find_map(|index| {
                    let reverse = index_order_direction(&self.table, index, keys, &analysis)?;
                    Some((index.clone(), reverse))
                });
                let Some((index, reverse)) = found else {
                    return false;
                };
                let start = key_codec::index_prefix(self.table.id, index.id);
                let Some(end) = key_codec::prefix_successor(&start) else {
                    return false;
                };
                let index_columns = index
                    .columns
                    .iter()
                    .map(|column| {
                        (
                            self.table.columns[column.column_idx].data_type.clone(),
                            column.desc,
                        )
                    })
                    .collect::<Vec<_>>();
                self.covering = analyze_covering(
                    &self.table,
                    &index,
                    &index_columns,
                    self.needed_columns.as_deref(),
                    None,
                )
                .map(std::sync::Arc::new);
                self.access = AccessDecision::IndexRange {
                    index,
                    start,
                    end,
                    index_columns,
                };
                self.desc = reverse;
                true
            }
            AccessDecision::IndexRange { index, .. } => {
                match index_order_direction(&self.table, index, keys, &analysis) {
                    Some(reverse) => {
                        self.desc = reverse;
                        true
                    }
                    None => false,
                }
            }
        }
    }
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
            desc,
            instr,
            key_scratch: Vec::new(),
            row_chunk: std::collections::VecDeque::new(),
            spare: Vec::new(),
            chunk_limit: FIRST_CHUNK,
            filter: None,
            keep_keys: false,
            index_chunk: std::collections::VecDeque::new(),
            index_range_done: false,
            resume: None,
            range_start: None,
            range_end: Vec::new(),
            phase: ScanPhase::PartitionDone,
            point_done: false,
            last_row_loc: None,
        }
    }

    pub(crate) fn with_row_loc_tracker(
        mut self,
        tracker: std::sync::Arc<std::sync::Mutex<Option<RowLocation>>>,
    ) -> Self {
        // FOR UPDATE needs physical base row keys & raw bytes; disable covering decode.
        self.covering = None;
        self.last_row_loc = Some(tracker);
        self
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
            desc: false,
            instr,
            key_scratch: Vec::new(),
            row_chunk: std::collections::VecDeque::new(),
            spare: Vec::new(),
            chunk_limit: FIRST_CHUNK,
            filter: None,
            keep_keys: false,
            index_chunk: std::collections::VecDeque::new(),
            index_range_done: false,
            resume: None,
            range_start: None,
            range_end: Vec::new(),
            phase: ScanPhase::PartitionDone,
            point_done: false,
            last_row_loc: None,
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
        self.keep_keys = true;
        loop {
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
            if let Some(row) = self.row_chunk.pop_front() {
                let partition = self
                    .current_partition
                    .as_ref()
                    .expect("active partition")
                    .id;
                return Ok(Some(LocatedRow {
                    partition,
                    key: row.key,
                    values: row.values,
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

    /// Scratch-reusing variant of [`LazyScan::next_row`] that decodes directly
    /// into caller-owned `out` without allocating a fresh `Vec<Value>` per row.
    pub fn next_row_into(&mut self, out: &mut Vec<Value>) -> Result<bool, DbError> {
        loop {
            if let Some((_key, values)) = self.covering_rows.pop_front() {
                out.clear();
                out.extend(values);
                return Ok(true);
            }
            if let Some(mut row) = self.row_chunk.pop_front() {
                std::mem::swap(out, &mut row.values);
                if self.spare.len() < MAX_CHUNK {
                    self.spare.push(row.values);
                }
                if let Some(tracker) = &self.last_row_loc {
                    let pid = self
                        .current_partition
                        .as_ref()
                        .map_or(0, |part| part.id);
                    *tracker.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((pid, row.key, row.bytes));
                }
                return Ok(true);
            }
            match self.phase {
                ScanPhase::PartitionDone => {
                    let Some(partition) = self
                        .partition_list
                        .get(self.partition_pos)
                        .cloned()
                    else {
                        return Ok(false);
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
                let read = std::sync::Arc::clone(&self.read);
                let mut buffered: Result<(), DbError> = Ok(());
                let found = read.get_with(partition_id, &key, &mut |bytes| {
                    buffered = self.buffer_row_slice(&key, bytes);
                    Ok(())
                })?;
                if found {
                    buffered?;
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
                if self.desc {
                    self.resume = Some(end.clone());
                    self.range_start = Some(start.clone());
                } else {
                    self.resume = Some(start.clone());
                }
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
        self.chunk_limit = FIRST_CHUNK;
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
        let index_id = self.index_id();
        let filter = &mut self.filter;
        while let Some(partition) = self.partition_list.get(self.partition_pos).cloned() {
            self.partition_pos += 1;
            let partition_id = partition.id;
            match &shape {
                AccessShape::Point(key) => {
                    let mut accepted = false;
                    self.read.get_with(partition_id, key, &mut |bytes| {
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
                }
                AccessShape::RowRange(start, end) => {
                    let mut visitor = |key: &[u8], value: &[u8]| {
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
                    let mut visitor = |index_key: &[u8], _value: &[u8]| {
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
                                let suffix = index_key_pk_suffix(
                                    index_key,
                                    table_id,
                                    index_id,
                                    index_columns,
                                )?;
                                let row_key = row_key_for_pk_suffix(table_id, &suffix);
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
                    if let Some(error) = probe_error {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }

    /// Decode one fetched base row slice into the chunk if the filter accepts it.
    fn buffer_row_slice(&mut self, key: &[u8], bytes: &[u8]) -> Result<(), DbError> {
        let mut values = self.spare.pop().unwrap_or_default();
        if decode_accepted(
            self.filter.as_mut(),
            bytes,
            self.needed_columns.as_deref(),
            self.instr.as_deref(),
            &mut values,
        )? {
            let tracked = self.last_row_loc.is_some();
            self.row_chunk.push_back(ChunkRow {
                key: if self.keep_keys || tracked {
                    key.to_vec()
                } else {
                    Vec::new()
                },
                bytes: if tracked { bytes.to_vec() } else { Vec::new() },
                values,
            });
        } else {
            self.spare.push(values);
        }
        Ok(())
    }

    /// Fill the chunk from the current row-range scan, decoding accepted rows
    /// inside the visitor. A reverse scan resumes from an EXCLUSIVE upper
    /// bound — the smallest key visited — so no key is repeated or skipped
    /// (P3.1.3); a forward scan resumes just past the largest.
    fn refill_rows(&mut self) -> Result<(), DbError> {
        let partition = self.current_partition.as_ref().expect("partition").id;
        let (start, end) = if self.desc {
            (
                self.range_start.clone().expect("range start"),
                self.resume.take().expect("resume position"),
            )
        } else {
            (
                self.resume.take().expect("resume position"),
                self.range_end.clone(),
            )
        };
        if start >= end {
            self.phase = ScanPhase::PartitionDone;
            return Ok(());
        }
        if self.desc
            && let Some(instr) = &self.instr
        {
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
        let limit = self.chunk_limit;
        self.chunk_limit = (limit * 4).min(MAX_CHUNK);
        let keep_keys = self.keep_keys || self.last_row_loc.is_some();
        let tracked = self.last_row_loc.is_some();
        let mut last = std::mem::take(&mut self.key_scratch);
        let mut stopped = false;
        let filter = &mut self.filter;
        let needed = self.needed_columns.as_deref();
        let instr = self.instr.as_deref();
        let spare = &mut self.spare;
        let chunk = &mut self.row_chunk;
        let mut values = spare.pop().unwrap_or_default();
        let mut visitor = |key: &[u8], bytes: &[u8]| {
            if decode_accepted(filter.as_mut(), bytes, needed, instr, &mut values)? {
                chunk.push_back(ChunkRow {
                    key: if keep_keys { key.to_vec() } else { Vec::new() },
                    bytes: if tracked { bytes.to_vec() } else { Vec::new() },
                    values: std::mem::replace(&mut values, spare.pop().unwrap_or_default()),
                });
                if chunk.len() >= limit {
                    last.clear();
                    last.extend_from_slice(key);
                    stopped = true;
                    return Ok(trixdb_storage::Visit::Stop);
                }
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
        self.spare.push(values);
        if stopped {
            let mut next = last.clone();
            if !self.desc {
                // Exclusive resume: key + zero byte skips exactly this key.
                next.push(0);
            }
            self.resume = Some(next);
        } else {
            self.phase = ScanPhase::PartitionDone;
        }
        self.key_scratch = last;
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
                // A reverse scan resumes from the key itself, its exclusive
                // upper bound.
                macro_rules! track_resume {
                    ($key:expr) => {{
                        let mut next = $key;
                        if !self.desc {
                            next.push(0);
                        }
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
                    let mut values = trixdb_storage::profile::timed(
                        trixdb_storage::profile::Phase::KeyDecode,
                        || self.decode_covering_row(&index_key),
                    )?;
                    track_resume!(index_key);
                    if let Some(filter) = self.filter.as_mut()
                        && !filter.accepts_values(&mut values)?
                    {
                        continue;
                    }
                    self.covering_rows.push_back((row_key, values));
                    return Ok(());
                }
                let partition = self.current_partition.as_ref().expect("partition").id;
                let read = std::sync::Arc::clone(&self.read);
                let mut buffered = false;
                let mut buf_err: Result<(), DbError> = Ok(());
                let found = trixdb_storage::profile::timed(
                    trixdb_storage::profile::Phase::BaseGet,
                    || {
                        read.get_with(partition, &row_key, &mut |bytes| {
                            let len_before = self.row_chunk.len();
                            buf_err = self.buffer_row_slice(&row_key, bytes);
                            buffered = self.row_chunk.len() > len_before;
                            Ok(())
                        })
                    },
                )?;
                track_resume!(index_key);
                if found {
                    buf_err?;
                    if buffered {
                        return Ok(());
                    }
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
            let mut entries: std::collections::VecDeque<Vec<u8>> =
                std::collections::VecDeque::new();
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let mut visitor = |key: &[u8], _value: &[u8]| {
                entries.push_back(key.to_vec());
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
            if !self.desc {
                self.range_end = end;
            }
            scan_outcome?;
            if count < limit {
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
    pub(crate) fn with_row_loc_tracker(
        mut self,
        tracker: std::sync::Arc<std::sync::Mutex<Option<RowLocation>>>,
    ) -> Self {
        self.scan = self.scan.with_row_loc_tracker(tracker);
        self
    }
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

    fn next_into(&mut self, out: &mut crate::executor::RowBuf) -> Result<bool, DbError> {
        // Cancellation is polled at least every 256 examined rows, counting
        // every consumed input row — including ones a parent filter will
        // drop, since the scan itself does the examining here.
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        self.scan.next_row_into(out.values_mut())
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
        let count = self.scan.count_rows_exact()?;
        self.examined = self.examined.saturating_add(count);
        self.cancel.check()?;
        Ok(Some(count))
    }
}
