//! Sort, distinct, and set-operation execution operators.

use std::collections::VecDeque;

use trixdb_core::{Decimal, ColumnMeta, DbError, Row, Value};

use crate::expr::BoundExpr;
use trixdb_core::numeric::NumericDomain;
use super::{
    Executor, FxHashMap, OperatorLimits, RowBuf, estimate_row_bytes,
    key_domains_for_types, coerce_key_row, hash_key_row, key_rows_equal,
};

pub struct DistinctExec {
    input: Box<dyn Executor>,
    seen_keys: Vec<Vec<Value>>,
    seen_buckets: FxHashMap<u64, Vec<usize>>,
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
            seen_keys: Vec::new(),
            seen_buckets: FxHashMap::default(),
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
            seen_keys: Vec::new(),
            seen_buckets: FxHashMap::default(),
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.input.next_into(out)? {
            self.examined += 1;
            // E5: input rows are work, not workspace — poll cancellation per
            // row but charge memory only when a previously-unseen key is
            // retained. Duplicate rows cost nothing but the probe.
            self.limits.poll_cancel(self.examined)?;
            let width = self.distinct_width.unwrap_or(out.values().len());
            let domains = &self.key_domains[..width];
            let key = coerce_key_row(&out.values()[..width], domains)?;
            let hash = hash_key_row(&key, domains);
            let duplicate = self.seen_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.seen_keys[idx], &key, domains))
            });
            if !duplicate {
                let retained = estimate_row_bytes(out.as_row())
                    + key.iter().map(|v| estimate_row_bytes(&Row::new(vec![v.clone()]))).sum::<u64>();
                self.limits.charge_workspace(retained, "distinct")?;
                let idx = self.seen_keys.len();
                self.seen_keys.push(key);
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
    right_buckets: FxHashMap<u64, Vec<usize>>,
    seen_left: Vec<Vec<Value>>,
    left_buckets: FxHashMap<u64, Vec<usize>>,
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
            right_buckets: FxHashMap::default(),
            seen_left: Vec::new(),
            left_buckets: FxHashMap::default(),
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
        let mut right_buf = RowBuf::with_capacity(right.schema().len());
        while right.next_into(&mut right_buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(right_buf.values(), &self.key_domains)?;
            let hash = hash_key_row(&key, &self.key_domains);
            let duplicate = self.right_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.right_keys[idx], &key, &self.key_domains))
            });
            if !duplicate {
                let retained: u64 = key
                    .iter()
                    .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                    .sum();
                self.limits.charge_workspace(retained, "set operation")?;
                let idx = self.right_keys.len();
                self.right_keys.push(key);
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
        let Some(left) = self.left.as_mut() else {
            return Ok(false);
        };
        while left.next_into(out)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let key = coerce_key_row(out.values(), &self.key_domains)?;
            let hash = hash_key_row(&key, &self.key_domains);
            if self.left_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.seen_left[idx], &key, &self.key_domains))
            }) {
                continue;
            }
            let member = self.right_buckets.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|&idx| key_rows_equal(&self.right_keys[idx], &key, &self.key_domains))
            });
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

#[derive(Debug, Clone)]
pub struct SortKey {
    pub expr: BoundExpr,
    pub desc: bool,
    /// NULL placement resolved once at plan time: explicit NULLS FIRST/LAST
    /// wins, otherwise the session dialect default applies (D3.4).
    pub nulls_first: bool,
}

/// How many rows of a sorted result `FETCH FIRST` keeps.
#[derive(Debug, Clone, Copy)]
pub enum FetchCount {
    Rows(u64),
    Percent(Decimal),
}

#[derive(Debug, Clone, Copy)]
pub struct FetchWindow {
    pub count: FetchCount,
    pub offset: u64,
    /// Also keep the rows whose sort keys equal those of the last one.
    pub ties: bool,
}

pub struct SortExec {
    window: Option<FetchWindow>,
    /// Only the first `top` rows of the sorted result are consumed.
    top: Option<usize>,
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
            window: None,
            top: None,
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

    pub(crate) fn with_window(mut self, window: Option<FetchWindow>) -> Self {
        self.window = window;
        self
    }

    /// Keep only the first `top` rows in sort order, in O(`top`) memory.
    pub(crate) fn with_top(mut self, top: Option<u64>) -> Self {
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
            compare_rows_for_sort(a, b, &self.keys).unwrap_or_else(|err| {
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
        while top > 0 && input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            if bounded
                && compare_rows_for_sort(buf.as_row(), &rows[top - 1], &self.keys)?
                    != std::cmp::Ordering::Less
            {
                continue;
            }
            self.limits
                .charge_workspace(estimate_row_bytes(buf.as_row()), "sort")?;
            rows.push(buf.to_row());
            if rows.len() >= batch {
                self.sort_rows(&mut rows)?;
                for dropped in rows.drain(top..) {
                    self.limits.release_workspace(estimate_row_bytes(&dropped));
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
                && compare_rows_for_sort(&rows[end - 1], &rows[end], &self.keys)?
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
    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize(&mut self) -> Result<(), DbError> {
        let Some(mut input) = self.input.take() else {
            return Ok(());
        };
        if let Some(top) = self.top
            && self.window.is_none()
        {
            return self.initialize_top(input, top);
        }
        let mut rows: Vec<Row> = Vec::new();
        let mut input_sorted = true;
        let mut buf = RowBuf::with_capacity(self.schema.len());
        while input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.account_row(self.examined, buf.as_row(), "sort")?;
            if input_sorted
                && let Some(previous) = rows.last()
                && compare_rows_for_sort(previous, buf.as_row(), &self.keys)? == std::cmp::Ordering::Greater
            {
                input_sorted = false;
            }
            rows.push(buf.to_row());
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
}

impl Executor for SortExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.initialized {
            self.initialize()?;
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
        let av = key.expr.eval_ref(a, None)?;
        let bv = key.expr.eval_ref(b, None)?;
        let ordering = compare_values_for_sort(&av, &bv, key.desc, key.nulls_first);
        if ordering != std::cmp::Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}
