//! Advisory optimizer statistics store owned by `trixdb-catalog` (T3, T5).
//! Table scanning (`gather`) lives in `trixdb-rowstore`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use trixdb_core::Value;

/// Most-common values retained per column.
pub const COMMON_VALUES: usize = 16;

/// Statistics of one indexed leading column.
#[derive(Debug, Clone, Default)]
pub struct ColumnStats {
    pub distinct: u64,
    pub nulls: u64,
    pub common: Vec<(Vec<u8>, u64)>,
}

impl ColumnStats {
    pub fn key_of(value: &Value) -> Vec<u8> {
        trixdb_storage::key_codec::encode_key_component(value, false)
    }

    pub fn equality_rows(&self, rows: u64, value: Option<&Value>) -> u64 {
        let non_null = rows.saturating_sub(self.nulls);
        let average = non_null / self.distinct.max(1);
        let Some(value) = value else {
            return average.max(1);
        };
        let key = Self::key_of(value);
        if let Some((_, count)) = self.common.iter().find(|(common, _)| *common == key) {
            return *count;
        }
        let common_rows: u64 = self.common.iter().map(|(_, count)| count).sum();
        let rest_values = self.distinct.saturating_sub(self.common.len() as u64);
        non_null.saturating_sub(common_rows) / rest_values.max(1)
    }
}

/// Statistics of one table at the time it was gathered.
#[derive(Debug, Clone, Default)]
pub struct TableStats {
    /// The table definition these were gathered from: the dependency edge of
    /// the statistics. Column statistics are keyed by slot, so they do not
    /// describe any other version.
    pub definition_version: u64,
    pub rows: u64,
    pub columns: HashMap<usize, ColumnStats>,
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
