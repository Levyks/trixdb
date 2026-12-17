//! Analytic (window) functions.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};

use super::agg::AggState;
use super::{
    Executor, OperatorLimits, RowBuf, VolcanoExpr, compare_keys_for_sort, estimate_row_bytes,
    sort_domain,
};
use crate::operators::{
    SpillMerge, SpillRun, SpillRunReader, SpillRunWriter, compact_spill_runs, compare_rows_for_sort,
};
use crate::spill::{SpillFile, SpillFileReader, SpillScope};
use trixdb_ir::expr::{BoundExpr, SortKey, value_to_f64};
use trixdb_ir::spec::{
    AggregateFunc, AggregateSpec, FrameBound, FrameUnits, WindowFunc, WindowSpec,
};
use trixdb_ir::value::{NumericOp, numeric_binary};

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

impl<E: VolcanoExpr> WindowExec<E> {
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
            let mut row = buf.take_row();
            // A scan nothing reads columns of yields empty rows; the results
            // are appended at fixed positions.
            row.values.resize(self.input_width, Value::Null);
            rows.push(row);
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

impl<E: VolcanoExpr> WindowExec<E> {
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
            values.resize(1 + self.input_width, Value::Null);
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
                        flush_window_sorted(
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
                    self.limits.charge_workspace(bytes, "window")?;
                    tuple_rows.push(tuple_row);
                }
            }
            flush_window_sorted(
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
            let mut partition_writer: Option<SpillRunWriter> = None;
            while let Some(tuple) = merge.next_row(&key_specs, &key_domains)? {
                self.limits.cancel.check()?;
                let partition_key = tuple.values[..partition_count].to_vec();
                let stored = Row::new(tuple.values[key_count..].to_vec());
                let same = current_partition.as_ref().is_some_and(|current| {
                    partition_values_equal(current, &partition_key, partition_domains)
                });
                if !same {
                    if current_partition.is_some() {
                        finish_window_partition(
                            &spec,
                            &scope,
                            stored_width,
                            &mut partition_rows,
                            &mut partition_writer,
                            &mut writer,
                            &mut self.limits,
                        )?;
                    }
                    current_partition = Some(partition_key);
                }
                if let Some(partition_writer) = partition_writer.as_mut() {
                    partition_writer.push(&stored)?;
                } else {
                    let bytes = estimate_row_bytes(&stored);
                    let exceeded = self.limits.charged_bytes().saturating_add(bytes) > budget;
                    if !partition_rows.is_empty() && exceeded {
                        self.limits.cancel.check()?;
                        let released: u64 = partition_rows.iter().map(estimate_row_bytes).sum();
                        self.limits.release_workspace(released);
                        let mut next = SpillRunWriter::new(Arc::clone(&scope));
                        for row in partition_rows.drain(..) {
                            next.push(&row)?;
                        }
                        next.push(&stored)?;
                        partition_writer = Some(next);
                    } else if partition_rows.is_empty() && exceeded {
                        self.limits.cancel.check()?;
                        let mut next = SpillRunWriter::new(Arc::clone(&scope));
                        next.push(&stored)?;
                        partition_writer = Some(next);
                    } else {
                        self.limits.charge_workspace(bytes, "window")?;
                        partition_rows.push(stored);
                    }
                }
            }
            if current_partition.is_some() {
                finish_window_partition(
                    &spec,
                    &scope,
                    stored_width,
                    &mut partition_rows,
                    &mut partition_writer,
                    &mut writer,
                    &mut self.limits,
                )?;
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
                    flush_window_sorted(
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
        flush_window_sorted(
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

#[allow(clippy::too_many_arguments)]
fn finish_window_partition<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    scope: &Arc<SpillScope>,
    stored_width: usize,
    partition_rows: &mut Vec<Row>,
    partition_writer: &mut Option<SpillRunWriter>,
    writer: &mut SpillRunWriter,
    limits: &mut OperatorLimits,
) -> Result<(), DbError> {
    if let Some(partition_writer) = partition_writer.take() {
        let run = SpillRun {
            files: partition_writer.finish()?,
        };
        return evaluate_spilled_partition(spec, &run, stored_width, scope, writer, limits);
    }
    if partition_rows.is_empty() {
        return Ok(());
    }
    let mut base_rows = Vec::with_capacity(partition_rows.len());
    for stored in partition_rows.iter() {
        base_rows.push(Row::new(stored.values[1..].to_vec()));
    }
    let values = evaluate(spec, &base_rows, limits)?;
    for (stored, value) in partition_rows.iter().zip(values) {
        let mut values = stored.values.clone();
        values.push(value);
        writer.push(&Row::new(values))?;
    }
    let released: u64 = partition_rows.iter().map(estimate_row_bytes).sum();
    limits.release_workspace(released);
    partition_rows.clear();
    Ok(())
}

/// Sequential scanner over an owned spill run without consuming its files, so
/// the same run can be replayed by several bounded-memory passes.
struct RunScanner<'a> {
    files: &'a [SpillFile],
    next_file: usize,
    current: Option<SpillFileReader>,
    width: usize,
}

impl<'a> RunScanner<'a> {
    fn new(files: &'a [SpillFile], width: usize) -> Self {
        Self {
            files,
            next_file: 0,
            current: None,
            width,
        }
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            if let Some(reader) = self.current.as_mut() {
                if let Some(row) = reader.next_row()? {
                    return Ok(Some(row));
                }
                self.current = None;
            }
            let Some(file) = self.files.get(self.next_file) else {
                return Ok(None);
            };
            self.next_file += 1;
            self.current = Some(SpillFileReader::open(file, self.width)?);
        }
    }
}

fn for_each_run_row(
    run: &SpillRun,
    width: usize,
    limits: &mut OperatorLimits,
    mut visit: impl FnMut(usize, &Row, &mut OperatorLimits) -> Result<(), DbError>,
) -> Result<usize, DbError> {
    let mut scanner = RunScanner::new(&run.files, width);
    let mut index = 0usize;
    while let Some(row) = scanner.next_row()? {
        limits.cancel.check()?;
        visit(index, &row, limits)?;
        index += 1;
    }
    Ok(index)
}

fn count_run_rows(
    run: &SpillRun,
    width: usize,
    limits: &mut OperatorLimits,
) -> Result<usize, DbError> {
    for_each_run_row(run, width, limits, |_, _, _| Ok(()))
}

fn window_base_row(stored: &Row) -> Row {
    Row::new(stored.values[1..].to_vec())
}

fn window_order_domains<E: VolcanoExpr>(spec: &WindowSpec<E>) -> Vec<Option<Domain>> {
    spec.order
        .iter()
        .map(|key| sort_domain(&key.expr.expr_type()))
        .collect()
}

fn window_order_values<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    row: &Row,
) -> Result<Vec<Value>, DbError> {
    spec.order
        .iter()
        .map(|key| key.expr.eval_row(row))
        .collect()
}

fn order_values_equal(left: &[Value], right: &[Value], domains: &[Option<Domain>]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).zip(domains).all(|((a, b), domain)| {
            compare_keys_for_sort(domain.as_ref(), a, b, false, false) == Ordering::Equal
        })
}

