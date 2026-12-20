//! Shared volcano runtime: row buffer, cancellation budgets, and key equality.
//! Production operators in this crate and the remaining scan/filter/sort
//! adapters in `trixdb-sql` both use these types.

use std::sync::Arc;
use trixdb_core::numeric::{NumericDomain, coerce_numeric};

use trixdb_core::{CollationId, ColumnMeta, DataType, DbError, Domain, Row, Value};

use crate::spill::SpillScope;

///  non-cryptographic hasher for internal executor hash
/// tables and buckets (`HashJoinExec`, `HashAggregateExec`, `SemiJoinExec`,
/// `DistinctExec`, `SetOpExec`).
#[derive(Clone, Default)]
pub struct FxHasher {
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

pub type FxBuildHasher = std::hash::BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = std::collections::HashMap<K, V, FxBuildHasher>;
pub type FxHashSet<T> = std::collections::HashSet<T, FxBuildHasher>;

/// Bytes of stored rows a scan reads ahead of its consumer, besides the row it
/// was asked for. Its other limit is a number of rows, which says nothing about
/// tables of large values.
pub(crate) const READ_AHEAD_BYTES: usize = 1 << 20;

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

    /// The row itself, leaving the buffer empty for the next one. A large value
    /// is moved, never copied.
    pub fn take_row(&mut self) -> Row {
        Row::new(std::mem::take(&mut self.row.values))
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

    /// Optionally consume up to `count` rows without producing their values.
    /// `None` leaves the executor untouched and asks the caller to pull rows.
    /// Implementations may only skip work that cannot change query semantics.
    fn skip_rows(&mut self, _count: u64) -> Result<Option<u64>, DbError> {
        Ok(None)
    }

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
        rows.push(buf.take_row());
    }
    Ok((schema, rows))
}

/// Cheap conservative byte estimate of one materialized row: fixed per-row
/// container overhead plus payload sizes. Deliberately approximate — the
/// budget is a resource bound, not an accounting exactness.
pub fn estimate_row_bytes(row: &Row) -> u64 {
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
                Value::Uuid(_) => 16,
                Value::Bytes(bytes) => 24 + bytes.len() as u64,
            })
            .sum::<u64>()
}

/// Resource limits shared by blocking executors: cooperative cancellation
/// polled at input rows, and a byte budget over materialized input.
#[derive(Clone)]
pub struct OperatorLimits {
    pub cancel: trixdb_core::cancel::Cancel,
    pub budget_bytes: u64,
    charged: u64,
    spill: Option<Arc<SpillScope>>,
}

impl Default for OperatorLimits {
    fn default() -> Self {
        Self {
            cancel: trixdb_core::cancel::Cancel::never(),
            budget_bytes: u64::MAX,
            charged: 0,
            spill: None,
        }
    }
}

impl OperatorLimits {
    pub fn new(cancel: trixdb_core::cancel::Cancel, budget_bytes: u64) -> Self {
        Self {
            cancel,
            budget_bytes,
            charged: 0,
            spill: None,
        }
    }

    /// Attach the statement's opt-in private spill scope.
    pub fn with_spill(mut self, spill: Option<Arc<SpillScope>>) -> Self {
        self.spill = spill;
        self
    }

    pub fn spill_scope(&self) -> Option<&Arc<SpillScope>> {
        self.spill.as_ref()
    }

    pub fn charged_bytes(&self) -> u64 {
        self.charged
    }

    /// Poll cancellation at the input-row cadence. This is control-flow
    /// only — no memory is charged here (E5): rows examined are work, not
    /// retained workspace, and a constant-space streaming operator must not
    /// hit a memory cap for scanning many rows.
    pub fn poll_cancel(&mut self, examined: u64) -> Result<(), DbError> {
        if examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        Ok(())
    }

    /// Charge retained workspace bytes against the operator budget. Only
    /// memory the operator actually keeps — group state, distinct keys,
    /// sort buffers, join build rows, pending chunk rows — is charged here,
    /// at the moment it is retained.
    pub fn charge_workspace(&mut self, bytes: u64, operator: &str) -> Result<(), DbError> {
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
    pub fn release_workspace(&mut self, bytes: u64) {
        self.charged = self.charged.saturating_sub(bytes);
    }

    /// Account one input row that IS the retention — build-side hash join
    /// rows and sort buffer rows are kept whole, so their estimated bytes
    /// are the workspace charge. Cancellation polls at the same cadence.
    pub fn account_row(&mut self, examined: u64, row: &Row, operator: &str) -> Result<(), DbError> {
        self.poll_cancel(examined)?;
        self.charge_workspace(estimate_row_bytes(row), operator)
    }
}

/// How the values at one position of a grouping, distinct or join key compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDomain {
    /// As numbers of one kind.
    Numeric(NumericDomain),
    /// As text under a collation that takes different texts for equal.
    Text(CollationId),
    /// By the values themselves.
    Opaque,
}

impl KeyDomain {
    pub const INT: Self = Self::Numeric(NumericDomain::Int);

    /// The domain of keys of `data_type`.
    pub fn of(data_type: &DataType) -> Self {
        if let DataType::Collated { collation, .. } = data_type
            && !collation.key_is_text()
        {
            return Self::Text(*collation);
        }
        Domain::from_data_type(data_type)
            .ok()
            .and_then(|domain| domain.comparison_numeric())
            .map_or(Self::Opaque, Self::Numeric)
    }

