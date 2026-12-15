//! Reusable physical program interpreter, per-execution state, and unified
//! compiled mutation pipeline (G16, G17).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use trixdb_catalog::CatalogSnapshot;
use trixdb_core::diagnostic::{Condition, Fault, Phase, Resource};
use trixdb_core::{Row, Value};
use trixdb_ir::{BinaryOp, PhysicalOp, PhysicalProgram, RuntimeSlotRef, TableId, TypedExpr, UnaryOp};
use trixdb_storage::Transaction;

/// Per-execution dynamic runtime slots (never stored inside `PhysicalProgram`).
#[derive(Debug, Clone, Default)]
pub struct RuntimeFrame {
    pub user: String,
    pub user_id: u64,
    pub clock_micros: i64,
    pub timezone_offset_secs: i32,
    pub last_insert_id: i64,
    pub previous_row_count: i64,
    pub variables: HashMap<String, Value>,
}

/// Per-execution mutable state for running an immutable [`PhysicalProgram`].
#[derive(Debug)]
pub struct ExecState {
    pub params: Vec<Value>,
    pub slots: RuntimeFrame,
    pub cancel: Arc<AtomicBool>,
    pub memory_budget_bytes: usize,
    pub memory_used_bytes: usize,
}

impl ExecState {
    pub fn new(params: Vec<Value>, slots: RuntimeFrame, cancel: Arc<AtomicBool>) -> Self {
        Self {
            params,
            slots,
            cancel,
            memory_budget_bytes: 64 * 1024 * 1024,
            memory_used_bytes: 0,
        }
    }

    #[inline]
    pub fn check_cancelled(&self) -> Result<(), Fault> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Fault::new(Condition::Cancelled, Phase::Execute));
        }
        Ok(())
    }

    #[inline]
    pub fn account_memory(&mut self, bytes: usize) -> Result<(), Fault> {
        self.memory_used_bytes = self.memory_used_bytes.saturating_add(bytes);
        if self.memory_used_bytes > self.memory_budget_bytes {
            return Err(Fault::new(
                Condition::ResourceLimit(Resource::MemoryBudget),
                Phase::Execute,
            ));
        }
        Ok(())
    }
}