fn compare_order_values<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    domains: &[Option<Domain>],
    a: &[Value],
    b: &[Value],
) -> Ordering {
    spec.order
        .iter()
        .zip(domains)
        .zip(a.iter().zip(b))
        .map(|((key, domain), (x, y))| {
            compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first)
        })
        .find(|ordering| ordering.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// The order keys of a partition, first row to last.
type OrderKeys<'a> = Box<dyn Iterator<Item = Result<Vec<Value>, DbError>> + 'a>;

/// One edge of a frame that only moves forward through the partition.
struct FrameEdge<'a> {
    keys: OrderKeys<'a>,
    /// The key of the row at `position`, `None` past the end.
    next: Option<Vec<Value>>,
    position: usize,
    /// The peer group of the row at `position`.
    group: i64,
}

impl<'a> FrameEdge<'a> {
    fn new(mut keys: OrderKeys<'a>) -> Result<Self, DbError> {
        Ok(Self {
            next: keys.next().transpose()?,
            keys,
            position: 0,
            group: 0,
        })
    }

    /// Step over the rows `before` accepts and return where that ends.
    fn advance(
        &mut self,
        domains: &[Option<Domain>],
        before: impl Fn(&[Value], i64) -> bool,
    ) -> Result<usize, DbError> {
        while let Some(key) = &self.next
            && before(key, self.group)
        {
            let next = self.keys.next().transpose()?;
            if let Some(next) = &next
                && !order_values_equal(key, next, domains)
            {
                self.group += 1;
            }
            self.next = next;
            self.position += 1;
        }
        Ok(self.position)
    }
}

/// The frame of each row of one partition, asked for in partition order.
struct Frames<'a, E: VolcanoExpr> {
    spec: &'a WindowSpec<E>,
    domains: Vec<Option<Domain>>,
    rows: usize,
    start: Option<FrameEdge<'a>>,
    end: Option<FrameEdge<'a>>,
    /// The peer group of the current row, and where it starts.
    group: i64,
    group_start: usize,
}

impl<'a, E: VolcanoExpr> Frames<'a, E> {
    fn new(
        spec: &'a WindowSpec<E>,
        rows: usize,
        keys: impl Fn() -> OrderKeys<'a>,
    ) -> Result<Self, DbError> {
        let searched = |bound: &FrameBound<E>, units: FrameUnits| match bound {
            FrameBound::Key(_) => true,
            FrameBound::Preceding(_) | FrameBound::Following(_) => units == FrameUnits::Groups,
            _ => false,
        };
        let edge = |bound: Option<(&FrameBound<E>, FrameUnits)>| {
            bound
                .filter(|(bound, units)| searched(bound, *units))
                .map(|_| FrameEdge::new(keys()))
                .transpose()
        };
        let frame = spec.frame.as_ref();
        Ok(Self {
            domains: window_order_domains(spec),
            rows,
            start: edge(frame.map(|frame| (&frame.start, frame.units)))?,
            end: edge(frame.map(|frame| (&frame.end, frame.units)))?,
            group: 0,
            group_start: 0,
            spec,
        })
    }

