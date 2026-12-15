//! Pure logical relational algebra IR (`AST -> LogicalPlan -> optimize -> PhysicalPlan`).
//!
//! This module contains zero storage (`Transaction`, `LazyScan`, `FrozenReadView`)
//! and zero physical executor (`Box<dyn Executor>`) coupling.

use std::sync::Arc;

use sqlparser::ast::Expr;
use trixdb_core::{ColumnMeta, DataType};

use crate::catalog::{TableDef, ViewDef};
use crate::executor::JoinType;
use crate::expr::{AggregateSpec, BoundExpr, ScalarSubqueryCapture, Scope, WindowSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogicalSetOpKind {
    UnionAll,
    Intersect,
    Except,
}

/// Row-lock specification from `SELECT ... FOR UPDATE / SHARE`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LogicalLockSpec {
    pub(crate) mode: trixdb_storage::LockMode,
    pub(crate) wait: trixdb_storage::LockWait,
}

/// Complete logical query tree produced by binding and refined by optimization.
#[derive(Debug, Clone)]
pub(crate) struct LogicalQuery {
    pub(crate) body: Box<LogicalPlan>,
    pub(crate) order_by: Option<Vec<LogicalSortKey>>,
    pub(crate) carry_input_for_order: bool,
    pub(crate) output_schema: Vec<ColumnMeta>,
    pub(crate) projection: Vec<BoundExpr>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: u64,
    /// Row limit that needs the sorted result (`WITH TIES`, `PERCENT`).
    pub(crate) window: Option<crate::executor::FetchWindow>,
    pub(crate) deferred_projection: Option<Vec<BoundExpr>>,
    #[allow(dead_code)]
    pub(crate) used_outer: bool,
    pub(crate) locks: Option<LogicalLockSpec>,
}

#[derive(Debug, Clone)]
pub(crate) struct LogicalSortKey {
    pub(crate) expr: BoundExpr,
    pub(crate) desc: bool,
    pub(crate) nulls_first: bool,
}

/// Subquery captures waiting to be lowered into demand-driven runtime evaluators.
#[derive(Debug, Clone)]
pub(crate) struct LogicalSubqueryBatch {
    pub(crate) captures: Vec<ScalarSubqueryCapture>,
}

/// Optional base-table descriptor on the right side of a join so physical
/// lowering can consider MergeJoin or IndexedNestedLoop without re-parsing.
#[derive(Debug, Clone)]
pub(crate) struct LogicalRightJoinCandidate {
    pub(crate) table: Option<Arc<TableDef>>,
    pub(crate) qualifier: String,
    pub(crate) constraint_on: Option<BoundExpr>,
    pub(crate) reject_reason: Option<&'static str>,
    pub(crate) unsupported_syntax: bool,
    /// The join feeds a lone `COUNT(*)`, which the indexed loop answers from
    /// index keys alone.
    pub(crate) count_only: bool,
}

/// Base table scan description without storage/partition execution state.
#[derive(Debug, Clone)]
pub(crate) struct LogicalTableScan {
    pub(crate) table: Arc<TableDef>,
    #[allow(dead_code)]
    pub(crate) qualifier: String,
    #[allow(dead_code)]
    pub(crate) scope: Scope,
    pub(crate) scan_schema: Vec<ColumnMeta>,
    pub(crate) scan_predicate: Option<BoundExpr>,
    pub(crate) bound_filter: Option<BoundExpr>,
    pub(crate) extracted_selection: Option<Expr>,
    pub(crate) owns_selection: bool,
    #[allow(dead_code)]
    pub(crate) needs_rownum: bool,
    pub(crate) desc_order_hint: bool,
    pub(crate) needed_columns: Option<Vec<bool>>,
    #[allow(dead_code)]
    pub(crate) output_reachable: Vec<bool>,
}

/// Virtual dictionary / `V$` table scan metadata.
#[derive(Debug, Clone)]
pub(crate) struct LogicalSysRelScan {
    pub(crate) parts: Vec<String>,
    pub(crate) columns: Vec<ColumnMeta>,
    #[allow(dead_code)]
    pub(crate) scope: Scope,
    pub(crate) bound_filter: Option<BoundExpr>,
}

/// Expanded view metadata.
#[derive(Debug, Clone)]
pub(crate) struct LogicalViewScan {
    pub(crate) _view: Arc<ViewDef>,
    pub(crate) query: Box<LogicalQuery>,
    pub(crate) view_config: crate::config::SessionConfig,
    pub(crate) _scope: Scope,
    pub(crate) bound_filter: Option<BoundExpr>,
}

