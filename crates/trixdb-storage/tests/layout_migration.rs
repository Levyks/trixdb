//! Persistent layout migration/export tests: safe quarantine, bounded atomic
//! copying, reopen verification, refusal cases and interruption safety.

#![cfg(feature = "redb")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(feature = "grouped-layouts")]
use trixdb_storage::GroupedRedbKv;
use trixdb_storage::key_codec::meta_partition_key;
use trixdb_storage::{
    DEFAULT_PERSISTENT_LAYOUT, FORMAT_MARKER_KEY, FORMAT_MARKER_VALUE,
    LAYOUT_MIGRATION_MAX_BATCH_BYTES, LAYOUT_MIGRATION_MAX_BATCH_KEYS, OrderedKv, RedbDurability,
    RedbKv, SingleFileRedbKv, StorageLayout, WriteOp, detect_persistent_layout, migrate_layout,
    migrate_layout_verified, open_persistent_layout, open_persistent_layout_with_durability,
    open_persistent_with_default,
};

const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");

fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap().to_os_string();
    name.push(".layout-migration-partial");
    dest.with_file_name(name)
}

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                out.insert(rel, None);
                walk(root, &path, out);
            } else {
                out.insert(rel, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn recursive_file_count(root: &Path) -> usize {
    fn walk(dir: &Path) -> usize {
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                count += walk(&path);
            } else {
                count += 1;
            }
        }
        count
    }
    walk(root)
}

fn write_marker(path: &Path, bytes: &[u8]) {
    let db = redb::Database::create(path).unwrap();
    let write = db.begin_write().unwrap();
    {
        let mut table = write.open_table(KV_TABLE).unwrap();
        table.insert(&FORMAT_MARKER_KEY[..], bytes).unwrap();
    }
    write.commit().unwrap();
}

fn build_file_per_partition_source(root: &Path) {
    let kv = RedbKv::open(root).unwrap();
    for partition in [1u64, 2, 3, 4] {
        kv.ensure_partition(partition).unwrap();
    }
    kv.apply_batch(&[
        (
            0,
            vec![
                (meta_partition_key(7, 1), WriteOp::Put(vec![1])),
                (meta_partition_key(7, 2), WriteOp::Put(vec![1])),
                (meta_partition_key(7, 4), WriteOp::Put(vec![1])),
                (
                    vec![0x10, 0, 0, 0, 7],
                    WriteOp::Put(b"catalog-table".to_vec()),
                ),
                (
                    vec![0x04, 0, 0, 0, 7, 1],
                    WriteOp::Put(b"guard-owner".to_vec()),
                ),
            ],
        ),
        (
            1,
            vec![
                (vec![0, 0, 0, 1, 1, 1], WriteOp::Put(b"payload-a".to_vec())),
                (vec![0, 0, 0, 1, 2, 0, 0, 0, 1, 1], WriteOp::Put(Vec::new())),
                (vec![0, 0, 0, 1, 1, 2], WriteOp::Put(b"payload-b".to_vec())),
            ],
        ),
        (
            2,
            vec![
                (b"row-2-a".to_vec(), WriteOp::Put(b"two-a".to_vec())),
                (b"row-2-b".to_vec(), WriteOp::Put(b"two-b".to_vec())),
            ],
        ),
        (
            3,
            vec![(b"row-3".to_vec(), WriteOp::Put(b"dropped".to_vec()))],
        ),
    ])
    .unwrap();
    kv.mark_partition_dropped(3).unwrap();
    kv.close().unwrap();
}