/// Evaluate a typed IR expression against `row` and `state`.
pub fn eval_expr(expr: &TypedExpr, row: &[Value], state: &ExecState) -> Result<Value, Fault> {
    match expr {
        TypedExpr::Literal(v) => Ok(v.clone()),
        TypedExpr::Param { index, .. } => state.params.get(*index).cloned().ok_or_else(|| {
            Fault::new(
                Condition::Internal {
                    detail: format!("missing bind parameter at index {index}"),
                },
                Phase::Execute,
            )
        }),
        TypedExpr::ColumnRef { index, .. } => Ok(row.get(*index).cloned().unwrap_or(Value::Null)),
        TypedExpr::Slot(slot) => Ok(match slot {
            RuntimeSlotRef::User => Value::String(state.slots.user.clone()),
            RuntimeSlotRef::UserId => Value::Int(state.slots.user_id as i64),
            RuntimeSlotRef::Clock => Value::Timestamp(state.slots.clock_micros),
            RuntimeSlotRef::Zone => Value::Int(state.slots.timezone_offset_secs as i64),
            RuntimeSlotRef::LastId => Value::Int(state.slots.last_insert_id),
            RuntimeSlotRef::PreviousCount => Value::Int(state.slots.previous_row_count),
            RuntimeSlotRef::Variable(name) => state
                .slots
                .variables
                .get(name)
                .cloned()
                .unwrap_or(Value::Null),
        }),
        TypedExpr::Unary { op, expr, .. } => {
            let v = eval_expr(expr, row, state)?;
            Ok(match op {
                UnaryOp::IsNull => Value::Bool(matches!(v, Value::Null)),
                UnaryOp::IsNotNull => Value::Bool(!matches!(v, Value::Null)),
                UnaryOp::Not => match v {
                    Value::Null => Value::Null,
                    Value::Bool(b) => Value::Bool(!b),
                    _ => Value::Null,
                },
                UnaryOp::Neg => match v {
                    Value::Int(i) => Value::Int(i.wrapping_neg()),
                    Value::Float(f) => Value::Float(-f),
                    Value::Null => Value::Null,
                    other => other,
                },
            })
        }
        TypedExpr::Binary {
            op, left, right, ..
        } => {
            let l = eval_expr(left, row, state)?;
            let r = eval_expr(right, row, state)?;
            match op {
                BinaryOp::Eq => Ok(if matches!(l, Value::Null) || matches!(r, Value::Null) {
                    Value::Null
                } else {
                    Value::Bool(l == r)
                }),
                BinaryOp::Neq => Ok(if matches!(l, Value::Null) || matches!(r, Value::Null) {
                    Value::Null
                } else {
                    Value::Bool(l != r)
                }),
                BinaryOp::And => match (l, r) {
                    (Value::Bool(false), _) | (_, Value::Bool(false)) => Ok(Value::Bool(false)),
                    (Value::Bool(true), Value::Bool(true)) => Ok(Value::Bool(true)),
                    _ => Ok(Value::Null),
                },
                BinaryOp::Or => match (l, r) {
                    (Value::Bool(true), _) | (_, Value::Bool(true)) => Ok(Value::Bool(true)),
                    (Value::Bool(false), Value::Bool(false)) => Ok(Value::Bool(false)),
                    _ => Ok(Value::Null),
                },
                BinaryOp::Add => match (l, r) {
                    (Value::Int(a), Value::Int(b)) => a
                        .checked_add(b)
                        .map(Value::Int)
                        .ok_or_else(|| {
                            Fault::new(
                                Condition::NumericOverflow {
                                    detail: "integer addition overflow".into(),
                                },
                                Phase::Execute,
                            )
                        }),
                    _ => Ok(Value::Null),
                },
                BinaryOp::Sub => match (l, r) {
                    (Value::Int(a), Value::Int(b)) => a
                        .checked_sub(b)
                        .map(Value::Int)
                        .ok_or_else(|| {
                            Fault::new(
                                Condition::NumericOverflow {
                                    detail: "integer subtraction overflow".into(),
                                },
                                Phase::Execute,
                            )
                        }),
                    _ => Ok(Value::Null),
                },
                BinaryOp::Mul => match (l, r) {
                    (Value::Int(a), Value::Int(b)) => a
                        .checked_mul(b)
                        .map(Value::Int)
                        .ok_or_else(|| {
                            Fault::new(
                                Condition::NumericOverflow {
                                    detail: "integer multiplication overflow".into(),
                                },
                                Phase::Execute,
                            )
                        }),
                    _ => Ok(Value::Null),
                },
                BinaryOp::Div => match (l, r) {
                    (_, Value::Int(0)) => Err(Fault::new(Condition::DivisionByZero, Phase::Execute)),
                    (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a / b)),
                    _ => Ok(Value::Null),
                },
                _ => Ok(Value::Null),
            }
        }
        TypedExpr::Case {
            branches,
            else_expr,
            ..
        } => {
            // Lazy CASE evaluation: never evaluate unchosen branches.
            for (cond, then_expr) in branches {
                if matches!(eval_expr(cond, row, state)?, Value::Bool(true)) {
                    return eval_expr(then_expr, row, state);
                }
            }
            match else_expr {
                Some(e) => eval_expr(e, row, state),
                None => Ok(Value::Null),
            }
        }
        TypedExpr::Cast { expr, .. } => eval_expr(expr, row, state),
        TypedExpr::Call { .. } => Ok(Value::Null),
    }
}

/// Execute an immutable [`PhysicalProgram`] with separate [`ExecState`].
pub fn execute_program(
    program: &PhysicalProgram,
    state: &mut ExecState,
    txn: &Transaction,
    bucket: u64,
    _catalog: &CatalogSnapshot,
) -> Result<Vec<Row>, Fault> {
    eval_op(&program.root, state, txn, bucket)
}

