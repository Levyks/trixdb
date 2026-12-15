//! Immutable [`trixdb_ir::Program`] interpreter, per-execution [`Execution`]
//! runtime frame, parser-free IR expression evaluator, and the production
//! row publish, payload rewrite, and delete entry points (T12, G16, G17).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core`, `trixdb-ir`,
//! `trixdb-rowstore`, `trixdb-catalog`, and `trixdb-storage`. Zero `sqlparser`,
//! zero `trixdb-planner`, zero dialect/session imports.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, Row, Value};
use trixdb_ir::{
    BinaryOp, CompareOp, EvalCtx, ExprId, ExprNode, ExprOp, Program, ProgramOp,
    RuntimeSlotFrame, SubqueryRunner, UnaryOp,
};
use trixdb_storage::Transaction;

pub mod volcano;

/// Per-execution mutable state for running a shared immutable [`Program`] (G16.A).
/// Independent across sessions, overlapping cursors, and nested correlated calls.
pub struct Execution<'a> {
    pub program: Arc<Program>,
    pub params: &'a [Value],
    pub slots: &'a RuntimeSlotFrame,
    pub subquery_runner: Option<&'a dyn SubqueryRunner>,
    pub cancel: Cancel,
    pub memory_budget_bytes: u64,
    pub memory_used_bytes: u64,
}

impl<'a> Execution<'a> {
    pub fn new(
        program: Arc<Program>,
        params: &'a [Value],
        slots: &'a RuntimeSlotFrame,
        cancel: Cancel,
        memory_budget_bytes: u64,
    ) -> Self {
        Self {
            program,
            params,
            slots,
            subquery_runner: None,
            cancel,
            memory_budget_bytes,
            memory_used_bytes: 0,
        }
    }

    pub fn eval_ctx(&self) -> EvalCtx<'_> {
        EvalCtx {
            aggregate_values: None,
            binds: Some(self.params),
            slots: Some(self.slots),
            subquery_runner: self.subquery_runner,
        }
    }

    #[inline]
    pub fn check_cancelled(&self) -> Result<(), DbError> {
        self.cancel.check()
    }

    #[inline]
    pub fn account_memory(&mut self, bytes: u64) -> Result<(), DbError> {
        self.memory_used_bytes = self.memory_used_bytes.saturating_add(bytes);
        if self.memory_used_bytes > self.memory_budget_bytes {
            return Err(DbError::ResourceExceeded(format!(
                "operator memory budget {} bytes exceeded",
                self.memory_budget_bytes
            )));
        }
        Ok(())
    }
}

