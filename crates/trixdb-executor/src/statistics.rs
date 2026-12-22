//! Advisory optimizer statistics gathering (T3/T5).
//! Data structures and [`StatisticsStore`] now live in `trixdb-catalog`; this
//! module retains only table-scanning `gather` until T10 moves it to `trixdb-rowstore`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use trixdb_catalog::TableDef;
pub use trixdb_catalog::{
    COMMON_VALUES, ColumnStats, HISTOGRAM_BUCKETS, HistogramBucket, SAMPLE_BYTES, SAMPLE_ROWS,
    StatisticsStore, TableStats,
};
use trixdb_core::{DataType, DbError, Value};

/// Deterministic SplitMix64 step used for reservoir selection.
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn sample_seed(table: &TableDef, generation: u64) -> u64 {
    let mut seed = u64::from(table.id).wrapping_mul(0xD6E8_FEB8_6659_FD93)
        ^ table.definition_version.rotate_left(23)
        ^ generation.wrapping_mul(0xA076_1D64_78BD_642F);
    if seed == 0 {
        seed = 0x2545_F491_4F6C_DD1D;
    }
    seed
}

struct SampledRow {
    values: Vec<Value>,
    bytes: u64,
}

struct Reservoir {
    state: u64,
    rows: u64,
    retained: Vec<SampledRow>,
    retained_bytes: u64,
}

impl Reservoir {
    fn new(seed: u64) -> Self {
        Self {
            state: seed,
            rows: 0,
            retained: Vec::new(),
            retained_bytes: 0,
        }
    }

    /// Count a row, and read its `values` if the sample takes it.
    fn consider(&mut self, bytes: u64, values: impl FnOnce() -> Vec<Value>) {
        self.rows = self.rows.saturating_add(1);
        let cost = bytes.saturating_add(32);
        if self.retained.len() < SAMPLE_ROWS
            && self.retained_bytes.saturating_add(cost) <= SAMPLE_BYTES
        {
            self.retained.push(SampledRow {
                values: values(),
                bytes: cost,
            });
            self.retained_bytes = self.retained_bytes.saturating_add(cost);
            return;
        }
        if self.retained.is_empty() || self.rows == 0 {
            return;
        }
        let pick = splitmix64(&mut self.state) % self.rows;
        let index = pick as usize;
        if index < self.retained.len() {
            let old = self.retained[index].bytes;
            let next_bytes = self.retained_bytes.saturating_sub(old).saturating_add(cost);
            if next_bytes <= SAMPLE_BYTES {
                self.retained_bytes = next_bytes;
                self.retained[index] = SampledRow {
                    values: values(),
                    bytes: cost,
                };
            }
        }
    }
}

fn build_histogram(
    entries: &BTreeMap<Vec<u8>, u64>,
    scale: &impl Fn(u64) -> u64,
) -> Vec<HistogramBucket> {
    if entries.is_empty() {
        return Vec::new();
    }
    let total: u64 = entries.values().sum();
    let target = (total / HISTOGRAM_BUCKETS as u64).max(1);
    let mut buckets = Vec::with_capacity(HISTOGRAM_BUCKETS);
    let mut iter = entries.iter().peekable();
    let mut lower: Option<Vec<u8>> = None;
    let mut count = 0u64;
    let mut distinct = 0u64;
    while let Some((key, value_count)) = iter.next() {
        if lower.is_none() {
            lower = Some(key.clone());
        }
        count += *value_count;
        distinct += 1;
        let more = iter.peek().is_some();
        if (!more || count >= target) && (buckets.len() + 1 < HISTOGRAM_BUCKETS || !more) {
            buckets.push(HistogramBucket {
                lower: lower.take().unwrap_or_default(),
                upper: key.clone(),
                rows: scale(count),
                distinct,
            });
            count = 0;
            distinct = 0;
        }
    }
    buckets
}

/// Longest key whose column keeps statistics: they stay in memory, and a
/// column of long values is compared by content, not looked up.
const LONGEST_KEY: usize = 128;

/// Whether predicates compare values of this type in key order.
fn is_compared(data_type: &DataType) -> bool {
    !matches!(
        data_type,
        DataType::Blob | DataType::Text(_) | DataType::Json | DataType::Geometry { .. }
    )
}