#[test]
fn migrates_file_per_partition_to_single_file_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("dest");
    build_file_per_partition_source(&source);
    let before = tree(&source);

    let report = migrate_layout(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap();
    assert_eq!(report.source_layout, StorageLayout::FilePerPartition);
    assert_eq!(report.target_layout, StorageLayout::SingleFile);
    assert_eq!(report.live_partitions, vec![0, 1, 2, 4]);
    assert_eq!(report.dropped_partitions, vec![3]);
    assert_eq!(report.keys_copied, 10);
    assert!(report.value_bytes > 0);
    assert_eq!(report.batches, 3);
    assert!(!partial_path(&dest).exists());
    assert_eq!(recursive_file_count(&dest), 1);
    assert_eq!(tree(&source), before, "source bytes must be untouched");

    let reopened = SingleFileRedbKv::open(&dest).unwrap();
    assert_eq!(reopened.layout(), StorageLayout::SingleFile);
    assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 1, 2, 4]);
    assert_eq!(reopened.dropped_partition_ids().unwrap(), vec![3]);
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(
        snapshot.get(0, &meta_partition_key(7, 1)).unwrap(),
        Some(vec![1])
    );
    assert_eq!(
        snapshot.get(0, &[0x10, 0, 0, 0, 7]).unwrap(),
        Some(b"catalog-table".to_vec())
    );
    assert_eq!(
        snapshot.get(0, &[0x04, 0, 0, 0, 7, 1]).unwrap(),
        Some(b"guard-owner".to_vec())
    );
    assert_eq!(
        snapshot.get(1, &[0, 0, 0, 1, 1, 1]).unwrap(),
        Some(b"payload-a".to_vec())
    );
    assert_eq!(
        snapshot.get(1, &[0, 0, 0, 1, 2, 0, 0, 0, 1, 1]).unwrap(),
        Some(Vec::new())
    );
    assert_eq!(
        snapshot.get(2, b"row-2-b").unwrap(),
        Some(b"two-b".to_vec())
    );
    assert_eq!(snapshot.get(3, b"row-3").unwrap(), None);
    assert!(reopened.ensure_partition(3).is_err());
    drop(snapshot);
    reopened
        .apply_batch(&[(
            2,
            vec![(b"row-2-c".to_vec(), WriteOp::Put(b"after".to_vec()))],
        )])
        .unwrap();
    reopened.close().unwrap();

    let reopened_again = open_persistent_layout(&dest, StorageLayout::SingleFile).unwrap();
    assert_eq!(reopened_again.dropped_partition_ids().unwrap(), vec![3]);
    assert_eq!(
        reopened_again
            .snapshot()
            .unwrap()
            .get(2, b"row-2-c")
            .unwrap(),
        Some(b"after".to_vec())
    );
    reopened_again.close().unwrap();
}

#[test]
fn migration_copies_in_bounded_batches_and_handles_empty_destination() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    {
        let kv = RedbKv::open(&source).unwrap();
        kv.ensure_partition(1).unwrap();
        kv.ensure_partition(2).unwrap();
        let mut small = Vec::new();
        for index in 0..(LAYOUT_MIGRATION_MAX_BATCH_KEYS + 300) {
            small.push((
                format!("small-key-{index:06}").into_bytes(),
                WriteOp::Put(vec![b's'; 8]),
            ));
        }
        kv.apply_batch(&[(1, small)]).unwrap();
        let large_count = (LAYOUT_MIGRATION_MAX_BATCH_BYTES / 1024) as u64 + 50;
        let mut large = Vec::new();
        for index in 0..large_count {
            large.push((
                format!("large-key-{index:06}").into_bytes(),
                WriteOp::Put(vec![b'L'; 1024]),
            ));
        }
        kv.apply_batch(&[(2, large)]).unwrap();
        kv.close().unwrap();
    }
    let before = tree(&source);
    let dest = dir.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    let report = migrate_layout(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap();
    let expected_keys =
        (LAYOUT_MIGRATION_MAX_BATCH_KEYS + 300 + (LAYOUT_MIGRATION_MAX_BATCH_BYTES / 1024) + 50)
            as u64;
    assert_eq!(report.keys_copied, expected_keys);
    assert!(
        report.batches >= 4,
        "bounded batches should split copies: {:?}",
        report.batches
    );
    assert!(!partial_path(&dest).exists());
    assert_eq!(tree(&source), before);
    assert_eq!(recursive_file_count(&dest), 1);

    let reopened = open_persistent_layout(&dest, StorageLayout::SingleFile).unwrap();
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(
        snapshot.get(1, b"small-key-000000").unwrap().unwrap().len(),
        8
    );
    assert_eq!(
        snapshot.get(1, b"small-key-000811").unwrap().unwrap().len(),
        8
    );
    assert_eq!(
        snapshot.get(2, b"large-key-000000").unwrap().unwrap().len(),
        1024
    );
    let mut copied = 0u64;
    snapshot
        .for_each(1, &mut |_, _| {
            copied += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(copied, (LAYOUT_MIGRATION_MAX_BATCH_KEYS + 300) as u64);
    drop(snapshot);
    reopened.close().unwrap();
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn migrates_to_each_grouped_layout_and_back_from_grouped() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);

    for layout in [
        StorageLayout::Grouped4,
        StorageLayout::Grouped16,
        StorageLayout::Grouped64,
    ] {
        let dest = dir.path().join(format!("dest-{}", layout.id()));
        let report =
            migrate_layout(&source, &dest, StorageLayout::FilePerPartition, layout).unwrap();
        assert_eq!(report.target_layout, layout);
        assert_eq!(report.live_partitions, vec![0, 1, 2, 4]);
        assert_eq!(report.dropped_partitions, vec![3]);
        let reopened = GroupedRedbKv::open_grouped(&dest, layout).unwrap();
        assert_eq!(reopened.layout(), layout);
        assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 1, 2, 4]);
        assert_eq!(reopened.dropped_partition_ids().unwrap(), vec![3]);
        let snapshot = reopened.snapshot().unwrap();
        assert_eq!(
            snapshot.get(2, b"row-2-a").unwrap(),
            Some(b"two-a".to_vec())
        );
        assert_eq!(snapshot.get(3, b"row-3").unwrap(), None);
        drop(snapshot);
        reopened.close().unwrap();
    }
    assert_eq!(tree(&source), before);

    let grouped_source = dir.path().join("grouped-source");
    {
        let kv = GroupedRedbKv::open_grouped(&grouped_source, StorageLayout::Grouped4).unwrap();
        for partition in [1u64, 2, 5] {
            kv.ensure_partition(partition).unwrap();
        }
        kv.apply_batch(&[
            (
                0,
                vec![
                    (meta_partition_key(9, 2), WriteOp::Put(vec![1])),
                    (meta_partition_key(9, 5), WriteOp::Put(vec![1])),
                ],
            ),
            (1, vec![(b"gone".to_vec(), WriteOp::Put(b"old".to_vec()))]),
            (
                5,
                vec![(b"live-row".to_vec(), WriteOp::Put(b"kept".to_vec()))],
            ),
        ])
        .unwrap();
        kv.mark_partition_dropped(1).unwrap();
        kv.close().unwrap();
    }
    let grouped_before = tree(&grouped_source);
    let back_dest = dir.path().join("grouped-to-single");
    let report = migrate_layout(
        &grouped_source,
        &back_dest,
        StorageLayout::Grouped4,
        StorageLayout::SingleFile,
    )
    .unwrap();
    assert_eq!(report.source_layout, StorageLayout::Grouped4);
    assert_eq!(report.target_layout, StorageLayout::SingleFile);
    assert_eq!(report.live_partitions, vec![0, 2, 5]);
    assert_eq!(report.dropped_partitions, vec![1]);
    assert_eq!(report.keys_copied, 3);
    assert_eq!(tree(&grouped_source), grouped_before);
    let reopened = SingleFileRedbKv::open(&back_dest).unwrap();
    assert_eq!(reopened.layout(), StorageLayout::SingleFile);
    assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 2, 5]);
    assert_eq!(reopened.dropped_partition_ids().unwrap(), vec![1]);
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(
        snapshot.get(5, b"live-row").unwrap(),
        Some(b"kept".to_vec())
    );
    assert_eq!(snapshot.get(1, b"gone").unwrap(), None);
    assert_eq!(
        snapshot.get(0, &meta_partition_key(9, 2)).unwrap(),
        Some(vec![1])
    );
    drop(snapshot);
    assert!(reopened.ensure_partition(1).is_err());
    reopened.close().unwrap();
}

