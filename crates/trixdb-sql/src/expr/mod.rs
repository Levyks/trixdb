//! AST-to-IR expression binding.

mod bind;
#[cfg(test)]
mod builtin_tests;

pub use bind::*;

use trixdb_ir::Scope;

/// A scalar subquery captured during binding: the raw query AST plus the
/// column scope visible at the capture position. Correlated references
/// inside the subquery resolve against this scope when the subquery is
/// planned; per-row evaluation substitutes the row's own values.
#[derive(Debug, Clone)]
pub struct ScalarSubqueryCapture {
    pub query: Box<sqlparser::ast::Query>,
    pub outer_scope: Scope,
    /// EXISTS evaluation: row presence is the whole semantics, so per-row
    /// evaluation stops at the first row instead of raising the multi-row
    /// single-row-subquery error. Set when the capture comes from an
    /// `EXISTS` predicate whose projection was rewritten to a constant.
    pub first_row_only: bool,
    /// `IN` evaluation: every row of the single output column is wanted.
    pub list: bool,
    /// What the planner derived from `query`, kept with the program that
    /// captured it so later executions reuse it.
    pub(crate) compiled: crate::planner::subquery::CompiledCapture,
}
