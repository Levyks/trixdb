//! Persistent commit/publication invariants across the current layouts:
//! independent snapshots, monotonic sequences, conflict validation, and an
//! acknowledged immediate write surviving abrupt child-process termination.

#![cfg(feature = "redb")]

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

use trixdb_storage::{RedbDurability, Storage, StorageLayout};

fn layouts() -> Vec<StorageLayout> {
    #[allow(unused_mut)]
    let mut layouts = vec![StorageLayout::SingleFile, StorageLayout::FilePerPartition];
    #[cfg(feature = "grouped-layouts")]
    layouts.push(StorageLayout::Grouped4);
    layouts
}

fn layout_name(layout: StorageLayout) -> &'static str {
    match layout {
        StorageLayout::SingleFile => "single",
        StorageLayout::FilePerPartition => "fpp",
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped4 => "grouped4",
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped16 => "grouped16",
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped64 => "grouped64",
    }
}

fn parse_layout(name: &str) -> StorageLayout {
    match name {
        "single" => StorageLayout::SingleFile,
        "fpp" => StorageLayout::FilePerPartition,
        #[cfg(feature = "grouped-layouts")]
        "grouped4" => StorageLayout::Grouped4,
        #[cfg(feature = "grouped-layouts")]
        "grouped16" => StorageLayout::Grouped16,
        #[cfg(feature = "grouped-layouts")]
        "grouped64" => StorageLayout::Grouped64,
        other => panic!("unknown layout {other}"),
    }
}

fn assert_keys_present(storage: &Storage) {
    let snapshot = storage.kv().snapshot().unwrap();
    assert_eq!(snapshot.get(0, b"guard").unwrap(), Some(b"owner".to_vec()));
    assert_eq!(snapshot.get(1, b"row").unwrap(), Some(b"r".to_vec()));
    assert_eq!(snapshot.get(1, b"index").unwrap(), Some(Vec::new()));
    assert_eq!(snapshot.get(4, b"secondary").unwrap(), Some(b"s".to_vec()));
}

fn assert_keys_absent(storage: &Storage) {
    let snapshot = storage.kv().snapshot().unwrap();
    assert_eq!(snapshot.get(0, b"guard").unwrap(), None);
    assert_eq!(snapshot.get(1, b"row").unwrap(), None);
    assert_eq!(snapshot.get(1, b"index").unwrap(), None);
    assert_eq!(snapshot.get(4, b"secondary").unwrap(), None);
}

fn publish_cut(storage: &Storage) -> u64 {
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"guard".to_vec(), b"owner".to_vec());
    txn.put(1, b"row".to_vec(), b"r".to_vec());
    txn.put(1, b"index".to_vec(), Vec::new());
    txn.put(4, b"secondary".to_vec(), b"s".to_vec());
    txn.commit().unwrap()
}

#[test]
fn persistent_layouts_keep_independent_snapshots_monotonic_sequences_and_conflicts() {
    for layout in layouts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        let (storage, actual) =
            Storage::open_persistent(&root, Some(layout), RedbDurability::Immediate).unwrap();
        assert_eq!(actual, layout);
        storage.ensure_partition(1).unwrap();
        storage.ensure_partition(4).unwrap();

        let mut seed = storage.begin().unwrap();
        seed.put(0, b"seed".to_vec(), b"1".to_vec());
        let seq1 = seed.commit().unwrap();
        assert!(seq1 >= 1, "{layout:?}");

        // A long-held snapshot keeps its cut while a cross-partition cut is
        // published and gets a strictly newer sequence.
        let old = storage.begin().unwrap();
        assert_keys_absent(&storage);
        let seq2 = publish_cut(&storage);
        assert!(seq2 > seq1, "{layout:?}: {seq1} then {seq2}");
        assert_eq!(old.get(0, b"guard").unwrap(), None);
        assert_eq!(old.get(1, b"row").unwrap(), None);
        assert_eq!(old.get(4, b"secondary").unwrap(), None);
        assert_keys_present(&storage);
        let fresh = storage.begin().unwrap();
        assert_eq!(fresh.get(1, b"row").unwrap(), Some(b"r".to_vec()));

        // The fresh snapshot stays fixed while a later cut is published; a
        // writer that began at that earlier cut must fail OCC validation.
        let mut stale = storage.begin().unwrap();
        let mut update = storage.begin().unwrap();
        update.put(1, b"row".to_vec(), b"r2".to_vec());
        let seq3 = update.commit().unwrap();
        assert!(seq3 > seq2, "{layout:?}: {seq2} then {seq3}");
        assert_eq!(fresh.get(1, b"row").unwrap(), Some(b"r".to_vec()));
        let latest = storage.begin().unwrap();
        assert_eq!(latest.get(1, b"row").unwrap(), Some(b"r2".to_vec()));
        latest.rollback();

        stale.put(1, b"row".to_vec(), b"stale".to_vec());
        assert!(matches!(
            stale.commit(),
            Err(trixdb_core::DbError::SerializationConflict)
        ));
        assert_eq!(old.get(1, b"row").unwrap(), None);
        fresh.rollback();
        drop(old);

        storage.close().unwrap();
        let (reopened, actual) =
            Storage::open_persistent(&root, Some(layout), RedbDurability::Immediate).unwrap();
        assert_eq!(actual, layout);
        let snapshot = reopened.kv().snapshot().unwrap();
        assert_eq!(snapshot.get(0, b"guard").unwrap(), Some(b"owner".to_vec()));
        assert_eq!(snapshot.get(1, b"row").unwrap(), Some(b"r2".to_vec()));
        assert_eq!(snapshot.get(1, b"index").unwrap(), Some(Vec::new()));
        assert_eq!(snapshot.get(4, b"secondary").unwrap(), Some(b"s".to_vec()));
        drop(snapshot);
        reopened.close().unwrap();
    }
}

