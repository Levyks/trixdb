//! Pull-style Volcano execution operators.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use crate::expr::{AggregateFunc, AggregateSpec, BoundExpr};
use crate::numeric::{
    NumericDomain, coerce_key_value, domain_value_cmp, domain_value_eq, domain_value_hash,
    opaque_key_eq, opaque_key_hash,
};
use crate::values::{NumericOp, numeric_binary};

pub trait Executor: Send {
    fn schema(&self) -> &[ColumnMeta];
    fn next_row(&mut self) -> Result<Option<Row>, DbError>;

    /// Consume every remaining row, invoking `sink` once per row in order
    /// (P3.2). The default implementation is the ordinary pull loop; scan
    /// operators override it with a scratch-reusing push walk that skips
    /// per-row row construction and virtual dispatch. The borrowed row is
    /// valid only for the duration of the callback — implementations may
    /// reuse its storage for the next row — so the sink must clone anything
    /// it retains. The row is mutable so pass-through operators (ROWNUM
    /// numbering) can stamp values in place; mutating what you do not own
    /// is safe exactly because the producer rebuilds the storage per row,
    /// and a sink must never assume its mutations survive the callback.
    /// Either pull or drain consumes an executor; mixing them on one
    /// instance is a logic error the operators never commit.
    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        while let Some(mut row) = self.next_row()? {
            sink(&mut row)?;
        }
        Ok(())
    }

    /// Exact output row count shortcut (J2 count sink): when the operator
    /// can compute the exact number of rows it would emit from this point —
    /// with all filtering applied, under the same visibility rules as row
    /// production — without materializing them, it consumes itself fully
    /// and returns `Some(count)`. Returning `None` must consume nothing:
    /// the caller falls back to ordinary draining either way. The count is
    /// exactly what iterating the rows would yield, never an estimate.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        Ok(None)
    }
}

/// Drain an executor into the materialized public result representation.
pub fn collect(
    mut executor: Box<dyn Executor + '_>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    let schema = executor.schema().to_vec();
    let mut rows = Vec::new();
    while let Some(row) = executor.next_row()? {
        rows.push(row);
    }
    Ok((schema, rows))
}

/// Cheap conservative byte estimate of one materialized row: fixed per-row
/// container overhead plus payload sizes. Deliberately approximate — the
/// budget is a resource bound, not an accounting exactness.
pub(crate) fn estimate_row_bytes(row: &Row) -> u64 {
    const ROW_OVERHEAD: u64 = 64;
    ROW_OVERHEAD
        + row
            .values
            .iter()
            .map(|value| match value {
                Value::Null => 8,
                Value::Bool(_) => 8,
                Value::Int64(_) => 16,
                Value::Float64(_) => 16,
                Value::Decimal(_) => 24,
                Value::Timestamp(_) => 16,
                Value::Varchar(text) => 24 + text.len() as u64,
                Value::Bytes(bytes) => 24 + bytes.len() as u64,
            })
            .sum::<u64>()
}

/// Resource limits shared by blocking executors: cooperative cancellation
/// polled at input rows, and a byte budget over materialized input.
#[derive(Clone)]
pub(crate) struct OperatorLimits {
    pub cancel: crate::cancel::Cancel,
    pub budget_bytes: u64,
    charged: u64,
}

impl Default for OperatorLimits {
    fn default() -> Self {
        Self {
            cancel: crate::cancel::Cancel::never(),
            budget_bytes: u64::MAX,
            charged: 0,
        }
    }
}

impl OperatorLimits {
    pub(crate) fn new(cancel: crate::cancel::Cancel, budget_bytes: u64) -> Self {
        Self {
            cancel,
            budget_bytes,
            charged: 0,
        }
    }

    /// Poll cancellation at the input-row cadence. This is control-flow
    /// only — no memory is charged here (E5): rows examined are work, not
    /// retained workspace, and a constant-space streaming operator must not
    /// hit a memory cap for scanning many rows.
    pub(crate) fn poll_cancel(&mut self, examined: u64) -> Result<(), DbError> {
        if examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        Ok(())
    }

    /// Charge retained workspace bytes against the operator budget. Only
    /// memory the operator actually keeps — group state, distinct keys,
    /// sort buffers, join build rows, pending chunk rows — is charged here,
    /// at the moment it is retained.
    pub(crate) fn charge_workspace(&mut self, bytes: u64, operator: &str) -> Result<(), DbError> {
        self.charged += bytes;
        if self.charged > self.budget_bytes {
            return Err(DbError::ResourceExceeded(format!(
                "{operator} retained workspace exceeds the operator budget of {} bytes",
                self.budget_bytes
            )));
        }
        Ok(())
    }

    /// Release retained workspace when state is freed, so later operators in
    /// the same pipeline can use the capacity.
    pub(crate) fn release_workspace(&mut self, bytes: u64) {
        self.charged = self.charged.saturating_sub(bytes);
    }

    /// Account one input row that IS the retention — build-side hash join
    /// rows and sort buffer rows are kept whole, so their estimated bytes
    /// are the workspace charge. Cancellation polls at the same cadence.
    pub(crate) fn account_row(
        &mut self,
        examined: u64,
        row: &Row,
        operator: &str,
    ) -> Result<(), DbError> {
        self.poll_cancel(examined)?;
        self.charge_workspace(estimate_row_bytes(row), operator)
    }
}

pub struct VecExec {
    schema: Vec<ColumnMeta>,
    rows: VecExecRows,
}

enum VecExecRows {
    Owned(VecDeque<Row>),
    Shared {
        rows: Arc<Vec<Row>>,
        position: usize,
    },
}

impl VecExec {
    pub fn new(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Owned(rows.into()),
        }
    }

    /// Share immutable input rows with join planning. Rows are cloned only if
    /// execution actually reaches them, avoiding a second full up-front copy
    /// of the outer join input.
    pub fn shared(schema: Vec<ColumnMeta>, rows: Arc<Vec<Row>>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Shared { rows, position: 0 },
        }
    }
}

impl Executor for VecExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        match &mut self.rows {
            VecExecRows::Owned(rows) => Ok(rows.pop_front()),
            VecExecRows::Shared { rows, position } => {
                let row = rows.get(*position).cloned();
                *position += usize::from(row.is_some());
                Ok(row)
            }
        }
    }
}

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

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for FilterExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        while let Some(row) = self.input.next_row()? {
            // Rejection loops are unbounded work — a selective filter over a
            // large input must stay cancellable between matching rows.
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            if self.predicate.eval(&row, None)?.truthy() == Some(true) {
                return Ok(Some(row));
            }
        }
        Ok(None)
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
            if predicate.eval(row, None)?.truthy() == Some(true) {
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
    schema: Vec<ColumnMeta>,
    append_input_row: bool,
}

