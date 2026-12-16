//! Advisory optimizer statistics gathering (T3/T5).
//! Data structures and [`StatisticsStore`] now live in `trixdb-catalog`; this
//! module retains only table-scanning `gather` until T10 moves it to `trixdb-rowstore`.

use std::collections::HashMap;
use std::sync::Arc;

use trixdb_core::{DbError, Value};
pub use trixdb_catalog::{COMMON_VALUES, ColumnStats, StatisticsStore, TableStats};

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

    let partitions = trixdb_executor::partitions_for_scan(txn, catalog, table, &[], None)?;
    let mut scan = trixdb_executor::LazyScan::new(
        Arc::new(trixdb_storage::FrozenReadView::capture(txn)),
        Arc::clone(table),
        partitions,
        &trixdb_ir::access::AccessPath::Full,
        false,
        Some(needed),
        None,
        None,
    )?;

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
                table.columns[*column].probe_key(value);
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
    Ok(TableStats {
        definition_version: table.definition_version,
        rows,
        columns,
    })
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
                definition_version: 1,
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