    /// The frame of row `i` as a half-open range of the partition. `peers` is
    /// the range of the rows tied with it and `row` its input values.
    fn of(
        &mut self,
        i: usize,
        peers: (usize, usize),
        row: &Row,
    ) -> Result<(usize, usize), DbError> {
        let n = self.rows;
        let Some(frame) = &self.spec.frame else {
            return Ok(if self.spec.order.is_empty() {
                (0, n)
            } else {
                (0, peers.1)
            });
        };
        if peers.0 != self.group_start {
            self.group += 1;
            self.group_start = peers.0;
        }
        let (spec, domains, group) = (self.spec, &self.domains, self.group);
        let units = frame.units;
        let at = |bound: &FrameBound<E>,
                  edge: &mut Option<FrameEdge<'a>>,
                  is_start: bool|
         -> Result<usize, DbError> {
            let groups = |away: i64, edge: &mut Option<FrameEdge<'a>>| {
                let edge = edge
                    .as_mut()
                    .ok_or_else(|| DbError::Internal("window frame without an edge".into()))?;
                let target = group.saturating_add(away);
                edge.advance(
                    domains,
                    |_, at| if is_start { at < target } else { at <= target },
                )
            };
            let distance = |k: u64| i64::try_from(k).unwrap_or(i64::MAX);
            let position = match bound {
                FrameBound::UnboundedPreceding => 0,
                FrameBound::UnboundedFollowing => n as i64,
                FrameBound::CurrentRow if units == FrameUnits::Rows => {
                    i as i64 + i64::from(!is_start)
                }
                FrameBound::CurrentRow if is_start => peers.0 as i64,
                FrameBound::CurrentRow => peers.1 as i64,
                FrameBound::Preceding(k) if units == FrameUnits::Groups => {
                    return groups(-distance(*k), edge);
                }
                FrameBound::Following(k) if units == FrameUnits::Groups => {
                    return groups(distance(*k), edge);
                }
                FrameBound::Preceding(k) => {
                    (i as i64).saturating_sub(distance(*k)) + i64::from(!is_start)
                }
                FrameBound::Following(k) => {
                    i as i64 + distance(*k).min(n as i64) + i64::from(!is_start)
                }
                FrameBound::Key(key) => {
                    let key = [key.eval_row(row)?];
                    // NULL is at no distance from anything but its peers.
                    if key[0].is_null() {
                        return Ok(if is_start { peers.0 } else { peers.1 });
                    }
                    let edge = edge
                        .as_mut()
                        .ok_or_else(|| DbError::Internal("window frame without an edge".into()))?;
                    return edge.advance(domains, |at, _| {
                        let ordering = compare_order_values(spec, domains, at, &key);
                        ordering.is_lt() || (!is_start && ordering.is_eq())
                    });
                }
            };
            Ok(position.clamp(0, n as i64) as usize)
        };
        let lo = at(&frame.start, &mut self.start, true)?;
        let hi = at(&frame.end, &mut self.end, false)?;
        Ok((lo, hi.max(lo)))
    }
}

/// The positions a value function may return: every row, or with `IGNORE
/// NULLS` those where its argument is not NULL.
enum Candidates {
    All(usize),
    Listed(Vec<usize>),
}

impl Candidates {
    /// The workspace [`window_candidates`] charged for this list.
    fn charged(&self) -> u64 {
        match self {
            Self::All(_) => 0,
            Self::Listed(positions) => (positions.len() * size_of::<usize>()) as u64,
        }
    }

    /// How many candidates come before `position`.
    fn before(&self, position: usize) -> usize {
        match self {
            Self::All(rows) => position.min(*rows),
            Self::Listed(positions) => positions.partition_point(|at| *at < position),
        }
    }

    fn get(&self, index: usize) -> Option<usize> {
        match self {
            Self::All(rows) => (index < *rows).then_some(index),
            Self::Listed(positions) => positions.get(index).copied(),
        }
    }

    /// The row `FIRST_VALUE`, `LAST_VALUE` or `NTH_VALUE` reads in a frame.
    fn in_frame<E: VolcanoExpr>(
        &self,
        spec: &WindowSpec<E>,
        (lo, hi): (usize, usize),
        row: &Row,
    ) -> Result<Option<usize>, DbError> {
        let target = match &spec.func {
            WindowFunc::FirstValue => Some(self.before(lo)),
            WindowFunc::LastValue => self.before(hi).checked_sub(1),
            _ => {
                let value = argument(spec, 1, row)?;
                let k = E::value_to_i64(&value, "NTH_VALUE")?;
                if k < 1 {
                    return Err(DbError::WindowArgument {
                        function: "NTH_VALUE",
                        requested: k,
                    });
                }
                usize::try_from(k - 1)
                    .ok()
                    .and_then(|k| self.before(lo).checked_add(k))
            }
        };
        Ok(target
            .and_then(|index| self.get(index))
            .filter(|position| (lo..hi).contains(position)))
    }

    /// The row `LAG` or `LEAD` reads `offset` candidates away from row `i`.
    fn away<E: VolcanoExpr>(&self, spec: &WindowSpec<E>, i: usize, offset: i64) -> Option<usize> {
        let offset = if matches!(spec.func, WindowFunc::Lag) {
            offset.checked_neg()?
        } else {
            offset
        };
        if offset == 0 {
            return Some(i);
        }
        let target = if offset < 0 {
            (self.before(i) as i64).checked_add(offset)?
        } else {
            (self.before(i + 1) as i64).checked_add(offset - 1)?
        };
        self.get(usize::try_from(target).ok()?)
    }
}

fn frame_uses_peers<E: VolcanoExpr>(spec: &WindowSpec<E>) -> bool {
    match &spec.frame {
        Some(frame) => {
            let unbounded = |bound: &FrameBound<E>| {
                matches!(
                    bound,
                    FrameBound::UnboundedPreceding | FrameBound::UnboundedFollowing
                )
            };
            frame.units != FrameUnits::Rows && !(unbounded(&frame.start) && unbounded(&frame.end))
        }
        None => !spec.order.is_empty(),
    }
}

fn push_window_result(
    writer: &mut SpillRunWriter,
    stored_values: &[Value],
    value: Value,
) -> Result<(), DbError> {
    let mut values = Vec::with_capacity(stored_values.len() + 1);
    values.extend_from_slice(stored_values);
    values.push(value);
    writer.push(&Row::new(values))
}

struct GroupCollector {
    rows: Vec<Row>,
    retained_bytes: u64,
    charged_bytes: u64,
    spill: Option<SpillRunWriter>,
    width: usize,
    scope: Arc<SpillScope>,
}

