//! Existing-file open safety for the single-file layout: create-new is
//! separated from open-existing, and every corrupt/ambiguous shape is rejected
//! without writing to the pre-existing file.

#![cfg(feature = "redb")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trixdb_storage::{
    OrderedKv, SingleFileRedbKv, StorageLayout, WriteOp, detect_persistent_layout,
    open_persistent_layout,
};

const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");
const MARKER_KEY: [u8; 2] = [0x00, 0x01];
const LAYOUT_KEY: [u8; 2] = [0x00, 0x02];
const MARKER_VALUE: &[u8] = b"TRIXDB-LAYOUT\x03";

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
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

fn write_redb(path: &Path, entries: &[(&[u8], &[u8])]) {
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

fn valid_single_store(root: &Path) {
    let kv = SingleFileRedbKv::create(root).unwrap();
    kv.apply_batch(&[(0, vec![(b"key".to_vec(), WriteOp::Put(b"value".to_vec()))])])
        .unwrap();
    kv.close().unwrap();
}

#[test]
fn create_new_refuses_existing_and_open_existing_refuses_absent_or_empty() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let error = SingleFileRedbKv::open_existing(&missing)
        .err()
        .expect("open-existing must refuse absent root");
    assert!(error.to_string().contains("no existing store"), "{error}");
    assert!(!missing.exists(), "open-existing must not create the root");

    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let error = SingleFileRedbKv::open_existing(&empty)
        .err()
        .expect("open-existing must refuse empty root");
    assert!(error.to_string().contains("no existing store"), "{error}");
    assert!(std::fs::read_dir(&empty).unwrap().next().is_none());

    let store = dir.path().join("store");
    valid_single_store(&store);
    let before = tree(&store);
    let error = SingleFileRedbKv::create(&store)
        .err()
        .expect("create-new must refuse an existing store");
    assert!(error.to_string().contains("already exists"), "{error}");
    assert_eq!(
        tree(&store),
        before,
        "failed create-new must not touch entries"
    );
}

#[test]
fn unmarked_empty_redb_is_rejected_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    // A valid redb file with an empty kv table but no format marker.
    let root = dir.path().join("empty-redb");
    std::fs::create_dir(&root).unwrap();
    write_redb(&root.join("single.redb"), &[]);
    let before = tree(&root);
    let error = SingleFileRedbKv::open(&root)
        .err()
        .expect("unmarked redb must not be initialized");
    assert!(
        error.to_string().contains("no layout format marker"),
        "{error}"
    );
    assert_eq!(tree(&root), before, "rejected open must not write");

    // A valid redb file with no table at all.
    let root = dir.path().join("no-table");
    std::fs::create_dir(&root).unwrap();
    {
        let _db = redb::Database::create(root.join("single.redb")).unwrap();
    }
    let before = tree(&root);
    let error = SingleFileRedbKv::open(&root)
        .err()
        .expect("empty redb without marker must not be initialized");
    assert!(
        error.to_string().contains("no layout format marker"),
        "{error}"
    );
    assert_eq!(tree(&root), before, "rejected open must not write");
}

