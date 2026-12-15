//! Algebraic optimization, property inference, statistics-driven costing, and
//! lowering from verified `trixdb-ir::Plan` to immutable `trixdb-ir::Program`
//! (T11, G15, G16).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-ir`, and
//! `trixdb-catalog`. Zero `sqlparser`, zero `trixdb-storage`, zero `trixdb-executor`.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, TableDef, TableStats};
use trixdb_core::{DataType, DbError};
use trixdb_ir::controls::PlanControls;
use trixdb_ir::{
    ExprId, ExprNode, ExprOp, ExprProps, Plan, Program, ProgramOp, RangeBoundProgram, Rel, RelId,
    Validity, verify_plan,
};

/// Infer expression properties (`volatile`, `may_fail`, `has_subquery`,
/// `has_runtime_slot`, `rejects_null`) bottom-up for safe rewriting (G15.C).
pub fn infer_expr_props(exprs: &mut [ExprNode]) {
    for i in 0..exprs.len() {
        let props = match &exprs[i].op {
            ExprOp::Constant(_) | ExprOp::Input(_) | ExprOp::Outer { .. } | ExprOp::Bind(_) => {
                ExprProps::default()
            }
            ExprOp::IsNull { expr, .. } => {
                let c = exprs.get(expr.0 as usize).map(|e| e.props).unwrap_or_default();
                ExprProps {
                    may_fail: c.may_fail,
                    volatile: c.volatile,
                    has_subquery: c.has_subquery,
                    has_runtime_slot: c.has_runtime_slot,
                    rejects_null: true,
                }
            }
            ExprOp::Runtime(_) => ExprProps {
                has_runtime_slot: true,
                ..ExprProps::default()
            },
            ExprOp::Subquery(_) => ExprProps {
                has_subquery: true,
                may_fail: true,
                ..ExprProps::default()
            },
            ExprOp::Routine { .. } => ExprProps {
                volatile: true,
                may_fail: true,
                ..ExprProps::default()
            },
            ExprOp::Unary { expr, .. } | ExprOp::Cast { expr, .. } => {
                let c = exprs.get(expr.0 as usize).map(|e| e.props).unwrap_or_default();
                ExprProps {
                    may_fail: c.may_fail || matches!(exprs[i].op, ExprOp::Cast { .. }),
                    ..c
                }
            }
            ExprOp::Binary { left, right, .. } | ExprOp::Compare { left, right, .. } => {
                let l = exprs.get(left.0 as usize).map(|e| e.props).unwrap_or_default();
                let r = exprs.get(right.0 as usize).map(|e| e.props).unwrap_or_default();
                ExprProps {
                    volatile: l.volatile || r.volatile,
                    may_fail: l.may_fail || r.may_fail,
                    has_subquery: l.has_subquery || r.has_subquery,
                    has_runtime_slot: l.has_runtime_slot || r.has_runtime_slot,
                    rejects_null: matches!(exprs[i].op, ExprOp::Compare { .. }),
                }
            }
            ExprOp::LazyCase { branches, else_expr } => {
                let mut acc = ExprProps::default();
                for (c, t) in branches {
                    for id in [c, t] {
                        let p = exprs.get(id.0 as usize).map(|e| e.props).unwrap_or_default();
                        acc.volatile |= p.volatile;
                        acc.may_fail |= p.may_fail;
                        acc.has_subquery |= p.has_subquery;
                        acc.has_runtime_slot |= p.has_runtime_slot;
                    }
                }
                if let Some(e) = else_expr {
                    let p = exprs.get(e.0 as usize).map(|e| e.props).unwrap_or_default();
                    acc.volatile |= p.volatile;
                    acc.may_fail |= p.may_fail;
                    acc.has_subquery |= p.has_subquery;
                    acc.has_runtime_slot |= p.has_runtime_slot;
                }
                acc
            }
            ExprOp::Builtin { args, .. } => {
                let mut acc = ExprProps::default();
                for a in args {
                    let p = exprs.get(a.0 as usize).map(|e| e.props).unwrap_or_default();
                    acc.volatile |= p.volatile;
                    acc.may_fail |= p.may_fail;
                    acc.has_subquery |= p.has_subquery;
                    acc.has_runtime_slot |= p.has_runtime_slot;
                }
                acc
            }
        };
        exprs[i].props = props;
    }
}

