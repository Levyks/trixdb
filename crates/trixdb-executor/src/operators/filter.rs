//! Filtering, projection, scalar subqueries, ROWNUM, coercion, and limit operators.

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use crate::volcano::{Executor, OperatorLimits, RowBuf, estimate_row_bytes};
use trixdb_ir::SubqueryRunner;
use trixdb_ir::access::AccessPath;
use trixdb_ir::expr::{BoundExpr, ExprKind, SubqueryValues};

pub struct FilterExec {
    input: Box<dyn Executor>,
    predicate: BoundExpr,
    limits: OperatorLimits,
    examined: u64,
}

impl FilterExec {
    pub fn new(input: Box<dyn Executor>, predicate: BoundExpr) -> Self {
        Self {
            input,
            predicate,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for FilterExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            // Rejection loops are unbounded work — a selective filter over a
            // large input must stay cancellable between matching rows.
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            if self.predicate.eval(out.as_row())?.truthy() == Some(true) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let predicate = &self.predicate;
        let limits = &self.limits;
        let mut examined = self.examined;
        let result = self.input.drain(&mut |row| {
            examined += 1;
            if examined.is_multiple_of(256) {
                limits.cancel.check()?;
            }
            if predicate.eval(row)?.truthy() == Some(true) {
                sink(row)?;
            }
            Ok(())
        });
        self.examined = examined;
        result
    }
}

pub struct ProjectExec {
    input: Box<dyn Executor>,
    expressions: Vec<BoundExpr>,
    direct_projection: Option<Vec<usize>>,
    /// Per expression, the input column it is and nothing more.
    columns: Vec<Option<usize>>,
    schema: Vec<ColumnMeta>,
    append_input_row: bool,
    scratch: RowBuf,
}

impl ProjectExec {
    pub fn new(
        input: Box<dyn Executor>,
        expressions: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let scratch = RowBuf::with_capacity(input.schema().len());
        let direct_projection = Self::compute_direct_projection(&expressions, false);
        Self {
            input,
            columns: plain_columns(&expressions),
            expressions,
            direct_projection,
            schema,
            append_input_row: false,
            scratch,
        }
    }

    /// Project expressions and append the complete input row after the
    /// projected values. The planner uses this internal representation only
    /// to evaluate ORDER BY terms that are not themselves projected; the extra
    /// values are stripped before rows reach the public cursor.
    pub fn new_with_input_carry(
        input: Box<dyn Executor>,
        expressions: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let scratch = RowBuf::with_capacity(input.schema().len());
        Self {
            input,
            columns: plain_columns(&expressions),
            expressions,
            direct_projection: None,
            schema,
            append_input_row: true,
            scratch,
        }
    }
}

impl ProjectExec {
    fn compute_direct_projection(
        expressions: &[BoundExpr],
        append_input_row: bool,
    ) -> Option<Vec<usize>> {
        if append_input_row {
            return None;
        }
        let indexes = expressions
            .iter()
            .map(|expression| match expression.node() {
                ExprKind::Column { index, .. } => Some(*index),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let unique = indexes
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        (unique == indexes.len()).then_some(indexes)
    }
}

fn plain_columns(expressions: &[BoundExpr]) -> Vec<Option<usize>> {
    expressions
        .iter()
        .map(|expression| match expression.node() {
            ExprKind::Column { index, .. } => Some(*index),
            _ => None,
        })
        .collect()
}

/// Make `values` the value of each expression over `input`. A column is copied
/// into the value already there, reusing its text.
fn assign_projection(
    expressions: &[BoundExpr],
    columns: &[Option<usize>],
    input: &Row,
    values: &mut Vec<Value>,
) -> Result<(), DbError> {
    for (at, (expression, column)) in expressions.iter().zip(columns).enumerate() {
        let column = column.and_then(|index| input.values.get(index));
        match (values.get_mut(at), column) {
            (Some(slot), Some(source)) => slot.clone_from(source),
            (None, Some(source)) => values.push(source.clone()),
            (Some(slot), None) => *slot = expression.eval(input)?,
            (None, None) => values.push(expression.eval(input)?),
        }
    }
    Ok(())
}

/// Text or bytes large enough that a projection moves rather than copies it.
fn is_large(value: &Value) -> bool {
    const LARGE: usize = 64 * 1024;
    match value {
        Value::Varchar(text) => text.len() > LARGE,
        Value::Bytes(bytes) => bytes.len() > LARGE,
        _ => false,
    }
}

impl Executor for ProjectExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// Projection is cardinality-preserving: one output row per input row,
    /// so the exact input count is the exact output count.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        self.input.count_output_exact()
    }

