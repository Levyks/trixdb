//! The pull-style operators a physical plan is built into: the leaf, filter,
//! projection and sort operators here, and the join, aggregation, window and
//! hierarchy operators of [`crate::volcano`] instantiated over
//! [`trixdb_ir::expr::BoundExpr`].

mod filter;
mod order;
mod sort;
mod values;

#[cfg(test)]
mod merge_join_tests;

pub use filter::*;
pub(crate) use order::{Direction, RowKeys, sort_rows, sorted_order};
pub use sort::*;
pub(crate) use sort::{
    SpillMerge, SpillRun, SpillRunReader, SpillRunWriter, compact_spill_runs, compare_rows_for_sort,
};
pub use values::*;

pub use crate::scan::ScanExec;
pub use crate::volcano::{
    Executor, InlAccess, KeyDomain, KeyTable, OperatorLimits, RowBuf, RowProbe, UniqueLookup,
    UsingCoalesceExec, coerce_key_row, collect, compare_keys_for_sort, compare_values_for_sort,
    estimate_row_bytes, key_domains_for_types, key_rows_equal, sort_domain,
};

pub type JoinExec = crate::volcano::JoinExec<trixdb_ir::expr::BoundExpr>;
pub type MergeJoinExec = crate::volcano::MergeJoinExec<trixdb_ir::expr::BoundExpr>;
pub type HashJoinExec = crate::volcano::HashJoinExec<trixdb_ir::expr::BoundExpr>;
pub type IndexedNestedLoopExec = crate::volcano::IndexedNestedLoopExec<trixdb_ir::expr::BoundExpr>;
pub type LookupJoinExec =
    crate::volcano::LookupJoinExec<trixdb_ir::expr::BoundExpr, crate::UniqueProbe>;
pub type HashAggregateExec = crate::volcano::HashAggregateExec<trixdb_ir::expr::BoundExpr>;
pub type WindowExec = crate::volcano::WindowExec<trixdb_ir::expr::BoundExpr>;
pub type ConnectByExec = crate::volcano::ConnectByExec<trixdb_ir::expr::BoundExpr>;
pub type SemiJoinExec = crate::volcano::SemiJoinExec<trixdb_ir::expr::BoundExpr>;
