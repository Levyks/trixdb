//! Sort, distinct, and set-operation execution operators.

use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Decimal, Domain, Row, Value};

use crate::spill::{SpillFile, SpillReader, SpillScope, SpillWriter, encoded_record_size};
use crate::volcano::{
    Executor, FxHashMap, KeyDomain, OperatorLimits, RowBuf, coerce_key_row, coerce_key_row_into,
    compare_keys_for_sort, estimate_row_bytes, hash_key_row, key_domains_for_types, key_rows_equal,
    sort_domain,
};
use trixdb_ir::spec::{FetchCount, FetchWindow};

/// The distinct rows seen so far, compared as `DISTINCT` compares them.
pub struct DistinctRows {
    keys: Vec<Vec<Value>>,
    buckets: FxHashMap<u64, Vec<usize>>,
    domains: Vec<KeyDomain>,
}

impl DistinctRows {
    pub fn new(columns: &[ColumnMeta]) -> Self {
        Self {
            keys: Vec::new(),
            buckets: FxHashMap::default(),
            domains: key_domains_for_types(columns.iter().map(|column| &column.data_type)),
        }
    }

    /// Whether `row` is new.
    pub fn insert(&mut self, row: &[Value]) -> Result<bool, DbError> {
        let key = coerce_key_row(row, &self.domains)?;
        let bucket = self
            .buckets
            .entry(hash_key_row(&key, &self.domains))
            .or_default();
        if bucket
            .iter()
            .any(|index| key_rows_equal(&self.keys[*index], &key, &self.domains))
        {
            return Ok(false);
        }
        bucket.push(self.keys.len());
        self.keys.push(key);
        Ok(true)
    }
}

pub struct DistinctExec {
    input: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    seen_keys: Vec<Vec<Value>>,
    /// The current row's coerced key, kept across rows.
    key_scratch: Vec<Value>,
    seen_buckets: FxHashMap<u64, Vec<usize>>,
    key_domains: Vec<KeyDomain>,
    distinct_width: Option<usize>,
    limits: OperatorLimits,
    examined: u64,
    spill_initialized: bool,
    spill_merge: Option<SpillMerge>,
    spill_keys: Vec<SortKey>,
    spill_domains: Vec<Option<Domain>>,
    spill_width: usize,
    spill_last: Option<Vec<Value>>,
    pending: VecDeque<Row>,
}

impl DistinctExec {
    pub fn new(input: Box<dyn Executor>) -> Self {
        let schema = input.schema().to_vec();
        let key_domains = key_domains_for_types(schema.iter().map(|c| &c.data_type));
        Self {
            input: Some(input),
            schema,
            seen_keys: Vec::new(),
            key_scratch: Vec::new(),
            seen_buckets: FxHashMap::default(),
            key_domains,
            distinct_width: None,
            limits: OperatorLimits::default(),
            examined: 0,
            spill_initialized: false,
            spill_merge: None,
            spill_keys: Vec::new(),
            spill_domains: Vec::new(),
            spill_width: 0,
            spill_last: None,
            pending: VecDeque::new(),
        }
    }

    pub fn new_with_width(input: Box<dyn Executor>, width: usize) -> Self {
        let schema = input.schema().to_vec();
        let key_domains = key_domains_for_types(schema.iter().map(|c| &c.data_type));
        Self {
            input: Some(input),
            schema,
            seen_keys: Vec::new(),
            key_scratch: Vec::new(),
            seen_buckets: FxHashMap::default(),
            key_domains,
            distinct_width: Some(width),
            limits: OperatorLimits::default(),
            examined: 0,
            spill_initialized: false,
            spill_merge: None,
            spill_keys: Vec::new(),
            spill_domains: Vec::new(),
            spill_width: 0,
            spill_last: None,
            pending: VecDeque::new(),
        }
    }

