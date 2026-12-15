//! Filtering, projection, scalar subqueries, ROWNUM, coercion, and limit operators.


use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use crate::expr::BoundExpr;
use super::{Executor, OperatorLimits, RowBuf};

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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            // Rejection loops are unbounded work — a selective filter over a
            // large input must stay cancellable between matching rows.
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            if self.predicate.eval(out.as_row(), None)?.truthy() == Some(true) {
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.input.next_into(&mut self.scratch)? {
            return Ok(false);
        }
        let values = out.values_mut();
        values.clear();
        if let Some(indexes) = &self.direct_projection {
            values.reserve(indexes.len());
            let source = self.scratch.values_mut();
            for index in indexes {
                let Some(value) = source.get_mut(*index) else {
                    return Err(DbError::Internal(format!(
                        "row column index {index} out of bounds"
                    )));
                };
                values.push(std::mem::replace(value, Value::Null));
            }
            return Ok(true);
        }
        values.reserve(self.expressions.len());
        for expression in &self.expressions {
            values.push(expression.eval(self.scratch.as_row(), None)?);
        }
        if self.append_input_row {
            values.append(self.scratch.values_mut());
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
        // may reference one input position more than once.
        let direct = self.direct_projection.clone();
        let expressions = &self.expressions;
        let append_input_row = self.append_input_row;
        let width = self.schema.len();
        let mut projected = RowBuf::with_capacity(width);
        self.input.drain(&mut |row| {
            let values = projected.values_mut();
            values.clear();
            if let Some(indexes) = &direct {
                for index in indexes {
                    let Some(value) = row.values.get(*index) else {
                        return Err(DbError::Internal(format!(
                            "row column index {index} out of bounds"
                        )));
                    };
                    values.push(value.clone());
                }
            } else {
                for expression in expressions {
                    values.push(expression.eval(row, None)?);
                }
                if append_input_row {
                    values.extend(row.values.iter().cloned());
                }
            }
            sink(projected.as_row_mut())
        })
    }
}

/// Hash semi-join (or anti-join) for `EXISTS` / `IN` subqueries whose only
/// correlation is column equality: the inner side is read once into a set of
/// encoded keys instead of being re-queried for every outer row.
pub(crate) struct SemiJoinExec {
    input: Box<dyn Executor>,
    inner: Option<Box<dyn Executor>>,
    /// The values an outer row is looked up by: correlation columns in inner
    /// column order, then the `IN` needle if there is one.
    probes: Vec<BoundExpr>,
    /// Inner column type of each probe position; inner rows carry exactly
    /// these columns.
    types: Vec<DataType>,
    negated: bool,
    /// `IN`: the last probe position is the needle, where NULL means unknown
    /// rather than "no match".
    needle: bool,
    /// Per-row evaluation used for the first `eager` outer rows, so a short
    /// outer input never pays for reading the whole inner side, and if the set
    /// would exceed the memory budget.
    fallback: BoundExpr,
    eager: u64,
    set: Option<super::FxHashSet<Vec<u8>>>,
    set_has_null: bool,
    key: Vec<u8>,
    limits: OperatorLimits,
    examined: u64,
}