#[test]
fn empty_truncated_foreign_and_wrong_layout_files_are_rejected_without_writing() {
    let dir = tempfile::tempdir().unwrap();

    // Zero-byte file.
    let empty_file = dir.path().join("empty-file");
    std::fs::create_dir(&empty_file).unwrap();
    std::fs::write(empty_file.join("single.redb"), b"").unwrap();
    let before = tree(&empty_file);
    let error = SingleFileRedbKv::open(&empty_file)
        .err()
        .expect("empty file must fail");
    assert!(error.to_string().contains("empty or truncated"), "{error}");
    assert_eq!(tree(&empty_file), before);

    // Truncated valid store.
    let truncated = dir.path().join("truncated");
    valid_single_store(&truncated);
    {
        let path = truncated.join("single.redb");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    }
    let before = tree(&truncated);
    let error = SingleFileRedbKv::open(&truncated)
        .err()
        .expect("truncated redb must fail");
    assert!(
        error.to_string().contains("truncated") || error.to_string().contains("unexpected length"),
        "{error}"
    );
    assert_eq!(tree(&truncated), before);

    // Foreign bytes.
    let foreign = dir.path().join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("single.redb"), vec![0xAB; 512]).unwrap();
    let before = tree(&foreign);
    let error = SingleFileRedbKv::open(&foreign)
        .err()
        .expect("foreign file must fail");
    assert!(
        error.to_string().contains("foreign or corrupt")
            || error.to_string().contains("not a TrixDB"),
        "{error}"
    );
    assert_eq!(tree(&foreign), before);

    // Wrong layout id recorded inside a valid single-file store.
    let wrong_layout = dir.path().join("wrong-layout");
    valid_single_store(&wrong_layout);
    {
        let db = redb::Database::open(wrong_layout.join("single.redb")).unwrap();
        let write = db.begin_write().unwrap();
        {
            let mut table = write.open_table(KV_TABLE).unwrap();
            table
                .insert(
                    &LAYOUT_KEY[..],
                    &StorageLayout::FilePerPartition.as_bytes()[..],
                )
                .unwrap();
        }
        write.commit().unwrap();
    }
    let before = tree(&wrong_layout);
    let error = SingleFileRedbKv::open(&wrong_layout)
        .err()
        .expect("wrong recorded layout must fail");
    assert!(error.to_string().contains("expected"), "{error}");
    assert_eq!(tree(&wrong_layout), before);
    let error = detect_persistent_layout(&wrong_layout)
        .expect_err("detection must validate the recorded layout id");
    assert!(error.to_string().contains("single-file shape"), "{error}");
    assert_eq!(tree(&wrong_layout), before);

    // Wrong marker bytes.
    let wrong_marker = dir.path().join("wrong-marker");
    std::fs::create_dir(&wrong_marker).unwrap();
    write_redb(
        &wrong_marker.join("single.redb"),
        &[(&MARKER_KEY, b"TRIXDB-LAYOUT\x99"), (&LAYOUT_KEY, &[2])],
    );
    let before = tree(&wrong_marker);
    let error = SingleFileRedbKv::open(&wrong_marker)
        .err()
        .expect("wrong marker value must fail");
    assert!(
        error.to_string().contains("unsupported layout marker"),
        "{error}"
    );
    assert_eq!(tree(&wrong_marker), before);

    // Missing layout id next to a valid marker.
    let missing_layout = dir.path().join("missing-layout");
    std::fs::create_dir(&missing_layout).unwrap();
    write_redb(
        &missing_layout.join("single.redb"),
        &[(&MARKER_KEY, MARKER_VALUE)],
    );
    let before = tree(&missing_layout);
    let error = SingleFileRedbKv::open(&missing_layout)
        .err()
        .expect("missing layout id must fail");
    assert!(error.to_string().contains("no layout id"), "{error}");
    assert_eq!(tree(&missing_layout), before);
}

#[test]
fn mixed_and_foreign_root_entries_are_refused_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    valid_single_store(&source);

    let mixed = dir.path().join("mixed");
    std::fs::create_dir(&mixed).unwrap();
    std::fs::copy(source.join("single.redb"), mixed.join("single.redb")).unwrap();
    std::fs::write(mixed.join("notes.txt"), b"keep").unwrap();
    let before = tree(&mixed);
    let error = SingleFileRedbKv::open(&mixed)
        .err()
        .expect("foreign entry must fail");
    assert!(error.to_string().contains("unexpected entry"), "{error}");
    assert_eq!(tree(&mixed), before, "third-party entry must be preserved");

    let overlapping = dir.path().join("overlap");
    std::fs::create_dir_all(overlapping.join("chunks")).unwrap();
    std::fs::write(overlapping.join("meta.redb"), b"fpp-foreign").unwrap();
    std::fs::copy(source.join("single.redb"), overlapping.join("single.redb")).unwrap();
    let before = tree(&overlapping);
    let error = SingleFileRedbKv::open(&overlapping)
        .err()
        .expect("mixed layouts must fail");
    assert!(
        error.to_string().contains("file-per-partition")
            || error.to_string().contains("refusing to guess"),
        "{error}"
    );
    assert_eq!(tree(&overlapping), before);
    let error = open_persistent_layout(&overlapping, StorageLayout::SingleFile)
        .err()
        .expect("explicit layout must refuse mixed root");
    assert!(
        error.to_string().contains("unexpected entry") || error.to_string().contains("ambiguous"),
        "{error}"
    );
    assert_eq!(tree(&overlapping), before);
}

