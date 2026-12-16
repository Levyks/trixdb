//! Typed relational IR arenas, property inference, plan verifier, reusable
//! physical program specs, and unified mutation accounting (G15, G16, G17).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::domain::{Comparison, Domain};
use trixdb_core::{DataType, DbError, Value};

use crate::{BinaryOp, CompareOp, RuntimeSlot, SortSpec, UnaryOp, Validity};

/// Checked arena indices (G15.A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RelId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExprId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SlotId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SubplanId(pub u32);

/// Output column descriptor in the typed IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSlot {
    pub slot: SlotId,
    pub name: String,
    pub data_type: DataType,
    pub domain: Domain,
    pub nullable: bool,
    pub hidden: bool,
}

/// Expression properties inferred bottom-up for safe rewrites (G15.C).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExprProps {
    pub volatile: bool,
    pub may_fail: bool,
    pub has_subquery: bool,
    pub has_runtime_slot: bool,
    pub rejects_null: bool,
}

/// Parser-free expression node stored in [`Plan::exprs`] (G15.A/B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExprNode {
    pub op: ExprOp,
    pub data_type: DataType,
    pub nullable: bool,
    pub props: ExprProps,
}

/// Closed typed expression operations (G15.A/B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExprOp {
    Input(SlotId),
    Outer { depth: u16, slot: SlotId },
    Bind(usize),
    Runtime(RuntimeSlot),
    Constant(Value),
    Unary { op: UnaryOp, expr: ExprId },
    Binary { op: BinaryOp, left: ExprId, right: ExprId },
    Compare { op: CompareOp, cmp: Comparison, left: ExprId, right: ExprId },
    /// `expr IS NULL` / `expr IS NOT NULL`. Used by runtime access guards so
    /// a NULL probe takes the generic scan instead of encoding a key.
    IsNull { expr: ExprId, negated: bool },
    Cast { expr: ExprId, target: Domain },
    LazyCase { branches: Vec<(ExprId, ExprId)>, else_expr: Option<ExprId> },
    Builtin { name: String, args: Vec<ExprId> },
    Subquery(SubplanId),
    Routine { owner: String, name: String, args: Vec<ExprId> },
}

/// Join strategy / semantics.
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

/// Set operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SetOpKind {
    Union,
    UnionAll,
    Intersect,
    Except,
}

/// Logical relational algebra operators stored in [`Plan::nodes`] (G15.B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Rel {
    Scan {
        table_id: u32,
        output_slots: Vec<SlotId>,
        predicate: Option<ExprId>,
    },
    Values {
        rows: Vec<Vec<ExprId>>,
        output_slots: Vec<SlotId>,
    },
    Virtual {
        provider: String,
        output_slots: Vec<SlotId>,
        predicate: Option<ExprId>,
    },
    Filter {
        input: RelId,
        predicate: ExprId,
    },
    Project {
        input: RelId,
        exprs: Vec<(SlotId, ExprId)>,
    },
    Join {
        kind: JoinKind,
        left: RelId,
        right: RelId,
        on: Option<ExprId>,
    },
    Aggregate {
        input: RelId,
        group_by: Vec<ExprId>,
        aggregates: Vec<(SlotId, String, Vec<ExprId>, bool)>,
    },
    Window {
        input: RelId,
        exprs: Vec<(SlotId, String, Vec<ExprId>)>,
    },
    Distinct {
        input: RelId,
    },
    Set {
        kind: SetOpKind,
        left: RelId,
        right: RelId,
    },
    Sort {
        input: RelId,
        order_by: Vec<SortSpec<ExprId>>,
    },
    Fetch {
        input: RelId,
        offset: Option<ExprId>,
        limit: Option<ExprId>,
        with_ties: bool,
    },
    Apply {
        left: RelId,
        right: RelId,
        outer_slots: Vec<SlotId>,
    },
    Recursive {
        anchor: RelId,
        step: RelId,
        union_all: bool,
    },
    Hierarchy {
        input: RelId,
        start_with: Option<ExprId>,
        connect_by: ExprId,
        nocycle: bool,
    },
    Lock {
        input: RelId,
        nowait: bool,
        wait_secs: Option<u64>,
        skip_locked: bool,
    },
}

/// Structural properties inferred for a relational plan (G15.C).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProperties {
    pub ordering: Vec<SortSpec<SlotId>>,
    pub unique_keys: Vec<Vec<SlotId>>,
    pub required_slots: Vec<SlotId>,
    pub estimated_rows: Option<u64>,
    pub read_only: bool,
}

/// Complete parser-free typed relational plan arena (G15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub nodes: Box<[Rel]>,
    pub exprs: Box<[ExprNode]>,
    pub root: RelId,
    pub schema: Arc<[OutputSlot]>,
    pub properties: PlanProperties,
}