#[test]
fn migration_refuses_aliases_occupied_targets_ambiguous_sources_and_partials() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let source_before = tree(&source);

    // Same layout is a refused no-op.
    let dest = dir.path().join("same");
    let error = migrate_layout(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::FilePerPartition,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("both FilePerPartition"),
        "{error}"
    );
    assert!(!dest.exists());

    // Nonempty destination is never overwritten.
    let occupied = dir.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep.txt"), b"keep").unwrap();
    let error = migrate_layout(
        &source,
        &occupied,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(std::fs::read(occupied.join("keep.txt")).unwrap(), b"keep");
    assert!(!partial_path(&occupied).exists());

    // Existing store as destination is nonempty and stays intact.
    let occupied_store = dir.path().join("occupied-store");
    {
        let kv = RedbKv::open(&occupied_store).unwrap();
        kv.apply_batch(&[(0, vec![(b"keep".to_vec(), WriteOp::Put(b"data".to_vec()))])])
            .unwrap();
        kv.close().unwrap();
    }
    let occupied_before = tree(&occupied_store);
    let error = migrate_layout(
        &source,
        &occupied_store,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(tree(&occupied_store), occupied_before);

    // Destination that is a regular file is rejected.
    let file_target = dir.path().join("plain-file");
    std::fs::write(&file_target, b"not a directory").unwrap();
    let error = migrate_layout(
        &source,
        &file_target,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error}");

    // Destination inside the source is rejected before creating anything.
    let nested = source.join("nested-target");
    let error = migrate_layout(
        &source,
        &nested,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(error.to_string().contains("aliases or contains"), "{error}");
    assert!(!nested.exists());

    // A leftover partial directory is reported, never reused or cleaned.
    let leftover_dest = dir.path().join("leftover");
    let partial = partial_path(&leftover_dest);
    std::fs::create_dir(&partial).unwrap();
    std::fs::write(partial.join("evidence"), b"interrupted").unwrap();
    let error = migrate_layout(
        &source,
        &leftover_dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("incomplete layout migration exists"),
        "{error}"
    );
    assert!(!leftover_dest.exists());
    assert_eq!(
        std::fs::read(partial.join("evidence")).unwrap(),
        b"interrupted"
    );
    std::fs::remove_dir_all(&partial).unwrap();

    // Declared source layout must match the physical shape.
    let single = dir.path().join("single-source");
    {
        let kv = SingleFileRedbKv::open(&single).unwrap();
        kv.apply_batch(&[(0, vec![(b"k".to_vec(), WriteOp::Put(b"v".to_vec()))])])
            .unwrap();
        kv.close().unwrap();
    }
    let error = migrate_layout(
        &single,
        &dir.path().join("from-wrong-shape"),
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("unexpected entry")
            || error.to_string().contains("missing meta.redb"),
        "{error}"
    );
    assert!(!dir.path().join("from-wrong-shape").exists());

    // Unexpected source entries are refused as ambiguous.
    let extra_source = dir.path().join("extra-source");
    build_file_per_partition_source(&extra_source);
    std::fs::write(extra_source.join("notes.txt"), b"stray").unwrap();
    let error = migrate_layout(
        &extra_source,
        &dir.path().join("from-extra"),
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(error.to_string().contains("unexpected entry"), "{error}");
    assert!(!dir.path().join("from-extra").exists());
    assert_eq!(tree(&source), source_before);
}

#[test]
fn migration_rejects_wrong_unknown_and_malformed_source_layout_markers() {
    let dir = tempfile::tempdir().unwrap();
    let base_source = dir.path().join("base-source");
    build_file_per_partition_source(&base_source);

    let cases: [(&str, Vec<u8>, &str); 3] = [
        (
            "wrong-layout-id",
            {
                let mut bytes = FORMAT_MARKER_VALUE.to_vec();
                *bytes.last_mut().unwrap() = StorageLayout::SingleFile.id();
                bytes
            },
            "records layout id",
        ),
        (
            "unknown-layout-id",
            {
                let mut bytes = FORMAT_MARKER_VALUE.to_vec();
                *bytes.last_mut().unwrap() = 0x7f;
                bytes
            },
            "unsupported storage layout id",
        ),
        (
            "malformed-layout-id",
            {
                let mut bytes = FORMAT_MARKER_VALUE.to_vec();
                bytes.push(0x02);
                bytes
            },
            "malformed storage layout id",
        ),
    ];
    for (name, marker, expected) in cases {
        let source = dir.path().join(name);
        let copy = copy_dir(&base_source, &source);
        assert!(copy.iter().all(Result::is_ok));

        write_marker(&source.join("meta.redb"), &marker);
        let before = tree(&source);
        let dest = dir.path().join(format!("{name}-dest"));
        let error = migrate_layout(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "case {name}: expected {expected:?}, got {error}"
        );
        assert!(!dest.exists(), "case {name} must not publish");
        assert!(
            !partial_path(&dest).exists(),
            "case {name} must clean staging"
        );
        assert_eq!(tree(&source), before, "case {name} must preserve source");
    }
}

fn copy_dir(from: &Path, to: &Path) -> Vec<std::io::Result<()>> {
    std::fs::create_dir_all(to).unwrap();
    let mut results = Vec::new();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            results.extend(copy_dir(&entry.path(), &target));
        } else {
            results.push(std::fs::copy(entry.path(), target).map(|_| ()));
        }
    }
    results
}

#[test]
fn migration_preserves_empty_live_partition_without_catalog_rows() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    {
        let kv = RedbKv::open(&source).unwrap();
        kv.ensure_partition(5).unwrap();
        kv.apply_batch(&[(5, vec![(b"temp".to_vec(), WriteOp::Put(b"value".to_vec()))])])
            .unwrap();
        kv.apply_batch(&[(5, vec![(b"temp".to_vec(), WriteOp::Delete)])])
            .unwrap();
        assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 5]);
        kv.close().unwrap();
    }
    let before = tree(&source);
    let dest = dir.path().join("dest");
    let report = migrate_layout(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap();
    assert_eq!(report.live_partitions, vec![0, 5]);
    assert!(report.dropped_partitions.is_empty());
    assert_eq!(report.keys_copied, 0);
    assert_eq!(
        report.batches, 2,
        "empty live partition uses publish/delete"
    );
    assert_eq!(tree(&source), before);

    let reopened = SingleFileRedbKv::open(&dest).unwrap();
    assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 5]);
    assert_eq!(reopened.snapshot().unwrap().get(5, b"temp").unwrap(), None);
    reopened.close().unwrap();
}