/// Apply safe algebraic rewrites on a verified [`Plan`] (G15.C):
/// pushes non-volatile, subquery-free filter predicates directly into `Rel::Scan`.
pub fn optimize_plan(mut plan: Plan) -> Result<Plan, DbError> {
    verify_plan(&plan)?;
    infer_expr_props(&mut plan.exprs);
    let mut nodes = plan.nodes.into_vec();
    let root = plan.root;
    if let Some(Rel::Filter { input, predicate }) = nodes.get(root.0 as usize).cloned() {
        let p = plan.exprs[predicate.0 as usize].props;
        if !p.volatile && !p.has_subquery
            && let Some(Rel::Scan {
                table_id,
                output_slots,
                predicate: None,
            }) = nodes.get(input.0 as usize).cloned()
        {
            nodes[root.0 as usize] = Rel::Scan {
                table_id,
                output_slots,
                predicate: Some(predicate),
            };
        }
    }
    plan.nodes = nodes.into_boxed_slice();
    Ok(plan)
}

/// Estimate table row count using `trixdb-catalog::StatisticsStore` (T11).
pub fn estimate_table_rows(catalog: &CatalogState, table: &TableDef) -> u64 {
    catalog
        .statistics()
        .get(table.id)
        .map(|s: Arc<TableStats>| s.rows.max(1))
        .unwrap_or(1_000)
}

/// Lower a verified [`Plan`] into a reusable, immutable [`Program`] (G16.A/B/C).
///
/// Honors `controls.generic_only`: when set, forces generic `ProgramOp::Scan`
/// instead of `PkGet` / `UniqueGet` / `IndexRange` so equivalence between
/// specialized and generic execution is directly testable.
pub fn lower_plan(
    plan: &Plan,
    catalog: &CatalogState,
    validity: Validity,
    controls: &PlanControls,
) -> Result<Program, DbError> {
    verify_plan(plan)?;
    let mut exprs: Vec<ExprNode> = plan.exprs.to_vec();
    let root_op = lower_rel(plan, plan.root, catalog, controls, &mut exprs)?;
    Ok(Program {
        root: root_op,
        exprs: Arc::from(exprs),
        output: Arc::clone(&plan.schema),
        validity,
    })
}

fn lower_rel(
    plan: &Plan,
    rel_id: RelId,
    catalog: &CatalogState,
    controls: &PlanControls,
    exprs: &mut Vec<ExprNode>,
) -> Result<ProgramOp, DbError> {
    let rel = plan.nodes.get(rel_id.0 as usize).ok_or_else(|| {
        DbError::Internal(format!("planner: RelId({}) out of bounds", rel_id.0))
    })?;
    match rel {
        Rel::Scan {
            table_id,
            output_slots,
            predicate,
        } => {
            let projection: Vec<usize> = output_slots.iter().map(|s| s.0 as usize).collect();
            if !controls.generic_only
                && !controls.force_base_scan
                && let Some(pred_id) = predicate
                && let Some(table) = catalog.table_by_id(*table_id)
            {
                let generic_scan = ProgramOp::Scan {
                    table_id: *table_id,
                    projection: projection.clone(),
                    residual: *predicate,
                };
                if let Some(key_exprs) = extract_pk_eq_exprs(plan, *pred_id, table) {
                    let fast = ProgramOp::PkGet {
                        table_id: *table_id,
                        key_exprs: key_exprs.clone(),
                        projection: projection.clone(),
                    };
                    return guard_key_access(plan, exprs, &key_exprs, fast, generic_scan);
                }
                if table.partition.is_none()
                    && let Some((index_id, key_exprs)) =
                        extract_unique_index_eq_exprs(plan, *pred_id, table)
                {
                    let fast = ProgramOp::UniqueGet {
                        table_id: *table_id,
                        index_id,
                        key_exprs: key_exprs.clone(),
                        projection: projection.clone(),
                    };
                    return guard_key_access(plan, exprs, &key_exprs, fast, generic_scan);
                }
                if table.partition.is_none()
                    && let Some((index_id, eq, lower, upper)) =
                        extract_index_range(plan, *pred_id, table)
                {
                    return Ok(ProgramOp::IndexRange {
                        table_id: *table_id,
                        index_id,
                        covering: false,
                        projection,
                        residual: Some(*pred_id),
                        eq,
                        lower,
                        upper,
                    });
                }
            }
            Ok(ProgramOp::Scan {
                table_id: *table_id,
                projection,
                residual: *predicate,
            })
        }
        Rel::Filter { input, predicate } => {
            let child = lower_rel(plan, *input, catalog, controls, exprs)?;
            Ok(ProgramOp::FilterProject {
                input: Box::new(child),
                filter: Some(*predicate),
                project: Vec::new(),
            })
        }
        Rel::Project { input, exprs: projected } => {
            let child = lower_rel(plan, *input, catalog, controls, exprs)?;
            Ok(ProgramOp::FilterProject {
                input: Box::new(child),
                filter: None,
                project: projected.iter().map(|(_, e)| *e).collect(),
            })
        }
        Rel::Join {
            kind,
            left,
            right,
            ..
        } => {
            let l = lower_rel(plan, *left, catalog, controls, exprs)?;
            let r = lower_rel(plan, *right, catalog, controls, exprs)?;
            Ok(ProgramOp::HashJoin {
                kind: *kind,
                build: Box::new(l),
                probe: Box::new(r),
                build_keys: Vec::new(),
                probe_keys: Vec::new(),
            })
        }
        other => Err(DbError::Unsupported(format!(
            "IR lowering for operator {other:?} is routed through legacy physical builder"
        ))),
    }
}