impl SemiJoinExec {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        input: Box<dyn Executor>,
        inner: Box<dyn Executor>,
        probes: Vec<BoundExpr>,
        types: Vec<DataType>,
        negated: bool,
        needle: bool,
        fallback: BoundExpr,
        eager: u64,
    ) -> Self {
        Self {
            input,
            inner: Some(inner),
            probes,
            types,
            negated,
            needle,
            fallback,
            eager,
            set: None,
            set_has_null: false,
            key: Vec::new(),
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Read the inner side. Leaves `set` unset when it does not fit the
    /// budget.
    fn build(&mut self) -> Result<(), DbError> {
        let Some(mut inner) = self.inner.take() else {
            return Ok(());
        };
        let mut set = super::FxHashSet::default();
        let mut row = RowBuf::with_capacity(self.types.len());
        let mut charged = 0u64;
        let mut read = 0u64;
        while inner.next_into(&mut row)? {
            read += 1;
            self.limits.poll_cancel(read)?;
            self.key.clear();
            let mut has_null = false;
            for (position, (value, data_type)) in
                row.values().iter().zip(&self.types).enumerate()
            {
                if value.is_null() {
                    has_null = true;
                    if self.needle && position + 1 == self.types.len() {
                        self.set_has_null = true;
                    }
                    break;
                }
                let value = trixdb_storage::key_codec::canonical_key_value(data_type, value)?;
                trixdb_storage::key_codec::encode_composite_key_into(
                    std::slice::from_ref(&value),
                    &[],
                    &mut self.key,
                );
            }
            if has_null {
                continue;
            }
            if !set.contains(&self.key) {
                let bytes = 48 + self.key.len() as u64;
                if self.limits.charge_workspace(bytes, "semi-join").is_err() {
                    self.limits.release_workspace(charged + bytes);
                    return Ok(());
                }
                charged += bytes;
                set.insert(self.key.clone());
            }
        }
        self.set = Some(set);
        Ok(())
    }

    /// Whether the set lookup accepts `row`.
    fn probe(&mut self, row: &Row) -> Result<bool, DbError> {
        let Some(set) = &self.set else {
            return Ok(false);
        };
        // `NOT IN` over an empty set is true even for a NULL needle.
        if set.is_empty() && !self.set_has_null {
            return Ok(self.negated);
        }
        self.key.clear();
        let mut unknown = false;
        let mut matchable = true;
        for (position, (probe, data_type)) in self.probes.iter().zip(&self.types).enumerate() {
            let value = probe.eval_ref(row, None)?;
            if value.is_null() {
                unknown = self.needle && position + 1 == self.types.len();
                matchable = false;
                break;
            }
            match crate::rowstore::convert_probe_value(&value, data_type) {
                Some(value) => trixdb_storage::key_codec::encode_composite_key_into(
                    std::slice::from_ref(&value),
                    &[],
                    &mut self.key,
                ),
                None => {
                    matchable = false;
                    break;
                }
            }
        }
        let found = matchable && set.contains(&self.key);
        Ok(match (found, self.negated) {
            (true, negated) => !negated,
            (false, false) => false,
            // `NOT IN` is only true when no comparison is unknown.
            (false, true) => !unknown && !self.set_has_null,
        })
    }
}

impl Executor for SemiJoinExec {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            if self.set.is_none() && self.inner.is_some() && self.examined > self.eager {
                self.build()?;
            }
            let accepted = if self.set.is_some() {
                self.probe(out.as_row())?
            } else {
                self.fallback.eval(out.as_row(), None)?.truthy() == Some(true)
            };
            if accepted {
                return Ok(true);
            }
        }
        Ok(false)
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
    /// The rights stored functions this statement calls run under.
    pub(crate) rights: std::sync::Arc<crate::rights::RightsContext>,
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
    /// `IN` evaluation: collect every row instead of requiring at most one.
    pub list: bool,
    /// Precomputed AST column-usage analysis so fallback re-planning never
    /// re-walks the subquery AST per outer row.
    pub(crate) column_usage: crate::planner::QueryColumnUsage,
    /// Precompiled value-independent plan for simple single-table correlated
    /// or uncorrelated subqueries (zero AST re-analysis or re-planning per row).
    pub(crate) simple_plan: Option<std::sync::Arc<crate::simple_plan::SimpleSelectPlan>>,
    /// A stored function call: the qualified routine name. `query` then
    /// selects the call's arguments, and `data_type` is the return type.
    pub routine: Option<String>,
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
    lists: Vec<std::sync::Mutex<Option<std::sync::Arc<Vec<Value>>>>>,
}

