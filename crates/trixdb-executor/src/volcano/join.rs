//! Nested-loop, indexed nested-loop, merge, and hash join operators.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use trixdb_core::numeric::{NumericDomain, domain_value_cmp};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_ir::spec::JoinType;
use trixdb_storage::profile::{Phase, timed};

use super::{
    Executor, FxHashMap, InlAccess, KeyDomain, OperatorLimits, RowBuf, RowProbe, UniqueLookup,
    VolcanoExpr, VolcanoShape, coerce_key_row, estimate_row_bytes, hash_key_row,
    key_domains_for_types, key_position_eq, key_rows_equal,
};
use crate::operators::{SpillRun, SpillRunReader, SpillRunWriter};
use crate::spill::{SpillFile, SpillFileReader};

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
    scratch: RowBuf,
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
        let scratch = RowBuf::with_capacity(inner_schema.len());
        Self {
            inner,
            layout,
            schema,
            scratch,
        }
    }
}

impl Executor for UsingCoalesceExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.inner.next_into(&mut self.scratch)? {
            return Ok(false);
        }
        let src = self.scratch.values();
        let values = out.values_mut();
        values.clear();
        values.reserve(self.layout.len());
        for slot in &self.layout {
            match slot {
                UsingSlot::Physical(index) => values.push(src[*index].clone()),
                UsingSlot::Coalesce { left, right } => {
                    let value = if src[*left] == Value::Null {
                        src[*right].clone()
                    } else {
                        src[*left].clone()
                    };
                    values.push(value);
                }
            }
        }
        Ok(true)
    }
}

pub struct JoinExec<E: VolcanoExpr> {
    left: Box<dyn Executor>,
    right: Option<Box<dyn Executor>>,
    right_rows: Vec<Row>,
    right_index: usize,
    current_left: Option<Arc<Row>>,
    left_width: usize,
    right_width: usize,
    join_type: JoinType,
    predicate: Option<E>,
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

impl<E: VolcanoExpr> JoinExec<E> {
    pub fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        join_type: JoinType,
        predicate: Option<E>,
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
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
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
        let mut buf = RowBuf::with_capacity(self.right_width);
        while right.next_into(&mut buf)? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, buf.as_row(), "nested-loop right side")?;
            self.right_rows.push(buf.take_row());
        }
        self.matched_right = vec![false; self.right_rows.len()];
        self.initialized_right = true;
        Ok(())
    }

    fn combine_into(left: &Row, right: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + right.values.len());
        out.extend_from_slice(&left.values);
        out.extend_from_slice(&right.values);
    }

    fn padded_right_null_into(&self, left: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + self.right_width);
        out.extend_from_slice(&left.values);
        out.extend(std::iter::repeat_n(Value::Null, self.right_width));
    }

    fn padded_left_null(&self, right: &Row) -> Row {
        let mut values = vec![Value::Null; self.left_width];
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn predicate_matches(&self, row: &Row) -> Result<bool, DbError> {
        match (&self.join_type, &self.predicate) {
            (JoinType::Cross, _) => Ok(true),
            (_, Some(predicate)) => Ok(predicate.eval_row(row)?.truthy() == Some(true)),
            (_, None) => Ok(true),
        }
    }
}

