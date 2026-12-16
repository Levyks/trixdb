//! Join selection from gathered statistics (P8.5). Without statistics for both
//! sides the planner keeps the indexed nested loop.

use trixdb_ir::BinaryOp;
use super::ReadContext;
use super::compiled::{Node, ScanNode};
use super::program::Frame;
use crate::catalog::TableDef;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};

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
) -> Option<std::sync::Arc<crate::statistics::TableStats>> {
    let extra = ctx
        .pending_stat_churn
        .and_then(|map| map.get(&table_id).copied())
        .unwrap_or(0);
    ctx.catalog
        .statistics()
        .get_with_pending_churn(table_id, table_version, extra)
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
    let mut pending: Vec<ExprRef<'_>> = predicate.iter().map(BoundExpr::as_ref).collect();
    while let Some(expr) = pending.pop() {
        let ExprKind::Binary { left, op, right } = expr.node() else {
            continue;
        };
        match (op, left.node(), right.node()) {
            (BinaryOp::And, _, _) => pending.extend([left, right]),
            (BinaryOp::Eq, ExprKind::Column { index, data_type, .. }, ExprKind::Literal(value))
            | (BinaryOp::Eq, ExprKind::Literal(value), ExprKind::Column { index, data_type, .. }) => {
                if let Some(column) = stats.columns.get(*index) {
                    let value = trixdb_core::Domain::from_data_type(data_type)
                        .ok()
                        .and_then(|domain| trixdb_core::probe_domain_key(data_type, &domain, value));
                    rows = rows.min(column.equality_rows(stats.rows, value.as_ref()));
                }
            }
            _ => {}
        }
    }
    Some(OuterEstimate {
        rows,
        table_id: scan.table.id,
        table_version: scan.table.definition_version,
    })
}

/// Whether a hash join over `inner` is expected to beat probing it once per
/// outer row by at least a fifth, and its build fits the operator budget.
pub(super) fn prefer_hash(
    outer: &OuterEstimate,
    outer_key: usize,
    inner: &TableDef,
    inner_key: usize,
    ctx: &ReadContext<'_, '_>,
) -> bool {
    let (Some(inner_stats), Some(outer_stats)) = (
        table_stats(inner.id, inner.definition_version, ctx),
        table_stats(outer.table_id, outer.table_version, ctx),
    ) else {
        return false;
    };
    if inner_stats.rows.saturating_mul(HASH_ROW_BYTES) > ctx.config.operator_budget_bytes / 2 {
        return false;
    }
    let distinct = |stats: &crate::statistics::TableStats, column: usize| {
        stats.columns.get(&column).map_or(1, |column| column.distinct)
    };
    let keys = distinct(&inner_stats, inner_key).max(distinct(&outer_stats, outer_key));
    let matches = u128::from(outer.rows) * u128::from(inner_stats.rows) / u128::from(keys.max(1));
    hash_is_cheaper(outer.rows, inner_stats.rows, matches)
}

fn hash_is_cheaper(outer: u64, inner: u64, matches: u128) -> bool {
    let probe = u128::from(outer) * PROBE + matches * MATCH;
    let hash = u128::from(inner) * BUILD + u128::from(outer) * LOOKUP;
    probe * 5 > hash * 6
}

#[cfg(test)]
mod tests {
    use super::hash_is_cheaper;

    #[test]
    fn hash_wins_only_when_the_outer_side_is_large_for_the_inner() {
        assert!(!hash_is_cheaper(50, 500, 5));
        assert!(!hash_is_cheaper(50, 50_000, 500));
        assert!(hash_is_cheaper(5_000, 500, 500));
        assert!(hash_is_cheaper(5_000, 5_000, 5_000));
        assert!(!hash_is_cheaper(5_000, 50_000, 50_000));
    }
}
