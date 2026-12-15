//! Algebraic optimization, property inference, statistics-driven costing, and
//! lowering from verified `trixdb-ir::Plan` to immutable `trixdb-ir::Program`
//! (T11, G15, G16).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-ir`, and
//! `trixdb-catalog`. Zero `sqlparser`, zero `trixdb-storage`, zero `trixdb-executor`.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, TableDef, TableStats};
use trixdb_core::DbError;
use trixdb_ir::controls::PlanControls;
use trixdb_ir::{
    ExprId, ExprNode, ExprOp, ExprProps, Plan, Program, ProgramOp, Rel, RelId, Validity,
    verify_plan,
};

/// Infer expression properties (`volatile`, `may_fail`, `has_subquery`,
/// `has_runtime_slot`, `rejects_null`) bottom-up for safe rewriting (G15.C).
pub fn infer_expr_props(exprs: &mut [ExprNode]) {
    for i in 0..exprs.len() {
        let props = match &exprs[i].op {
            ExprOp::Constant(_) | ExprOp::Input(_) | ExprOp::Outer { .. } | ExprOp::Bind(_) => {
                ExprProps::default()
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
    let root_op = lower_rel(plan, plan.root, catalog, controls)?;
    Ok(Program {
        root: root_op,
        exprs: Arc::from(plan.exprs.clone()),
        output: Arc::clone(&plan.schema),
        validity,
    })
}

fn lower_rel(
    plan: &Plan,
    rel_id: RelId,
    catalog: &CatalogState,
    controls: &PlanControls,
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
                && let Some(key_exprs) = extract_pk_eq_exprs(plan, *pred_id, table)
            {
                return Ok(ProgramOp::PkGet {
                    table_id: *table_id,
                    key_exprs,
                    projection,
                });
            }
            Ok(ProgramOp::Scan {
                table_id: *table_id,
                projection,
                residual: *predicate,
            })
        }
        Rel::Filter { input, predicate } => {
            let child = lower_rel(plan, *input, catalog, controls)?;
            Ok(ProgramOp::FilterProject {
                input: Box::new(child),
                filter: Some(*predicate),
                project: Vec::new(),
            })
        }
        Rel::Project { input, exprs } => {
            let child = lower_rel(plan, *input, catalog, controls)?;
            Ok(ProgramOp::FilterProject {
                input: Box::new(child),
                filter: None,
                project: exprs.iter().map(|(_, e)| *e).collect(),
            })
        }
        Rel::Join {
            kind,
            left,
            right,
            ..
        } => {
            let l = lower_rel(plan, *left, catalog, controls)?;
            let r = lower_rel(plan, *right, catalog, controls)?;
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
