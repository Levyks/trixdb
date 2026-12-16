//! Access decisions for one base table: which keys a predicate selects, which
//! predicates that selection enforces exactly, and which walks yield a
//! requested order. Nothing here reads a row or encodes a key.

use std::collections::BTreeSet;

use trixdb_catalog::{IndexDef, TableDef};
use trixdb_core::Value;
use trixdb_ir::access::{AccessPath, KeyBound, ProbeShape};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::{BinaryOp, CompareOp};

/// The column comparisons of a predicate's conjuncts, in canonical key values.
///
/// Linear-scan small vectors, not hash maps: predicates carry zero to three
/// column comparisons, where a scan beats hashing and allocates once.
#[derive(Default)]
struct Comparisons {
    equalities: Vec<(usize, Value)>,
    ranges: Vec<(usize, Vec<(CompareOp, Value)>)>,
}

impl Comparisons {
    fn of(predicate: Option<&BoundExpr>, table: &TableDef) -> Self {
        let mut out = Self::default();
        if let Some(predicate) = predicate {
            visit_comparisons(predicate, &mut |column, literal, op| {
                out.record(table, column, literal, op)
            });
        }
        out
    }

    fn record(&mut self, table: &TableDef, column: usize, literal: &Value, op: CompareOp) {
        let Some(value) = table
            .columns
            .get(column)
            .and_then(|definition| definition.probe_key(literal))
            .filter(|value| !value.is_null())
        else {
            return;
        };
        if op == CompareOp::Eq {
            match self.equalities.iter_mut().find(|(c, _)| *c == column) {
                Some(slot) => slot.1 = value.clone(),
                None => self.equalities.push((column, value.clone())),
            }
        }
        match self.ranges.iter_mut().find(|(c, _)| *c == column) {
            Some(slot) => slot.1.push((op, value)),
            None => self.ranges.push((column, vec![(op, value)])),
        }
    }

    fn equality(&self, column: usize) -> Option<&Value> {
        self.equalities
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, value)| value)
    }

    fn ranges(&self, column: usize) -> &[(CompareOp, Value)] {
        self.ranges
            .iter()
            .find(|(c, _)| *c == column)
            .map_or(&[], |(_, ranges)| ranges.as_slice())
    }
}

/// Call `record` for every `column <op> literal` conjunct of `expr`, with the
/// column on the left.
fn visit_comparisons(expr: &BoundExpr, record: &mut dyn FnMut(usize, &Value, CompareOp)) {
    match expr {
        BoundExpr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            visit_comparisons(left, record);
            visit_comparisons(right, record);
        }
        BoundExpr::Binary { left, op, right } => {
            let Some(op) = comparison(op) else { return };
            match (left.as_ref(), right.as_ref()) {
                (BoundExpr::Column { index, .. }, BoundExpr::Literal(value)) => {
                    record(*index, value, op);
                }
                (BoundExpr::Literal(value), BoundExpr::Column { index, .. }) => {
                    record(*index, value, op.flip());
                }
                _ => {}
            }
        }
        BoundExpr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            if let (
                BoundExpr::Column { index, .. },
                BoundExpr::Literal(low),
                BoundExpr::Literal(high),
            ) = (expr.as_ref(), low.as_ref(), high.as_ref())
            {
                record(*index, low, CompareOp::GtEq);
                record(*index, high, CompareOp::LtEq);
            }
        }
        _ => {}
    }
}

/// The key-selecting comparison of `op`; `<>` selects no range.
fn comparison(op: &BinaryOp) -> Option<CompareOp> {
    op.comparison().filter(|op| *op != CompareOp::NotEq)
}

/// The access path of a scan filtered by `predicate`: point lookup beats
/// primary-key range beats secondary index beats every row. `force_base` is
/// the control that disables key access.
pub fn choose_access(
    table: &TableDef,
    predicate: Option<&BoundExpr>,
    force_base: bool,
) -> AccessPath {
    if force_base {
        return AccessPath::Full;
    }
    let comparisons = Comparisons::of(predicate, table);
    point_key(table, &comparisons)
        .map(AccessPath::Point)
        .or_else(|| primary_range(table, &comparisons))
        .or_else(|| index_range(table, &comparisons))
        .unwrap_or(AccessPath::Full)
}

fn point_key(table: &TableDef, comparisons: &Comparisons) -> Option<Vec<Value>> {
    if table.primary_key.is_empty() {
        return None;
    }
    table
        .primary_key
        .iter()
        .map(|column| comparisons.equality(*column).cloned())
        .collect()
}

fn primary_range(table: &TableDef, comparisons: &Comparisons) -> Option<AccessPath> {
    let mut prefix = Vec::new();
    let mut open = None;
    for column in &table.primary_key {
        match comparisons.equality(*column) {
            Some(value) => prefix.push(value.clone()),
            None => {
                open = Some(*column);
                break;
            }
        }
    }
    let mut lower = None;
    let mut upper = None;
    for (op, value) in comparisons.ranges(open?) {
        let bound = |inclusive| {
            Some(KeyBound {
                value: value.clone(),
                inclusive,
            })
        };
        match op {
            CompareOp::Eq => {
                lower = bound(true);
                upper = bound(true);
            }
            CompareOp::Gt => lower = bound(false),
            CompareOp::GtEq => lower = bound(true),
            CompareOp::Lt => upper = bound(false),
            CompareOp::LtEq => upper = bound(true),
            CompareOp::NotEq => {}
        }
    }
    (!prefix.is_empty() || lower.is_some() || upper.is_some()).then_some(AccessPath::PrimaryRange {
        prefix,
        lower,
        upper,
    })
}

