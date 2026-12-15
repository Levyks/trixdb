//! Nested-loop, indexed nested-loop, merge, and hash join operators.

use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::profile::{Phase, timed};

use crate::expr::BoundExpr;
use crate::numeric::{
    NumericDomain, domain_value_cmp,
};
use super::{
    Executor, FxHashMap, OperatorLimits, RowBuf, estimate_row_bytes,
    key_domains_for_types, coerce_key_row, hash_key_row, key_rows_equal,
};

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
        let mut buf = RowBuf::with_capacity(self.right_width);
        while right.next_into(&mut buf)? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, buf.as_row(), "nested-loop right side")?;
            self.right_rows.push(buf.to_row());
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
            (_, Some(predicate)) => Ok(predicate.eval(row, None)?.truthy() == Some(true)),
            (_, None) => Ok(true),
        }
    }
}

impl Executor for JoinExec {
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
    /// Reused arena of the count-only path's encoded chunk keys.
    count_keys: Vec<u8>,
    examined: u64,
}

const JOIN_CHUNK_ROWS: usize = 256;
const JOIN_CHUNK_BYTES: usize = 256 * 1024;
/// Unwanted index entries the count sweep may pass per chunk key before it
/// stops and seeks. A skipped entry costs a few percent of a seek.
const SWEEP_SKIPS_PER_KEY: u64 = 4;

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
            count_keys: Vec::new(),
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
                let Some(row) = timed(Phase::OuterPull, || self.left.next_row())? else {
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
            let grouping = std::time::Instant::now();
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
                let mut int_map: FxHashMap<i64, usize> = FxHashMap::default();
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
                let mut hash_table: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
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
            trixdb_storage::profile::record(Phase::Grouping, grouping);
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
    fn count_chunk_from_index(&mut self) -> Result<u64, DbError> {
        if self.right_keys.len() != 1
            || self.groups.is_empty()
            // A leading primary-key join probes rows, not index entries.
            || self.table.primary_key.first() == Some(&self.right_keys[0])
        {
            return Ok(0);
        }
        if self.probe_template.is_none() {
            // Analyze the access shape once; the scan itself is not needed.
            let first = self.groups[0].0.clone();
            self.build_probe(&first)?;
        }
        let Some((
            ProbeTemplate::IndexEq {
                index,
                prefix,
                first_desc,
                value_position,
                ..
            },
            tags,
        )) = &self.probe_template
        else {
            return Ok(0);
        };
        let column_type = &self.table.columns[self.right_keys[0]].data_type;
        if matches!(column_type, DataType::Float64)
            || index.columns.first().map(|column| column.column_idx) != Some(self.right_keys[0])
            || self.partitions.len() != 1
        {
            return Ok(0);
        }
        // Encoded targets live in one buffer: (start, end, multiplicity).
        self.count_keys.clear();
        let mut targets: Vec<(usize, usize, usize)> = Vec::with_capacity(self.groups.len());
        let arena = &mut self.count_keys;
        self.groups.retain(|(key_values, _, positions)| {
            let raw = &key_values[*value_position];
            if tags.first() != Some(&std::mem::discriminant(raw)) {
                return true;
            }
            let Some(converted) = crate::rowstore::convert_probe_value(raw, column_type) else {
                return true;
            };
            let start = arena.len();
            arena.extend_from_slice(prefix);
            arena.extend_from_slice(&trixdb_storage::key_codec::encode_key_component(
                &converted,
                *first_desc,
            ));
            targets.push((start, arena.len(), positions.len()));
            false
        });
        if targets.is_empty() {
            return Ok(0);
        }
        let arena = &self.count_keys;
        targets.sort_unstable_by(|a, b| arena[a.0..a.1].cmp(&arena[b.0..b.1]));
        let target = |i: usize, targets: &[(usize, usize, usize)]| {
            &arena[targets[i].0..targets[i].1]
        };
        let partition = self.partitions[0].id;
        let table_end = || trixdb_storage::key_codec::row_prefix_end(self.table.id);
        let cancel = &self.limits.cancel;
        let mut total = 0u64;
        let mut visited = 0u64;
        let visit = |visited: &mut u64| -> Result<(), DbError> {
            *visited += 1;
            if visited.is_multiple_of(256) {
                cancel.check()?;
            }
            Ok(())
        };

        // Sweep: `next` is the first target not yet fully counted.
        let mut next = 0usize;
        let mut matches = 0u64;
        let mut gave_up = false;
        if targets.len() > 1 {
            let budget = targets.len() as u64 * SWEEP_SKIPS_PER_KEY;
            let mut skipped = 0u64;
            let last = target(targets.len() - 1, &targets);
            let end = trixdb_storage::key_codec::prefix_successor(last).unwrap_or_else(table_end);
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            let mut failed = None;
            self.read.scan_visit(
                partition,
                target(0, &targets),
                &end,
                &mut |key, _| {
                    visit(&mut visited)?;
                    while next < targets.len() {
                        let wanted = target(next, &targets);
                        if key.starts_with(wanted) {
                            matches += 1;
                            return Ok(trixdb_storage::Visit::Continue);
                        }
                        if key < wanted {
                            break;
                        }
                        if let Err(error) = add_matches(total, targets[next].2, matches)
                            .map(|sum| total = sum)
                        {
                            failed = Some(error);
                            return Ok(trixdb_storage::Visit::Stop);
                        }
                        matches = 0;
                        next += 1;
                    }
                    skipped += 1;
                    if next == targets.len() || skipped > budget {
                        gave_up = next < targets.len();
                        return Ok(trixdb_storage::Visit::Stop);
                    }
                    Ok(trixdb_storage::Visit::Continue)
                },
            )?;
            if let Some(error) = failed {
                return Err(error);
            }
            if !gave_up && next < targets.len() {
                // The range ended: the current target is complete and every
                // later one has no entries.
                total = add_matches(total, targets[next].2, matches)?;
                next = targets.len();
            }
        }
        // Seek the rest. A partially swept key is recounted from its start.
        for i in next..targets.len() {
            let wanted = target(i, &targets);
            let end = trixdb_storage::key_codec::prefix_successor(wanted).unwrap_or_else(table_end);
            let mut count = 0u64;
            if let Some(instr) = &self.instr {
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            self.read
                .scan_visit(partition, wanted, &end, &mut |_, _| {
                    visit(&mut visited)?;
                    count += 1;
                    Ok(trixdb_storage::Visit::Continue)
                })?;
            total = add_matches(total, targets[i].2, count)?;
        }
        Ok(total)
    }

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
        key_domains: &[Option<NumericDomain>],
        right: &Row,
        coerced_left: &[Value],
    ) -> Result<bool, DbError> {
        let right_key_values: Vec<Value> = right_keys
            .iter()
            .map(|index| right.values.get(*index).cloned().unwrap_or(Value::Null))
            .collect();
        if right_key_values.iter().any(|value| value.is_null()) {
            return Ok(false);
        }
        let coerced_right = coerce_key_row(&right_key_values, key_domains)?;
        Ok(key_rows_equal(coerced_left, &coerced_right, key_domains))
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

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if self.active_scan.is_none() {
                let Some((key_values, coerced, positions)) = self.groups.pop_front() else {
                    if !self.refill_chunk()? {
                        return Ok(false);
                    }
                    continue;
                };
                self.active_positions = positions;
                self.active_coerced = coerced;
                self.active_scan = Some(timed(Phase::ProbeSetup, || self.build_probe(&key_values))?);
                self.active_right = None;
                self.active_pos_index = 0;
            }
            loop {
                if self.active_right.is_none() {
                    let scan = self.active_scan.as_mut().expect("active scan");
                    match timed(Phase::ProbeNext, || scan.next_row())? {
                        Some(located) => {
                            self.active_right = Some(Row::new(located.values));
                            self.active_pos_index = 0;
                        }
                        None => break,
                    }
                }
                let right = self.active_right.take().expect("right row present");
                if !timed(Phase::KeyCheck, || self.key_matches(&right, &self.active_coerced))? {
                    continue;
                }
                while self.active_pos_index < self.active_positions.len() {
                    let position = self.active_positions[self.active_pos_index];
                    self.active_pos_index += 1;
                    let left = &self.chunk_rows[position];
                    let values = out.values_mut();
                    values.clear();
                    values.reserve(left.values.len() + right.values.len());
                    values.extend_from_slice(&left.values);
                    values.extend_from_slice(&right.values);
                    if self.residual_matches(out.as_row())? {
                        self.active_right = Some(right);
                        return Ok(true);
                    }
                }
            }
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
                    let counted = self.count_chunk_from_index()?;
                    total = total.checked_add(counted).ok_or_else(|| {
                        DbError::TypeMismatch("integer arithmetic overflow".into())
                    })?;
                    continue;
                };
                self.active_positions = positions;
                self.active_coerced = coerced;
                self.active_scan = Some(timed(Phase::ProbeSetup, || self.build_probe(&key_values))?);
            }
            let mut right_count: u64 = 0;
            let scan = self.active_scan.as_mut().expect("active scan");
            while let Some(located) = timed(Phase::ProbeNext, || scan.next_row())? {
                self.examined += 1;
                if self.examined.is_multiple_of(256) {
                    self.limits.cancel.check()?;
                }
                let right = Row::new(located.values);
                if timed(Phase::KeyCheck, || {
                    Self::key_matches_in(&self.right_keys, &self.key_domains, &right, &self.active_coerced)
                })? {
                    right_count += 1;
                }
            }
            total = add_matches(total, self.active_positions.len(), right_count)?;
            self.spare_scan = self.active_scan.take();
        }
        Ok(Some(total))
    }
}