impl<E: VolcanoExpr> Executor for JoinExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        self.initialize_right()?;
        loop {
            if let Some(row) = self.unmatched_right.pop_front() {
                *out.values_mut() = row.values;
                return Ok(true);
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
                        if self.emitted_unmatched_right {
                            return Ok(false);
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
                    return Ok(false);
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
                    self.padded_right_null_into(&left, out.values_mut());
                    return Ok(true);
                }
                continue;
            }
            let right_index = self.right_index;
            self.right_index += 1;
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            let right = &self.right_rows[right_index];
            Self::combine_into(&left, right, out.values_mut());
            if self.predicate_matches(out.as_row())? {
                self.current_left_matched = true;
                self.matched_right[right_index] = true;
                return Ok(true);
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
pub struct IndexedNestedLoopExec<E: VolcanoExpr> {
    left: Box<dyn Executor + 'static>,
    access: Box<dyn InlAccess>,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    residual: Option<E>,
    key_domains: Vec<KeyDomain>,
    schema: Vec<ColumnMeta>,
    limits: OperatorLimits,
    left_exhausted: bool,
    chunk_rows: Vec<Row>,
    groups: VecDeque<(Vec<Value>, Vec<Value>, Vec<usize>)>,
    /// Vectors of consumed groups and of the previous chunk's outer rows,
    /// reused by the next chunk.
    group_pool: Vec<(Vec<Value>, Vec<Value>, Vec<usize>)>,
    row_pool: Vec<Vec<Value>>,
    active_scan: Option<Box<dyn RowProbe>>,
    active_positions: Vec<usize>,
    active_coerced: Vec<Value>,
    /// The probed row being joined, decoded in place; `has_right` says
    /// whether it holds one.
    right: Row,
    has_right: bool,
    active_pos_index: usize,
    examined: u64,
    /// A `LEFT JOIN`: after a chunk's probes, its left rows that matched
    /// nothing (NULL keys included) come out once with NULL right columns.
    keep_unmatched: bool,
    /// Per row of the chunk, whether a pair was emitted for it.
    matched: Vec<bool>,
    /// The next chunk row to consider for unmatched output.
    unmatched_next: usize,
}

const JOIN_CHUNK_ROWS: usize = 256;
const JOIN_CHUNK_BYTES: usize = 256 * 1024;
/// Unwanted index entries the count sweep may pass per chunk key before it
/// stops and seeks. A skipped entry costs a few percent of a seek.
pub(crate) const SWEEP_SKIPS_PER_KEY: u64 = 4;

impl<E: VolcanoExpr> IndexedNestedLoopExec<E> {
    pub fn new(
        left: Box<dyn Executor + 'static>,
        access: Box<dyn InlAccess>,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<E>,
        schema: Vec<ColumnMeta>,
        left_key_types: &[DataType],
    ) -> Self {
        let key_domains = key_domains_for_types(left_key_types.iter());
        Self {
            left,
            access,
            left_keys,
            right_keys,
            residual,
            key_domains,
            schema,
            limits: OperatorLimits::default(),
            left_exhausted: false,
            chunk_rows: Vec::new(),
            groups: VecDeque::new(),
            group_pool: Vec::new(),
            row_pool: Vec::new(),
            active_scan: None,
            active_positions: Vec::new(),
            active_coerced: Vec::new(),
            right: Row::new(Vec::new()),
            has_right: false,
            active_pos_index: 0,
            examined: 0,
            keep_unmatched: false,
            matched: Vec::new(),
            unmatched_next: 0,
        }
    }

    pub fn keeping_unmatched(mut self, keep_unmatched: bool) -> Self {
        self.keep_unmatched = keep_unmatched;
        self
    }

    /// The next left row of the finished chunk that matched nothing, padded
    /// with NULLs, into `out`.
    fn next_unmatched(&mut self, out: &mut RowBuf) -> bool {
        let width = self.schema.len();
        while self.unmatched_next < self.chunk_rows.len() {
            let position = self.unmatched_next;
            self.unmatched_next += 1;
            if self.matched[position] {
                continue;
            }
            let left = &self.chunk_rows[position];
            let values = out.values_mut();
            values.clear();
            values.reserve(width);
            values.extend_from_slice(&left.values);
            values.resize(width, Value::Null);
            return true;
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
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
            for row in self.chunk_rows.drain(..) {
                self.limits.release_workspace(estimate_row_bytes(&row));
                self.row_pool.push(row.values);
            }
            self.group_pool.extend(self.groups.drain(..));
            let mut bytes = 0usize;
            let mut buf = RowBuf::with_capacity(0);
            while self.chunk_rows.len() < JOIN_CHUNK_ROWS && bytes < JOIN_CHUNK_BYTES {
                // Pulled into a previous row's values, whose text the
                // producer reuses.
                *buf.values_mut() = self.row_pool.pop().unwrap_or_default();
                if !timed(Phase::OuterPull, || self.left.next_into(&mut buf))? {
                    self.row_pool.push(std::mem::take(buf.values_mut()));
                    self.left_exhausted = true;
                    break;
                }
                let row = buf.take_row();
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
            self.matched.clear();
            self.matched.resize(self.chunk_rows.len(), false);
            self.unmatched_next = 0;
            // Coerced key forms per group, parallel to the insertion order
            // — grouping compares in domain space, never raw bytes.
            let grouping = trixdb_storage::profile::start();
            let mut ordered: Vec<(Vec<Value>, Vec<Value>, Vec<usize>)> = Vec::new();
            // Single exact-integer key specialization (same shape as the
            // grouped aggregate): a typed map replaces per-row key vectors,
            // coercion passes and Value hashing — grouping cost collapses to
            // one integer lookup per outer row.
            let single_int_key = self.left_keys.len() == 1 && self.key_domains[0] == KeyDomain::INT;
            if single_int_key {
                let key_index = self.left_keys[0];
                let mut int_map: FxHashMap<i64, usize> = FxHashMap::default();
                for (position, row) in self.chunk_rows.iter().enumerate() {
                    let key = match &row.values[key_index] {
                        Value::Int64(key) => *key,
                        Value::Null => continue,
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )));
                        }
                    };
                    match int_map.get(&key) {
                        Some(group_index) => ordered[*group_index].2.push(position),
                        None => {
                            int_map.insert(key, ordered.len());
                            let (mut key_values, mut coerced, mut positions) =
                                self.group_pool.pop().unwrap_or_default();
                            key_values.clear();
                            key_values.push(Value::Int64(key));
                            coerced.clear();
                            coerced.push(Value::Int64(key));
                            positions.clear();
                            positions.push(position);
                            ordered.push((key_values, coerced, positions));
                        }
                    }
                }
            } else {
                // Groups sharing a hash are chained through `next` from the
                // table's head, so a new group allocates no bucket of its own.
                let mut hash_table: FxHashMap<u64, usize> = FxHashMap::default();
                let mut next: Vec<Option<usize>> = Vec::new();
                let (mut key_values, mut coerced, mut positions) =
                    self.group_pool.pop().unwrap_or_default();
                for (position, row) in self.chunk_rows.iter().enumerate() {
                    key_values.clear();
                    key_values.extend(
                        self.left_keys
                            .iter()
                            .map(|index| row.values[*index].clone()),
                    );
                    if key_values.iter().any(|value| value.is_null()) {
                        continue;
                    }
                    super::runtime::coerce_key_row_into(
                        &key_values,
                        &self.key_domains,
                        &mut coerced,
                    )?;
                    let hash = hash_key_row(&coerced, &self.key_domains);
                    let head = hash_table.get(&hash).copied();
                    let mut existing = None;
                    let mut candidate = head;
                    while let Some(group_index) = candidate {
                        if key_rows_equal(&coerced, &ordered[group_index].1, &self.key_domains) {
                            existing = Some(group_index);
                            break;
                        }
                        candidate = next[group_index];
                    }
                    match existing {
                        Some(group_index) => ordered[group_index].2.push(position),
                        None => {
                            hash_table.insert(hash, ordered.len());
                            next.push(head);
                            positions.clear();
                            positions.push(position);
                            ordered.push((key_values, coerced, positions));
                            (key_values, coerced, positions) =
                                self.group_pool.pop().unwrap_or_default();
                        }
                    }
                }
                self.group_pool.push((key_values, coerced, positions));
            }
            trixdb_storage::profile::record(Phase::Grouping, grouping);
            self.groups = ordered.into();
            // A chunk of NULL keys still has rows for an outer join to emit.
            if !self.groups.is_empty() || self.keep_unmatched {
                return Ok(true);
            }
        }
    }

    /// P8.6: count the whole chunk's matches from index keys alone — no base
    /// read, no key decode, no row, no probe scan. Sound only when an
    /// encoded equality range holds exactly the SQL-equal entries: a single
    /// join key leading the index, of a type whose key encoding is equality
    /// (floats keep the decoded recheck). Groups this cannot express stay
    /// queued for the ordinary probe.
    ///
    /// The encoded keys are sorted and counted by one forward sweep over the
    /// index (a merge join of the chunk against the index), which beats one
    /// tree descent per key when the keys are dense. The sweep gives up after
    /// passing [`SWEEP_SKIPS_PER_KEY`] unwanted entries per key and seeks the
    /// remaining keys one by one, so sparse keys waste only a bounded amount.
    /// Re-verify the probed right row's keys in domain space, exactly like
    /// the hash join's key match. The probe predicate is only an access
    /// restriction — conjuncts the chosen access path cannot use (say an
    /// equality on an unindexed column beside a primary-key point probe)
    /// silently drop out of enforcement unless the operator rechecks them.
    /// Positional pairing alone is therefore unsound; this recheck is what
    /// makes correctness independent of access internals.
    fn key_matches(&self, right: &Row, coerced_left: &[Value]) -> Result<bool, DbError> {
        Self::key_matches_in(&self.right_keys, &self.key_domains, right, coerced_left)
    }

    fn key_matches_in(
        right_keys: &[usize],
        key_domains: &[KeyDomain],
        right: &Row,
        coerced_left: &[Value],
    ) -> Result<bool, DbError> {
        if right_keys.len() != coerced_left.len() {
            return Ok(false);
        }
        for ((index, domain), left) in right_keys.iter().zip(key_domains).zip(coerced_left) {
            let Some(value) = right.values.get(*index).filter(|value| !value.is_null()) else {
                return Ok(false);
            };
            let right = domain.coerce_ref(value)?;
            if !key_position_eq(left, &right, *domain) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn residual_matches(&self, combined: &Row) -> Result<bool, DbError> {
        match &self.residual {
            None => Ok(true),
            Some(residual) => Ok(residual.eval_row(combined)?.truthy() == Some(true)),
        }
    }
}

impl<E: VolcanoExpr> Executor for IndexedNestedLoopExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if self.active_scan.is_none() {
                let Some((key_values, coerced, positions)) = self.groups.pop_front() else {
                    if self.keep_unmatched && self.next_unmatched(out) {
                        return Ok(true);
                    }
                    if !self.refill_chunk()? {
                        return Ok(false);
                    }
                    continue;
                };
                let positions = std::mem::replace(&mut self.active_positions, positions);
                let coerced = std::mem::replace(&mut self.active_coerced, coerced);
                self.active_scan =
                    Some(timed(Phase::ProbeSetup, || self.access.open(&key_values))?);
                self.group_pool.push((key_values, coerced, positions));
                self.has_right = false;
                self.active_pos_index = 0;
            }
            loop {
                if !self.has_right {
                    let scan = self.active_scan.as_mut().expect("active scan");
                    let right = &mut self.right.values;
                    if !timed(Phase::ProbeNext, || scan.next_row_into(right))? {
                        break;
                    }
                    self.active_pos_index = 0;
                    if !timed(Phase::KeyCheck, || {
                        self.key_matches(&self.right, &self.active_coerced)
                    })? {
                        continue;
                    }
                    self.has_right = true;
                }
                while self.active_pos_index < self.active_positions.len() {
                    let position = self.active_positions[self.active_pos_index];
                    self.active_pos_index += 1;
                    let left = &self.chunk_rows[position];
                    trixdb_core::assign_values(
                        out.values_mut(),
                        &[&left.values, &self.right.values],
                    );
                    if self.residual_matches(out.as_row())? {
                        self.matched[position] = true;
                        return Ok(true);
                    }
                }
                self.has_right = false;
            }
            if let Some(scan) = self.active_scan.take() {
                self.access.recycle(scan);
            }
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
        if self.residual.is_some() || self.keep_unmatched {
            return Ok(None);
        }
        let mut total: u64 = 0;
        loop {
            if self.active_scan.is_none() {
                let Some((key_values, coerced, positions)) = self.groups.pop_front() else {
                    if !self.refill_chunk()? {
                        break;
                    }
                    let counted = self
                        .access
                        .count_index_groups(&mut self.groups, &self.limits.cancel)?;
                    total = total
                        .checked_add(counted)
                        .ok_or_else(|| DbError::NumericOverflow {
                            operation: "integer arithmetic".into(),
                        })?;
                    continue;
                };
                let positions = std::mem::replace(&mut self.active_positions, positions);
                let coerced = std::mem::replace(&mut self.active_coerced, coerced);
                self.active_scan =
                    Some(timed(Phase::ProbeSetup, || self.access.open(&key_values))?);
                self.group_pool.push((key_values, coerced, positions));
            }
            let mut right_count: u64 = 0;
            let scan = self.active_scan.as_mut().expect("active scan");
            let right = &mut self.right;
            while timed(Phase::ProbeNext, || scan.next_row_into(&mut right.values))? {
                self.examined += 1;
                if self.examined.is_multiple_of(256) {
                    self.limits.cancel.check()?;
                }
                if timed(Phase::KeyCheck, || {
                    Self::key_matches_in(
                        &self.right_keys,
                        &self.key_domains,
                        right,
                        &self.active_coerced,
                    )
                })? {
                    right_count += 1;
                }
            }
            total = add_matches(total, self.active_positions.len(), right_count)?;
            if let Some(scan) = self.active_scan.take() {
                self.access.recycle(scan);
            }
        }
        Ok(Some(total))
    }
}

