//! The bound logical query tree of one statement: parser-free relational
//! algebra over IR expressions, with no storage or executor types.
//!
//! What only a frontend can plan later (a captured subquery body, the binding
//! environment of an expanded view) is opaque here and named by
//! [`PlanPayload`].

use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use trixdb_catalog::{TableDef, ViewDef};
use trixdb_core::{ColumnMeta, DataType};
use trixdb_ir::Scope;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, HierarchyExtras, SortKey, WindowSpec};
use trixdb_ir::spec::{JoinType, SetOperator};

/// The frontend values a logical tree carries without reading them.
pub trait PlanPayload: Debug + Clone + Copy {
    /// A subquery body the binder captured and has not compiled.
    type Subquery: Debug + Clone;
    /// The binding environment of an expanded view body.
    type ViewEnv: Debug + Clone;
    /// The body of a `LATERAL` join, evaluated once per left row.
    type Correlated: Debug + Clone;
    /// One recursive `WITH` entry, evaluated once per execution.
    type Recursion: Debug + Clone;
}

/// Row-lock specification from `SELECT ... FOR UPDATE / SHARE`.
#[derive(Debug, Clone, Copy)]
pub struct LogicalLockSpec {
    pub exclusive: bool,
    pub wait: RowLockWait,
}

/// The rows of one base table a locking read holds.
#[derive(Debug, Clone)]
pub struct LogicalLockTarget {
    pub table: Arc<TableDef>,
    /// Where the input row carries each column of the table.
    pub columns: Vec<usize>,
    pub spec: LogicalLockSpec,
}

/// What a locking read does when another transaction holds the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLockWait {
    Wait(Duration),
    NoWait,
    SkipLocked,
}

/// Complete logical query tree produced by binding and refined by optimization.
#[derive(Debug, Clone)]
pub struct LogicalQuery<P: PlanPayload> {
    /// Recursive `WITH` entries the body reads, in declaration order.
    pub recursion: Vec<P::Recursion>,
    pub body: Box<LogicalPlan<P>>,
    pub order_by: Option<Vec<SortKey>>,
    pub carry_input_for_order: bool,
    pub output_schema: Vec<ColumnMeta>,
    pub projection: Vec<BoundExpr>,
    pub row_limit: Option<trixdb_ir::spec::RowLimit<BoundExpr>>,
    pub deferred_projection: Option<Vec<BoundExpr>>,
    /// How many enclosing blocks out the query reads, 0 when it stands alone.
    pub outer_reach: usize,
}

impl<P: PlanPayload> LogicalQuery<P> {
    /// The row limit when no execution can change it. `Ok(None)` means it is
    /// left to each execution.
    pub fn constant_window(
        &self,
    ) -> Result<Option<trixdb_ir::spec::RowWindow>, trixdb_core::DbError> {
        let Some(limit) = &self.row_limit else {
            return Ok(Some(trixdb_ir::spec::RowWindow {
                offset: 0,
                count: None,
            }));
        };
        if [&limit.offset, &limit.count]
            .into_iter()
            .flatten()
            .any(trixdb_ir::expr::contains_open_value)
        {
            return Ok(None);
        }
        let empty = trixdb_core::Row::new(Vec::new());
        limit.resolve(|operand| operand.eval(&empty)).map(Some)
    }
}

/// Identity of one top-level `WHERE` conjunct of a select block: its position
/// in the flattened `AND` chain. A scan that pushed a conjunct down and the
/// selection above it refer to the same predicate through this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConjunctId(pub u32);

/// Subquery captures waiting to be lowered into demand-driven runtime evaluators.
#[derive(Debug, Clone)]
pub struct LogicalSubqueryBatch<P: PlanPayload> {
    pub captures: Vec<P::Subquery>,
}

