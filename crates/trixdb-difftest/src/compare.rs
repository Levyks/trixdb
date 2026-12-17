//! Typed comparison of observations.
//!
//! Equality is structural on [`Cell`]s. The only tolerance is the explicit,
//! named, field-specific [`CONVERSIONS`] table below; each entry says which
//! dialect and column families it covers and why the difference is a property
//! of a driver or engine representation rather than of the result. Anything
//! not in the table is a mismatch.

#[allow(unused_imports)]
use std::collections::BTreeSet;

use crate::observe::*;

// ---------------------------------------------------------------------------
// Mismatches and signatures
// ---------------------------------------------------------------------------

/// One observed difference. `kind` and `canon` (typed, message-free) make the
/// signature a ledger can pin; `detail` is for people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub stage: Stage,
    pub kind: &'static str,
    pub detail: String,
    pub canon: String,
}

impl Mismatch {
    pub fn new(
        stage: Stage,
        kind: &'static str,
        detail: impl Into<String>,
        canon: impl Into<String>,
    ) -> Self {
        Self {
            stage,
            kind,
            detail: detail.into(),
            canon: canon.into(),
        }
    }

    /// `kind:<16 hex>`: stable across runs, changes when the typed difference
    /// changes (different wrong value, different error code, other columns).
    pub fn signature(&self) -> String {
        format!("{}:{:016x}", self.kind, fnv64(self.canon.as_bytes()))
    }
}

pub fn fnv64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

// ---------------------------------------------------------------------------
// Named conversions
// ---------------------------------------------------------------------------

pub struct Field<'a> {
    pub want: &'a Descriptor,
    pub got: &'a Descriptor,
}

pub struct Conversion {
    pub name: &'static str,
    pub reason: &'static str,
    pub dialect: Dialect,
    /// Whether `want` (described by `field.want`) and `got` (`field.got`) are
    /// the same observation under this conversion. Tried in both directions.
    pub equal: fn(&Field<'_>, &Cell, &Cell) -> bool,
}

fn both_number(f: &Field<'_>) -> bool {
    f.want.family == Family::Number && f.got.family == Family::Number
}

pub const CONVERSIONS: &[Conversion] = &[
    Conversion {
        name: "oracle-number-scale",
        reason: "Oracle NUMBER carries no per-value display scale; drivers differ on whether trailing \
                 fraction zeros or an exponent form are reported (1.50, 1.5, 15E-1)",
        dialect: Dialect::Oracle,
        equal: |f, a, b| match (a, b) {
            (Cell::Exact(x), Cell::Exact(y)) => both_number(f) && x.minimal() == y.minimal(),
            _ => false,
        },
    },
    Conversion {
        name: "oracle-number-engine-float64",
        reason: "the embedded engine evaluates some NUMBER expressions in 64-bit floating point \
                 (descriptor native FLOAT64) where Oracle yields an exact decimal; equal when the \
                 float's shortest round-trip decimal is that decimal. Only the engine's own FLOAT64 \
                 descriptor qualifies: oracle-rs reports a NUMBER as integer or decimal text, \
                 never as an f64, so a NUMBER column's float is a real difference",
        dialect: Dialect::Oracle,
        equal: |f, a, b| match (a, b) {
            (Cell::Float(x), Cell::Exact(y)) => {
                both_number(f)
                    && !x.single
                    && x.value().is_finite()
                    && f.want.native == "FLOAT64"
                    && Decimal::parse(&x.shortest()).is_ok_and(|d| d.minimal() == y.minimal())
            }
            _ => false,
        },
    },
    Conversion {
        name: "mysql-bool-as-tinyint",
        reason: "MySQL has no boolean wire type: the engine's Bool arrives as TINYINT 0/1",
        dialect: Dialect::Mysql,
        equal: |f, a, b| match (a, b) {
            (Cell::Bool(x), Cell::Exact(y)) => {
                both_number(f) && y.minimal() == Decimal::from_i64(i64::from(*x))
            }
            _ => false,
        },
    },
];

/// Equality under the conversion table. `used` collects the names applied.
pub fn cells_equal(
    dialect: Dialect,
    field: &Field<'_>,
    a: &Cell,
    b: &Cell,
    used: &mut BTreeSet<&'static str>,
) -> bool {
    if a == b {
        return true;
    }
    let swapped = Field {
        want: field.got,
        got: field.want,
    };
    for conv in CONVERSIONS.iter().filter(|c| c.dialect == dialect) {
        // The table's `equal` treats its first argument as the engine-side
        // cell, so try each orientation against the matching descriptor.
        if (conv.equal)(field, a, b) || (conv.equal)(&swapped, b, a) {
            used.insert(conv.name);
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Row sets
// ---------------------------------------------------------------------------

/// How a result's rows are ordered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    Ordered,
    Unordered,
    /// Ordered by these result columns only: rows with an equal key tuple
    /// form a group whose internal order is not specified.
    Partial(Vec<usize>),
}

fn field_for<'a>(
    wc: &'a [Descriptor],
    gc: &'a [Descriptor],
    i: usize,
    dummy: &'a Descriptor,
) -> Field<'a> {
    Field {
        want: wc.get(i).unwrap_or(dummy),
        got: gc.get(i).unwrap_or(dummy),
    }
}

fn dummy_descriptor() -> Descriptor {
    Descriptor::new("?", Family::Other, "?")
}

fn row_equal(
    dialect: Dialect,
    wc: &[Descriptor],
    gc: &[Descriptor],
    a: &[Cell],
    b: &[Cell],
    used: &mut BTreeSet<&'static str>,
) -> bool {
    let dummy = dummy_descriptor();
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .enumerate()
            .all(|(i, (x, y))| cells_equal(dialect, &field_for(wc, gc, i, &dummy), x, y, used))
}

pub fn show_row(row: &[Cell]) -> String {
    row.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" | ")
}