    /// Attach cancellation and a byte budget over the dedup workspace.
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize_spilled(&mut self) -> Result<(), DbError> {
        let scope = Arc::clone(
            self.limits
                .spill_scope()
                .expect("caller checked spill scope"),
        );
        let width = self
            .distinct_width
            .unwrap_or(self.schema.len())
            .min(self.schema.len());
        let keys: Vec<SortKey> = (0..width)
            .map(|index| SortKey {
                expr: trixdb_ir::expr::BoundExpr::column(
                    index,
                    self.schema[index].data_type.clone(),
                    String::new(),
                ),
                desc: false,
                nulls_first: true,
            })
            .collect();
        let domains: Vec<Option<Domain>> = keys
            .iter()
            .map(|key| sort_domain(&key.expr.data_type()))
            .collect();
        let budget = self.limits.budget_bytes;
        let mut input = self.input.take().expect("distinct input not initialized");
        let mut rows: Vec<Row> = Vec::new();
        let mut runs: Vec<SpillRun> = Vec::new();
        let mut spilled = false;
        let mut buf = RowBuf::with_capacity(self.schema.len());
        while input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let row_bytes = estimate_row_bytes(buf.as_row());
            if !rows.is_empty() && self.limits.charged_bytes().saturating_add(row_bytes) > budget {
                flush_distinct_rows(
                    &scope,
                    &mut rows,
                    &mut runs,
                    &keys,
                    &domains,
                    &mut self.limits,
                )?;
                spilled = true;
            }
            if rows.is_empty() && row_bytes > budget {
                let row = buf.take_row();
                let mut writer = SpillRunWriter::new(Arc::clone(&scope));
                self.limits.cancel.check()?;
                writer.push(&row)?;
                runs.push(SpillRun {
                    files: writer.finish()?,
                });
                spilled = true;
                continue;
            }
            self.limits.charge_workspace(row_bytes, "distinct")?;
            rows.push(buf.take_row());
        }
        if !spilled {
            for row in &rows {
                self.limits.release_workspace(estimate_row_bytes(row));
            }
            let width = self.distinct_width.unwrap_or(self.schema.len());
            for row in rows {
                let domains = &self.key_domains[..width];
                let key = coerce_key_row(&row.values[..width], domains)?;
                let hash = hash_key_row(&key, domains);
                let duplicate = self.seen_buckets.get(&hash).is_some_and(|bucket| {
                    bucket
                        .iter()
                        .any(|&idx| key_rows_equal(&self.seen_keys[idx], &key, domains))
                });
                if duplicate {
                    continue;
                }
                let retained = estimate_row_bytes(&row)
                    + key
                        .iter()
                        .map(|value| estimate_row_bytes(&Row::new(vec![value.clone()])))
                        .sum::<u64>();
                self.limits.charge_workspace(retained, "distinct")?;
                let idx = self.seen_keys.len();
                self.seen_keys.push(key);
                self.seen_buckets.entry(hash).or_default().push(idx);
                self.pending.push_back(row);
            }
            return Ok(());
        }
        flush_distinct_rows(
            &scope,
            &mut rows,
            &mut runs,
            &keys,
            &domains,
            &mut self.limits,
        )?;
        if runs.is_empty() {
            return Ok(());
        }
        let runs = compact_spill_runs(
            Arc::clone(&scope),
            runs,
            self.schema.len(),
            &keys,
            &domains,
            &self.limits.cancel,
        )?;
        self.spill_keys = keys;
        self.spill_domains = domains;
        self.spill_width = width;
        self.spill_last = None;
        self.spill_merge = Some(SpillMerge::new(runs, self.schema.len())?);
        Ok(())
    }
}

impl Executor for DistinctExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.spill_initialized && self.limits.spill_scope().is_some() {
            self.initialize_spilled()?;
            self.spill_initialized = true;
        }
        while self.spill_merge.is_some() {
            let next = {
                let merge = self.spill_merge.as_mut().expect("checked above");
                merge.next_row(&self.spill_keys, &self.spill_domains)
            };
            match next {
                Ok(Some(row)) => {
                    self.limits.cancel.check()?;
                    let domains = &self.key_domains[..self.spill_width];
                    let key = coerce_key_row(&row.values[..self.spill_width], domains)?;
                    if self
                        .spill_last
                        .as_ref()
                        .is_some_and(|last| key_rows_equal(last, &key, domains))
                    {
                        continue;
                    }
                    self.spill_last = Some(key);
                    *out.values_mut() = row.values;
                    return Ok(true);
                }
                Ok(None) => {
                    self.spill_merge = None;
                    return Ok(false);
                }
                Err(error) => {
                    self.spill_merge = None;
                    return Err(error);
                }
            }
        }
        if let Some(row) = self.pending.pop_front() {
            *out.values_mut() = row.values;
            return Ok(true);
        }
        while let Some(input) = self.input.as_mut()
            && input.next_into(out)?
        {
            self.examined += 1;
            // E5: input rows are work, not workspace — poll cancellation per
            // row but charge memory only when a previously-unseen key is
            // retained. Duplicate rows cost nothing but the probe.
            self.limits.poll_cancel(self.examined)?;
            let width = self.distinct_width.unwrap_or(out.values().len());
            let domains = &self.key_domains[..width];
            coerce_key_row_into(&out.values()[..width], domains, &mut self.key_scratch)?;
            let key = &self.key_scratch;
            let hash = hash_key_row(key, domains);
            let duplicate = self.seen_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.seen_keys[idx], key, domains))
            });
            if !duplicate {
                let retained = estimate_row_bytes(out.as_row())
                    + key
                        .iter()
                        .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                        .sum::<u64>();
                self.limits.charge_workspace(retained, "distinct")?;
                let idx = self.seen_keys.len();
                self.seen_keys.push(key.clone());
                self.seen_buckets.entry(hash).or_default().push(idx);
                return Ok(true);
            }
        }
        Ok(false)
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