/// Structural verifier checking node/expr bounds, slot reachability, and outer
/// capture legality before lowering (G15.B).
pub fn verify_plan(plan: &Plan) -> Result<(), DbError> {
    let check_rel = |id: RelId| -> Result<(), DbError> {
        if (id.0 as usize) >= plan.nodes.len() {
            return Err(DbError::Internal(format!(
                "IR verification failed: RelId({}) out of bounds ({})",
                id.0,
                plan.nodes.len()
            )));
        }
        Ok(())
    };
    let check_expr = |id: ExprId| -> Result<(), DbError> {
        if (id.0 as usize) >= plan.exprs.len() {
            return Err(DbError::Internal(format!(
                "IR verification failed: ExprId({}) out of bounds ({})",
                id.0,
                plan.exprs.len()
            )));
        }
        Ok(())
    };
    check_rel(plan.root)?;
    for rel in plan.nodes.iter() {
        match rel {
            Rel::Scan { predicate, .. } | Rel::Virtual { predicate, .. } => {
                if let Some(p) = predicate {
                    check_expr(*p)?;
                }
            }
            Rel::Values { rows, .. } => {
                for r in rows {
                    for e in r {
                        check_expr(*e)?;
                    }
                }
            }
            Rel::Filter { input, predicate } => {
                check_rel(*input)?;
                check_expr(*predicate)?;
            }
            Rel::Project { input, exprs } => {
                check_rel(*input)?;
                for (_, e) in exprs {
                    check_expr(*e)?;
                }
            }
            Rel::Join { left, right, on, .. } => {
                check_rel(*left)?;
                check_rel(*right)?;
                if let Some(p) = on {
                    check_expr(*p)?;
                }
            }
            Rel::Aggregate { input, group_by, aggregates } => {
                check_rel(*input)?;
                for g in group_by {
                    check_expr(*g)?;
                }
                for (_, _, args, _) in aggregates {
                    for a in args {
                        check_expr(*a)?;
                    }
                }
            }
            Rel::Window { input, exprs } => {
                check_rel(*input)?;
                for (_, _, args) in exprs {
                    for a in args {
                        check_expr(*a)?;
                    }
                }
            }
            Rel::Distinct { input } | Rel::Lock { input, .. } => check_rel(*input)?,
            Rel::Set { left, right, .. }
            | Rel::Apply { left, right, .. } => {
                check_rel(*left)?;
                check_rel(*right)?;
            }
            Rel::Recursive { anchor, step, .. } => {
                check_rel(*anchor)?;
                check_rel(*step)?;
            }
            Rel::Sort { input, order_by } => {
                check_rel(*input)?;
                for k in order_by {
                    check_expr(k.expr)?;
                }
            }
            Rel::Fetch { input, offset, limit, .. } => {
                check_rel(*input)?;
                if let Some(o) = offset {
                    check_expr(*o)?;
                }
                if let Some(l) = limit {
                    check_expr(*l)?;
                }
            }
            Rel::Hierarchy { input, start_with, connect_by, .. } => {
                check_rel(*input)?;
                if let Some(s) = start_with {
                    check_expr(*s)?;
                }
                check_expr(*connect_by)?;
            }
        }
    }
    // Expression children precede their parents in the arena. That makes the
    // arena acyclic and lets properties be inferred in one bottom-up pass.
    for (index, expr) in plan.exprs.iter().enumerate() {
        let child = |id: ExprId| -> Result<(), DbError> {
            if (id.0 as usize) >= index {
                return Err(DbError::Internal(format!(
                    "IR verification failed: ExprId({}) is not below its parent ExprId({index})",
                    id.0
                )));
            }
            Ok(())
        };
        match &expr.op {
            ExprOp::Unary { expr, .. }
            | ExprOp::Cast { expr, .. }
            | ExprOp::IsNull { expr, .. } => child(*expr)?,
            ExprOp::Binary { left, right, .. } | ExprOp::Compare { left, right, .. } => {
                child(*left)?;
                child(*right)?;
            }
            ExprOp::LazyCase { branches, else_expr } => {
                for (c, t) in branches {
                    child(*c)?;
                    child(*t)?;
                }
                if let Some(e) = else_expr {
                    child(*e)?;
                }
            }
            ExprOp::Builtin { args, .. } | ExprOp::Routine { args, .. } => {
                for a in args {
                    child(*a)?;
                }
            }
            ExprOp::Outer { depth, .. } => {
                if *depth == 0 {
                    return Err(DbError::Internal(
                        "IR verification failed: outer reference with depth 0".into(),
                    ));
                }
            }
            ExprOp::Input(_)
            | ExprOp::Bind(_)
            | ExprOp::Runtime(_)
            | ExprOp::Constant(_)
            | ExprOp::Subquery(_) => {}
        }
    }
    for rel in plan.nodes.iter() {
        let output_slots: Vec<SlotId> = match rel {
            Rel::Scan { output_slots, .. } | Rel::Virtual { output_slots, .. } => {
                output_slots.clone()
            }
            Rel::Values { rows, output_slots } => {
                if rows.iter().any(|row| row.len() != output_slots.len()) {
                    return Err(DbError::Internal(
                        "IR verification failed: VALUES row width differs from its slots".into(),
                    ));
                }
                output_slots.clone()
            }
            Rel::Project { exprs, .. } => exprs.iter().map(|(slot, _)| *slot).collect(),
            _ => continue,
        };
        let mut seen = std::collections::HashSet::with_capacity(output_slots.len());
        if !output_slots.iter().all(|slot| seen.insert(*slot)) {
            return Err(DbError::Internal(
                "IR verification failed: duplicate output slot".into(),
            ));
        }
    }
    verify_acyclic(plan)
}