    fn skip_rows(&mut self, count: u64) -> Result<Option<u64>, DbError> {
        // Expressions can fail or have observable effects. Only a validated
        // direct column projection can be omitted for discarded rows.
        // ORDER BY may carry the input row alongside the projected columns.
        // Carrying or repeating columns is also safe when discarding a row.
        if self.expressions.iter().all(|expr| {
            matches!(expr.node(), ExprKind::Column { index, .. } if *index < self.input.schema().len())
        }) {
            self.input.skip_rows(count)
        } else {
            Ok(None)
        }
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.input.next_into(&mut self.scratch)? {
            return Ok(false);
        }
        let values = out.values_mut();
        if let Some(indexes) = &self.direct_projection {
            // Values are swapped, not moved: the input gets the previous
            // output row's values back, and a scan decodes the next row into
            // them, reusing their text.
            values.truncate(indexes.len());
            let source = self.scratch.values_mut();
            for (at, index) in indexes.iter().enumerate() {
                let Some(value) = source.get_mut(*index) else {
                    return Err(DbError::Internal(format!(
                        "row column index {index} out of bounds"
                    )));
                };
                match values.get_mut(at) {
                    Some(slot) => std::mem::swap(slot, value),
                    None => values.push(std::mem::replace(value, Value::Null)),
                }
            }
            return Ok(true);
        }
        // The output row is assigned in place: a column is copied into the
        // value already there, reusing its text, and the input keeps its own
        // values for the next decode. A large value is moved instead, and the
        // previous row's are dropped first, so one is never held twice.
        let width = self.expressions.len();
        let appended = if self.append_input_row {
            self.scratch.values().len()
        } else {
            0
        };
        values.truncate(width + appended);
        for value in values.iter_mut().skip(width) {
            if is_large(value) {
                *value = Value::Null;
            }
        }
        assign_projection(
            &self.expressions,
            &self.columns,
            self.scratch.as_row(),
            values,
        )?;
        if self.append_input_row {
            for (at, source) in self.scratch.values_mut().iter_mut().enumerate() {
                let moved = is_large(source).then(|| std::mem::replace(source, Value::Null));
                match (values.get_mut(width + at), moved) {
                    (Some(slot), Some(value)) => *slot = value,
                    (Some(slot), None) => slot.clone_from(source),
                    (None, Some(value)) => values.push(value),
                    (None, None) => values.push(source.clone()),
                }
            }
        }
        Ok(true)
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Projection builds an owned output row per input regardless of the
        // consumption mode, but draining still skips every per-row cost
        // below this operator (scan copies, intermediate dispatch). Values
        // are cloned rather than moved out of the drained row: a projection
        // may reference one input position more than once, and a join keeps its
        // outer half in place between two of its rows.
        let (expressions, columns) = (&self.expressions, &self.columns);
        let append_input_row = self.append_input_row;
        let width = expressions.len();
        let mut projected = RowBuf::with_capacity(width);
        self.input.drain(&mut |row| {
            let values = projected.values_mut();
            let appended: &[Value] = if append_input_row { &row.values } else { &[] };
            values.truncate(width + appended.len());
            assign_projection(expressions, columns, row, values)?;
            for (at, source) in appended.iter().enumerate() {
                match values.get_mut(width + at) {
                    Some(slot) => slot.clone_from(source),
                    None => values.push(source.clone()),
                }
            }
            sink(projected.as_row_mut())
        })
    }
}

/// What the executor needs to know about one subquery slot: the value type
/// and the evaluation mode. The query itself is behind the
/// [`SubqueryRunner`] port.
#[derive(Debug, Clone, PartialEq)]
pub struct SubqueryShape {
    pub data_type: DataType,
    /// The subquery references the outer row. An uncorrelated slot evaluates
    /// at most once per execution behind the cache.
    pub correlated: bool,
    /// EXISTS evaluation: row presence is the whole semantics.
    pub first_row_only: bool,
    /// `IN` evaluation: the slot yields every row's first column.
    pub list: bool,
}

/// Demand-driven scalar-subquery evaluation context shared by every
/// reference within one statement execution. The planner rewrites scalar
/// subquery markers into self-contained expression nodes carrying an `Arc`
/// to this evaluator; evaluation happens exactly when an expression consumes
/// the value — CASE/COALESCE branches that are never selected never run
/// their subquery, so a multi-row branch only raises when actually selected
/// (Oracle-verified short-circuit semantics). Uncorrelated captures evaluate
/// at most once per execution behind the cache; every other evaluation makes
/// one call through the [`SubqueryRunner`] port with the current outer row.
///
/// Consistency: the runner plans and scans through the statement's pinned
/// catalog and frozen read view, so all rows observe one read view.
pub struct ScalarSubqueryEvaluator {
    shapes: Vec<SubqueryShape>,
    runner: std::sync::Arc<dyn SubqueryRunner>,
    cancel: trixdb_core::cancel::Cancel,
    operator_budget_bytes: u64,
    cache: Vec<std::sync::Mutex<Option<Value>>>,
    lists: Vec<std::sync::Mutex<Option<std::sync::Arc<trixdb_ir::expr::MaterializedList>>>>,
}

impl ScalarSubqueryEvaluator {
    pub fn new(
        shapes: Vec<SubqueryShape>,
        runner: std::sync::Arc<dyn SubqueryRunner>,
        cancel: trixdb_core::cancel::Cancel,
        operator_budget_bytes: u64,
    ) -> Self {
        let cache = shapes.iter().map(|_| std::sync::Mutex::new(None)).collect();
        let lists = shapes.iter().map(|_| std::sync::Mutex::new(None)).collect();
        Self {
            lists,
            shapes,
            runner,
            cancel,
            operator_budget_bytes,
            cache,
        }
    }