/// `total + multiplicity * matches` with the engine's integer overflow error.
pub fn add_matches(total: u64, multiplicity: usize, matches: u64) -> Result<u64, DbError> {
    (multiplicity as u64)
        .checked_mul(matches)
        .and_then(|delta| total.checked_add(delta))
        .ok_or_else(|| DbError::NumericOverflow {
            operation: "integer arithmetic".into(),
        })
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
pub struct MergeJoinExec<E: VolcanoExpr> {
    left: Box<dyn Executor>,
    right: Box<dyn Executor>,
    left_key: usize,
    right_key: usize,
    key_domain: NumericDomain,
    residual: Option<E>,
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

impl<E: VolcanoExpr> MergeJoinExec<E> {
    pub fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        left_key: usize,
        right_key: usize,
        key_domain: NumericDomain,
        residual: Option<E>,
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

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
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
                if let Some(previous) = self
                    .last_left_key
                    .replace(row.values[self.left_key].clone())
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
                if let Some(previous) = self
                    .last_right_key
                    .replace(row.values[self.right_key].clone())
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

    fn combine_into(left: &Row, right: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + right.values.len());
        out.extend_from_slice(&left.values);
        out.extend_from_slice(&right.values);
    }

    fn residual_matches(&self, combined: &Row) -> Result<bool, DbError> {
        match &self.residual {
            None => Ok(true),
            Some(residual) => Ok(residual.eval_row(combined)?.truthy() == Some(true)),
        }
    }
}

impl<E: VolcanoExpr> Executor for MergeJoinExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if self.current_left.is_none() {
                self.current_left = self.next_valid_left()?;
                if self.current_left.is_none() {
                    return Ok(false);
                }
            }
            if self.current_right.is_none() {
                self.current_right = self.next_valid_right()?;
                if self.current_right.is_none() {
                    return Ok(false);
                }
            }
            let ordering = {
                let left = self.current_left.as_ref().expect("left");
                let right = self.current_right.as_ref().expect("right");
                self.key_ordering(&left.values[self.left_key], &right.values[self.right_key])?
            };
            match ordering {
                std::cmp::Ordering::Less => {
                    self.current_left = None;
                }
                std::cmp::Ordering::Greater => {
                    self.current_right = None;
                }
                std::cmp::Ordering::Equal => {
                    let left = self.current_left.as_ref().expect("left");
                    let right = self.current_right.as_ref().expect("right");
                    Self::combine_into(left, right, out.values_mut());
                    self.current_right = self.next_valid_right()?;
                    if self.residual_matches(out.as_row())? {
                        return Ok(true);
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
                    total = total
                        .checked_add(1)
                        .ok_or_else(|| DbError::NumericOverflow {
                            operation: "integer arithmetic".into(),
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

const EMPTY_BUCKET: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct BucketSpan {
    head: u32,
    tail: u32,
}

enum JoinHashIndex {
    Int(FxHashMap<i64, BucketSpan>),
    Str(FxHashMap<String, BucketSpan>),
    Generic(FxHashMap<u64, BucketSpan>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitTruth {
    Bool(bool),
    Null,
    Fallback,
}

#[inline]
fn push_bucket(
    span_opt: Option<&mut BucketSpan>,
    next: &mut [u32],
    row_u32: u32,
) -> Option<BucketSpan> {
    if let Some(span) = span_opt {
        next[span.tail as usize] = row_u32;
        span.tail = row_u32;
        None
    } else {
        Some(BucketSpan {
            head: row_u32,
            tail: row_u32,
        })
    }
}

fn split_col_or_lit<'e: 'a, 'a, S: VolcanoShape<'e>>(
    expr: S,
    left: &'a [Value],
    right: &'a [Value],
) -> Option<&'a Value> {
    if let Some(index) = expr.column_index() {
        if index < left.len() {
            left.get(index)
        } else {
            right.get(index - left.len())
        }
    } else {
        expr.literal_value()
    }
}

fn eval_split_truth<'e, E: VolcanoExpr>(
    expr: E::Shape<'e>,
    left: &[Value],
    right: &[Value],
) -> Result<SplitTruth, DbError> {
    if let Some((inner, negated)) = expr.null_test() {
        let Some(value) = split_col_or_lit(inner, left, right) else {
            return Ok(SplitTruth::Fallback);
        };
        return Ok(SplitTruth::Bool(if negated {
            !value.is_null()
        } else {
            value.is_null()
        }));
    }
    if let Some((left_expr, right_expr)) = expr.logical_and() {
        let left_truth = eval_split_truth::<E>(left_expr, left, right)?;
        if left_truth == SplitTruth::Fallback {
            return Ok(SplitTruth::Fallback);
        }
        let right_truth = eval_split_truth::<E>(right_expr, left, right)?;
        if right_truth == SplitTruth::Fallback {
            return Ok(SplitTruth::Fallback);
        }
        return Ok(match (left_truth, right_truth) {
            (SplitTruth::Bool(false), _) | (_, SplitTruth::Bool(false)) => SplitTruth::Bool(false),
            (SplitTruth::Bool(true), SplitTruth::Bool(true)) => SplitTruth::Bool(true),
            _ => SplitTruth::Null,
        });
    }
    if let Some((left_expr, right_expr)) = expr.logical_or() {
        let left_truth = eval_split_truth::<E>(left_expr, left, right)?;
        if left_truth == SplitTruth::Fallback {
            return Ok(SplitTruth::Fallback);
        }
        let right_truth = eval_split_truth::<E>(right_expr, left, right)?;
        if right_truth == SplitTruth::Fallback {
            return Ok(SplitTruth::Fallback);
        }
        return Ok(match (left_truth, right_truth) {
            (SplitTruth::Bool(true), _) | (_, SplitTruth::Bool(true)) => SplitTruth::Bool(true),
            (SplitTruth::Bool(false), SplitTruth::Bool(false)) => SplitTruth::Bool(false),
            _ => SplitTruth::Null,
        });
    }
    if let Some((left_expr, op, right_expr)) = expr.comparison() {
        let (Some(left_value), Some(right_value)) = (
            split_col_or_lit(left_expr, left, right),
            split_col_or_lit(right_expr, left, right),
        ) else {
            return Ok(SplitTruth::Fallback);
        };
        let Some(ordering) = E::compare_sql(left_value, right_value)? else {
            return Ok(SplitTruth::Null);
        };
        return Ok(SplitTruth::Bool(op.holds(ordering)));
    }
    Ok(SplitTruth::Fallback)
}

struct SpillRowsExec {
    reader: Option<SpillRunReader>,
    schema: Vec<ColumnMeta>,
}

impl SpillRowsExec {
    fn new(files: Vec<SpillFile>, width: usize, schema: Vec<ColumnMeta>) -> Result<Self, DbError> {
        let reader = if files.is_empty() {
            None
        } else {
            Some(SpillRunReader::new(files, width)?)
        };
        Ok(Self { reader, schema })
    }
}

impl Executor for SpillRowsExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        let Some(reader) = self.reader.as_mut() else {
            return Ok(false);
        };
        match reader.next_row() {
            Ok(Some(row)) => {
                *out.values_mut() = row.values;
                Ok(true)
            }
            Ok(None) => {
                self.reader = None;
                Ok(false)
            }
            Err(error) => {
                self.reader = None;
                Err(error)
            }
        }
    }
}

fn partition_index(
    values: &[Value],
    keys: &[usize],
    domains: &[KeyDomain],
    partitions: usize,
) -> Result<usize, DbError> {
    let mut key_values = Vec::with_capacity(keys.len());
    for &index in keys {
        let value = values.get(index).cloned().ok_or_else(|| {
            DbError::Internal(format!("join partition key column {index} out of bounds"))
        })?;
        key_values.push(value);
    }
    let coerced = coerce_key_row(&key_values, domains)?;
    let hash = hash_key_row(&coerced, domains);
    Ok((hash as usize) % partitions.max(1))
}

enum SpilledPartition<E: VolcanoExpr> {
    Nested(Box<HashJoinExec<E>>),
    Fallback(Box<SpillNestedJoinExec<E>>),
}

struct SpillPathScan {
    files: Vec<(PathBuf, u64)>,
    next: usize,
    width: usize,
    current: Option<SpillFileReader>,
}

impl SpillPathScan {
    fn new(files: Vec<(PathBuf, u64)>, width: usize) -> Self {
        Self {
            files,
            next: 0,
            width,
            current: None,
        }
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            if let Some(reader) = self.current.as_mut() {
                match reader.next_row() {
                    Ok(Some(row)) => return Ok(Some(row)),
                    Ok(None) => self.current = None,
                    Err(error) => {
                        self.current = None;
                        return Err(error);
                    }
                }
            }
            if self.next >= self.files.len() {
                return Ok(None);
            }
            let (path, bytes) = &self.files[self.next];
            self.next += 1;
            self.current = Some(SpillFileReader::open_path(path, *bytes, self.width)?);
        }
    }
}

fn run_paths(run: &SpillRun) -> Vec<(PathBuf, u64)> {
    run.files
        .iter()
        .map(|file| (file.path().to_path_buf(), file.bytes()))
        .collect()
}

struct SpillNestedJoinExec<E: VolcanoExpr> {
    join_type: JoinType,
    left_width: usize,
    right_width: usize,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    key_domains: Vec<KeyDomain>,
    residual: Option<E>,
    schema: Vec<ColumnMeta>,
    _left_owner: SpillRun,
    _right_owner: SpillRun,
    left_paths: Vec<(PathBuf, u64)>,
    right_paths: Vec<(PathBuf, u64)>,
    cancel: trixdb_core::cancel::Cancel,
    pass: usize,
    outer_is_right: bool,
    keep_unmatched: bool,
    only_unmatched: bool,
    outer_scan: Option<SpillPathScan>,
    inner_scan: Option<SpillPathScan>,
    current_outer: Option<Row>,
    current_outer_matched: bool,
    finished: bool,
}

impl<E: VolcanoExpr> SpillNestedJoinExec<E> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        join_type: JoinType,
        left_width: usize,
        right_width: usize,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        key_domains: Vec<KeyDomain>,
        residual: Option<E>,
        schema: Vec<ColumnMeta>,
        left_run: SpillRun,
        right_run: SpillRun,
        cancel: trixdb_core::cancel::Cancel,
    ) -> Self {
        let left_paths = run_paths(&left_run);
        let right_paths = run_paths(&right_run);
        let (outer_is_right, keep_unmatched) = match join_type {
            JoinType::Inner | JoinType::Cross => (false, false),
            JoinType::Left => (false, true),
            JoinType::Right => (true, true),
            JoinType::Full => (false, true),
        };
        Self {
            join_type,
            left_width,
            right_width,
            left_keys,
            right_keys,
            key_domains,
            residual,
            schema,
            _left_owner: left_run,
            _right_owner: right_run,
            left_paths,
            right_paths,
            cancel,
            pass: 0,
            outer_is_right,
            keep_unmatched,
            only_unmatched: false,
            outer_scan: None,
            inner_scan: None,
            current_outer: None,
            current_outer_matched: false,
            finished: false,
        }
    }

    fn rows_match(&self, left: &Row, right: &Row) -> Result<bool, DbError> {
        let left_values: Vec<Value> = self
            .left_keys
            .iter()
            .map(|index| left.values[*index].clone())
            .collect();
        let right_values: Vec<Value> = self
            .right_keys
            .iter()
            .map(|index| right.values[*index].clone())
            .collect();
        let coerced_left = coerce_key_row(&left_values, &self.key_domains)?;
        let coerced_right = coerce_key_row(&right_values, &self.key_domains)?;
        if coerced_left.iter().any(Value::is_null)
            || coerced_right.iter().any(Value::is_null)
            || !key_rows_equal(&coerced_left, &coerced_right, &self.key_domains)
        {
            return Ok(false);
        }
        let Some(residual) = &self.residual else {
            return Ok(true);
        };
        match eval_split_truth::<E>(residual.shape(), &left.values, &right.values)? {
            SplitTruth::Bool(true) => Ok(true),
            SplitTruth::Bool(false) | SplitTruth::Null => Ok(false),
            SplitTruth::Fallback => {
                let mut combined = Vec::with_capacity(left.values.len() + right.values.len());
                combined.extend_from_slice(&left.values);
                combined.extend_from_slice(&right.values);
                Ok(residual.eval_row(&Row::new(combined))?.truthy() == Some(true))
            }
        }
    }

    fn output_pair(&self, left: &Row, right: &Row, out: &mut RowBuf) {
        let values = out.values_mut();
        values.clear();
        values.extend_from_slice(&left.values);
        values.extend_from_slice(&right.values);
    }

    fn output_right_unmatched(&self, right: &Row, out: &mut RowBuf) {
        let values = out.values_mut();
        values.clear();
        values.extend(std::iter::repeat_n(Value::Null, self.left_width));
        values.extend_from_slice(&right.values);
    }

    fn output_left_unmatched(&self, left: &Row, out: &mut RowBuf) {
        let values = out.values_mut();
        values.clear();
        values.extend_from_slice(&left.values);
        values.extend(std::iter::repeat_n(Value::Null, self.right_width));
    }

    fn start_outer_scan(&mut self) {
        let paths = if self.outer_is_right {
            self.right_paths.clone()
        } else {
            self.left_paths.clone()
        };
        let width = if self.outer_is_right {
            self.right_width
        } else {
            self.left_width
        };
        self.outer_scan = Some(SpillPathScan::new(paths, width));
        self.current_outer = None;
        self.inner_scan = None;
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if self.finished {
            return Ok(false);
        }
        if self.outer_scan.is_none() {
            self.start_outer_scan();
        }
        loop {
            self.cancel.check()?;
            if self.current_outer.is_none() {
                let next = self
                    .outer_scan
                    .as_mut()
                    .expect("outer scan active")
                    .next_row()?;
                match next {
                    Some(row) => {
                        self.current_outer = Some(row);
                        self.current_outer_matched = false;
                        let (inner_paths, inner_width) = if self.outer_is_right {
                            (self.left_paths.clone(), self.left_width)
                        } else {
                            (self.right_paths.clone(), self.right_width)
                        };
                        self.inner_scan = Some(SpillPathScan::new(inner_paths, inner_width));
                    }
                    None => {
                        if self.join_type == JoinType::Full && self.pass == 0 {
                            self.pass = 1;
                            self.outer_is_right = true;
                            self.keep_unmatched = true;
                            self.only_unmatched = true;
                            self.start_outer_scan();
                            continue;
                        }
                        self.finished = true;
                        return Ok(false);
                    }
                }
            }
            let next = self
                .inner_scan
                .as_mut()
                .expect("inner scan active")
                .next_row()?;
            match next {
                Some(inner) => {
                    let (left, right) = if self.outer_is_right {
                        (&inner, self.current_outer.as_ref().expect("outer row"))
                    } else {
                        (self.current_outer.as_ref().expect("outer row"), &inner)
                    };
                    let matched = self.rows_match(left, right)?;
                    if matched {
                        self.current_outer_matched = true;
                        if self.only_unmatched {
                            self.inner_scan = None;
                            self.current_outer = None;
                            continue;
                        }
                        self.output_pair(left, right, out);
                        return Ok(true);
                    }
                }
                None => {
                    let outer = self.current_outer.take().expect("outer row");
                    let matched = self.current_outer_matched;
                    self.inner_scan = None;
                    if !matched && self.keep_unmatched {
                        if self.outer_is_right {
                            self.output_right_unmatched(&outer, out);
                        } else {
                            self.output_left_unmatched(&outer, out);
                        }
                        return Ok(true);
                    }
                }
            }
        }
    }
}

impl<E: VolcanoExpr> Executor for SpillNestedJoinExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        SpillNestedJoinExec::next_into(self, out)
    }
}