/// Distinct values among `rows` rows of which `sampled` were read, holding
/// `distinct` values and `once` of them a single time: the estimator of Haas
/// and Stokes, exact for a column of all different or of a few repeated values.
fn estimate_distinct(rows: u64, sampled: u64, distinct: u64, once: u64) -> u64 {
    if sampled >= rows || sampled == 0 {
        return distinct;
    }
    let (rows_, sampled, seen, once) = (rows as f64, sampled as f64, distinct as f64, once as f64);
    let estimate = sampled * seen / (sampled - once + once * sampled / rows_);
    (estimate.round() as u64).clamp(distinct, rows)
}

/// Scan a table in the transaction's view and summarise its columns. Row count
/// and byte total are exact; column distributions use a deterministic bounded
/// reservoir sample.
pub fn gather(
    txn: &trixdb_storage::Transaction,
    catalog: &trixdb_catalog::CatalogState,
    table: &Arc<TableDef>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<TableStats, DbError> {
    let wanted: Vec<usize> = (0..table.columns.len())
        .filter(|column| is_compared(&table.columns[*column].data_type))
        .collect();
    let mut needed = vec![false; table.columns.len()];
    for column in &wanted {
        needed[*column] = true;
    }

    let partitions = crate::partitions_for_scan(txn, catalog, table, &[], None)?;
    let mut scan = crate::LazyScan::new(
        Arc::new(trixdb_storage::FrozenReadView::capture(txn)),
        Arc::clone(table),
        partitions,
        &trixdb_ir::access::AccessPath::Full,
        false,
        Some(needed),
        None,
        None,
    )?;

    let generation = catalog.generation();
    let seed = sample_seed(table, generation);
    let mut reservoir = Reservoir::new(seed);
    let mut total_bytes = 0u64;
    scan.scan_each(&mut |row| {
        let row_bytes = crate::operators::estimate_row_bytes(row);
        total_bytes = total_bytes.saturating_add(row_bytes);
        if reservoir.rows >= 256 && reservoir.rows.is_multiple_of(256) {
            cancel.check()?;
        }
        reservoir.consider(row_bytes, || {
            wanted
                .iter()
                .map(|column| row.values.get(*column).cloned().unwrap_or(Value::Null))
                .collect()
        });
        Ok(())
    })?;

    let rows = reservoir.rows;
    let sampled_rows = reservoir.retained.len() as u64;
    let exact = sampled_rows >= rows;
    let scale = |count: u64| -> u64 {
        if count == 0 || sampled_rows == 0 {
            return 0;
        }
        if exact {
            return count;
        }
        let scaled = (u128::from(count) * u128::from(rows) + u128::from(sampled_rows) / 2)
            / u128::from(sampled_rows);
        u64::try_from(scaled).unwrap_or(u64::MAX)
    };

    let columns = wanted
        .into_iter()
        .enumerate()
        .filter_map(|(position, column)| {
            let mut nulls = 0u64;
            let mut counts: HashMap<Vec<u8>, u64> = HashMap::new();
            for sampled in &reservoir.retained {
                let value = sampled.values.get(position).unwrap_or(&Value::Null);
                if value.is_null() {
                    nulls += 1;
                    continue;
                }
                // Key the canonical form of the column type, as the index does.
                let canonical = table.columns[column].probe_key(value);
                let key = ColumnStats::key_of(canonical.as_ref().unwrap_or(value));
                *counts.entry(key).or_insert(0) += 1;
            }
            let entries: BTreeMap<Vec<u8>, u64> = counts.into_iter().collect();
            if entries.keys().any(|key| key.len() > LONGEST_KEY) {
                return None;
            }
            let once = entries.values().filter(|count| **count == 1).count() as u64;
            let distinct = estimate_distinct(
                rows.saturating_sub(scale(nulls)),
                sampled_rows - nulls,
                entries.len() as u64,
                once,
            );
            let scaled_nulls = scale(nulls);
            let average = rows.saturating_sub(scaled_nulls) / distinct.max(1);
            let mut common: Vec<(Vec<u8>, u64)> = entries
                .iter()
                // One sighting in a sample says nothing about frequency.
                .filter(|(_, count)| exact || **count > 1)
                .map(|(key, count)| (key.clone(), scale(*count)))
                .filter(|(_, count)| *count > average)
                .collect();
            common.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
            common.truncate(COMMON_VALUES);
            let histogram = build_histogram(&entries, &scale);
            let stats = ColumnStats {
                distinct,
                nulls: scaled_nulls,
                common,
                min: entries.keys().next().cloned(),
                max: entries.keys().next_back().cloned(),
                histogram,
            };
            Some((column, stats))
        })
        .collect();
    Ok(TableStats {
        definition_version: table.definition_version,
        rows,
        total_bytes,
        sampled_rows,
        sample_seed: seed,
        generation,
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
            ..Default::default()
        };
        assert_eq!(column.equality_rows(1000, Some(&Value::Int64(0))), 900);
        assert_eq!(column.equality_rows(1000, Some(&Value::Int64(7))), 1);
        assert_eq!(column.equality_rows(1000, None), 9);
    }

    #[test]
    fn distinct_values_are_scaled_from_the_sample() {
        // All different, a few repeated, and everything read.
        assert_eq!(estimate_distinct(200_000, 4096, 4096, 4096), 200_000);
        assert_eq!(estimate_distinct(200_000, 4096, 5, 0), 5);
        assert_eq!(estimate_distinct(100, 100, 40, 30), 40);
        // 10,000 values twenty times each: 4096 draws find about 3360 values,
        // 2720 of them once.
        let estimate = estimate_distinct(200_000, 4096, 3360, 2720);
        assert!((8_000..=12_000).contains(&estimate), "{estimate}");
    }

    #[test]
    fn churn_marks_statistics_stale() {
        let store = StatisticsStore::default();
        store.publish(
            1,
            TableStats {
                definition_version: 1,
                rows: 1000,
                ..Default::default()
            },
        );
        store.note_churn(1, 200);
        assert!(store.get(1).is_some());
        store.note_churn(1, 1);
        assert!(store.get(1).is_none());
    }

    #[test]
    fn histogram_range_estimate_uses_buckets_and_nulls() {
        let key = |n: i64| ColumnStats::key_of(&Value::Int64(n));
        let entries: BTreeMap<Vec<u8>, u64> = (0..100).map(|n| (key(n), 1)).collect();
        let histogram = build_histogram(&entries, &(|count| count));
        assert!(!histogram.is_empty());
        assert!(histogram.len() <= HISTOGRAM_BUCKETS);
        let stats = ColumnStats {
            distinct: 100,
            nulls: 10,
            common: Vec::new(),
            min: Some(key(0)),
            max: Some(key(99)),
            histogram,
        };
        let all = stats.range_rows(110, None, None);
        assert_eq!(all, 100);
        let low = key(10);
        let high = key(19);
        let middle = stats.range_rows(110, Some((&low, true)), Some((&high, true)));
        assert!(middle > 0 && middle < all, "middle estimate {middle}");
        let inverted = stats.range_rows(110, Some((&high, true)), Some((&low, true)));
        assert_eq!(inverted, 0);
        assert_eq!(stats.null_fraction_bps(110), 909);
    }

    #[test]
    fn reservoir_is_deterministic_and_bounded() {
        let mut first = Reservoir::new(42);
        let mut second = Reservoir::new(42);
        for row in 0..10_000u64 {
            let values = vec![Value::Int64(row as i64)];
            first.consider(96, || values.clone());
            second.consider(96, || values);
        }
        assert_eq!(first.rows, 10_000);
        assert_eq!(first.retained.len(), SAMPLE_ROWS);
        assert!(first.retained_bytes <= SAMPLE_BYTES);
        let a: Vec<i64> = first
            .retained
            .iter()
            .map(|row| match row.values[0] {
                Value::Int64(value) => value,
                _ => unreachable!(),
            })
            .collect();
        let b: Vec<i64> = second
            .retained
            .iter()
            .map(|row| match row.values[0] {
                Value::Int64(value) => value,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(a, b);
    }

    #[test]
    fn exact_table_stats_confidence_and_row_bytes() {
        let stats = TableStats {
            definition_version: 1,
            rows: 100,
            total_bytes: 9_600,
            sampled_rows: 100,
            ..Default::default()
        };
        assert!(stats.is_exact());
        assert_eq!(stats.confidence_bps(), 10_000);
        assert_eq!(stats.bytes_per_row(), 96);
        let sampled = TableStats {
            rows: 100,
            sampled_rows: 25,
            ..stats
        };
        assert!(!sampled.is_exact());
        assert_eq!(sampled.confidence_bps(), 2_500);
    }
}
