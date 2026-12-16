//! Physical access specifications of one table: which keys a read visits, in
//! canonical key values. Planning decides them; the executor encodes them.

use trixdb_core::Value;

/// One end of a key range.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyBound {
    pub value: Value,
    pub inclusive: bool,
}

/// The keys a scan of one table visits. Every value is already the canonical
/// key of its column and is never NULL.
#[derive(Debug, Clone, PartialEq)]
pub enum AccessPath {
    /// The whole primary key is pinned: one lookup per partition.
    Point(Vec<Value>),
    /// Leading primary-key columns pinned by `prefix`, the next one bounded.
    PrimaryRange {
        prefix: Vec<Value>,
        lower: Option<KeyBound>,
        upper: Option<KeyBound>,
    },
    /// Entries of one secondary index bounded on its first column. Without
    /// bounds the whole index is walked.
    IndexRange {
        index_id: u32,
        lower: Option<KeyBound>,
        upper: Option<KeyBound>,
    },
    /// Every row in primary-key order.
    Full,
}

impl AccessPath {
    /// Whether rows arrive in row-key order (secondary-index walks arrive in
    /// index order).
    pub fn yields_row_order(&self) -> bool {
        !matches!(self, Self::IndexRange { .. })
    }

    /// Whether a reverse walk of the stored rows is meaningful for this path.
    pub fn is_row_range(&self) -> bool {
        matches!(self, Self::PrimaryRange { .. } | Self::Full)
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