    fn collect_list(&self, slot: usize, row: &Row) -> Result<Vec<Value>, DbError> {
        self.cancel.check()?;
        let mut limits = OperatorLimits::new(self.cancel.clone(), self.operator_budget_bytes);
        let mut values = Vec::new();
        self.runner.rows(slot, row, &mut |result| {
            limits.poll_cancel(values.len() as u64)?;
            limits.charge_workspace(estimate_row_bytes(&result), "IN subquery")?;
            values.push(result.values.into_iter().next().unwrap_or(Value::Null));
            Ok(())
        })?;
        Ok(values)
    }
}

impl SubqueryValues for ScalarSubqueryEvaluator {
    /// Evaluate one slot against the current expression row. Demand-driven:
    /// invoked exactly when the consuming expression evaluates.
    fn eval_slot(&self, slot: usize, row: &Row) -> Result<Value, DbError> {
        let shape = self.shapes.get(slot).ok_or_else(|| {
            DbError::Internal(format!("scalar subquery slot {slot} out of range"))
        })?;
        if !shape.correlated {
            let cached = self.cache[slot].lock().unwrap();
            if let Some(value) = &*cached {
                return Ok(value.clone());
            }
        }
        self.cancel.check()?;
        let value = self.runner.scalar(slot, row)?;
        if !shape.correlated {
            *self.cache[slot].lock().unwrap() = Some(value.clone());
        }
        Ok(value)
    }

    /// The single-column result of an `IN` subquery for the current row.
    fn eval_list(
        &self,
        slot: usize,
        row: &Row,
    ) -> Result<std::sync::Arc<trixdb_ir::expr::MaterializedList>, DbError> {
        let shape = self
            .shapes
            .get(slot)
            .filter(|shape| shape.list)
            .ok_or_else(|| DbError::Internal(format!("IN subquery slot {slot} is invalid")))?;
        if !shape.correlated
            && let Some(values) = &*self.lists[slot].lock().unwrap()
        {
            return Ok(values.clone());
        }
        let values = std::sync::Arc::new(trixdb_ir::expr::MaterializedList::new(
            self.collect_list(slot, row)?,
            if shape.correlated {
                0
            } else {
                self.operator_budget_bytes
            },
        ));
        if !shape.correlated {
            *self.lists[slot].lock().unwrap() = Some(values.clone());
        }
        Ok(values)
    }
}

impl std::fmt::Debug for ScalarSubqueryEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScalarSubqueryEvaluator")
            .field("specs", &self.shapes.len())
            .finish()
    }
}

/// Appends scalar-subquery values to every input row (one column per spec,
/// in slot order). Per row the captured query re-plans with correlated
/// references substituted as literals from the row itself — the engine's
/// literal-baking architecture makes this the natural evaluation mechanism,
/// at documented re-plan cost. Zero rows yield NULL, two or more raise the
/// ORA-01427 analogue.
pub struct LimitExec {
    input: Box<dyn Executor>,
    remaining: u64,
    offset: u64,
}

impl LimitExec {
    pub fn new(input: Box<dyn Executor>, limit: u64, offset: u64) -> Self {
        Self {
            input,
            remaining: limit,
            offset,
        }
    }
}