pub struct HashJoinExec<E: VolcanoExpr> {
    left: Option<Box<dyn Executor>>,
    right: Option<Box<dyn Executor>>,
    right_rows: Vec<Row>,
    next_build_row: Vec<u32>,
    hash_index: JoinHashIndex,
    exact_bucket_match: bool,
    probe_cursor: u32,
    current_left_present: bool,
    left_scratch: RowBuf,
    left_width: usize,
    right_width: usize,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    key_domains: Vec<KeyDomain>,
    right_keys_coerced: Vec<Option<Vec<Value>>>,
    probe_key_values: Option<Vec<Value>>,
    residual: Option<E>,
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
    spilled_active: bool,
    spilled_left_runs: Vec<SpillRun>,
    spilled_right_runs: Vec<SpillRun>,
    spilled_partition: usize,
    spilled_right_estimated: Vec<u64>,
    spilled_current: Option<SpilledPartition<E>>,
}

impl<E: VolcanoExpr> HashJoinExec<E> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        left: Box<dyn Executor>,
        right: Box<dyn Executor>,
        join_type: JoinType,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<E>,
    ) -> Self {
        assert_eq!(left_keys.len(), right_keys.len());
        assert!(!left_keys.is_empty());
        let left_width = left.schema().len();
        let right_width = right.schema().len();
        // One comparison domain per key position, chosen once from the static
        // types of both inputs so hash build and probe always agree.
        let key_domains: Vec<KeyDomain> = left_keys
            .iter()
            .zip(&right_keys)
            .map(|(left_index, right_index)| {
                KeyDomain::joining(
                    &left.schema()[*left_index].data_type,
                    &right.schema()[*right_index].data_type,
                )
            })
            .collect();
        let schema = left
            .schema()
            .iter()
            .chain(right.schema())
            .cloned()
            .collect();
        let hash_index = if left_keys.len() == 1 && key_domains[0] == KeyDomain::INT {
            JoinHashIndex::Int(FxHashMap::default())
        } else if left_keys.len() == 1
            && key_domains[0] == KeyDomain::Opaque
            && matches!(
                left.schema()[left_keys[0]].data_type,
                DataType::Varchar { .. }
            )
            && matches!(
                right.schema()[right_keys[0]].data_type,
                DataType::Varchar { .. }
            )
        {
            JoinHashIndex::Str(FxHashMap::default())
        } else {
            JoinHashIndex::Generic(FxHashMap::default())
        };
        let exact_bucket_match = !matches!(hash_index, JoinHashIndex::Generic(_));
        Self {
            left: Some(left),
            right: Some(right),
            right_rows: Vec::new(),
            next_build_row: Vec::new(),
            hash_index,
            exact_bucket_match,
            probe_cursor: EMPTY_BUCKET,
            current_left_present: false,
            left_scratch: RowBuf::with_capacity(left_width),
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
            spilled_active: false,
            spilled_left_runs: Vec::new(),
            spilled_right_runs: Vec::new(),
            spilled_partition: 0,
            spilled_right_estimated: Vec::new(),
            spilled_current: None,
        }
    }

    /// Attach cancellation and a byte budget over the build side.
    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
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
        let mut buf = RowBuf::with_capacity(self.right_width);
        while right.next_into(&mut buf)? {
            let row_bytes = estimate_row_bytes(buf.as_row());
            if self.limits.spill_scope().is_some()
                && self.limits.charged_bytes().saturating_add(row_bytes) > self.limits.budget_bytes
            {
                let seed = std::mem::take(&mut self.right_rows);
                let charged: u64 = seed.iter().map(estimate_row_bytes).sum();
                self.limits.release_workspace(charged);
                self.next_build_row.clear();
                self.right_keys_coerced.clear();
                self.matched_right.clear();
                self.hash_index = match &self.hash_index {
                    JoinHashIndex::Int(_) => JoinHashIndex::Int(FxHashMap::default()),
                    JoinHashIndex::Str(_) => JoinHashIndex::Str(FxHashMap::default()),
                    JoinHashIndex::Generic(_) => JoinHashIndex::Generic(FxHashMap::default()),
                };
                let overflow_row = buf.take_row();
                return self.initialize_spilled_join(right, overflow_row, seed);
            }
            self.examined += 1;
            self.limits
                .account_row(self.examined, buf.as_row(), "hash join build")?;
            let row_index = self.right_rows.len();
            let row_u32 = u32::try_from(row_index).map_err(|_| {
                DbError::ResourceExceeded("hash join build side exceeds u32 index limit".into())
            })?;
            self.next_build_row.push(EMPTY_BUCKET);
            match &mut self.hash_index {
                JoinHashIndex::Int(int_map) => {
                    let col = self.right_keys[0];
                    match &buf.values()[col] {
                        Value::Int64(k) => {
                            if let Some(span) =
                                push_bucket(int_map.get_mut(k), &mut self.next_build_row, row_u32)
                            {
                                int_map.insert(*k, span);
                            }
                        }
                        Value::Null => {}
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )));
                        }
                    }
                }
                JoinHashIndex::Str(str_map) => {
                    let col = self.right_keys[0];
                    if let Value::Varchar(s) = &buf.values()[col]
                        && let Some(span) = push_bucket(
                            str_map.get_mut(s.as_str()),
                            &mut self.next_build_row,
                            row_u32,
                        )
                    {
                        str_map.insert(s.clone(), span);
                    }
                }
                JoinHashIndex::Generic(hash_table) => {
                    let key_values = self
                        .right_keys
                        .iter()
                        .map(|index| buf.values()[*index].clone())
                        .collect::<Vec<_>>();
                    let coerced = coerce_key_row(&key_values, &self.key_domains)?;
                    let has_null_key = coerced.iter().any(Value::is_null);
                    if !has_null_key {
                        let hash = hash_key_row(&coerced, &self.key_domains);
                        if let Some(span) = push_bucket(
                            hash_table.get_mut(&hash),
                            &mut self.next_build_row,
                            row_u32,
                        ) {
                            hash_table.insert(hash, span);
                        }
                    }
                    self.right_keys_coerced
                        .push((!has_null_key).then_some(coerced));
                }
            }
            self.right_rows.push(buf.take_row());
        }
        self.matched_right = vec![false; self.right_rows.len()];
        self.initialized_right = true;
        Ok(())
    }

    fn initialize_spilled_join(
        &mut self,
        mut right: Box<dyn Executor>,
        overflow_row: Row,
        seed_rows: Vec<Row>,
    ) -> Result<(), DbError> {
        let scope = std::sync::Arc::clone(
            self.limits
                .spill_scope()
                .expect("caller checked spill scope"),
        );
        let mut temp_writer = SpillRunWriter::new(std::sync::Arc::clone(&scope));
        let mut total_estimated = 0u64;
        for row in &seed_rows {
            self.limits.cancel.check()?;
            total_estimated = total_estimated.saturating_add(estimate_row_bytes(row));
            temp_writer.push(row)?;
        }
        drop(seed_rows);
        self.limits.cancel.check()?;
        total_estimated = total_estimated.saturating_add(estimate_row_bytes(&overflow_row));
        temp_writer.push(&overflow_row)?;
        let mut buf = RowBuf::with_capacity(self.right_width);
        while right.next_into(&mut buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let row = buf.take_row();
            total_estimated = total_estimated.saturating_add(estimate_row_bytes(&row));
            temp_writer.push(&row)?;
        }
        let temp_files = temp_writer.finish()?;
        let budget = self.limits.budget_bytes.max(1);
        let target = (budget / 2).max(1);
        let needed_u64 = total_estimated
            .saturating_add(target - 1)
            .checked_div(target)
            .unwrap_or(1)
            .max(1);
        let needed = usize::try_from(needed_u64)
            .map_err(|_| DbError::ResourceExceeded("spill join partition count overflow".into()))?;
        let partitions = needed.max(2).checked_next_power_of_two().ok_or_else(|| {
            DbError::ResourceExceeded("spill join partition count overflow".into())
        })?;
        let max_files = scope.policy().max_files;
        if partitions.saturating_mul(2) > max_files {
            return Err(DbError::ResourceExceeded(format!(
                "spill join requires {} partition files (2 x {partitions}) but spill max_files is {max_files}",
                partitions.saturating_mul(2)
            )));
        }
        let mut reader = SpillRunReader::new(temp_files, self.right_width)?;
        let mut right_writers: Vec<SpillRunWriter> = (0..partitions)
            .map(|_| SpillRunWriter::new(std::sync::Arc::clone(&scope)))
            .collect();
        let mut right_estimated = vec![0u64; partitions];
        while let Some(row) = reader.next_row()? {
            self.limits.cancel.check()?;
            let partition =
                partition_index(&row.values, &self.right_keys, &self.key_domains, partitions)?;
            right_estimated[partition] =
                right_estimated[partition].saturating_add(estimate_row_bytes(&row));
            right_writers[partition].push(&row)?;
        }
        drop(reader);
        let mut right_runs = Vec::with_capacity(partitions);
        for writer in right_writers {
            right_runs.push(SpillRun {
                files: writer.finish()?,
            });
        }
        let Some(mut left_exec) = self.left.take() else {
            return Err(DbError::Internal(
                "hash join left input already consumed".into(),
            ));
        };
        let mut left_writers: Vec<SpillRunWriter> = (0..partitions)
            .map(|_| SpillRunWriter::new(std::sync::Arc::clone(&scope)))
            .collect();
        let mut left_buf = RowBuf::with_capacity(self.left_width);
        while left_exec.next_into(&mut left_buf)? {
            self.examined += 1;
            self.limits.poll_cancel(self.examined)?;
            let row = left_buf.take_row();
            let partition =
                partition_index(&row.values, &self.left_keys, &self.key_domains, partitions)?;
            left_writers[partition].push(&row)?;
        }
        let mut left_runs = Vec::with_capacity(partitions);
        for writer in left_writers {
            left_runs.push(SpillRun {
                files: writer.finish()?,
            });
        }
        self.spilled_left_runs = left_runs;
        self.spilled_right_runs = right_runs;
        self.spilled_partition = 0;
        self.spilled_right_estimated = right_estimated;
        self.spilled_current = None;
        self.spilled_active = true;
        self.initialized_right = true;
        Ok(())
    }

    fn next_spilled_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if let Some(current) = self.spilled_current.as_mut() {
                let result = match current {
                    SpilledPartition::Nested(nested) => nested.next_into(out),
                    SpilledPartition::Fallback(fallback) => fallback.next_into(out),
                };
                match result {
                    Ok(true) => return Ok(true),
                    Ok(false) => self.spilled_current = None,
                    Err(error) => {
                        self.spilled_current = None;
                        return Err(error);
                    }
                }
            }
            let index = self.spilled_partition;
            if index >= self.spilled_right_runs.len() {
                self.spilled_active = false;
                return Ok(false);
            }
            self.spilled_partition += 1;
            let right_run = std::mem::replace(
                &mut self.spilled_right_runs[index],
                SpillRun { files: Vec::new() },
            );
            let left_run = std::mem::replace(
                &mut self.spilled_left_runs[index],
                SpillRun { files: Vec::new() },
            );
            let right_estimated = self
                .spilled_right_estimated
                .get(index)
                .copied()
                .unwrap_or(0);
            if right_run.files.is_empty() && left_run.files.is_empty() {
                continue;
            }
            if right_estimated > self.limits.budget_bytes {
                let fallback = SpillNestedJoinExec::new(
                    self.join_type,
                    self.left_width,
                    self.right_width,
                    self.left_keys.clone(),
                    self.right_keys.clone(),
                    self.key_domains.clone(),
                    self.residual.clone(),
                    self.schema.clone(),
                    left_run,
                    right_run,
                    self.limits.cancel.clone(),
                );
                self.spilled_current = Some(SpilledPartition::Fallback(Box::new(fallback)));
                continue;
            }
            let left_schema = self.schema[..self.left_width].to_vec();
            let right_schema = self.schema[self.left_width..].to_vec();
            let left_exec = Box::new(SpillRowsExec::new(
                left_run.files,
                self.left_width,
                left_schema,
            )?);
            let right_exec = Box::new(SpillRowsExec::new(
                right_run.files,
                self.right_width,
                right_schema,
            )?);
            let limits = OperatorLimits::new(self.limits.cancel.clone(), self.limits.budget_bytes);
            let nested = HashJoinExec::new(
                left_exec,
                right_exec,
                self.join_type,
                self.left_keys.clone(),
                self.right_keys.clone(),
                self.residual.clone(),
            )
            .with_limits(limits);
            self.spilled_current = Some(SpilledPartition::Nested(Box::new(nested)));
        }
    }

    fn combine_into(left: &Row, right: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + right.values.len());
        out.extend_from_slice(&left.values);
        out.extend_from_slice(&right.values);
    }

    fn padded_right_null_into(&self, left: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + self.right_width);
        out.extend_from_slice(&left.values);
        out.extend(std::iter::repeat_n(Value::Null, self.right_width));
    }

    fn padded_left_null(&self, right: &Row) -> Row {
        let mut values = vec![Value::Null; self.left_width];
        values.extend(right.values.iter().cloned());
        Row::new(values)
    }

    fn key_matches_with(
        exact_bucket_match: bool,
        probe_key_values: Option<&[Value]>,
        right_keys_coerced: &[Option<Vec<Value>>],
        key_domains: &[KeyDomain],
        right_index: usize,
    ) -> bool {
        if exact_bucket_match {
            return true;
        }
        let Some(probe) = probe_key_values else {
            return false;
        };
        let Some(Some(build)) = right_keys_coerced.get(right_index) else {
            return false;
        };
        key_rows_equal(probe, build, key_domains)
    }

    fn key_matches(&self, right_index: usize) -> bool {
        Self::key_matches_with(
            self.exact_bucket_match,
            self.probe_key_values.as_deref(),
            &self.right_keys_coerced,
            &self.key_domains,
            right_index,
        )
    }

    fn probe_row(
        hash_index: &JoinHashIndex,
        left_keys: &[usize],
        key_domains: &[KeyDomain],
        left: &[Value],
        probe_key_values: &mut Option<Vec<Value>>,
    ) -> Result<u32, DbError> {
        *probe_key_values = None;
        match hash_index {
            JoinHashIndex::Int(int_map) => {
                let col = left_keys[0];
                match &left[col] {
                    Value::Int64(k) => Ok(int_map.get(k).map_or(EMPTY_BUCKET, |s| s.head)),
                    Value::Null => Ok(EMPTY_BUCKET),
                    other => Err(DbError::TypeMismatch(format!(
                        "comparison domain integer input got {other:?}"
                    ))),
                }
            }
            JoinHashIndex::Str(str_map) => {
                let col = left_keys[0];
                Ok(if let Value::Varchar(s) = &left[col] {
                    str_map
                        .get(s.as_str())
                        .map_or(EMPTY_BUCKET, |span| span.head)
                } else {
                    EMPTY_BUCKET
                })
            }
            JoinHashIndex::Generic(hash_table) => {
                let key_values = left_keys
                    .iter()
                    .map(|index| left[*index].clone())
                    .collect::<Vec<_>>();
                let coerced = coerce_key_row(&key_values, key_domains)?;
                if coerced.iter().any(Value::is_null) {
                    return Ok(EMPTY_BUCKET);
                }
                let hash = hash_key_row(&coerced, key_domains);
                *probe_key_values = Some(coerced);
                Ok(hash_table.get(&hash).map_or(EMPTY_BUCKET, |s| s.head))
            }
        }
    }

    fn load_probe_candidates(&mut self) -> Result<(), DbError> {
        self.probe_cursor = Self::probe_row(
            &self.hash_index,
            &self.left_keys,
            &self.key_domains,
            self.left_scratch.values(),
            &mut self.probe_key_values,
        )?;
        Ok(())
    }
}

