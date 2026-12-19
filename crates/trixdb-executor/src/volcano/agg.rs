//! Hash aggregation execution operator.

use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};

use super::{
    Executor, FxHashMap, FxHasher, KeyDomain, OperatorLimits, RowBuf, VolcanoExpr, coerce_key_row,
    compare_keys_for_sort, estimate_row_bytes, hash_key_position, hash_key_row, key_position_eq,
    key_rows_equal, sort_domain,
};
use crate::operators::{
    SpillMerge, SpillRun, SpillRunWriter, compact_spill_runs, compare_rows_for_sort,
};
use crate::spill::SpillScope;
use trixdb_ir::expr::{BoundExpr, SortKey};
use trixdb_ir::mysql::{Accumulator, AggregateKind};
use trixdb_ir::spec::{AggregateFunc, AggregateSpec, OrderedAggregate};

/// A grouping-set group: set index, group key, first row and its accumulators.
type Group<E> = (usize, Vec<Value>, Row, Vec<AggState<E>>);

pub struct HashAggregateExec<E: VolcanoExpr> {
    input: Option<Box<dyn Executor>>,
    input_width: usize,
    group_exprs: Vec<E>,
    key_domains: Vec<KeyDomain>,
    grouping_sets: Option<Vec<Vec<usize>>>,
    aggregates: Vec<AggregateSpec<E>>,
    output_exprs: Vec<E>,
    having: Option<E>,
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
    initialized: bool,
    carry_input_row: bool,
    limits: OperatorLimits,
    spill_active: bool,
    spill_merge: Option<SpillMerge>,
    spill_memory: Vec<Row>,
    spill_memory_pos: usize,
    spill_keys: Vec<SortKey>,
    spill_domains: Vec<Option<Domain>>,
    spill_key_domains: Vec<KeyDomain>,
    spill_group_count: usize,
    spill_mask: Option<Vec<bool>>,
    spill_current_key: Option<Vec<Value>>,
    spill_states: Vec<AggState<E>>,
    spill_base_row: Row,
    spill_group_charge: u64,
    examined: u64,
}