impl GroupCollector {
    fn new(width: usize, scope: Arc<SpillScope>) -> Self {
        Self {
            rows: Vec::new(),
            retained_bytes: 0,
            charged_bytes: 0,
            spill: None,
            width,
            scope,
        }
    }

    fn push(&mut self, row: Row, limits: &mut OperatorLimits) -> Result<(), DbError> {
        limits.cancel.check()?;
        let bytes = estimate_row_bytes(&row);
        if let Some(writer) = self.spill.as_mut() {
            return writer.push(&row);
        }
        let over_retained = !self.rows.is_empty()
            && self.retained_bytes.saturating_add(bytes) > limits.budget_bytes;
        let over_charged = !self.rows.is_empty()
            && limits.charged_bytes().saturating_add(bytes) > limits.budget_bytes;
        if over_retained || over_charged {
            let existing = std::mem::take(&mut self.rows);
            let charged = self.charged_bytes;
            self.charged_bytes = 0;
            self.retained_bytes = 0;
            limits.release_workspace(charged);
            let mut writer = SpillRunWriter::new(Arc::clone(&self.scope));
            for row in existing {
                writer.push(&row)?;
            }
            writer.push(&row)?;
            self.spill = Some(writer);
            return Ok(());
        }
        if bytes <= limits.budget_bytes
            && limits.charged_bytes().saturating_add(bytes) <= limits.budget_bytes
        {
            limits.charge_workspace(bytes, "window")?;
            self.charged_bytes += bytes;
        }
        self.retained_bytes = self.retained_bytes.saturating_add(bytes);
        self.rows.push(row);
        Ok(())
    }

    fn finish(self, limits: &mut OperatorLimits) -> Result<GroupRows, DbError> {
        let GroupCollector {
            rows,
            charged_bytes,
            spill,
            width,
            ..
        } = self;
        if let Some(writer) = spill {
            let files = writer.finish()?;
            limits.release_workspace(charged_bytes);
            Ok(GroupRows::Spilled { files, width })
        } else {
            Ok(GroupRows::Memory {
                rows,
                charged: charged_bytes,
            })
        }
    }
}

enum GroupRows {
    Memory { rows: Vec<Row>, charged: u64 },
    Spilled { files: Vec<SpillFile>, width: usize },
}

impl GroupRows {
    fn for_each(
        &self,
        mut visit: impl FnMut(usize, &Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        match self {
            Self::Memory { rows, .. } => {
                for (index, row) in rows.iter().enumerate() {
                    visit(index, row)?;
                }
            }
            Self::Spilled { files, width } => {
                let mut scanner = RunScanner::new(files, *width);
                let mut index = 0usize;
                while let Some(row) = scanner.next_row()? {
                    visit(index, &row)?;
                    index += 1;
                }
            }
        }
        Ok(())
    }

    fn release(self, limits: &mut OperatorLimits) {
        if let Self::Memory { charged, .. } = self {
            limits.release_workspace(charged);
        }
    }
}

fn for_each_peer_group<E, F>(
    spec: &WindowSpec<E>,
    run: &SpillRun,
    stored_width: usize,
    scope: &Arc<SpillScope>,
    limits: &mut OperatorLimits,
    mut handle: F,
) -> Result<(), DbError>
where
    E: VolcanoExpr,
    F: FnMut(usize, usize, &GroupRows, &mut OperatorLimits) -> Result<(), DbError>,
{
    let domains = window_order_domains(spec);
    let mut scanner = RunScanner::new(&run.files, stored_width);
    let mut active_key: Option<Vec<Value>> = None;
    let mut collector: Option<GroupCollector> = None;
    let mut group_start = 0usize;
    let mut index = 0usize;
    while let Some(stored) = scanner.next_row()? {
        limits.cancel.check()?;
        let base = window_base_row(&stored);
        let key = window_order_values(spec, &base)?;
        let starts_new_group = active_key
            .as_ref()
            .is_some_and(|current| !order_values_equal(current, &key, &domains));
        if starts_new_group {
            let finished = collector
                .take()
                .expect("active peer group collector")
                .finish(limits)?;
            let result = limits
                .cancel
                .check()
                .and_then(|()| handle(group_start, index, &finished, limits));
            finished.release(limits);
            result?;
            group_start = index;
            active_key = Some(key);
            let mut next = GroupCollector::new(stored_width, Arc::clone(scope));
            next.push(stored, limits)?;
            collector = Some(next);
        } else {
            if active_key.is_none() {
                active_key = Some(key);
                collector = Some(GroupCollector::new(stored_width, Arc::clone(scope)));
            }
            collector
                .as_mut()
                .expect("active peer group collector")
                .push(stored, limits)?;
        }
        index += 1;
    }
    if let Some(collector) = collector {
        let finished = collector.finish(limits)?;
        let result = limits
            .cancel
            .check()
            .and_then(|()| handle(group_start, index, &finished, limits));
        finished.release(limits);
        result?;
    }
    Ok(())
}

fn window_lookup_keys() -> Vec<SortKey> {
    vec![SortKey {
        expr: BoundExpr::column(0, DataType::Int64, String::new()),
        desc: false,
        nulls_first: true,
    }]
}

fn window_lookup_domains() -> Vec<Option<Domain>> {
    vec![sort_domain(&DataType::Int64)]
}

struct WindowRequestSorter {
    scope: Arc<SpillScope>,
    rows: Vec<Row>,
    runs: Vec<SpillRun>,
    keys: Vec<SortKey>,
    domains: Vec<Option<Domain>>,
    width: usize,
}

impl WindowRequestSorter {
    fn new(scope: Arc<SpillScope>, width: usize) -> Self {
        Self {
            scope,
            rows: Vec::new(),
            runs: Vec::new(),
            keys: window_lookup_keys(),
            domains: window_lookup_domains(),
            width,
        }
    }