/// Selection conjunct paired with its optional source AST piece for J4 enforcement elimination.
#[derive(Debug, Clone)]
pub(crate) struct LogicalConjunct {
    pub(crate) ast: Option<Expr>,
    pub(crate) expr: BoundExpr,
}

/// The parts of a hierarchical query beyond its connect condition.
#[derive(Debug, Clone)]
pub(crate) struct HierarchyExtras {
    pub siblings: Vec<crate::expr::WindowOrderKey>,
    pub paths: Vec<crate::expr::HierarchyPath>,
    /// Whether `CONNECT_BY_ISLEAF` or `CONNECT_BY_ISCYCLE` is referenced.
    pub wants_leaf: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum LogicalPlan {
    Dual {
        output_schema: Vec<ColumnMeta>,
    },
    TableScan(Box<LogicalTableScan>),
    SysRelScan(LogicalSysRelScan),
    /// Rows computed while planning (recursive `WITH`).
    Materialized {
        rows: std::sync::Arc<Vec<trixdb_core::Row>>,
        output_schema: Vec<ColumnMeta>,
    },
    Derived {
        query: Box<LogicalQuery>,
        output_schema: Vec<ColumnMeta>,
    },
    View(LogicalViewScan),
    ConnectBy {
        input: Box<LogicalPlan>,
        condition: BoundExpr,
        start_with: Option<BoundExpr>,
        nocycle: bool,
        has_prior: bool,
        scan_width: usize,
        extras: Box<HierarchyExtras>,
        output_schema: Vec<ColumnMeta>,
    },
    Join {
        left: Box<LogicalPlan>,
        right: Box<LogicalPlan>,
        join_type: JoinType,
        predicate: Option<BoundExpr>,
        coalesce_pairs: Vec<(usize, usize)>,
        left_width: usize,
        right_width: usize,
        left_scope: Scope,
        merged_scope: Scope,
        output_schema: Vec<ColumnMeta>,
        right_candidate: Option<LogicalRightJoinCandidate>,
        /// True when a left-scan enforcement fact can satisfy the right side's
        /// post-join filter elimination (only inner/cross joins propagate left).
        propagate_enforced: bool,
    },
    /// Logical selection above a relation before physical scan enforcement stripping.
    Selection {
        input: Box<LogicalPlan>,
        scope: Scope,
        /// When `Some`, these came from the factor itself (simple table/view/sysrel).
        direct_filter: Option<BoundExpr>,
        /// Top-level WHERE conjuncts above multi-table/complex FROM factors.
        post_conjuncts: Vec<LogicalConjunct>,
        subqueries: Option<LogicalSubqueryBatch>,
        has_rownum: bool,
    },
    Aggregate {
        input: Box<LogicalPlan>,
        input_width: usize,
        group_exprs: Vec<BoundExpr>,
        specs: Vec<AggregateSpec>,
        output_exprs: Vec<BoundExpr>,
        having: Option<BoundExpr>,
        physical_schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    Project {
        input: Box<LogicalPlan>,
        exprs: Vec<BoundExpr>,
        subqueries: Option<LogicalSubqueryBatch>,
        physical_schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    /// Appends one column per analytic call to every input row.
    Window {
        input: Box<LogicalPlan>,
        specs: Vec<WindowSpec>,
        output_schema: Vec<ColumnMeta>,
    },
    Distinct {
        input: Box<LogicalPlan>,
        width: Option<usize>,
        output_schema: Vec<ColumnMeta>,
    },
    SetOp {
        left: Box<LogicalPlan>,
        right: Box<LogicalPlan>,
        op: LogicalSetOpKind,
        left_coercions: Option<Vec<DataType>>,
        right_coercions: Option<Vec<DataType>>,
        output_schema: Vec<ColumnMeta>,
    },
}

impl LogicalPlan {
    pub(crate) fn output_schema(&self) -> &[ColumnMeta] {
        match self {
            Self::Dual { output_schema }
            | Self::Derived { output_schema, .. }
            | Self::ConnectBy { output_schema, .. }
            | Self::Join { output_schema, .. }
            | Self::Distinct { output_schema, .. }
            | Self::Window { output_schema, .. }
            | Self::Materialized { output_schema, .. }
            | Self::SetOp { output_schema, .. } => output_schema,
            Self::TableScan(scan) => &scan.scan_schema,
            Self::SysRelScan(sys) => &sys.columns,
            Self::View(v) => &v.query.output_schema,
            Self::Selection { input, .. } => input.output_schema(),
            Self::Aggregate { physical_schema, .. } | Self::Project { physical_schema, .. } => {
                physical_schema
            }
        }
    }
}