/// Binary set operation. Without `ALL` duplicates collapse on both sides before
/// membership is tested; with it each right row answers for one left row. NULL keys compare equal to NULL keys (the same
/// key-equality rules as DISTINCT, shared through `coerce_key_row` /
/// `key_rows_equal`). The right side is materialized once as a key set; the
/// left streams with dedupe tracking — memory is bounded by the distinct
/// keys of both sides, charged to the operator budget.
pub struct SetOpExec {
    kind: SetOpKind,
    /// Rows count as often as they occur.
    all: bool,
    left: Option<Box<dyn Executor>>,
    right: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    right_keys: Vec<Vec<Value>>,
    /// How many right rows with each key no left row has met yet.
    right_left_over: Vec<u64>,
    right_buckets: FxHashMap<u64, Vec<usize>>,
    seen_left: Vec<Vec<Value>>,
    left_buckets: FxHashMap<u64, Vec<usize>>,
    key_domains: Vec<KeyDomain>,
    right_done: bool,
    limits: OperatorLimits,
    examined: u64,
}

impl SetOpExec {
    pub fn new(
        kind: SetOpKind,
        all: bool,
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let key_domains = key_domains_for_types(schema.iter().map(|c| &c.data_type));
        Self {
            kind,
            all,
            left: Some(left),
            right: Some(right),
            schema,
            right_keys: Vec::new(),
            right_left_over: Vec::new(),
            right_buckets: FxHashMap::default(),
            seen_left: Vec::new(),
            left_buckets: FxHashMap::default(),
            key_domains,
            right_done: false,
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn right_position(&self, hash: u64, key: &[Value]) -> Option<usize> {
        self.right_buckets.get(&hash).and_then(|bucket| {
            bucket
                .iter()
                .copied()
                .find(|index| key_rows_equal(&self.right_keys[*index], key, &self.key_domains))
        })
    }

    fn drain_right(&mut self) -> Result<(), DbError> {
        let Some(mut right) = self.right.take() else {
            return Ok(());
        };
        let mut right_buf = RowBuf::with_capacity(right.schema().len());
        while right.next_into(&mut right_buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(right_buf.values(), &self.key_domains)?;
            let hash = hash_key_row(&key, &self.key_domains);
            let known = self.right_position(hash, &key);
            if let Some(index) = known {
                self.right_left_over[index] += 1;
            } else {
                let retained: u64 = key
                    .iter()
                    .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                    .sum();
                self.limits.charge_workspace(retained, "set operation")?;
                let idx = self.right_keys.len();
                self.right_keys.push(key);
                self.right_left_over.push(1);
                self.right_buckets.entry(hash).or_default().push(idx);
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.right_done {
            self.drain_right()?;
        }
        let Some(mut left) = self.left.take() else {
            return Ok(false);
        };
        let found = self.next_from(&mut *left, out);
        self.left = Some(left);
        found
    }
}

impl SetOpExec {
    fn next_from(&mut self, left: &mut dyn Executor, out: &mut RowBuf) -> Result<bool, DbError> {
        while left.next_into(out)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(out.values(), &self.key_domains)?;
            let hash = hash_key_row(&key, &self.key_domains);
            if self.all {
                let matched = self
                    .right_position(hash, &key)
                    .filter(|index| self.right_left_over[*index] > 0);
                if let Some(index) = matched {
                    self.right_left_over[index] -= 1;
                }
                if matched.is_some() == matches!(self.kind, SetOpKind::Intersect) {
                    return Ok(true);
                }
                continue;
            }
            if self.left_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.seen_left[idx], &key, &self.key_domains))
            }) {
                continue;
            }
            let member = self.right_position(hash, &key).is_some();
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
                let idx = self.seen_left.len();
                self.seen_left.push(key);
                self.left_buckets.entry(hash).or_default().push(idx);
                return Ok(true);
            }
            // Non-emitted rows still count as seen for dedupe: Oracle's
            // distinct semantics are about the key, not the emission.
            let idx = self.seen_left.len();
            self.seen_left.push(key);
            self.left_buckets.entry(hash).or_default().push(idx);
        }
        Ok(false)
    }
}

