//! Analytic (window) functions.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};

use super::agg::AggState;
use trixdb_ir::expr::{BoundExpr, SortKey};
use trixdb_ir::spec::{AggregateSpec, FrameBound, WindowFunc, WindowSpec};
use crate::operators::{
    SpillMerge, SpillRun, SpillRunReader, SpillRunWriter, compact_spill_runs,
    compare_rows_for_sort,
};
use crate::spill::SpillScope;
use super::{
    Executor, OperatorLimits, RowBuf, VolcanoExpr, compare_keys_for_sort, estimate_row_bytes,
    sort_domain,
};

pub struct WindowExec<E: VolcanoExpr> {
    input: Option<Box<dyn Executor>>,
    specs: Vec<WindowSpec<E>>,
    schema: Vec<ColumnMeta>,
    input_width: usize,
    rows: VecDeque<Row>,
    limits: OperatorLimits,
    spilled_active: bool,
    spilled_merge: Option<SpillMerge>,
    spilled_index_keys: Vec<SortKey>,
    spilled_index_domains: Vec<Option<Domain>>,
}

impl<E: VolcanoExpr> WindowExec::<E> {
    pub fn new(
        input: Box<dyn Executor>,
        specs: Vec<WindowSpec<E>>,
        schema: Vec<ColumnMeta>,
        limits: OperatorLimits,
    ) -> Self {
        let input_width = input.schema().len();
        Self {
            input: Some(input),
            specs,
            schema,
            input_width,
            rows: VecDeque::new(),
            limits,
            spilled_active: false,
            spilled_merge: None,
            spilled_index_keys: Vec::new(),
            spilled_index_domains: Vec::new(),
        }
    }

    fn materialize(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
        if !self.specs.is_empty() && self.limits.spill_scope().is_some() {
            return self.materialize_spilled(input);
        }
        let mut rows = Vec::new();
        let mut buf = RowBuf::with_capacity(input.schema().len());
        while input.next_into(&mut buf)? {
            self.limits.poll_cancel(rows.len() as u64 + 1)?;
            self.limits
                .charge_workspace(estimate_row_bytes(buf.as_row()), "window")?;
            rows.push(buf.to_row());
        }
        let mut columns = Vec::with_capacity(self.specs.len());
        for spec in &self.specs {
            columns.push(evaluate(spec, &rows, &mut self.limits)?);
        }
        for column in columns {
            for (row, value) in rows.iter_mut().zip(column) {
                row.values.push(value);
            }
        }
        self.rows = rows.into();
        Ok(())
    }
}