#[test]
fn explicit_layout_selection_validates_persisted_layout_ids() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let kv = open_persistent_layout(&source, StorageLayout::FilePerPartition).unwrap();
    assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 1, 2, 4]);
    kv.close().unwrap();

    let error = open_persistent_layout(&source, StorageLayout::SingleFile)
        .err()
        .expect("single-file selection on file-per-partition root must fail");
    assert!(
        error.to_string().contains("file-per-partition") || error.to_string().contains("layout"),
        "unexpected error: {error}"
    );

    let single = dir.path().join("single");
    let built = open_persistent_layout(&single, StorageLayout::SingleFile).unwrap();
    built.close().unwrap();
    #[cfg(feature = "grouped-layouts")]
    {
        let error = open_persistent_layout(&single, StorageLayout::Grouped4)
            .err()
            .expect("grouped selection on single-file root must fail");
        assert!(
            error.to_string().contains("single-file")
                || error.to_string().contains("layout")
                || error.to_string().contains("expected"),
            "unexpected error: {error}"
        );
    }

    let storage =
        trixdb_storage::Storage::redb_with_layout(&single, StorageLayout::SingleFile).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"selected".to_vec(), b"single".to_vec());
    txn.commit().unwrap();
    storage.close().unwrap();
    let reopened = SingleFileRedbKv::open(&single).unwrap();
    assert_eq!(
        reopened.snapshot().unwrap().get(0, b"selected").unwrap(),
        Some(b"single".to_vec())
    );
    reopened.close().unwrap();
}