/// Evaluate a parser-free [`trixdb_ir::ExprNode`] arena node using D10 [`EvalCtx`].
pub fn eval_ir_expr(
    exprs: &[ExprNode],
    id: ExprId,
    row: &Row,
    ctx: &EvalCtx<'_>,
) -> Result<Value, DbError> {
    let node = exprs.get(id.0 as usize).ok_or_else(|| {
        DbError::Internal(format!("IR ExprId({}) out of bounds", id.0))
    })?;
    match &node.op {
        ExprOp::Constant(v) => Ok(v.clone()),
        ExprOp::Input(slot) => row
            .values
            .get(slot.0 as usize)
            .cloned()
            .ok_or_else(|| DbError::Internal(format!("input slot {} out of bounds", slot.0))),
        ExprOp::Outer { slot, .. } => row
            .values
            .get(slot.0 as usize)
            .cloned()
            .ok_or_else(|| DbError::Internal(format!("outer slot {} out of bounds", slot.0))),
        ExprOp::Bind(idx) => ctx.bind(*idx).cloned(),
        ExprOp::Runtime(slot) => ctx.slot(slot),
        ExprOp::Subquery(sub) => ctx.eval_subquery(sub.0 as usize, row),
        ExprOp::Unary { op, expr } => {
            let v = eval_ir_expr(exprs, *expr, row, ctx)?;
            match (op, v) {
                (_, Value::Null) => Ok(Value::Null),
                (UnaryOp::Plus, other) => Ok(other),
                (UnaryOp::Minus, Value::Int64(i)) => i
                    .checked_neg()
                    .map(Value::Int64)
                    .ok_or_else(|| DbError::Internal("integer negation overflow".into())),
                (UnaryOp::Minus, Value::Float64(f)) => Ok(Value::Float64(-f)),
                (UnaryOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                (op, other) => Err(DbError::TypeMismatch(format!(
                    "unary {op:?} unsupported on {other:?}"
                ))),
            }
        }
        ExprOp::IsNull { expr, negated } => {
            let value = eval_ir_expr(exprs, *expr, row, ctx)?;
            let is_null = value.is_null();
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        ExprOp::Compare {
            op, left, right, ..
        } => {
            let l = eval_ir_expr(exprs, *left, row, ctx)?;
            let r = eval_ir_expr(exprs, *right, row, ctx)?;
            if l.is_null() || r.is_null() {
                return Ok(Value::Null);
            }
            let ord = trixdb_core::numeric::compare_values(&l, &r).ok_or_else(|| {
                DbError::TypeMismatch(format!("incomparable values {l:?} and {r:?}"))
            })?;
            Ok(Value::Bool(op.holds(ord)))
        }
        ExprOp::Binary { op, left, right } => {
            let l = eval_ir_expr(exprs, *left, row, ctx)?;
            if *op == BinaryOp::And && matches!(l, Value::Bool(false)) {
                return Ok(Value::Bool(false));
            }
            if *op == BinaryOp::Or && matches!(l, Value::Bool(true)) {
                return Ok(Value::Bool(true));
            }
            let r = eval_ir_expr(exprs, *right, row, ctx)?;
            if let Some(cmp) = op.comparison() {
                if l.is_null() || r.is_null() {
                    return Ok(Value::Null);
                }
                let ord = trixdb_core::numeric::compare_values(&l, &r).ok_or_else(|| {
                    DbError::TypeMismatch(format!("incomparable values {l:?} and {r:?}"))
                })?;
                return Ok(Value::Bool(cmp.holds(ord)));
            }
            match op {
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
                BinaryOp::Plus => match (l, r) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (Value::Int64(a), Value::Int64(b)) => a
                        .checked_add(b)
                        .map(Value::Int64)
                        .ok_or_else(|| DbError::Internal("integer overflow in addition".into())),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot add {a:?} and {b:?}"))),
                },
                BinaryOp::Minus => match (l, r) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (Value::Int64(a), Value::Int64(b)) => a
                        .checked_sub(b)
                        .map(Value::Int64)
                        .ok_or_else(|| DbError::Internal("integer overflow in subtraction".into())),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot sub {a:?} and {b:?}"))),
                },
                BinaryOp::Multiply => match (l, r) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (Value::Int64(a), Value::Int64(b)) => a
                        .checked_mul(b)
                        .map(Value::Int64)
                        .ok_or_else(|| {
                            DbError::Internal("integer overflow in multiplication".into())
                        }),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot mul {a:?} and {b:?}"))),
                },
                BinaryOp::Divide => match (l, r) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (_, Value::Int64(0)) => Err(DbError::Rule(trixdb_core::Rule::DivisionByZero)),
                    (Value::Int64(a), Value::Int64(b)) => Ok(Value::Int64(a / b)),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot div {a:?} and {b:?}"))),
                },
                BinaryOp::Modulo => match (l, r) {
                    (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                    (_, Value::Int64(0)) => Err(DbError::Rule(trixdb_core::Rule::DivisionByZero)),
                    (Value::Int64(a), Value::Int64(b)) => Ok(Value::Int64(a % b)),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot mod {a:?} and {b:?}"))),
                },
                BinaryOp::StringConcat => match (l, r) {
                    (Value::Varchar(a), Value::Varchar(b)) => Ok(Value::Varchar(format!("{a}{b}"))),
                    (Value::Varchar(a), Value::Null) | (Value::Null, Value::Varchar(a)) => {
                        Ok(Value::Varchar(a))
                    }
                    (Value::Null, Value::Null) => Ok(Value::Null),
                    (a, b) => Err(DbError::TypeMismatch(format!("cannot concat {a:?} and {b:?}"))),
                },
                _ => unreachable!("comparison variants handled above"),
            }
        }
        ExprOp::LazyCase {
            branches,
            else_expr,
        } => {
            for (cond, then_expr) in branches {
                if matches!(eval_ir_expr(exprs, *cond, row, ctx)?, Value::Bool(true)) {
                    return eval_ir_expr(exprs, *then_expr, row, ctx);
                }
            }
            match else_expr {
                Some(e) => eval_ir_expr(exprs, *e, row, ctx),
                None => Ok(Value::Null),
            }
        }
        ExprOp::Cast { expr, target } => {
            let v = eval_ir_expr(exprs, *expr, row, ctx)?;
            target.enforce("cast", v)
        }
        ExprOp::Builtin { name, .. } | ExprOp::Routine { name, .. } => Err(DbError::Unsupported(
            format!("IR builtin/routine `{name}` requires engine host dispatch"),
        )),
    }
}

