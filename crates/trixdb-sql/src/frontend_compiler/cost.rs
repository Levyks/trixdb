//! Join selection from gathered statistics (P8.5). Without statistics for both
//! sides the planner keeps the indexed nested loop.

use super::ReadContext;
use super::compiled::{Node, ScanNode};
use crate::catalog::TableDef;
use trixdb_compiler_port::Frame;
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::{ExprKind, ExprRef};

/// Relative costs, calibrated on the join probe (`examples/join_lab.rs`): one
/// index probe per outer row, one row reached through it, one inner row read
/// into a hash table, and one lookup in that table.
const PROBE: u128 = 10;
const MATCH: u128 = 6;
const BUILD: u128 = 7;
const LOOKUP: u128 = 1;
/// Assumed bytes per hashed row, for the memory budget test.
const HASH_ROW_BYTES: u64 = 256;

/// What statistics say about the outer input.
pub(super) struct OuterEstimate {
    pub(super) rows: u64,
    table_id: u32,
    table_version: u64,
}

/// Rows a base-table input is expected to produce, using the most selective
/// `column = literal` conjunct of its scan predicate. Any other input shape is
/// unknown.
pub(super) fn estimate_outer(
    node: &Node,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Option<OuterEstimate> {
    match node {
        Node::Selection(selection) => estimate_outer(&selection.input, ctx, frame),
        Node::Scan(scan) => estimate_scan(scan, ctx, frame),
        _ => None,
    }
}

fn table_stats(
    table_id: u32,
    table_version: u64,
    ctx: &ReadContext<'_, '_>,
) -> Option<std::sync::Arc<trixdb_catalog::TableStats>> {
    let extra = ctx
        .pending_stat_churn
        .and_then(|map| map.get(&table_id).copied())
        .unwrap_or(0);
    ctx.catalog
        .statistics()
        .get_with_pending_churn(table_id, table_version, extra)
}

#[derive(Default)]
struct ColumnBounds {
    equality: Option<Vec<u8>>,
    lower: Option<(Vec<u8>, bool)>,
    upper: Option<(Vec<u8>, bool)>,
}

impl ColumnBounds {
    fn lower(&mut self, key: Vec<u8>, inclusive: bool) {
        match &mut self.lower {
            Some((current, current_inclusive)) => {
                if key > *current {
                    *current = key;
                    *current_inclusive = inclusive;
                } else if key == *current {
                    *current_inclusive = *current_inclusive && inclusive;
                }
            }
            None => self.lower = Some((key, inclusive)),
        }
    }

    fn upper(&mut self, key: Vec<u8>, inclusive: bool) {
        match &mut self.upper {
            Some((current, current_inclusive)) => {
                if key < *current {
                    *current = key;
                    *current_inclusive = inclusive;
                } else if key == *current {
                    *current_inclusive = *current_inclusive && inclusive;
                }
            }
            None => self.upper = Some((key, inclusive)),
        }
    }

    fn record(&mut self, op: trixdb_ir::CompareOp, key: Vec<u8>) {
        use trixdb_ir::CompareOp;
        match op {
            CompareOp::Eq => self.equality = Some(key),
            CompareOp::Gt => self.lower(key, false),
            CompareOp::GtEq => self.lower(key, true),
            CompareOp::Lt => self.upper(key, false),
            CompareOp::LtEq => self.upper(key, true),
            CompareOp::NotEq => {}
        }
    }
}

fn canonical_key(data_type: &trixdb_core::DataType, value: &trixdb_core::Value) -> Option<Vec<u8>> {
    let domain = trixdb_core::Domain::from_data_type(data_type).ok()?;
    let canonical = trixdb_core::probe_domain_key(data_type, &domain, value)?;
    Some(trixdb_catalog::ColumnStats::key_of(&canonical))
}

fn collect_predicate_bounds(
    expr: ExprRef<'_>,
    bounds: &mut std::collections::BTreeMap<usize, ColumnBounds>,
) {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_predicate_bounds(left, bounds);
            collect_predicate_bounds(right, bounds);
        }
        ExprKind::Binary { left, op, right } => {
            let Some(comparison) = op.comparison() else {
                return;
            };
            match (left.node(), right.node()) {
                (
                    ExprKind::Column {
                        index, data_type, ..
                    },
                    ExprKind::Literal(value),
                ) => {
                    if let Some(key) = canonical_key(data_type, value) {
                        bounds.entry(*index).or_default().record(comparison, key);
                    }
                }
                (
                    ExprKind::Literal(value),
                    ExprKind::Column {
                        index, data_type, ..
                    },
                ) => {
                    if let Some(key) = canonical_key(data_type, value) {
                        bounds
                            .entry(*index)
                            .or_default()
                            .record(comparison.flip(), key);
                    }
                }
                _ => {}
            }
        }
        ExprKind::Between {
            expr: subject,
            negated: false,
            low,
            high,
        } => {
            if let (
                ExprKind::Column {
                    index, data_type, ..
                },
                ExprKind::Literal(low),
                ExprKind::Literal(high),
            ) = (subject.node(), low.node(), high.node())
            {
                let entry = bounds.entry(*index).or_default();
                if let Some(key) = canonical_key(data_type, low) {
                    entry.record(trixdb_ir::CompareOp::GtEq, key);
                }
                if let Some(key) = canonical_key(data_type, high) {
                    entry.record(trixdb_ir::CompareOp::LtEq, key);
                }
            }
        }
        _ => {}
    }
}