impl Executor for LimitExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if self.remaining == 0 {
            return Ok(false);
        }
        if self.offset > 0 {
            if let Some(skipped) = self.input.skip_rows(self.offset)? {
                self.offset -= skipped;
                if self.offset > 0 {
                    self.remaining = 0;
                    return Ok(false);
                }
            } else {
                while self.offset > 0 {
                    self.offset -= 1;
                    if !self.input.next_into(out)? {
                        self.remaining = 0;
                        return Ok(false);
                    }
                }
            }
        }
        if self.input.next_into(out)? {
            self.remaining -= 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// Appends Oracle's hidden one-based ROWNUM pseudo-column. It is intentionally
/// part of the internal row, not the public projection unless explicitly
/// referenced.
pub struct RownumExec {
    input: Box<dyn Executor>,
    schema: std::sync::Arc<[ColumnMeta]>,
    next: i64,
}

/// `input` with the ROWNUM column appended.
pub fn rownum_schema(input: &[ColumnMeta]) -> std::sync::Arc<[ColumnMeta]> {
    input
        .iter()
        .cloned()
        .chain(std::iter::once(ColumnMeta::new(
            "ROWNUM",
            trixdb_core::DataType::Int64,
            false,
        )))
        .collect()
}

impl RownumExec {
    pub fn new(input: Box<dyn Executor>) -> Self {
        let schema = rownum_schema(input.schema());
        Self::with_schema(input, schema)
    }

    /// With the schema [`rownum_schema`] gives for the input, made once by
    /// the caller.
    pub fn with_schema(input: Box<dyn Executor>, schema: std::sync::Arc<[ColumnMeta]>) -> Self {
        Self {
            input,
            schema,
            next: 1,
        }
    }
}

/// A scan that needs no column yields rows without values; ROWNUM still
/// belongs in its declared slot.
fn pad_to(values: &mut Vec<Value>, width: usize) {
    if values.len() < width {
        values.resize(width, Value::Null);
    }
}

impl Executor for RownumExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// ROWNUM numbering is cardinality-preserving: the count of numbered
    /// rows is exactly the count of input rows.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        self.input.count_output_exact()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.input.next_into(out)? {
            return Ok(false);
        }
        pad_to(out.values_mut(), self.schema.len() - 1);
        out.values_mut().push(Value::Int64(self.next));
        self.next = self.next.saturating_add(1);
        Ok(true)
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Stamping into the drained row is safe: the producer rebuilds its
        // storage for the next row, so the appended ROWNUM slot never leaks
        // into a successor row.
        let mut next = self.next;
        let width = self.schema.len() - 1;
        self.input.drain(&mut |row| {
            pad_to(&mut row.values, width);
            row.values.push(Value::Int64(next));
            next = next.saturating_add(1);
            sink(row)
        })?;
        self.next = next;
        Ok(())
    }
}

/// Assign Oracle ROWNUM values while evaluating a predicate that mentions
/// ROWNUM. Oracle does not consume a row number for a candidate rejected by
/// that predicate: the first candidate is always numbered 1, and only an
/// accepted row advances the next number. Consequently `WHERE ROWNUM = 2`
/// (or any predicate whose first acceptable number is greater than one)
/// correctly returns no rows.
pub struct RownumFilterExec {
    input: Box<dyn Executor>,
    predicate: BoundExpr,
    schema: std::sync::Arc<[ColumnMeta]>,
    next: i64,
    limits: OperatorLimits,
    examined: u64,
}

impl RownumFilterExec {
    pub fn new(input: Box<dyn Executor>, predicate: BoundExpr) -> Self {
        let schema = rownum_schema(input.schema());
        Self::with_schema(input, predicate, schema)
    }