impl ProjectExec {
    pub fn new(
        input: Box<dyn Executor>,
        expressions: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let direct_projection = Self::compute_direct_projection(&expressions, false);
        Self {
            input,
            expressions,
            direct_projection,
            schema,
            append_input_row: false,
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
        Self {
            input,
            expressions,
            direct_projection: None,
            schema,
            append_input_row: true,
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
            .map(|expression| match expression {
                BoundExpr::Column { index, .. } => Some(*index),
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

impl Executor for ProjectExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// Projection is cardinality-preserving: one output row per input row,
    /// so the exact input count is the exact output count.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        self.input.count_output_exact()
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        let Some(row) = self.input.next_row()? else {
            return Ok(None);
        };
        if let Some(indexes) = &self.direct_projection {
            let mut source = row.values;
            let mut values = Vec::with_capacity(indexes.len());
            for index in indexes {
                let Some(value) = source.get_mut(*index) else {
                    return Err(DbError::Internal(format!(
                        "row column index {index} out of bounds"
                    )));
                };
                values.push(std::mem::replace(value, Value::Null));
            }
            return Ok(Some(Row::new(values)));
        }
        let mut values = Vec::with_capacity(self.expressions.len());
        for expression in &self.expressions {
            values.push(expression.eval(&row, None)?);
        }
        if self.append_input_row {
            values.extend(row.values);
        }
        Ok(Some(Row::new(values)))
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Projection builds an owned output row per input regardless of the
        // consumption mode, but draining still skips every per-row cost
        // below this operator (scan copies, intermediate dispatch). Values
        // are cloned rather than moved out of the drained row: a projection
        // may reference one input position more than once.
        let direct = self.direct_projection.clone();
        let expressions = &self.expressions;
        let append_input_row = self.append_input_row;
        self.input.drain(&mut |row| {
            let mut projected = if let Some(indexes) = &direct {
                let mut values = Vec::with_capacity(indexes.len());
                for index in indexes {
                    let Some(value) = row.values.get(*index) else {
                        return Err(DbError::Internal(format!(
                            "row column index {index} out of bounds"
                        )));
                    };
                    values.push(value.clone());
                }
                Row::new(values)
            } else {
                let mut values = Vec::with_capacity(expressions.len());
                for expression in expressions {
                    values.push(expression.eval(row, None)?);
                }
                if append_input_row {
                    values.extend(row.values.iter().cloned());
                }
                Row::new(values)
            };
            sink(&mut projected)
        })
    }
}

/// Runtime materials a scalar-subquery evaluation needs to re-plan its
/// captured query per row. Everything is Arc-shared or cheap-cloned from the
/// outer statement's planning context: row scans read through the SAME
/// frozen view (exact statement-level read consistency), the catalog is the
/// SAME pinned cut, and the side transaction exists purely because the
/// planner's read context requires one for partition metadata visibility —
/// never for row data.
pub struct ScalarSubqueryRuntime {
    pub storage: trixdb_storage::Storage,
    pub catalog: std::sync::Arc<crate::catalog::CatalogState>,
    pub frozen: std::sync::Arc<trixdb_storage::FrozenReadView>,
    pub config: crate::SessionConfig,
    pub binds: Vec<Value>,
    pub layout: crate::params::BindLayout,
    pub cancel: crate::cancel::Cancel,
}

/// One scalar subquery captured in a projection: the original query AST
/// (correlation is resolved at bind time inside re-planning, never by text
/// rewriting), the input-row scope it correlates against, the probed output
/// type, and whether probe binding observed any outer reference — the
/// uncorrelated case evaluates once and caches.
pub struct ScalarSubquerySpec {
    pub query: sqlparser::ast::Query,
    pub outer_scope: crate::expr::Scope,
    pub data_type: DataType,
    pub correlated: bool,
    /// EXISTS evaluation: stop at the first row instead of raising the
    /// multi-row error — row presence is the whole semantics.
    pub first_row_only: bool,
    /// Precomputed AST column-usage analysis so fallback re-planning never
    /// re-walks the subquery AST per outer row.
    pub(crate) column_usage: crate::planner::QueryColumnUsage,
    /// Precompiled value-independent plan for simple single-table correlated
    /// or uncorrelated subqueries (zero AST re-analysis or re-planning per row).
    pub(crate) simple_plan: Option<std::sync::Arc<crate::simple_plan::SimpleSelectPlan>>,
}

/// Demand-driven scalar-subquery evaluation context shared by every
/// reference within one statement execution. The planner rewrites scalar
/// subquery markers into self-contained expression nodes carrying an `Arc`
/// to this evaluator; evaluation happens exactly when an expression consumes
/// the value — CASE/COALESCE branches that are never selected never run
/// their subquery, so a multi-row branch only raises when actually selected
/// (Oracle-verified short-circuit semantics). Correlated captures re-plan
/// per row with outer references substituted as literals — the engine's
/// literal-baking architecture — at documented re-plan cost; uncorrelated
/// captures evaluate at most once per execution behind the cache.
///
/// Consistency: every evaluation plans and scans through the statement's
/// pinned catalog and frozen read view, so all rows observe one read view.
/// The lazily-created side transaction exists purely because the planner's
/// read context requires one for partition metadata visibility — never for
/// row data.
pub struct ScalarSubqueryEvaluator {
    specs: Vec<ScalarSubquerySpec>,
    runtime: ScalarSubqueryRuntime,
    txn: std::sync::Mutex<Option<trixdb_storage::Transaction>>,
    cache: Vec<std::sync::Mutex<Option<Value>>>,
}

impl ScalarSubqueryEvaluator {
    pub fn new(specs: Vec<ScalarSubquerySpec>, runtime: ScalarSubqueryRuntime) -> Self {
        let cache = specs.iter().map(|_| std::sync::Mutex::new(None)).collect();
        Self {
            specs,
            runtime,
            txn: std::sync::Mutex::new(None),
            cache,
        }
    }

    pub fn slot_count(&self) -> usize {
        self.specs.len()
    }

    /// Evaluate one slot against the current expression row. Demand-driven:
    /// invoked exactly when the consuming expression evaluates.
    pub fn eval_slot(&self, slot: usize, row: &Row) -> Result<Value, DbError> {
        let spec = self.specs.get(slot).ok_or_else(|| {
            DbError::Internal(format!("scalar subquery slot {slot} out of range"))
        })?;
        if !spec.correlated {
            let cached = self.cache[slot].lock().unwrap();
            if let Some(value) = &*cached {
                return Ok(value.clone());
            }
        }
        let value = self.eval_slot_uncached(spec, row)?;
        if !spec.correlated {
            *self.cache[slot].lock().unwrap() = Some(value.clone());
        }
        Ok(value)
    }

    fn eval_slot_uncached(
        &self,
        spec: &ScalarSubquerySpec,
        row: &Row,
    ) -> Result<Value, DbError> {
        self.runtime.cancel.check()?;
        let mut txn_guard = self.txn.lock().unwrap();
        if txn_guard.is_none() {
            *txn_guard = Some(self.runtime.storage.begin()?);
        }
        let txn = txn_guard.as_ref().unwrap();
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.runtime.catalog.generation()
        {
            let row_limit = if spec.first_row_only {
                Some(1)
            } else {
                Some(2)
            };
            let (_, rows) = crate::simple_plan::execute_simple_select_with_outer(
                simple,
                txn,
                Some(&self.runtime.frozen),
                &self.runtime.catalog,
                &self.runtime.config,
                &self.runtime.binds,
                Some(&row.values[..outer_len]),
                row_limit,
                None,
                &self.runtime.cancel,
            )?;
            return match rows.len() {
                0 => Ok(Value::Null),
                1 if spec.first_row_only => Ok(Value::Int64(1)),
                1 => Ok(rows.into_iter().next().unwrap().values.into_iter().next().unwrap_or(Value::Null)),
                _ if spec.first_row_only => Ok(Value::Int64(1)),
                _ => Err(DbError::SingleRowSubqueryMultiRow),
            };
        }
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = crate::planner::ReadContext {
            txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &self.runtime.config,
            binds: &self.runtime.binds,
            layout: &self.runtime.layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
            outer_used_out: Some(used_outer.clone()),
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
        };
        let planned =
            crate::planner::plan_query_with_column_usage(&spec.query, &ctx, &spec.column_usage)?;
        let mut exec = planned.exec;
        let first = exec.next_row()?;
        let value = match first {
            None => Value::Null,
            Some(first_row) => {
                if spec.first_row_only {
                    // EXISTS: row presence is the entire semantics. The
                    // marker must be non-null whenever a row exists —
                    // including aggregate rows whose value is itself NULL
                    // (`SELECT MAX(x) FROM ...` over empty input) — and must
                    // not depend on the projection's values at all.
                    Value::Int64(1)
                } else {
                    if exec.next_row()?.is_some() {
                        return Err(DbError::SingleRowSubqueryMultiRow);
                    }
                    first_row.values.into_iter().next().unwrap_or(Value::Null)
                }
            }
        };
        Ok(value)
    }
}

impl std::fmt::Debug for ScalarSubqueryEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScalarSubqueryEvaluator")
            .field("specs", &self.specs.len())
            .finish()
    }
}

/// Expression identity is semantic, not runtime: two evaluators carrying the
/// same specs are the same plan element regardless of execution machinery.
impl PartialEq for ScalarSubqueryEvaluator {
    fn eq(&self, other: &Self) -> bool {
        self.specs.len() == other.specs.len()
            && self
                .specs
                .iter()
                .zip(&other.specs)
                .all(|(a, b)| {
                    a.data_type == b.data_type
                        && a.correlated == b.correlated
                        && a.first_row_only == b.first_row_only
                })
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

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        while self.offset > 0 {
            self.offset -= 1;
            if self.input.next_row()?.is_none() {
                self.remaining = 0;
                return Ok(None);
            }
        }
        let row = self.input.next_row()?;
        if row.is_some() {
            self.remaining -= 1;
        }
        Ok(row)
    }
}

/// Oracle hierarchical-query operator (CONNECT BY). The input row stream is
/// the base relation — hierarchy construction precedes WHERE filtering in
/// Oracle semantics, so this operator sits directly on the scan below every
/// filter. Execution is blocking by nature: the base rows are materialized
/// once (budget-charged), roots are the rows satisfying START WITH (every row
/// when absent), and descendants are found per parent by testing the connect
/// condition — with PRIOR references bound against the parent's values —
/// over all base rows. Rows emit in depth-first pre-order, siblings in scan
/// order, each appended with its one-based LEVEL as the final column.
///
/// The connect condition evaluates against a concatenated layout
/// `[child columns..., child LEVEL, parent columns..., parent LEVEL]`; the
/// planner binds ordinary references into the child half and PRIOR-shifted
/// references into the parent half, so evaluation here is ordinary
/// single-row evaluation over the concatenation. The candidate child's
/// prospective level (parent + 1) is what LEVEL means inside the condition —
/// that is what makes the row-generator idiom `CONNECT BY LEVEL <= n`
/// terminate at exactly n rows.
///
/// Cycle detection tracks the ancestor path by materialized-row identity
/// (position), Oracle's ROWID-equivalent: reaching a row already on its own
/// path is a loop. NOCYCLE cuts the edge — the row is not emitted again and
/// not expanded — otherwise the traversal raises ORA-01436. A row reached
/// through two disjoint paths (a diamond) is not a loop and emits once per
/// path, matching Oracle.
pub struct ConnectByExec {
    input: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    condition: BoundExpr,
    start_with: Option<BoundExpr>,
    nocycle: bool,
    /// Oracle activates loop detection only when the connect condition
    /// references PRIOR — verified against Oracle XE 11: the row-generator
    /// idiom `CONNECT BY LEVEL <= n` over DUAL traverses the same row as its
    /// own descendant indefinitely without ORA-01436, while the same shape
    /// with any PRIOR reference (even `PRIOR 1 = 1`) errors immediately.
    detect_loops: bool,
    scan_width: usize,
    /// Base rows, materialized once on the first pull. Random access is
    /// inherent to the algorithm — descendants of each parent are found by
    /// scanning the base relation — so this is irreducible operator memory
    /// and stays workspace-charged.
    base: Option<Vec<Row>>,
    /// Root base-row indices in scan order, with `next_root` the cursor.
    roots: Vec<usize>,
    next_root: usize,
    /// The traversal stack IS the ancestor path of the node most recently
    /// emitted: each frame is one not-yet-exhausted ancestor. Depth-first
    /// pre-order emerges from descending on first child discovery and
    /// resuming the parent scan when a frame exhausts.
    stack: Vec<ConnectByFrame>,
    initialized: bool,
    limits: OperatorLimits,
}

/// One not-yet-exhausted ancestor in the incremental traversal. `scan_pos`
/// resumes the base-row scan for the next child exactly where the previous
/// descent interrupted it — children are discovered lazily instead of
/// pre-collected, so memory per level is this fixed-size frame regardless
/// of fan-out.
struct ConnectByFrame {
    node: usize,
    level: i64,
    scan_pos: usize,
}

impl ConnectByExec {
    pub fn new(
        input: Box<dyn Executor>,
        condition: BoundExpr,
        start_with: Option<BoundExpr>,
        nocycle: bool,
        detect_loops: bool,
        scan_width: usize,
    ) -> Self {
        let mut schema = input.schema().to_vec();
        schema.push(ColumnMeta::new("LEVEL", DataType::Int64, false));
        Self {
            input: Some(input),
            schema,
            condition,
            start_with,
            nocycle,
            detect_loops,
            scan_width,
            base: None,
            roots: Vec::new(),
            next_root: 0,
            stack: Vec::new(),
            initialized: false,
            limits: OperatorLimits::default(),
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// One-time initialization: materialize the base relation and select
    /// roots. Output rows are never pre-materialized — traversal state is
    /// the frame stack alone, so a 4KiB-budgeted `LEVEL <= 1000` query
    /// emits its first row after examining exactly one base row.
    fn initialize(&mut self) -> Result<(), DbError> {
        let mut input = self.input.take().expect("initialize once");
        let mut rows: Vec<Row> = Vec::new();
        let mut examined = 0u64;
        while let Some(row) = input.next_row()? {
            examined += 1;
            self.limits.poll_cancel(examined)?;
            self.limits
                .charge_workspace(estimate_row_bytes(&row), "connect by")?;
            rows.push(row);
        }

        // Root selection: START WITH filters the base rows with ordinary
        // single-row semantics; without it every row is a root.
        let mut roots = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let is_root = match &self.start_with {
                Some(expr) => expr.eval(row, None)?.truthy() == Some(true),
                None => true,
            };
            if is_root {
                roots.push(index);
            }
        }
        self.base = Some(rows);
        self.roots = roots;
        Ok(())
    }

    /// Does the connect condition hold with `candidate` as the child and
    /// `parent` as the PRIOR side? The candidate's prospective level inside
    /// the condition is parent + 1 — what makes the row-generator idiom
    /// `CONNECT BY LEVEL <= n` terminate at exactly n rows.
    fn condition_holds(
        &mut self,
        candidate: usize,
        parent: usize,
        parent_level: i64,
    ) -> Result<bool, DbError> {
        let width = self.scan_width;
        let rows = self.base.as_ref().expect("initialized");
        let mut scratch: Vec<Value> = Vec::with_capacity(2 * (width + 1));
        scratch.extend_from_slice(&rows[candidate].values);
        scratch.push(Value::Int64(parent_level + 1));
        scratch.extend_from_slice(&rows[parent].values);
        scratch.push(Value::Int64(parent_level));
        debug_assert_eq!(scratch.len(), 2 * (width + 1));
        let scratch_row = Row::new(scratch);
        Ok(self.condition.eval(&scratch_row, None)?.truthy() == Some(true))
    }

    fn emit(&self, index: usize, level: i64) -> Row {
        let rows = self.base.as_ref().expect("initialized");
        let mut emitted = rows[index].clone();
        emitted.values.push(Value::Int64(level));
        emitted
    }

    /// Advance the depth-first pre-order traversal by one emitted row.
    ///
    /// Memory is bounded by the traversal state, not the output volume:
    /// the frame stack grows with depth (a fixed-size frame per ancestor,
    /// workspace-charged) while emitted rows are handed off and dropped.
    /// This is what allows `CONNECT BY LEVEL <= 1000 FETCH FIRST 1` to
    /// complete under a workspace budget far smaller than the total row
    /// volume — the eager implementation charged every output row into
    /// workspace before emitting the first, so even one-row consumers
    /// failed the budget.
    fn advance(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            self.limits.cancel.check()?;
            if let Some(top) = self.stack.last() {
                let parent = top.node;
                let parent_level = top.level;
                let base_len = self.base.as_ref().expect("initialized").len();
                let mut found: Option<usize> = None;
                while self.stack.last().expect("top").scan_pos < base_len {
                    let candidate = self.stack.last_mut().expect("top").scan_pos;
                    self.stack.last_mut().expect("top").scan_pos += 1;
                    if self.condition_holds(candidate, parent, parent_level)? {
                        found = Some(candidate);
                        break;
                    }
                }
                match found {
                    Some(child) => {
                        // The frame stack is exactly the ancestor path of
                        // the child being entered — loop detection is path
                        // membership, Oracle's ROWID-equivalent semantics:
                        // a diamond (two disjoint paths) is not a loop and
                        // emits once per path.
                        let on_path = self.stack.iter().any(|frame| frame.node == child);
                        if self.detect_loops && on_path {
                            if self.nocycle {
                                continue;
                            }
                            return Err(DbError::ConnectByLoop);
                        }
                        let level = parent_level + 1;
                        self.limits.charge_workspace(
                            std::mem::size_of::<ConnectByFrame>() as u64,
                            "connect by",
                        )?;
                        self.stack.push(ConnectByFrame {
                            node: child,
                            level,
                            scan_pos: 0,
                        });
                        return Ok(Some(self.emit(child, level)));
                    }
                    None => {
                        // Frame exhausted: pop and resume the parent scan.
                        self.stack.pop();
                        continue;
                    }
                }
            }
            // Stack empty: enter the next root, or finish.
            if self.next_root < self.roots.len() {
                let root = self.roots[self.next_root];
                self.next_root += 1;
                self.limits.charge_workspace(
                    std::mem::size_of::<ConnectByFrame>() as u64,
                    "connect by",
                )?;
                self.stack.push(ConnectByFrame {
                    node: root,
                    level: 1,
                    scan_pos: 0,
                });
                return Ok(Some(self.emit(root, 1)));
            }
            return Ok(None);
        }
    }
}

impl Executor for ConnectByExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if !self.initialized {
            self.initialize()?;
            self.initialized = true;
        }
        self.advance()
    }
}

/// Appends Oracle's hidden one-based ROWNUM pseudo-column. It is intentionally
/// part of the internal row, not the public projection unless explicitly
/// referenced.
pub struct RownumExec {
    input: Box<dyn Executor>,
    schema: Vec<ColumnMeta>,
    next: i64,
}