use trixdb_ir::expr::SortKey;

pub struct SortExec {
    window: Option<FetchWindow>,
    /// Only the first `top` rows of the sorted result are consumed.
    top: Option<usize>,
    input: Option<Box<dyn Executor>>,
    keys: Vec<SortKey>,
    /// Each key's comparison domain, resolved once.
    domains: Vec<Option<Domain>>,
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
    initialized: bool,
    carry_input_row: bool,
    limits: OperatorLimits,
    examined: u64,
    spilled: Option<SpillMerge>,
    spilled_limit: Option<SpillOutputLimit>,
}

impl SortExec {
    pub fn new(input: Box<dyn Executor>, keys: Vec<SortKey>) -> Self {
        let schema = input.schema().to_vec();
        let domains = keys
            .iter()
            .map(|key| sort_domain(&key.expr.data_type()))
            .collect();
        Self {
            window: None,
            top: None,
            input: Some(input),
            keys,
            domains,
            schema,
            rows: VecDeque::new(),
            initialized: false,
            carry_input_row: false,
            limits: OperatorLimits::default(),
            examined: 0,
            spilled: None,
            spilled_limit: None,
        }
    }

    pub fn with_window(mut self, window: Option<FetchWindow>) -> Self {
        self.window = window;
        self
    }

    /// Keep only the first `top` rows in sort order, in O(`top`) memory.
    pub fn with_top(mut self, top: Option<u64>) -> Self {
        self.top = top.map(|top| usize::try_from(top).unwrap_or(usize::MAX));
        self
    }

    /// Stable sort, so rows with equal keys keep their arrival order.
    fn sort_rows(&self, rows: &mut [Row]) -> Result<(), DbError> {
        let mut error = None;
        rows.sort_by(|a, b| {
            if error.is_some() {
                return std::cmp::Ordering::Equal;
            }
            compare_rows_for_sort(a, b, &self.keys, &self.domains).unwrap_or_else(|err| {
                error = Some(err);
                std::cmp::Ordering::Equal
            })
        });
        error.map_or(Ok(()), Err)
    }

