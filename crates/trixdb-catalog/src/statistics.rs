//! Advisory optimizer statistics store owned by `trixdb-catalog` (T3, T5).
//! Table scanning (`gather`) lives in `trixdb-rowstore`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use trixdb_core::Value;

/// Most-common values retained per column.
pub const COMMON_VALUES: usize = 16;
/// Maximum rows retained in the deterministic sample used by a gather.
pub const SAMPLE_ROWS: usize = 4_096;
/// Maximum estimated payload bytes retained by a sample.
pub const SAMPLE_BYTES: u64 = 1 << 20;
/// Maximum range buckets retained per column histogram.
pub const HISTOGRAM_BUCKETS: usize = 32;

/// One equi-depth range bucket over a column's canonical key bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistogramBucket {
    pub lower: Vec<u8>,
    pub upper: Vec<u8>,
    pub rows: u64,
    pub distinct: u64,
}

/// Statistics of one indexed leading column.
#[derive(Debug, Clone, Default)]
pub struct ColumnStats {
    pub distinct: u64,
    pub nulls: u64,
    pub common: Vec<(Vec<u8>, u64)>,
    /// Canonical key bytes of the smallest and largest sampled non-null value.
    pub min: Option<Vec<u8>>,
    pub max: Option<Vec<u8>>,
    /// Bounded equi-depth histogram over the sampled non-null values. Bounds
    /// are inclusive canonical key bytes and buckets are ordered ascending.
    pub histogram: Vec<HistogramBucket>,
}

impl ColumnStats {
    pub fn key_of(value: &Value) -> Vec<u8> {
        trixdb_storage::key_codec::encode_key_component(value, false)
    }

    pub fn null_fraction_bps(&self, rows: u64) -> u32 {
        if rows == 0 {
            return 0;
        }
        ((self.nulls.min(rows) as u128 * 10_000) / rows as u128) as u32
    }

    pub fn equality_rows(&self, rows: u64, value: Option<&Value>) -> u64 {
        let key = value.map(Self::key_of);
        self.equality_rows_key(rows, key.as_deref())
    }

    /// Rows expected to have the canonical key bytes `key`; `None` is an
    /// unknown value. Estimates use the common-value list and distinct count.
    pub fn equality_rows_key(&self, rows: u64, key: Option<&[u8]>) -> u64 {
        let non_null = rows.saturating_sub(self.nulls);
        let average = non_null / self.distinct.max(1);
        let Some(key) = key else {
            return average.max(1);
        };
        if let Some((_, count)) = self.common.iter().find(|(common, _)| common == key) {
            return *count;
        }
        if self
            .min
            .as_deref()
            .is_some_and(|min| key < min)
            || self
                .max
                .as_deref()
                .is_some_and(|max| key > max)
        {
            return 0;
        }
        let common_rows: u64 = self.common.iter().map(|(_, count)| count).sum();
        let rest_values = self.distinct.saturating_sub(self.common.len() as u64);
        non_null.saturating_sub(common_rows) / rest_values.max(1)
    }

    /// Estimated rows whose canonical key lies in the given bounds. Bounds are
    /// `(key_bytes, inclusive)`; an absent bound is unbounded on that side.
    pub fn range_rows(
        &self,
        rows: u64,
        lower: Option<(&[u8], bool)>,
        upper: Option<(&[u8], bool)>,
    ) -> u64 {
        let non_null = rows.saturating_sub(self.nulls);
        if non_null == 0 {
            return 0;
        }
        if let (Some((low, low_inc)), Some((high, high_inc))) = (lower, upper) {
            let order = low.cmp(high);
            if order.is_gt() || (order.is_eq() && (!low_inc || !high_inc)) {
                return 0;
            }
        }
        if self.histogram.is_empty() {
            return non_null;
        }
        let mut total = 0u64;
        for bucket in &self.histogram {
            let excluded = lower.is_some_and(|(low, inclusive)| {
                bucket.upper.as_slice() < low
                    || (bucket.upper.as_slice() == low && !inclusive)
            }) || upper.is_some_and(|(high, inclusive)| {
                bucket.lower.as_slice() > high
                    || (bucket.lower.as_slice() == high && !inclusive)
            });
            if excluded {
                continue;
            }
            let inside_lower = lower.is_none_or(|(low, inclusive)| {
                bucket.lower.as_slice() > low
                    || (bucket.lower.as_slice() == low && inclusive)
            });
            let inside_upper = upper.is_none_or(|(high, inclusive)| {
                bucket.upper.as_slice() < high
                    || (bucket.upper.as_slice() == high && inclusive)
            });
            if inside_lower && inside_upper {
                total = total.saturating_add(bucket.rows);
            } else {
                total = total.saturating_add((bucket.rows / 2).max(1));
            }
        }
        total.min(non_null)
    }
}