impl RownumExec {
    pub fn new(input: Box<dyn Executor>) -> Self {
        let mut schema = input.schema().to_vec();
        schema.push(ColumnMeta::new(
            "ROWNUM",
            trixdb_core::DataType::Int64,
            false,
        ));
        Self {
            input,
            schema,
            next: 1,
        }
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

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        let Some(mut row) = self.input.next_row()? else {
            return Ok(None);
        };
        row.values.push(Value::Int64(self.next));
        self.next = self.next.saturating_add(1);
        Ok(Some(row))
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Stamping into the drained row is safe: the producer rebuilds its
        // storage for the next row, so the appended ROWNUM slot never leaks
        // into a successor row.
        let mut next = self.next;
        self.input.drain(&mut |row| {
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
    schema: Vec<ColumnMeta>,
    next: i64,
    limits: OperatorLimits,
    examined: u64,
}

impl RownumFilterExec {
    pub fn new(input: Box<dyn Executor>, predicate: BoundExpr) -> Self {
        let mut schema = input.schema().to_vec();
        schema.push(ColumnMeta::new(
            "ROWNUM",
            trixdb_core::DataType::Int64,
            false,
        ));
        Self {
            input,
            predicate,
            schema,
            next: 1,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for RownumFilterExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        while let Some(mut row) = self.input.next_row()? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            row.values.push(Value::Int64(self.next));
            if self.predicate.eval(&row, None)?.truthy() == Some(true) {
                self.next = self.next.saturating_add(1);
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

/// Per-position comparison domains plus the key operations built on them.
/// Grouping, distinct and join keys share these so every operation compares,
/// hashes and orders within exactly one numeric domain per key position.
fn key_domains_for_types<'a>(
    types: impl Iterator<Item = &'a DataType>,
) -> Vec<Option<NumericDomain>> {
    types.map(NumericDomain::for_type).collect()
}

/// Coerce every value of a key into its position domain. NULL passes through
/// so grouping can coalesce NULL keys; joins filter NULL keys beforehand.
fn coerce_key_row(
    values: &[Value],
    domains: &[Option<NumericDomain>],
) -> Result<Vec<Value>, DbError> {
    values
        .iter()
        .zip(domains.iter().copied())
        .map(|(value, domain)| coerce_key_value(value.clone(), domain))
        .collect()
}

fn hash_key_position(
    value: &Value,
    domain: Option<NumericDomain>,
    hasher: &mut impl std::hash::Hasher,
) {
    use std::hash::Hash;
    if value.is_null() {
        0u8.hash(hasher);
        return;
    }
    match domain {
        Some(domain) => domain_value_hash(value, domain).hash(hasher),
        None => opaque_key_hash(value).hash(hasher),
    }
}

fn hash_key_row(values: &[Value], domains: &[Option<NumericDomain>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    values.len().hash(&mut hasher);
    for (value, domain) in values.iter().zip(domains.iter().copied()) {
        hash_key_position(value, domain, &mut hasher);
    }
    hasher.finish()
}

fn key_position_eq(a: &Value, b: &Value, domain: Option<NumericDomain>) -> bool {
    match (a.is_null(), b.is_null()) {
        (true, true) => return true,
        (false, false) => {}
        _ => return false,
    }
    match domain {
        Some(domain) => domain_value_eq(a, b, domain),
        None => opaque_key_eq(a, b),
    }
}

/// Collect every input-column index an expression tree references. Used to
/// retain only the representative-row columns grouping output actually
/// reads; `AggregateRef` ordinals are not input columns and are skipped.
pub(crate) fn collect_expr_columns(expr: &BoundExpr, out: &mut Vec<usize>) {
    match expr {
        BoundExpr::Column { index, .. } => out.push(*index),
        // Plan-time placeholder rewritten into ordinary column references
        // before execution; no input columns of its own.
        BoundExpr::ScalarSubquery { .. } | BoundExpr::ScalarSubqueryEval { .. } => {}
        BoundExpr::Unary { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Binary { left, right, .. } => {
            collect_expr_columns(left, out);
            collect_expr_columns(right, out);
        }
        BoundExpr::IsNull { expr, .. } | BoundExpr::IsBool { expr, .. } => {
            collect_expr_columns(expr, out)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(low, out);
            collect_expr_columns(high, out);
        }
        BoundExpr::InList { expr, list, .. } => {
            collect_expr_columns(expr, out);
            for item in list {
                collect_expr_columns(item, out);
            }
        }
        BoundExpr::Like { expr, pattern, .. } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(pattern, out);
        }
        BoundExpr::Scalar { args, .. } => {
            for arg in args {
                collect_expr_columns(arg, out);
            }
        }
        BoundExpr::Cast { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            if let Some(operand) = operand {
                collect_expr_columns(operand, out);
            }
            for (condition, result) in conditions {
                collect_expr_columns(condition, out);
                collect_expr_columns(result, out);
            }
            if let Some(else_result) = else_result {
                collect_expr_columns(else_result, out);
            }
        }
        BoundExpr::Aggregate(spec) => {
            // Ordinarily replaced by ordinal references before execution, but
            // retaining the argument columns costs nothing and keeps a stray
            // aggregate correct.
            if let Some(arg) = &spec.arg {
                collect_expr_columns(arg, out);
            }
        }
        BoundExpr::Literal(_) | BoundExpr::SequenceRef { .. } | BoundExpr::AggregateRef(_) => {}
    }
}

fn key_rows_equal(a: &[Value], b: &[Value], domains: &[Option<NumericDomain>]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .zip(domains.iter().copied())
            .all(|((a, b), domain)| key_position_eq(a, b, domain))
}

pub struct DistinctExec {
    input: Box<dyn Executor>,
    seen: Vec<Row>,
    seen_keys: Vec<Vec<Value>>,
    key_domains: Vec<Option<NumericDomain>>,
    distinct_width: Option<usize>,
    limits: OperatorLimits,
    examined: u64,
}

impl DistinctExec {
    pub fn new(input: Box<dyn Executor>) -> Self {
        let key_domains = key_domains_for_types(input.schema().iter().map(|c| &c.data_type));
        Self {
            input,
            seen: Vec::new(),
            seen_keys: Vec::new(),
            key_domains,
            distinct_width: None,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn new_with_width(input: Box<dyn Executor>, width: usize) -> Self {
        let key_domains = key_domains_for_types(input.schema().iter().map(|c| &c.data_type));
        Self {
            input,
            seen: Vec::new(),
            seen_keys: Vec::new(),
            key_domains,
            distinct_width: Some(width),
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    /// Attach cancellation and a byte budget over the dedup workspace.
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for DistinctExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        while let Some(row) = self.input.next_row()? {
            self.examined += 1;
            // E5: input rows are work, not workspace — poll cancellation per
            // row but charge memory only when a previously-unseen key is
            // retained. Duplicate rows cost nothing but the probe.
            self.limits.poll_cancel(self.examined)?;
            let width = self.distinct_width.unwrap_or(row.values.len());
            let domains = &self.key_domains[..width];
            let key = coerce_key_row(&row.values[..width], domains)?;
            let duplicate = self
                .seen_keys
                .iter()
                .any(|seen| key_rows_equal(seen, &key, domains));
            if !duplicate {
                let retained = estimate_row_bytes(&row)
                    + key.iter().map(|v| estimate_row_bytes(&Row::new(vec![v.clone()]))).sum::<u64>();
                self.limits.charge_workspace(retained, "distinct")?;
                self.seen.push(row.clone());
                self.seen_keys.push(key);
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

/// Per-column value coercion applied to a set-operation branch whose column
/// types are numeric-compatible with but narrower than the unified output
/// type. Only widening numeric conversions exist here — the planner rejects
/// every other pairing before construction. NULL passes through untouched.
pub struct CoerceExec {
    input: Box<dyn Executor>,
    targets: Vec<DataType>,
    schema: Vec<ColumnMeta>,
}

impl CoerceExec {
    pub fn new(input: Box<dyn Executor>, targets: Vec<DataType>, schema: Vec<ColumnMeta>) -> Self {
        Self { input, targets, schema }
    }

    fn coerce(value: &Value, target: &DataType) -> Result<Value, DbError> {
        match (value, target) {
            (Value::Null, _) => Ok(Value::Null),
            (Value::Int64(v), DataType::Decimal { .. }) => {
                Ok(Value::Decimal(rust_decimal::Decimal::from(*v)))
            }
            (Value::Int64(v), DataType::Float64) => Ok(Value::Float64(*v as f64)),
            (Value::Decimal(v), DataType::Float64) => Ok(Value::Float64(
                rust_decimal::prelude::ToPrimitive::to_f64(v).unwrap_or(f64::NAN),
            )),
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

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        let Some(row) = self.input.next_row()? else {
            return Ok(None);
        };
        let mut values = Vec::with_capacity(row.values.len());
        for (value, target) in row.values.iter().zip(&self.targets) {
            values.push(Self::coerce(value, target)?);
        }
        Ok(Some(Row::new(values)))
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

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }
}

impl Executor for ConcatExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            if let Some(left) = self.left.as_mut() {
                self.examined += 1;
                self.limits.poll_cancel(self.examined)?;
                if let Some(row) = left.next_row()? {
                    return Ok(Some(row));
                }
                self.left = None;
                continue;
            }
            if let Some(right) = self.right.as_mut() {
                self.examined += 1;
                self.limits.poll_cancel(self.examined)?;
                if let Some(row) = right.next_row()? {
                    return Ok(Some(row));
                }
                self.right = None;
            }
            return Ok(None);
        }
    }
}

/// Which binary set operation a [`SetOpExec`] implements. Both share the
/// "materialize the right keys, then stream-dedupe the left" shape; they
/// differ only in the membership test.
pub enum SetOpKind {
    /// INTERSECT: emit deduped left rows whose key exists on the right.
    Intersect,
    /// EXCEPT / Oracle MINUS: emit deduped left rows whose key is absent
    /// on the right.
    Except,
}

/// Distinct-semantics binary set operation. Oracle evaluates INTERSECT and
/// MINUS with implicit DISTINCT on both sides: duplicates collapse before
/// membership is tested, and NULL keys compare equal to NULL keys (the same
/// key-equality rules as DISTINCT, shared through `coerce_key_row` /
/// `key_rows_equal`). The right side is materialized once as a key set; the
/// left streams with dedupe tracking — memory is bounded by the distinct
/// keys of both sides, charged to the operator budget.
pub struct SetOpExec {
    kind: SetOpKind,
    left: Option<Box<dyn Executor>>,
    right: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    right_keys: Vec<Vec<Value>>,
    seen_left: Vec<Vec<Value>>,
    key_domains: Vec<Option<NumericDomain>>,
    right_done: bool,
    limits: OperatorLimits,
    examined: u64,
}

impl SetOpExec {
    pub fn new(
        kind: SetOpKind,
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let key_domains = key_domains_for_types(schema.iter().map(|c| &c.data_type));
        Self {
            kind,
            left: Some(left),
            right: Some(right),
            schema,
            right_keys: Vec::new(),
            seen_left: Vec::new(),
            key_domains,
            right_done: false,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn drain_right(&mut self) -> Result<(), DbError> {
        let Some(mut right) = self.right.take() else {
            return Ok(());
        };
        while let Some(row) = right.next_row()? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(&row.values, &self.key_domains)?;
            let duplicate = self
                .right_keys
                .iter()
                .any(|seen| key_rows_equal(seen, &key, &self.key_domains));
            if !duplicate {
                let retained: u64 = key
                    .iter()
                    .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                    .sum();
                self.limits.charge_workspace(retained, "set operation")?;
                self.right_keys.push(key);
            }
        }
        self.right_done = true;
        Ok(())
    }
}

impl Executor for SetOpExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if !self.right_done {
            self.drain_right()?;
        }
        let Some(left) = self.left.as_mut() else {
            return Ok(None);
        };
        while let Some(row) = left.next_row()? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(&row.values, &self.key_domains)?;
            if self
                .seen_left
                .iter()
                .any(|seen| key_rows_equal(seen, &key, &self.key_domains))
            {
                continue;
            }
            let member = self
                .right_keys
                .iter()
                .any(|right| key_rows_equal(right, &key, &self.key_domains));
            let emit = match self.kind {
                SetOpKind::Intersect => member,
                SetOpKind::Except => !member,
            };
            if emit {
                let retained: u64 = key
                    .iter()
                    .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                    .sum();
                self.limits.charge_workspace(retained, "set operation")?;
                self.seen_left.push(key);
                return Ok(Some(row));
            }
            // Non-emitted rows still count as seen for dedupe: Oracle's
            // distinct semantics are about the key, not the emission.
            self.seen_left.push(key);
        }
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct SortKey {
    pub expr: BoundExpr,
    pub desc: bool,
    /// NULL placement resolved once at plan time: explicit NULLS FIRST/LAST
    /// wins, otherwise the session dialect default applies (D3.4).
    pub nulls_first: bool,
}

pub struct SortExec {
    input: Option<Box<dyn Executor>>,
    keys: Vec<SortKey>,
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
    initialized: bool,
    carry_input_row: bool,
    limits: OperatorLimits,
    examined: u64,
}

impl SortExec {
    pub fn new(input: Box<dyn Executor>, keys: Vec<SortKey>) -> Self {
        let schema = input.schema().to_vec();
        Self {
            input: Some(input),
            keys,
            schema,
            rows: VecDeque::new(),
            initialized: false,
            carry_input_row: false,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn with_input_carry(mut self) -> Self {
        self.carry_input_row = true;
        self
    }

    /// Attach cancellation and a byte budget over the materialized input.
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize(&mut self) -> Result<(), DbError> {
        let Some(mut input) = self.input.take() else {
            return Ok(());
        };
        let mut rows = Vec::new();
        let mut input_sorted = true;
        while let Some(row) = input.next_row()? {
            self.examined += 1;
            self.limits.account_row(self.examined, &row, "sort")?;
            if input_sorted
                && let Some(previous) = rows.last()
                && compare_rows_for_sort(previous, &row, &self.keys)? == std::cmp::Ordering::Greater
            {
                input_sorted = false;
            }
            rows.push(row);
        }
        if !input_sorted {
            let keys = self.keys.clone();
            let mut error = None;
            rows.sort_by(|a, b| {
                if error.is_some() {
                    return std::cmp::Ordering::Equal;
                }
                match compare_rows_for_sort(a, b, &keys) {
                    Ok(ordering) => ordering,
                    Err(err) => {
                        error = Some(err);
                        std::cmp::Ordering::Equal
                    }
                }
            });
            if let Some(err) = error {
                return Err(err);
            }
        }
        self.rows = rows.into();
        self.initialized = true;
        Ok(())
    }
}

impl Executor for SortExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if !self.initialized {
            self.initialize()?;
        }
        let row = self.rows.pop_front();
        if let Some(ref emitted) = row {
            // E5 release discipline: emitted rows leave the operator's
            // workspace — downstream retention is the consumer's charge.
            self.limits.release_workspace(estimate_row_bytes(emitted));
        }
        Ok(row)
    }
}

/// Compare two key values for sorting. NULL placement is positional and
/// already resolved by the planner — explicit syntax first, otherwise the
/// dialect default — so it is applied before, and never reversed by, the
/// direction of the non-null comparison (D3.4).
pub(crate) fn compare_values_for_sort(
    av: &Value,
    bv: &Value,
    desc: bool,
    nulls_first: bool,
) -> std::cmp::Ordering {
    match (av.is_null(), bv.is_null()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) if nulls_first => std::cmp::Ordering::Less,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) if nulls_first => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        (false, false) => {
            let ordering = av.cmp_sort(bv, true);
            if desc { ordering.reverse() } else { ordering }
        }
    }
}

fn compare_rows_for_sort(
    a: &Row,
    b: &Row,
    keys: &[SortKey],
) -> Result<std::cmp::Ordering, DbError> {
    for key in keys {
        let av = key.expr.eval(a, None)?;
        let bv = key.expr.eval(b, None)?;
        let ordering = compare_values_for_sort(&av, &bv, key.desc, key.nulls_first);
        if ordering != std::cmp::Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

/// Correctness-first nested-loop join. The right input is buffered once, while
/// the left input is consumed incrementally; output rows always use
/// left-columns-then-right-columns order.
/// Inserted common-column projection for JOIN USING/NATURAL semantics
/// (finding E). Oracle exposes each common key exactly once — unqualified,
/// at the left input's position — while qualified references still reach
/// the physical input copies. Those can genuinely differ: a right-only row
/// of a FULL join has NULL in `a.id` but the key value in unqualified `id`.
/// One slot cannot hold both, so this wrapper materializes the common key
/// as an inserted computed column and leaves every physical slot intact:
///
/// ```text
/// physical:  [left.., right..]            (unchanged, all hidden copies)
/// output:    [.., COALESCE(l,r), left_l, .., right_r, ..]
///                  inserted at the left key's position
/// ```
///
/// The coalesce is correct uniformly: LEFT join keys already carry the left
/// value on every row; RIGHT/FULL lift the right copy exactly when the left
/// slot is null-extended; INNER rows are equal-keyed so it never fires.
/// Null keys never join, so a genuine NULL input can only meet a NULL or
/// absent copy — value-preserving.
pub struct UsingCoalesceExec {
    inner: Box<dyn Executor>,
    /// Output row layout: which physical slot each position reads, with the
    /// inserted coalesce positions carrying their input pair instead.
    layout: Vec<UsingSlot>,
    schema: Vec<ColumnMeta>,
}

#[derive(Clone, Copy)]
enum UsingSlot {
    Physical(usize),
    Coalesce { left: usize, right: usize },
}

impl UsingCoalesceExec {
    /// Build the wrapper from the USING key positions in the physical merged
    /// layout. `keys` is `(left_index, right_index)` per common key; each
    /// inserts its coalesced column immediately before the left physical
    /// position in the output.
    pub fn new(inner: Box<dyn Executor>, keys: &[(usize, usize)], physical_width: usize) -> Self {
        let insert_before: std::collections::BTreeMap<usize, (usize, usize)> = keys
            .iter()
            .map(|(left, right)| (*left, (*left, *right)))
            .collect();
        let mut layout = Vec::with_capacity(physical_width + keys.len());
        let mut schema = Vec::with_capacity(physical_width + keys.len());
        let inner_schema = inner.schema().to_vec();
        for index in 0..physical_width {
            if let Some((left, right)) = insert_before.get(&index) {
                layout.push(UsingSlot::Coalesce {
                    left: *left,
                    right: *right,
                });
                // Positional alignment is all this schema needs; the planner
                // presents names and types through its own scope.
                schema.push(inner_schema[*left].clone());
            }
            layout.push(UsingSlot::Physical(index));
            schema.push(inner_schema[index].clone());
        }
        Self {
            inner,
            layout,
            schema,
        }
    }
}

impl Executor for UsingCoalesceExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        let Some(row) = self.inner.next_row()? else {
            return Ok(None);
        };
        let mut values = Vec::with_capacity(self.layout.len());
        for slot in &self.layout {
            match slot {
                UsingSlot::Physical(index) => values.push(row.values[*index].clone()),
                UsingSlot::Coalesce { left, right } => {
                    let value = if row.values[*left] == Value::Null {
                        row.values[*right].clone()
                    } else {
                        row.values[*left].clone()
                    };
                    values.push(value);
                }
            }
        }
        Ok(Some(Row::new(values)))
    }
}

pub struct JoinExec {
    left: Box<dyn Executor>,
    right: Option<Box<dyn Executor>>,
    right_rows: Vec<Row>,
    right_index: usize,
    current_left: Option<Arc<Row>>,
    left_width: usize,
    right_width: usize,
    join_type: JoinType,
    predicate: Option<BoundExpr>,
    schema: Vec<ColumnMeta>,
    matched_right: Vec<bool>,
    current_left_matched: bool,
    emitted_left_null: bool,
    unmatched_right: VecDeque<Row>,
    initialized_right: bool,
    emitted_unmatched_right: bool,
    limits: OperatorLimits,
    examined: u64,
}

impl JoinExec {
    pub fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        join_type: JoinType,
        predicate: Option<BoundExpr>,
    ) -> Self {
        let left_width = left.schema().len();
        let right_width = right.schema().len();
        let schema = left
            .schema()
            .iter()
            .chain(right.schema())
            .cloned()
            .collect();
        Self {
            left,
            right: Some(right),
            right_rows: Vec::new(),
            right_index: 0,
            current_left: None,
            left_width,
            right_width,
            join_type,
            predicate,
            schema,
            matched_right: Vec::new(),
            current_left_matched: false,
            emitted_left_null: false,
            unmatched_right: VecDeque::new(),
            initialized_right: false,
            emitted_unmatched_right: false,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    /// Attach cancellation and a byte budget over the materialized right side.
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize_right(&mut self) -> Result<(), DbError> {
        if self.initialized_right {
            return Ok(());
        }
        let Some(mut right) = self.right.take() else {
            return Ok(());
        };
        while let Some(row) = right.next_row()? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, &row, "nested-loop right side")?;
            self.right_rows.push(row);
        }
        self.matched_right = vec![false; self.right_rows.len()];
        self.initialized_right = true;
        Ok(())
    }

    fn combined(&self, left: &Row, right: &Row) -> Row {
        let mut values = left.values.clone();
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn padded_right_null(&self, left: &Row) -> Row {
        let mut values = left.values.clone();
        values.extend(std::iter::repeat_n(Value::Null, self.right_width));
        Row::new(values)
    }

    fn padded_left_null(&self, right: &Row) -> Row {
        let mut values = vec![Value::Null; self.left_width];
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn predicate_matches(&self, row: &Row) -> Result<bool, DbError> {
        match (&self.join_type, &self.predicate) {
            (JoinType::Cross, _) => Ok(true),
            (_, Some(predicate)) => Ok(predicate.eval(row, None)?.truthy() == Some(true)),
            (_, None) => Ok(true),
        }
    }
}

impl Executor for JoinExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        self.initialize_right()?;
        loop {
            if let Some(row) = self.unmatched_right.pop_front() {
                return Ok(Some(row));
            }
            if self.current_left.is_none() {
                self.current_left = self.left.next_row()?.map(Arc::new);
                self.examined += 1;
                if self.examined.is_multiple_of(256) {
                    self.limits.cancel.check()?;
                }
                self.right_index = 0;
                self.current_left_matched = false;
                self.emitted_left_null = false;
                if self.current_left.is_none() {
                    if matches!(self.join_type, JoinType::Right | JoinType::Full) {
                        // Unmatched right rows are a finite postfix, not a
                        // repeatable input. Emitting them again on every EOF
                        // made FULL/RIGHT joins generate an unbounded stream.
                        if self.emitted_unmatched_right {
                            return Ok(None);
                        }
                        self.emitted_unmatched_right = true;
                        for (index, right) in self.right_rows.iter().enumerate() {
                            if !self.matched_right[index] {
                                let padded = self.padded_left_null(right);
                                self.unmatched_right.push_back(padded);
                            }
                        }
                        continue;
                    }
                    return Ok(None);
                }
            }
            let left = self.current_left.clone().expect("current_left checked");
            if self.right_index >= self.right_rows.len() {
                self.current_left = None;
                if matches!(self.join_type, JoinType::Left | JoinType::Full)
                    && !self.current_left_matched
                    && !self.emitted_left_null
                {
                    self.emitted_left_null = true;
                    return Ok(Some(self.padded_right_null(&left)));
                }
                continue;
            }
            let right_index = self.right_index;
            self.right_index += 1;
            // Pair examinations are the dominant cost of cross and
            // low-selectivity joins — the enumeration loop must poll
            // cancellation or a client break only lands after the whole
            // product is scanned.
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            let right = &self.right_rows[right_index];
            let combined = self.combined(&left, right);
            if self.predicate_matches(&combined)? {
                self.current_left_matched = true;
                self.matched_right[right_index] = true;
                return Ok(Some(combined));
            }
        }
    }
}

/// Equi-join executor that hashes the right input once and probes it with
/// rows from the left input. SQL NULL keys never match. Residual non-equality
/// predicates are evaluated against the combined row exactly as in the
/// nested-loop operator.
/// Batched indexed nested loop join (P3.3): replaces the fixed-cutoff
/// scan restriction with a streaming operator. Each chunk pulls at most
/// 256 left rows or 256 KiB, groups the eligible non-NULL key values by
/// hash with equality recheck, probes the right table once per distinct
/// key through the ordinary access-path analyzer, and emits every
/// qualifying pair exactly once — original left order inside each probe
/// group. Fanout is streamed: right rows arrive one at a time from the
/// probe scan and pair against the bounded positions list, so memory
/// stays proportional to the chunk, never the fanout. There is no fixed
/// cutoff on total key count; chunks are independent and never restart.
///
/// Correctness contract (identical to the hash join): keys coerce into
/// the LEFT key types' domains for grouping; key equality is the
/// domain-aware key-space equality — exact for SQL equality because
/// planner eligibility restricts probe types
/// (`lookup_types_exactly_compatible`); the residual evaluates over every
/// combined row. NULL keys never match under inner-join equality.
/// Cached access-shape analysis for the probe side of the indexed nested
/// loop (J2). The probe predicate is structurally identical for every key
/// group — equality conjuncts over fixed columns — so the access decision
/// is value-independent and only the encoded key bytes change. Binding the
/// template once per operator removes per-probe `BoundExpr` construction,
/// predicate analysis and access selection, which the join review measured
/// as the dominant cost of the ordinary loop. Re-encoding replicates the
/// exact bytes `decide_access` would produce; a probe whose value types
/// differ from the analyzed probe falls back to the full path because type
/// can change exactness.
enum ProbeTemplate {
    /// Full-primary-key point lookup: per-probe key encoding only.
    Point {
        /// Position in the probe value row of each primary-key column, in
        /// primary-key order.
        positions: Vec<usize>,
    },
    /// First-column equality on a secondary index: per-probe start/end
    /// re-encoding from the cached prefix.
    IndexEq {
        index: crate::catalog::IndexDef,
        prefix: Vec<u8>,
        first_desc: bool,
        value_position: usize,
        index_columns: Vec<(trixdb_core::DataType, bool)>,
        /// Covering decode plan shared across every probe of this operator
        /// (J1/J2) — coverage is invariant per access shape, so the
        /// analysis runs once at template creation.
        covering: Option<std::sync::Arc<crate::rowstore::CoveringLayout>>,
    },
    /// Shape the template does not cover: full per-probe analysis forever.
    /// Correct, just not cheaper.
    Generic,
}

pub struct IndexedNestedLoopExec {
    left: Box<dyn Executor + 'static>,
    read: std::sync::Arc<trixdb_storage::FrozenReadView>,
    table: std::sync::Arc<crate::catalog::TableDef>,
    partitions: Vec<trixdb_core::PartitionMeta>,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    residual: Option<BoundExpr>,
    key_domains: Vec<Option<NumericDomain>>,
    schema: Vec<ColumnMeta>,
    needed_columns: Option<Vec<bool>>,
    instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
    limits: OperatorLimits,
    left_exhausted: bool,
    /// Buffered left rows of the current chunk; group positions index into
    /// this vector, which is retained until the chunk drains.
    chunk_rows: Vec<Row>,
    /// Distinct key groups of the current chunk in first-seen order:
    /// (raw key values for probe literals, coerced keys for the recheck,
    /// ordered left positions).
    groups: VecDeque<(Vec<Value>, Vec<Value>, Vec<usize>)>,
    /// Output-reachability mask for the probe table (J1): positions the
    /// query references outside join constraints. Covering probe scans use
    /// it to permit canonical numeric reconstruction of columns that only
    /// the key recheck consumes.
    output_reachable: Option<Vec<bool>>,
    /// `None` until the first probe analyzes the shape; the type tags of
    /// the analyzed probe's raw key values guard the cache — a group whose
    /// raw types differ re-analyzes instead of risking exactness drift.
    probe_template: Option<(ProbeTemplate, Vec<std::mem::Discriminant<Value>>)>,
    active_scan: Option<crate::rowstore::LazyScan>,
    /// Exhausted probe scan retained for reuse (J2): the next group resets
    /// its range in place instead of reconstructing — the scan shape is
    /// invariant across groups of one template. Only template-path probes
    /// reuse; full-analysis fallbacks construct fresh scans because their
    /// shape can differ.
    spare_scan: Option<crate::rowstore::LazyScan>,
    active_positions: Vec<usize>,
    active_coerced: Vec<Value>,
    active_right: Option<Row>,
    active_pos_index: usize,
    examined: u64,
}

const JOIN_CHUNK_ROWS: usize = 256;
const JOIN_CHUNK_BYTES: usize = 256 * 1024;

impl IndexedNestedLoopExec {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        left: Box<dyn Executor + 'static>,
        read: std::sync::Arc<trixdb_storage::FrozenReadView>,
        table: std::sync::Arc<crate::catalog::TableDef>,
        partitions: Vec<trixdb_core::PartitionMeta>,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
        needed_columns: Option<Vec<bool>>,
        instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
        left_key_types: &[DataType],
        output_reachable: Option<Vec<bool>>,
    ) -> Self {
        // Domains mirror the hash join exactly: keys group in the LEFT key
        // types' numeric domains on both sides of the comparison.
        let key_domains = key_domains_for_types(left_key_types.iter());
        Self {
            left,
            read,
            table,
            partitions,
            left_keys,
            right_keys,
            residual,
            key_domains,
            schema,
            needed_columns,
            instr,
            limits: OperatorLimits::default(),
            left_exhausted: false,
            chunk_rows: Vec::new(),
            groups: VecDeque::new(),
            output_reachable,
            probe_template: None,
            active_scan: None,
            spare_scan: None,
            active_positions: Vec::new(),
            active_coerced: Vec::new(),
            active_right: None,
            active_pos_index: 0,
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Pull the next chunk of left rows and group their keys, looping
    /// until at least one probe group exists or the input exhausts — a
    /// chunk of nothing but NULL keys is consumed without producing work.
    fn refill_chunk(&mut self) -> Result<bool, DbError> {
        loop {
            if self.left_exhausted {
                return Ok(false);
            }
            // E5 release discipline: the previous chunk's retention returns
            // to the budget before the refill — chunk memory is transient,
            // not cumulative over the join's life.
            for row in &self.chunk_rows {
                self.limits.release_workspace(estimate_row_bytes(row));
            }
            self.chunk_rows.clear();
            self.groups.clear();
            let mut bytes = 0usize;
            while self.chunk_rows.len() < JOIN_CHUNK_ROWS && bytes < JOIN_CHUNK_BYTES {
                let Some(row) = self.left.next_row()? else {
                    self.left_exhausted = true;
                    break;
                };
                self.examined += 1;
                self.limits.poll_cancel(self.examined)?;
                self.limits
                    .charge_workspace(estimate_row_bytes(&row), "indexed nested loop")?;
                bytes += row.values.len() * 16;
                self.chunk_rows.push(row);
            }
            if self.chunk_rows.is_empty() {
                return Ok(false);
            }
            // Coerced key forms per group, parallel to the insertion order
            // — grouping compares in domain space, never raw bytes.
            let mut group_coerced: Vec<Vec<Value>> = Vec::new();
            let mut ordered: Vec<(Vec<Value>, Vec<Value>, Vec<usize>)> = Vec::new();
            // Single exact-integer key specialization (same shape as the
            // grouped aggregate): a typed map replaces per-row key vectors,
            // coercion passes and Value hashing — grouping cost collapses to
            // one integer lookup per outer row.
            let single_int_key = self.left_keys.len() == 1
                && self.key_domains[0] == Some(NumericDomain::Int);
            if single_int_key {
                let key_index = self.left_keys[0];
                let mut int_map: HashMap<i64, usize> = HashMap::new();
                for (position, row) in self.chunk_rows.iter().enumerate() {
                    let key = match &row.values[key_index] {
                        Value::Int64(key) => *key,
                        Value::Null => continue,
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )))
                        }
                    };
                    match int_map.get(&key) {
                        Some(group_index) => ordered[*group_index].2.push(position),
                        None => {
                            int_map.insert(key, ordered.len());
                            let key_values = vec![Value::Int64(key)];
                            group_coerced.push(key_values.clone());
                            ordered.push((key_values.clone(), key_values, vec![position]));
                        }
                    }
                }
            } else {
                let mut hash_table: HashMap<u64, Vec<usize>> = HashMap::new();
                for (position, row) in self.chunk_rows.iter().enumerate() {
                    let key_values: Vec<Value> = self
                        .left_keys
                        .iter()
                        .map(|index| row.values[*index].clone())
                        .collect();
                    if key_values.iter().any(|value| value.is_null()) {
                        continue;
                    }
                    let coerced = coerce_key_row(&key_values, &self.key_domains)?;
                    let hash = hash_key_row(&coerced, &self.key_domains);
                    let bucket = hash_table.entry(hash).or_default();
                    let existing = bucket.iter().copied().find(|group_index| {
                        key_rows_equal(&coerced, &group_coerced[*group_index], &self.key_domains)
                    });
                    match existing {
                        Some(group_index) => ordered[group_index].2.push(position),
                        None => {
                            bucket.push(ordered.len());
                            group_coerced.push(coerced.clone());
                            ordered.push((key_values, coerced, vec![position]));
                        }
                    }
                }
            }
            self.groups = ordered.into();
            if !self.groups.is_empty() {
                return Ok(true);
            }
        }
    }

    /// Build the probe scan for one distinct key group. The first probe
    /// pays the ordinary analysis and caches the resulting access shape;
    /// every later group with the same value types re-encodes only the
    /// key bytes (J2). Encoding parity with `decide_access` is exact by
    /// construction — see the template arms.
    fn build_probe(&mut self, key_values: &[Value]) -> Result<crate::rowstore::LazyScan, DbError> {
        if let Some((template, tags)) = &self.probe_template {
            let types_match = tags.len() == key_values.len()
                && tags
                    .iter()
                    .zip(key_values)
                    .all(|(tag, value)| *tag == std::mem::discriminant(value));
            if types_match {
                match template {
                    ProbeTemplate::Point { positions } => {
                        // Exactness parity: the access machinery encodes the
                        // type-directed conversion of the probe, never the
                        // raw value — an Int64 probing a NUMBER column encodes
                        // in decimal form. Conversion failure is value-
                        // dependent, so it falls back to full analysis.
                        let mut ordered = Vec::with_capacity(positions.len());
                        for (pk_column, position) in
                            self.table.primary_key.iter().zip(positions.iter())
                        {
                            let raw = &key_values[*position];
                            let column_type = &self.table.columns[*pk_column].data_type;
                            let Some(converted) =
                                crate::rowstore::convert_probe_value(raw, column_type)
                            else {
                                return Ok(self.build_probe_analyzed(key_values, false));
                            };
                            ordered.push(converted);
                        }
                        let key = trixdb_storage::key_codec::row_key(self.table.id, &ordered);
                        return Ok(crate::rowstore::LazyScan::with_access_decision_covering(
                            std::sync::Arc::clone(&self.read),
                            std::sync::Arc::clone(&self.table),
                            self.partitions.clone(),
                            crate::rowstore::AccessDecision::Point { key },
                            self.needed_columns.clone(),
                            self.instr.clone(),
                            self.output_reachable.clone(),
                        ));
                    }
                    ProbeTemplate::IndexEq {
                        index,
                        prefix,
                        first_desc,
                        value_position,
                        index_columns,
                        covering,
                    } => {
                        // Exact parity with index_scan_range for an inclusive
                        // first-column equality: start is the prefix plus the
                        // encoded component, end is its prefix successor. The
                        // component is the type-directed conversion of the
                        // probe — never the raw value — exactly like the
                        // analyzed path.
                        let column_idx = index.columns.first().expect("indexed column").column_idx;
                        let column_type = &self.table.columns[column_idx].data_type;
                        let raw = &key_values[*value_position];
                        let Some(converted) =
                            crate::rowstore::convert_probe_value(raw, column_type)
                        else {
                            return Ok(self.build_probe_analyzed(key_values, false));
                        };
                        let mut start = prefix.clone();
                        start.extend_from_slice(&trixdb_storage::key_codec::encode_key_component(
                            &converted,
                            *first_desc,
                        ));
                        let end = trixdb_storage::key_codec::prefix_successor(&start)
                            .unwrap_or_else(|| {
                                trixdb_storage::key_codec::row_prefix_end(self.table.id)
                            });
                        if let Some(mut scan) = self.spare_scan.take() {
                            // Probe reuse: the exhausted scan resets to the
                            // new equality range in place — no construction,
                            // no allocation, no coverage re-analysis.
                            scan.reset_index_range(start, end)?;
                            return Ok(scan);
                        }
                        return Ok(crate::rowstore::LazyScan::with_covering_layout(
                            std::sync::Arc::clone(&self.read),
                            std::sync::Arc::clone(&self.table),
                            self.partitions.clone(),
                            crate::rowstore::AccessDecision::IndexRange {
                                index: index.clone(),
                                start,
                                end,
                                index_columns: index_columns.clone(),
                            },
                            self.needed_columns.clone(),
                            self.instr.clone(),
                            self.output_reachable.clone(),
                            covering.clone(),
                        ));
                    }
                    ProbeTemplate::Generic => {}
                }
            }
            // Type drift or an unshaped access: full analysis without
            // re-caching — correctness always beats template hits.
            return Ok(self.build_probe_analyzed(key_values, false));
        }
        Ok(self.build_probe_analyzed(key_values, true))
    }

    /// The ordinary per-probe path: construct the equality predicate, run
    /// the access decision exactly like a point or range query and — on the
    /// first probe — cache the shape. Key encoding and cross-type exactness
    /// are the scan machinery's own rules; the template never replaces them,
    /// it only memoizes their value-independent outcome.
    fn build_probe_analyzed(
        &mut self,
        key_values: &[Value],
        cache: bool,
    ) -> crate::rowstore::LazyScan {
        let mut predicate: Option<BoundExpr> = None;
        for (right_key, value) in self.right_keys.iter().zip(key_values) {
            let equality = BoundExpr::Binary {
                left: Box::new(BoundExpr::Column {
                    index: *right_key,
                    data_type: self.table.columns[*right_key].data_type.clone(),
                }),
                op: sqlparser::ast::BinaryOperator::Eq,
                right: Box::new(BoundExpr::Literal(value.clone())),
            };
            predicate = match predicate {
                None => Some(equality),
                Some(existing) => Some(BoundExpr::Binary {
                    left: Box::new(existing),
                    op: sqlparser::ast::BinaryOperator::And,
                    right: Box::new(equality),
                }),
            };
        }
        let force_base = self
            .instr
            .as_deref()
            .is_some_and(|instr| instr.controls.force_base_scan);
        let access = crate::rowstore::decide_access(&self.table, predicate.as_ref(), force_base);
        if cache {
            let tags: Vec<std::mem::Discriminant<Value>> =
                key_values.iter().map(std::mem::discriminant).collect();
            let template = match &access {
                crate::rowstore::AccessDecision::Point { .. } => {
                    // Every primary-key column must be constrained — the
                    // point decision proves it — so each pk column has a
                    // probe position.
                    let positions: Option<Vec<usize>> = self
                        .table
                        .primary_key
                        .iter()
                        .map(|column| self.right_keys.iter().position(|key| key == column))
                        .collect();
                    positions.map_or(ProbeTemplate::Generic, |positions| ProbeTemplate::Point {
                        positions,
                    })
                }
                crate::rowstore::AccessDecision::IndexRange {
                    index,
                    index_columns,
                    ..
                } => {
                    let first_column = index.columns.first().map(|column| column.column_idx);
                    let value_position = first_column
                        .and_then(|column| self.right_keys.iter().position(|key| *key == column));
                    match (first_column, value_position) {
                        (Some(_), Some(value_position)) => ProbeTemplate::IndexEq {
                            index: index.clone(),
                            prefix: trixdb_storage::key_codec::index_prefix(
                                self.table.id,
                                index.id,
                            ),
                            first_desc: index.columns.first().is_some_and(|column| column.desc),
                            value_position,
                            index_columns: index_columns.clone(),
                            covering: crate::rowstore::analyze_covering(
                                &self.table,
                                index,
                                index_columns,
                                self.needed_columns.as_deref(),
                                self.output_reachable.as_deref(),
                            )
                            .map(std::sync::Arc::new),
                        },
                        _ => ProbeTemplate::Generic,
                    }
                }
                crate::rowstore::AccessDecision::RowRange { .. } => ProbeTemplate::Generic,
            };
            self.probe_template = Some((template, tags));
        }
        crate::rowstore::LazyScan::with_access_decision_covering(
            std::sync::Arc::clone(&self.read),
            std::sync::Arc::clone(&self.table),
            self.partitions.clone(),
            access,
            self.needed_columns.clone(),
            self.instr.clone(),
            self.output_reachable.clone(),
        )
    }

    /// Re-verify the probed right row's keys in domain space, exactly like
    /// the hash join's key match. The probe predicate is only an access
    /// restriction — conjuncts the chosen access path cannot use (say an
    /// equality on an unindexed column beside a primary-key point probe)
    /// silently drop out of enforcement unless the operator rechecks them.
    /// Positional pairing alone is therefore unsound; this recheck is what
    /// makes correctness independent of access internals.
    fn key_matches(&self, right: &Row, coerced_left: &[Value]) -> Result<bool, DbError> {
        let right_key_values: Vec<Value> = self
            .right_keys
            .iter()
            .map(|index| right.values.get(*index).cloned().unwrap_or(Value::Null))
            .collect();
        if right_key_values.iter().any(|value| value.is_null()) {
            return Ok(false);
        }
        let coerced_right = coerce_key_row(&right_key_values, &self.key_domains)?;
        Ok(key_rows_equal(
            coerced_left,
            &coerced_right,
            &self.key_domains,
        ))
    }

    fn residual_matches(&self, combined: &Row) -> Result<bool, DbError> {
        match &self.residual {
            None => Ok(true),
            Some(residual) => Ok(residual.eval(combined, None)?.truthy() == Some(true)),
        }
    }
}

impl Executor for IndexedNestedLoopExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            if self.active_scan.is_none() {
                let Some((key_values, coerced, positions)) = self.groups.pop_front() else {
                    if !self.refill_chunk()? {
                        return Ok(None);
                    }
                    continue;
                };
                self.active_positions = positions;
                self.active_coerced = coerced;
                self.active_scan = Some(self.build_probe(&key_values)?);
                self.active_right = None;
                self.active_pos_index = 0;
            }
            loop {
                if self.active_right.is_none() {
                    match self.active_scan.as_mut().expect("active scan").next_row()? {
                        Some(located) => {
                            self.active_right = Some(Row::new(located.values));
                            self.active_pos_index = 0;
                        }
                        None => break,
                    }
                }
                // Take the row out instead of cloning: it moves back into
                // the state machine only when a yield suspends mid-positions,
                // so matched rows never pay a deep clone per probe.
                let right = self.active_right.take().expect("right row present");
                if !self.key_matches(&right, &self.active_coerced)? {
                    // Access-path superset row: the probe narrowed but could
                    // not enforce every equality conjunct — discard.
                    continue;
                }
                while self.active_pos_index < self.active_positions.len() {
                    let position = self.active_positions[self.active_pos_index];
                    self.active_pos_index += 1;
                    let left = &self.chunk_rows[position];
                    let mut values = Vec::with_capacity(left.values.len() + right.values.len());
                    values.extend(left.values.iter().cloned());
                    values.extend(right.values.iter().cloned());
                    let combined = Row::new(values);
                    if self.residual_matches(&combined)? {
                        // Suspending mid-positions: the right row must
                        // survive in the state machine for the next pull.
                        self.active_right = Some(right);
                        return Ok(Some(combined));
                    }
                }
                // Positions exhausted for this right row — advance the scan.
                // `right` drops here without ever having been cloned.
            }
            // The scan is fully exhausted — retain it for range-reset reuse
            // by the next probe group instead of dropping every allocation.
            self.spare_scan = self.active_scan.take();
        }
    }

    /// J2 count sink: count matched rows per probe group without building
    /// joined rows. Eligibility is structural — the INL only ever plans
    /// inner equalities — so the one exclusion is a residual, which filters
    /// joined rows on values the count never materializes. Visibility is
    /// unchanged: probes read through the same frozen merged view as row
    /// production, and key rechecks still run per decoded right row because
    /// an access-path superset must not count. What disappears is only the
    /// per-match pair construction COUNT(*) would discard.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        if self.residual.is_some() {
            return Ok(None);
        }
        let mut total: u64 = 0;
        loop {
            if self.active_scan.is_none() {
                let Some((key_values, coerced, positions)) = self.groups.pop_front() else {
                    if !self.refill_chunk()? {
                        break;
                    }
                    continue;
                };
                self.active_positions = positions;
                self.active_coerced = coerced;
                self.active_scan = Some(self.build_probe(&key_values)?);
            }
            let mut right_count: u64 = 0;
            while let Some(located) = self
                .active_scan
                .as_mut()
                .expect("active scan")
                .next_row()?
            {
                self.examined += 1;
                if self.examined.is_multiple_of(256) {
                    self.limits.cancel.check()?;
                }
                let right = Row::new(located.values);
                if self.key_matches(&right, &self.active_coerced)? {
                    right_count += 1;
                }
            }
            let multiplicity = self.active_positions.len() as u64;
            let delta = multiplicity.checked_mul(right_count).ok_or_else(|| {
                DbError::TypeMismatch("integer arithmetic overflow".into())
            })?;
            total = total.checked_add(delta).ok_or_else(|| {
                DbError::TypeMismatch("integer arithmetic overflow".into())
            })?;
            self.spare_scan = self.active_scan.take();
        }
        Ok(Some(total))
    }
}

/// Streaming forward-only merge join (J3): two inputs physically ordered
/// ascending by their join key merge in one pass — no grouping, no per-key
/// probes, no input materialization. The planner may only construct this
/// operator when both orderings are proven (index or row-order scans over
/// compatible ascending exact-integer keys) and the left keys are provably
/// unique, so a right-side duplicate run streams against one held left row
/// and no equal-key run ever needs buffering. NULL keys never match and are
/// skipped on either side. Correctness never depends on the ordering proof
/// being exploited for anything beyond emission order: the key comparison
/// itself decides every match.
pub(crate) struct MergeJoinExec {
    left: Box<dyn Executor>,
    right: Box<dyn Executor>,
    left_key: usize,
    right_key: usize,
    key_domain: NumericDomain,
    residual: Option<BoundExpr>,
    schema: Vec<ColumnMeta>,
    limits: OperatorLimits,
    current_left: Option<Row>,
    current_right: Option<Row>,
    left_exhausted: bool,
    right_exhausted: bool,
    last_left_key: Option<Value>,
    last_right_key: Option<Value>,
    examined: u64,
}

impl MergeJoinExec {
    pub(crate) fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        left_key: usize,
        right_key: usize,
        key_domain: NumericDomain,
        residual: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        Self {
            left,
            right,
            left_key,
            right_key,
            key_domain,
            residual,
            schema,
            limits: OperatorLimits::default(),
            current_left: None,
            current_right: None,
            left_exhausted: false,
            right_exhausted: false,
            last_left_key: None,
            last_right_key: None,
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Key ordering comparison for the merge in the join's numeric domain:
    /// values coerce to canonical domain form so a NUMBER column holding a
    /// Decimal compares exactly against one holding the same integer. The
    /// order must agree with the order-preserving encoded key order the
    /// scans physically arrive in — canonical encoding is value-ordered —
    /// and NULLs are filtered before comparison, never ordered here.
    fn key_ordering(&self, left: &Value, right: &Value) -> Result<std::cmp::Ordering, DbError> {
        domain_value_cmp(left, right, self.key_domain)
    }

    /// Advance the left input past NULL keys; NULL equality never matches.
    /// Every non-null key must be greater than or equal to its predecessor
    /// — the planner's ordering proof is load-bearing for correctness, so
    /// the merge verifies it row by row and fails loudly rather than
    /// completing a wrong merge. (Emission order in the proof-violating
    /// case is already wrong before detection, which is why the proof must
    /// be sound — this check exists to catch planner bugs in testing, not
    /// to excuse them.)
    fn next_valid_left(&mut self) -> Result<Option<Row>, DbError> {
        if self.left_exhausted {
            return Ok(None);
        }
        while let Some(row) = self.left.next_row()? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            if !row.values[self.left_key].is_null() {
                if let Some(previous) = self.last_left_key.replace(row.values[self.left_key].clone())
                    && self.key_ordering(&row.values[self.left_key], &previous)?
                        != std::cmp::Ordering::Greater
                {
                    // Strictly increasing: the unique-left proof means a
                    // duplicate key is as much a proof violation as a
                    // decreasing one — a repeated key would silently lose
                    // matches because its right run was already consumed.
                    return Err(DbError::Internal(
                        "merge join left input violated its ascending uniqueness proof".into(),
                    ));
                }
                return Ok(Some(row));
            }
        }
        self.left_exhausted = true;
        Ok(None)
    }