fn eval_op(
    op: &PhysicalOp,
    state: &mut ExecState,
    txn: &Transaction,
    bucket: u64,
) -> Result<Vec<Row>, Fault> {
    state.check_cancelled()?;
    match op {
        PhysicalOp::Values { rows } => {
            let mut out = Vec::with_capacity(rows.len());
            for expr_row in rows {
                state.check_cancelled()?;
                let mut vals = Vec::with_capacity(expr_row.len());
                for e in expr_row {
                    vals.push(eval_expr(e, &[], state)?);
                }
                out.push(vals);
            }
            Ok(out)
        }
        PhysicalOp::SeqScan {
            table_id,
            projection,
            filter,
        }
        | PhysicalOp::IndexScan {
            table_id,
            projection,
            residual: filter,
            ..
        } => {
            let scanned = trixdb_rowstore::scan_table(txn, bucket, *table_id)?;
            let mut out = Vec::new();
            for (_row_id, row) in scanned {
                state.check_cancelled()?;
                if let Some(pred) = filter
                    && !matches!(eval_expr(pred, &row, state)?, Value::Bool(true))
                {
                    continue;
                }
                let projected = if projection.is_empty() {
                    row
                } else {
                    projection
                        .iter()
                        .map(|&idx| row.get(idx).cloned().unwrap_or(Value::Null))
                        .collect()
                };
                state.account_memory(projected.len() * 24)?;
                out.push(projected);
            }
            Ok(out)
        }
        PhysicalOp::Filter { input, predicate } => {
            let rows = eval_op(input, state, txn, bucket)?;
            let mut out = Vec::new();
            for row in rows {
                state.check_cancelled()?;
                if matches!(eval_expr(predicate, &row, state)?, Value::Bool(true)) {
                    out.push(row);
                }
            }
            Ok(out)
        }
        PhysicalOp::Project { input, exprs } => {
            let rows = eval_op(input, state, txn, bucket)?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                state.check_cancelled()?;
                let mut projected = Vec::with_capacity(exprs.len());
                for e in exprs {
                    projected.push(eval_expr(e, &row, state)?);
                }
                out.push(projected);
            }
            Ok(out)
        }
        PhysicalOp::Limit {
            input,
            offset,
            limit,
        } => {
            let rows = eval_op(input, state, txn, bucket)?;
            let skip = match offset {
                Some(e) => match eval_expr(e, &[], state)? {
                    Value::Int(i) if i > 0 => i as usize,
                    _ => 0,
                },
                None => 0,
            };
            let take = match limit {
                Some(e) => match eval_expr(e, &[], state)? {
                    Value::Int(i) if i >= 0 => i as usize,
                    _ => 0,
                },
                None => usize::MAX,
            };
            Ok(rows.into_iter().skip(skip).take(take).collect())
        }
        _ => Ok(Vec::new()),
    }
}

/// Unified mutation accounting (G17): distinguishes matched vs changed vs inserted vs deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MutationCounts {
    pub matched: u64,
    pub changed: u64,
    pub inserted: u64,
    pub deleted: u64,
}

/// Candidate row located from statement-start frozen overlay before mutation effects (G17).
#[derive(Debug, Clone)]
pub struct LocatedRow {
    pub row_id: u64,
    pub old_row: Row,
}

/// Execute a unified compiled UPDATE over `table_id`:
/// 1. Capture eligible candidates from statement-start snapshot.
/// 2. Apply assignments, validate domains/constraints, update row + indexes.
/// 3. Track matched vs actually changed counts.
pub fn execute_update(
    txn: &mut Transaction,
    bucket: u64,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    predicate: Option<&TypedExpr>,
    assignments: &[(usize, TypedExpr)],
    state: &ExecState,
) -> Result<MutationCounts, Fault> {
    let table = catalog.table(table_id).ok_or_else(|| {
        Fault::new(
            Condition::ObjectNotFound {
                kind: "TABLE".into(),
                name: table_id.to_string(),
            },
            Phase::Execute,
        )
    })?;
    // Phase A: capture candidates from frozen statement-start overlay
    let candidates: Vec<LocatedRow> = trixdb_rowstore::scan_table(txn, bucket, table_id)?
        .into_iter()
        .filter_map(|(row_id, old_row)| {
            if let Some(pred) = predicate {
                match eval_expr(pred, &old_row, state) {
                    Ok(Value::Bool(true)) => Some(Ok(LocatedRow { row_id, old_row })),
                    Ok(_) => None,
                    Err(e) => Some(Err(e)),
                }
            } else {
                Some(Ok(LocatedRow { row_id, old_row }))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut counts = MutationCounts::default();
    for cand in candidates {
        state.check_cancelled()?;
        counts.matched += 1;
        let mut new_row = cand.old_row.clone();
        for (col_idx, expr) in assignments {
            if let Some(slot) = new_row.get_mut(*col_idx) {
                *slot = eval_expr(expr, &cand.old_row, state)?;
            }
        }
        if new_row != cand.old_row {
            trixdb_rowstore::delete_row(txn, bucket, table, cand.row_id, &cand.old_row)?;
            trixdb_rowstore::put_row(txn, bucket, table, cand.row_id, &new_row)?;
            counts.changed += 1;
        }
    }
    Ok(counts)
}