    /// The domain in which keys of two types meet.
    pub fn joining(left: &DataType, right: &DataType) -> Self {
        match (Self::of(left), Self::of(right)) {
            (Self::Numeric(left), Self::Numeric(right)) => Self::Numeric(left.max(right)),
            (Self::Text(collation), _) | (_, Self::Text(collation)) => Self::Text(collation),
            _ => Self::Opaque,
        }
    }

    /// The form in which equal values of the key are the same value.
    pub fn coerce(self, value: &Value) -> Result<Value, DbError> {
        match (self, value) {
            (Self::Numeric(domain), _) => coerce_numeric(value, domain),
            (Self::Text(collation), Value::Varchar(text)) => {
                Ok(Value::Bytes(collation.group_key(text).into_owned()))
            }
            _ => Ok(value.clone()),
        }
    }

    /// [`Self::coerce`] borrowing the value where the domain keeps it as it is.
    pub fn coerce_ref<'a>(self, value: &'a Value) -> Result<std::borrow::Cow<'a, Value>, DbError> {
        match (self, value) {
            (Self::Numeric(_), _) | (Self::Text(_), Value::Varchar(_)) => {
                self.coerce(value).map(std::borrow::Cow::Owned)
            }
            _ => Ok(std::borrow::Cow::Borrowed(value)),
        }
    }

    /// [`Self::coerce`] into a slot that persists across rows: text and
    /// collation keys reuse the slot's allocation, so keying a row that joins
    /// an existing group allocates nothing.
    pub fn coerce_into(self, value: &Value, slot: &mut Value) -> Result<(), DbError> {
        match (self, value, slot) {
            (Self::Text(collation), Value::Varchar(text), Value::Bytes(key)) => {
                key.clear();
                collation.group_key_into(text, key);
            }
            (Self::Opaque, Value::Varchar(text), Value::Varchar(key)) => {
                key.clear();
                key.push_str(text);
            }
            (_, _, slot) => *slot = self.coerce(value)?,
        }
        Ok(())
    }
}

/// Per-position comparison domains plus the key operations built on them.
/// Grouping, distinct and join keys share these so every operation compares,
/// hashes and orders within exactly one domain per key position.
pub fn key_domains_for_types<'a>(types: impl Iterator<Item = &'a DataType>) -> Vec<KeyDomain> {
    types.map(KeyDomain::of).collect()
}

/// Coerce every value of a key into its position domain. NULL passes through
/// so grouping can coalesce NULL keys; joins filter NULL keys beforehand.
pub fn coerce_key_row(values: &[Value], domains: &[KeyDomain]) -> Result<Vec<Value>, DbError> {
    values
        .iter()
        .zip(domains)
        .map(|(value, domain)| domain.coerce(value))
        .collect()
}

/// [`coerce_key_row`] into slots that persist across rows (see
/// [`KeyDomain::coerce_into`]).
pub fn coerce_key_row_into(
    values: &[Value],
    domains: &[KeyDomain],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    out.resize(values.len().min(domains.len()), Value::Null);
    for ((value, domain), slot) in values.iter().zip(domains).zip(out.iter_mut()) {
        domain.coerce_into(value, slot)?;
    }
    Ok(())
}

pub fn hash_key_position(value: &Value, domain: KeyDomain, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    if value.is_null() {
        0u8.hash(hasher);
        return;
    }
    // Numeric positions use the transitive comparison domain; every other
    // position compares and hashes the coerced value itself.
    match domain {
        KeyDomain::Numeric(domain) => Domain::from_numeric_comparison(domain).hash_grouped(value),
        _ => trixdb_core::numeric::opaque_key_hash(value),
    }
    .hash(hasher);
}

pub fn hash_key_row(values: &[Value], domains: &[KeyDomain]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = FxHasher::default();
    values.len().hash(&mut hasher);
    for (value, domain) in values.iter().zip(domains) {
        hash_key_position(value, *domain, &mut hasher);
    }
    hasher.finish()
}

pub fn key_position_eq(a: &Value, b: &Value, domain: KeyDomain) -> bool {
    match (a.is_null(), b.is_null()) {
        (true, true) => return true,
        (false, false) => {}
        _ => return false,
    }
    match domain {
        KeyDomain::Numeric(domain) => Domain::from_numeric_comparison(domain).eq_grouped(a, b),
        _ => trixdb_core::numeric::opaque_key_eq(a, b),
    }
}

/// The domain an ordering key of `data_type` sorts in.
pub fn sort_domain(data_type: &DataType) -> Option<Domain> {
    Domain::from_data_type(data_type).ok()
}

/// [`compare_values_for_sort`] without a resolved key domain.
pub fn compare_values_for_sort(
    av: &Value,
    bv: &Value,
    desc: bool,
    nulls_first: bool,
) -> std::cmp::Ordering {
    compare_keys_for_sort(None, av, bv, desc, nulls_first)
}

/// Order two values of one sort key in the key's domain. NULL placement is
/// applied before, and is not reversed by, key direction.
pub fn compare_keys_for_sort(
    domain: Option<&Domain>,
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
            let ordering = match domain {
                Some(domain) => domain.cmp_sort(av, bv, true),
                None => av.cmp_sort(bv, true),
            };
            if desc { ordering.reverse() } else { ordering }
        }
    }
}

pub fn key_rows_equal(a: &[Value], b: &[Value], domains: &[KeyDomain]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .zip(domains)
            .all(|((a, b), domain)| key_position_eq(a, b, *domain))
}