fn estimate_scan(
    scan: &ScanNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Option<OuterEstimate> {
    let stats = table_stats(scan.table.id, scan.table.definition_version, ctx)?;
    let mut rows = stats.rows;
    // A value that cannot be filled in fails the scan itself; no estimate here.
    let predicate = frame.option(&scan.predicate).ok()?;
    let mut bounds = std::collections::BTreeMap::new();
    if let Some(predicate) = &predicate {
        collect_predicate_bounds(predicate.as_ref(), &mut bounds);
    }
    for (column_index, column_bounds) in bounds {
        let Some(column) = stats.columns.get(&column_index) else {
            continue;
        };
        let estimate = match column_bounds.equality {
            Some(key) => column.equality_rows_key(stats.rows, Some(&key)),
            None => column.range_rows(
                stats.rows,
                column_bounds
                    .lower
                    .as_ref()
                    .map(|(key, inclusive)| (key.as_slice(), *inclusive)),
                column_bounds
                    .upper
                    .as_ref()
                    .map(|(key, inclusive)| (key.as_slice(), *inclusive)),
            ),
        };
        rows = rows.min(estimate);
    }
    Some(OuterEstimate {
        rows,
        table_id: scan.table.id,
        table_version: scan.table.definition_version,
    })
}

/// Statistics-derived estimate attached to an EXPLAIN scan trace.
#[derive(Default)]
pub(super) struct ScanEstimate {
    pub(super) rows: Option<u64>,
    pub(super) bytes: Option<u64>,
    pub(super) generation: Option<u64>,
    pub(super) sample_seed: Option<u64>,
    pub(super) confidence_bps: Option<u32>,
}

/// Estimate one physical scan for EXPLAIN without touching row data.
pub(super) fn scan_explain_estimate(
    scan: &ScanNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> ScanEstimate {
    let Some(stats) = table_stats(scan.table.id, scan.table.definition_version, ctx) else {
        return ScanEstimate::default();
    };
    let Some(outer) = estimate_scan(scan, ctx, frame) else {
        return ScanEstimate::default();
    };
    ScanEstimate {
        rows: Some(outer.rows),
        bytes: Some(outer.rows.saturating_mul(stats.bytes_per_row())),
        generation: Some(stats.generation),
        sample_seed: Some(stats.sample_seed),
        confidence_bps: Some(stats.confidence_bps()),
    }
}

/// Whether a hash join over `inner` is expected to beat probing it once per
/// outer row by at least a fifth, and its build fits the operator budget.
pub(super) fn prefer_hash(
    outer: &OuterEstimate,
    outer_key: usize,
    inner: &TableDef,
    inner_key: usize,
    fanout: usize,
    conservative_without_stats: bool,
    ctx: &ReadContext<'_, '_>,
) -> bool {
    let (Some(inner_stats), Some(outer_stats)) = (
        table_stats(inner.id, inner.definition_version, ctx),
        table_stats(outer.table_id, outer.table_version, ctx),
    ) else {
        return conservative_without_stats;
    };
    let build_bytes = if inner_stats.total_bytes == 0 {
        inner_stats.rows.saturating_mul(HASH_ROW_BYTES)
    } else {
        inner_stats.total_bytes
    };
    if build_bytes > ctx.config.operator_budget_bytes() / 2 {
        return false;
    }
    let distinct = |stats: &trixdb_catalog::TableStats, column: usize| {
        stats
            .columns
            .get(&column)
            .map_or(1, |column| column.distinct)
    };
    let keys = distinct(&inner_stats, inner_key).max(distinct(&outer_stats, outer_key));
    let matches = u128::from(outer.rows) * u128::from(inner_stats.rows) / u128::from(keys.max(1));
    hash_is_cheaper(outer.rows, inner_stats.rows, matches, fanout)
}

fn hash_is_cheaper(outer: u64, inner: u64, matches: u128, fanout: usize) -> bool {
    let probe = u128::from(outer) * PROBE * fanout as u128 + matches * MATCH;
    let hash = u128::from(inner) * BUILD + u128::from(outer) * LOOKUP;
    probe * 5 > hash * 6
}

#[cfg(test)]
mod tests {
    use super::hash_is_cheaper;

    #[test]
    fn hash_wins_only_when_the_outer_side_is_large_for_the_inner() {
        assert!(!hash_is_cheaper(50, 500, 5, 1));
        assert!(!hash_is_cheaper(50, 50_000, 500, 1));
        assert!(hash_is_cheaper(5_000, 500, 500, 1));
        assert!(hash_is_cheaper(5_000, 5_000, 5_000, 1));
        assert!(!hash_is_cheaper(5_000, 50_000, 50_000, 1));
        assert!(hash_is_cheaper(5_000, 50_000, 50_000, 10));
    }
}