impl<E: VolcanoExpr> WindowExec::<E> {
    fn flush_window_sorted(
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
        sort_window_rows(rows, keys, domains)?;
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

    fn flush_window_partition(
        &mut self,
        spec: &WindowSpec<E>,
        partition_rows: &mut Vec<Row>,
        writer: &mut SpillRunWriter,
    ) -> Result<(), DbError> {
        if partition_rows.is_empty() {
            return Ok(());
        }
        let mut base_rows = Vec::with_capacity(partition_rows.len());
        for stored in partition_rows.iter() {
            base_rows.push(Row::new(stored.values[1..].to_vec()));
        }
        let values = evaluate(spec, &base_rows, &mut self.limits)?;
        for (stored, value) in partition_rows.iter().zip(values) {
            let mut values = stored.values.clone();
            values.push(value);
            writer.push(&Row::new(values))?;
        }
        let released: u64 = partition_rows
            .iter()
            .map(estimate_row_bytes)
            .sum();
        self.limits.release_workspace(released);
        partition_rows.clear();
        Ok(())
    }

    fn materialize_spilled(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
        let scope = Arc::clone(
            self.limits
                .spill_scope()
                .expect("caller checked spill scope"),
        );
        let budget = self.limits.budget_bytes;
        let mut initial_rows: Vec<Row> = Vec::new();
        let mut current_runs: Vec<SpillRun> = Vec::new();
        let mut spilled = false;
        let mut index = 0i64;
        let mut buf = RowBuf::with_capacity(self.input_width);
        while input.next_into(&mut buf)? {
            self.limits.poll_cancel(index as u64 + 1)?;
            let mut values = Vec::with_capacity(1 + buf.values().len());
            values.push(Value::Int64(index));
            values.extend_from_slice(buf.values());
            index += 1;
            let row = Row::new(values);
            let row_bytes = estimate_row_bytes(&row);
            if !initial_rows.is_empty()
                && self.limits.charged_bytes().saturating_add(row_bytes) > budget
            {
                flush_unsorted_window_rows(
                    &scope,
                    &mut initial_rows,
                    &mut current_runs,
                    &mut self.limits,
                )?;
                spilled = true;
            }
            if initial_rows.is_empty() && row_bytes > budget {
                let mut writer = SpillRunWriter::new(Arc::clone(&scope));
                writer.push(&row)?;
                current_runs.push(SpillRun {
                    files: writer.finish()?,
                });
                spilled = true;
                continue;
            }
            self.limits.charge_workspace(row_bytes, "window")?;
            initial_rows.push(row);
        }
        if !spilled {
            for row in &initial_rows {
                self.limits.release_workspace(estimate_row_bytes(row));
            }
            let mut rows: Vec<Row> = initial_rows
                .into_iter()
                .map(|stored| Row::new(stored.values[1..].to_vec()))
                .collect();
            let mut columns = Vec::with_capacity(self.specs.len());
            for spec in &self.specs {
                columns.push(evaluate(spec, &rows, &mut self.limits)?);
            }
            for column in columns {
                for (row, value) in rows.iter_mut().zip(column) {
                    row.values.push(value);
                }
            }
            self.rows = rows.into();
            return Ok(());
        }
        flush_unsorted_window_rows(
            &scope,
            &mut initial_rows,
            &mut current_runs,
            &mut self.limits,
        )?;
        let mut stored_width = 1 + self.input_width;
        for spec_index in 0..self.specs.len() {
            let spec = self.specs[spec_index].clone();
            let partition_count = spec.partition.len();
            let key_count = partition_count + spec.order.len();
            let mut key_specs: Vec<SortKey> = spec
                .partition
                .iter()
                .enumerate()
                .map(|(position, key)| SortKey {
                    expr: BoundExpr::column(position, key.expr_type(), String::new()),
                    desc: false,
                    nulls_first: false,
                })
                .collect();
            key_specs.extend(
                spec.order
                    .iter()
                    .enumerate()
                    .map(|(position, key)| SortKey {
                        expr: BoundExpr::column(
                            partition_count + position,
                            key.expr.expr_type(),
                            String::new(),
                        ),
                        desc: key.desc,
                        nulls_first: key.nulls_first,
                    }),
            );
            let key_domains: Vec<Option<Domain>> = key_specs
                .iter()
                .map(|key| sort_domain(&key.expr.expr_type()))
                .collect();
            let partition_domains = &key_domains[..partition_count];
            let tuple_width = key_count + stored_width;
            let mut tuple_rows: Vec<Row> = Vec::new();
            let mut sorted_runs: Vec<SpillRun> = Vec::new();
            for run in current_runs.drain(..) {
                let mut reader = SpillRunReader::new(run.files, stored_width)?;
                while let Some(stored) = reader.next_row()? {
                    self.limits.cancel.check()?;
                    let base_row = Row::new(stored.values[1..].to_vec());
                    let mut tuple = Vec::with_capacity(tuple_width);
                    for key in &spec.partition {
                        tuple.push(key.eval_row(&base_row)?);
                    }
                    for key in &spec.order {
                        tuple.push(key.expr.eval_row(&base_row)?);
                    }
                    tuple.extend_from_slice(&stored.values);
                    let tuple_row = Row::new(tuple);
                    let bytes = estimate_row_bytes(&tuple_row);
                    if !tuple_rows.is_empty()
                        && self.limits.charged_bytes().saturating_add(bytes) > budget
                    {
                        Self::flush_window_sorted(
                            &scope,
                            &mut tuple_rows,
                            &mut sorted_runs,
                            &key_specs,
                            &key_domains,
                            &mut self.limits,
                        )?;
                    }
                    if tuple_rows.is_empty() && bytes > budget {
                        let mut writer = SpillRunWriter::new(Arc::clone(&scope));
                        writer.push(&tuple_row)?;
                        sorted_runs.push(SpillRun {
                            files: writer.finish()?,
                        });
                        continue;
                    }
                    self.limits
                        .charge_workspace(bytes, "window")?;
                    tuple_rows.push(tuple_row);
                }
            }
            Self::flush_window_sorted(
                &scope,
                &mut tuple_rows,
                &mut sorted_runs,
                &key_specs,
                &key_domains,
                &mut self.limits,
            )?;
            let sorted_runs = compact_spill_runs(
                Arc::clone(&scope),
                sorted_runs,
                tuple_width,
                &key_specs,
                &key_domains,
                &self.limits.cancel,
            )?;
            let mut merge = SpillMerge::new(sorted_runs, tuple_width)?;
            let mut writer = SpillRunWriter::new(Arc::clone(&scope));
            let mut current_partition: Option<Vec<Value>> = None;
            let mut partition_rows: Vec<Row> = Vec::new();
            while let Some(tuple) = merge.next_row(&key_specs, &key_domains)? {
                self.limits.cancel.check()?;
                let partition_key = tuple.values[..partition_count].to_vec();
                let stored = Row::new(tuple.values[key_count..].to_vec());
                let same = current_partition.as_ref().is_some_and(|current| {
                    partition_values_equal(current, &partition_key, partition_domains)
                });
                if !same {
                    if current_partition.is_some() {
                        self.flush_window_partition(&spec, &mut partition_rows, &mut writer)?;
                    }
                    current_partition = Some(partition_key);
                }
                let bytes = estimate_row_bytes(&stored);
                self.limits.charge_workspace(bytes, "window")?;
                partition_rows.push(stored);
            }
            if current_partition.is_some() {
                self.flush_window_partition(&spec, &mut partition_rows, &mut writer)?;
            }
            drop(merge);
            let output_files = writer.finish()?;
            current_runs = if output_files.is_empty() {
                Vec::new()
            } else {
                vec![SpillRun {
                    files: output_files,
                }]
            };
            stored_width += 1;
        }
        let index_keys = vec![SortKey {
            expr: BoundExpr::column(0, DataType::Int64, String::new()),
            desc: false,
            nulls_first: true,
        }];
        let index_domains = vec![sort_domain(&DataType::Int64)];
        let mut index_rows: Vec<Row> = Vec::new();
        let mut index_runs: Vec<SpillRun> = Vec::new();
        for run in current_runs {
            let mut reader = SpillRunReader::new(run.files, stored_width)?;
            while let Some(row) = reader.next_row()? {
                self.limits.cancel.check()?;
                let bytes = estimate_row_bytes(&row);
                if !index_rows.is_empty()
                    && self.limits.charged_bytes().saturating_add(bytes) > budget
                {
                    Self::flush_window_sorted(
                        &scope,
                        &mut index_rows,
                        &mut index_runs,
                        &index_keys,
                        &index_domains,
                        &mut self.limits,
                    )?;
                }
                self.limits.charge_workspace(bytes, "window")?;
                index_rows.push(row);
            }
        }
        Self::flush_window_sorted(
            &scope,
            &mut index_rows,
            &mut index_runs,
            &index_keys,
            &index_domains,
            &mut self.limits,
        )?;
        let index_runs = compact_spill_runs(
            Arc::clone(&scope),
            index_runs,
            stored_width,
            &index_keys,
            &index_domains,
            &self.limits.cancel,
        )?;
        self.spilled_index_keys = index_keys;
        self.spilled_index_domains = index_domains;
        self.spilled_merge = Some(SpillMerge::new(index_runs, stored_width)?);
        self.spilled_active = true;
        Ok(())
    }
}

fn flush_unsorted_window_rows(
    scope: &Arc<SpillScope>,
    rows: &mut Vec<Row>,
    runs: &mut Vec<SpillRun>,
    limits: &mut OperatorLimits,
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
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

fn sort_window_rows(
    rows: &mut [Row],
    keys: &[SortKey],
    domains: &[Option<Domain>],
) -> Result<(), DbError> {
    let mut error = None;
    rows.sort_by(|left, right| {
        if error.is_some() {
            return Ordering::Equal;
        }
        compare_rows_for_sort(left, right, keys, domains).unwrap_or_else(|err| {
            error = Some(err);
            Ordering::Equal
        })
    });
    error.map_or(Ok(()), Err)
}

fn partition_values_equal(
    left: &[Value],
    right: &[Value],
    domains: &[Option<Domain>],
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .zip(domains)
            .all(|((a, b), domain)| {
                compare_keys_for_sort(domain.as_ref(), a, b, false, false) == Ordering::Equal
            })
}

impl<E: VolcanoExpr> Executor for WindowExec::<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if let Some(input) = self.input.take() {
            self.materialize(input)?;
        }
        if self.spilled_active {
            let next = {
                let merge = self
                    .spilled_merge
                    .as_mut()
                    .expect("spilled window merge active");
                merge.next_row(&self.spilled_index_keys, &self.spilled_index_domains)
            };
            return match next {
                Ok(Some(stored)) => {
                    self.limits.cancel.check()?;
                    out.set_from_slice(&stored.values[1..]);
                    Ok(true)
                }
                Ok(None) => {
                    self.spilled_active = false;
                    self.spilled_merge = None;
                    Ok(false)
                }
                Err(error) => {
                    self.spilled_active = false;
                    self.spilled_merge = None;
                    Err(error)
                }
            };
        }
        match self.rows.pop_front() {
            Some(row) => {
                out.set_from_slice(&row.values);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

struct Keys {
    partition: Vec<Value>,
    order: Vec<Value>,
    index: usize,
}

/// The comparison domains of one window's partition and order keys.
struct KeyDomains {
    partition: Vec<Option<Domain>>,
    order: Vec<Option<Domain>>,
}

fn compare_partition(domains: &KeyDomains, a: &Keys, b: &Keys) -> Ordering {
    a.partition
        .iter()
        .zip(&b.partition)
        .zip(&domains.partition)
        .map(|((x, y), domain)| compare_keys_for_sort(domain.as_ref(), x, y, false, false))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

fn compare_order<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    domains: &KeyDomains,
    a: &Keys,
    b: &Keys,
) -> Ordering {
    for (i, (key, domain)) in spec.order.iter().zip(&domains.order).enumerate() {
        let (x, y) = (&a.order[i], &b.order[i]);
        let ordering =
            compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first);
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn evaluate<E: VolcanoExpr>(spec: &WindowSpec<E>, rows: &[Row], limits: &mut OperatorLimits) -> Result<Vec<Value>, DbError> {
    let mut keys = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let eval = |e: &E| e.eval_row(row);
        keys.push(Keys {
            partition: spec.partition.iter().map(eval).collect::<Result<_, _>>()?,
            order: spec
                .order
                .iter()
                .map(|k| eval(&k.expr))
                .collect::<Result<_, _>>()?,
            index,
        });
    }
    let domains = KeyDomains {
        partition: spec
            .partition
            .iter()
            .map(|key| sort_domain(&key.expr_type()))
            .collect(),
        order: spec
            .order
            .iter()
            .map(|key| sort_domain(&key.expr.expr_type()))
            .collect(),
    };
    keys.sort_by(|a, b| {
        compare_partition(&domains, a, b).then_with(|| compare_order(spec, &domains, a, b))
    });

    let mut out = vec![Value::Null; rows.len()];
    let mut work = 0u64;
    let mut start = 0;
    while start < keys.len() {
        let mut end = start + 1;
        while end < keys.len() && compare_partition(&domains, &keys[start], &keys[end]).is_eq() {
            end += 1;
        }
        let partition = &keys[start..end];
        // peers[i] = [first, last) of the rows tied with row i in the order.
        let mut peers = vec![(0, 0); partition.len()];
        let mut first = 0;
        for i in 1..=partition.len() {
            if i == partition.len() || compare_order(spec, &domains, &partition[first], &partition[i]).is_ne()
            {
                peers[first..i].fill((first, i));
                first = i;
            }
        }
        partition_values(spec, rows, partition, &peers, &mut out, &mut *limits, &mut work)?;
        start = end;
    }
    Ok(out)
}

fn argument<E: VolcanoExpr>(spec: &WindowSpec<E>, i: usize, row: &Row) -> Result<Value, DbError> {
    spec.args
        .get(i)
        .map_or(Ok(Value::Null), |e| e.eval_row(row))
}

#[allow(clippy::too_many_arguments)]
fn partition_values<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    rows: &[Row],
    partition: &[Keys],
    peers: &[(usize, usize)],
    out: &mut [Value],
    limits: &mut OperatorLimits,
    work: &mut u64,
) -> Result<(), DbError> {
    let n = partition.len();
    let mut tick = |amount: usize| -> Result<(), DbError> {
        let before = *work / 256;
        *work += amount as u64;
        if *work / 256 != before {
            limits.poll_cancel(before * 256 + 256)?;
        }
        Ok(())
    };
    // The frame of row `i` as a half-open range of the partition.
    let frame = |i: usize| -> (usize, usize) {
        match &spec.frame {
            Some(f) => {
                let at = |bound: FrameBound, is_start: bool| -> usize {
                    let position = match bound {
                        FrameBound::UnboundedPreceding => 0,
                        FrameBound::UnboundedFollowing => n as i64,
                        FrameBound::CurrentRow if f.rows => i as i64 + i64::from(!is_start),
                        FrameBound::CurrentRow if is_start => peers[i].0 as i64,
                        FrameBound::CurrentRow => peers[i].1 as i64,
                        FrameBound::Preceding(k) => i as i64 - k as i64 + i64::from(!is_start),
                        FrameBound::Following(k) => {
                            i as i64 + (k as i64).min(n as i64) + i64::from(!is_start)
                        }
                    };
                    position.clamp(0, n as i64) as usize
                };
                let (lo, hi) = (at(f.start, true), at(f.end, false));
                (lo, hi.max(lo))
            }
            None if spec.order.is_empty() => (0, n),
            None => (0, peers[i].1),
        }
    };

    let mut dense = 0;
    match &spec.func {
        WindowFunc::<E>::RowNumber
        | WindowFunc::<E>::Rank
        | WindowFunc::<E>::DenseRank
        | WindowFunc::<E>::PercentRank
        | WindowFunc::<E>::CumeDist => {
            for i in 0..n {
                tick(1)?;
                if peers[i].0 == i {
                    dense += 1;
                }
                out[partition[i].index] = match spec.func {
                    WindowFunc::<E>::RowNumber => Value::Int64(i as i64 + 1),
                    WindowFunc::<E>::Rank => Value::Int64(peers[i].0 as i64 + 1),
                    WindowFunc::<E>::DenseRank => Value::Int64(dense),
                    WindowFunc::<E>::PercentRank => Value::Float64(if n == 1 {
                        0.0
                    } else {
                        peers[i].0 as f64 / (n - 1) as f64
                    }),
                    _ => Value::Float64(peers[i].1 as f64 / n as f64),
                };
            }
        }
        WindowFunc::<E>::Ntile => {
            let first = &rows[partition[0].index];
            let value = argument(spec, 0, first)?;
            if value.is_null() {
                return Ok(());
            }
            let buckets = E::value_to_i64(&value, "NTILE")?;
            if buckets <= 0 {
                return Err(DbError::InvalidBucketCount { requested: buckets });
            }
            let buckets = usize::try_from(buckets).unwrap_or(usize::MAX);
            let (size, extra) = (n / buckets, n % buckets);
            for i in 0..n {
                tick(1)?;
                let boundary = extra * (size + 1);
                let bucket = if i < boundary {
                    i / (size + 1)
                } else {
                    extra + (i - boundary) / size.max(1)
                };
                out[partition[i].index] = Value::Int64(bucket as i64 + 1);
            }
        }
        WindowFunc::<E>::Lag | WindowFunc::<E>::Lead => {
            for i in 0..n {
                tick(1)?;
                let row = &rows[partition[i].index];
                let offset = match spec.args.get(1) {
                    Some(_) => {
                        let value = argument(spec, 1, row)?;
                        if value.is_null() {
                            continue;
                        }
                        E::value_to_i64(&value, "LAG/LEAD")?
                    }
                    None => 1,
                };
                let target = if matches!(spec.func, WindowFunc::<E>::Lag) {
                    (i as i64).checked_sub(offset)
                } else {
                    (i as i64).checked_add(offset)
                };
                out[partition[i].index] = match target.filter(|t| (0..n as i64).contains(t)) {
                    Some(t) => argument(spec, 0, &rows[partition[t as usize].index])?,
                    None => argument(spec, 2, row)?,
                };
            }
        }
        WindowFunc::<E>::FirstValue | WindowFunc::<E>::LastValue | WindowFunc::<E>::NthValue => {
            for i in 0..n {
                tick(1)?;
                let (lo, hi) = frame(i);
                let target = match spec.func {
                    WindowFunc::<E>::FirstValue => Some(lo),
                    WindowFunc::<E>::LastValue => hi.checked_sub(1),
                    _ => {
                        let value = argument(spec, 1, &rows[partition[i].index])?;
                        let k = E::value_to_i64(&value, "NTH_VALUE")?;
                        usize::try_from(k - 1).ok().map(|k| lo + k)
                    }
                };
                if let Some(t) = target.filter(|t| (lo..hi).contains(t)) {
                    out[partition[i].index] = argument(spec, 0, &rows[partition[t].index])?;
                }
            }
        }
        WindowFunc::<E>::RatioToReport => {
            let mut total = 0.0;
            for key in partition {
                let value = argument(spec, 0, &rows[key.index])?;
                if !value.is_null() {
                    total += E::value_to_f64(&value, "RATIO_TO_REPORT")?;
                }
            }
            for key in partition {
                tick(1)?;
                let value = argument(spec, 0, &rows[key.index])?;
                if !value.is_null() && total != 0.0 {
                    out[key.index] = Value::Float64(
                        E::value_to_f64(&value, "RATIO_TO_REPORT")? / total,
                    );
                }
            }
        }
        WindowFunc::<E>::Aggregate(aggregate) => {
            let aggregate: &AggregateSpec<E> = aggregate;
            // Frames that only grow reuse one running state.
            let growing = spec.frame.is_none_or(|f| f.start == FrameBound::UnboundedPreceding);
            let mut state = AggState::<E>::new(aggregate);
            let mut filled = 0;
            for i in 0..n {
                let (lo, hi) = frame(i);
                if !growing {
                    state = AggState::<E>::new(aggregate);
                    filled = lo;
                }
                for key in &partition[filled.min(hi)..hi] {
                    tick(1)?;
                    state.update(aggregate, &rows[key.index])?;
                }
                filled = filled.max(hi);
                out[partition[i].index] = state.finish()?;
            }
        }
    }
    Ok(())
}
