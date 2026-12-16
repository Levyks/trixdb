//! Persisted storage-layout id and the single-file redb layout prototype:
//! namespaces, adjacent bounds, reverse scans, snapshots, lifecycle, recovery
//! and touched-file measurement.

#![cfg(feature = "redb")]

#[cfg(feature = "grouped-layouts")]
use trixdb_storage::GroupedRedbKv;
use trixdb_storage::key_codec::meta_partition_key;
use trixdb_storage::{
    FORMAT_MARKER_KEY, FORMAT_MARKER_VALUE, OrderedKv, RedbKv, SingleFileRedbKv, StorageLayout,
    WriteOp,
};

const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");

type Batch = Vec<(u64, Vec<(Vec<u8>, WriteOp)>)>;

fn write_directly(path: &std::path::Path, entries: &[(&[u8], &[u8])]) {
    let db = redb::Database::create(path).unwrap();
    let write = db.begin_write().unwrap();
    {
        let mut table = write.open_table(KV_TABLE).unwrap();
        for (key, value) in entries {
            table.insert(*key, *value).unwrap();
        }
    }
    write.commit().unwrap();
}

fn recursive_file_count(root: &std::path::Path) -> usize {
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn redb_persists_layout_id_and_rejects_unknown_or_malformed_ids() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_eq!(kv.layout(), StorageLayout::FilePerPartition);
        kv.close().unwrap();
    }
    {
        let db = redb::Database::create(dir.path().join("meta.redb")).unwrap();
        let read = db.begin_read().unwrap();
        let table = read.open_table(KV_TABLE).unwrap();
        let stored = table
            .get(&FORMAT_MARKER_KEY[..])
            .unwrap()
            .map(|value| value.value().to_vec());
        assert_eq!(stored.as_deref(), Some(FORMAT_MARKER_VALUE));
    }
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_eq!(kv.layout(), StorageLayout::FilePerPartition);
        kv.close().unwrap();
    }

    write_directly(
        &dir.path().join("meta.redb"),
        &[(&FORMAT_MARKER_KEY, b"TRIXDB\x01\x7f")],
    );
    let error = RedbKv::open(dir.path())
        .err()
        .expect("unknown layout must fail");
    assert!(
        error.to_string().contains("unsupported storage layout id"),
        "unexpected error: {error}"
    );

    write_directly(
        &dir.path().join("meta.redb"),
        &[(&FORMAT_MARKER_KEY, b"TRIXDB\x01\x01\x02")],
    );
    let error = RedbKv::open(dir.path())
        .err()
        .expect("malformed layout must fail");
    assert!(
        error.to_string().contains("malformed storage layout id"),
        "unexpected error: {error}"
    );

    // Legacy marker-only stores without a layout suffix are explicitly treated
    // as the original file-per-partition layout rather than guessed.
    let legacy = tempfile::tempdir().unwrap();
    write_directly(
        &legacy.path().join("meta.redb"),
        &[(&FORMAT_MARKER_KEY, b"TRIXDB\x01")],
    );
    let kv = RedbKv::open(legacy.path()).unwrap();
    assert_eq!(kv.layout(), StorageLayout::FilePerPartition);
    kv.close().unwrap();
}