/// Relational inputs of one node.
fn rel_inputs(rel: &Rel) -> [Option<RelId>; 2] {
    match rel {
        Rel::Scan { .. } | Rel::Values { .. } | Rel::Virtual { .. } => [None, None],
        Rel::Filter { input, .. }
        | Rel::Project { input, .. }
        | Rel::Aggregate { input, .. }
        | Rel::Window { input, .. }
        | Rel::Distinct { input }
        | Rel::Sort { input, .. }
        | Rel::Fetch { input, .. }
        | Rel::Hierarchy { input, .. }
        | Rel::Lock { input, .. } => [Some(*input), None],
        Rel::Join { left, right, .. }
        | Rel::Set { left, right, .. }
        | Rel::Apply { left, right, .. } => [Some(*left), Some(*right)],
        Rel::Recursive { anchor, step, .. } => [Some(*anchor), Some(*step)],
    }
}

/// Node references form a DAG: recursion is expressed by `Rel::Recursive`,
/// never by an edge back to an ancestor. Ids are already bounds checked.
fn verify_acyclic(plan: &Plan) -> Result<(), DbError> {
    // 0 unvisited, 1 on the current path, 2 finished.
    let mut state = vec![0u8; plan.nodes.len()];
    let mut stack = vec![(plan.root.0 as usize, false)];
    while let Some((node, leaving)) = stack.pop() {
        if leaving {
            state[node] = 2;
            continue;
        }
        match state[node] {
            2 => continue,
            1 => {
                return Err(DbError::Internal(format!(
                    "IR verification failed: relational cycle through RelId({node})"
                )));
            }
            _ => {}
        }
        state[node] = 1;
        stack.push((node, true));
        for input in rel_inputs(&plan.nodes[node]).into_iter().flatten() {
            stack.push((input.0 as usize, false));
        }
    }
    Ok(())
}

/// One inclusive or exclusive bound of a typed index range (G16.B/C).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RangeBoundProgram {
    pub expr: ExprId,
    pub inclusive: bool,
}

/// Ordered walk of one physical secondary index, bounded on its leading column.
/// Bounds are expression slots, so one compiled spec serves every execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RangeProgram {
    pub table_id: u32,
    pub index_id: u32,
    pub eq: Option<ExprId>,
    pub lower: Option<RangeBoundProgram>,
    pub upper: Option<RangeBoundProgram>,
    /// Walk the index backwards to satisfy a descending ORDER BY.
    pub reverse: bool,
    /// Leading NULL entries can be skipped when there is no lower bound: the
    /// column is NOT NULL or a comparison on it rejects NULL.
    pub skip_nulls: bool,
}

/// Physical operator inside a reusable immutable [`Program`] (G16.A/B/C).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ProgramOp {
    PkGet {
        table_id: u32,
        key_exprs: Vec<ExprId>,
        projection: Vec<usize>,
    },
    UniqueGet {
        table_id: u32,
        index_id: u32,
        key_exprs: Vec<ExprId>,
        projection: Vec<usize>,
    },
    IndexRange {
        range: RangeProgram,
        projection: Vec<usize>,
        /// Evaluated against the full base row, before projection.
        residual: Option<ExprId>,
    },
    Scan {
        table_id: u32,
        projection: Vec<usize>,
        residual: Option<ExprId>,
    },
    GuardedChoice {
        guard: ExprId,
        fast: Box<ProgramOp>,
        fallback: Box<ProgramOp>,
    },
    FilterProject {
        input: Box<ProgramOp>,
        filter: Option<ExprId>,
        project: Vec<ExprId>,
    },
}

/// Reusable, immutable physical program shared across sessions and executions (G16.A).
/// Holds NO bind values, NO snapshot, NO mutable state, NO privileges.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub root: ProgramOp,
    pub exprs: Arc<[ExprNode]>,
    pub output: Arc<[OutputSlot]>,
    pub validity: Validity,
}