impl<E: VolcanoExpr> HashAggregateExec<E> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        input: Box<dyn Executor>,
        input_width: usize,
        group_exprs: Vec<E>,
        grouping_sets: Option<Vec<Vec<usize>>>,
        aggregates: Vec<AggregateSpec<E>>,
        output_exprs: Vec<E>,
        having: Option<E>,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        let key_domains = group_exprs
            .iter()
            .map(|expr| KeyDomain::of(&expr.expr_type()))
            .collect();
        Self {
            input: Some(input),
            input_width,
            group_exprs,
            key_domains,
            grouping_sets,
            aggregates,
            output_exprs,
            having,
            schema,
            rows: VecDeque::new(),
            initialized: false,
            carry_input_row: false,
            limits: OperatorLimits::default(),
            spill_active: false,
            spill_merge: None,
            spill_memory: Vec::new(),
            spill_memory_pos: 0,
            spill_keys: Vec::new(),
            spill_domains: Vec::new(),
            spill_key_domains: Vec::new(),
            spill_group_count: 0,
            spill_mask: None,
            spill_current_key: None,
            spill_states: Vec::new(),
            spill_base_row: Row::new(Vec::new()),
            spill_group_charge: 0,
            examined: 0,
        }
    }

    pub fn with_input_carry(mut self) -> Self {
        self.carry_input_row = true;
        self
    }

    /// Attach cancellation and a byte budget over the grouping workspace.
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    fn initialize(&mut self) -> Result<(), DbError> {
        let Some(mut input) = self.input.take() else {
            return Ok(());
        };
        if !self.group_exprs.is_empty() && self.limits.spill_scope().is_some() {
            return self.initialize_spilled(input);
        }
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
                && self.output_exprs.iter().all(|expr| expr.is_aggregate_ref());
            if pure_count_star && let Some(count) = input.count_output_exact()? {
                let aggregate_values = vec![Value::Int64(count as i64)];
                let base_row = Row::new(vec![Value::Null; self.input_width]);
                let mut values = Vec::with_capacity(self.output_exprs.len());
                for expression in &self.output_exprs {
                    values.push(expression.eval_group(&base_row, &aggregate_values)?);
                }
                self.rows.push_back(Row::new(values));
                self.initialized = true;
                return Ok(());
            }
            let mut row_count = 0usize;
            let mut states: Vec<AggState<E>> =
                self.aggregates.iter().map(AggState::<E>::new).collect();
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
                .map(AggState::<E>::finish)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(having) = &self.having
                && having.eval_group(&base_row, &aggregate_values)?.truthy() != Some(true)
            {
                self.initialized = true;
                return Ok(());
            }
            {
                let mut values = Vec::with_capacity(self.output_exprs.len());
                for expression in &self.output_exprs {
                    values.push(expression.eval_group(&base_row, &aggregate_values)?);
                }
                if self.carry_input_row {
                    values.extend(base_row.values);
                }
                self.rows.push_back(Row::new(values));
            }
            self.initialized = true;
            return Ok(());
        }
        if let Some(sets) = self.grouping_sets.clone() {
            return self.initialize_grouping_sets(input, &sets);
        }
        // Retention mask: the representative row survives only for output and
        // HAVING evaluation, so positions neither references are stored as
        // NULL — same width (positional evaluation), no payload retention.
        let mut referenced: Vec<usize> = Vec::new();
        for expression in &self.output_exprs {
            expression.collect_columns(&mut referenced);
        }
        if let Some(having) = &self.having {
            having.collect_columns(&mut referenced);
        }
        let mut retention_mask = vec![false; self.input_width];
        // carry_input_row appends the entire representative row downstream,
        // so every position is live and masking would corrupt output. Grouping
        // sets also reconstruct group key values from the representative row.
        let mut mask_applicable = !self.carry_input_row && self.grouping_sets.is_none();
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
                    .map(
                        |(value, kept)| {
                            if *kept { value.clone() } else { Value::Null }
                        },
                    )
                    .collect(),
            )
        };

        let mut groups: Vec<(Vec<Value>, Row, Vec<AggState<E>>)> = Vec::new();
        // Single exact-integer / exact-string key specializations: typed map
        // plus a separate NULL slot, no per-row key vector, coercion or Value
        // hashing on hot GROUP BY paths (P3.2 / Goal 3).
        let single_int_key = self.group_exprs.len() == 1 && self.key_domains[0] == KeyDomain::INT;
        let single_str_key = !single_int_key
            && self.group_exprs.len() == 1
            && self.key_domains[0] == KeyDomain::Opaque
            && matches!(self.group_exprs[0].expr_type(), DataType::Varchar { .. });
        let single_key_col = if single_int_key || single_str_key {
            self.group_exprs[0].column_index()
        } else {
            None
        };
        let mut int_map: FxHashMap<i64, usize> = FxHashMap::default();
        let mut str_map: FxHashMap<String, usize> = FxHashMap::default();
        let mut null_group: Option<usize> = None;
        let mut hash_table: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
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
            let key_bytes = key
                .iter()
                .map(|v| estimate_row_bytes(&Row::new(vec![v.clone()])))
                .sum::<u64>();
            limits.charge_workspace(
                key_bytes + estimate_row_bytes(representative) + (state_count as u64) * 128,
                "hash aggregate",
            )
        };
        input.drain(&mut |row| {
            row_count += 1;
            limits.poll_cancel(row_count as u64)?;
            let index = if single_int_key {
                let int_key = if let Some(col_idx) = single_key_col {
                    match &row.values[col_idx] {
                        Value::Int64(key) => Some(*key),
                        Value::Bool(key) => Some(i64::from(*key)),
                        Value::Null => None,
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )));
                        }
                    }
                } else {
                    match group_exprs[0].eval_row(row)? {
                        Value::Int64(key) => Some(key),
                        Value::Bool(key) => Some(i64::from(key)),
                        Value::Null => None,
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )));
                        }
                    }
                };
                match int_key {
                    Some(key) => match int_map.get(&key) {
                        Some(index) => *index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            charge_group(
                                limits,
                                &[Value::Int64(key)],
                                &representative,
                                aggregates.len(),
                            )?;
                            groups.push((
                                vec![Value::Int64(key)],
                                representative,
                                aggregates.iter().map(AggState::<E>::new).collect(),
                            ));
                            int_map.insert(key, index);
                            index
                        }
                    },
                    None => match null_group {
                        Some(index) => index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            charge_group(
                                limits,
                                &[Value::Null],
                                &representative,
                                aggregates.len(),
                            )?;
                            groups.push((
                                vec![Value::Null],
                                representative,
                                aggregates.iter().map(AggState::<E>::new).collect(),
                            ));
                            null_group = Some(index);
                            index
                        }
                    },
                }
            } else if single_str_key {
                let eval_holder;
                let value_ref = if let Some(col_idx) = single_key_col {
                    &row.values[col_idx]
                } else {
                    eval_holder = group_exprs[0].eval_row(row)?;
                    &eval_holder
                };
                match value_ref {
                    Value::Varchar(s) => match str_map.get(s.as_str()) {
                        Some(index) => *index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            let owned_key = Value::Varchar(s.clone());
                            charge_group(
                                limits,
                                std::slice::from_ref(&owned_key),
                                &representative,
                                aggregates.len(),
                            )?;
                            groups.push((
                                vec![owned_key],
                                representative,
                                aggregates.iter().map(AggState::<E>::new).collect(),
                            ));
                            str_map.insert(s.clone(), index);
                            index
                        }
                    },
                    Value::Null => match null_group {
                        Some(index) => index,
                        None => {
                            let index = groups.len();
                            let representative = mask_row(row);
                            charge_group(
                                limits,
                                &[Value::Null],
                                &representative,
                                aggregates.len(),
                            )?;
                            groups.push((
                                vec![Value::Null],
                                representative,
                                aggregates.iter().map(AggState::<E>::new).collect(),
                            ));
                            null_group = Some(index);
                            index
                        }
                    },
                    other => {
                        let key = vec![other.clone()];
                        let hash = hash_key_row(&key, key_domains);
                        let group_index = hash_table.get(&hash).and_then(|candidates| {
                            candidates.iter().copied().find(|index| {
                                groups.get(*index).is_some_and(|(existing, _, _)| {
                                    key_rows_equal(existing, &key, key_domains)
                                })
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
                                    aggregates.iter().map(AggState::<E>::new).collect(),
                                ));
                                hash_table.entry(hash).or_default().push(index);
                                index
                            }
                        }
                    }
                }
            } else {
                // The row's key is coerced into scratch slots that keep their
                // allocations; only a new group copies it.
                key_scratch.resize(group_exprs.len(), Value::Null);
                for ((expression, domain), slot) in group_exprs
                    .iter()
                    .zip(key_domains)
                    .zip(key_scratch.iter_mut())
                {
                    let value = expression.eval_borrow(row)?;
                    domain.coerce_into(&value, slot)?;
                }
                let key = &key_scratch;
                let hash = hash_key_row(key, key_domains);
                let group_index = hash_table.get(&hash).and_then(|candidates| {
                    candidates.iter().copied().find(|index| {
                        groups.get(*index).is_some_and(|(existing, _, _)| {
                            key_rows_equal(existing, key, key_domains)
                        })
                    })
                });
                match group_index {
                    Some(index) => index,
                    None => {
                        let index = groups.len();
                        let representative = mask_row(row);
                        charge_group(limits, key, &representative, aggregates.len())?;
                        groups.push((
                            key.clone(),
                            representative,
                            aggregates.iter().map(AggState::<E>::new).collect(),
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
                self.aggregates.iter().map(AggState::<E>::new).collect(),
            ));
        }
        let _ = row_count;

        for (_, base_row, states) in groups {
            let aggregate_values = states
                .iter()
                .map(AggState::<E>::finish)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(having) = &self.having
                && having.eval_group(&base_row, &aggregate_values)?.truthy() != Some(true)
            {
                continue;
            }
            let mut values = Vec::with_capacity(self.output_exprs.len());
            for expression in &self.output_exprs {
                values.push(expression.eval_group(&base_row, &aggregate_values)?);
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

impl<E: VolcanoExpr> HashAggregateExec<E> {
    fn initialize_grouping_sets(
        &mut self,
        mut input: Box<dyn Executor>,
        sets: &[Vec<usize>],
    ) -> Result<(), DbError> {
        if sets.is_empty() {
            return Err(DbError::Internal(
                "GROUP BY produced no grouping sets".into(),
            ));
        }
        let masks = grouping_masks(sets, self.group_exprs.len())?;
        let mut groups: Vec<Group<E>> = Vec::new();
        {
            let mut hash_tables: Vec<FxHashMap<u64, Vec<usize>>> =
                (0..masks.len()).map(|_| FxHashMap::default()).collect();
            let group_exprs = &self.group_exprs;
            let key_domains = &self.key_domains;
            let aggregates = &self.aggregates;
            let limits = &mut self.limits;
            let mut row_count = 0usize;
            input.drain(&mut |row| {
                row_count += 1;
                limits.poll_cancel(row_count as u64)?;
                let mut raw = Vec::with_capacity(group_exprs.len());
                for expr in group_exprs {
                    raw.push(expr.eval_row(row)?);
                }
                for (set_id, active) in masks.iter().enumerate() {
                    let mut key_values = Vec::with_capacity(group_exprs.len());
                    for (value, active) in raw.iter().zip(active) {
                        key_values.push(if *active { value.clone() } else { Value::Null });
                    }
                    let key = coerce_key_row(&key_values, key_domains)?;
                    let hash = hash_key_row(&key, key_domains);
                    let table = &mut hash_tables[set_id];
                    let existing = table.get(&hash).and_then(|candidates| {
                        candidates.iter().copied().find(|index| {
                            groups.get(*index).is_some_and(|(_, existing_key, _, _)| {
                                key_rows_equal(existing_key, &key, key_domains)
                            })
                        })
                    });
                    let index = match existing {
                        Some(index) => index,
                        None => {
                            let index = groups.len();
                            let representative = row.clone();
                            let key_bytes = key
                                .iter()
                                .map(|value| estimate_row_bytes(&Row::new(vec![value.clone()])))
                                .sum::<u64>();
                            limits.charge_workspace(
                                key_bytes
                                    + estimate_row_bytes(&representative)
                                    + (aggregates.len() as u64) * 128,
                                "hash aggregate",
                            )?;
                            groups.push((
                                set_id,
                                key,
                                representative,
                                aggregates.iter().map(AggState::<E>::new).collect(),
                            ));
                            table.entry(hash).or_default().push(index);
                            index
                        }
                    };
                    let (_, _, _, states) = &mut groups[index];
                    for (state, spec) in states.iter_mut().zip(aggregates) {
                        state.update(spec, row)?;
                    }
                }
                Ok(())
            })?;
            let _ = row_count;
        }
        // Emit full detail groups before their super-aggregates. A later
        // ORDER BY is stable, so equal sorting keys keep this order.
        groups.sort_by_key(|group| group.0);
        for (set_id, _key, base_row, states) in groups {
            let aggregate_values = states
                .iter()
                .map(AggState::<E>::finish)
                .collect::<Result<Vec<_>, _>>()?;
            let eval_row = grouping_eval_row(&self.group_exprs, &base_row, &masks[set_id])?;
            if let Some(having) = &self.having
                && having.eval_group(&eval_row, &aggregate_values)?.truthy() != Some(true)
            {
                continue;
            }
            let mut values = Vec::with_capacity(self.output_exprs.len());
            for expression in &self.output_exprs {
                values.push(expression.eval_group(&eval_row, &aggregate_values)?);
            }
            if self.carry_input_row {
                values.extend(base_row.values);
            }
            self.rows.push_back(Row::new(values));
        }
        self.initialized = true;
        Ok(())
    }

    fn initialize_spilled(&mut self, mut input: Box<dyn Executor>) -> Result<(), DbError> {
        let scope = Arc::clone(
            self.limits
                .spill_scope()
                .expect("caller checked spill scope"),
        );
        let grouping_sets = self.grouping_sets.clone();
        let grouping_active = grouping_sets.is_some();
        let masks = grouping_sets
            .as_deref()
            .map(|sets| grouping_masks(sets, self.group_exprs.len()))
            .transpose()?;
        let group_count = self.group_exprs.len();
        let key_len = if grouping_active {
            group_count + 1
        } else {
            group_count
        };
        let keys: Vec<SortKey> = if grouping_active {
            std::iter::once(SortKey {
                expr: BoundExpr::column(0, DataType::Int64, String::new()),
                desc: false,
                nulls_first: true,
            })
            .chain(
                self.group_exprs
                    .iter()
                    .enumerate()
                    .map(|(index, expr)| SortKey {
                        expr: BoundExpr::column(index + 1, expr.expr_type(), String::new()),
                        desc: false,
                        nulls_first: true,
                    }),
            )
            .collect()
        } else {
            self.group_exprs
                .iter()
                .enumerate()
                .map(|(index, expr)| SortKey {
                    expr: BoundExpr::column(index, expr.expr_type(), String::new()),
                    desc: false,
                    nulls_first: true,
                })
                .collect()
        };
        let domains: Vec<Option<Domain>> = keys
            .iter()
            .map(|key| sort_domain(&key.expr.expr_type()))
            .collect();
        let key_domains: Vec<KeyDomain> = if grouping_active {
            std::iter::once(KeyDomain::INT)
                .chain(self.key_domains.iter().copied())
                .collect()
        } else {
            self.key_domains.clone()
        };
        let mask = if grouping_active {
            None
        } else {
            self.retention_mask()
        };
        let budget = self.limits.budget_bytes;
        let mut rows: Vec<Row> = Vec::new();
        let mut runs: Vec<SpillRun> = Vec::new();
        let mut spilled = false;
        let mut buf = RowBuf::with_capacity(self.input_width);
        while input.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let input_row = buf.as_row();
            let raw_values: Vec<Value> = if masks.is_some() {
                let mut raw = Vec::with_capacity(group_count);
                for expr in &self.group_exprs {
                    raw.push(expr.eval_row(input_row)?);
                }
                raw
            } else {
                Vec::new()
            };
            let set_count = masks.as_ref().map_or(1, Vec::len);
            for set_id in 0..set_count {
                let key_values: Vec<Value> = if let Some(masks) = &masks {
                    let mut values = Vec::with_capacity(key_len);
                    values.push(Value::Int64(set_id as i64));
                    for (value, active) in raw_values.iter().zip(&masks[set_id]) {
                        values.push(if *active { value.clone() } else { Value::Null });
                    }
                    values
                } else {
                    let mut values = Vec::with_capacity(group_count);
                    for expr in &self.group_exprs {
                        values.push(expr.eval_row(input_row)?);
                    }
                    values
                };
                let key = coerce_key_row(&key_values, &key_domains)?;
                let mut tuple_values = Vec::with_capacity(key_len + self.input_width);
                tuple_values.extend(key);
                tuple_values.extend_from_slice(&input_row.values);
                let row = Row::new(tuple_values);
                let row_bytes = estimate_row_bytes(&row);
                if !rows.is_empty()
                    && self.limits.charged_bytes().saturating_add(row_bytes) > budget
                {
                    flush_group_rows(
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
                    let mut writer = SpillRunWriter::new(Arc::clone(&scope));
                    self.limits.cancel.check()?;
                    writer.push(&row)?;
                    runs.push(SpillRun {
                        files: writer.finish()?,
                    });
                    spilled = true;
                    continue;
                }
                self.limits.charge_workspace(row_bytes, "hash aggregate")?;
                rows.push(row);
            }
        }
        if !spilled {
            sort_group_rows(&mut rows, &keys, &domains)?;
            self.spill_memory = rows;
            self.spill_memory_pos = 0;
        } else {
            flush_group_rows(
                &scope,
                &mut rows,
                &mut runs,
                &keys,
                &domains,
                &mut self.limits,
            )?;
            if !runs.is_empty() {
                let runs = compact_spill_runs(
                    Arc::clone(&scope),
                    runs,
                    key_len + self.input_width,
                    &keys,
                    &domains,
                    &self.limits.cancel,
                )?;
                self.spill_merge = Some(SpillMerge::new(runs, key_len + self.input_width)?);
            }
        }
        self.spill_keys = keys;
        self.spill_domains = domains;
        self.spill_key_domains = key_domains;
        self.spill_group_count = key_len;
        self.spill_mask = mask;
        self.spill_current_key = None;
        self.spill_states.clear();
        self.spill_base_row = Row::new(Vec::new());
        self.spill_group_charge = 0;
        self.spill_active = true;
        self.initialized = true;
        Ok(())
    }

    fn retention_mask(&self) -> Option<Vec<bool>> {
        let mut referenced: Vec<usize> = Vec::new();
        for expression in &self.output_exprs {
            expression.collect_columns(&mut referenced);
        }
        if let Some(having) = &self.having {
            having.collect_columns(&mut referenced);
        }
        let mut retention_mask = vec![false; self.input_width];
        let mut mask_applicable = !self.carry_input_row && self.grouping_sets.is_none();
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
        mask_applicable.then_some(retention_mask)
    }

    fn next_spill_tuple(&mut self) -> Result<Option<Row>, DbError> {
        if self.spill_merge.is_some() {
            let next = {
                let merge = self.spill_merge.as_mut().expect("checked above");
                merge.next_row(&self.spill_keys, &self.spill_domains)
            };
            return match next {
                Ok(Some(row)) => Ok(Some(row)),
                Ok(None) => {
                    self.spill_merge = None;
                    Ok(None)
                }
                Err(error) => {
                    self.spill_merge = None;
                    Err(error)
                }
            };
        }
        if self.spill_memory_pos < self.spill_memory.len() {
            let position = self.spill_memory_pos;
            self.spill_memory_pos += 1;
            let bytes = estimate_row_bytes(&self.spill_memory[position]);
            let row = std::mem::replace(&mut self.spill_memory[position], Row::new(Vec::new()));
            self.limits.release_workspace(bytes);
            return Ok(Some(row));
        }
        Ok(None)
    }

    fn start_spill_group(&mut self, key: Vec<Value>, input_row: &Row) -> Result<(), DbError> {
        let base_row = match self.spill_mask.as_deref() {
            Some(mask) => Row::new(
                input_row
                    .values
                    .iter()
                    .zip(mask)
                    .map(
                        |(value, kept)| {
                            if *kept { value.clone() } else { Value::Null }
                        },
                    )
                    .collect(),
            ),
            None => input_row.clone(),
        };
        let key_bytes: u64 = key
            .iter()
            .map(|value| estimate_row_bytes(&Row::new(vec![value.clone()])))
            .sum();
        let charge =
            key_bytes + estimate_row_bytes(&base_row) + (self.aggregates.len() as u64) * 128;
        self.limits.charge_workspace(charge, "hash aggregate")?;
        self.spill_group_charge = charge;
        self.spill_current_key = Some(key);
        self.spill_base_row = base_row;
        self.spill_states = self.aggregates.iter().map(AggState::new).collect();
        for (state, spec) in self.spill_states.iter_mut().zip(&self.aggregates) {
            state.update(spec, input_row)?;
        }
        Ok(())
    }

    fn finish_spill_group(&mut self) -> Result<Option<Row>, DbError> {
        let key = self.spill_current_key.take();
        let base_row = std::mem::replace(&mut self.spill_base_row, Row::new(Vec::new()));
        let states = std::mem::take(&mut self.spill_states);
        let aggregate_values = states
            .iter()
            .map(AggState::<E>::finish)
            .collect::<Result<Vec<_>, _>>()?;
        let charge = std::mem::take(&mut self.spill_group_charge);
        self.limits.release_workspace(charge);
        let eval_row = if let Some(sets) = &self.grouping_sets {
            let set_id = match key.as_deref().and_then(|key| key.first()) {
                Some(Value::Int64(set_id)) if *set_id >= 0 => *set_id as usize,
                _ => {
                    return Err(DbError::Internal(
                        "spilled group is missing its grouping set".into(),
                    ));
                }
            };
            let set = sets.get(set_id).ok_or_else(|| {
                DbError::Internal(format!("spilled grouping set {set_id} out of range"))
            })?;
            let active = grouping_mask(set, self.group_exprs.len())?;
            grouping_eval_row(&self.group_exprs, &base_row, &active)?
        } else {
            base_row.clone()
        };
        if let Some(having) = &self.having
            && having.eval_group(&eval_row, &aggregate_values)?.truthy() != Some(true)
        {
            return Ok(None);
        }
        let mut values = Vec::with_capacity(self.output_exprs.len());
        for expression in &self.output_exprs {
            values.push(expression.eval_group(&eval_row, &aggregate_values)?);
        }
        if self.carry_input_row {
            values.extend(base_row.values);
        }
        Ok(Some(Row::new(values)))
    }

    fn next_spilled_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            let next = self.next_spill_tuple()?;
            match next {
                Some(tuple) => {
                    self.limits.cancel.check()?;
                    let group_count = self.spill_group_count;
                    let key = tuple.values[..group_count].to_vec();
                    let input_row = Row::new(tuple.values[group_count..].to_vec());
                    let same = self.spill_current_key.as_ref().is_some_and(|current| {
                        key_rows_equal(current, &key, &self.spill_key_domains)
                    });
                    let mut finished = None;
                    if same {
                        for (state, spec) in self.spill_states.iter_mut().zip(&self.aggregates) {
                            state.update(spec, &input_row)?;
                        }
                    } else {
                        if self.spill_current_key.is_some() {
                            finished = self.finish_spill_group()?;
                        }
                        self.start_spill_group(key, &input_row)?;
                    }
                    if let Some(row) = finished {
                        *out.values_mut() = row.values;
                        return Ok(true);
                    }
                }
                None => {
                    if self.spill_current_key.is_some()
                        && let Some(row) = self.finish_spill_group()?
                    {
                        *out.values_mut() = row.values;
                        return Ok(true);
                    }
                    self.spill_active = false;
                    return Ok(false);
                }
            }
        }
    }
}

fn grouping_mask(set: &[usize], count: usize) -> Result<Vec<bool>, DbError> {
    let mut active = vec![false; count];
    for &index in set {
        let slot = active
            .get_mut(index)
            .ok_or_else(|| DbError::Internal(format!("grouping set index {index} out of range")))?;
        *slot = true;
    }
    Ok(active)
}

fn grouping_masks(sets: &[Vec<usize>], count: usize) -> Result<Vec<Vec<bool>>, DbError> {
    sets.iter().map(|set| grouping_mask(set, count)).collect()
}

/// The representative row extended with the synthetic key and flag columns
/// grouped output expressions read: one key value per GROUP BY expression
/// (NULL when rolled up) followed by one super-aggregate flag per expression.
fn grouping_eval_row<E: VolcanoExpr>(
    group_exprs: &[E],
    base_row: &Row,
    active: &[bool],
) -> Result<Row, DbError> {
    let mut values = base_row.values.clone();
    let mut raw = Vec::with_capacity(group_exprs.len());
    for expr in group_exprs {
        raw.push(expr.eval_row(base_row)?);
    }
    for (value, active) in raw.into_iter().zip(active) {
        values.push(if *active { value } else { Value::Null });
    }
    for active in active {
        values.push(Value::Int64(if *active { 0 } else { 1 }));
    }
    Ok(Row::new(values))
}

fn sort_group_rows(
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

fn flush_group_rows(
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
    sort_group_rows(rows, keys, domains)?;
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

impl<E: VolcanoExpr> Executor for HashAggregateExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.initialized {
            self.initialize()?;
        }
        if self.spill_active {
            return self.next_spilled_into(out);
        }
        match self.rows.pop_front() {
            Some(row) => {
                *out.values_mut() = row.values;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

#[derive(Debug)]
pub struct AggState<E: VolcanoExpr> {
    func: AggregateFunc,
    count: u64,
    sum: Value,
    extreme: Value,
    /// Domain of a `MIN`/`MAX` argument, the one predicates and sorts use.
    extreme_domain: Option<Domain>,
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
    distinct_buckets: FxHashMap<u64, Vec<usize>>,
    /// Order-sensitive aggregates keep their non-null inputs, each with its
    /// `WITHIN GROUP` key values.
    ordered: Option<Box<OrderedState<E>>>,
    /// `KEEP (DENSE_RANK FIRST|LAST ...)`: the aggregate runs over only the
    /// rows that rank first (or last).
    keep: Option<Box<KeepState<E>>>,
    /// MySQL's own aggregates keep their own state.
    mysql: Option<Box<Accumulator>>,
}

#[derive(Debug)]
struct KeepState<E: VolcanoExpr> {
    first: bool,
    best: Option<Vec<Value>>,
    inner_spec: AggregateSpec<E>,
    inner: AggState<E>,
}

impl<E: VolcanoExpr> KeepState<E> {
    fn update(&mut self, spec: &AggregateSpec<E>, row: &Row) -> Result<(), DbError> {
        let Some(ordered) = spec.ordered.as_deref() else {
            return Ok(());
        };
        let keys = ordered
            .keys
            .iter()
            .map(|key| key.expr.eval_row(row))
            .collect::<Result<Vec<_>, _>>()?;
        let ordering = match &self.best {
            None => std::cmp::Ordering::Less,
            Some(best) => ordered
                .keys
                .iter()
                .zip(keys.iter().zip(best))
                .map(|(key, (x, y))| {
                    let domain = sort_domain(&key.expr.expr_type());
                    compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first)
                })
                .find(|ordering| ordering.is_ne())
                .unwrap_or(std::cmp::Ordering::Equal),
        };
        let better = if self.first {
            ordering == std::cmp::Ordering::Less
        } else {
            ordering == std::cmp::Ordering::Greater
        } || self.best.is_none();
        if better {
            self.inner = AggState::<E>::new(&self.inner_spec);
            self.best = Some(keys);
        } else if ordering != std::cmp::Ordering::Equal {
            return Ok(());
        }
        self.inner.update(&self.inner_spec, row)
    }
}

#[derive(Debug)]
struct OrderedState<E: VolcanoExpr> {
    spec: OrderedAggregate<E>,
    items: Vec<(Vec<Value>, Value)>,
}

/// Oracle's `VARCHAR2` limit on a `LISTAGG` result.
const LISTAGG_LIMIT: usize = 4000;

impl<E: VolcanoExpr> OrderedState<E> {
    fn sorted(&self) -> Vec<&(Vec<Value>, Value)> {
        let mut items: Vec<(usize, &(Vec<Value>, Value))> = self.items.iter().enumerate().collect();
        let domains: Vec<_> = self
            .spec
            .keys
            .iter()
            .map(|key| sort_domain(&key.expr.expr_type()))
            .collect();
        let reverse = self.spec.reverse_ties;
        items.sort_by(|(ai, a), (bi, b)| {
            self.spec
                .keys
                .iter()
                .zip(&domains)
                .zip(a.0.iter().zip(&b.0))
                .map(|((key, domain), (x, y))| {
                    compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first)
                })
                .find(|ordering| ordering.is_ne())
                .unwrap_or_else(|| {
                    if reverse {
                        bi.cmp(ai)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
        });
        items.into_iter().map(|(_, item)| item).collect()
    }

    fn list(&self) -> Result<Value, DbError> {
        if self.items.is_empty() {
            return Ok(Value::Null);
        }
        let parts: Vec<String> = self
            .sorted()
            .into_iter()
            .map(|(_, value)| E::display(value))
            .collect();
        let joined = parts.join(&self.spec.separator);
        if joined.len() > LISTAGG_LIMIT {
            return Err(DbError::AggregateOutputTooLong {
                function: "LISTAGG".into(),
                limit: LISTAGG_LIMIT as u64,
            });
        }
        Ok(Value::Varchar(joined))
    }

    fn percentile(&self, continuous: bool) -> Result<Value, DbError> {
        let items = self.sorted();
        let n = items.len();
        if n == 0 {
            return Ok(Value::Null);
        }
        let fraction = self.spec.fraction;
        if !continuous {
            // The first value whose cumulative distribution reaches it.
            let rank = (fraction * n as f64).ceil() as usize;
            return Ok(items[rank.clamp(1, n) - 1].1.clone());
        }
        let position = fraction * (n - 1) as f64;
        let low = position.floor() as usize;
        let high = position.ceil() as usize;
        let lower = &items[low].1;
        if low == high {
            return Ok(lower.clone());
        }
        let weight =
            trixdb_core::numeric::parse_exact_decimal(&format!("{:.12}", position - low as f64))?;
        let step = E::num_sub(&items[high].1, lower)?;
        let part = E::num_mul(&step, &Value::Decimal(weight))?;
        E::num_add(lower, &part)
    }
}

impl<E: VolcanoExpr> AggState<E> {
    pub(super) fn new(spec: &AggregateSpec<E>) -> Self {
        let input_column = spec.arg.as_ref().map(|arg| arg.column_index());
        let keep = match spec.func {
            AggregateFunc::Keep { first, inner } => {
                let inner_spec = AggregateSpec::<E> {
                    func: inner.aggregate(),
                    arg: spec.arg.clone(),
                    distinct: spec.distinct,
                    ordered: None,
                };
                Some(Box::new(KeepState::<E> {
                    first,
                    best: None,
                    inner: AggState::<E>::new(&inner_spec),
                    inner_spec,
                }))
            }
            _ => None,
        };
        let mysql = match spec.func {
            AggregateFunc::MySql(kind, ty) => {
                let env = spec.arg.as_ref().and_then(|arg| arg.env());
                Some(Box::new(Accumulator::new(kind, ty, env)))
            }
            _ => None,
        };
        Self {
            keep,
            mysql,
            func: spec.func,
            count: 0,
            sum: Value::Null,
            extreme: Value::Null,
            extreme_domain: match spec.func {
                AggregateFunc::Min | AggregateFunc::Max => spec
                    .arg
                    .as_ref()
                    .and_then(|arg| sort_domain(&arg.expr_type())),
                _ => None,
            },
            input_column,
            sum_int: None,
            distinct_seen: Vec::new(),
            distinct_buckets: FxHashMap::default(),
            ordered: spec.ordered.as_deref().map(|ordered| {
                Box::new(OrderedState::<E> {
                    spec: ordered.clone(),
                    items: Vec::new(),
                })
            }),
        }
    }

    pub(super) fn update(&mut self, spec: &AggregateSpec<E>, row: &Row) -> Result<(), DbError> {
        if let Some(keep) = self.keep.as_mut() {
            return keep.update(spec, row);
        }
        // Bare-column inputs read the slot directly (P3.2) — same value the
        // evaluator would produce, without the dispatch. Small scalar clones
        // are memcpy-cheap; allocation-bearing values only clone where the
        // generic path requires ownership anyway.
        let value = match (self.input_column, &spec.arg) {
            (Some(Some(index)), Some(_)) => row.values.get(index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            })?,
            (_, Some(arg)) => arg.eval_row(row)?,
            (_, None) => Value::Int64(1),
        };
        if spec.distinct && spec.arg.is_some() {
            let domain = spec
                .arg
                .as_ref()
                .map_or(KeyDomain::Opaque, |arg| KeyDomain::of(&arg.expr_type()));
            let identity = domain.coerce(&value)?;
            use std::hash::Hasher;
            let mut hasher = FxHasher::default();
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
            AggregateFunc::Keep { .. } => {}
            AggregateFunc::MySql(kind, _) if kind != AggregateKind::GroupConcat => {
                if let Some(state) = self.mysql.as_mut()
                    && (!value.is_null() || Accumulator::counts_null(kind))
                {
                    state.update(&value)?;
                }
            }
            AggregateFunc::ListAgg
            | AggregateFunc::MySql(..)
            | AggregateFunc::Percentile { .. } => {
                if !value.is_null()
                    && let Some(state) = self.ordered.as_mut()
                {
                    let keys = match self.func {
                        AggregateFunc::ListAgg | AggregateFunc::MySql(..) => state
                            .spec
                            .keys
                            .iter()
                            .map(|key| key.expr.eval_row(row))
                            .collect::<Result<Vec<_>, _>>()?,
                        _ => vec![value.clone()],
                    };
                    state.items.push((keys, value));
                }
            }
            AggregateFunc::Count => {
                if spec.arg.is_none() || !value.is_null() {
                    self.count += 1;
                }
            }
            AggregateFunc::Sum | AggregateFunc::Avg => {
                if !value.is_null() {
                    self.count += 1;
                    // Integer fast path. A sum leaving `i64` continues in
                    // the exact decimal domain below.
                    if self.sum.is_null()
                        && let Value::Int64(contribution) = value
                        && let Some(next) = self.sum_int.unwrap_or(0).checked_add(contribution)
                    {
                        self.sum_int = Some(next);
                        return Ok(());
                    }
                    // First contribution, or a non-integer/mixed input: flush
                    // any integer accumulator into the generic sum exactly as
                    // the generic path would hold it, then fold generically.
                    if self.sum.is_null() {
                        self.sum = match self.sum_int.take() {
                            Some(acc) => E::num_add(&Value::Int64(acc), &value)?,
                            None => value,
                        };
                    } else {
                        self.sum = E::num_add(&self.sum, &value)?;
                    }
                }
            }
            AggregateFunc::Min | AggregateFunc::Max => {
                if !value.is_null() {
                    if self.extreme.is_null() {
                        self.extreme = value;
                    } else {
                        // Values the domain does not order itself (mixed
                        // families) keep the SQL conversion rules.
                        let ordering = match &self.extreme_domain {
                            Some(domain) if domain.orders(&value, &self.extreme) => {
                                domain.compare_sql(&value, &self.extreme)?
                            }
                            _ => E::compare_sql(&value, &self.extreme)?,
                        };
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

    pub(super) fn finish(&self) -> Result<Value, DbError> {
        Ok(match self.func {
            AggregateFunc::Keep { .. } => match &self.keep {
                Some(keep) => keep.inner.finish()?,
                None => Value::Null,
            },
            AggregateFunc::MySql(..) => match (&self.mysql, &self.ordered) {
                (Some(state), Some(ordered)) => {
                    let parts: Vec<&Value> = ordered
                        .sorted()
                        .into_iter()
                        .map(|(_, value)| value)
                        .collect();
                    state.joined(&parts, &ordered.spec.separator)?
                }
                (Some(state), None) => state.finish()?,
                _ => Value::Null,
            },
            AggregateFunc::ListAgg => match &self.ordered {
                Some(state) => state.list()?,
                None => Value::Null,
            },
            AggregateFunc::Percentile { continuous } => match &self.ordered {
                Some(state) => state.percentile(continuous)?,
                None => Value::Null,
            },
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
                    E::num_div(
                        &sum,
                        &Value::Decimal(trixdb_core::Decimal::from(self.count)),
                    )?
                }
            }
        })
    }
}