    fn push(&mut self, row: Row, limits: &mut OperatorLimits) -> Result<(), DbError> {
        let bytes = estimate_row_bytes(&row);
        if !self.rows.is_empty()
            && limits.charged_bytes().saturating_add(bytes) > limits.budget_bytes
        {
            self.flush(limits)?;
        }
        if self.rows.is_empty()
            && limits.charged_bytes().saturating_add(bytes) > limits.budget_bytes
        {
            let mut writer = SpillRunWriter::new(Arc::clone(&self.scope));
            limits.cancel.check()?;
            writer.push(&row)?;
            self.runs.push(SpillRun {
                files: writer.finish()?,
            });
            return Ok(());
        }
        limits.charge_workspace(bytes, "window")?;
        self.rows.push(row);
        Ok(())
    }

    fn flush(&mut self, limits: &mut OperatorLimits) -> Result<(), DbError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        sort_window_rows(&mut self.rows, &self.keys, &self.domains)?;
        let mut writer = SpillRunWriter::new(Arc::clone(&self.scope));
        for row in self.rows.iter() {
            limits.cancel.check()?;
            writer.push(row)?;
        }
        self.runs.push(SpillRun {
            files: writer.finish()?,
        });
        for row in self.rows.iter() {
            limits.release_workspace(estimate_row_bytes(row));
        }
        self.rows.clear();
        Ok(())
    }

    fn finish(mut self, limits: &mut OperatorLimits) -> Result<Option<SpillMerge>, DbError> {
        self.flush(limits)?;
        if self.runs.is_empty() {
            return Ok(None);
        }
        let keys = std::mem::take(&mut self.keys);
        let domains = std::mem::take(&mut self.domains);
        let runs = std::mem::take(&mut self.runs);
        let width = self.width;
        let runs = compact_spill_runs(
            Arc::clone(&self.scope),
            runs,
            width,
            &keys,
            &domains,
            &limits.cancel,
        )?;
        Ok(Some(SpillMerge::new(runs, width)?))
    }
}

fn resolve_window_lookups<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    run: &SpillRun,
    stored_width: usize,
    limits: &mut OperatorLimits,
    writer: &mut SpillRunWriter,
    request_merge: Option<SpillMerge>,
) -> Result<(), DbError> {
    let Some(mut merge) = request_merge else {
        return Ok(());
    };
    let keys = window_lookup_keys();
    let domains = window_lookup_domains();
    let mut targets = RunScanner::new(&run.files, stored_width);
    let mut next_target = 0usize;
    let mut loaded: Option<(usize, Row)> = None;
    while let Some(request) = merge.next_row(&keys, &domains)? {
        limits.cancel.check()?;
        let target = match request.values.first() {
            Some(Value::Int64(target)) => usize::try_from(*target)
                .map_err(|_| DbError::Internal(format!("invalid window lookup target {target}")))?,
            _ => {
                return Err(DbError::Internal(
                    "window lookup request is missing an integer target".into(),
                ));
            }
        };
        if loaded.as_ref().is_none_or(|(index, _)| *index != target) {
            if loaded.as_ref().is_some_and(|(index, _)| target < *index) {
                return Err(DbError::Internal(
                    "window lookup requests are out of order".into(),
                ));
            }
            loop {
                let stored = targets.next_row()?.ok_or_else(|| {
                    DbError::Internal(format!(
                        "window lookup target {target} is past the partition end"
                    ))
                })?;
                let index = next_target;
                next_target += 1;
                if index == target {
                    loaded = Some((target, window_base_row(&stored)));
                    break;
                }
            }
        }
        let target_row = &loaded.as_ref().expect("lookup target loaded").1;
        let value = argument(spec, 0, target_row)?;
        push_window_result(writer, &request.values[1..], value)?;
    }
    Ok(())
}

/// The rows of a spilled partition a value function may return.
fn window_candidates<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    run: &SpillRun,
    total: usize,
    stored_width: usize,
    limits: &mut OperatorLimits,
) -> Result<Candidates, DbError> {
    if !spec.ignore_nulls {
        return Ok(Candidates::All(total));
    }
    let mut positions = Vec::new();
    for_each_run_row(run, stored_width, limits, |index, stored, limits| {
        if !argument(spec, 0, &window_base_row(stored))?.is_null() {
            limits.charge_workspace(size_of::<usize>() as u64, "window")?;
            positions.push(index);
        }
        Ok(())
    })?;
    Ok(Candidates::Listed(positions))
}

#[allow(clippy::too_many_arguments)]
fn drive_window_rows<E, F>(
    spec: &WindowSpec<E>,
    run: &SpillRun,
    total: usize,
    stored_width: usize,
    scope: &Arc<SpillScope>,
    limits: &mut OperatorLimits,
    mut process: F,
) -> Result<(), DbError>
where
    E: VolcanoExpr,
    F: FnMut(usize, (usize, usize), &Row, &mut OperatorLimits) -> Result<(), DbError>,
{
    let keys = || -> OrderKeys<'_> {
        let mut scanner = RunScanner::new(&run.files, stored_width);
        Box::new(std::iter::from_fn(move || {
            scanner
                .next_row()
                .and_then(|stored| {
                    stored
                        .map(|stored| window_order_values(spec, &window_base_row(&stored)))
                        .transpose()
                })
                .transpose()
        }))
    };
    let mut frames = Frames::new(spec, total, keys)?;
    if frame_uses_peers(spec) {
        for_each_peer_group(
            spec,
            run,
            stored_width,
            scope,
            limits,
            |start, end, group, limits| {
                group.for_each(|offset, stored| {
                    limits.cancel.check()?;
                    let index = start + offset;
                    let frame = frames.of(index, (start, end), &window_base_row(stored))?;
                    process(index, frame, stored, limits)
                })
            },
        )
    } else {
        for_each_run_row(run, stored_width, limits, |index, stored, limits| {
            let frame = frames.of(index, (0, 0), stored)?;
            process(index, frame, stored, limits)
        })
        .map(|_| ())
    }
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