    fn next_valid_right(&mut self) -> Result<Option<Row>, DbError> {
        if self.right_exhausted {
            return Ok(None);
        }
        while let Some(row) = self.right.next_row()? {
            if !row.values[self.right_key].is_null() {
                if let Some(previous) = self.last_right_key.replace(row.values[self.right_key].clone())
                    && self.key_ordering(&row.values[self.right_key], &previous)?
                        == std::cmp::Ordering::Less
                {
                    return Err(DbError::Internal(
                        "merge join right input violated its ascending ordering proof".into(),
                    ));
                }
                return Ok(Some(row));
            }
        }
        self.right_exhausted = true;
        Ok(None)
    }

    fn combine(left: &Row, right: &Row) -> Row {
        let mut values = Vec::with_capacity(left.values.len() + right.values.len());
        values.extend(left.values.iter().cloned());
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn residual_matches(&self, combined: &Row) -> Result<bool, DbError> {
        match &self.residual {
            None => Ok(true),
            Some(residual) => Ok(residual.eval(combined, None)?.truthy() == Some(true)),
        }
    }
}

impl Executor for MergeJoinExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            // Invariant: neither held row is ever re-emitted. After a
            // suspension the right side has already advanced past the
            // emitted row, so every comparison involves fresh pairs only.
            if self.current_left.is_none() {
                self.current_left = self.next_valid_left()?;
                if self.current_left.is_none() {
                    return Ok(None);
                }
            }
            if self.current_right.is_none() {
                self.current_right = self.next_valid_right()?;
                if self.current_right.is_none() {
                    return Ok(None);
                }
            }
            let ordering = {
                let left = self.current_left.as_ref().expect("left");
                let right = self.current_right.as_ref().expect("right");
                self.key_ordering(&left.values[self.left_key], &right.values[self.right_key])?
            };
            match ordering {
                std::cmp::Ordering::Less => {
                    // Left key unmatched (unique-left proof: no later right
                    // row can match it once the right key passed it).
                    self.current_left = None;
                }
                std::cmp::Ordering::Greater => {
                    self.current_right = None;
                }
                std::cmp::Ordering::Equal => {
                    let left = self.current_left.as_ref().expect("left");
                    let right = self.current_right.as_ref().expect("right");
                    let combined = Self::combine(left, right);
                    // Whether emitted or residual-rejected, this right row
                    // never pairs with the current left again — advance
                    // past it before the next decision. Duplicate right
                    // keys then stream against the same unique left row.
                    self.current_right = self.next_valid_right()?;
                    if self.residual_matches(&combined)? {
                        return Ok(Some(combined));
                    }
                }
            }
        }
    }

    /// J3 count merge: counting emissions without pair construction.
    /// Unique-left multiplicity is one, so the count is exactly the number
    /// of right rows whose key some left row equals. Keys compare in the
    /// same integer order as row production; visibility is the inputs' own.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        if self.residual.is_some() {
            return Ok(None);
        }
        let mut total: u64 = 0;
        let mut left = self.next_valid_left()?;
        let mut right = self.next_valid_right()?;
        while let (Some(left_row), Some(right_row)) = (left.as_ref(), right.as_ref()) {
            match self.key_ordering(
                &left_row.values[self.left_key],
                &right_row.values[self.right_key],
            )? {
                std::cmp::Ordering::Less => {
                    left = self.next_valid_left()?;
                }
                std::cmp::Ordering::Greater => {
                    right = self.next_valid_right()?;
                }
                std::cmp::Ordering::Equal => {
                    total = total.checked_add(1).ok_or_else(|| {
                        DbError::TypeMismatch("integer arithmetic overflow".into())
                    })?;
                    right = self.next_valid_right()?;
                }
            }
        }
        self.left_exhausted = true;
        self.right_exhausted = true;
        Ok(Some(total))
    }
}