#[test]
fn detection_preserves_legacy_stores_and_defaults_only_new_stores() {
    assert_eq!(DEFAULT_PERSISTENT_LAYOUT, StorageLayout::SingleFile);
    let dir = tempfile::tempdir().unwrap();

    let missing = dir.path().join("missing");
    assert_eq!(detect_persistent_layout(&missing).unwrap(), None);
    let (fresh, fresh_layout) = open_persistent_with_default(
        &missing,
        DEFAULT_PERSISTENT_LAYOUT,
        RedbDurability::Immediate,
    )
    .unwrap();
    assert_eq!(fresh_layout, StorageLayout::SingleFile);
    fresh
        .apply_batch(&[(
            0,
            vec![(b"fresh".to_vec(), WriteOp::Put(b"single".to_vec()))],
        )])
        .unwrap();
    fresh.close().unwrap();
    assert_eq!(
        detect_persistent_layout(&missing).unwrap(),
        Some(StorageLayout::SingleFile)
    );
    // Asking for another default never converts an existing store.
    let (reopened, actual) = open_persistent_with_default(
        &missing,
        StorageLayout::FilePerPartition,
        RedbDurability::Immediate,
    )
    .unwrap();
    assert_eq!(actual, StorageLayout::SingleFile);
    assert_eq!(
        reopened.snapshot().unwrap().get(0, b"fresh").unwrap(),
        Some(b"single".to_vec())
    );
    reopened.close().unwrap();

    // A legacy marker-only file-per-partition store still opens with default
    // auto-detection and remains file-per-partition on disk.
    let legacy = dir.path().join("legacy");
    build_file_per_partition_source(&legacy);
    write_marker(
        &legacy.join("meta.redb"),
        &FORMAT_MARKER_VALUE[..FORMAT_MARKER_VALUE.len() - 1],
    );
    assert_eq!(
        detect_persistent_layout(&legacy).unwrap(),
        Some(StorageLayout::FilePerPartition)
    );
    let (opened, actual) = open_persistent_with_default(
        &legacy,
        StorageLayout::SingleFile,
        RedbDurability::Immediate,
    )
    .unwrap();
    assert_eq!(actual, StorageLayout::FilePerPartition);
    assert_eq!(
        opened.snapshot().unwrap().get(2, b"row-2-a").unwrap(),
        Some(b"two-a".to_vec())
    );
    opened.close().unwrap();
    assert!(!legacy.join("single.redb").exists());
    assert_eq!(
        detect_persistent_layout(&legacy).unwrap(),
        Some(StorageLayout::FilePerPartition)
    );
    let after_open = tree(&legacy);
    let error = open_persistent_layout_with_durability(
        &legacy,
        StorageLayout::SingleFile,
        RedbDurability::Immediate,
    )
    .err()
    .expect("explicit mismatch must be refused");
    assert!(error.to_string().contains("uses layout"), "{error}");
    assert!(error.to_string().contains("migrate explicitly"), "{error}");
    assert_eq!(tree(&legacy), after_open);

    // Grouped layout detection validates the persisted marker and layout id
    // only when the diagnostic prototype feature is compiled.
    #[cfg(feature = "grouped-layouts")]
    {
        let grouped = dir.path().join("grouped");
        {
            let kv = GroupedRedbKv::open_grouped(&grouped, StorageLayout::Grouped4).unwrap();
            kv.apply_batch(&[(0, vec![(b"g".to_vec(), WriteOp::Put(b"four".to_vec()))])])
                .unwrap();
            kv.close().unwrap();
        }
        assert_eq!(
            detect_persistent_layout(&grouped).unwrap(),
            Some(StorageLayout::Grouped4)
        );
        let (opened, actual) = open_persistent_with_default(
            &grouped,
            StorageLayout::SingleFile,
            RedbDurability::Immediate,
        )
        .unwrap();
        assert_eq!(actual, StorageLayout::Grouped4);
        assert_eq!(
            opened.snapshot().unwrap().get(0, b"g").unwrap(),
            Some(b"four".to_vec())
        );
        opened.close().unwrap();
    }
    #[cfg(not(feature = "grouped-layouts"))]
    {
        let grouped = dir.path().join("grouped");
        std::fs::create_dir(&grouped).unwrap();
        std::fs::write(grouped.join("group-0000000000000000.redb"), b"prototype").unwrap();
        let error = detect_persistent_layout(&grouped).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("diagnostic grouped layout prototype"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(grouped.join("group-0000000000000000.redb")).unwrap(),
            b"prototype"
        );
    }

    // Mixed, incomplete and unrecognized roots are refused instead of guessed.
    let mixed = dir.path().join("mixed");
    std::fs::create_dir(&mixed).unwrap();
    write_marker(&mixed.join("meta.redb"), FORMAT_MARKER_VALUE);
    std::fs::write(mixed.join("single.redb"), b"conflicting").unwrap();
    let error = detect_persistent_layout(&mixed).unwrap_err();
    assert!(error.to_string().contains("unexpected entry"), "{error}");

    let incomplete = dir.path().join("incomplete");
    std::fs::create_dir(&incomplete).unwrap();
    std::fs::create_dir(incomplete.join("chunks")).unwrap();
    let error = detect_persistent_layout(&incomplete).unwrap_err();
    assert!(error.to_string().contains("missing meta.redb"), "{error}");

    let unknown = dir.path().join("unknown");
    std::fs::create_dir(&unknown).unwrap();
    std::fs::write(unknown.join("notes.txt"), b"not a store").unwrap();
    let error = detect_persistent_layout(&unknown).unwrap_err();
    assert!(
        error.to_string().contains("unrecognized or ambiguous"),
        "{error}"
    );

    let file = dir.path().join("plain-file");
    std::fs::write(&file, b"file").unwrap();
    let error = detect_persistent_layout(&file).unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error}");
}