/// Execute an immutable [`Program`] using its isolated per-call [`Execution`]
/// state against `txn` and `catalog` (G16.A/C).
pub fn execute_program(
    exec: &mut Execution<'_>,
    read: PointRead<'_>,
    catalog: &CatalogState,
) -> Result<Vec<Row>, DbError> {
    let program = Arc::clone(&exec.program);
    run_op(exec, &program, &program.root, read, catalog)
}

fn run_op(
    exec: &mut Execution<'_>,
    program: &Program,
    op: &ProgramOp,
    read: PointRead<'_>,
    catalog: &CatalogState,
) -> Result<Vec<Row>, DbError> {
    exec.check_cancelled()?;
    match op {
        ProgramOp::PkGet {
            table_id,
            key_exprs,
            projection,
        } => {
            let table = catalog.table_by_id(*table_id).ok_or_else(|| {
                DbError::TableNotFound(format!("table id {table_id}"))
            })?;
            let empty_row = Row { values: Vec::new() };
            let mut key_vals = Vec::with_capacity(key_exprs.len());
            {
                let ctx = exec.eval_ctx();
                for expr_id in key_exprs {
                    key_vals.push(eval_ir_expr(&program.exprs, *expr_id, &empty_row, &ctx)?);
                }
            }
            let pk_key = trixdb_rowstore::encode::row_key_for_pk_values(table, &key_vals)?;
            let mut out = Vec::new();
            let cancel = exec.cancel.clone();
            for part_id in partition_ids_for_table(catalog, table) {
                exec.check_cancelled()?;
                let mut values = None;
                let found = read_row_bytes_with(read, part_id, &pk_key, &cancel, &mut |bytes| {
                    let mut decoded = Vec::new();
                    if projection.is_empty() {
                        trixdb_rowstore::encode::decode_scanned_row_into(
                            bytes, None, None, &mut decoded,
                        )?;
                    } else {
                        trixdb_rowstore::encode::decode_projected_into(
                            bytes, projection, &mut decoded,
                        )?;
                    }
                    values = Some(decoded);
                    Ok(())
                })?;
                if found {
                    let values = values.unwrap_or_default();
                    exec.account_memory((values.len() * 32) as u64)?;
                    out.push(Row { values });
                    break;
                }
            }
            Ok(out)
        }
        ProgramOp::UniqueGet {
            table_id,
            index_id,
            key_exprs,
            projection,
        } => {
            let table = catalog.table_by_id(*table_id).ok_or_else(|| {
                DbError::TableNotFound(format!("table id {table_id}"))
            })?;
            if table.partition.is_some() {
                return Err(DbError::Unsupported(
                    "program unique-index lookup requires an unpartitioned table".into(),
                ));
            }
            let index = table
                .indexes
                .iter()
                .find(|index| index.id == *index_id)
                .ok_or_else(|| DbError::Internal(format!("program references missing index id {index_id}")))?;
            if !index.unique || !index.is_physical_secondary() {
                return Err(DbError::Unsupported(
                    "program UniqueGet requires a physical unique secondary index".into(),
                ));
            }
            if key_exprs.len() != index.columns.len() {
                return Err(DbError::Internal(format!(
                    "program UniqueGet key arity {} does not match index {} columns {}",
                    key_exprs.len(),
                    index_id,
                    index.columns.len()
                )));
            }
            let mut key_vals = Vec::with_capacity(key_exprs.len());
            {
                let empty_row = Row { values: Vec::new() };
                let ctx = exec.eval_ctx();
                for expr_id in key_exprs {
                    key_vals.push(eval_ir_expr(&program.exprs, *expr_id, &empty_row, &ctx)?);
                }
            }
            if key_vals.iter().any(Value::is_null) {
                return Ok(Vec::new());
            }
            let mut start = Vec::new();
            trixdb_storage::key_codec::index_prefix_into(table.id, index.id, &mut start);
            for (ordinal, index_column) in index.columns.iter().enumerate() {
                let column = &table.columns[index_column.column_idx];
                let canon = exact_probe_key(column, &key_vals[ordinal])?;
                trixdb_storage::key_codec::encode_key_component_into(
                    &canon,
                    index_column.desc,
                    &mut start,
                );
            }
            let mut end = Vec::new();
            if !trixdb_storage::key_codec::prefix_successor_into(&start, &mut end) {
                return Err(DbError::Unsupported(
                    "unique index probe prefix has no successor".into(),
                ));
            }
            let index_columns: Vec<(trixdb_core::DataType, bool)> = index
                .columns
                .iter()
                .map(|column| {
                    (
                        table.columns[column.column_idx].data_type.clone(),
                        column.desc,
                    )
                })
                .collect();
            let cancel = exec.cancel.clone();
            let mut row_key: Option<Vec<u8>> = None;
            let mut walk_err: Option<DbError> = None;
            {
                let mut visitor = |key: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                    if let Err(error) = cancel.check() {
                        walk_err = Some(error);
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    let outcome: Result<(), DbError> = (|| {
                        let suffix = trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                            key,
                            table.id,
                            index.id,
                            &index_columns,
                        )?;
                        row_key =
                            Some(trixdb_rowstore::keyutil::row_key_for_pk_suffix(table.id, suffix));
                        Ok(())
                    })();
                    if let Err(error) = outcome {
                        walk_err = Some(error);
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    Ok(trixdb_storage::Visit::Stop)
                };
                read.scan_visit(0, &start, &end, &mut visitor)?;
            }
            if let Some(error) = walk_err {
                return Err(error);
            }
            let Some(row_key) = row_key else {
                return Ok(Vec::new());
            };
            let mut values = None;
            let found = read_row_bytes_with(read, 0, &row_key, &cancel, &mut |bytes| {
                let mut decoded = Vec::new();
                decode_program_row(bytes, projection, &mut decoded)?;
                values = Some(decoded);
                Ok(())
            })?;
            let mut out = Vec::new();
            if found {
                let values = values.unwrap_or_default();
                exec.account_memory((values.len() * 32) as u64)?;
                out.push(Row { values });
            }
            Ok(out)
        }
        ProgramOp::IndexRange {
            table_id,
            index_id,
            covering: _,
            projection,
            residual,
            eq,
            lower,
            upper,
        } => {
            let table = catalog.table_by_id(*table_id).ok_or_else(|| {
                DbError::TableNotFound(format!("table id {table_id}"))
            })?;
            if table.partition.is_some() {
                return Err(DbError::Unsupported(
                    "program index range requires an unpartitioned table".into(),
                ));
            }
            let index = table
                .indexes
                .iter()
                .find(|index| index.id == *index_id)
                .ok_or_else(|| DbError::Internal(format!("program references missing index id {index_id}")))?;
            if !index.is_physical_secondary() {
                return Err(DbError::Unsupported(
                    "program IndexRange requires a physical secondary index".into(),
                ));
            }
            let first = index.columns.first().ok_or_else(|| {
                DbError::Internal(format!("index {index_id} has no columns"))
            })?;
            let first_column = &table.columns[first.column_idx];
            let base = trixdb_storage::key_codec::index_prefix(table.id, index.id);
            let start;
            let end;
            if let Some(expr_id) = *eq {
                let value = eval_key_expr(program, exec, expr_id)?;
                if value.is_null() {
                    return Ok(Vec::new());
                }
                let canon = exact_probe_key(first_column, &value)?;
                let mut range_start = base.clone();
                trixdb_storage::key_codec::encode_key_component_into(
                    &canon,
                    first.desc,
                    &mut range_start,
                );
                let mut range_end = Vec::new();
                if !trixdb_storage::key_codec::prefix_successor_into(&range_start, &mut range_end) {
                    return Err(DbError::Unsupported(
                        "index range equality prefix has no successor".into(),
                    ));
                }
                start = range_start;
                end = range_end;
            } else {
                if first.desc {
                    return Err(DbError::Unsupported(
                        "descending index range requires an equality bound".into(),
                    ));
                }
                let mut range_start = base.clone();
                if let Some(bound) = lower {
                    let value = eval_key_expr(program, exec, bound.expr)?;
                    if value.is_null() {
                        return Ok(Vec::new());
                    }
                    let canon = exact_probe_key(first_column, &value)?;
                    let mut encoded = base.clone();
                    trixdb_storage::key_codec::encode_key_component_into(
                        &canon,
                        first.desc,
                        &mut encoded,
                    );
                    if bound.inclusive {
                        range_start = encoded;
                    } else {
                        let mut successor = Vec::new();
                        if !trixdb_storage::key_codec::prefix_successor_into(
                            &encoded,
                            &mut successor,
                        ) {
                            return Ok(Vec::new());
                        }
                        range_start = successor;
                    }
                }
                let range_end = if let Some(bound) = upper {
                    let value = eval_key_expr(program, exec, bound.expr)?;
                    if value.is_null() {
                        return Ok(Vec::new());
                    }
                    let canon = exact_probe_key(first_column, &value)?;
                    let mut encoded = base.clone();
                    trixdb_storage::key_codec::encode_key_component_into(
                        &canon,
                        first.desc,
                        &mut encoded,
                    );
                    if bound.inclusive {
                        let mut successor = Vec::new();
                        if !trixdb_storage::key_codec::prefix_successor_into(
                            &encoded,
                            &mut successor,
                        ) {
                            return Err(DbError::Unsupported(
                                "inclusive index upper bound has no successor".into(),
                            ));
                        }
                        successor
                    } else {
                        encoded
                    }
                } else {
                    let mut successor = Vec::new();
                    if !trixdb_storage::key_codec::prefix_successor_into(&base, &mut successor) {
                        return Err(DbError::Unsupported(
                            "index prefix has no successor".into(),
                        ));
                    }
                    successor
                };
                start = range_start;
                end = range_end;
            }
            if start >= end {
                return Ok(Vec::new());
            }
            let index_columns: Vec<(trixdb_core::DataType, bool)> = index
                .columns
                .iter()
                .map(|column| {
                    (
                        table.columns[column.column_idx].data_type.clone(),
                        column.desc,
                    )
                })
                .collect();
            let params = exec.params;
            let slots = exec.slots;
            let subquery_runner = exec.subquery_runner;
            let budget = exec.memory_budget_bytes;
            let mut used = exec.memory_used_bytes;
            let cancel = exec.cancel.clone();
            let residual = *residual;
            let mut out = Vec::new();
            let mut walk_err: Option<DbError> = None;
            {
                let mut visitor = |key: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                    if let Err(error) = cancel.check() {
                        walk_err = Some(error);
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    let outcome: Result<(), DbError> = (|| {
                        let suffix = trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                            key,
                            table.id,
                            index.id,
                            &index_columns,
                        )?;
                        let row_key = trixdb_rowstore::keyutil::row_key_for_pk_suffix(
                            table.id, suffix,
                        );
                        let mut values = None;
                        let found = read_row_bytes_with(
                            read,
                            0,
                            &row_key,
                            &cancel,
                            &mut |bytes| {
                                let mut decoded = Vec::new();
                                decode_program_row(bytes, projection, &mut decoded)?;
                                values = Some(decoded);
                                Ok(())
                            },
                        )?;
                        if !found {
                            return Ok(());
                        }
                        let row = Row {
                            values: values.unwrap_or_default(),
                        };
                        if let Some(predicate) = residual {
                            let ctx = EvalCtx {
                                aggregate_values: None,
                                binds: Some(params),
                                slots: Some(slots),
                                subquery_runner,
                            };
                            if !matches!(
                                eval_ir_expr(&program.exprs, predicate, &row, &ctx)?,
                                Value::Bool(true)
                            ) {
                                return Ok(());
                            }
                        }
                        used = used.saturating_add((row.values.len() * 32) as u64);
                        if used > budget {
                            return Err(DbError::ResourceExceeded(format!(
                                "operator memory budget {budget} bytes exceeded"
                            )));
                        }
                        out.push(row);
                        Ok(())
                    })();
                    if let Err(error) = outcome {
                        walk_err = Some(error);
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    Ok(trixdb_storage::Visit::Continue)
                };
                read.scan_visit(0, &start, &end, &mut visitor)?;
            }
            if let Some(error) = walk_err {
                return Err(error);
            }
            exec.memory_used_bytes = used;
            Ok(out)
        }
        ProgramOp::Scan {
            table_id,
            projection,
            residual,
        } => {
            let table = catalog.table_by_id(*table_id).ok_or_else(|| {
                DbError::TableNotFound(format!("table id {table_id}"))
            })?;
            let txn = read.transaction().ok_or_else(|| {
                DbError::Unsupported(
                    "program scan requires the calling transaction".into(),
                )
            })?;
            let prefix = trixdb_storage::key_codec::table_row_prefix(table.id);
            let mut out = Vec::new();
            for part_id in partition_ids_for_table(catalog, table) {
                for (_, bytes) in txn.scan_prefix(part_id, &prefix)? {
                    exec.check_cancelled()?;
                    let mut full = Vec::new();
                    trixdb_rowstore::encode::decode_scanned_row_into(
                        &bytes, None, None, &mut full,
                    )?;
                    let row = Row { values: full };
                    if let Some(pred) = residual {
                        let ctx = exec.eval_ctx();
                        if !matches!(
                            eval_ir_expr(&program.exprs, *pred, &row, &ctx)?,
                            Value::Bool(true)
                        ) {
                            continue;
                        }
                    }
                    let projected = if projection.is_empty() {
                        row
                    } else {
                        Row {
                            values: projection
                                .iter()
                                .map(|&i| row.values.get(i).cloned().unwrap_or(Value::Null))
                                .collect(),
                        }
                    };
                    exec.account_memory((projected.values.len() * 32) as u64)?;
                    out.push(projected);
                }
            }
            Ok(out)
        }
        ProgramOp::FilterProject {
            input,
            filter,
            project,
        } => {
            let rows = run_op(exec, program, input, read, catalog)?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                exec.check_cancelled()?;
                let ctx = exec.eval_ctx();
                if let Some(pred) = filter
                    && !matches!(
                        eval_ir_expr(&program.exprs, *pred, &row, &ctx)?,
                        Value::Bool(true)
                    )
                {
                    continue;
                }
                if project.is_empty() {
                    out.push(row);
                } else {
                    let mut vals = Vec::with_capacity(project.len());
                    for e in project {
                        vals.push(eval_ir_expr(&program.exprs, *e, &row, &ctx)?);
                    }
                    out.push(Row { values: vals });
                }
            }
            Ok(out)
        }
        ProgramOp::GuardedChoice {
            guard,
            fast,
            fallback,
        } => {
            let empty_row = Row { values: Vec::new() };
            let take_fast = matches!(
                eval_ir_expr(&program.exprs, *guard, &empty_row, &exec.eval_ctx())?,
                Value::Bool(true)
            );
            if take_fast {
                run_op(exec, program, fast, read, catalog)
            } else {
                run_op(exec, program, fallback, read, catalog)
            }
        }
        other => Err(DbError::Unsupported(format!(
            "executor operator {other:?} routed through engine physical pipeline"
        ))),
    }
}

