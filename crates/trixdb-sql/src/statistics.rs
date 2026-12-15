//! Advisory optimizer statistics (P8.5): gathered on request, held in memory,
//! shared by every catalog cut of one engine. They steer the choice between
//! join algorithms and nothing else — a stale or missing entry costs time,
//! never correctness.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use trixdb_core::{DbError, Value};

/// Most-common values retained per column. Bounds the memory of one column's
/// statistics and is what lets a skewed bind value be estimated by itself.
pub const COMMON_VALUES: usize = 16;

/// Statistics of one indexed leading column.
#[derive(Debug, Clone, Default)]
pub struct ColumnStats {
    pub distinct: u64,
    pub nulls: u64,
    /// The most frequent non-null values with their row counts, keyed by
    /// their canonical key bytes so representation never matters.
    pub common: Vec<(Vec<u8>, u64)>,
}

impl ColumnStats {
    /// The lookup form of a value.
    pub fn key_of(value: &Value) -> Vec<u8> {
        trixdb_storage::key_codec::encode_key_component(value, false)
    }

    /// Expected rows matching `column = value`. Without a value (unknown at
    /// plan time) this is the uniform average.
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
    pub rows: u64,
    /// Keyed by column position.
    pub columns: HashMap<usize, ColumnStats>,
}

#[derive(Debug, Clone)]
struct Entry {
    stats: Arc<TableStats>,
    /// Rows written since the gather.
    churn: u64,
}

impl Entry {
    /// A fifth of the table (and at least 50 rows) rewritten makes the
    /// gathered shape untrustworthy.
    fn stale_with(&self, extra_churn: u64) -> bool {
        self.churn.saturating_add(extra_churn) > (self.stats.rows / 5).max(50)
    }
}

/// Engine-wide statistics, keyed by table object id.
#[derive(Debug, Default)]
pub struct StatisticsStore {
    /// Lets the write path skip the lock while nothing was ever gathered.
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

    /// Clone current committed/live table statistics for an isolated child
    /// engine (memory-template fork) so parent/sibling churn never leaks.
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

    /// Fresh statistics for a table, or `None` when absent or stale.
    pub fn get(&self, table_id: u32) -> Option<Arc<TableStats>> {
        self.get_with_pending_churn(table_id, 0)
    }

    /// Fresh statistics accounting for extra uncommitted churn in the calling
    /// session without mutating the shared engine store.
    pub fn get_with_pending_churn(&self, table_id: u32, extra_churn: u64) -> Option<Arc<TableStats>> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let tables = self.tables.read().unwrap_or_else(|e| e.into_inner());
        tables
            .get(&table_id)
            .filter(|entry| !entry.stale_with(extra_churn))
            .map(|entry| Arc::clone(&entry.stats))
    }

    /// Record written rows. Counts uncommitted writes too: statistics are
    /// advisory, and overstating churn only falls back to the default plan.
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

/// Distinct values tracked per column during one gather; beyond this the
/// distinct count is only bounded from above and no new common value is seen.
const TRACKED_VALUES: usize = 100_000;

/// Scan a table in the transaction's view and summarise the leading column of
/// its primary key and of every index. This is the entry point behind
/// `ANALYZE TABLE`; `DBMS_STATS.GATHER_TABLE_STATS` can call it too.
pub fn gather(
    txn: &trixdb_storage::Transaction,
    catalog: &crate::catalog::CatalogState,
    table: &Arc<crate::catalog::TableDef>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<TableStats, DbError> {
    let mut wanted: Vec<usize> = table
        .physical_indexes()
        .filter_map(|index| index.columns.first().map(|column| column.column_idx))
        .chain(table.primary_key.first().copied())
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    let mut needed = vec![false; table.columns.len()];
    for column in &wanted {
        needed[*column] = true;
    }

    let partitions =
        crate::rowstore::partitions_for_scan_controlled(txn, catalog, table, None, None)?;
    let mut scan = crate::rowstore::LazyScan::with_direction(
        Arc::new(trixdb_storage::FrozenReadView::capture(txn)),
        Arc::clone(table),
        partitions,
        None,
        Some(needed),
        None,
        false,
    );

    struct Tally {
        nulls: u64,
        /// Canonical key bytes → rows.
        values: HashMap<Vec<u8>, u64>,
        untracked: u64,
    }
    let mut tallies: Vec<Tally> = wanted
        .iter()
        .map(|_| Tally {
            nulls: 0,
            values: HashMap::new(),
            untracked: 0,
        })
        .collect();
    let mut rows = 0u64;
    scan.scan_each(&mut |row| {
        rows += 1;
        if rows.is_multiple_of(256) {
            cancel.check()?;
        }
        for (column, tally) in wanted.iter().zip(&mut tallies) {
            let value = row.values.get(*column).unwrap_or(&Value::Null);
            if value.is_null() {
                tally.nulls += 1;
                continue;
            }
            // Key the canonical form of the column type, as the index does: a
            // NUMBER column may hold either representation in its rows.
            let canonical =
                crate::rowstore::convert_probe_value(value, &table.columns[*column].data_type);
            let key = ColumnStats::key_of(canonical.as_ref().unwrap_or(value));
            if let Some(count) = tally.values.get_mut(&key) {
                *count += 1;
            } else if tally.values.len() < TRACKED_VALUES {
                tally.values.insert(key, 1);
            } else {
                tally.untracked += 1;
            }
        }
        Ok(())
    })?;

    let columns = wanted
        .into_iter()
        .zip(tallies)
        .map(|(column, tally)| {
            let distinct = tally.values.len() as u64 + tally.untracked;
            let average = rows.saturating_sub(tally.nulls) / distinct.max(1);
            let mut common: Vec<(Vec<u8>, u64)> = tally
                .values
                .into_iter()
                .filter(|(_, count)| *count > average)
                .collect();
            common.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
            common.truncate(COMMON_VALUES);
            let stats = ColumnStats {
                distinct,
                nulls: tally.nulls,
                common,
            };
            (column, stats)
        })
        .collect();
    Ok(TableStats { rows, columns })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skewed_values_are_estimated_from_the_common_list() {
        let column = ColumnStats {
            distinct: 101,
            nulls: 0,
            common: vec![(ColumnStats::key_of(&Value::Int64(0)), 900)],
        };
        assert_eq!(column.equality_rows(1000, Some(&Value::Int64(0))), 900);
        assert_eq!(column.equality_rows(1000, Some(&Value::Int64(7))), 1);
        assert_eq!(column.equality_rows(1000, None), 9);
    }

    #[test]
    fn churn_marks_statistics_stale() {
        let store = StatisticsStore::default();
        store.publish(
            1,
            TableStats {
                rows: 1000,
                columns: HashMap::new(),
            },
        );
        store.note_churn(1, 200);
        assert!(store.get(1).is_some());
        store.note_churn(1, 1);
        assert!(store.get(1).is_none());
    }
}