/// Statistics of one table at the time it was gathered.
#[derive(Debug, Clone, Default)]
pub struct TableStats {
    /// The table definition these were gathered from: the dependency edge of
    /// the statistics. Column statistics are keyed by slot, so they do not
    /// describe any other version.
    pub definition_version: u64,
    /// Exact rows counted by the gather.
    pub rows: u64,
    /// Estimated payload bytes of all rows counted by the gather.
    pub total_bytes: u64,
    /// Rows retained in the deterministic sample; equals `rows` when the
    /// table fit inside the sample budget.
    pub sampled_rows: u64,
    /// Seed used for reservoir selection, so a sample is reproducible.
    pub sample_seed: u64,
    /// Committed catalog generation when the gather ran.
    pub generation: u64,
    pub columns: HashMap<usize, ColumnStats>,
}

impl TableStats {
    pub fn bytes_per_row(&self) -> u64 {
        if self.rows == 0 {
            return 0;
        }
        self.total_bytes.div_ceil(self.rows)
    }

    /// Confidence as the sampled share of rows in basis points: 10,000 means
    /// exact, smaller values identify a bounded sample.
    pub fn confidence_bps(&self) -> u32 {
        if self.rows == 0 || self.sampled_rows >= self.rows {
            return 10_000;
        }
        ((self.sampled_rows as u128 * 10_000) / self.rows as u128) as u32
    }

    pub fn is_exact(&self) -> bool {
        self.sampled_rows >= self.rows
    }
}

#[derive(Debug, Clone)]
struct Entry {
    stats: Arc<TableStats>,
    churn: u64,
}

impl Entry {
    fn stale_with(&self, extra_churn: u64) -> bool {
        self.churn.saturating_add(extra_churn) > (self.stats.rows / 5).max(50)
    }
}

/// Engine-wide statistics, keyed by table object id.
#[derive(Debug, Default)]
pub struct StatisticsStore {
    any: AtomicBool,
    tables: RwLock<HashMap<u32, Entry>>,
}

impl StatisticsStore {
    pub fn publish(&self, table_id: u32, stats: TableStats) {
        let mut tables = self.tables.write().unwrap_or_else(|e| e.into_inner());
        tables.insert(
            table_id,
            Entry {
                stats: Arc::new(stats),
                churn: 0,
            },
        );
        self.any.store(true, Ordering::Release);
    }

    pub fn fork_snapshot(&self) -> Self {
        if !self.any.load(Ordering::Acquire) {
            return Self::default();
        }
        let tables = self.tables.read().unwrap_or_else(|e| e.into_inner()).clone();
        Self {
            any: AtomicBool::new(!tables.is_empty()),
            tables: RwLock::new(tables),
        }
    }

    pub fn get(&self, table_id: u32) -> Option<Arc<TableStats>> {
        self.fresh(table_id, 0)
    }

    /// Statistics usable for the definition `definition_version` of the table.
    pub fn get_with_pending_churn(
        &self,
        table_id: u32,
        definition_version: u64,
        extra_churn: u64,
    ) -> Option<Arc<TableStats>> {
        self.fresh(table_id, extra_churn)
            .filter(|stats| stats.definition_version == definition_version)
    }

    fn fresh(&self, table_id: u32, extra_churn: u64) -> Option<Arc<TableStats>> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let tables = self.tables.read().unwrap_or_else(|e| e.into_inner());
        tables
            .get(&table_id)
            .filter(|entry| !entry.stale_with(extra_churn))
            .map(|entry| Arc::clone(&entry.stats))
    }

    pub fn note_churn(&self, table_id: u32, rows: u64) {
        if !self.any.load(Ordering::Acquire) {
            return;
        }
        let mut tables = self.tables.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = tables.get_mut(&table_id) {
            entry.churn = entry.churn.saturating_add(rows);
        }
    }

    pub fn invalidate(&self, table_id: u32) {
        if !self.any.load(Ordering::Acquire) {
            return;
        }
        let mut tables = self.tables.write().unwrap_or_else(|e| e.into_inner());
        tables.remove(&table_id);
    }
}
