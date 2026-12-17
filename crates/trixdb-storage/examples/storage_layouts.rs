//! Compares the persistent layouts: load, read, commit, reopen and partition
//! drop over growing partition counts, one JSON line per measurement.
//! `tests/storage_layout.rs` checks their behaviour; this only times them:
//!   cargo run --release -p trixdb-storage --example storage_layouts

use std::time::Instant;

use trixdb_storage::key_codec::meta_partition_key;
#[cfg(feature = "grouped-layouts")]
use trixdb_storage::{GroupedRedbKv, StorageLayout};
use trixdb_storage::{OrderedKv, RedbKv, SingleFileRedbKv, WriteOp};

type Batch = Vec<(u64, Vec<(Vec<u8>, WriteOp)>)>;

fn recursive_stats(root: &std::path::Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files += 1;
                bytes += entry.metadata().unwrap().len();
            }
        }
    }
    (files, bytes)
}

fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let index = ((values.len() - 1) as f64 * fraction).round() as usize;
    values[index]
}

fn main() {
    struct Scenario {
        fixed_total_rows: Option<u64>,
        fixed_rows_per_partition: Option<u64>,
    }
    let scenarios = [
        Scenario {
            fixed_total_rows: Some(1_000),
            fixed_rows_per_partition: None,
        },
        Scenario {
            fixed_total_rows: None,
            fixed_rows_per_partition: Some(10),
        },
    ];
    let partition_counts = [1u64, 10, 100, 1_000];
    type OpenLayout = fn(&std::path::Path) -> Box<dyn OrderedKv>;
    #[allow(unused_mut)]
    let mut layouts: Vec<(&str, OpenLayout)> = vec![
        ("file_per_partition", |root| {
            Box::new(RedbKv::open(root).unwrap())
        }),
        ("single_file", |root| {
            Box::new(SingleFileRedbKv::open(root).unwrap())
        }),
    ];
    #[cfg(feature = "grouped-layouts")]
    {
        layouts.push(("grouped4", |root| {
            Box::new(GroupedRedbKv::open_grouped(root, StorageLayout::Grouped4).unwrap())
        }));
        layouts.push(("grouped16", |root| {
            Box::new(GroupedRedbKv::open_grouped(root, StorageLayout::Grouped16).unwrap())
        }));
        layouts.push(("grouped64", |root| {
            Box::new(GroupedRedbKv::open_grouped(root, StorageLayout::Grouped64).unwrap())
        }));
    }
    let value = vec![b'v'; 64];
    for scenario in &scenarios {
        for partition_count in partition_counts {
            let rows_per_partition =
                match (scenario.fixed_total_rows, scenario.fixed_rows_per_partition) {
                    (Some(total), _) => (total / partition_count).max(1),
                    (_, Some(each)) => each,
                    _ => unreachable!(),
                };
            let total_rows = rows_per_partition * partition_count;
            for &(layout_name, open) in &layouts {
                let dir = tempfile::tempdir().unwrap();
                let started = Instant::now();
                let kv = open(dir.path());
                let prepare = started.elapsed().as_secs_f64() * 1e6;
                for partition in 1..=partition_count {
                    kv.ensure_partition(partition).unwrap();
                }
                let prepare = started.elapsed().as_secs_f64() * 1e6 - prepare;
                let load_started = Instant::now();
                let batch_partitions = 32u64;
                let mut first = 1u64;
                while first <= partition_count {
                    let last = (first + batch_partitions - 1).min(partition_count);
                    let mut batch: Batch = Vec::new();
                    for partition in first..=last {
                        batch.push((
                            0,
                            vec![(meta_partition_key(1, partition), WriteOp::Put(vec![1]))],
                        ));
                        let mut ops = Vec::with_capacity(rows_per_partition as usize);
                        for row in 0..rows_per_partition {
                            ops.push((
                                format!("row-{row:06}").into_bytes(),
                                WriteOp::Put(value.clone()),
                            ));
                        }
                        batch.push((partition, ops));
                    }
                    kv.apply_batch(&batch).unwrap();
                    first = last + 1;
                }
                let load = load_started.elapsed().as_secs_f64() * 1e6;
                let snapshot_started = Instant::now();
                let snapshot = kv.snapshot().unwrap();
                let snapshot_us = snapshot_started.elapsed().as_secs_f64() * 1e6;
                let mut point_samples = Vec::new();
                let read_partitions = partition_count.min(40);
                for iteration in 0..200usize {
                    let partition = 1 + (iteration as u64 % read_partitions);
                    let row = iteration as u64 % rows_per_partition;
                    let key = format!("row-{row:06}").into_bytes();
                    let started = Instant::now();
                    let found = snapshot.get(partition, &key).unwrap();
                    point_samples.push(started.elapsed().as_secs_f64() * 1e6);
                    assert!(found.is_some());
                }
                drop(snapshot);
                let mut commit_samples = Vec::new();
                for iteration in 0..8u64 {
                    let key = format!("row-{:06}", iteration % rows_per_partition).into_bytes();
                    let started = Instant::now();
                    kv.apply_batch(&[(1, vec![(key, WriteOp::Put(value.clone()))])])
                        .unwrap();
                    commit_samples.push(started.elapsed().as_secs_f64() * 1e6);
                }
                let batch_partitions = partition_count.min(32);
                let mut multi: Batch = Vec::new();
                for partition in 1..=batch_partitions {
                    multi.push((
                        partition,
                        vec![(b"batch".to_vec(), WriteOp::Put(value.clone()))],
                    ));
                }
                let batch_started = Instant::now();
                kv.apply_batch(&multi).unwrap();
                let batch_commit_us = batch_started.elapsed().as_secs_f64() * 1e6;
                kv.close().unwrap();
                drop(kv);
                let (files_before_drop, bytes_before_drop) = recursive_stats(dir.path());

                let reopen_started = Instant::now();
                let reopened = open(dir.path());
                let reopen_us = reopen_started.elapsed().as_secs_f64() * 1e6;
                let snapshot_started = Instant::now();
                let snapshot = reopened.snapshot().unwrap();
                let snapshot_after_reopen_us = snapshot_started.elapsed().as_secs_f64() * 1e6;
                let key = format!("row-{:06}", rows_per_partition - 1).into_bytes();
                assert!(snapshot.get(partition_count, &key).unwrap().is_some());
                drop(snapshot);
                reopened.mark_partition_dropped(partition_count).unwrap();
                reopened.close().unwrap();
                drop(reopened);
                let (files_after_drop, bytes_after_drop) = recursive_stats(dir.path());
                let point_p95 = percentile(&mut point_samples, 0.95);
                let point_mean = point_samples.iter().sum::<f64>() / point_samples.len() as f64;
                let commit_p50 = percentile(&mut commit_samples, 0.50);
                let commit_p95 = percentile(&mut commit_samples, 0.95);
                println!(
                    "STORAGE_LAYOUT_MEASUREMENT {{\"layout\":\"{layout_name}\",\"partitions\":{partition_count},\"rows_per_partition\":{rows_per_partition},\"total_rows\":{total_rows},\"prepare_us\":{prepare:.1},\"load_us\":{load:.1},\"files\":{files_before_drop},\"bytes\":{bytes_before_drop},\"reopen_us\":{reopen_us:.1},\"snapshot_us\":{snapshot_us:.1},\"snapshot_after_reopen_us\":{snapshot_after_reopen_us:.1},\"point_mean_us\":{point_mean:.2},\"point_p95_us\":{point_p95:.2},\"commit_p50_us\":{commit_p50:.1},\"commit_p95_us\":{commit_p95:.1},\"batch_commit_us\":{batch_commit_us:.1},\"files_after_drop\":{files_after_drop},\"bytes_after_drop\":{bytes_after_drop}}}"
                );
            }
        }
    }
}