#[test]
fn child_ack_entrypoint() {
    let Ok(root) = std::env::var("TRIXDB_PERSIST_ACK_ROOT") else {
        return;
    };
    let layout = parse_layout(&std::env::var("TRIXDB_PERSIST_ACK_LAYOUT").unwrap());
    let (storage, actual) =
        Storage::open_persistent(&root, Some(layout), RedbDurability::Immediate).unwrap();
    assert_eq!(actual, layout);
    storage.ensure_partition(1).unwrap();
    storage.ensure_partition(4).unwrap();
    let seq = publish_cut(&storage);
    println!("ACK {seq}");
    let _ = std::io::stdout().flush();
    // Hold the store open until the parent terminates this process abruptly.
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

#[test]
fn acknowledged_immediate_commit_survives_abrupt_child_termination() {
    let exe = std::env::current_exe().unwrap();
    for layout in layouts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        let mut child = Command::new(&exe)
            .args([
                "--exact",
                "--nocapture",
                "--test-threads=1",
                "child_ack_entrypoint",
            ])
            .env("TRIXDB_PERSIST_ACK_ROOT", &root)
            .env("TRIXDB_PERSIST_ACK_LAYOUT", layout_name(layout))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut killed_after_ack = false;
        loop {
            line.clear();
            let read = reader.read_line(&mut line).unwrap();
            if read == 0 {
                break;
            }
            if line.contains("ACK ") {
                let _ = child.kill();
                let _ = child.wait();
                killed_after_ack = true;
                break;
            }
        }
        if !killed_after_ack {
            let mut rest = String::new();
            let _ = reader.read_to_string(&mut rest);
            let status = child.wait().unwrap();
            panic!("child did not acknowledge commit for {layout:?}: {status:?} {line} {rest}");
        }
        for _ in 0..2 {
            let (storage, actual) =
                Storage::open_persistent(&root, Some(layout), RedbDurability::Immediate).unwrap();
            assert_eq!(actual, layout);
            assert_keys_present(&storage);
            storage.close().unwrap();
        }
    }
}

#[test]
fn write_failure_before_commit_leaves_nothing_visible_or_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    let (storage, _) = Storage::open_persistent(
        &root,
        Some(StorageLayout::SingleFile),
        RedbDurability::Immediate,
    )
    .unwrap();
    storage.ensure_partition(1).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(1, b"row".to_vec(), b"uncommitted".to_vec());
    // Abandon instead of committing.
    drop(txn);
    assert_keys_absent(&storage);
    let mut txn = storage.begin().unwrap();
    txn.put(1, b"row".to_vec(), Vec::new());
    txn.rollback();
    assert_keys_absent(&storage);
    storage.close().unwrap();
    let (storage, _) = Storage::open_persistent(
        &root,
        Some(StorageLayout::SingleFile),
        RedbDurability::Immediate,
    )
    .unwrap();
    assert_keys_absent(&storage);
    storage.close().unwrap();
}