fn show_rows(rows: &[Vec<Cell>]) -> String {
    let mut text: String = rows
        .iter()
        .take(8)
        .map(|r| format!("\n        {}", show_row(r)))
        .collect();
    if rows.len() > 8 {
        text.push_str(&format!("\n        … {} rows in all", rows.len()));
    }
    if rows.is_empty() {
        text.push_str(" (no rows)");
    }
    text
}

pub struct RowDiff {
    pub kind: &'static str,
    pub detail: String,
    pub canon: String,
}

const TOLERANT_LIMIT: usize = 5000;

fn compare_multiset(
    dialect: Dialect,
    wc: &[Descriptor],
    gc: &[Descriptor],
    want: &[Vec<Cell>],
    got: &[Vec<Cell>],
    used: &mut BTreeSet<&'static str>,
) -> Option<RowDiff> {
    let mut a = want.to_vec();
    let mut b = got.to_vec();
    a.sort();
    b.sort();
    if a == b {
        return None;
    }
    // Multiplicity-preserving matching under the conversion table.
    let mut missing: Vec<Vec<Cell>> = Vec::new();
    let mut spare: Vec<Option<&Vec<Cell>>> = b.iter().map(Some).collect();
    if a.len() > TOLERANT_LIMIT || b.len() > TOLERANT_LIMIT {
        missing = a.clone();
    } else {
        for row in &a {
            let hit = spare.iter().position(|c| {
                c.is_some_and(|c| row_equal(dialect, wc, gc, row, c, &mut BTreeSet::new()))
            });
            match hit {
                Some(i) => {
                    row_equal(dialect, wc, gc, row, spare[i].unwrap_or(row), used);
                    spare[i] = None;
                }
                None => missing.push(row.clone()),
            }
        }
    }
    let extra: Vec<Vec<Cell>> = if a.len() > TOLERANT_LIMIT || b.len() > TOLERANT_LIMIT {
        b.clone()
    } else {
        spare.into_iter().flatten().cloned().collect()
    };
    if missing.is_empty() && extra.is_empty() {
        return None;
    }
    let kind = if missing.is_empty() || extra.is_empty() {
        "rows-multiplicity"
    } else {
        "rows-differ"
    };
    Some(RowDiff {
        kind,
        detail: format!(
            "rows differ (unordered, {} want / {} got): only in want:{}\n      only in got:{}",
            want.len(),
            got.len(),
            show_rows(&missing),
            show_rows(&extra)
        ),
        canon: format!("W{}|G{}", show_canon(&missing), show_canon(&extra)),
    })
}