#[test]
fn single_file_layout_namespaces_snapshots_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let kv = SingleFileRedbKv::open(dir.path()).unwrap();
    assert_eq!(kv.layout(), StorageLayout::SingleFile);
    assert_eq!(recursive_file_count(dir.path()), 1);

    kv.ensure_partition(1).unwrap();
    kv.ensure_partition(2).unwrap();
    kv.apply_batch(&[
        (
            0,
            vec![
                (meta_partition_key(42, 1), WriteOp::Put(vec![1])),
                (meta_partition_key(42, 2), WriteOp::Put(vec![1])),
            ],
        ),
        (
            1,
            vec![
                (b"a".to_vec(), WriteOp::Put(b"one".to_vec())),
                (b"b".to_vec(), WriteOp::Put(b"two".to_vec())),
                (b"c".to_vec(), WriteOp::Put(b"three".to_vec())),
                (b"d".to_vec(), WriteOp::Put(b"four".to_vec())),
            ],
        ),
        (
            2,
            vec![
                (b"a".to_vec(), WriteOp::Put(b"right-a".to_vec())),
                (b"z".to_vec(), WriteOp::Put(b"right-z".to_vec())),
            ],
        ),
    ])
    .unwrap();
    assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 1, 2]);
    assert_eq!(recursive_file_count(dir.path()), 1);

    let snapshot = kv.snapshot().unwrap();
    assert_eq!(snapshot.get(1, b"b").unwrap(), Some(b"two".to_vec()));
    let mut visited = Vec::new();
    assert!(
        snapshot
            .get_with(1, b"c", &mut |value| {
                visited.push(value.to_vec());
                Ok(())
            })
            .unwrap()
    );
    assert_eq!(visited, vec![b"three".to_vec()]);

    let forward: Vec<Vec<u8>> = snapshot
        .scan(1, b"b", b"d")
        .unwrap()
        .map(|item| item.unwrap().0)
        .collect();
    assert_eq!(forward, vec![b"b".to_vec(), b"c".to_vec()]);
    assert!(
        snapshot.scan(1, b"z", b"a").unwrap().next().is_none(),
        "reversed adjacent bounds are empty"
    );
    assert_eq!(snapshot.scan(1, b"c", b"\xff").unwrap().count(), 2);
    assert_eq!(snapshot.scan(2, b"", b"\xff").unwrap().count(), 2);

    let mut walk = Vec::new();
    snapshot
        .visit(1, b"", b"\xff", &mut |key, _| {
            walk.push(key.to_vec());
            Ok(trixdb_storage::Visit::Continue)
        })
        .unwrap();
    assert_eq!(
        walk,
        vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()]
    );
    let mut reverse = Vec::new();
    snapshot
        .visit_reverse(1, b"", b"\xff", &mut |key, _| {
            reverse.push(key.to_vec());
            Ok(trixdb_storage::Visit::Continue)
        })
        .unwrap();
    assert_eq!(
        reverse,
        vec![b"d".to_vec(), b"c".to_vec(), b"b".to_vec(), b"a".to_vec()]
    );
    let mut all = Vec::new();
    snapshot
        .for_each(1, &mut |key, _| {
            all.push(key.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(
        all,
        vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()]
    );

    // Snapshot isolation across a multi-partition atomic batch.
    kv.apply_batch(&[
        (
            1,
            vec![
                (b"a".to_vec(), WriteOp::Put(b"ONE".to_vec())),
                (b"b".to_vec(), WriteOp::Delete),
                (b"e".to_vec(), WriteOp::Put(b"five".to_vec())),
            ],
        ),
        (2, vec![(b"z".to_vec(), WriteOp::Delete)]),
    ])
    .unwrap();
    assert_eq!(snapshot.get(1, b"a").unwrap(), Some(b"one".to_vec()));
    assert_eq!(snapshot.get(1, b"b").unwrap(), Some(b"two".to_vec()));
    assert_eq!(snapshot.get(2, b"z").unwrap(), Some(b"right-z".to_vec()));
    let newer = kv.snapshot().unwrap();
    assert_eq!(newer.get(1, b"a").unwrap(), Some(b"ONE".to_vec()));
    assert_eq!(newer.get(1, b"b").unwrap(), None);
    assert_eq!(newer.get(1, b"e").unwrap(), Some(b"five".to_vec()));
    assert_eq!(newer.get(2, b"z").unwrap(), None);

    // A missing partition rejects the whole batch before changing anything.
    let error = kv
        .apply_batch(&[
            (1, vec![(b"a".to_vec(), WriteOp::Put(b"bad".to_vec()))]),
            (99, vec![(b"x".to_vec(), WriteOp::Put(b"y".to_vec()))]),
        ])
        .unwrap_err();
    assert!(matches!(error, trixdb_core::DbError::Partition(_)));
    assert_eq!(newer.get(1, b"a").unwrap(), Some(b"ONE".to_vec()));
    assert_eq!(newer.get(99, b"x").unwrap(), None);

    // Dropping a partition is invisible to new snapshots and old snapshots
    // keep their MVCC view; reopen preserves the tombstone.
    let before_drop = kv.snapshot().unwrap();
    kv.mark_partition_dropped(2).unwrap();
    assert_eq!(before_drop.get(2, b"a").unwrap(), Some(b"right-a".to_vec()));
    assert_eq!(newer.get(2, b"a").unwrap(), Some(b"right-a".to_vec()));
    let after_drop = kv.snapshot().unwrap();
    assert_eq!(after_drop.get(2, b"a").unwrap(), None);
    assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 1]);
    assert!(kv.ensure_partition(2).is_err());
    drop(snapshot);
    drop(newer);
    drop(before_drop);
    drop(after_drop);
    kv.close().unwrap();

    let reopened = SingleFileRedbKv::open(dir.path()).unwrap();
    assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 1]);
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(snapshot.get(1, b"a").unwrap(), Some(b"ONE".to_vec()));
    assert_eq!(snapshot.get(1, b"e").unwrap(), Some(b"five".to_vec()));
    assert_eq!(snapshot.get(2, b"a").unwrap(), None);
    assert_eq!(recursive_file_count(dir.path()), 1);
    reopened.close().unwrap();
}