fn eval_key_expr(
    program: &Program,
    exec: &Execution<'_>,
    expr_id: ExprId,
) -> Result<Value, DbError> {
    let empty_row = Row { values: Vec::new() };
    let ctx = exec.eval_ctx();
    eval_ir_expr(&program.exprs, expr_id, &empty_row, &ctx)
}

fn exact_probe_key(
    column: &trixdb_catalog::ColumnDef,
    value: &Value,
) -> Result<Value, DbError> {
    trixdb_rowstore::encode::probe_column_key(column, value).ok_or_else(|| {
        DbError::Unsupported(
            "program key probe is not exactly representable; use the generic scan".into(),
        )
    })
}

fn decode_program_row(
    bytes: &[u8],
    projection: &[usize],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    if projection.is_empty() {
        trixdb_rowstore::encode::decode_scanned_row_into(bytes, None, None, out)
    } else {
        trixdb_rowstore::encode::decode_projected_into(bytes, projection, out)
    }
}

fn partition_ids_for_table(catalog: &CatalogState, table: &TableDef) -> Vec<u32> {
    if table.partition.is_none() {
        return vec![0];
    }
    catalog.partitions(table.id).iter().map(|p| p.id).collect()
}

/// Where a point lookup reads. Unpartitioned production plans use partition 0.
#[derive(Clone, Copy)]
pub enum PointRead<'a> {
    Txn(&'a Transaction),
    Snapshot(&'a dyn trixdb_storage::KvSnapshot),
    Frozen(&'a trixdb_storage::FrozenReadView),
}

impl<'a> PointRead<'a> {
    fn transaction(self) -> Option<&'a Transaction> {
        match self {
            Self::Txn(txn) => Some(txn),
            Self::Snapshot(_) | Self::Frozen(_) => None,
        }
    }

    fn get_with(
        &self,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        match self {
            Self::Txn(txn) => txn.get_with(partition, key, f),
            Self::Snapshot(snapshot) => snapshot.get_with(partition, key, f),
            Self::Frozen(view) => view.get_with(partition, key, f),
        }
    }

    fn scan_visit(
        &self,
        partition: trixdb_core::PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut trixdb_storage::Visitor<'_>,
    ) -> Result<(), DbError> {
        match self {
            Self::Txn(txn) => txn.scan_visit(partition, start, end, visitor),
            Self::Snapshot(snapshot) => snapshot.visit(partition, start, end, visitor),
            Self::Frozen(view) => view.scan_visit(partition, start, end, visitor),
        }
    }
}

/// Fetch one primary-key row. The key encoding is the rowstore write codec.
/// Callers apply residuals and projection to the raw bytes.
pub fn read_primary_key_with(
    source: PointRead<'_>,
    table: &TableDef,
    pk_values: &[Value],
    partition: trixdb_core::PartitionId,
    cancel: &Cancel,
    f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
) -> Result<bool, DbError> {
    cancel.check()?;
    let key = trixdb_rowstore::encode::row_key_for_pk_values(table, pk_values)?;
    read_row_bytes_with(source, partition, &key, cancel, f)
}

/// Point-read an already encoded row key. Unique-index probes and covering
/// misses resolve the primary row through this after they have the key.
pub fn read_row_bytes_with(
    source: PointRead<'_>,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    cancel: &Cancel,
    f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
) -> Result<bool, DbError> {
    cancel.check()?;
    source.get_with(partition, key, f)
}

/// Replace the base-row bytes at an existing key. UPDATE and DDL use this only
/// when the primary key, partition, secondary keys, and uniqueness guards are
/// unchanged, so index entries are not rewritten. The put still records a
/// write-write conflict on that key.
pub fn rewrite_visible_payload(
    txn: &mut Transaction,
    partition: trixdb_core::PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    let encoded = trixdb_storage::key_codec::encode_row(row)?;
    txn.put(partition, row_key, encoded);
    Ok(())
}

/// Publish one row and its secondary indexes under the committed catalog cut.
/// INSERT, UPDATE, MERGE, upsert and cascade writes all go through here.
pub fn publish_visible_row(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row: &[Value],
) -> Result<(), DbError> {
    trixdb_rowstore::mutate::write_row_and_indexes_visible(txn, catalog, table, partition, row)
}

/// Same publication as [`publish_visible_row`], reusing the caller's key scratch.
/// The prepared-batch fast path uses this so it does not keep a private writer.
pub fn publish_visible_row_with_scratch(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row: &[Value],
    scratch: &mut trixdb_rowstore::encode::WriteScratch,
) -> Result<(), DbError> {
    trixdb_rowstore::mutate::write_row_and_indexes_visible_with_scratch(
        txn, catalog, table, partition, row, scratch,
    )
}

/// Delete one located row and its index entries. DELETE, MERGE, upsert
/// replacement and cascades share this.
pub fn remove_visible_row(
    txn: &mut Transaction,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    row_key: Vec<u8>,
    row: &[Value],
) -> Result<(), DbError> {
    trixdb_rowstore::mutate::delete_row_and_indexes(txn, table, partition, row_key, row)
}