pub struct HashJoinExec {
    left: Box<dyn Executor>,
    right: Option<Box<dyn Executor>>,
    right_rows: Vec<Row>,
    hash_table: HashMap<u64, Vec<usize>>,
    probe_candidates: Vec<usize>,
    probe_index: usize,
    current_left: Option<Row>,
    left_width: usize,
    right_width: usize,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    key_domains: Vec<Option<NumericDomain>>,
    right_keys_coerced: Vec<Option<Vec<Value>>>,
    probe_key_values: Option<Vec<Value>>,
    residual: Option<BoundExpr>,
    join_type: JoinType,
    schema: Vec<ColumnMeta>,
    matched_right: Vec<bool>,
    current_left_matched: bool,
    emitted_left_null: bool,
    unmatched_right: VecDeque<Row>,
    initialized_right: bool,
    emitted_unmatched_right: bool,
    limits: OperatorLimits,
    examined: u64,
}

impl HashJoinExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        join_type: JoinType,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<BoundExpr>,
    ) -> Self {
        assert_eq!(left_keys.len(), right_keys.len());
        assert!(!left_keys.is_empty());
        let left_width = left.schema().len();
        let right_width = right.schema().len();
        // One comparison domain per key position, chosen once from the static
        // types of both inputs so hash build and probe always agree.
        let key_domains = left_keys
            .iter()
            .zip(&right_keys)
            .map(|(left_index, right_index)| {
                NumericDomain::join(
                    NumericDomain::for_type(&left.schema()[*left_index].data_type),
                    NumericDomain::for_type(&right.schema()[*right_index].data_type),
                )
            })
            .collect();
        let schema = left
            .schema()
            .iter()
            .chain(right.schema())
            .cloned()
            .collect();
        Self {
            left,
            right: Some(right),
            right_rows: Vec::new(),
            hash_table: HashMap::new(),
            probe_candidates: Vec::new(),
            probe_index: 0,
            current_left: None,
            left_width,
            right_width,
            left_keys,
            right_keys,
            key_domains,
            right_keys_coerced: Vec::new(),
            probe_key_values: None,
            residual,
            join_type,
            schema,
            matched_right: Vec::new(),
            current_left_matched: false,
            emitted_left_null: false,
            unmatched_right: VecDeque::new(),
            initialized_right: false,
            emitted_unmatched_right: false,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    /// Attach cancellation and a byte budget over the build side.
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize_right(&mut self) -> Result<(), DbError> {
        if self.initialized_right {
            return Ok(());
        }
        let Some(mut right) = self.right.take() else {
            return Ok(());
        };
        while let Some(row) = right.next_row()? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, &row, "hash join build")?;
            let row_index = self.right_rows.len();
            let key_values = self
                .right_keys
                .iter()
                .map(|index| row.values[*index].clone())
                .collect::<Vec<_>>();
            let coerced = coerce_key_row(&key_values, &self.key_domains)?;
            let has_null_key = coerced.iter().any(Value::is_null);
            if !has_null_key {
                let hash = hash_key_row(&coerced, &self.key_domains);
                self.hash_table.entry(hash).or_default().push(row_index);
            }
            self.right_keys_coerced
                .push((!has_null_key).then_some(coerced));
            self.right_rows.push(row);
        }
        self.matched_right = vec![false; self.right_rows.len()];
        self.initialized_right = true;
        Ok(())
    }

    fn combined(&self, left: &Row, right: &Row) -> Row {
        let mut values = left.values.clone();
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn padded_right_null(&self, left: &Row) -> Row {
        let mut values = left.values.clone();
        values.extend(std::iter::repeat_n(Value::Null, self.right_width));
        Row::new(values)
    }

    fn padded_left_null(&self, right: &Row) -> Row {
        let mut values = vec![Value::Null; self.left_width];
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn key_matches(&self, right_index: usize) -> bool {
        let Some(probe) = &self.probe_key_values else {
            return false;
        };
        let Some(Some(build)) = self.right_keys_coerced.get(right_index) else {
            return false;
        };
        key_rows_equal(probe, build, &self.key_domains)
    }

    fn residual_matches(&self, row: &Row) -> Result<bool, DbError> {
        match &self.residual {
            Some(predicate) => Ok(predicate.eval(row, None)?.truthy() == Some(true)),
            None => Ok(true),
        }
    }

    fn load_probe_candidates(&mut self, left: &Row) -> Result<(), DbError> {
        self.probe_candidates.clear();
        self.probe_index = 0;
        self.probe_key_values = None;
        let key_values = self
            .left_keys
            .iter()
            .map(|index| left.values[*index].clone())
            .collect::<Vec<_>>();
        let coerced = coerce_key_row(&key_values, &self.key_domains)?;
        if coerced.iter().any(Value::is_null) {
            return Ok(());
        }
        let hash = hash_key_row(&coerced, &self.key_domains);
        self.probe_key_values = Some(coerced);
        if let Some(candidates) = self.hash_table.get(&hash) {
            self.probe_candidates.extend(candidates.iter().copied());
        }
        Ok(())
    }
}

impl Executor for HashJoinExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        self.initialize_right()?;
        loop {
            if let Some(row) = self.unmatched_right.pop_front() {
                return Ok(Some(row));
            }
            if self.current_left.is_none() {
                self.current_left = self.left.next_row()?;
                self.probe_candidates.clear();
                self.probe_index = 0;
                self.current_left_matched = false;
                self.emitted_left_null = false;
                if let Some(left) = self.current_left.clone() {
                    self.load_probe_candidates(&left)?;
                } else {
                    if matches!(self.join_type, JoinType::Right | JoinType::Full) {
                        if self.emitted_unmatched_right {
                            return Ok(None);
                        }
                        self.emitted_unmatched_right = true;
                        for (index, right) in self.right_rows.iter().enumerate() {
                            if !self.matched_right[index] {
                                let padded = self.padded_left_null(right);
                                self.unmatched_right.push_back(padded);
                            }
                        }
                        continue;
                    }
                    return Ok(None);
                }
            }

            let left = self.current_left.clone().expect("current_left checked");
            if self.probe_index >= self.probe_candidates.len() {
                self.current_left = None;
                if matches!(self.join_type, JoinType::Left | JoinType::Full)
                    && !self.current_left_matched
                    && !self.emitted_left_null
                {
                    self.emitted_left_null = true;
                    return Ok(Some(self.padded_right_null(&left)));
                }
                continue;
            }

            let right_index = self.probe_candidates[self.probe_index];
            self.probe_index += 1;
            let right = &self.right_rows[right_index];
            if !self.key_matches(right_index) {
                // Hash collisions are expected for values whose canonical
                // numeric hash agrees even when SQL equality does not.
                continue;
            }
            let combined = self.combined(&left, right);
            if self.residual_matches(&combined)? {
                self.current_left_matched = true;
                self.matched_right[right_index] = true;
                return Ok(Some(combined));
            }
        }
    }
}