    /// With the schema [`rownum_schema`] gives for the input.
    pub fn with_schema(
        input: Box<dyn Executor>,
        predicate: BoundExpr,
        schema: std::sync::Arc<[ColumnMeta]>,
    ) -> Self {
        Self {
            input,
            predicate,
            schema,
            next: 1,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for RownumFilterExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            pad_to(out.values_mut(), self.schema.len() - 1);
            out.values_mut().push(Value::Int64(self.next));
            if self.predicate.eval(out.as_row())?.truthy() == Some(true) {
                self.next = self.next.saturating_add(1);
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub struct CoerceExec {
    input: Box<dyn Executor>,
    targets: Vec<DataType>,
    schema: Vec<ColumnMeta>,
}

impl CoerceExec {
    pub fn new(input: Box<dyn Executor>, targets: Vec<DataType>, schema: Vec<ColumnMeta>) -> Self {
        Self {
            input,
            targets,
            schema,
        }
    }

    fn coerce(value: &Value, target: &DataType) -> Result<Value, DbError> {
        match (value, target) {
            (Value::Null, _) => Ok(Value::Null),
            (Value::Int64(v), DataType::Decimal { .. }) => {
                Ok(Value::Decimal(trixdb_core::Decimal::from(*v)))
            }
            (Value::Int64(v), DataType::Float64) => Ok(Value::Float64(*v as f64)),
            (Value::Decimal(v), DataType::Float64) => Ok(Value::Float64(v.to_f64())),
            // Identity: the planner unifies only when the value already
            // inhabits the target domain.
            (value, _) => Ok(value.clone()),
        }
    }
}

impl Executor for CoerceExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.input.next_into(out)? {
            return Ok(false);
        }
        for (slot, target) in out.values_mut().iter_mut().zip(&self.targets) {
            *slot = Self::coerce(slot, target)?;
        }
        Ok(true)
    }
}

/// Concatenation of two row streams in order (UNION ALL semantics — no
/// dedup, no reordering). Branch executors are fully typed at plan time;
/// rows pass through unchanged.
pub struct ConcatExec {
    left: Option<Box<dyn Executor>>,
    right: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    limits: OperatorLimits,
    examined: u64,
}

impl ConcatExec {
    pub fn new(left: Box<dyn Executor>, right: Box<dyn Executor>, schema: Vec<ColumnMeta>) -> Self {
        Self {
            left: Some(left),
            right: Some(right),
            schema,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for ConcatExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if let Some(left) = self.left.as_mut() {
                self.examined += 1;
                self.limits.poll_cancel(self.examined)?;
                if left.next_into(out)? {
                    return Ok(true);
                }
                self.left = None;
                continue;
            }
            if let Some(right) = self.right.as_mut() {
                self.examined += 1;
                self.limits.poll_cancel(self.examined)?;
                if right.next_into(out)? {
                    return Ok(true);
                }
                self.right = None;
            }
            return Ok(false);
        }
    }
}

/// Gap/next-key interval a locking read takes on encoded row keys.
#[derive(Debug, Clone)]
pub enum LockRangeSpec {
    /// Exact primary-key probe: lock the gap around the key when no row exists.
    Point { key: Vec<u8> },
    /// Half-open encoded row-key interval `[start, end)` visited by a range
    /// scan; the interval covers the gaps between the bounds.
    Interval { start: Vec<u8>, end: Vec<u8> },
    /// A unique secondary equality locks the gap only when the key is absent.
    Secondary {
        index_id: u32,
        start: Vec<u8>,
        end: Vec<u8>,
        unique_point: bool,
    },
}

/// The rows of one base table a locking read holds, found again in the rows
/// the query makes of them.
pub struct LockTarget {
    pub table: std::sync::Arc<trixdb_catalog::TableDef>,
    /// The partitions the row may be in.
    pub partitions: Vec<trixdb_core::PartitionId>,
    /// Where the input row carries the primary key.
    pub primary_key: Vec<usize>,
    pub mode: trixdb_storage::LockMode,
    pub wait: trixdb_storage::LockWait,
    /// Gap/next-key intervals of the driving key scan, when applicable.
    pub ranges: Vec<LockRangeSpec>,
}

/// Locks the table rows every input row was made from before passing it on.
pub struct LockRowsExec {
    inner: Box<dyn Executor>,
    targets: Vec<LockTarget>,
    frozen: std::sync::Arc<trixdb_storage::FrozenReadView>,
    runtime: crate::ForUpdateRuntime,
    ranges_acquired: bool,
}

impl LockRowsExec {
    pub fn new(
        inner: Box<dyn Executor>,
        targets: Vec<LockTarget>,
        frozen: std::sync::Arc<trixdb_storage::FrozenReadView>,
        runtime: crate::ForUpdateRuntime,
    ) -> Self {
        Self {
            inner,
            targets,
            frozen,
            runtime,
            ranges_acquired: false,
        }
    }

    /// Whether the row of `target` in `row` is held now. A side an outer join
    /// left empty has none.
    fn lock(&self, target: &LockTarget, row: &[Value]) -> Result<bool, DbError> {
        let key: Vec<Value> = target
            .primary_key
            .iter()
            .map(|position| row.get(*position).cloned().unwrap_or(Value::Null))
            .collect();
        if key.iter().any(Value::is_null) {
            return Ok(true);
        }
        let key = trixdb_rowstore::encode::row_key_for_pk_values(&target.table, &key)?;
        self.scan_locks().lock_row(target, &key)
    }
}

/// Locks the row a point read found under the encoded `key`. `false` when
/// `SKIP LOCKED` leaves it to its holder.
pub fn lock_point_row(
    frozen: &trixdb_storage::FrozenReadView,
    runtime: &crate::ForUpdateRuntime,
    target: &LockTarget,
    key: &[u8],
) -> Result<bool, DbError> {
    ScanLocks {
        frozen,
        runtime,
        targets: std::slice::from_ref(target),
    }
    .lock_row(target, key)
}

/// Locks a driving scan before evaluating its residual predicates. The same
/// encoded ranges serve locking reads and MySQL DML.
pub fn lock_scan_ranges(
    frozen: &trixdb_storage::FrozenReadView,
    runtime: &crate::ForUpdateRuntime,
    target: &LockTarget,
) -> Result<(), DbError> {
    ScanLocks {
        frozen,
        runtime,
        targets: std::slice::from_ref(target),
    }
    .acquire_ranges()
}

struct ScanLocks<'a> {
    frozen: &'a trixdb_storage::FrozenReadView,
    runtime: &'a crate::ForUpdateRuntime,
    targets: &'a [LockTarget],
}

impl LockRowsExec {
    fn scan_locks(&self) -> ScanLocks<'_> {
        ScanLocks {
            frozen: &self.frozen,
            runtime: &self.runtime,
            targets: &self.targets,
        }
    }
}

