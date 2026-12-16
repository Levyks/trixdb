//! Pull-style volcano operators.
//!
//! Joins, aggregation, windows, and hierarchical queries are implemented in
//! `trixdb-executor`. This module keeps the scan, filter, and sort adapters
//! that still name SQL row access, and monomorphizes the moved operators
//! over [`trixdb_ir::expr::BoundExpr`]. Deleting `trixdb-executor` stops
//! `build_query_executor` from constructing those plans.

pub mod filter;
pub mod inl_access;
pub mod scan;
pub mod sort;

#[cfg(test)]
mod merge_join_tests;

pub use filter::*;
pub use inl_access::SqlInlAccess;
pub use scan::*;
pub use sort::*;

pub use trixdb_executor::volcano::{
    Executor, InlAccess, OperatorLimits, RowBuf, RowProbe, UniqueLookup,
    UsingCoalesceExec, collect, compare_values_for_sort, estimate_row_bytes, coerce_key_row,
    hash_key_position, hash_key_row, key_domains_for_types, key_position_eq, key_rows_equal,
    FxHashMap, FxHasher,
};

pub type JoinExec = trixdb_executor::volcano::JoinExec<trixdb_ir::expr::BoundExpr>;
pub type MergeJoinExec = trixdb_executor::volcano::MergeJoinExec<trixdb_ir::expr::BoundExpr>;
pub type HashJoinExec = trixdb_executor::volcano::HashJoinExec<trixdb_ir::expr::BoundExpr>;
pub type IndexedNestedLoopExec =
    trixdb_executor::volcano::IndexedNestedLoopExec<trixdb_ir::expr::BoundExpr>;
pub type LookupJoinExec = trixdb_executor::volcano::LookupJoinExec<
    trixdb_ir::expr::BoundExpr,
    crate::rowstore::UniqueProbe,
>;
pub type HashAggregateExec = trixdb_executor::volcano::HashAggregateExec<trixdb_ir::expr::BoundExpr>;
pub type WindowExec = trixdb_executor::volcano::WindowExec<trixdb_ir::expr::BoundExpr>;
pub type ConnectByExec = trixdb_executor::volcano::ConnectByExec<trixdb_ir::expr::BoundExpr>;
pub type SemiJoinExec = trixdb_executor::volcano::SemiJoinExec<trixdb_ir::expr::BoundExpr>;