fn partition_values_equal(left: &[Value], right: &[Value], domains: &[Option<Domain>]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).zip(domains).all(|((a, b), domain)| {
            compare_keys_for_sort(domain.as_ref(), a, b, false, false) == Ordering::Equal
        })
}

impl<E: VolcanoExpr> Executor for WindowExec<E> {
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
        let ordering = compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first);
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn evaluate<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    rows: &[Row],
    limits: &mut OperatorLimits,
) -> Result<Vec<Value>, DbError> {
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
            if i == partition.len()
                || compare_order(spec, &domains, &partition[first], &partition[i]).is_ne()
            {
                peers[first..i].fill((first, i));
                first = i;
            }
        }
        partition_values(
            spec,
            rows,
            partition,
            &peers,
            &mut out,
            &mut *limits,
            &mut work,
        )?;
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
    let mut frames = Frames::new(spec, n, || {
        Box::new(partition.iter().map(|key| Ok(key.order.clone())))
    })?;
    let candidates = if spec.ignore_nulls {
        let mut positions = Vec::new();
        for (position, key) in partition.iter().enumerate() {
            if !argument(spec, 0, &rows[key.index])?.is_null() {
                positions.push(position);
            }
        }
        Candidates::Listed(positions)
    } else {
        Candidates::All(n)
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
                    WindowFunc::<E>::PercentRank => {
                        share_of_rows(&spec.data_type, peers[i].0, n - 1)?
                    }
                    _ => share_of_rows(&spec.data_type, peers[i].1, n)?,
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
                return Err(DbError::WindowArgument {
                    function: "NTILE",
                    requested: buckets,
                });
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
                out[partition[i].index] = match candidates.away(spec, i, offset) {
                    Some(t) => argument(spec, 0, &rows[partition[t].index])?,
                    None => argument(spec, 2, row)?,
                };
            }
        }
        WindowFunc::<E>::FirstValue | WindowFunc::<E>::LastValue | WindowFunc::<E>::NthValue => {
            for i in 0..n {
                tick(1)?;
                let row = &rows[partition[i].index];
                let frame = frames.of(i, peers[i], row)?;
                if let Some(t) = candidates.in_frame(spec, frame, row)? {
                    out[partition[i].index] = argument(spec, 0, &rows[partition[t].index])?;
                }
            }
        }
        WindowFunc::<E>::RatioToReport => {
            let mut total = Value::Int64(0);
            for key in partition {
                let value = argument(spec, 0, &rows[key.index])?;
                total = add_to_total(total, &value)?;
            }
            for key in partition {
                tick(1)?;
                let value = argument(spec, 0, &rows[key.index])?;
                out[key.index] = share_of_total(&spec.data_type, &value, &total)?;
            }
        }
        WindowFunc::<E>::Aggregate(aggregate) => {
            let aggregate: &AggregateSpec<E> = aggregate;
            // Frames that only grow reuse one running state.
            let growing = spec
                .frame
                .as_ref()
                .is_none_or(|f| matches!(f.start, FrameBound::UnboundedPreceding));
            let mut state = AggState::<E>::new(aggregate);
            let mut filled = 0;
            for i in 0..n {
                let (lo, hi) = frames.of(i, peers[i], &rows[partition[i].index])?;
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

fn evaluate_spilled_partition<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    run: &SpillRun,
    stored_width: usize,
    scope: &Arc<SpillScope>,
    writer: &mut SpillRunWriter,
    limits: &mut OperatorLimits,
) -> Result<(), DbError> {
    match &spec.func {
        WindowFunc::RowNumber => {
            for_each_run_row(run, stored_width, limits, |index, stored, _limits| {
                push_window_result(writer, &stored.values, Value::Int64(index as i64 + 1))
            })?;
        }
        WindowFunc::Rank | WindowFunc::DenseRank | WindowFunc::PercentRank => {
            let domains = window_order_domains(spec);
            let total = if matches!(&spec.func, WindowFunc::PercentRank) {
                count_run_rows(run, stored_width, limits)?
            } else {
                0
            };
            let mut scanner = RunScanner::new(&run.files, stored_width);
            let mut index = 0usize;
            let mut group_start = 0usize;
            let mut dense = 0i64;
            let mut previous: Option<Vec<Value>> = None;
            while let Some(stored) = scanner.next_row()? {
                limits.cancel.check()?;
                let base = window_base_row(&stored);
                let key = window_order_values(spec, &base)?;
                let starts_new_group = previous
                    .as_ref()
                    .is_none_or(|current| !order_values_equal(current, &key, &domains));
                if starts_new_group {
                    group_start = index;
                    dense += 1;
                }
                let value = match &spec.func {
                    WindowFunc::Rank => Value::Int64(group_start as i64 + 1),
                    WindowFunc::DenseRank => Value::Int64(dense),
                    WindowFunc::PercentRank => {
                        share_of_rows(&spec.data_type, group_start, total - 1)?
                    }
                    _ => unreachable!("ranking window dispatch"),
                };
                push_window_result(writer, &stored.values, value)?;
                previous = Some(key);
                index += 1;
            }
        }
        WindowFunc::CumeDist => {
            let total = count_run_rows(run, stored_width, limits)?;
            for_each_peer_group(
                spec,
                run,
                stored_width,
                scope,
                limits,
                |_, end, group, limits| {
                    let value = share_of_rows(&spec.data_type, end, total)?;
                    group.for_each(|_, stored| {
                        limits.cancel.check()?;
                        push_window_result(writer, &stored.values, value.clone())
                    })
                },
            )?;
        }
        WindowFunc::Ntile => {
            let mut first_argument = None;
            let total = for_each_run_row(run, stored_width, limits, |index, stored, _limits| {
                if index == 0 {
                    let base = window_base_row(stored);
                    first_argument = Some(argument(spec, 0, &base)?);
                }
                Ok(())
            })?;
            let Some(argument_value) = first_argument else {
                return Ok(());
            };
            if argument_value.is_null() {
                for_each_run_row(run, stored_width, limits, |_, stored, _limits| {
                    push_window_result(writer, &stored.values, Value::Null)
                })?;
                return Ok(());
            }
            let buckets_value = E::value_to_i64(&argument_value, "NTILE")?;
            if buckets_value <= 0 {
                return Err(DbError::WindowArgument {
                    function: "NTILE",
                    requested: buckets_value,
                });
            }
            let buckets = usize::try_from(buckets_value).unwrap_or(usize::MAX);
            let size = total / buckets;
            let extra = total % buckets;
            let boundary = extra * (size + 1);
            for_each_run_row(run, stored_width, limits, |index, stored, _limits| {
                let bucket = if index < boundary {
                    index / (size + 1)
                } else {
                    extra + (index - boundary) / size.max(1)
                };
                push_window_result(writer, &stored.values, Value::Int64(bucket as i64 + 1))
            })?;
        }
        WindowFunc::Lag | WindowFunc::Lead => {
            let total = count_run_rows(run, stored_width, limits)?;
            let candidates = window_candidates(spec, run, total, stored_width, limits)?;
            let mut requests = WindowRequestSorter::new(Arc::clone(scope), 1 + stored_width);
            for_each_run_row(run, stored_width, limits, |index, stored, limits| {
                let base = window_base_row(stored);
                let offset = match spec.args.get(1) {
                    Some(_) => {
                        let value = argument(spec, 1, &base)?;
                        if value.is_null() {
                            return push_window_result(writer, &stored.values, Value::Null);
                        }
                        E::value_to_i64(&value, "LAG/LEAD")?
                    }
                    None => 1,
                };
                match candidates.away(spec, index, offset) {
                    Some(target) => {
                        let mut values = Vec::with_capacity(1 + stored.values.len());
                        values.push(Value::Int64(target as i64));
                        values.extend_from_slice(&stored.values);
                        requests.push(Row::new(values), limits)
                    }
                    None => {
                        let value = argument(spec, 2, &base)?;
                        push_window_result(writer, &stored.values, value)
                    }
                }
            })?;
            let merge = requests.finish(limits)?;
            limits.release_workspace(candidates.charged());
            resolve_window_lookups(spec, run, stored_width, limits, writer, merge)?;
        }
        WindowFunc::FirstValue | WindowFunc::LastValue | WindowFunc::NthValue => {
            let total = count_run_rows(run, stored_width, limits)?;
            let mut requests = WindowRequestSorter::new(Arc::clone(scope), 1 + stored_width);
            let candidates = window_candidates(spec, run, total, stored_width, limits)?;
            let process = |_: usize,
                           frame: (usize, usize),
                           stored: &Row,
                           limits: &mut OperatorLimits|
             -> Result<(), DbError> {
                if let Some(target) = candidates.in_frame(spec, frame, &window_base_row(stored))? {
                    let mut values = Vec::with_capacity(1 + stored.values.len());
                    values.push(Value::Int64(target as i64));
                    values.extend_from_slice(&stored.values);
                    requests.push(Row::new(values), limits)
                } else {
                    push_window_result(writer, &stored.values, Value::Null)
                }
            };
            drive_window_rows(spec, run, total, stored_width, scope, limits, process)?;
            let merge = requests.finish(limits)?;
            limits.release_workspace(candidates.charged());
            resolve_window_lookups(spec, run, stored_width, limits, writer, merge)?;
        }
        WindowFunc::RatioToReport => {
            let mut total = Value::Int64(0);
            for_each_run_row(run, stored_width, limits, |_, stored, _limits| {
                let base = window_base_row(stored);
                let value = argument(spec, 0, &base)?;
                total = add_to_total(std::mem::replace(&mut total, Value::Null), &value)?;
                Ok(())
            })?;
            for_each_run_row(run, stored_width, limits, |_, stored, _limits| {
                let base = window_base_row(stored);
                let value = argument(spec, 0, &base)?;
                let result = share_of_total(&spec.data_type, &value, &total)?;
                push_window_result(writer, &stored.values, result)
            })?;
        }
        WindowFunc::Aggregate(aggregate) => {
            evaluate_spilled_aggregate(spec, aggregate, run, stored_width, scope, limits, writer)?;
        }
    }
    Ok(())
}

/// `part` rows of `whole`, exact or binary as the window's type says. The
/// share of no rows is zero.
fn share_of_rows(data_type: &DataType, part: usize, whole: usize) -> Result<Value, DbError> {
    if whole == 0 {
        return share_of_total(data_type, &Value::Int64(0), &Value::Int64(1));
    }
    share_of_total(
        data_type,
        &Value::Int64(part as i64),
        &Value::Int64(whole as i64),
    )
}

fn add_to_total(total: Value, value: &Value) -> Result<Value, DbError> {
    if value.is_null() {
        return Ok(total);
    }
    numeric_binary(&total, value, NumericOp::Add)
}

/// `value / total`, NULL for a NULL value or a total of zero.
fn share_of_total(data_type: &DataType, value: &Value, total: &Value) -> Result<Value, DbError> {
    if value.is_null() || total.truthy() != Some(true) {
        return Ok(Value::Null);
    }
    if data_type.is_decimal() {
        return numeric_binary(value, total, NumericOp::Div);
    }
    let double = |value: &Value| value_to_f64(value, "window fraction");
    Ok(Value::Float64(double(value)? / double(total)?))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_spilled_aggregate<E: VolcanoExpr>(
    spec: &WindowSpec<E>,
    aggregate: &AggregateSpec<E>,
    run: &SpillRun,
    stored_width: usize,
    scope: &Arc<SpillScope>,
    limits: &mut OperatorLimits,
    writer: &mut SpillRunWriter,
) -> Result<(), DbError> {
    if (aggregate.distinct && aggregate.arg.is_some())
        || matches!(
            aggregate.func,
            AggregateFunc::ListAgg | AggregateFunc::MySql(..) | AggregateFunc::Percentile { .. }
        )
    {
        return Err(DbError::ResourceExceeded(
            "window aggregate requires unbounded frame state for an oversized partition".into(),
        ));
    }
    let total = count_run_rows(run, stored_width, limits)?;
    let growing = spec
        .frame
        .as_ref()
        .is_none_or(|frame| matches!(frame.start, FrameBound::UnboundedPreceding));
    if growing {
        let mut state = AggState::<E>::new(aggregate);
        let mut filled = 0usize;
        let mut frame_scanner = RunScanner::new(&run.files, stored_width);
        let process = |_: usize,
                       (lo, hi): (usize, usize),
                       stored: &Row,
                       limits: &mut OperatorLimits|
         -> Result<(), DbError> {
            debug_assert_eq!(lo, 0, "a growing frame starts the partition");
            while filled < hi {
                let row = frame_scanner.next_row()?.ok_or_else(|| {
                    DbError::Internal("window frame read past partition end".into())
                })?;
                limits.cancel.check()?;
                let base = window_base_row(&row);
                state.update(aggregate, &base)?;
                filled += 1;
            }
            let value = state.finish()?;
            push_window_result(writer, &stored.values, value)
        };
        drive_window_rows(spec, run, total, stored_width, scope, limits, process)?;
    } else {
        let mut frame_rows: VecDeque<Row> = VecDeque::new();
        let mut buf_start = 0usize;
        let mut source_pos = 0usize;
        let mut source_scanner = RunScanner::new(&run.files, stored_width);
        let mut rescan = false;
        let process = |_: usize,
                       (lo, hi): (usize, usize),
                       stored: &Row,
                       limits: &mut OperatorLimits|
         -> Result<(), DbError> {
            let mut state = AggState::<E>::new(aggregate);
            if !rescan {
                while buf_start < lo && buf_start < source_pos {
                    let row = frame_rows.pop_front().expect("buffered frame row");
                    limits.release_workspace(estimate_row_bytes(&row));
                    buf_start += 1;
                }
                let mut skipped = 0usize;
                while buf_start < lo {
                    let _ = source_scanner.next_row()?.ok_or_else(|| {
                        DbError::Internal("window frame skip past partition end".into())
                    })?;
                    source_pos += 1;
                    buf_start += 1;
                    skipped += 1;
                    if skipped.is_multiple_of(256) {
                        limits.cancel.check()?;
                    }
                }
                let mut filled = 0usize;
                while source_pos < hi {
                    let row = source_scanner.next_row()?.ok_or_else(|| {
                        DbError::Internal("window frame read past partition end".into())
                    })?;
                    let bytes = estimate_row_bytes(&row);
                    if limits.charged_bytes().saturating_add(bytes) > limits.budget_bytes {
                        rescan = true;
                        break;
                    }
                    limits.charge_workspace(bytes, "window")?;
                    frame_rows.push_back(row);
                    source_pos += 1;
                    filled += 1;
                    if filled.is_multiple_of(256) {
                        limits.cancel.check()?;
                    }
                }
                if !rescan {
                    for (position, row) in frame_rows.iter().enumerate() {
                        if position % 256 == 0 {
                            limits.cancel.check()?;
                        }
                        let base = window_base_row(row);
                        state.update(aggregate, &base)?;
                    }
                    let value = state.finish()?;
                    return push_window_result(writer, &stored.values, value);
                }
                for row in frame_rows.drain(..) {
                    limits.release_workspace(estimate_row_bytes(&row));
                }
            }
            let mut scanner = RunScanner::new(&run.files, stored_width);
            for skipped in 0..lo {
                let _ = scanner.next_row()?.ok_or_else(|| {
                    DbError::Internal("window frame skip past partition end".into())
                })?;
                if skipped % 256 == 0 {
                    limits.cancel.check()?;
                }
            }
            let mut work = 0usize;
            for _ in lo..hi {
                let row = scanner.next_row()?.ok_or_else(|| {
                    DbError::Internal("window frame read past partition end".into())
                })?;
                work += 1;
                if work.is_multiple_of(256) {
                    limits.cancel.check()?;
                }
                let base = window_base_row(&row);
                state.update(aggregate, &base)?;
            }
            let value = state.finish()?;
            push_window_result(writer, &stored.values, value)
        };
        drive_window_rows(spec, run, total, stored_width, scope, limits, process)?;
        if !rescan {
            for row in frame_rows.iter() {
                limits.release_workspace(estimate_row_bytes(row));
            }
        }
    }
    Ok(())
}