#[test]
fn layout_file_touch_measurement_single_file_vs_per_partition() {
    let partitions: Vec<u64> = (1..=8).collect();
    let per_partition_dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(per_partition_dir.path()).unwrap();
        for partition in &partitions {
            kv.ensure_partition(*partition).unwrap();
        }
        let batch: Batch = partitions
            .iter()
            .chain(std::iter::once(&0))
            .map(|partition| {
                let key = if *partition == 0 {
                    meta_partition_key(42, 1)
                } else {
                    b"k".to_vec()
                };
                (*partition, vec![(key, WriteOp::Put(b"v".to_vec()))])
            })
            .collect();
        kv.apply_batch(&batch).unwrap();
        kv.close().unwrap();
    }
    let single_dir = tempfile::tempdir().unwrap();
    {
        let kv = SingleFileRedbKv::open(single_dir.path()).unwrap();
        for partition in &partitions {
            kv.ensure_partition(*partition).unwrap();
        }
        let batch: Batch = partitions
            .iter()
            .chain(std::iter::once(&0))
            .map(|partition| {
                let key = if *partition == 0 {
                    meta_partition_key(42, 1)
                } else {
                    b"k".to_vec()
                };
                (*partition, vec![(key, WriteOp::Put(b"v".to_vec()))])
            })
            .collect();
        kv.apply_batch(&batch).unwrap();
        kv.close().unwrap();
    }
    let per_partition_files = recursive_file_count(per_partition_dir.path());
    let single_files = recursive_file_count(single_dir.path());
    assert_eq!(
        per_partition_files,
        1 + partitions.len(),
        "meta.redb plus one file per partition"
    );
    assert_eq!(single_files, 1, "the single-file layout touches one file");
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_layouts_bound_file_count_and_keep_snapshots_consistent() {
    for (layout, group_size) in [
        (StorageLayout::Grouped4, 4u64),
        (StorageLayout::Grouped16, 16u64),
        (StorageLayout::Grouped64, 64u64),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let partitions = [1u64, group_size, group_size * 2 + 1];
        let deep = partitions[2];
        {
            let kv = GroupedRedbKv::open_grouped(dir.path(), layout).unwrap();
            assert_eq!(kv.layout(), layout);
            for partition in partitions {
                kv.ensure_partition(partition).unwrap();
            }
            for partition in partitions {
                kv.ensure_partition(partition).unwrap();
            }
            // group0 has metadata plus partition 1; group1 partition N;
            // group2 partition 2N+1.
            assert_eq!(recursive_file_count(dir.path()), 3, "{layout:?}");

            let mut batch: Batch = vec![(
                0,
                partitions
                    .iter()
                    .map(|partition| (meta_partition_key(7, *partition), WriteOp::Put(vec![1])))
                    .collect(),
            )];
            for partition in partitions {
                batch.push((
                    partition,
                    vec![
                        (
                            b"a".to_vec(),
                            WriteOp::Put(format!("old-{partition}").into_bytes()),
                        ),
                        (b"b".to_vec(), WriteOp::Put(b"bee".to_vec())),
                    ],
                ));
            }
            kv.apply_batch(&batch).unwrap();
            assert_eq!(
                kv.live_partition_ids().unwrap(),
                vec![0, 1, group_size, deep]
            );
            assert_eq!(recursive_file_count(dir.path()), 3, "{layout:?}");

            let before = kv.snapshot().unwrap();
            for partition in partitions {
                assert_eq!(
                    before.get(partition, b"a").unwrap(),
                    Some(format!("old-{partition}").into_bytes())
                );
            }
            let mut across: Batch = vec![(
                0,
                partitions
                    .iter()
                    .map(|partition| (meta_partition_key(8, *partition), WriteOp::Put(vec![1])))
                    .collect(),
            )];
            for partition in partitions {
                across.push((
                    partition,
                    vec![
                        (
                            b"a".to_vec(),
                            WriteOp::Put(format!("new-{partition}").into_bytes()),
                        ),
                        (b"b".to_vec(), WriteOp::Delete),
                        (b"c".to_vec(), WriteOp::Put(b"cee".to_vec())),
                    ],
                ));
            }
            kv.apply_batch(&across).unwrap();

            // The older snapshot keeps the pre-batch cut in every group and
            // the new snapshot sees the whole batch.
            for partition in partitions {
                assert_eq!(
                    before.get(partition, b"a").unwrap(),
                    Some(format!("old-{partition}").into_bytes())
                );
                assert_eq!(before.get(partition, b"b").unwrap(), Some(b"bee".to_vec()));
                assert_eq!(before.get(partition, b"c").unwrap(), None);
            }
            let after = kv.snapshot().unwrap();
            for partition in partitions {
                assert_eq!(
                    after.get(partition, b"a").unwrap(),
                    Some(format!("new-{partition}").into_bytes())
                );
                assert_eq!(after.get(partition, b"b").unwrap(), None);
                assert_eq!(after.get(partition, b"c").unwrap(), Some(b"cee".to_vec()));
            }
            for partition in partitions {
                let mut reverse = Vec::new();
                after
                    .visit_reverse(partition, b"", b"\xff", &mut |key, _| {
                        reverse.push(key.to_vec());
                        Ok(trixdb_storage::Visit::Continue)
                    })
                    .unwrap();
                assert_eq!(reverse, vec![b"c".to_vec(), b"a".to_vec()]);
                assert!(after.scan(partition, b"z", b"a").unwrap().next().is_none());
            }
            drop(before);
            drop(after);

            // Dropping a partition purges its prefix in its own group file
            // and survives reopen; it never creates or removes group files.
            kv.mark_partition_dropped(group_size).unwrap();
            assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 1, deep]);
            assert!(kv.ensure_partition(group_size).is_err());
            assert_eq!(recursive_file_count(dir.path()), 3, "{layout:?}");
            kv.close().unwrap();
        }

        let reopened = GroupedRedbKv::open_grouped(dir.path(), layout).unwrap();
        assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 1, deep]);
        let snapshot = reopened.snapshot().unwrap();
        assert_eq!(snapshot.get(group_size, b"a").unwrap(), None);
        assert_eq!(snapshot.get(1, b"a").unwrap(), Some(b"new-1".to_vec()));
        assert_eq!(snapshot.get(deep, b"c").unwrap(), Some(b"cee".to_vec()));
        assert_eq!(recursive_file_count(dir.path()), 3, "{layout:?}");
        drop(snapshot);
        reopened.close().unwrap();

        // A different layout id is rejected rather than guessed.
        let other = if layout == StorageLayout::Grouped4 {
            StorageLayout::Grouped16
        } else {
            StorageLayout::Grouped4
        };
        let error = GroupedRedbKv::open_grouped(dir.path(), other)
            .err()
            .expect("layout mismatch must fail");
        assert!(
            error.to_string().contains("expected"),
            "unexpected error for {layout:?}: {error}"
        );
        let error = SingleFileRedbKv::open(dir.path())
            .err()
            .expect("single-file open on grouped root must fail");
        assert!(
            error.to_string().contains("grouped")
                || error.to_string().contains("expected")
                || error.to_string().contains("layout"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn layout_file_count_scales_with_partition_count_and_group_size() {
    for count in [1u64, 10, 100] {
        let partitions: Vec<u64> = (1..=count).collect();
        let per_partition = tempfile::tempdir().unwrap();
        {
            let kv = RedbKv::open(per_partition.path()).unwrap();
            for partition in &partitions {
                kv.ensure_partition(*partition).unwrap();
            }
            kv.close().unwrap();
        }
        assert_eq!(
            recursive_file_count(per_partition.path()),
            partitions.len() + 1,
            "file-per-partition ({count} partitions)"
        );

        let single = tempfile::tempdir().unwrap();
        {
            let kv = SingleFileRedbKv::open(single.path()).unwrap();
            for partition in &partitions {
                kv.ensure_partition(*partition).unwrap();
            }
            kv.close().unwrap();
        }
        assert_eq!(
            recursive_file_count(single.path()),
            1,
            "single file ({count} partitions)"
        );

        #[cfg(feature = "grouped-layouts")]
        for (layout, size) in [
            (StorageLayout::Grouped4, 4u64),
            (StorageLayout::Grouped16, 16u64),
            (StorageLayout::Grouped64, 64u64),
        ] {
            let grouped = tempfile::tempdir().unwrap();
            {
                let kv = GroupedRedbKv::open_grouped(grouped.path(), layout).unwrap();
                for partition in &partitions {
                    kv.ensure_partition(*partition).unwrap();
                }
                kv.close().unwrap();
            }
            let expected = count / size + 1;
            assert_eq!(
                recursive_file_count(grouped.path()) as u64,
                expected,
                "{layout:?} ({count} partitions)"
            );
        }
    }
}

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

#[test]
#[ignore = "manual storage-layout comparison; run with --ignored --nocapture"]
fn measure_storage_layout_candidates() {
    use std::time::Instant;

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