impl<E: VolcanoExpr> Executor for HashJoinExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        self.initialize_right()?;
        if self.spilled_active {
            return self.next_spilled_into(out);
        }
        loop {
            if let Some(row) = self.unmatched_right.pop_front() {
                *out.values_mut() = row.values;
                return Ok(true);
            }
            if !self.current_left_present {
                self.probe_cursor = EMPTY_BUCKET;
                self.current_left_matched = false;
                self.emitted_left_null = false;
                if self
                    .left
                    .as_mut()
                    .expect("hash join left active")
                    .next_into(&mut self.left_scratch)?
                {
                    self.current_left_present = true;
                    self.load_probe_candidates()?;
                } else {
                    if matches!(self.join_type, JoinType::Right | JoinType::Full) {
                        if self.emitted_unmatched_right {
                            return Ok(false);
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
                    return Ok(false);
                }
            }

            if self.probe_cursor == EMPTY_BUCKET {
                self.current_left_present = false;
                if matches!(self.join_type, JoinType::Left | JoinType::Full)
                    && !self.current_left_matched
                    && !self.emitted_left_null
                {
                    self.emitted_left_null = true;
                    self.padded_right_null_into(self.left_scratch.as_row(), out.values_mut());
                    return Ok(true);
                }
                continue;
            }

            let right_index = self.probe_cursor as usize;
            self.probe_cursor = self.next_build_row[right_index];
            let right = &self.right_rows[right_index];
            if !self.key_matches(right_index) {
                continue;
            }
            match &self.residual {
                None => {
                    Self::combine_into(self.left_scratch.as_row(), right, out.values_mut());
                    self.current_left_matched = true;
                    self.matched_right[right_index] = true;
                    return Ok(true);
                }
                Some(pred) => {
                    match eval_split_truth::<E>(
                        pred.shape(),
                        self.left_scratch.values(),
                        &right.values,
                    )? {
                        SplitTruth::Bool(false) | SplitTruth::Null => continue,
                        SplitTruth::Bool(true) => {
                            Self::combine_into(self.left_scratch.as_row(), right, out.values_mut());
                            self.current_left_matched = true;
                            self.matched_right[right_index] = true;
                            return Ok(true);
                        }
                        SplitTruth::Fallback => {
                            Self::combine_into(self.left_scratch.as_row(), right, out.values_mut());
                            if pred.eval_row(out.as_row())?.truthy() == Some(true) {
                                self.current_left_matched = true;
                                self.matched_right[right_index] = true;
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Flush any buffered residual state first via next_into so resuming
        // mid-iteration after a partial pull stays exact.
        if self.current_left_present || !self.unmatched_right.is_empty() {
            let mut buf = RowBuf::with_capacity(self.schema.len());
            while self.next_into(&mut buf)? {
                sink(buf.as_row_mut())?;
            }
            return Ok(());
        }
        self.initialize_right()?;
        if self.spilled_active {
            let mut buf = RowBuf::with_capacity(self.schema.len());
            while self.next_into(&mut buf)? {
                sink(buf.as_row_mut())?;
            }
            return Ok(());
        }
        let hash_index = &self.hash_index;
        let left_keys = &self.left_keys;
        let key_domains = &self.key_domains;
        let right_rows = &self.right_rows;
        let next_build_row = &self.next_build_row;
        let right_keys_coerced = &self.right_keys_coerced;
        let exact_bucket_match = self.exact_bucket_match;
        let residual = &self.residual;
        let join_type = self.join_type;
        let left_width = self.left_width;
        let right_width = self.right_width;
        let matched_right = &mut self.matched_right;
        let mut probe_key_values: Option<Vec<Value>> = None;
        let mut out = RowBuf::with_capacity(self.schema.len());

        self.left
            .as_mut()
            .expect("hash join left active")
            .drain(&mut |left_row| {
                let mut cursor = Self::probe_row(
                    hash_index,
                    left_keys,
                    key_domains,
                    &left_row.values,
                    &mut probe_key_values,
                )?;
                let mut left_matched = false;
                let mut left_loaded = false;
                while cursor != EMPTY_BUCKET {
                    let right_index = cursor as usize;
                    cursor = next_build_row[right_index];
                    if !Self::key_matches_with(
                        exact_bucket_match,
                        probe_key_values.as_deref(),
                        right_keys_coerced,
                        key_domains,
                        right_index,
                    ) {
                        continue;
                    }
                    let right = &right_rows[right_index];
                    let accept = match residual {
                        None => true,
                        Some(pred) => match eval_split_truth::<E>(
                            pred.shape(),
                            &left_row.values,
                            &right.values,
                        )? {
                            SplitTruth::Bool(b) => b,
                            SplitTruth::Null => false,
                            SplitTruth::Fallback => {
                                let vals = out.values_mut();
                                if !left_loaded {
                                    vals.clear();
                                    vals.extend_from_slice(&left_row.values);
                                    left_loaded = true;
                                } else {
                                    vals.truncate(left_width);
                                }
                                vals.extend_from_slice(&right.values);
                                let matched = pred.eval_row(out.as_row())?.truthy() == Some(true);
                                if matched {
                                    left_matched = true;
                                    matched_right[right_index] = true;
                                    sink(out.as_row_mut())?;
                                }
                                continue;
                            }
                        },
                    };
                    if accept {
                        let vals = out.values_mut();
                        if !left_loaded {
                            vals.clear();
                            vals.extend_from_slice(&left_row.values);
                            left_loaded = true;
                        } else {
                            vals.truncate(left_width);
                        }
                        vals.extend_from_slice(&right.values);
                        left_matched = true;
                        matched_right[right_index] = true;
                        sink(out.as_row_mut())?;
                    }
                }
                if !left_matched && matches!(join_type, JoinType::Left | JoinType::Full) {
                    let vals = out.values_mut();
                    vals.clear();
                    vals.reserve(left_width + right_width);
                    vals.extend_from_slice(&left_row.values);
                    vals.extend(std::iter::repeat_n(Value::Null, right_width));
                    sink(out.as_row_mut())?;
                }
                Ok(())
            })?;

        if matches!(join_type, JoinType::Right | JoinType::Full) && !self.emitted_unmatched_right {
            self.emitted_unmatched_right = true;
            for (index, right) in right_rows.iter().enumerate() {
                if !matched_right[index] {
                    let vals = out.values_mut();
                    vals.clear();
                    vals.reserve(left_width + right.values.len());
                    vals.extend(std::iter::repeat_n(Value::Null, left_width));
                    vals.extend_from_slice(&right.values);
                    sink(out.as_row_mut())?;
                }
            }
        }
        Ok(())
    }
}

/// Join against at most one inner row per outer row, found by primary key or
/// unique index. Outer rows are consumed one at a time and emitted in their
/// own order, so a limit above stops the join early and an ordering of the
/// outer side survives it. Probed rows are remembered (within a byte bound),
/// so a small inner table is read once however many outer rows reference it.
pub struct LookupJoinExec<E: VolcanoExpr, P: UniqueLookup> {
    left: Box<dyn Executor>,
    state: LookupProbeState<E, P>,
    keep_unmatched: bool,
    inner_width: usize,
    schema: Vec<ColumnMeta>,
    limits: OperatorLimits,
    examined: u64,
}

struct LookupProbeState<E: VolcanoExpr, P: UniqueLookup> {
    probe: P,
    /// Outer column supplying each key column of the probe, in key order.
    left_keys: Vec<usize>,
    residual: Option<E>,
    cache: LookupCache,
    key: Vec<u8>,
    inner: Vec<Value>,
}

/// Lookup results share buffers so distinct keys do not each allocate a key
/// and a row vector. Hash collisions are resolved by comparing encoded keys.
#[derive(Default)]
struct LookupCache {
    heads: FxHashMap<u64, usize>,
    entries: Vec<LookupEntry>,
    keys: Vec<u8>,
    values: Vec<Value>,
    bytes: u64,
}

struct LookupEntry {
    key: std::ops::Range<usize>,
    row: Option<std::ops::Range<usize>>,
    next: Option<usize>,
}

impl LookupCache {
    fn hash(&self, key: &[u8]) -> u64 {
        use std::hash::BuildHasher;
        self.heads.hasher().hash_one(key)
    }

    fn get(&self, hash: u64, key: &[u8]) -> Option<Option<&[Value]>> {
        let mut entry = self.heads.get(&hash).copied();
        while let Some(index) = entry {
            let item = &self.entries[index];
            if &self.keys[item.key.clone()] == key {
                return Some(item.row.as_ref().map(|range| &self.values[range.clone()]));
            }
            entry = item.next;
        }
        None
    }

    fn insert(&mut self, hash: u64, key: &[u8], row: Option<&mut Vec<Value>>) {
        let start = self.keys.len();
        self.keys.extend_from_slice(key);
        let key_range = start..self.keys.len();
        let row_range = row.map(|row| {
            let start = self.values.len();
            self.values.append(row);
            start..self.values.len()
        });
        let next = self.heads.insert(hash, self.entries.len());
        self.entries.push(LookupEntry {
            key: key_range,
            row: row_range,
            next,
        });
    }
}

/// Bytes of probed inner rows one join keeps.
const LOOKUP_CACHE_BYTES: u64 = 4 * 1024 * 1024;

impl<E: VolcanoExpr, P: UniqueLookup> LookupProbeState<E, P> {
    /// Probe the inner table/cache for the outer values in `values`, checking
    /// any pre-combine residual predicate BEFORE extending `values` with cloned
    /// inner strings. Returns `true` when both match & residual succeed.
    fn probe_and_match(
        &mut self,
        values: &mut Vec<Value>,
        cache_limit: u64,
    ) -> Result<bool, DbError> {
        let outer_width = values.len();
        let mut keys = [&Value::Null; 4];
        let spilled;
        let keys: &[&Value] = if self.left_keys.len() <= keys.len() {
            for (slot, column) in keys.iter_mut().zip(&self.left_keys) {
                *slot = &values[*column];
            }
            &keys[..self.left_keys.len()]
        } else {
            spilled = self
                .left_keys
                .iter()
                .map(|column| &values[*column])
                .collect::<Vec<_>>();
            &spilled
        };
        if !self.probe.encode_key(keys, &mut self.key) {
            return Ok(false);
        }
        let check_and_append = |residual: Option<&E>,
                                values: &mut Vec<Value>,
                                inner: &[Value]|
         -> Result<bool, DbError> {
            match residual {
                None => {
                    values.extend_from_slice(inner);
                    Ok(true)
                }
                Some(pred) => match eval_split_truth::<E>(pred.shape(), values, inner)? {
                    SplitTruth::Bool(false) | SplitTruth::Null => Ok(false),
                    SplitTruth::Bool(true) => {
                        values.extend_from_slice(inner);
                        Ok(true)
                    }
                    SplitTruth::Fallback => {
                        values.extend_from_slice(inner);
                        let row = Row::new(std::mem::take(values));
                        let ok = pred.eval_row(&row)?.truthy() == Some(true);
                        *values = row.values;
                        if !ok {
                            values.truncate(outer_width);
                        }
                        Ok(ok)
                    }
                },
            }
        };

        let hash = self.cache.hash(&self.key);
        if let Some(cached) = self.cache.get(hash, &self.key) {
            return match cached {
                Some(row) => check_and_append(self.residual.as_ref(), values, row),
                None => Ok(false),
            };
        }
        let found = self.probe.fetch_row(&self.key, &mut self.inner)?;
        let accepted = if found {
            check_and_append(self.residual.as_ref(), values, &self.inner)?
        } else {
            false
        };
        if self.cache.bytes < cache_limit {
            let mut row = Row::new(std::mem::take(&mut self.inner));
            self.cache.bytes +=
                self.key.len() as u64 + if found { estimate_row_bytes(&row) } else { 8 };
            self.cache
                .insert(hash, &self.key, found.then_some(&mut row.values));
            self.inner = row.values;
        }
        Ok(accepted)
    }
}

impl<E: VolcanoExpr, P: UniqueLookup> LookupJoinExec<E, P> {
    pub fn new(
        left: Box<dyn Executor>,
        probe: P,
        left_keys: Vec<usize>,
        residual: Option<E>,
        keep_unmatched: bool,
        inner_width: usize,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        Self {
            left,
            state: LookupProbeState {
                probe,
                left_keys,
                residual,
                cache: LookupCache::default(),
                key: Vec::new(),
                inner: Vec::new(),
            },
            keep_unmatched,
            inner_width,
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

impl<E: VolcanoExpr, P: UniqueLookup> Executor for LookupJoinExec<E, P> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        let cache_limit = LOOKUP_CACHE_BYTES.min(self.limits.budget_bytes / 4);
        while self.left.next_into(out)? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            let outer_width = out.values().len();
            if self.state.probe_and_match(out.values_mut(), cache_limit)? {
                return Ok(true);
            }
            if self.keep_unmatched {
                let values = out.values_mut();
                values.truncate(outer_width);
                values.resize(outer_width + self.inner_width, Value::Null);
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let limits = &mut self.limits;
        let mut examined = self.examined;
        let cache_limit = LOOKUP_CACHE_BYTES.min(limits.budget_bytes / 4);
        let left = &mut self.left;
        let state = &mut self.state;
        let keep_unmatched = self.keep_unmatched;
        let inner_width = self.inner_width;

        let res = left.drain(&mut |row| {
            examined += 1;
            limits.poll_cancel(examined)?;
            let outer_width = row.values.len();
            if state.probe_and_match(&mut row.values, cache_limit)? {
                return sink(row);
            }
            if keep_unmatched {
                row.values.truncate(outer_width);
                row.values.resize(outer_width + inner_width, Value::Null);
                return sink(row);
            }
            Ok(())
        });
        self.examined = examined;
        res
    }
}

#[cfg(test)]
mod lookup_cache_tests {
    use super::LookupCache;
    use trixdb_core::Value;

    #[test]
    fn colliding_keys_and_missing_rows_remain_distinct() {
        let mut cache = LookupCache::default();
        let mut first = vec![Value::Int64(7)];
        cache.insert(1, b"first", Some(&mut first));
        assert!(first.is_empty());
        cache.insert(1, b"absent", None);
        let mut second = vec![Value::Int64(9)];
        cache.insert(1, b"second", Some(&mut second));
        assert_eq!(
            cache.get(1, b"first"),
            Some(Some([Value::Int64(7)].as_slice()))
        );
        assert_eq!(cache.get(1, b"absent"), Some(None));
        assert_eq!(
            cache.get(1, b"second"),
            Some(Some([Value::Int64(9)].as_slice()))
        );
        assert_eq!(cache.get(1, b"other"), None);
    }
}