    /// Bounded top-N: buffer up to twice `top` rows, then sort and drop the
    /// tail. Once a full `top` is held, a row not strictly before the last of
    /// them can never be emitted and is not even copied.
    fn initialize_top(&mut self, mut input: Box<dyn Executor>, top: usize) -> Result<(), DbError> {
        let batch = top.saturating_mul(2).max(64);
        let mut rows: Vec<Row> = Vec::new();
        let mut bounded = false;
        let mut buf = RowBuf::with_capacity(self.schema.len());
        // Rows cut from the kept set give their values to the rows that
        // replace them, so their text is reused.
        let mut spare: Vec<Vec<Value>> = Vec::new();
        while top > 0 && input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            if bounded
                && compare_rows_for_sort(buf.as_row(), &rows[top - 1], &self.keys, &self.domains)?
                    != std::cmp::Ordering::Less
            {
                continue;
            }
            self.limits
                .charge_workspace(estimate_row_bytes(buf.as_row()), "sort")?;
            rows.push(buf.take_row());
            if let Some(values) = spare.pop() {
                *buf.values_mut() = values;
            }
            if rows.len() >= batch {
                self.sort_rows(&mut rows)?;
                for dropped in rows.drain(top..) {
                    self.limits.release_workspace(estimate_row_bytes(&dropped));
                    spare.push(dropped.values);
                }
                bounded = true;
            }
        }
        self.sort_rows(&mut rows)?;
        rows.truncate(top);
        self.rows = rows.into();
        self.initialized = true;
        Ok(())
    }

    fn apply_window(&self, rows: &mut Vec<Row>, window: FetchWindow) -> Result<(), DbError> {
        let total = rows.len();
        let count = match window.count {
            FetchCount::Rows(count) => usize::try_from(count).unwrap_or(usize::MAX),
            // Oracle rounds the share of all rows up.
            FetchCount::Percent(percent) => (Decimal::from(total as u64) * percent
                / Decimal::from(100))
            .ceil()
            .to_string()
            .parse()
            .unwrap_or(total),
        };
        let start = usize::try_from(window.offset).map_or(total, |o| o.min(total));
        let mut end = start.saturating_add(count).min(total);
        if window.ties && !self.keys.is_empty() && end > start {
            while end < total
                && compare_rows_for_sort(&rows[end - 1], &rows[end], &self.keys, &self.domains)?
                    == std::cmp::Ordering::Equal
            {
                end += 1;
            }
        }
        rows.truncate(end);
        rows.drain(..start);
        Ok(())
    }

    pub fn with_input_carry(mut self) -> Self {
        self.carry_input_row = true;
        self
    }

    /// Attach cancellation and a byte budget over the materialized input.
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize(&mut self) -> Result<(), DbError> {
        let Some(input) = self.input.take() else {
            return Ok(());
        };
        if self.limits.spill_scope().is_some() {
            return self.initialize_spilled(input);
        }
        if let Some(top) = self.top
            && self.window.is_none()
        {
            return self.initialize_top(input, top);
        }
        self.initialize_in_memory(input)
    }

    fn initialize_in_memory(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
        let mut rows: Vec<Row> = Vec::new();
        let mut input_sorted = true;
        let mut buf = RowBuf::with_capacity(self.schema.len());
        while input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, buf.as_row(), "sort")?;
            if input_sorted
                && let Some(previous) = rows.last()
                && compare_rows_for_sort(previous, buf.as_row(), &self.keys, &self.domains)?
                    == std::cmp::Ordering::Greater
            {
                input_sorted = false;
            }
            rows.push(buf.take_row());
        }
        if !input_sorted {
            self.sort_rows(&mut rows)?;
        }
        if let Some(window) = self.window {
            self.apply_window(&mut rows, window)?;
        }
        self.rows = rows.into();
        self.initialized = true;
        Ok(())
    }

    fn flush_spill_rows(
        &mut self,
        rows: &mut Vec<Row>,
        runs: &mut Vec<SpillRun>,
        scope: &Arc<SpillScope>,
    ) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.sort_rows(rows)?;
        let mut writer = SpillRunWriter::new(Arc::clone(scope));
        for row in rows.iter() {
            self.limits.cancel.check()?;
            writer.push(row)?;
        }
        runs.push(SpillRun {
            files: writer.finish()?,
        });
        for row in rows.iter() {
            self.limits.release_workspace(estimate_row_bytes(row));
        }
        rows.clear();
        Ok(())
    }

    fn initialize_spilled(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
        let scope = Arc::clone(
            self.limits
                .spill_scope()
                .expect("caller checked spill scope"),
        );
        let budget = self.limits.budget_bytes;
        let mut rows: Vec<Row> = Vec::new();
        let mut runs: Vec<SpillRun> = Vec::new();
        let mut spilled = false;
        let mut input_rows = 0usize;
        let mut buf = RowBuf::with_capacity(self.schema.len());
        while input.next_into(&mut buf)? {
            input_rows += 1;
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let row_bytes = estimate_row_bytes(buf.as_row());
            if !rows.is_empty() && self.limits.charged_bytes().saturating_add(row_bytes) > budget {
                self.flush_spill_rows(&mut rows, &mut runs, &scope)?;
                spilled = true;
            }
            if rows.is_empty() && row_bytes > budget {
                // A single row larger than the operator memory budget is
                // still sortable with spill: it becomes its own run.
                let row = buf.take_row();
                let mut writer = SpillRunWriter::new(Arc::clone(&scope));
                self.limits.cancel.check()?;
                writer.push(&row)?;
                runs.push(SpillRun {
                    files: writer.finish()?,
                });
                spilled = true;
                continue;
            }
            self.limits.charge_workspace(row_bytes, "sort")?;
            rows.push(buf.take_row());
        }
        if !spilled {
            if !rows.is_empty() {
                self.sort_rows(&mut rows)?;
                if let Some(window) = self.window {
                    self.apply_window(&mut rows, window)?;
                } else if let Some(top) = self.top {
                    rows.truncate(top);
                }
                self.rows = rows.into();
            }
            self.initialized = true;
            return Ok(());
        }
        self.flush_spill_rows(&mut rows, &mut runs, &scope)?;
        if runs.is_empty() {
            self.initialized = true;
            return Ok(());
        }
        let runs = compact_spill_runs(
            Arc::clone(&scope),
            runs,
            self.schema.len(),
            &self.keys,
            &self.domains,
            &self.limits.cancel,
        )?;
        self.spilled_limit = Some(SpillOutputLimit::new(
            self.window,
            self.top,
            input_rows,
            &self.keys,
        ));
        self.spilled = Some(SpillMerge::new(runs, self.schema.len())?);
        self.initialized = true;
        Ok(())
    }
}