fn push_program_expr(
    exprs: &mut Vec<ExprNode>,
    op: ExprOp,
    data_type: DataType,
    nullable: bool,
    props: ExprProps,
) -> ExprId {
    let id = ExprId(exprs.len() as u32);
    exprs.push(ExprNode {
        op,
        data_type,
        nullable,
        props,
    });
    id
}

/// Wrap a specialized key lookup in a runtime guard that verifies every key
/// expression is non-NULL. A NULL key comparison matches no row, so the
/// generic scan fallback preserves SQL semantics and defers error timing.
fn guard_key_access(
    plan: &Plan,
    exprs: &mut Vec<ExprNode>,
    key_exprs: &[ExprId],
    fast: ProgramOp,
    fallback: ProgramOp,
) -> Result<ProgramOp, DbError> {
    let mut guard: Option<ExprId> = None;
    for &key_expr in key_exprs {
        let node = plan.exprs.get(key_expr.0 as usize).ok_or_else(|| {
            DbError::Internal(format!("planner: key ExprId({}) out of bounds", key_expr.0))
        })?;
        if matches!(&node.op, ExprOp::Constant(value) if !value.is_null()) {
            continue;
        }
        let is_not_null = push_program_expr(
            exprs,
            ExprOp::IsNull {
                expr: key_expr,
                negated: true,
            },
            DataType::Bool,
            false,
            ExprProps {
                rejects_null: true,
                ..ExprProps::default()
            },
        );
        guard = Some(match guard {
            None => is_not_null,
            Some(previous) => push_program_expr(
                exprs,
                ExprOp::Binary {
                    op: trixdb_ir::BinaryOp::And,
                    left: previous,
                    right: is_not_null,
                },
                DataType::Bool,
                false,
                ExprProps {
                    rejects_null: true,
                    ..ExprProps::default()
                },
            ),
        });
    }
    Ok(match guard {
        None => fast,
        Some(guard) => ProgramOp::GuardedChoice {
            guard,
            fast: Box::new(fast),
            fallback: Box::new(fallback),
        },
    })
}

/// Every primary-key column must appear once in an equality conjunction.
/// Key expressions are returned in primary-key order.
fn extract_pk_eq_exprs(plan: &Plan, pred_id: ExprId, table: &TableDef) -> Option<Vec<ExprId>> {
    if table.primary_key.is_empty() {
        return None;
    }
    let mut slots = vec![None; table.primary_key.len()];
    if !collect_pk_eq(plan, pred_id, table, &mut slots) {
        return None;
    }
    slots.into_iter().collect()
}