/// Optional base-table descriptor on the right side of a join so physical
/// lowering can consider MergeJoin or IndexedNestedLoop without re-parsing.
#[derive(Debug, Clone)]
pub struct LogicalRightJoinCandidate {
    pub table: Option<Arc<TableDef>>,
    pub qualifier: String,
    pub constraint_on: Option<BoundExpr>,
    pub reject_reason: Option<&'static str>,
    pub unsupported_syntax: bool,
    /// The join feeds a lone `COUNT(*)`, which the indexed loop answers from
    /// index keys alone.
    pub count_only: bool,
}

/// Base table scan description without storage/partition execution state.
#[derive(Debug, Clone)]
pub struct LogicalTableScan {
    pub table: Arc<TableDef>,
    pub qualifier: String,
    pub scope: Scope,
    pub scan_schema: Vec<ColumnMeta>,
    pub scan_predicate: Option<BoundExpr>,
    pub bound_filter: Option<BoundExpr>,
    /// The single `WHERE` conjunct this scan took over for itself, when
    /// exactly one was local to it.
    pub pushed_conjunct: Option<ConjunctId>,
    pub owns_selection: bool,
    pub needs_rownum: bool,
    pub desc_order_hint: bool,
    pub needed_columns: Option<Vec<bool>>,
    pub output_reachable: Vec<bool>,
}

/// Virtual dictionary / `V$` table scan metadata.
#[derive(Debug, Clone)]
pub struct LogicalSysRelScan {
    pub parts: Vec<String>,
    pub columns: Vec<ColumnMeta>,
    pub scope: Scope,
    pub bound_filter: Option<BoundExpr>,
    /// Columns the statement reads; `None` reads all of them.
    pub needed_columns: Option<Vec<bool>>,
    /// Equality filters the selection implies, pushed to the provider.
    pub filters: Vec<trixdb_catalog::ColumnFilter>,
}

/// A `JSON_TABLE` row source. The arguments are evaluated once when the
/// statement opens the function; columns and paths live in `plan`.
#[derive(Debug, Clone)]
pub struct LogicalTableFunction {
    pub plan: trixdb_ir::table_function::TableFunctionPlan,
    pub args: Vec<BoundExpr>,
    pub scope: Scope,
    pub output_schema: Vec<ColumnMeta>,
}

/// Expanded view metadata.
#[derive(Debug, Clone)]
pub struct LogicalViewScan<P: PlanPayload> {
    pub view: Arc<ViewDef>,
    pub query: Box<LogicalQuery<P>>,
    pub env: P::ViewEnv,
    pub scope: Scope,
    pub bound_filter: Option<BoundExpr>,
}

/// Selection conjunct with the identity used to drop it once a scan enforces it.
#[derive(Debug, Clone)]
pub struct LogicalConjunct {
    pub id: ConjunctId,
    pub expr: BoundExpr,
}