fn show_canon(rows: &[Vec<Cell>]) -> String {
    rows.iter()
        .map(|r| show_row(r))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn compare_rows(
    order: &Order,
    dialect: Dialect,
    wc: &[Descriptor],
    gc: &[Descriptor],
    want: &[Vec<Cell>],
    got: &[Vec<Cell>],
    used: &mut BTreeSet<&'static str>,
) -> Option<RowDiff> {
    match order {
        Order::Unordered => compare_multiset(dialect, wc, gc, want, got, used),
        Order::Ordered => {
            if want.len() != got.len() {
                return Some(RowDiff {
                    kind: "row-count",
                    detail: format!(
                        "row count differs: want {} got {}: want{}\n      got{}",
                        want.len(),
                        got.len(),
                        show_rows(want),
                        show_rows(got)
                    ),
                    // The whole of both sets: one known count mismatch cannot
                    // hide other differences in the rows themselves.
                    canon: format!(
                        "{}!={}|W{}|G{}",
                        want.len(),
                        got.len(),
                        show_canon(want),
                        show_canon(got)
                    ),
                });
            }
            let mut differing = Vec::new();
            for (i, (a, b)) in want.iter().zip(got).enumerate() {
                if !row_equal(dialect, wc, gc, a, b, used) {
                    differing.push((i, a, b));
                }
            }
            let (i, a, b) = *differing.first()?;
            Some(RowDiff {
                kind: "rows-differ",
                detail: format!(
                    "row {i} differs (ordered): want {}\n      got  {}{}",
                    show_row(a),
                    show_row(b),
                    if differing.len() > 1 {
                        format!("\n      ({} rows differ in all)", differing.len())
                    } else {
                        String::new()
                    }
                ),
                // Every differing row, so a second wrong row changes the signature.
                canon: differing
                    .iter()
                    .map(|(i, a, b)| format!("{i}:{}|{}", show_row(a), show_row(b)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
        }
        Order::Partial(keys) => {
            let groups = |rows: &[Vec<Cell>]| -> Vec<(Vec<Cell>, Vec<Vec<Cell>>)> {
                let mut out: Vec<(Vec<Cell>, Vec<Vec<Cell>>)> = Vec::new();
                for row in rows {
                    let key: Vec<Cell> = keys.iter().filter_map(|k| row.get(*k).cloned()).collect();
                    match out.last_mut() {
                        Some((k, members)) if *k == key => members.push(row.clone()),
                        _ => out.push((key, vec![row.clone()])),
                    }
                }
                out
            };
            let (wg, gg) = (groups(want), groups(got));
            if wg.len() != gg.len() {
                return Some(RowDiff {
                    kind: "group-count",
                    detail: format!("key groups differ: want {} got {}", wg.len(), gg.len()),
                    canon: format!(
                        "{}!={}|W{}|G{}",
                        wg.len(),
                        gg.len(),
                        show_canon(want),
                        show_canon(got)
                    ),
                });
            }
            let mut found: Vec<RowDiff> = Vec::new();
            for (i, ((wk, wm), (gk, gm))) in wg.iter().zip(&gg).enumerate() {
                let key_equal = wk.len() == gk.len()
                    && wk.iter().zip(gk).zip(keys).all(|((x, y), k)| {
                        let dummy = dummy_descriptor();
                        cells_equal(dialect, &field_for(wc, gc, *k, &dummy), x, y, used)
                    });
                if !key_equal {
                    found.push(RowDiff {
                        kind: "rows-differ",
                        detail: format!(
                            "group {i} key differs: want {} got {}",
                            show_row(wk),
                            show_row(gk)
                        ),
                        canon: format!("{i}:{}|{}", show_row(wk), show_row(gk)),
                    });
                    continue;
                }
                if let Some(d) = compare_multiset(dialect, wc, gc, wm, gm, used) {
                    found.push(RowDiff {
                        kind: d.kind,
                        detail: format!("group {i}: {}", d.detail),
                        canon: format!("{i}:{}", d.canon),
                    });
                }
            }
            let first = found.first()?;
            Some(RowDiff {
                kind: first.kind,
                detail: format!(
                    "{}{}",
                    first.detail,
                    if found.len() > 1 {
                        format!("\n      ({} groups differ in all)", found.len())
                    } else {
                        String::new()
                    }
                ),
                canon: found
                    .iter()
                    .map(|d| d.canon.clone())
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Stages
// ---------------------------------------------------------------------------

/// The finest stage both connections can tell apart. A failure with nothing
/// delivered, on either side lacking a separate first fetch, is an execute
/// failure; any other fetch failure collapses to later-fetch unless both sides
/// fetch separately in the same batch size.
pub fn joint_stage(stage: Stage, rows_before: usize, a: &Caps, b: &Caps) -> Stage {
    match stage {
        Stage::Prepare if !(a.prepare && b.prepare) => Stage::Execute,
        Stage::FirstFetch | Stage::LaterFetch => {
            let exact = a.first_fetch
                && b.first_fetch
                && a.later_fetch
                && b.later_fetch
                && a.fetch_rows.is_some()
                && a.fetch_rows == b.fetch_rows;
            if exact {
                stage
            } else if rows_before == 0 && !(a.first_fetch && b.first_fetch) {
                Stage::Execute
            } else {
                Stage::LaterFetch
            }
        }
        other => other,
    }
}

/// The stage at which a target delivers rows: its first fetch where the
/// driver separates it, else the execute. Depends on the observed target only,
/// so a ledger key does not change with the comparison partner.
pub fn delivery_stage(a: &Caps) -> Stage {
    if a.first_fetch {
        Stage::FirstFetch
    } else {
        Stage::Execute
    }
}

fn outcome_class(o: &Outcome) -> String {
    match o {
        Outcome::Rows { rows, .. } => format!("rows({})", rows.len()),
        Outcome::Affected(n) => format!("affected({n})"),
        Outcome::Done => "done".into(),
        Outcome::Results { sets, end } => {
            let sets: Vec<String> = sets.iter().map(outcome_class).collect();
            format!("results({};{})", sets.join(","), outcome_class(end))
        }
        Outcome::Error { code, .. } => format!("error({code})"),
        Outcome::Fault { stage, .. } => format!("fault({})", stage.label()),
    }
}

pub fn describe(o: &Outcome, label: impl Fn(u32) -> String) -> String {
    match o {
        Outcome::Results { sets, end } => {
            let sets: Vec<String> = sets.iter().map(outcome_class).collect();
            let end = match end.as_ref() {
                Outcome::Error { code, message, .. } => format!("{}: {message}", label(*code)),
                end => outcome_class(end),
            };
            format!("result sets [{}] ending in {end}", sets.join(", "))
        }
        Outcome::Rows { rows, .. } => format!("{} rows", rows.len()),
        Outcome::Affected(n) => format!("{n} rows affected"),
        Outcome::Done => "success".into(),
        Outcome::Error {
            code,
            message,
            stage,
            ..
        } => {
            format!("{} at {}: {message}", label(*code), stage.label())
        }
        Outcome::Fault { stage, message } => {
            format!("HARNESS FAULT at {}: {message}", stage.label())
        }
    }
}

/// Signature kinds that describe the harness or infrastructure, not a result.
/// They are always failures and never ledgerable.
pub const HARNESS_FAULT: &str = "harness-fault";
pub const INFRASTRUCTURE: [&str; 4] = [
    HARNESS_FAULT,
    "target-skipped",
    "fixture-failed",
    "bad-order-key",
];

pub fn is_infrastructure(signature: &str) -> bool {
    signature
        .split(':')
        .next()
        .is_some_and(|kind| INFRASTRUCTURE.contains(&kind))
}

/// Class pairs that name one thing: the engine's 64-bit float is what Oracle
/// calls BINARY_DOUBLE.
fn classes_agree(a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (a, b),
            ("FLOAT64", "BINARY_DOUBLE") | ("BINARY_DOUBLE", "FLOAT64")
        )
}

/// Column-level differences: names, families, the modelled type class, and
/// precision, scale and nullability where both sides report them. A class
/// either side does not model is reported (`class-unmodelled`), not assumed.
fn columns_differ(
    wc: &[Descriptor],
    gc: &[Descriptor],
    used: &mut BTreeSet<&'static str>,
) -> Option<(String, String)> {
    let label = |c: &[Descriptor]| {
        c.iter()
            .map(Descriptor::label)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let shape = |c: &[Descriptor]| {
        c.iter()
            .map(|d| (d.name.clone(), d.family))
            .collect::<Vec<_>>()
    };
    if shape(wc) != shape(gc) {
        return Some((
            format!("columns differ: want [{}] got [{}]", label(wc), label(gc)),
            format!("{:?}|{:?}", shape(wc), shape(gc)),
        ));
    }
    let mut diffs = Vec::new();
    for (w, g) in wc.iter().zip(gc) {
        if w.class.is_empty() || g.class.is_empty() {
            used.insert("class-unmodelled");
        } else if !classes_agree(&w.class, &g.class) {
            diffs.push(format!("{}: type {} vs {}", w.name, w.class, g.class));
        }
        if let (Some(a), Some(b)) = (w.precision, g.precision)
            && a != b
        {
            diffs.push(format!("{}: precision {a} vs {b}", w.name));
        }
        if let (Some(a), Some(b)) = (w.scale, g.scale)
            && a != b
        {
            diffs.push(format!("{}: scale {a} vs {b}", w.name));
        }
        if let (Some(a), Some(b)) = (w.nullable, g.nullable)
            && a != b
        {
            diffs.push(format!("{}: nullable {a} vs {b}", w.name));
        }
    }
    (!diffs.is_empty()).then(|| {
        (
            format!(
                "column descriptors differ (want vs got): {}",
                diffs.join("; ")
            ),
            diffs.join("|"),
        )
    })
}

/// Compare the statement outcomes of two targets.
pub struct OutcomeSide<'a> {
    pub outcome: &'a Outcome,
    pub caps: &'a Caps,
}

pub fn compare_outcomes(
    order: &Order,
    dialect: Dialect,
    want: OutcomeSide<'_>,
    got: OutcomeSide<'_>,
    strict: bool,
    used: &mut BTreeSet<&'static str>,
    label: &dyn Fn(u32) -> String,
) -> Vec<Mismatch> {
    let mut out = Vec::new();
    // A fault is nothing the other target can equal: always a failure.
    for (side, o) in [("want", want.outcome), ("got", got.outcome)] {
        if let Outcome::Fault { stage, message } = o {
            out.push(Mismatch::new(
                *stage,
                HARNESS_FAULT,
                format!(
                    "harness fault on the {side} side at {}: {message}",
                    stage.label()
                ),
                format!("{side}:{message}"),
            ));
        }
    }
    if !out.is_empty() {
        return out;
    }
    match (want.outcome, got.outcome) {
        (Outcome::Results { sets: ws, end: we }, Outcome::Results { sets: gs, end: ge })
            if ws.len() == gs.len() =>
        {
            for (w, g) in ws
                .iter()
                .zip(gs)
                .chain(std::iter::once((we.as_ref(), ge.as_ref())))
            {
                out.extend(compare_outcomes(
                    order,
                    dialect,
                    OutcomeSide { outcome: w, ..want },
                    OutcomeSide { outcome: g, ..got },
                    strict,
                    used,
                    label,
                ));
            }
        }
        (
            Outcome::Rows {
                columns: wc,
                rows: wr,
            },
            Outcome::Rows {
                columns: gc,
                rows: gr,
            },
        ) => {
            if let Some((detail, canon)) = columns_differ(wc, gc, used) {
                out.push(Mismatch::new(
                    Stage::Describe,
                    "columns-differ",
                    detail,
                    canon,
                ));
            }
            if let Some(d) = compare_rows(order, dialect, wc, gc, wr, gr, used) {
                out.push(Mismatch::new(
                    delivery_stage(got.caps),
                    d.kind,
                    d.detail,
                    d.canon,
                ));
            }
        }
        (
            Outcome::Error {
                code: wcode,
                stage: ws,
                rows_before: wb,
                ..
            },
            Outcome::Error {
                code: gcode,
                stage: gs,
                rows_before: gb,
                ..
            },
        ) => {
            let (ws, gs) = (
                joint_stage(*ws, *wb, want.caps, got.caps),
                joint_stage(*gs, *gb, want.caps, got.caps),
            );
            if wcode != gcode {
                out.push(Mismatch::new(
                    gs,
                    "error-code",
                    format!(
                        "error code differs: want {} got {}",
                        label(*wcode),
                        label(*gcode)
                    ),
                    format!("{wcode}|{gcode}"),
                ));
            }
            if strict && ws != gs {
                out.push(Mismatch::new(
                    gs,
                    "failure-stage",
                    format!(
                        "failure stage differs: want {} got {}",
                        ws.label(),
                        gs.label()
                    ),
                    format!("{}|{}", ws.label(), gs.label()),
                ));
            }
        }
        (w, g) if w == g => {}
        (w, g) => {
            let stage = match g {
                Outcome::Error {
                    stage, rows_before, ..
                } => joint_stage(*stage, *rows_before, want.caps, got.caps),
                _ => Stage::Execute,
            };
            // A late failure in one target against a clean result in the
            // other stays a late failure, not a generic outcome difference.
            let kind = match (w, g) {
                (
                    Outcome::Rows { .. },
                    Outcome::Error {
                        stage: Stage::FirstFetch | Stage::LaterFetch,
                        ..
                    },
                ) => "late-failure",
                _ => "outcome-differs",
            };
            out.push(Mismatch::new(
                stage,
                kind,
                format!(
                    "outcome differs: want {}\n      got {}",
                    describe(w, label),
                    describe(g, label)
                ),
                format!("{}|{}", outcome_class(w), outcome_class(g)),
            ));
        }
    }
    out
}

/// Compare two table snapshots (rows as multisets). A snapshot that failed
/// is a difference unless the case itself removed or renamed tables
/// (`errors_expected`): then equal error codes agree. A table only one side
/// captured is a difference either way.
#[allow(clippy::too_many_arguments)]
pub fn compare_state(
    kind: &'static str,
    stage: Stage,
    dialect: Dialect,
    want: &State,
    got: &State,
    errors_expected: bool,
    used: &mut BTreeSet<&'static str>,
    label: &dyn Fn(u32) -> String,
) -> Vec<Mismatch> {
    let mut out = Vec::new();
    for (table, w) in want {
        let Some(g) = got.get(table) else {
            out.push(Mismatch::new(
                stage,
                kind,
                format!("{kind} of {table}: missing in target"),
                format!("{table}:missing"),
            ));
            continue;
        };
        match (w, g) {
            (
                Outcome::Rows {
                    columns: wc,
                    rows: wr,
                },
                Outcome::Rows {
                    columns: gc,
                    rows: gr,
                },
            ) => {
                if let Some((detail, canon)) = columns_differ(wc, gc, used) {
                    out.push(Mismatch::new(
                        stage,
                        kind,
                        format!("{kind} of {table}: {detail}"),
                        format!("{table}:cols:{canon}"),
                    ));
                }
                if let Some(d) = compare_multiset(dialect, wc, gc, wr, gr, used) {
                    out.push(Mismatch::new(
                        stage,
                        kind,
                        format!("{kind} of {table}: {}", d.detail),
                        format!("{table}:{}", d.canon),
                    ));
                }
            }
            (Outcome::Error { code: a, .. }, Outcome::Error { code: b, .. })
                if a == b && errors_expected => {}
            (w, g) => out.push(Mismatch::new(
                stage,
                kind,
                format!(
                    "{kind} of {table}: want {} got {}",
                    describe(w, label),
                    describe(g, label)
                ),
                format!("{table}:{}|{}", outcome_class(w), outcome_class(g)),
            )),
        }
    }
    for table in got.keys().filter(|t| !want.contains_key(*t)) {
        out.push(Mismatch::new(
            stage,
            kind,
            format!("{kind} of {table}: only the target captured it"),
            format!("{table}:extra"),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(native: &str) -> Descriptor {
        Descriptor::new("c", Family::Number, native)
    }
    fn n(t: &str) -> Cell {
        Cell::Exact(Decimal::parse(t).unwrap())
    }

    #[test]
    fn conversions_are_named_and_field_specific() {
        let mut used = BTreeSet::new();
        let (w, g) = (d("NUMBER"), d("NUMBER"));
        let f = Field { want: &w, got: &g };
        assert!(cells_equal(
            Dialect::Oracle,
            &f,
            &n("1.50"),
            &n("1.5"),
            &mut used
        ));
        assert!(used.contains("oracle-number-scale"));
        // MySQL DECIMAL scale is part of the value.
        assert!(!cells_equal(
            Dialect::Mysql,
            &f,
            &n("1.50"),
            &n("1.5"),
            &mut BTreeSet::new()
        ));
        // Float vs exact only for the engine's FLOAT64 stand-in.
        let fl = Cell::Float(Float::f64(1.5));
        let eng = d("FLOAT64");
        assert!(cells_equal(
            Dialect::Oracle,
            &Field {
                want: &eng,
                got: &g
            },
            &fl,
            &n("1.5"),
            &mut BTreeSet::new()
        ));
        let bd = d("BINARY_DOUBLE");
        assert!(!cells_equal(
            Dialect::Oracle,
            &Field { want: &bd, got: &g },
            &fl,
            &n("1.5"),
            &mut BTreeSet::new()
        ));
        // Never between text and number, or NULL and text.
        assert!(!cells_equal(
            Dialect::Oracle,
            &f,
            &Cell::Text("1".into()),
            &n("1"),
            &mut BTreeSet::new()
        ));
        assert!(!cells_equal(
            Dialect::Oracle,
            &f,
            &Cell::Null,
            &Cell::Text("NULL".into()),
            &mut BTreeSet::new()
        ));
    }

    #[test]
    fn signed_zero_is_a_difference() {
        let (w, g) = (d("BINARY_DOUBLE"), d("BINARY_DOUBLE"));
        let f = Field { want: &w, got: &g };
        assert!(!cells_equal(
            Dialect::Oracle,
            &f,
            &Cell::Float(Float::f64(0.0)),
            &Cell::Float(Float::f64(-0.0)),
            &mut BTreeSet::new()
        ));
    }

    #[test]
    fn order_modes() {
        let c = vec![d("NUMBER")];
        let r = |v: &[&str]| v.iter().map(|t| vec![n(t)]).collect::<Vec<_>>();
        let mut u = BTreeSet::new();
        let run = |o: &Order, a: &[&str], b: &[&str], u: &mut BTreeSet<&'static str>| {
            compare_rows(o, Dialect::Oracle, &c, &c, &r(a), &r(b), u).map(|d| d.kind)
        };
        assert_eq!(
            run(&Order::Ordered, &["1", "2"], &["2", "1"], &mut u),
            Some("rows-differ")
        );
        assert_eq!(
            run(&Order::Unordered, &["1", "2"], &["2", "1"], &mut u),
            None
        );
        assert_eq!(
            run(&Order::Unordered, &["1", "1"], &["1"], &mut u),
            Some("rows-multiplicity")
        );
        assert_eq!(
            run(
                &Order::Unordered,
                &["1", "1", "2"],
                &["1", "2", "2"],
                &mut u
            ),
            Some("rows-differ")
        );
        // Partial order: key = column 0; here every row has its own key.
        assert_eq!(
            run(&Order::Partial(vec![0]), &["1", "2"], &["2", "1"], &mut u),
            Some("rows-differ")
        );
    }
}
