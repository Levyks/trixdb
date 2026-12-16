//! Index range selection shared by plan lowering and the cached simple-SELECT
//! compiler: which index, which bounds, which direction.

use trixdb_catalog::{IndexDef, TableDef};
use trixdb_ir::{CompareOp, ExprId, RangeBoundProgram, RangeProgram};

/// One `column <op> probe` conjunct. `ordinal` is the caller's own index of the
/// conjunct, returned for the ones the bounds cover.
#[derive(Debug, Clone, Copy)]
pub struct RangeConjunct {
    pub ordinal: usize,
    pub column: usize,
    pub op: CompareOp,
    pub probe: ExprId,
}

/// The single ORDER BY key the walk must satisfy.
#[derive(Debug, Clone, Copy)]
pub struct RangeOrder {
    pub column: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

/// The chosen walk and the conjuncts its bounds enforce exactly, given exact
/// probe conversion at bind time.
#[derive(Debug, Clone)]
pub struct IndexRangeChoice {
    pub range: RangeProgram,
    pub covered: [Option<usize>; 2],
}

/// Choose an index walk: an equality on a leading column first, then a range,
/// then (only when `has_limit`) an unbounded walk that provides `order`.
pub fn choose_index_range(
    table: &TableDef,
    conjuncts: &[RangeConjunct],
    order: Option<RangeOrder>,
    has_limit: bool,
) -> Option<IndexRangeChoice> {
    for index in table.physical_indexes() {
        if let Some(choice) = try_index(table, index, conjuncts, order, false)
            && choice.range.eq.is_some()
        {
            return Some(choice);
        }
    }
    for index in table.physical_indexes() {
        if let Some(choice) = try_index(table, index, conjuncts, order, false) {
            return Some(choice);
        }
    }
    if has_limit && order.is_some() {
        for index in table.physical_indexes() {
            if let Some(choice) = try_index(table, index, conjuncts, order, true) {
                return Some(choice);
            }
        }
    }
    None
}

fn try_index(
    table: &TableDef,
    index: &IndexDef,
    conjuncts: &[RangeConjunct],
    order: Option<RangeOrder>,
    allow_unbounded: bool,
) -> Option<IndexRangeChoice> {
    let first = index.columns.first()?;
    let column = first.column_idx;
    let nullable = table.columns.get(column)?.nullable;

    let mut eq: Option<&RangeConjunct> = None;
    let mut lower: Option<(&RangeConjunct, bool)> = None;
    let mut upper: Option<(&RangeConjunct, bool)> = None;
    let mut strict = false;
    for conjunct in conjuncts.iter().filter(|c| c.column == column) {
        match conjunct.op {
            CompareOp::Eq => {
                eq.get_or_insert(conjunct);
            }
            CompareOp::Gt => {
                lower.get_or_insert((conjunct, false));
            }
            CompareOp::GtEq => {
                lower.get_or_insert((conjunct, true));
            }
            CompareOp::Lt => {
                upper.get_or_insert((conjunct, false));
            }
            CompareOp::LtEq => {
                upper.get_or_insert((conjunct, true));
            }
            CompareOp::NotEq => continue,
        }
        strict = true;
    }

    // A descending key inverts range order; only equality probes it.
    if first.desc && eq.is_none() {
        return None;
    }
    if eq.is_none() && lower.is_none() && upper.is_none() && !allow_unbounded {
        return None;
    }
    let reverse = match order {
        None => false,
        Some(order) => {
            if order.column != column {
                return None;
            }
            if eq.is_some() {
                false
            } else {
                // NULLs lead a forward walk and trail a reverse one.
                if nullable && !strict && order.desc == order.nulls_first {
                    return None;
                }
                order.desc
            }
        }
    };

    let mut covered = [None, None];
    let (eq, lower, upper) = match eq {
        Some(conjunct) => {
            covered[0] = Some(conjunct.ordinal);
            (Some(conjunct.probe), None, None)
        }
        None => {
            let mut bound = |side: Option<(&RangeConjunct, bool)>, slot: usize| {
                side.map(|(conjunct, inclusive)| {
                    covered[slot] = Some(conjunct.ordinal);
                    RangeBoundProgram {
                        expr: conjunct.probe,
                        inclusive,
                    }
                })
            };
            let lower = bound(lower, 0);
            let upper = bound(upper, 1);
            (None, lower, upper)
        }
    };
    Some(IndexRangeChoice {
        range: RangeProgram {
            table_id: table.id,
            index_id: index.id,
            eq,
            lower,
            upper,
            reverse,
            skip_nulls: !nullable || strict,
        },
        covered,
    })
}
