//! Pull-style Volcano execution operators.

pub mod agg;
pub mod connect_by;
pub mod dml;
pub mod filter;
pub mod join;
pub mod scan;
pub mod sort;
pub mod window;

pub use agg::*;
pub use connect_by::*;
pub use filter::*;
pub use join::*;
pub use scan::*;
pub use sort::{FetchCount, FetchWindow, *};
pub use window::*;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

/// Zero-dependency fast non-cryptographic hasher for internal executor hash
/// tables and buckets (`HashJoinExec`, `HashAggregateExec`, `SemiJoinExec`,
/// `DistinctExec`, `SetOpExec`).
#[derive(Clone, Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517cc1b727220a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            self.add(word);
            i += 8;
        }
        if i + 4 <= bytes.len() {
            let word = u32::from_ne_bytes(bytes[i..i + 4].try_into().unwrap());
            self.add(u64::from(word));
            i += 4;
        }
        while i < bytes.len() {
            self.add(u64::from(bytes[i]));
            i += 1;
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
}

pub(crate) type FxBuildHasher = std::hash::BuildHasherDefault<FxHasher>;
pub(crate) type FxHashMap<K, V> = std::collections::HashMap<K, V, FxBuildHasher>;
pub(crate) type FxHashSet<T> = std::collections::HashSet<T, FxBuildHasher>;

use crate::expr::BoundExpr;
use trixdb_core::numeric::{
    NumericDomain, coerce_key_value, domain_value_eq, domain_value_hash,
    opaque_key_eq, opaque_key_hash,
};

/// Reusable caller-owned row buffer that preserves allocation capacity across
/// Volcano operator calls (`Executor::next_into`).
#[derive(Debug, Clone)]
pub struct RowBuf {
    row: Row,
    scratch_bytes: Vec<u8>,
}

impl Default for RowBuf {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl RowBuf {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cols: usize) -> Self {
        Self {
            row: Row::new(Vec::with_capacity(cols)),
            scratch_bytes: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.row.values.clear();
        self.scratch_bytes.clear();
    }

    pub fn resize(&mut self, cols: usize) {
        self.row.values.resize(cols, Value::Null);
    }

    pub fn values(&self) -> &[Value] {
        &self.row.values
    }

    pub fn values_mut(&mut self) -> &mut Vec<Value> {
        &mut self.row.values
    }

    pub fn as_row(&self) -> &Row {
        &self.row
    }

    pub fn as_row_mut(&mut self) -> &mut Row {
        &mut self.row
    }

    pub fn set_from_slice(&mut self, slice: &[Value]) {
        self.row.values.clear();
        self.row.values.extend_from_slice(slice);
    }

    pub fn to_row(&self) -> Row {
        self.row.clone()
    }

    pub fn into_row(self) -> Row {
        self.row
    }

    pub fn scratch_bytes_mut(&mut self) -> &mut Vec<u8> {
        &mut self.scratch_bytes
    }
}

pub trait Executor: Send {
    fn schema(&self) -> &[ColumnMeta];

    /// Populate `out` with the next row. Returns `Ok(true)` if a row was
    /// produced, `Ok(false)` at EOF. Reuses `out`'s existing capacity.
    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError>;

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        let mut buf = RowBuf::with_capacity(self.schema().len());
        if self.next_into(&mut buf)? {
            Ok(Some(buf.into_row()))
        } else {
            Ok(None)
        }
    }

    /// Consume every remaining row, invoking `sink` once per row in order
    /// (P3.2). The default implementation reuses a single `RowBuf` via
    /// `next_into`.
    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let mut buf = RowBuf::with_capacity(self.schema().len());
        while self.next_into(&mut buf)? {
            sink(buf.as_row_mut())?;
        }
        Ok(())
    }

    /// Exact output row count shortcut (J2 count sink).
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
    let mut buf = RowBuf::with_capacity(schema.len());
    while executor.next_into(&mut buf)? {
        rows.push(buf.to_row());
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
                Value::Decimal(_) => 32,
                Value::Timestamp(_)
                | Value::TimestampTz { .. }
                | Value::Time(_)
                | Value::IntervalYm(_)
                | Value::IntervalDs(_) => 16,
                Value::Varchar(text) => 24 + text.len() as u64,
                Value::Bytes(bytes) => 24 + bytes.len() as u64,
            })
            .sum::<u64>()
}

/// Resource limits shared by blocking executors: cooperative cancellation
/// polled at input rows, and a byte budget over materialized input.
#[derive(Clone)]
pub(crate) struct OperatorLimits {
    pub cancel: trixdb_core::cancel::Cancel,
    pub budget_bytes: u64,
    charged: u64,
}

impl Default for OperatorLimits {
    fn default() -> Self {
        Self {
            cancel: trixdb_core::cancel::Cancel::never(),
            budget_bytes: u64::MAX,
            charged: 0,
        }
    }
}

impl OperatorLimits {
    pub(crate) fn new(cancel: trixdb_core::cancel::Cancel, budget_bytes: u64) -> Self {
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


/// Per-position comparison domains plus the key operations built on them.
/// Grouping, distinct and join keys share these so every operation compares,
/// hashes and orders within exactly one numeric domain per key position.
pub(super) fn key_domains_for_types<'a>(
    types: impl Iterator<Item = &'a DataType>,
) -> Vec<Option<NumericDomain>> {
    types.map(NumericDomain::for_type).collect()
}

/// Coerce every value of a key into its position domain. NULL passes through
/// so grouping can coalesce NULL keys; joins filter NULL keys beforehand.
pub(super) fn coerce_key_row(
    values: &[Value],
    domains: &[Option<NumericDomain>],
) -> Result<Vec<Value>, DbError> {
    values
        .iter()
        .zip(domains.iter().copied())
        .map(|(value, domain)| coerce_key_value(value.clone(), domain))
        .collect()
}

pub(super) fn hash_key_position(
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

pub(super) fn hash_key_row(values: &[Value], domains: &[Option<NumericDomain>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = FxHasher::default();
    values.len().hash(&mut hasher);
    for (value, domain) in values.iter().zip(domains.iter().copied()) {
        hash_key_position(value, domain, &mut hasher);
    }
    hasher.finish()
}

pub(super) fn key_position_eq(a: &Value, b: &Value, domain: Option<NumericDomain>) -> bool {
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
        BoundExpr::InSubquery { expr, .. } => collect_expr_columns(expr, out),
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
            for input in spec.inputs() {
                collect_expr_columns(input, out);
            }
        }
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::AggregateRef(_) => {}
    }
}

pub(super) fn key_rows_equal(a: &[Value], b: &[Value], domains: &[Option<NumericDomain>]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .zip(domains.iter().copied())
            .all(|((a, b), domain)| key_position_eq(a, b, domain))
}