#[test]
fn explicit_layout_agrees_with_recorded_layout_and_valid_store_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    valid_single_store(&root);
    assert_eq!(
        detect_persistent_layout(&root).unwrap(),
        Some(StorageLayout::SingleFile)
    );
    let error = open_persistent_layout(&root, StorageLayout::FilePerPartition)
        .err()
        .expect("explicit FPP selection on single-file store must fail");
    assert!(
        error.to_string().contains("uses layout") || error.to_string().contains("unexpected entry"),
        "{error}"
    );

    let kv = SingleFileRedbKv::open(&root).unwrap();
    assert_eq!(kv.layout(), StorageLayout::SingleFile);
    assert_eq!(
        kv.snapshot().unwrap().get(0, b"key").unwrap(),
        Some(b"value".to_vec())
    );
    kv.close().unwrap();
}

/// Rows of two tables and an index of each arrive interleaved, in key order
/// within each. The pages behind them stay full and the file stays close to
/// what it stores.
#[test]
fn ordered_loads_leave_full_pages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let kv = SingleFileRedbKv::open(&root).unwrap();
    const BATCHES: u64 = 40;
    const ROWS: u64 = 1_000;
    let mut logical = 0;
    for batch in 0..BATCHES {
        let mut writes = BTreeMap::new();
        for row in batch * ROWS..(batch + 1) * ROWS {
            for (table, kind) in [(1u32, 1u8), (1, 2), (2, 1), (2, 2)] {
                let mut key = table.to_be_bytes().to_vec();
                key.push(kind);
                key.extend_from_slice(&row.to_be_bytes());
                logical += key.len() + 60;
                writes.insert(key, WriteOp::Put(vec![kind; 60]));
            }
        }
        kv.apply_batch(&[(0, writes.into_iter().collect())])
            .unwrap();
    }
    let pages = kv.physical_usage().unwrap().unwrap().leaf_pages as usize;
    assert!(
        pages * 4096 < logical * 5 / 4 + 256 * 1024,
        "{pages} leaf pages hold {logical} bytes of rows"
    );
    drop(kv);
    let file = std::fs::metadata(root.join("single.redb")).unwrap().len() as usize;
    assert!(
        file < logical * 7 / 4,
        "{file} bytes hold {logical} bytes of rows"
    );
}

/// Updates write new pages and free the old ones, which grows the file for a
/// while. Closing it gives that space back.
#[test]
fn updates_do_not_leave_a_larger_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let file = root.join("single.redb");
    const ROWS: u32 = 40_000;
    let write = |kv: &SingleFileRedbKv, rows: std::ops::Range<u32>, value: u8| {
        let puts = rows.map(|row| (row.to_be_bytes().to_vec(), WriteOp::Put(vec![value; 100])));
        kv.apply_batch(&[(0, puts.collect())]).unwrap();
    };
    let kv = SingleFileRedbKv::open(&root).unwrap();
    write(&kv, 0..ROWS, 1);
    drop(kv);
    let loaded = std::fs::metadata(&file).unwrap().len();

    let kv = SingleFileRedbKv::open(&root).unwrap();
    for part in 0..10 {
        write(&kv, part * ROWS / 10..part * ROWS / 10 + ROWS / 20, 2);
    }
    drop(kv);
    let updated = std::fs::metadata(&file).unwrap().len();
    assert!(
        updated < loaded * 5 / 4,
        "{loaded} bytes became {updated} by updates"
    );
}