impl ScalarSubqueryEvaluator {
    pub fn new(specs: Vec<ScalarSubquerySpec>, runtime: ScalarSubqueryRuntime) -> Self {
        let cache = specs.iter().map(|_| std::sync::Mutex::new(None)).collect();
        let lists = specs.iter().map(|_| std::sync::Mutex::new(None)).collect();
        Self {
            lists,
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

    /// The single-column result of an `IN` subquery for the current row.
    pub fn eval_list(&self, slot: usize, row: &Row) -> Result<std::sync::Arc<Vec<Value>>, DbError> {
        let spec = self
            .specs
            .get(slot)
            .filter(|spec| spec.list)
            .ok_or_else(|| DbError::Internal(format!("IN subquery slot {slot} is invalid")))?;
        if !spec.correlated
            && let Some(values) = &*self.lists[slot].lock().unwrap()
        {
            return Ok(values.clone());
        }
        let values = std::sync::Arc::new(self.collect_list(spec, row)?);
        if !spec.correlated {
            *self.lists[slot].lock().unwrap() = Some(values.clone());
        }
        Ok(values)
    }

    fn collect_list(&self, spec: &ScalarSubquerySpec, row: &Row) -> Result<Vec<Value>, DbError> {
        self.runtime.cancel.check()?;
        let mut txn_guard = self.txn.lock().unwrap();
        if txn_guard.is_none() {
            *txn_guard = Some(self.runtime.storage.begin()?);
        }
        let txn = txn_guard.as_ref().unwrap();
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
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
            outer_used_out: None,
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: Some(std::sync::Arc::clone(&self.runtime.rights)),
        };
        let planned =
            crate::planner::plan_query_with_column_usage(&spec.query, &ctx, &spec.column_usage)?;
        let mut limits = crate::executor::OperatorLimits::new(
            self.runtime.cancel.clone(),
            self.runtime.config.operator_budget_bytes,
        );
        let mut exec = planned.exec;
        let mut values = Vec::new();
        while let Some(row) = exec.next_row()? {
            limits.poll_cancel(values.len() as u64)?;
            limits.charge_workspace(crate::executor::estimate_row_bytes(&row), "IN subquery")?;
            values.push(row.values.into_iter().next().unwrap_or(Value::Null));
        }
        Ok(values)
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
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: Some(std::sync::Arc::clone(&self.runtime.rights)),
        };
        let planned =
            crate::planner::plan_query_with_column_usage(&spec.query, &ctx, &spec.column_usage)?;
        let mut exec = planned.exec;
        let first = exec.next_row()?;
        if let Some(routine) = &spec.routine {
            let args = if crate::routine::has_no_args(&spec.query) {
                Vec::new()
            } else {
                first.map(|row| row.values).unwrap_or_default()
            };
            let value = crate::routine::call_function(&self.runtime, txn, routine, args)?;
            return crate::values::coerce_value(value, &spec.data_type);
        }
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if self.remaining == 0 {
            return Ok(false);
        }
        while self.offset > 0 {
            self.offset -= 1;
            if !self.input.next_into(out)? {
                self.remaining = 0;
                return Ok(false);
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            pad_to(out.values_mut(), self.schema.len() - 1);
            out.values_mut().push(Value::Int64(self.next));
            if self.predicate.eval(out.as_row(), None)?.truthy() == Some(true) {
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
        Self { input, targets, schema }
    }

    fn coerce(value: &Value, target: &DataType) -> Result<Value, DbError> {
        match (value, target) {
            (Value::Null, _) => Ok(Value::Null),
            (Value::Int64(v), DataType::Decimal { .. }) => {
                Ok(Value::Decimal(trixdb_core::Decimal::from(*v)))
            }
            (Value::Int64(v), DataType::Float64) => Ok(Value::Float64(*v as f64)),
            (Value::Decimal(v), DataType::Float64) => Ok(Value::Float64(
                v.to_f64(),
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

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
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

/// Acquires `FOR UPDATE` / `FOR SHARE` row locks on every row yielded by a
/// single-table scan/filter subtree before passing rows up to projection/sort.
pub struct ForUpdateExec {
    inner: Box<dyn Executor>,
    schema: Vec<ColumnMeta>,
    loc_tracker: std::sync::Arc<std::sync::Mutex<Option<crate::rowstore::RowLocation>>>,
    storage: trixdb_storage::Storage,
    lock_handle: trixdb_storage::TxnLockHandle,
    mode: trixdb_storage::LockMode,
    wait: trixdb_storage::LockWait,
    snapshot_seq: u64,
    retry_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    own_write_keys: std::sync::Arc<std::collections::HashSet<(u64, Vec<u8>)>>,
}

impl ForUpdateExec {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        inner: Box<dyn Executor>,
        loc_tracker: std::sync::Arc<std::sync::Mutex<Option<crate::rowstore::RowLocation>>>,
        storage: trixdb_storage::Storage,
        lock_handle: trixdb_storage::TxnLockHandle,
        mode: trixdb_storage::LockMode,
        wait: trixdb_storage::LockWait,
        snapshot_seq: u64,
        retry_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        own_write_keys: std::sync::Arc<std::collections::HashSet<(u64, Vec<u8>)>>,
    ) -> Self {
        let schema = inner.schema().to_vec();
        Self {
            inner,
            schema,
            loc_tracker,
            storage,
            lock_handle,
            mode,
            wait,
            snapshot_seq,
            retry_flag,
            own_write_keys,
        }
    }
}

impl Executor for ForUpdateExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if !self.inner.next_into(out)? {
                return Ok(false);
            }
            let loc = self
                .loc_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .ok_or_else(|| {
                    DbError::Internal("FOR UPDATE missing underlying base row location".into())
                })?;
            let (partition, row_key, prior_raw) = loc;
            let acquired = self.lock_handle.lock_key(
                (partition, row_key.clone()),
                self.mode,
                self.wait,
            )?;
            if !acquired {
                // SKIP LOCKED skipped this row cleanly.
                continue;
            }
            if matches!(self.wait, trixdb_storage::LockWait::Wait(_))
                && self.storage.current_seq() > self.snapshot_seq
                && !self.own_write_keys.contains(&(partition, row_key.clone()))
            {
                let (cur_seq, cur_raw) = self.storage.committed_get(partition, &row_key)?;
                if cur_seq > self.snapshot_seq && cur_raw.as_ref() != Some(&prior_raw) {
                    if let Some(flag) = &self.retry_flag {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                    return Err(DbError::SerializationConflict);
                }
            }
            return Ok(true);
        }
    }
}
