//! Physical access specifications of one table: which keys a read visits, in
//! canonical key values. Planning decides them; the executor encodes them.

use trixdb_core::Value;

/// One end of a key range.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyBound<V = Value> {
    pub value: V,
    pub inclusive: bool,
}

/// One leading-key equality prefix and an optional bound on the next column.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryRange<V = Value> {
    pub prefix: Vec<V>,
    pub lower: Option<KeyBound<V>>,
    pub upper: Option<KeyBound<V>>,
}

/// The keys a scan of one table visits. A bound path holds the canonical key
/// of each column, never NULL; a compiled path holds `V = usize`, the operand
/// that supplies each key when the path is bound.
#[derive(Debug, Clone, PartialEq)]
pub enum AccessPath<V = Value> {
    /// The whole primary key is pinned: one lookup per partition.
    Point(Vec<V>),
    /// A one-column primary key pinned to any of these keys, as by an `IN`
    /// list: one lookup per key and partition, in key order, each key once.
    Points(Vec<V>),
    /// Leading primary-key columns pinned by `prefix`, the next one bounded.
    PrimaryRange {
        prefix: Vec<V>,
        lower: Option<KeyBound<V>>,
        upper: Option<KeyBound<V>>,
    },
    /// Disjoint primary ranges for an IN list on leading key columns.
    PrimaryRanges(Vec<PrimaryRange<V>>),
    /// Entries of one secondary index with an equality prefix and optional
    /// bounds on the following column. An empty prefix without bounds walks
    /// the whole index.
    IndexRange {
        index_id: u32,
        prefix: Vec<V>,
        lower: Option<KeyBound<V>>,
        upper: Option<KeyBound<V>>,
    },
    /// Every row in primary-key order.
    Full,
}

impl<V> AccessPath<V> {
    /// Whether rows arrive in row-key order (secondary-index walks arrive in
    /// index order).
    pub fn yields_row_order(&self) -> bool {
        !matches!(self, Self::IndexRange { .. })
    }

    /// Whether a reverse walk of the stored rows is meaningful for this path.
    pub fn is_row_range(&self) -> bool {
        matches!(
            self,
            Self::PrimaryRange { .. } | Self::PrimaryRanges(_) | Self::Full
        )
    }

    /// The same path with every key translated.
    pub fn map<U>(&self, key: &mut impl FnMut(&V) -> U) -> AccessPath<U> {
        fn bound<V, U>(
            bound: &Option<KeyBound<V>>,
            key: &mut impl FnMut(&V) -> U,
        ) -> Option<KeyBound<U>> {
            bound.as_ref().map(|bound| KeyBound {
                value: key(&bound.value),
                inclusive: bound.inclusive,
            })
        }
        match self {
            Self::Point(keys) => AccessPath::Point(keys.iter().map(&mut *key).collect()),
            Self::Points(keys) => AccessPath::Points(keys.iter().map(&mut *key).collect()),
            Self::PrimaryRange {
                prefix,
                lower,
                upper,
            } => AccessPath::PrimaryRange {
                prefix: prefix.iter().map(&mut *key).collect(),
                lower: bound(lower, key),
                upper: bound(upper, key),
            },
            Self::PrimaryRanges(ranges) => AccessPath::PrimaryRanges(
                ranges
                    .iter()
                    .map(|range| PrimaryRange {
                        prefix: range.prefix.iter().map(&mut *key).collect(),
                        lower: bound(&range.lower, key),
                        upper: bound(&range.upper, key),
                    })
                    .collect(),
            ),
            Self::IndexRange {
                index_id,
                prefix,
                lower,
                upper,
            } => AccessPath::IndexRange {
                index_id: *index_id,
                prefix: prefix.iter().map(&mut *key).collect(),
                lower: bound(lower, key),
                upper: bound(upper, key),
            },
            Self::Full => AccessPath::Full,
        }
    }
}

/// One way to read the rows matching equalities on a fixed set of join key
/// columns. `positions` index the join's key values. A shape applies to a
/// probe whose values it names all convert to key values; shapes are tried in
/// order and a probe none applies to reads every row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeShape {
    /// Positions of every primary-key column, in key order.
    Point { positions: Vec<usize> },
    /// Positions of leading primary-key columns, in key order. The longest
    /// convertible leading run is used.
    PrimaryPrefix { positions: Vec<usize> },
    /// The position of the first column of a secondary index.
    IndexEq { index_id: u32, position: usize },
}

/// One inclusive or exclusive bound of an index range walk. `probe` is the
/// caller's operand slot that supplies the value when the walk is bound.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeBoundProgram {
    pub probe: usize,
    pub inclusive: bool,
}

/// Ordered walk of one physical secondary index, bounded on its leading column.
/// Bounds are operand slots, so one compiled spec serves every execution.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeProgram {
    pub table_id: u32,
    pub index_id: u32,
    pub eq: Option<usize>,
    pub lower: Option<RangeBoundProgram>,
    pub upper: Option<RangeBoundProgram>,
    /// Walk the index backwards to satisfy a descending ORDER BY.
    pub reverse: bool,
    /// Leading NULL entries can be skipped when there is no lower bound: the
    /// column is NOT NULL or a comparison on it rejects NULL.
    pub skip_nulls: bool,
}
