//! Parser-free typed relational IR, plan properties, and mutation accounting
//! shared across `trixdb-sql` (G08, G15, G16, G17).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core` and `serde`.
//! Zero `sqlparser`, zero `trixdb-storage`, zero async runtime, zero session refs.

use serde::{Deserialize, Serialize};

/// Stable opaque identifiers.
pub type SchemaId = u64;
pub type TableId = u64;
pub type IndexId = u64;
pub type ColumnId = u32;
pub type DefinitionId = u64;

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortDir {
    Asc,
    Desc,
}

/// NULL ordering policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NullOrder {
    First,
    Last,
}

/// Resolved sort specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec {
    pub col_index: usize,
    pub dir: SortDir,
    pub nulls: NullOrder,
}

/// Structural properties derived for a relational or physical plan node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProperties {
    pub ordering: Vec<SortSpec>,
    pub unique_keys: Vec<Vec<usize>>,
    pub estimated_rows: Option<u64>,
    pub read_only: bool,
}

/// Physical access specialization chosen by the planner (G16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Specialization {
    Generic,
    PointLookup,
    IndexRangeScan { covering: bool },
}

/// Unified DML mutation accounting (G17): distinguishes matched vs changed vs
/// inserted vs deleted so frontends never infer affected counts from KV writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationCounts {
    pub matched: u64,
    pub changed: u64,
    pub inserted: u64,
    pub deleted: u64,
}