#[test]
fn migration_refuses_a_symlink_source_root() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let link = dir.path().join("source-link");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&source, &link).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(&source, &link).is_ok();
    #[cfg(not(any(unix, windows)))]
    let linked = false;
    if !linked {
        return;
    }
    let before = tree(&source);
    let dest = dir.path().join("dest");
    let error = migrate_layout(
        &link,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("symbolic link"),
        "symlink source must be refused: {error}"
    );
    assert!(!dest.exists());
    assert_eq!(tree(&source), before);
}

#[test]
fn staged_verification_failure_never_publishes_and_preserves_destination() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);

    // Absent destination stays absent.
    let absent = dir.path().join("absent");
    let error = migrate_layout_verified(
        &source,
        &absent,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |staged| {
            assert!(staged.join("single.redb").is_file());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let dir_mode = std::fs::metadata(staged).unwrap().permissions().mode() & 0o777;
                let file_mode = std::fs::metadata(staged.join("single.redb"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(dir_mode, 0o700, "staging directory must be private");
                assert_eq!(file_mode, 0o600, "staged store file must be private");
            }
            #[cfg(windows)]
            {
                if let Ok(output) = std::process::Command::new("icacls").arg(staged).output()
                    && output.status.success()
                {
                    let text = String::from_utf8_lossy(&output.stdout).to_ascii_uppercase();
                    assert!(
                        !text.contains("S-1-1-0") && !text.contains("EVERYONE"),
                        "staging ACL leaks Everyone: {text}"
                    );
                }
            }
            Err(trixdb_core::DbError::Storage(
                "injected catalog load failure".into(),
            ))
        },
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("verification failed before publication"),
        "{error}"
    );
    assert!(error.to_string().contains("source preserved"), "{error}");
    assert!(!absent.exists(), "unverified store must never appear");
    assert!(
        !partial_path(&absent).exists(),
        "private staging must be cleaned"
    );
    assert_eq!(tree(&source), before);

    // Existing empty destination stays empty and untouched.
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let error = migrate_layout_verified(
        &source,
        &empty,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |_| {
            Err(trixdb_core::DbError::Storage(
                "injected catalog load failure".into(),
            ))
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("verification failed"), "{error}");
    assert!(empty.is_dir());
    assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 0);
    assert!(!partial_path(&empty).exists());
    assert_eq!(tree(&source), before);
}