pub struct HashAggregateExec {
    input: Option<Box<dyn Executor>>,
    input_width: usize,
    group_exprs: Vec<BoundExpr>,
    key_domains: Vec<Option<NumericDomain>>,
    aggregates: Vec<AggregateSpec>,
    output_exprs: Vec<BoundExpr>,
    having: Option<BoundExpr>,
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
    initialized: bool,
    carry_input_row: bool,
    limits: OperatorLimits,
}

impl HashAggregateExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        input: Box<dyn Executor>,
        input_width: usize,
        group_exprs: Vec<BoundExpr>,
        aggregates: Vec<AggregateSpec>,
        output_exprs: Vec<BoundExpr>,
        having: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let key_domains = group_exprs
            .iter()
            .map(|expr| NumericDomain::for_type(&expr.data_type()))
            .collect();
        Self {
            input: Some(input),
            input_width,
            group_exprs,
            key_domains,
            aggregates,
            output_exprs,
            having,
            schema,
            rows: VecDeque::new(),
            initialized: false,
            carry_input_row: false,
            limits: OperatorLimits::default(),
        }
    }

    pub fn with_input_carry(mut self) -> Self {
        self.carry_input_row = true;
        self
    }

    /// Attach cancellation and a byte budget over the grouping workspace.
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize(&mut self) -> Result<(), DbError> {
        let Some(mut input) = self.input.take() else {
            return Ok(());
        };
        // Fast path: aggregation without GROUP BY has exactly one group, so
        // no key construction, coercion, hashing or lookup happens per row.
        if self.group_exprs.is_empty() {
            // J2 count sink: exactly one global COUNT(*) with no input-column
            // references anywhere downstream can take the operator's exact
            // count when it can prove one. The count replaces the drain
            // bit-for-bit — same visibility, same value, same empty-input
            // zero — only the discarded per-row work is skipped.
            let pure_count_star = self.aggregates.len() == 1
                && self.aggregates[0].func == AggregateFunc::Count
                && self.aggregates[0].arg.is_none()
                && !self.aggregates[0].distinct
                && self.having.is_none()
                && !self.carry_input_row
                && self
                    .output_exprs
                    .iter()
                    .all(|expr| matches!(expr, BoundExpr::AggregateRef(_)));
            if pure_count_star
                && let Some(count) = input.count_output_exact()?
            {
                let aggregate_values = vec![Value::Int64(count as i64)];
                let base_row = Row::new(vec![Value::Null; self.input_width]);
                let mut values = Vec::with_capacity(self.output_exprs.len());
                for expression in &self.output_exprs {
                    values.push(expression.eval(&base_row, Some(&aggregate_values))?);
                }
                self.rows.push_back(Row::new(values));
                self.initialized = true;
                return Ok(());
            }
            let mut row_count = 0usize;
            let mut states: Vec<AggState> = self.aggregates.iter().map(AggState::new).collect();
            let mut base_row = Row::new(vec![Value::Null; self.input_width]);
            let mut saw_row = false;
            // Drain pushes rows through the input — scans reuse one scratch
            // row for the whole scan — with accounting and state updates
            // identical to the pull loop: every consumed row accounted
            // exactly once, states see rows in the same scan order (P3.2).
            let aggregates = &self.aggregates;
            let limits = &mut self.limits;
            // Constant-space accounting (E5): the states vector and one
            // representative row are the entire retention — charged once —
            // while a billion streamed rows cost only cancellation polls.
            limits.charge_workspace((states.len() as u64) * 128, "hash aggregate")?;
            let mut representative_charged = false;
            input.drain(&mut |row| {
                row_count += 1;
                limits.poll_cancel(row_count as u64)?;
                if !saw_row {
                    // The single group's representative row is the first input
                    // row, exactly as the grouped path materializes it. The
                    // drain borrow ends with the callback, so this must clone.
                    base_row = row.clone();
                    if !representative_charged {
                        limits.charge_workspace(estimate_row_bytes(&base_row), "hash aggregate")?;
                        representative_charged = true;
                    }
                }
                saw_row = true;
                for (state, spec) in states.iter_mut().zip(aggregates) {
                    state.update(spec, row)?;
                }
                Ok(())
            })?;
            let _ = row_count;
            // Aggregate queries without GROUP BY always emit one row, even
            // for an empty input: COUNT(*) is zero, everything else NULL.
            let aggregate_values = states
                .iter()
                .map(AggState::finish)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(having) = &self.having
                && having.eval(&base_row, Some(&aggregate_values))?.truthy() != Some(true)
            {
                self.initialized = true;
                return Ok(());
            }
            {
                let mut values = Vec::with_capacity(self.output_exprs.len());
                for expression in &self.output_exprs {
                    values.push(expression.eval(&base_row, Some(&aggregate_values))?);
                }
                if self.carry_input_row {
                    values.extend(base_row.values);
                }
                self.rows.push_back(Row::new(values));
            }
            self.initialized = true;
            return Ok(());
        }
        // Retention mask: the representative row survives only for output and
        // HAVING evaluation, so positions neither references are stored as
        // NULL — same width (positional evaluation), no payload retention.
        let mut referenced: Vec<usize> = Vec::new();
        for expression in &self.output_exprs {
            collect_expr_columns(expression, &mut referenced);
        }
        if let Some(having) = &self.having {
            collect_expr_columns(having, &mut referenced);
        }
        let mut retention_mask = vec![false; self.input_width];
        // carry_input_row appends the entire representative row downstream,
        // so every position is live and masking would corrupt output.
        let mut mask_applicable = !self.carry_input_row;
        for index in &referenced {
            if *index < self.input_width {
                retention_mask[*index] = true;
            } else {
                mask_applicable = false;
            }
        }
        if retention_mask.iter().all(|kept| *kept) {
            mask_applicable = false;
        }
        let retention_mask = &retention_mask;
        let mask_row = |row: &Row| -> Row {
            if !mask_applicable {
                return row.clone();
            }
            Row::new(
                row.values
                    .iter()
                    .zip(retention_mask.iter())
                    .map(|(value, kept)| {
                        if *kept {
                            value.clone()
                        } else {
                            Value::Null
                        }
                    })
                    .collect(),
            )
        };

        let mut groups: Vec<(Vec<Value>, Row, Vec<AggState>)> = Vec::new();
        // Single exact-integer key specialization: typed map plus a separate
        // NULL slot, no per-row key vector, coercion or Value hashing (P3.2).
        let single_int_key = self.group_exprs.len() == 1
            && self.key_domains[0] == Some(NumericDomain::Int);
        let mut int_map: HashMap<i64, usize> = HashMap::new();
        let mut int_null_group: Option<usize> = None;
        let mut hash_table: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut row_count = 0usize;
        let group_exprs = &self.group_exprs;
        let key_domains = &self.key_domains;
        let aggregates = &self.aggregates;
        let limits = &mut self.limits;
        let mut key_scratch: Vec<Value> = Vec::with_capacity(group_exprs.len());
        // Per-group retention accounting (E5): rows streaming into existing
        // groups cost only a cancellation poll; memory charges happen exactly
        // when a new group's key + representative row + state vector is
        // retained. `charge_group` centralizes the estimate so every group
        // creation site below stays consistent.
        let charge_group = |limits: &mut OperatorLimits,
                            key: &[Value],
                            representative: &Row,
                            state_count: usize|
         -> Result<(), DbError> {
            let key_bytes = key.iter().map(|v| estimate_row_bytes(&Row::new(vec![v.clone()]))).sum::<u64>();
            limits.charge_workspace(
                key_bytes + estimate_row_bytes(representative) + (state_count as u64) * 128,
                "hash aggregate",
            )
        };
        input.drain(&mut |row| {
            row_count += 1;
            limits.poll_cancel(row_count as u64)?;
            let index = if single_int_key {
                let value = group_exprs[0].eval(row, None)?;
                let int_key = match value {
                    Value::Int64(key) => Some(key),
                    Value::Null => None,
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "comparison domain integer input got {other:?}"
                        )))
                    }
                };
                match int_key {
                    Some(key) => match int_map.get(&key) {
                        Some(index) => *index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            charge_group(limits, &[Value::Int64(key)], &representative, aggregates.len())?;
                            groups.push((
                                vec![Value::Int64(key)],
                                representative,
                                aggregates.iter().map(AggState::new).collect(),
                            ));
                            int_map.insert(key, index);
                            index
                        }
                    },
                    None => match int_null_group {
                        Some(index) => index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            charge_group(limits, &[Value::Null], &representative, aggregates.len())?;
                            groups.push((
                                vec![Value::Null],
                                representative,
                                aggregates.iter().map(AggState::new).collect(),
                            ));
                            int_null_group = Some(index);
                            index
                        }
                    },
                }
            } else {
                key_scratch.clear();
                for expression in group_exprs {
                    key_scratch.push(expression.eval(row, None)?);
                }
                let key = coerce_key_row(&key_scratch, key_domains)?;
                let hash = hash_key_row(&key, key_domains);
                let group_index = hash_table.get(&hash).and_then(|candidates| {
                    candidates.iter().copied().find(|index| {
                        groups
                            .get(*index)
                            .is_some_and(|(existing, _, _)| key_rows_equal(existing, &key, key_domains))
                    })
                });
                match group_index {
                    Some(index) => index,
                    None => {
                        let index = groups.len();
                        let representative = mask_row(row);
                        charge_group(limits, &key, &representative, aggregates.len())?;
                        groups.push((
                            key,
                            representative,
                            aggregates.iter().map(AggState::new).collect(),
                        ));
                        hash_table.entry(hash).or_default().push(index);
                        index
                    }
                }
            };
            let (_, _, states) = &mut groups[index];
            for (state, spec) in states.iter_mut().zip(aggregates) {
                state.update(spec, row)?;
            }
            Ok(())
        })?;

        if groups.is_empty() && self.group_exprs.is_empty() {
            // Aggregate queries without GROUP BY always emit one row, even for
            // an empty input. COUNT(*) is zero and all other aggregates NULL.
            let base = Row::new(vec![Value::Null; self.input_width]);
            groups.push((
                Vec::new(),
                base,
                self.aggregates.iter().map(AggState::new).collect(),
            ));
        }
        let _ = row_count;

        for (_, base_row, states) in groups {
            let aggregate_values = states
                .iter()
                .map(AggState::finish)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(having) = &self.having
                && having.eval(&base_row, Some(&aggregate_values))?.truthy() != Some(true)
            {
                continue;
            }
            let mut values = Vec::with_capacity(self.output_exprs.len());
            for expression in &self.output_exprs {
                values.push(expression.eval(&base_row, Some(&aggregate_values))?);
            }
            if self.carry_input_row {
                values.extend(base_row.values);
            }
            self.rows.push_back(Row::new(values));
        }
        self.initialized = true;
        Ok(())
    }
}