/// `total + multiplicity * matches` with the engine's integer overflow error.
fn add_matches(total: u64, multiplicity: usize, matches: u64) -> Result<u64, DbError> {
    (multiplicity as u64)
        .checked_mul(matches)
        .and_then(|delta| total.checked_add(delta))
        .ok_or_else(|| DbError::TypeMismatch("integer arithmetic overflow".into()))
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

    fn combine_into(left: &Row, right: &Row, out: &mut Vec<Value>) {
        out.clear();
        out.reserve(left.values.len() + right.values.len());
        out.extend_from_slice(&left.values);
        out.extend_from_slice(&right.values);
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

enum JoinHashIndex {
    Int(FxHashMap<i64, Vec<usize>>),
    Str(FxHashMap<String, Vec<usize>>),
    Generic(FxHashMap<u64, Vec<usize>>),
}

pub struct HashJoinExec {
    left: Box<dyn Executor>,
    right: Option<Box<dyn Executor>>,
    right_rows: Vec<Row>,
    hash_index: JoinHashIndex,
    exact_bucket_match: bool,
    probe_candidates: Vec<usize>,
    probe_index: usize,
    current_left_present: bool,
    left_scratch: RowBuf,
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
        let key_domains: Vec<Option<NumericDomain>> = left_keys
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
        let hash_index = if left_keys.len() == 1 && key_domains[0] == Some(NumericDomain::Int) {
            JoinHashIndex::Int(FxHashMap::default())
        } else if left_keys.len() == 1
            && key_domains[0].is_none()
            && matches!(left.schema()[left_keys[0]].data_type, DataType::Varchar { .. })
            && matches!(right.schema()[right_keys[0]].data_type, DataType::Varchar { .. })
        {
            JoinHashIndex::Str(FxHashMap::default())
        } else {
            JoinHashIndex::Generic(FxHashMap::default())
        };
        let exact_bucket_match = !matches!(hash_index, JoinHashIndex::Generic(_));
        Self {
            left,
            right: Some(right),
            right_rows: Vec::new(),
            hash_index,
            exact_bucket_match,
            probe_candidates: Vec::new(),
            probe_index: 0,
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
        let mut buf = RowBuf::with_capacity(self.right_width);
        while right.next_into(&mut buf)? {
            self.examined += 1;
            self.limits
                .account_row(self.examined, buf.as_row(), "hash join build")?;
            let row_index = self.right_rows.len();
            match &mut self.hash_index {
                JoinHashIndex::Int(int_map) => {
                    let col = self.right_keys[0];
                    match &buf.values()[col] {
                        Value::Int64(k) => {
                            int_map.entry(*k).or_default().push(row_index);
                        }
                        Value::Null => {}
                        other => {
                            return Err(DbError::TypeMismatch(format!(
                                "comparison domain integer input got {other:?}"
                            )))
                        }
                    }
                }
                JoinHashIndex::Str(str_map) => {
                    let col = self.right_keys[0];
                    match &buf.values()[col] {
                        Value::Varchar(s) => {
                            if let Some(bucket) = str_map.get_mut(s.as_str()) {
                                bucket.push(row_index);
                            } else {
                                str_map.insert(s.clone(), vec![row_index]);
                            }
                        }
                        Value::Null => {}
                        _ => {}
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
                        hash_table.entry(hash).or_default().push(row_index);
                    }
                    self.right_keys_coerced
                        .push((!has_null_key).then_some(coerced));
                }
            }
            self.right_rows.push(buf.to_row());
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

    fn key_matches(&self, right_index: usize) -> bool {
        if self.exact_bucket_match {
            return true;
        }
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

    fn load_probe_candidates(&mut self) -> Result<(), DbError> {
        self.probe_candidates.clear();
        self.probe_index = 0;
        self.probe_key_values = None;
        let left = self.left_scratch.values();
        match &self.hash_index {
            JoinHashIndex::Int(int_map) => {
                let col = self.left_keys[0];
                match &left[col] {
                    Value::Int64(k) => {
                        if let Some(candidates) = int_map.get(k) {
                            self.probe_candidates.extend_from_slice(candidates);
                        }
                    }
                    Value::Null => {}
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "comparison domain integer input got {other:?}"
                        )))
                    }
                }
            }
            JoinHashIndex::Str(str_map) => {
                let col = self.left_keys[0];
                if let Value::Varchar(s) = &left[col]
                    && let Some(candidates) = str_map.get(s.as_str())
                {
                    self.probe_candidates.extend_from_slice(candidates);
                }
            }
            JoinHashIndex::Generic(hash_table) => {
                let key_values = self
                    .left_keys
                    .iter()
                    .map(|index| left[*index].clone())
                    .collect::<Vec<_>>();
                let coerced = coerce_key_row(&key_values, &self.key_domains)?;
                if coerced.iter().any(Value::is_null) {
                    return Ok(());
                }
                let hash = hash_key_row(&coerced, &self.key_domains);
                self.probe_key_values = Some(coerced);
                if let Some(candidates) = hash_table.get(&hash) {
                    self.probe_candidates.extend(candidates.iter().copied());
                }
            }
        }
        Ok(())
    }
}

impl Executor for HashJoinExec {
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
            if !self.current_left_present {
                self.probe_candidates.clear();
                self.probe_index = 0;
                self.current_left_matched = false;
                self.emitted_left_null = false;
                if self.left.next_into(&mut self.left_scratch)? {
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

            if self.probe_index >= self.probe_candidates.len() {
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

            let right_index = self.probe_candidates[self.probe_index];
            self.probe_index += 1;
            let right = &self.right_rows[right_index];
            if !self.key_matches(right_index) {
                continue;
            }
            Self::combine_into(self.left_scratch.as_row(), right, out.values_mut());
            if self.residual_matches(out.as_row())? {
                self.current_left_matched = true;
                self.matched_right[right_index] = true;
                return Ok(true);
            }
        }
    }
}


/// Join against at most one inner row per outer row, found by primary key or
/// unique index. Outer rows are consumed one at a time and emitted in their
/// own order, so a limit above stops the join early and an ordering of the
/// outer side survives it. Probed rows are remembered (within a byte bound),
/// so a small inner table is read once however many outer rows reference it.
pub(crate) struct LookupJoinExec {
    left: Box<dyn Executor>,
    probe: crate::rowstore::UniqueProbe,
    /// Outer column supplying each key column of the probe, in key order.
    left_keys: Vec<usize>,
    residual: Option<BoundExpr>,
    keep_unmatched: bool,
    inner_width: usize,
    schema: Vec<ColumnMeta>,
    cache: FxHashMap<Vec<u8>, Option<Box<[Value]>>>,
    cache_bytes: u64,
    key: Vec<u8>,
    inner: Vec<Value>,
    limits: OperatorLimits,
    examined: u64,
}

/// Bytes of probed inner rows one join keeps.
const LOOKUP_CACHE_BYTES: u64 = 4 * 1024 * 1024;

impl LookupJoinExec {
    pub(crate) fn new(
        left: Box<dyn Executor>,
        probe: crate::rowstore::UniqueProbe,
        left_keys: Vec<usize>,
        residual: Option<BoundExpr>,
        keep_unmatched: bool,
        inner_width: usize,
        schema: Vec<ColumnMeta>,
    ) -> Self {
        Self {
            left,
            probe,
            left_keys,
            residual,
            keep_unmatched,
            inner_width,
            schema,
            cache: FxHashMap::default(),
            cache_bytes: 0,
            key: Vec::new(),
            inner: Vec::new(),
            limits: OperatorLimits::default(),
            examined: 0,
        }
    }

    pub(crate) fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Append the inner row matching the outer values in `values`; false if
    /// there is none.
    fn append_match(&mut self, values: &mut Vec<Value>) -> Result<bool, DbError> {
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
        if !self.probe.encode(keys, &mut self.key) {
            return Ok(false);
        }
        if let Some(cached) = self.cache.get(&self.key) {
            return Ok(match cached {
                Some(row) => {
                    values.extend_from_slice(row);
                    true
                }
                None => false,
            });
        }
        let found = self.probe.fetch(&self.key, &mut self.inner)?;
        if found {
            values.extend_from_slice(&self.inner);
        }
        if self.cache_bytes < LOOKUP_CACHE_BYTES.min(self.limits.budget_bytes / 4) {
            let row = found.then(|| Row::new(std::mem::take(&mut self.inner)));
            self.cache_bytes +=
                self.key.len() as u64 + row.as_ref().map_or(8, estimate_row_bytes);
            self.cache.insert(
                self.key.clone(),
                row.map(|row| row.values.into_boxed_slice()),
            );
        }
        Ok(found)
    }
}

impl Executor for LookupJoinExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        while self.left.next_into(out)? {
            self.examined += 1;
            if self.examined.is_multiple_of(256) {
                self.limits.cancel.check()?;
            }
            let outer_width = out.values().len();
            if self.append_match(out.values_mut())? {
                match &self.residual {
                    None => return Ok(true),
                    Some(residual) => {
                        if residual.eval(out.as_row(), None)?.truthy() == Some(true) {
                            return Ok(true);
                        }
                    }
                }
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
}

#[cfg(test)]
mod merge_join_tests {
    use super::*;
    use crate::executor::VecExec;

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