fn index_range(table: &TableDef, comparisons: &Comparisons) -> Option<AccessPath> {
    for index in table.physical_indexes() {
        let Some(first) = index.columns.first() else {
            continue;
        };
        let column = first.column_idx;
        let mut lower = comparisons.equality(column).map(|value| KeyBound {
            value: value.clone(),
            inclusive: true,
        });
        let mut upper = lower.clone();
        if lower.is_none() {
            for (op, value) in comparisons.ranges(column) {
                let bound = |inclusive| KeyBound {
                    value: value.clone(),
                    inclusive,
                };
                match op {
                    CompareOp::Gt => {
                        lower.get_or_insert_with(|| bound(false));
                    }
                    CompareOp::GtEq => {
                        lower.get_or_insert_with(|| bound(true));
                    }
                    CompareOp::Lt => {
                        upper.get_or_insert_with(|| bound(false));
                    }
                    CompareOp::LtEq => {
                        upper.get_or_insert_with(|| bound(true));
                    }
                    CompareOp::Eq | CompareOp::NotEq => {}
                }
            }
        }
        if lower.is_none() && upper.is_none() {
            continue;
        }
        // Range ordering is byte-order preserving only for an ascending
        // leading column. Equality stays exact for DESC because the inverted
        // bytes are deterministic.
        if first.desc
            && !matches!((&lower, &upper), (Some(lower), Some(upper)) if lower.value == upper.value)
        {
            continue;
        }
        return Some(AccessPath::IndexRange {
            index_id: index.id,
            lower,
            upper,
        });
    }
    None
}