impl Executor for HashAggregateExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if !self.initialized {
            self.initialize()?;
        }
        Ok(self.rows.pop_front())
    }
}

#[derive(Debug)]
struct AggState {
    func: AggregateFunc,
    count: u64,
    sum: Value,
    extreme: Value,
    /// Bare-column input position when the aggregate argument is exactly a
    /// column reference (P3.2): values read without round-tripping the
    /// expression evaluator. Outer `None` means the aggregate has no
    /// argument (COUNT(*)); inner `None` means a generic expression input.
    input_column: Option<Option<usize>>,
    /// Specialized integer accumulation (P3.2): while every contribution
    /// is Int64 the running sum lives here as a bare i64, bit-identical to
    /// the generic pairwise left-fold because the generic path performs
    /// exactly the same checked additions in the same scan order —
    /// including the overflow error at the exact same row. On the first
    /// non-Int64 contribution the accumulator flushes into `sum` once and
    /// accumulation continues generically, again exactly as the generic
    /// path computes it. Invariant: at most one of `sum_int`/`sum` is
    /// active (`sum` non-null implies `sum_int` is None).
    sum_int: Option<i64>,
    distinct_seen: Vec<Value>,
    /// Hash buckets over `distinct_seen` indices (P3.2): membership probes
    /// recheck equality only inside one bucket instead of scanning every
    /// seen value, so DISTINCT aggregation is no longer quadratic in the
    /// distinct count. Equality semantics are exactly the linear scan's —
    /// the bucket is a lookup hint, never the decision.
    distinct_buckets: HashMap<u64, Vec<usize>>,
}