#[test]
fn replaced_staging_path_is_not_published_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);
    let dest = dir.path().join("dest");
    let moved = dir.path().join("moved-away");
    let keep = dir.path().join("third-party");
    let error = migrate_layout_verified(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |staged| {
            std::fs::rename(staged, &moved).unwrap();
            std::fs::create_dir(staged).unwrap();
            std::fs::write(staged.join("keep.txt"), b"third-party").unwrap();
            std::fs::create_dir(&keep).unwrap();
            std::fs::write(keep.join("note.txt"), b"keep").unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("replaced"),
        "path replacement must be refused: {error}"
    );
    assert!(!dest.exists(), "replaced staging must not be published");
    assert_eq!(
        std::fs::read(partial_path(&dest).join("keep.txt")).unwrap(),
        b"third-party",
        "third-party staging path must not be removed"
    );
    assert_eq!(std::fs::read(keep.join("note.txt")).unwrap(), b"keep");
    assert_eq!(tree(&source), before);
    std::fs::remove_dir_all(&moved).unwrap();
}

#[test]
fn racing_destination_is_refused_without_removing_third_party_entries() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);

    // Destination appears during staging after initial validation.
    let dest = dir.path().join("dest-absent");
    let error = migrate_layout_verified(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |_| {
            std::fs::create_dir(&dest).unwrap();
            std::fs::write(dest.join("third-party.txt"), b"do not remove").unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("became occupied"), "{error}");
    assert_eq!(
        std::fs::read(dest.join("third-party.txt")).unwrap(),
        b"do not remove"
    );
    assert!(!dest.join("single.redb").exists());
    assert!(!partial_path(&dest).exists());
    assert_eq!(tree(&source), before);

    // Existing empty destination replaced by a different directory.
    let raced = dir.path().join("dest-raced");
    std::fs::create_dir(&raced).unwrap();
    let error = migrate_layout_verified(
        &source,
        &raced,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |_| {
            std::fs::remove_dir(&raced).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
            std::fs::create_dir(&raced).unwrap();
            std::fs::write(raced.join("third-party.txt"), b"replaced target").unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("changed") || error.to_string().contains("replaced"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(raced.join("third-party.txt")).unwrap(),
        b"replaced target",
        "replaced destination must not be removed"
    );
    assert!(!raced.join("single.redb").exists());
    assert!(!partial_path(&raced).exists());
    assert_eq!(tree(&source), before);
}

#[cfg(windows)]
#[test]
fn denied_staging_cleanup_surfaces_error_and_leaves_evidence() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);
    let dest = dir.path().join("dest");
    let held: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
    let held_inside = Arc::clone(&held);
    let error = migrate_layout_verified(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        move |staged| {
            let handle = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(staged.join("single.redb"))
                .unwrap();
            *held_inside.lock().unwrap() = Some(handle);
            Err(trixdb_core::DbError::Storage(
                "injected verification failure".into(),
            ))
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("cleanup failed"),
        "denied cleanup must be surfaced: {error}"
    );
    assert!(!dest.exists());
    let partial = partial_path(&dest);
    assert!(
        partial.exists(),
        "staging evidence must remain when cleanup is denied"
    );
    assert_eq!(tree(&source), before);
    *held.lock().unwrap() = None;
    std::fs::remove_dir_all(&partial).unwrap();
}

#[cfg(unix)]
#[test]
fn denied_staging_cleanup_surfaces_error_and_leaves_evidence() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    build_file_per_partition_source(&source);
    let before = tree(&source);
    let dest = dir.path().join("dest");
    let error = migrate_layout_verified(
        &source,
        &dest,
        StorageLayout::FilePerPartition,
        StorageLayout::SingleFile,
        |staged| {
            let mut permissions = std::fs::metadata(staged).unwrap().permissions();
            permissions.set_mode(0o500);
            std::fs::set_permissions(staged, permissions).unwrap();
            Err(trixdb_core::DbError::Storage(
                "injected verification failure".into(),
            ))
        },
    )
    .unwrap_err();
    let partial = partial_path(&dest);
    if partial.exists() {
        let mut permissions = std::fs::metadata(&partial).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&partial, permissions).unwrap();
    }
    if error.to_string().contains("cleanup failed") {
        assert!(!dest.exists());
        assert_eq!(tree(&source), before);
        if partial.exists() {
            std::fs::remove_dir_all(&partial).unwrap();
        }
    } else {
        // Running as root can ignore directory mode bits; the cleanup itself
        // must still have left no destination or staging behind.
        assert!(!dest.exists());
        assert!(!partial.exists());
    }
}