#[derive(Debug, Clone)]
pub enum LogicalPlan<P: PlanPayload> {
    Dual {
        output_schema: Vec<ColumnMeta>,
    },
    TableScan(Box<LogicalTableScan>),
    SysRelScan(LogicalSysRelScan),
    TableFunction(Box<LogicalTableFunction>),
    /// The rows a recursive `WITH` name stands for in this execution.
    WorkingTable {
        name: String,
        output_schema: Vec<ColumnMeta>,
    },
    /// Appends the rows the right body yields for each left row.
    Lateral {
        left: Box<LogicalPlan<P>>,
        right: P::Correlated,
        /// The columns the right body correlates against.
        left_scope: Scope,
        predicate: Option<BoundExpr>,
        /// LEFT JOIN: a left row without a match is null-extended.
        keep_unmatched: bool,
        right_width: usize,
        output_schema: Vec<ColumnMeta>,
    },
    Derived {
        query: Box<LogicalQuery<P>>,
        output_schema: Vec<ColumnMeta>,
    },
    View(LogicalViewScan<P>),
    ConnectBy {
        input: Box<LogicalPlan<P>>,
        condition: BoundExpr,
        start_with: Option<BoundExpr>,
        nocycle: bool,
        has_prior: bool,
        scan_width: usize,
        extras: Box<HierarchyExtras>,
        output_schema: Vec<ColumnMeta>,
    },
    Join {
        left: Box<LogicalPlan<P>>,
        right: Box<LogicalPlan<P>>,
        join_type: JoinType,
        predicate: Option<BoundExpr>,
        /// Subqueries the predicate reads.
        subqueries: Option<LogicalSubqueryBatch<P>>,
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
        /// `STRAIGHT_JOIN`: the left input is read first.
        in_order: bool,
    },
    /// The columns of `input`, each at its place in `columns`.
    Permute {
        input: Box<LogicalPlan<P>>,
        columns: Vec<usize>,
        output_schema: Vec<ColumnMeta>,
    },
    /// Logical selection above a relation before physical scan enforcement stripping.
    Selection {
        input: Box<LogicalPlan<P>>,
        scope: Scope,
        /// When `Some`, these came from the factor itself (simple table/view/sysrel).
        direct_filter: Option<BoundExpr>,
        /// Top-level WHERE conjuncts above multi-table/complex FROM factors.
        post_conjuncts: Vec<LogicalConjunct>,
        subqueries: Option<LogicalSubqueryBatch<P>>,
        has_rownum: bool,
    },
    /// Locks, for every input row, the table rows it was made from.
    LockRows {
        input: Box<LogicalPlan<P>>,
        targets: Vec<LogicalLockTarget>,
    },
    Aggregate {
        input: Box<LogicalPlan<P>>,
        input_width: usize,
        group_exprs: Vec<BoundExpr>,
        /// The grouping sets of rolling/grouping-set aggregation; `None` is an
        /// ordinary GROUP BY with one implicit full set. Each set lists the
        /// indices of its active `group_exprs`.
        grouping_sets: Option<Vec<Vec<usize>>>,
        specs: Vec<AggregateSpec>,
        /// Subqueries the grouping and the aggregated expressions read.
        subqueries: Option<LogicalSubqueryBatch<P>>,
        output_exprs: Vec<BoundExpr>,
        having: Option<BoundExpr>,
        physical_schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    Project {
        input: Box<LogicalPlan<P>>,
        exprs: Vec<BoundExpr>,
        subqueries: Option<LogicalSubqueryBatch<P>>,
        physical_schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    /// Appends one column per analytic call to every input row.
    Window {
        input: Box<LogicalPlan<P>>,
        specs: Vec<WindowSpec>,
        output_schema: Vec<ColumnMeta>,
    },
    Distinct {
        input: Box<LogicalPlan<P>>,
        width: Option<usize>,
        output_schema: Vec<ColumnMeta>,
    },
    SetOp {
        left: Box<LogicalPlan<P>>,
        right: Box<LogicalPlan<P>>,
        op: SetOperator,
        left_coercions: Option<Vec<DataType>>,
        right_coercions: Option<Vec<DataType>>,
        output_schema: Vec<ColumnMeta>,
    },
}

impl<P: PlanPayload> LogicalPlan<P> {
    pub fn output_schema(&self) -> &[ColumnMeta] {
        match self {
            Self::Dual { output_schema }
            | Self::Derived { output_schema, .. }
            | Self::ConnectBy { output_schema, .. }
            | Self::Join { output_schema, .. }
            | Self::Distinct { output_schema, .. }
            | Self::Permute { output_schema, .. }
            | Self::Window { output_schema, .. }
            | Self::WorkingTable { output_schema, .. }
            | Self::Lateral { output_schema, .. }
            | Self::SetOp { output_schema, .. } => output_schema,
            Self::TableScan(scan) => &scan.scan_schema,
            Self::SysRelScan(sys) => &sys.columns,
            Self::TableFunction(function) => &function.output_schema,
            Self::View(v) => &v.query.output_schema,
            Self::Selection { input, .. } | Self::LockRows { input, .. } => input.output_schema(),
            Self::Aggregate {
                physical_schema, ..
            }
            | Self::Project {
                physical_schema, ..
            } => physical_schema,
        }
    }
}