impl AggState {
    fn new(spec: &AggregateSpec) -> Self {
        let input_column = spec.arg.as_ref().map(|arg| match arg.as_ref() {
            BoundExpr::Column { index, .. } => Some(*index),
            _ => None,
        });
        Self {
            func: spec.func,
            count: 0,
            sum: Value::Null,
            extreme: Value::Null,
            input_column,
            sum_int: None,
            distinct_seen: Vec::new(),
            distinct_buckets: HashMap::new(),
        }
    }

    fn update(&mut self, spec: &AggregateSpec, row: &Row) -> Result<(), DbError> {
        // Bare-column inputs read the slot directly (P3.2) — same value the
        // evaluator would produce, without the dispatch. Small scalar clones
        // are memcpy-cheap; allocation-bearing values only clone where the
        // generic path requires ownership anyway.
        let value = match (self.input_column, &spec.arg) {
            (Some(Some(index)), Some(_)) => row.values.get(index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            })?,
            (_, Some(arg)) => arg.eval(row, None)?,
            (_, None) => Value::Int64(1),
        };
        if spec.distinct && spec.arg.is_some() {
            let domain = spec
                .arg
                .as_ref()
                .and_then(|arg| NumericDomain::for_type(&arg.data_type()));
            let identity = coerce_key_value(value.clone(), domain)?;
            use std::hash::Hasher;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            hash_key_position(&identity, domain, &mut hasher);
            let hash = hasher.finish();
            let bucket = self.distinct_buckets.entry(hash).or_default();
            if bucket
                .iter()
                .any(|index| key_position_eq(&self.distinct_seen[*index], &identity, domain))
            {
                return Ok(());
            }
            bucket.push(self.distinct_seen.len());
            self.distinct_seen.push(identity);
        }
        match self.func {
            AggregateFunc::Count => {
                if spec.arg.is_none() || !value.is_null() {
                    self.count += 1;
                }
            }
            AggregateFunc::Sum | AggregateFunc::Avg => {
                if !value.is_null() {
                    self.count += 1;
                    if self.sum.is_null()
                        && let Value::Int64(contribution) = value
                    {
                        // Integer fast path: checked addition in scan order,
                        // erroring at exactly the row the generic pairwise
                        // fold would.
                        let acc = self.sum_int.unwrap_or(0);
                        self.sum_int = Some(acc.checked_add(contribution).ok_or_else(|| {
                            DbError::TypeMismatch("integer arithmetic overflow".into())
                        })?);
                        return Ok(());
                    }
                    // First contribution, or a non-integer/mixed input: flush
                    // any integer accumulator into the generic sum exactly as
                    // the generic path would hold it, then fold generically.
                    if self.sum.is_null() {
                        self.sum = match self.sum_int.take() {
                            Some(acc) => {
                                numeric_binary(&Value::Int64(acc), &value, NumericOp::Add)?
                            }
                            None => value,
                        };
                    } else {
                        self.sum = numeric_binary(&self.sum, &value, NumericOp::Add)?;
                    }
                }
            }
            AggregateFunc::Min | AggregateFunc::Max => {
                if !value.is_null() {
                    if self.extreme.is_null() {
                        self.extreme = value;
                    } else {
                        let ordering = crate::expr::compare_sql_values(&value, &self.extreme)?;
                        let replace = match (self.func, ordering) {
                            (AggregateFunc::Min, Some(std::cmp::Ordering::Less)) => true,
                            (AggregateFunc::Max, Some(std::cmp::Ordering::Greater)) => true,
                            (_, None) => {
                                return Err(DbError::TypeMismatch(
                                    "cannot compare aggregate values".into(),
                                ));
                            }
                            _ => false,
                        };
                        if replace {
                            self.extreme = value;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(&self) -> Result<Value, DbError> {
        Ok(match self.func {
            AggregateFunc::Count => Value::Int64(self.count as i64),
            AggregateFunc::Sum => match self.sum_int {
                Some(acc) => Value::Int64(acc),
                None => self.sum.clone(),
            },
            AggregateFunc::Min | AggregateFunc::Max => self.extreme.clone(),
            AggregateFunc::Avg => {
                let sum = match self.sum_int {
                    Some(acc) => Value::Int64(acc),
                    None => self.sum.clone(),
                };
                if self.count == 0 || sum.is_null() {
                    Value::Null
                } else {
                    numeric_binary(
                        &sum,
                        &Value::Decimal(rust_decimal::Decimal::from(self.count)),
                        NumericOp::Div,
                    )?
                }
            }
        })
    }
}

#[cfg(test)]
mod merge_join_tests {
    use super::*;

    fn int_row(id: i64, payload: i64) -> Row {
        Row::new(vec![Value::Int64(id), Value::Int64(payload)])
    }

    fn null_key_row(payload: i64) -> Row {
        Row::new(vec![Value::Null, Value::Int64(payload)])
    }

    fn schema() -> Vec<ColumnMeta> {
        vec![
            ColumnMeta::new("k".to_string(), trixdb_core::DataType::Int64, true),
            ColumnMeta::new("v".to_string(), trixdb_core::DataType::Int64, true),
        ]
    }

    fn merge_exec(
        left_rows: Vec<Row>,
        right_rows: Vec<Row>,
    ) -> MergeJoinExec {
        let left: Box<dyn Executor> = Box::new(VecExec::new(schema(), left_rows));
        let right: Box<dyn Executor> = Box::new(VecExec::new(schema(), right_rows));
        MergeJoinExec::new(left, right, 0, 0, NumericDomain::Int, None, schema())
    }

    fn collect(mut exec: MergeJoinExec) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        while let Some(row) = exec.next_row().unwrap() {
            // combined: left k, left v, right k, right v — keys at 0 and 2.
            let left_key = match &row.values[0] {
                Value::Int64(v) => *v,
                other => panic!("left key {other:?}"),
            };
            let right_key = match &row.values[2] {
                Value::Int64(v) => *v,
                other => panic!("right key {other:?}"),
            };
            out.push((left_key, right_key));
        }
        out
    }

    #[test]
    fn merge_matches_exactly_the_intersection() {
        let left = vec![int_row(1, 10), int_row(3, 30), int_row(5, 50), int_row(7, 70)];
        let right = vec![int_row(2, 20), int_row(3, 31), int_row(5, 51), int_row(9, 90)];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(3, 3), (5, 5)]);
    }

    #[test]
    fn merge_streams_right_duplicates_against_unique_left() {
        let left = vec![int_row(1, 10), int_row(3, 30)];
        let right = vec![
            int_row(1, 100),
            int_row(1, 101),
            int_row(1, 102),
            int_row(3, 300),
        ];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(1, 1), (1, 1), (1, 1), (3, 3)]);
    }

    #[test]
    fn merge_skips_null_keys_on_both_sides() {
        let left = vec![null_key_row(1), int_row(2, 20), int_row(4, 40)];
        let right = vec![null_key_row(9), int_row(2, 21), int_row(3, 30)];
        let pairs = collect(merge_exec(left, right));
        assert_eq!(pairs, vec![(2, 2)]);
    }

    #[test]
    fn merge_empty_inputs_emit_nothing() {
        assert!(collect(merge_exec(vec![], vec![int_row(1, 1)])).is_empty());
        assert!(collect(merge_exec(vec![int_row(1, 1)], vec![])).is_empty());
        assert!(collect(merge_exec(vec![], vec![])).is_empty());
    }

    #[test]
    fn merge_disjoint_ranges_no_cross_emit() {
        let left = vec![int_row(1, 10), int_row(2, 20)];
        let right = vec![int_row(5, 50), int_row(6, 60)];
        assert!(collect(merge_exec(left, right)).is_empty());
        let left = vec![int_row(5, 50), int_row(6, 60)];
        let right = vec![int_row(1, 10), int_row(2, 20)];
        assert!(collect(merge_exec(left, right)).is_empty());
    }

    #[test]
    fn merge_count_matches_row_production() {
        let build = || {
            let left = vec![int_row(1, 10), int_row(3, 30), int_row(5, 50)];
            let right = vec![
                int_row(1, 100),
                int_row(1, 101),
                int_row(2, 200),
                int_row(3, 300),
                int_row(5, 500),
                int_row(5, 501),
                int_row(5, 502),
                int_row(7, 700),
            ];
            (left, right)
        };
        let (left, right) = build();
        let row_count = collect(merge_exec(left, right)).len() as u64;
        let (left, right) = build();
        let mut exec = merge_exec(left, right);
        let counted = exec.count_output_exact().unwrap();
        assert_eq!(counted, Some(row_count));
        assert_eq!(row_count, 6);
    }

    #[test]
    fn merge_count_empty_is_zero() {
        let mut exec = merge_exec(vec![int_row(1, 1)], vec![]);
        assert_eq!(exec.count_output_exact().unwrap(), Some(0));
    }

    #[test]
    fn merge_left_keys_must_advance_monotonically() {
        // Large interleaved gap walk: the smaller side advances each step.
        let left: Vec<Row> = (0..100i64).step_by(2).map(|k| int_row(k, k)).collect();
        let right: Vec<Row> = (0..100i64).step_by(3).map(|k| int_row(k, k)).collect();
        let pairs = collect(merge_exec(left, right));
        let expected: Vec<(i64, i64)> = (0..100i64)
            .filter(|k| k % 2 == 0 && k % 3 == 0)
            .map(|k| (k, k))
            .collect();
        assert_eq!(pairs, expected);
    }
}

