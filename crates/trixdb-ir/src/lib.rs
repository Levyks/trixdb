//! Typed relational IR, stable object IDs, plan properties, and immutable
//! physical program specifications (G08, G15, G16).
//!
//! Depends ONLY on `trixdb-core` and `serde`: zero parser AST nodes, zero
//! executor state, zero wire protocol numbers, zero session dependencies.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::domain::{Comparison, Domain};
use trixdb_core::{DataType, Value};

/// Stable opaque identifiers.
pub type SchemaId = u64;
pub type TableId = u64;
pub type IndexId = u64;
pub type ColumnId = u32;
pub type DefinitionId = u64;
pub type PrincipalId = u64;

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortDir {
    Asc,
    Desc,
}

/// Resolved sort key specification.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec {
    pub col_index: usize,
    pub dir: SortDir,
    pub comparison: Comparison,
}

/// Structural properties derived for a relational or physical plan node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProperties {
    pub ordering: Vec<SortSpec>,
    pub unique_keys: Vec<Vec<usize>>,
    pub estimated_rows: Option<u64>,
    pub read_only: bool,
}

/// Output column descriptor in the typed IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDesc {
    pub name: String,
    pub data_type: DataType,
    pub domain: Domain,
    pub nullable: bool,
}

/// Unary operator in typed expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
    IsNull,
    IsNotNull,
}

/// Binary operator in typed expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    And,
    Or,
    Concat,
}

/// Dynamic runtime slot evaluated at execution boundary (never folded).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntimeSlotRef {
    User,
    UserId,
    Clock,
    Zone,
    LastId,
    PreviousCount,
    Variable(String),
}

/// Parser-free typed expression IR (G15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TypedExpr {
    Literal(Value),
    Param {
        index: usize,
        domain: Domain,
    },
    ColumnRef {
        index: usize,
        domain: Domain,
    },
    Slot(RuntimeSlotRef),
    Unary {
        op: UnaryOp,
        expr: Box<TypedExpr>,
        domain: Domain,
    },
    Binary {
        op: BinaryOp,
        left: Box<TypedExpr>,
        right: Box<TypedExpr>,
        comparison: Option<Comparison>,
        domain: Domain,
    },
    Cast {
        expr: Box<TypedExpr>,
        target: Domain,
    },
    Case {
        branches: Vec<(TypedExpr, TypedExpr)>,
        else_expr: Option<Box<TypedExpr>>,
        domain: Domain,
    },
    Call {
        name: String,
        args: Vec<TypedExpr>,
        domain: Domain,
        volatile: bool,
    },
}

/// Join kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
    Cross,
}

/// Aggregate function specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AggregateExpr {
    pub func: String,
    pub args: Vec<TypedExpr>,
    pub distinct: bool,
    pub domain: Domain,
}

/// Typed logical relational algebra node (G15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RelNode {
    Empty {
        schema: Vec<ColumnDesc>,
    },
    Values {
        rows: Vec<Vec<TypedExpr>>,
        schema: Vec<ColumnDesc>,
    },
    TableScan {
        table_id: TableId,
        projection: Vec<usize>,
        filter: Option<TypedExpr>,
        schema: Vec<ColumnDesc>,
    },
    Filter {
        input: Box<RelNode>,
        predicate: TypedExpr,
    },
    Project {
        input: Box<RelNode>,
        exprs: Vec<TypedExpr>,
        schema: Vec<ColumnDesc>,
    },
    Join {
        kind: JoinKind,
        left: Box<RelNode>,
        right: Box<RelNode>,
        on: Option<TypedExpr>,
        schema: Vec<ColumnDesc>,
    },
    Aggregate {
        input: Box<RelNode>,
        group_by: Vec<TypedExpr>,
        aggregates: Vec<AggregateExpr>,
        schema: Vec<ColumnDesc>,
    },
    Sort {
        input: Box<RelNode>,
        order_by: Vec<SortSpec>,
    },
    Limit {
        input: Box<RelNode>,
        offset: Option<TypedExpr>,
        limit: Option<TypedExpr>,
    },
}

/// Bound DML / Query statement ready for planning (G15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BoundStatement {
    Query {
        root: RelNode,
        output: Vec<ColumnDesc>,
    },
    Insert {
        table_id: TableId,
        columns: Vec<usize>,
        source: RelNode,
        returning: Vec<TypedExpr>,
    },
    Update {
        table_id: TableId,
        assignments: Vec<(usize, TypedExpr)>,
        predicate: Option<TypedExpr>,
        returning: Vec<TypedExpr>,
    },
    Delete {
        table_id: TableId,
        predicate: Option<TypedExpr>,
        returning: Vec<TypedExpr>,
    },
}

/// Physical access specialization chosen by the planner (G16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Specialization {
    Generic,
    PointLookup {
        table_id: TableId,
        key_exprs: Vec<TypedExpr>,
    },
    IndexRangeScan {
        table_id: TableId,
        index_id: IndexId,
        low: Option<Vec<TypedExpr>>,
        high: Option<Vec<TypedExpr>>,
        covering: bool,
    },
}

/// Physical operator inside a reusable immutable [`PhysicalProgram`] (G16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PhysicalOp {
    SeqScan {
        table_id: TableId,
        projection: Vec<usize>,
        filter: Option<TypedExpr>,
    },
    IndexScan {
        table_id: TableId,
        index_id: IndexId,
        low: Option<Vec<TypedExpr>>,
        high: Option<Vec<TypedExpr>>,
        projection: Vec<usize>,
        residual: Option<TypedExpr>,
    },
    Values {
        rows: Vec<Vec<TypedExpr>>,
    },
    Filter {
        input: Box<PhysicalOp>,
        predicate: TypedExpr,
    },
    Project {
        input: Box<PhysicalOp>,
        exprs: Vec<TypedExpr>,
    },
    HashJoin {
        kind: JoinKind,
        build: Box<PhysicalOp>,
        probe: Box<PhysicalOp>,
        build_keys: Vec<TypedExpr>,
        probe_keys: Vec<TypedExpr>,
        residual: Option<TypedExpr>,
    },
    NestedLoopJoin {
        kind: JoinKind,
        left: Box<PhysicalOp>,
        right: Box<PhysicalOp>,
        predicate: Option<TypedExpr>,
    },
    HashAggregate {
        input: Box<PhysicalOp>,
        group_by: Vec<TypedExpr>,
        aggregates: Vec<AggregateExpr>,
    },
    Sort {
        input: Box<PhysicalOp>,
        order_by: Vec<SortSpec>,
    },
    Limit {
        input: Box<PhysicalOp>,
        offset: Option<TypedExpr>,
        limit: Option<TypedExpr>,
    },
}

/// Reusable, immutable physical program shared across sessions and executions (G16).
/// Contains NO mutable per-execution state, NO transaction handles, NO session pointers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhysicalProgram {
    pub root: PhysicalOp,
    pub output: Arc<[ColumnDesc]>,
    pub properties: PlanProperties,
    pub specialization: Specialization,
}