impl ScanLocks<'_> {
    /// Whether the existing row of `target` under `key` is held now.
    fn lock_row(&self, target: &LockTarget, key: &[u8]) -> Result<bool, DbError> {
        for &partition in &target.partitions {
            let Some(read) = self.frozen.get(partition, key)? else {
                continue;
            };
            let acquired = self.runtime.lock_handle.lock_key(
                (partition, std::sync::Arc::from(key)),
                target.mode,
                target.wait,
            )?;
            if !acquired {
                return Ok(false);
            }
            self.still_current(partition, key, &read)?;
            return Ok(true);
        }
        Err(DbError::Internal(format!(
            "a locking read lost the row of {}",
            target.table.qualified_name()
        )))
    }

    /// Take the driving scan's gap/next-key interval locks before rows are
    /// visited, so a missing-key equality probe still locks its gap.
    fn acquire_ranges(&self) -> Result<(), DbError> {
        if !self.runtime.range_locks {
            return Ok(());
        }
        for target in self.targets {
            for range in &target.ranges {
                match range {
                    LockRangeSpec::Secondary {
                        index_id,
                        start,
                        end,
                        unique_point,
                    } => {
                        if start >= end {
                            continue;
                        }
                        let index = target
                            .table
                            .physical_indexes()
                            .find(|index| index.id == *index_id)
                            .ok_or_else(|| {
                                DbError::Internal("locking scan lost its index".into())
                            })?;
                        let columns: Vec<_> = index
                            .columns
                            .iter()
                            .map(|col| {
                                (
                                    target.table.columns[col.column_idx].key_data_type(),
                                    col.desc,
                                )
                            })
                            .collect();
                        for &partition in &target.partitions {
                            let mut first = true;
                            let mut at = start.clone();
                            loop {
                                self.runtime.cancel.check()?;
                                let mut entries = Vec::new();
                                let mut last = Vec::new();
                                self.frozen.scan_visit(partition, &at, end, &mut |key, _| {
                                    let suffix =
                                        trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                                            key,
                                            target.table.id,
                                            *index_id,
                                            &columns,
                                        )?;
                                    entries.push(trixdb_rowstore::keyutil::row_key_for_pk_suffix(
                                        target.table.id,
                                        suffix,
                                    ));
                                    last.clear();
                                    last.extend_from_slice(key);
                                    Ok(if entries.len() == 128 {
                                        trixdb_storage::Visit::Stop
                                    } else {
                                        trixdb_storage::Visit::Continue
                                    })
                                })?;
                                if first && (!*unique_point || entries.is_empty()) {
                                    let (lower, upper) = self.index_gap_bounds(
                                        partition,
                                        target.table.id,
                                        *index_id,
                                        start,
                                        end,
                                    )?;
                                    if lower < upper {
                                        self.lock_interval(partition, &lower, &upper, target)?;
                                    }
                                }
                                first = false;
                                let done = entries.len() < 128;
                                // Lock rows before residual predicates discard them. A
                                // non-indexed update can change a residual.
                                for key in entries {
                                    if !self.runtime.lock_handle.lock_key(
                                        (partition, std::sync::Arc::from(key.as_slice())),
                                        target.mode,
                                        target.wait,
                                    )? {
                                        continue;
                                    }
                                    let Some(read) = self.frozen.get(partition, &key)? else {
                                        continue;
                                    };
                                    self.still_current(partition, &key, &read)?;
                                }
                                if done {
                                    break;
                                }
                                at = last;
                                at.push(0);
                                if at.as_slice() >= end.as_slice() {
                                    break;
                                }
                            }
                        }
                    }
                    LockRangeSpec::Interval { start, end } => {
                        if start >= end {
                            continue;
                        }
                        for &partition in &target.partitions {
                            self.lock_interval(partition, start, end, target)?;
                            // SKIP LOCKED must visit and lock only rows consumed
                            // by the parent, which may stop at a LIMIT.
                            if matches!(target.wait, trixdb_storage::LockWait::SkipLocked) {
                                continue;
                            }
                            let mut at = start.clone();
                            loop {
                                self.runtime.cancel.check()?;
                                let mut keys = Vec::new();
                                self.frozen.scan_visit(partition, &at, end, &mut |key, _| {
                                    keys.push(key.to_vec());
                                    Ok(if keys.len() == 128 {
                                        trixdb_storage::Visit::Stop
                                    } else {
                                        trixdb_storage::Visit::Continue
                                    })
                                })?;
                                let done = keys.len() < 128;
                                for key in &keys {
                                    if !self.runtime.lock_handle.lock_key(
                                        (partition, std::sync::Arc::from(key.as_slice())),
                                        target.mode,
                                        target.wait,
                                    )? {
                                        continue;
                                    }
                                    if let Some(read) = self.frozen.get(partition, key)? {
                                        self.still_current(partition, key, &read)?;
                                    }
                                }
                                if done {
                                    break;
                                }
                                at = keys.last().unwrap().clone();
                                at.push(0);
                                if at.as_slice() >= end.as_slice() {
                                    break;
                                }
                            }
                        }
                    }
                    LockRangeSpec::Point { key } => {
                        for &partition in &target.partitions {
                            if let Some(read) = self.frozen.get(partition, key)? {
                                self.runtime.lock_handle.lock_key(
                                    (partition, std::sync::Arc::from(key.as_slice())),
                                    target.mode,
                                    target.wait,
                                )?;
                                self.still_current(partition, key, &read)?;
                                continue;
                            }
                            let table_prefix =
                                trixdb_storage::key_codec::row_prefix(target.table.id);
                            let table_end =
                                trixdb_storage::key_codec::row_prefix_end(target.table.id);
                            let mut prev: Option<Vec<u8>> = None;
                            let mut previous =
                                |found: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                                    prev = Some(found.to_vec());
                                    Ok(trixdb_storage::Visit::Stop)
                                };
                            self.frozen.scan_visit_reverse(
                                partition,
                                &table_prefix,
                                key,
                                &mut previous,
                            )?;
                            let mut next: Option<Vec<u8>> = None;
                            let mut following =
                                |found: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                                    if found == key.as_slice() {
                                        return Ok(trixdb_storage::Visit::Continue);
                                    }
                                    next = Some(found.to_vec());
                                    Ok(trixdb_storage::Visit::Stop)
                                };
                            self.frozen
                                .scan_visit(partition, key, &table_end, &mut following)?;
                            let start = prev
                                .map(|mut key| {
                                    key.push(0);
                                    key
                                })
                                .unwrap_or(table_prefix);
                            let end = next.unwrap_or(table_end);
                            if start < end {
                                self.lock_interval(partition, &start, &end, target)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Include the gaps adjacent to a secondary walk. The next existing
    /// entry is excluded, as is the preceding entry.
    fn index_gap_bounds(
        &self,
        partition: u64,
        table: u32,
        index: u32,
        start: &[u8],
        end: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), DbError> {
        let prefix = trixdb_storage::key_codec::index_prefix(table, index);
        let limit = trixdb_storage::key_codec::prefix_successor(&prefix)
            .ok_or_else(|| DbError::Internal("index prefix has no successor".into()))?;
        let mut previous = None;
        self.frozen
            .scan_visit_reverse(partition, &prefix, start, &mut |key, _| {
                previous = Some(key.to_vec());
                Ok(trixdb_storage::Visit::Stop)
            })?;
        let mut following = None;
        self.frozen
            .scan_visit(partition, end, &limit, &mut |key, _| {
                following = Some(key.to_vec());
                Ok(trixdb_storage::Visit::Stop)
            })?;
        let lower = match previous {
            Some(mut key) => {
                key.push(0);
                key
            }
            None => prefix,
        };
        Ok((lower, following.unwrap_or(limit)))
    }

    /// Lock an interval and verify that a commit while we waited did not
    /// change its contents. Unrelated commits do not force a statement retry.
    fn lock_interval(
        &self,
        partition: u64,
        start: &[u8],
        end: &[u8],
        target: &LockTarget,
    ) -> Result<(), DbError> {
        if !self
            .runtime
            .lock_handle
            .lock_range(partition, start, end, target.mode, target.wait)?
        {
            return Ok(());
        }
        if self.runtime.storage.current_seq() <= self.runtime.snapshot_seq {
            return Ok(());
        }
        let (seq, snapshot, ()) = self.runtime.storage.read_snapshot_with(|| ())?;
        let current = self
            .frozen
            .clone()
            .over(&trixdb_storage::FrozenReadView::from_snapshot(
                snapshot, seq,
            ));
        let mut at = start.to_vec();
        loop {
            self.runtime.cancel.check()?;
            let page = |view: &trixdb_storage::FrozenReadView| -> Result<Vec<trixdb_storage::KvPair>, DbError> {
                let mut rows = Vec::new();
                view.scan_visit(partition, &at, end, &mut |key, value| {
                    rows.push((key.to_vec(), value.to_vec()));
                    Ok(if rows.len() == 128 { trixdb_storage::Visit::Stop } else { trixdb_storage::Visit::Continue })
                })?;
                Ok(rows)
            };
            let before = page(self.frozen)?;
            let after = page(&current)?;
            if before != after {
                self.runtime
                    .retry_flag
                    .store(true, std::sync::atomic::Ordering::Release);
                return Err(DbError::SerializationConflict);
            }
            if before.len() < 128 {
                return Ok(());
            }
            at = before.last().unwrap().0.clone();
            at.push(0);
            if at.as_slice() >= end {
                return Ok(());
            }
        }
    }

    /// A row that changed while this statement waited for it has to be read
    /// again, by the whole statement.
    fn still_current(
        &self,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        read: &[u8],
    ) -> Result<(), DbError> {
        let runtime = &self.runtime;
        if runtime.storage.current_seq() <= runtime.snapshot_seq
            || self.frozen.has_write(partition, key)
        {
            return Ok(());
        }
        let (sequence, current) = runtime.storage.committed_get(partition, key)?;
        if sequence > runtime.snapshot_seq && current.as_deref() != Some(read) {
            runtime
                .retry_flag
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(DbError::SerializationConflict);
        }
        Ok(())
    }
}

impl Executor for LockRowsExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.inner.schema()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.ranges_acquired {
            self.ranges_acquired = true;
            self.scan_locks().acquire_ranges()?;
        }
        'rows: while self.inner.next_into(out)? {
            for target in &self.targets {
                // SKIP LOCKED drops the row.
                if !self.lock(target, out.values())? {
                    continue 'rows;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn prefix_successor_or_end(key: &[u8], table_id: u32) -> Vec<u8> {
    let mut out = Vec::new();
    if trixdb_storage::key_codec::prefix_successor_into(key, &mut out) {
        out
    } else {
        trixdb_storage::key_codec::row_prefix_end(table_id)
    }
}

/// The gap/next-key interval of a primary-key equality probe, primary-key
/// range walk, full primary-key prefix walk or secondary-index range.
/// The same encoded bounds are used by the scan and its locks.
pub fn lock_ranges_for_path(
    table: &trixdb_catalog::TableDef,
    path: &AccessPath,
) -> Result<Vec<LockRangeSpec>, DbError> {
    use trixdb_storage::key_codec;
    match path {
        AccessPath::Full => Ok(vec![LockRangeSpec::Interval {
            start: key_codec::row_prefix(table.id),
            end: key_codec::row_prefix_end(table.id),
        }]),
        AccessPath::IndexRange { .. } => {
            let (start, end, unique_point) = crate::secondary_lock_interval(table, path)?
                .ok_or_else(|| DbError::Internal("missing secondary lock interval".into()))?;
            let AccessPath::IndexRange { index_id, .. } = path else {
                unreachable!()
            };
            Ok(vec![LockRangeSpec::Secondary {
                index_id: *index_id,
                start,
                end,
                unique_point,
            }])
        }
        AccessPath::Point(keys) => Ok(vec![LockRangeSpec::Point {
            key: key_codec::row_key(table.id, keys),
        }]),
        AccessPath::Points(keys) => Ok(keys
            .iter()
            .map(|key| LockRangeSpec::Point {
                key: key_codec::row_key(table.id, std::slice::from_ref(key)),
            })
            .collect()),
        AccessPath::PrimaryRanges(ranges) => {
            let mut locks = Vec::new();
            for range in ranges {
                locks.extend(lock_ranges_for_path(
                    table,
                    &AccessPath::PrimaryRange {
                        prefix: range.prefix.clone(),
                        lower: range.lower.clone(),
                        upper: range.upper.clone(),
                    },
                )?);
            }
            Ok(locks)
        }
        AccessPath::PrimaryRange {
            prefix: equality_prefix,
            lower,
            upper,
        } => {
            let mut base = key_codec::row_prefix(table.id);
            key_codec::encode_composite_key_into(equality_prefix, &[], &mut base);
            let start = match lower {
                Some(bound) => {
                    let mut key = base.clone();
                    key_codec::encode_key_component_into(&bound.value, false, &mut key);
                    if bound.inclusive {
                        key
                    } else {
                        let mut next = Vec::new();
                        if !key_codec::prefix_successor_into(&key, &mut next) {
                            return Ok(Vec::new());
                        }
                        next
                    }
                }
                None => base.clone(),
            };
            let end = match upper {
                Some(bound) => {
                    let mut key = base.clone();
                    key_codec::encode_key_component_into(&bound.value, false, &mut key);
                    if bound.inclusive {
                        prefix_successor_or_end(&key, table.id)
                    } else {
                        key
                    }
                }
                None if equality_prefix.is_empty() => key_codec::row_prefix_end(table.id),
                None => prefix_successor_or_end(&base, table.id),
            };
            if start >= end {
                return Ok(Vec::new());
            }
            Ok(vec![LockRangeSpec::Interval { start, end }])
        }
    }
}