impl Executor for SortExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.initialized {
            self.initialize()?;
        }
        while self.spilled.is_some() {
            if self.spilled_limit.as_ref().is_some_and(|limit| limit.done) {
                self.spilled = None;
                return Ok(false);
            }
            let next = {
                let merge = self.spilled.as_mut().expect("checked above");
                merge.next_row(&self.keys, &self.domains)
            };
            match next {
                Ok(Some(row)) => {
                    self.limits.cancel.check()?;
                    let accepted = self
                        .spilled_limit
                        .as_mut()
                        .expect("spill limit configured")
                        .accept(&row, &self.keys, &self.domains)?;
                    if accepted {
                        *out.values_mut() = row.values;
                        return Ok(true);
                    }
                    if self.spilled_limit.as_ref().is_some_and(|limit| limit.done) {
                        self.spilled = None;
                        return Ok(false);
                    }
                }
                Ok(None) => {
                    self.spilled = None;
                    return Ok(false);
                }
                Err(error) => {
                    self.spilled = None;
                    return Err(error);
                }
            }
        }
        match self.rows.pop_front() {
            Some(emitted) => {
                // E5 release discipline: emitted rows leave the operator's
                // workspace — downstream retention is the consumer's charge.
                self.limits.release_workspace(estimate_row_bytes(&emitted));
                *out.values_mut() = emitted.values;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

pub(crate) struct SpillRun {
    pub(crate) files: Vec<SpillFile>,
}

pub(crate) struct SpillRunWriter {
    scope: Arc<SpillScope>,
    max_file_bytes: u64,
    current: Option<SpillWriter>,
    files: Vec<SpillFile>,
}

impl SpillRunWriter {
    pub(crate) fn new(scope: Arc<SpillScope>) -> Self {
        let max_file_bytes = scope.policy().max_file_bytes;
        Self {
            scope,
            max_file_bytes,
            current: None,
            files: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, row: &Row) -> Result<(), DbError> {
        let record_size = encoded_record_size(row)?;
        if record_size > self.max_file_bytes {
            return Err(DbError::ResourceExceeded(format!(
                "spill file quota of {} bytes exceeded by one row",
                self.max_file_bytes
            )));
        }
        let needs_new = match &self.current {
            None => true,
            Some(writer) => writer.bytes().saturating_add(record_size) > self.max_file_bytes,
        };
        if needs_new {
            if let Some(writer) = self.current.take() {
                self.files.push(writer.finish()?);
            }
            self.current = Some(SpillWriter::create(&self.scope)?);
        }
        self.current
            .as_mut()
            .expect("run writer has a file")
            .write_row(row)
    }

    pub(crate) fn finish(mut self) -> Result<Vec<SpillFile>, DbError> {
        if let Some(writer) = self.current.take() {
            self.files.push(writer.finish()?);
        }
        Ok(self.files)
    }
}

pub(crate) struct SpillRunReader {
    pending: std::collections::VecDeque<SpillFile>,
    current: Option<SpillReader>,
    width: usize,
}

impl SpillRunReader {
    pub(crate) fn new(files: Vec<SpillFile>, width: usize) -> Result<Self, DbError> {
        let mut pending = std::collections::VecDeque::from(files);
        let current = pending
            .pop_front()
            .map(|file| SpillReader::open(file, width))
            .transpose()?;
        Ok(Self {
            pending,
            current,
            width,
        })
    }

    pub(crate) fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            if let Some(reader) = self.current.as_mut() {
                if let Some(row) = reader.next_row()? {
                    return Ok(Some(row));
                }
                self.current = None;
            }
            let Some(file) = self.pending.pop_front() else {
                return Ok(None);
            };
            self.current = Some(SpillReader::open(file, self.width)?);
        }
    }
}

pub(crate) struct SpillMerge {
    readers: Vec<SpillRunReader>,
    current: Vec<Option<Row>>,
}

impl SpillMerge {
    pub(crate) fn new(runs: Vec<SpillRun>, width: usize) -> Result<Self, DbError> {
        let mut readers = Vec::with_capacity(runs.len());
        let mut current = Vec::with_capacity(runs.len());
        for run in runs {
            let mut reader = SpillRunReader::new(run.files, width)?;
            current.push(reader.next_row()?);
            readers.push(reader);
        }
        Ok(Self { readers, current })
    }

    pub(crate) fn next_row(
        &mut self,
        keys: &[SortKey],
        domains: &[Option<Domain>],
    ) -> Result<Option<Row>, DbError> {
        let mut best: Option<usize> = None;
        for index in 0..self.current.len() {
            let Some(candidate) = self.current[index].as_ref() else {
                continue;
            };
            if let Some(best_index) = best {
                let best_row = self.current[best_index]
                    .as_ref()
                    .expect("best reader has a row");
                if compare_rows_for_sort(candidate, best_row, keys, domains)?
                    == std::cmp::Ordering::Less
                {
                    best = Some(index);
                }
            } else {
                best = Some(index);
            }
        }
        let Some(best) = best else {
            return Ok(None);
        };
        let row = self.current[best]
            .take()
            .expect("selected reader has a row");
        let next = self.readers[best].next_row()?;
        self.current[best] = next;
        Ok(Some(row))
    }
}

pub(crate) fn compact_spill_runs(
    scope: Arc<SpillScope>,
    mut runs: Vec<SpillRun>,
    width: usize,
    keys: &[SortKey],
    domains: &[Option<Domain>],
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Vec<SpillRun>, DbError> {
    let fan_in = scope.policy().merge_fan_in.max(2);
    while runs.len() > fan_in {
        let mut next = Vec::new();
        let mut iter = runs.into_iter();
        loop {
            let Some(first) = iter.next() else {
                break;
            };
            let mut batch = Vec::with_capacity(fan_in);
            batch.push(first);
            while batch.len() < fan_in {
                let Some(run) = iter.next() else {
                    break;
                };
                batch.push(run);
            }
            if batch.len() == 1 {
                next.push(batch.pop().expect("single batch run"));
                continue;
            }
            let mut merge = SpillMerge::new(batch, width)?;
            let mut writer = SpillRunWriter::new(Arc::clone(&scope));
            while let Some(row) = merge.next_row(keys, domains)? {
                cancel.check()?;
                writer.push(&row)?;
            }
            drop(merge);
            next.push(SpillRun {
                files: writer.finish()?,
            });
        }
        runs = next;
    }
    Ok(runs)
}

struct SpillOutputLimit {
    skip: usize,
    remaining: Option<usize>,
    ties: bool,
    seen: usize,
    last_emitted: Option<Row>,
    done: bool,
}

impl SpillOutputLimit {
    fn new(
        window: Option<FetchWindow>,
        top: Option<usize>,
        total: usize,
        keys: &[SortKey],
    ) -> Self {
        if let Some(window) = window {
            let count = match window.count {
                FetchCount::Rows(count) => usize::try_from(count).unwrap_or(usize::MAX),
                FetchCount::Percent(percent) => (Decimal::from(total as u64) * percent
                    / Decimal::from(100))
                .ceil()
                .to_string()
                .parse()
                .unwrap_or(total),
            };
            let start = usize::try_from(window.offset).map_or(total, |o| o.min(total));
            let end = start.saturating_add(count).min(total);
            let ties = window.ties && !keys.is_empty() && end > start;
            let remaining = end - start;
            return Self {
                skip: start,
                remaining: Some(remaining),
                ties,
                seen: 0,
                last_emitted: None,
                done: remaining == 0 && !ties,
            };
        }
        if let Some(top) = top {
            let remaining = top.min(total);
            return Self {
                skip: 0,
                remaining: Some(remaining),
                ties: false,
                seen: 0,
                last_emitted: None,
                done: remaining == 0,
            };
        }
        Self {
            skip: 0,
            remaining: None,
            ties: false,
            seen: 0,
            last_emitted: None,
            done: false,
        }
    }

    fn accept(
        &mut self,
        row: &Row,
        keys: &[SortKey],
        domains: &[Option<Domain>],
    ) -> Result<bool, DbError> {
        if self.done {
            return Ok(false);
        }
        let position = self.seen;
        self.seen += 1;
        if position < self.skip {
            return Ok(false);
        }
        if let Some(remaining) = self.remaining.as_mut() {
            if *remaining > 0 {
                *remaining -= 1;
                if self.ties {
                    self.last_emitted = Some(row.clone());
                } else if *remaining == 0 {
                    self.done = true;
                }
                return Ok(true);
            }
            if self.ties
                && let Some(last) = &self.last_emitted
                && compare_rows_for_sort(last, row, keys, domains)? == std::cmp::Ordering::Equal
            {
                return Ok(true);
            }
            self.done = true;
            return Ok(false);
        }
        Ok(true)
    }
}

fn sort_distinct_rows(
    rows: &mut [Row],
    keys: &[SortKey],
    domains: &[Option<Domain>],
) -> Result<(), DbError> {
    let mut error = None;
    rows.sort_by(|left, right| {
        if error.is_some() {
            return std::cmp::Ordering::Equal;
        }
        compare_rows_for_sort(left, right, keys, domains).unwrap_or_else(|err| {
            error = Some(err);
            std::cmp::Ordering::Equal
        })
    });
    error.map_or(Ok(()), Err)
}

fn flush_distinct_rows(
    scope: &Arc<SpillScope>,
    rows: &mut Vec<Row>,
    runs: &mut Vec<SpillRun>,
    keys: &[SortKey],
    domains: &[Option<Domain>],
    limits: &mut OperatorLimits,
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    sort_distinct_rows(rows, keys, domains)?;
    let mut writer = SpillRunWriter::new(Arc::clone(scope));
    for row in rows.iter() {
        limits.cancel.check()?;
        writer.push(row)?;
    }
    runs.push(SpillRun {
        files: writer.finish()?,
    });
    for row in rows.iter() {
        limits.release_workspace(estimate_row_bytes(row));
    }
    rows.clear();
    Ok(())
}

pub(crate) fn compare_rows_for_sort(
    a: &Row,
    b: &Row,
    keys: &[SortKey],
    domains: &[Option<Domain>],
) -> Result<std::cmp::Ordering, DbError> {
    for (key, domain) in keys.iter().zip(domains) {
        let av = key.expr.eval_ref(a)?;
        let bv = key.expr.eval_ref(b)?;
        let ordering = compare_keys_for_sort(domain.as_ref(), &av, &bv, key.desc, key.nulls_first);
        if ordering != std::cmp::Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

#[cfg(test)]
mod spill_sort_tests {
    use super::*;
    use crate::SpillPolicy;
    use crate::operators::VecExec;
    use std::sync::atomic::{AtomicU64, Ordering};
    use trixdb_core::DataType;
    use trixdb_core::cancel::Cancel;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn cancelled_spill_sort_fails_and_removes_owned_files() {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "trixdb-sort-spill-cancel-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let mut policy = SpillPolicy::new(&root);
        policy.max_file_bytes = 180;
        policy.max_total_bytes = 1024 * 1024;
        policy.max_files = 1024;
        policy.merge_fan_in = 4;
        let scope = Arc::new(SpillScope::new(policy));
        let (token, signal) = Cancel::new();
        signal.cancel();
        let schema = vec![ColumnMeta::new("id", DataType::Int64, false)];
        let rows: Vec<Row> = (0..600)
            .map(|id| Row::new(vec![Value::Int64(id)]))
            .collect();
        let keys = vec![SortKey {
            expr: trixdb_ir::expr::BoundExpr::column(0, DataType::Int64, String::new()),
            desc: false,
            nulls_first: true,
        }];
        let mut sort = SortExec::new(Box::new(VecExec::new(schema, rows)), keys)
            .with_limits(OperatorLimits::new(token, 128).with_spill(Some(Arc::clone(&scope))));
        let error = sort.next_row().expect_err("cancelled sort must fail");
        assert!(matches!(error, DbError::Cancelled), "got {error:?}");
        drop(sort);
        drop(scope);
        assert!(
            std::fs::read_dir(&root).map_or(true, |mut entries| entries.next().is_none()),
            "cancelled spill must remove its private directory"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