/// The comparisons on the partitioning timestamp, for partition pruning.
pub fn partition_bounds(table: &TableDef, predicate: Option<&BoundExpr>) -> Vec<(CompareOp, i64)> {
    let Some(partition) = &table.partition else {
        return Vec::new();
    };
    Comparisons::of(predicate, table)
        .ranges(partition.column_idx)
        .iter()
        .filter_map(|(op, value)| match value {
            Value::Timestamp(micros) => Some((*op, *micros)),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct ExactStats {
    total: usize,
    equalities: usize,
    lower_bounds: usize,
    upper_bounds: usize,
    columns: BTreeSet<usize>,
}

impl ExactStats {
    fn record(&mut self, column: usize, op: CompareOp) {
        self.total += 1;
        self.columns.insert(column);
        match op {
            CompareOp::Eq => self.equalities += 1,
            CompareOp::Gt | CompareOp::GtEq => self.lower_bounds += 1,
            CompareOp::Lt | CompareOp::LtEq => self.upper_bounds += 1,
            CompareOp::NotEq => {}
        }
    }
}

/// Whether every conjunct of `expr` is a comparison with an exact key value.
fn collect_exact(expr: &BoundExpr, table: &TableDef, stats: &mut ExactStats) -> bool {
    let exact = |column: usize, value: &Value| {
        table
            .columns
            .get(column)
            .is_some_and(|definition| definition.probe_key(value).is_some())
    };
    match expr {
        BoundExpr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => collect_exact(left, table, stats) && collect_exact(right, table, stats),
        BoundExpr::Binary { left, op, right } => {
            let Some(op) = comparison(op) else {
                return false;
            };
            match (left.as_ref(), right.as_ref()) {
                (BoundExpr::Column { index, .. }, BoundExpr::Literal(value))
                    if exact(*index, value) =>
                {
                    stats.record(*index, op);
                    true
                }
                (BoundExpr::Literal(value), BoundExpr::Column { index, .. })
                    if exact(*index, value) =>
                {
                    stats.record(*index, op.flip());
                    true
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
            let (
                BoundExpr::Column { index, .. },
                BoundExpr::Literal(low),
                BoundExpr::Literal(high),
            ) = (expr.as_ref(), low.as_ref(), high.as_ref())
            else {
                return false;
            };
            if !exact(*index, low) || !exact(*index, high) {
                return false;
            }
            stats.record(*index, CompareOp::GtEq);
            stats.record(*index, CompareOp::LtEq);
            true
        }
        _ => false,
    }
}

/// Conservative test for predicates whose key range is exactly the predicate,
/// so the residual filter may be omitted: one column with at most one lower
/// and one upper bound, or one equality. A forced base scan enforces nothing.
pub fn exactly_enforced(predicate: &BoundExpr, table: &TableDef, force_base: bool) -> bool {
    let mut stats = ExactStats::default();
    if force_base
        || !collect_exact(predicate, table, &mut stats)
        || stats.total == 0
        || stats.columns.len() != 1
    {
        return false;
    }
    if stats.equalities > 0 {
        // Repeated equalities can contradict; the analysis keeps only one.
        if stats.total != 1 {
            return false;
        }
    } else if stats.lower_bounds > 1
        || stats.upper_bounds > 1
        || stats.total != stats.lower_bounds + stats.upper_bounds
    {
        return false;
    }
    let Some(&column) = stats.columns.iter().next() else {
        return false;
    };
    if table.primary_key.first() == Some(&column) {
        return true;
    }
    stats.total == 1
        && stats.equalities == 1
        && table.physical_indexes().any(|index| {
            index
                .columns
                .first()
                .is_some_and(|first| first.column_idx == column)
        })
}

/// Structural ordering proof: a single-column ascending index range pinned to
/// one value yields rows in ascending primary-key order. The primary key is
/// unique, so this is a uniqueness proof as well.
pub fn equality_key_ordering(table: &TableDef, path: &AccessPath) -> Option<Vec<usize>> {
    let AccessPath::IndexRange {
        index_id,
        lower: Some(lower),
        upper: Some(upper),
    } = path
    else {
        return None;
    };
    if !lower.inclusive || !upper.inclusive || lower.value != upper.value {
        return None;
    }
    let index = table
        .physical_indexes()
        .find(|index| index.id == *index_id)?;
    if index.columns.len() != 1 || index.columns[0].desc || table.primary_key.is_empty() {
        return None;
    }
    Some(table.primary_key.clone())
}

/// One ORDER BY term over a table column.
#[derive(Debug, Clone, Copy)]
pub struct ScanOrderKey {
    pub column: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

/// Whether reading row keys forward (`false`) or backward (`true`) satisfies
/// `keys`, which must be a primary-key prefix in one direction.
fn primary_direction(table: &TableDef, keys: &[ScanOrderKey]) -> Option<bool> {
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
fn index_direction(
    table: &TableDef,
    index: &IndexDef,
    keys: &[ScanOrderKey],
    comparisons: &Comparisons,
) -> Option<bool> {
    let mut position = 0;
    while position < index.columns.len()
        && comparisons
            .equality(index.columns[position].column_idx)
            .is_some()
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
            || comparisons.equality(column).is_some()
            || !comparisons.ranges(column).is_empty();
        if !never_null && key.nulls_first != (stored_desc == direction) {
            return None;
        }
    }
    reverse
}

/// A walk that yields rows in a requested order.
#[derive(Debug, Clone)]
pub struct OrderedAccess {
    pub path: AccessPath,
    pub reverse: bool,
}

/// Make a scan yield rows in `keys` order, if a key or index order provides
/// it. `predicate` is what the scan's rows are filtered by; `limited` says the
/// consumer stops early, which is what makes walking a whole index (one row
/// probe per entry) cheaper than scanning and sorting.
pub fn ordered_access(
    table: &TableDef,
    path: &AccessPath,
    keys: &[ScanOrderKey],
    predicate: Option<&BoundExpr>,
    limited: bool,
) -> Option<OrderedAccess> {
    if keys.is_empty() {
        return None;
    }
    let keep = |reverse| {
        Some(OrderedAccess {
            path: path.clone(),
            reverse,
        })
    };
    match path {
        AccessPath::Point(_) => keep(false),
        AccessPath::PrimaryRange { .. } => keep(primary_direction(table, keys)?),
        AccessPath::Full => {
            if let Some(reverse) = primary_direction(table, keys) {
                return keep(reverse);
            }
            if !limited {
                return None;
            }
            let comparisons = Comparisons::of(predicate, table);
            table.physical_indexes().find_map(|index| {
                let reverse = index_direction(table, index, keys, &comparisons)?;
                Some(OrderedAccess {
                    path: AccessPath::IndexRange {
                        index_id: index.id,
                        lower: None,
                        upper: None,
                    },
                    reverse,
                })
            })
        }
        AccessPath::IndexRange { index_id, .. } => {
            let index = table
                .physical_indexes()
                .find(|index| index.id == *index_id)?;
            let comparisons = Comparisons::of(predicate, table);
            keep(index_direction(table, index, keys, &comparisons)?)
        }
    }
}

/// The ways to probe `table` with equalities on `key_columns`, in the order
/// [`choose_access`] would prefer them.
pub fn probe_shapes(table: &TableDef, key_columns: &[usize]) -> Vec<ProbeShape> {
    let position = |column: usize| key_columns.iter().position(|key| *key == column);
    let mut shapes = Vec::new();
    let prefix: Vec<usize> = table
        .primary_key
        .iter()
        .map_while(|column| position(*column))
        .collect();
    if !prefix.is_empty() {
        if prefix.len() == table.primary_key.len() {
            shapes.push(ProbeShape::Point {
                positions: prefix.clone(),
            });
        }
        shapes.push(ProbeShape::PrimaryPrefix { positions: prefix });
    }
    for index in table.physical_indexes() {
        if let Some(position) = index
            .columns
            .first()
            .and_then(|column| position(column.column_idx))
        {
            shapes.push(ProbeShape::IndexEq {
                index_id: index.id,
                position,
            });
        }
    }
    shapes
}