fn collect_pk_eq(
    plan: &Plan,
    pred_id: ExprId,
    table: &TableDef,
    slots: &mut [Option<ExprId>],
) -> bool {
    let Some(node) = plan.exprs.get(pred_id.0 as usize) else {
        return false;
    };
    match &node.op {
        ExprOp::Binary {
            op: trixdb_ir::BinaryOp::And,
            left,
            right,
        } => {
            collect_pk_eq(plan, *left, table, slots) && collect_pk_eq(plan, *right, table, slots)
        }
        ExprOp::Compare {
            op: trixdb_ir::CompareOp::Eq,
            left,
            right,
            ..
        }
        | ExprOp::Binary {
            op: trixdb_ir::BinaryOp::Eq,
            left,
            right,
        } => {
            let Some(left_op) = plan.exprs.get(left.0 as usize).map(|expr| &expr.op) else {
                return false;
            };
            let Some(right_op) = plan.exprs.get(right.0 as usize).map(|expr| &expr.op) else {
                return false;
            };
            let (column, probe) = match (left_op, right_op) {
                (ExprOp::Input(slot), _) => (slot.0, *right),
                (_, ExprOp::Input(slot)) => (slot.0, *left),
                _ => return false,
            };
            let Some(position) = table
                .primary_key
                .iter()
                .position(|index| *index as u32 == column)
            else {
                return false;
            };
            if slots[position].is_some() {
                return false;
            }
            slots[position] = Some(probe);
            true
        }
        _ => false,
    }
}

/// Every column of one physical unique secondary index must appear once in an
/// equality conjunction, and the predicate may contain no other conjuncts.
fn extract_unique_index_eq_exprs(
    plan: &Plan,
    pred_id: ExprId,
    table: &TableDef,
) -> Option<(u32, Vec<ExprId>)> {
    for index in table.physical_indexes().filter(|index| index.unique) {
        if index.columns.is_empty() {
            continue;
        }
        let mut slots: Vec<Option<ExprId>> = vec![None; index.columns.len()];
        if !collect_index_eq(plan, pred_id, index, &mut slots) {
            continue;
        }
        let mut key_exprs = Vec::with_capacity(slots.len());
        let mut complete = true;
        for slot in slots {
            match slot {
                Some(expr) => key_exprs.push(expr),
                None => {
                    complete = false;
                    break;
                }
            }
        }
        if complete {
            return Some((index.id, key_exprs));
        }
    }
    None
}

fn collect_index_eq(
    plan: &Plan,
    pred_id: ExprId,
    index: &trixdb_catalog::IndexDef,
    slots: &mut [Option<ExprId>],
) -> bool {
    let Some(node) = plan.exprs.get(pred_id.0 as usize) else {
        return false;
    };
    match &node.op {
        ExprOp::Binary {
            op: trixdb_ir::BinaryOp::And,
            left,
            right,
        } => collect_index_eq(plan, *left, index, slots) && collect_index_eq(plan, *right, index, slots),
        ExprOp::Compare {
            op: trixdb_ir::CompareOp::Eq,
            left,
            right,
            ..
        }
        | ExprOp::Binary {
            op: trixdb_ir::BinaryOp::Eq,
            left,
            right,
        } => {
            let Some(left_op) = plan.exprs.get(left.0 as usize).map(|expr| &expr.op) else {
                return false;
            };
            let Some(right_op) = plan.exprs.get(right.0 as usize).map(|expr| &expr.op) else {
                return false;
            };
            let (column, probe) = match (left_op, right_op) {
                (ExprOp::Input(slot), _) => (slot.0 as usize, *right),
                (_, ExprOp::Input(slot)) => (slot.0 as usize, *left),
                _ => return false,
            };
            let Some(position) = index
                .columns
                .iter()
                .position(|index_column| index_column.column_idx == column)
            else {
                return false;
            };
            if slots[position].is_some() {
                return false;
            }
            slots[position] = Some(probe);
            true
        }
        _ => false,
    }
}

/// Extract an equality or range probe on the leading column of a physical
/// secondary index. The original predicate stays as the residual, so the
/// extracted bound only narrows the scan and can never admit a false row.
fn extract_index_range(
    plan: &Plan,
    pred_id: ExprId,
    table: &TableDef,
) -> Option<(
    u32,
    Option<ExprId>,
    Option<RangeBoundProgram>,
    Option<RangeBoundProgram>,
)> {
    for index in table.physical_indexes() {
        let first = index.columns.first()?;
        let first_desc = first.desc;
        let mut eq = None;
        let mut lower = None;
        let mut upper = None;
        collect_range_conjuncts(
            plan,
            pred_id,
            first.column_idx,
            &mut eq,
            &mut lower,
            &mut upper,
        );
        if first_desc && eq.is_none() {
            continue;
        }
        if eq.is_none() && lower.is_none() && upper.is_none() {
            continue;
        }
        return Some((index.id, eq, lower, upper));
    }
    None
}