#[cfg(feature = "fault-injection")]
mod faults {
    use super::*;
    use std::process::Command;
    use trixdb_storage::{FaultMode, MigrationFaultPoint, migrate_layout_with_fault};

    #[test]
    fn injected_mid_copy_fault_cleans_staging_and_preserves_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        build_file_per_partition_source(&source);
        let before = tree(&source);
        let dest = dir.path().join("dest");
        let error = migrate_layout_with_fault(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
            MigrationFaultPoint::AfterFirstBatch,
            FaultMode::Error,
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected fault"), "{error}");
        assert!(!dest.exists());
        assert!(!partial_path(&dest).exists());
        assert_eq!(tree(&source), before);

        let report = migrate_layout(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
        )
        .unwrap();
        assert_eq!(report.live_partitions, vec![0, 1, 2, 4]);
        assert_eq!(tree(&source), before);
    }

    #[test]
    fn corrupt_staged_copy_fails_verification_and_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        build_file_per_partition_source(&source);
        let before = tree(&source);
        let dest = dir.path().join("dest");
        let error = migrate_layout_with_fault(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
            MigrationFaultPoint::CorruptStagedCopy,
            FaultMode::Error,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("value differs"),
            "verification must reject the corrupted staged value: {error}"
        );
        assert!(!dest.exists());
        assert!(!partial_path(&dest).exists());
        assert_eq!(tree(&source), before);

        migrate_layout(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
        )
        .unwrap();
        let reopened = SingleFileRedbKv::open(&dest).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().get(2, b"row-2-a").unwrap(),
            Some(b"two-a".to_vec())
        );
        reopened.close().unwrap();
        assert_eq!(tree(&source), before);
    }

    fn spawn_crash_child(dir: &Path, source: &Path, dest: &Path) -> std::process::ExitStatus {
        let exe = std::env::current_exe().unwrap();
        Command::new(exe)
            .args([
                "faults::migration_crash_child_entrypoint",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("TRIXDB_MIGRATION_CRASH_DIR", dir)
            .env("TRIXDB_MIGRATION_CRASH_SOURCE", source)
            .env("TRIXDB_MIGRATION_CRASH_DEST", dest)
            .output()
            .unwrap()
            .status
    }

    #[test]
    fn migration_crash_child_entrypoint() {
        let Ok(dir) = std::env::var("TRIXDB_MIGRATION_CRASH_DIR") else {
            return;
        };
        let source = PathBuf::from(std::env::var("TRIXDB_MIGRATION_CRASH_SOURCE").unwrap());
        let dest = PathBuf::from(std::env::var("TRIXDB_MIGRATION_CRASH_DEST").unwrap());
        let _ = dir;
        let _ = migrate_layout_with_fault(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
            MigrationFaultPoint::AfterFirstBatch,
            FaultMode::ExitProcess,
        );
        panic!("migration crash fault did not exit the process");
    }

    #[test]
    fn crash_mid_migration_leaves_unpublished_partial_and_rerun_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        build_file_per_partition_source(&source);
        let before = tree(&source);
        let dest = dir.path().join("dest");
        let status = spawn_crash_child(dir.path(), &source, &dest);
        assert!(
            !status.success(),
            "crash child must die mid-migration: {status:?}"
        );
        assert!(!dest.exists(), "crashed migration must not publish");
        let partial = partial_path(&dest);
        assert!(partial.exists(), "interrupted staging evidence must remain");
        assert!(recursive_file_count(&partial) >= 1);
        assert_eq!(tree(&source), before);

        let error = migrate_layout(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("incomplete layout migration exists"),
            "{error}"
        );
        assert!(partial.exists());
        std::fs::remove_dir_all(&partial).unwrap();

        let report = migrate_layout(
            &source,
            &dest,
            StorageLayout::FilePerPartition,
            StorageLayout::SingleFile,
        )
        .unwrap();
        assert_eq!(report.live_partitions, vec![0, 1, 2, 4]);
        let reopened = SingleFileRedbKv::open(&dest).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().get(2, b"row-2-b").unwrap(),
            Some(b"two-b".to_vec())
        );
        reopened.close().unwrap();
        assert_eq!(tree(&source), before);
    }
}
