//! Analytic (window) functions.

use std::cmp::Ordering;
use std::collections::VecDeque;

use trixdb_core::{ColumnMeta, DbError, Domain, Row, Value};

use super::agg::AggState;
use trixdb_ir::spec::{AggregateSpec, FrameBound, WindowFunc, WindowSpec};
use super::{
    Executor, OperatorLimits, RowBuf, VolcanoExpr, compare_keys_for_sort, estimate_row_bytes,
    sort_domain,
};

pub struct WindowExec<E: VolcanoExpr> {
    input: Option<Box<dyn Executor>>,
    specs: Vec<WindowSpec<E>>,
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
    limits: OperatorLimits,
}

impl<E: VolcanoExpr> WindowExec::<E> {
    pub fn new(
        input: Box<dyn Executor>,
        specs: Vec<WindowSpec<E>>,
        schema: Vec<ColumnMeta>,
        limits: OperatorLimits,
    ) -> Self {
        Self {
            input: Some(input),
            specs,
            schema,
            rows: VecDeque::new(),
            limits,
        }
    }

    fn materialize(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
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

impl<E: VolcanoExpr> Executor for WindowExec::<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if let Some(input) = self.input.take() {
            self.materialize(input)?;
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