fn collect_range_conjuncts(
    plan: &Plan,
    pred_id: ExprId,
    column: usize,
    eq: &mut Option<ExprId>,
    lower: &mut Option<RangeBoundProgram>,
    upper: &mut Option<RangeBoundProgram>,
) {
    let Some(node) = plan.exprs.get(pred_id.0 as usize) else {
        return;
    };
    match &node.op {
        ExprOp::Binary {
            op: trixdb_ir::BinaryOp::And,
            left,
            right,
        } => {
            collect_range_conjuncts(plan, *left, column, eq, lower, upper);
            collect_range_conjuncts(plan, *right, column, eq, lower, upper);
        }
        ExprOp::Compare {
            op, left, right, ..
        } => record_range_comparison(plan, column, *op, *left, *right, eq, lower, upper),
        ExprOp::Binary { op, left, right } => {
            if let Some(compare) = op.comparison() {
                record_range_comparison(plan, column, compare, *left, *right, eq, lower, upper);
            }
        }
        _ => {}
    }
}

fn record_range_comparison(
    plan: &Plan,
    column: usize,
    op: trixdb_ir::CompareOp,
    left: ExprId,
    right: ExprId,
    eq: &mut Option<ExprId>,
    lower: &mut Option<RangeBoundProgram>,
    upper: &mut Option<RangeBoundProgram>,
) {
    let Some(left_op) = plan.exprs.get(left.0 as usize).map(|expr| &expr.op) else {
        return;
    };
    let Some(right_op) = plan.exprs.get(right.0 as usize).map(|expr| &expr.op) else {
        return;
    };
    let (probe, op) = match (left_op, right_op) {
        (ExprOp::Input(slot), _)
            if slot.0 as usize == column && constant_like_expr(plan, right) =>
        {
            (right, op)
        }
        (_, ExprOp::Input(slot))
            if slot.0 as usize == column && constant_like_expr(plan, left) =>
        {
            (left, op.flip())
        }
        _ => return,
    };
    match op {
        trixdb_ir::CompareOp::Eq => {
            if eq.is_none() {
                *eq = Some(probe);
            }
        }
        trixdb_ir::CompareOp::Gt | trixdb_ir::CompareOp::GtEq => {
            if eq.is_none() && lower.is_none() {
                *lower = Some(RangeBoundProgram {
                    expr: probe,
                    inclusive: op == trixdb_ir::CompareOp::GtEq,
                });
            }
        }
        trixdb_ir::CompareOp::Lt | trixdb_ir::CompareOp::LtEq => {
            if eq.is_none() && upper.is_none() {
                *upper = Some(RangeBoundProgram {
                    expr: probe,
                    inclusive: op == trixdb_ir::CompareOp::LtEq,
                });
            }
        }
        trixdb_ir::CompareOp::NotEq => {}
    }
}

fn constant_like_expr(plan: &Plan, id: ExprId) -> bool {
    let Some(node) = plan.exprs.get(id.0 as usize) else {
        return false;
    };
    match &node.op {
        ExprOp::Input(_)
        | ExprOp::Outer { .. }
        | ExprOp::Subquery(_)
        | ExprOp::Routine { .. } => false,
        ExprOp::Unary { expr, .. } | ExprOp::Cast { expr, .. } | ExprOp::IsNull { expr, .. } => {
            constant_like_expr(plan, *expr)
        }
        ExprOp::Binary { left, right, .. } | ExprOp::Compare { left, right, .. } => {
            constant_like_expr(plan, *left) && constant_like_expr(plan, *right)
        }
        ExprOp::LazyCase { branches, else_expr } => {
            branches
                .iter()
                .all(|(cond, value)| constant_like_expr(plan, *cond) && constant_like_expr(plan, *value))
                && else_expr.is_none_or(|expr| constant_like_expr(plan, expr))
        }
        ExprOp::Builtin { args, .. } => args.iter().all(|arg| constant_like_expr(plan, *arg)),
        ExprOp::Constant(_) | ExprOp::Bind(_) | ExprOp::Runtime(_) => true,
    }
}
