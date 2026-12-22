//! K1 format-marker tests: fresh initialization, interrupted bootstrap,
//! corrupted or missing markers and reopen validation.

#![cfg(feature = "redb")]

use redb::{ReadableDatabase as _, ReadableTable as _};
use trixdb_storage::FORMAT_MARKER_VALUE;
use trixdb_storage::{OrderedKv, RedbKv, StorageLayout, WriteOp};

const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");

fn write_directly(path: &std::path::Path, key: &[u8], value: &[u8]) {
    let db = redb::Database::create(path).unwrap();
    let write = db.begin_write().unwrap();
    {
        let mut table = write.open_table(KV_TABLE).unwrap();
        table.insert(key, value).unwrap();
    }
    write.commit().unwrap();
}

#[test]
fn fresh_store_is_initialized_with_format_marker() {
    let dir = tempfile::tempdir().unwrap();
    let kv = RedbKv::open(dir.path()).unwrap();
    kv.close().unwrap();
    // The marker must be physically present in partition zero.
    let db = redb::Database::create(dir.path().join("meta.redb")).unwrap();
    let read = db.begin_read().unwrap();
    let table = read.open_table(KV_TABLE).unwrap();
    let marker = table.get(&[0x1a][..]).unwrap().map(|v| v.value().to_vec());
    assert_eq!(marker.as_deref(), Some(FORMAT_MARKER_VALUE));
}

#[test]
fn reopening_a_valid_store_preserves_data() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.apply_batch(&[(
            0,
            vec![(vec![0x10, 0, 0, 0, 9], WriteOp::Put(b"cat".to_vec()))],
        )])
        .unwrap();
        kv.close().unwrap();
    }
    // Reopen twice per the K1 gate: validation must be stable and repeatable.
    for round in 0..2 {
        let kv = RedbKv::open(dir.path()).unwrap_or_else(|e| panic!("reopen {round}: {e}"));
        assert_eq!(
            kv.snapshot().unwrap().get(0, &[0x10, 0, 0, 0, 9]).unwrap(),
            Some(b"cat".to_vec())
        );
        kv.close().unwrap();
    }
}

#[test]
fn unmarked_existing_empty_redb_is_rejected_without_writing() {
    // A pre-existing valid empty redb file without a TrixDB marker must never
    // be initialized by an open; this used to be silently bootstrapped.
    let dir = tempfile::tempdir().unwrap();
    {
        let db = redb::Database::create(dir.path().join("meta.redb")).unwrap();
        let write = db.begin_write().unwrap();
        {
            let _table = write.open_table(KV_TABLE).unwrap();
        }
        write.commit().unwrap();
    }
    let before = std::fs::read(dir.path().join("meta.redb")).unwrap();
    let error = RedbKv::open(dir.path())
        .err()
        .expect("unmarked store must fail");
    assert!(
        error.to_string().contains("no format marker"),
        "expected missing-marker error, got: {error}"
    );
    assert_eq!(
        std::fs::read(dir.path().join("meta.redb")).unwrap(),
        before,
        "rejected open must not write the unmarked file"
    );
}

#[test]
fn bad_marker_bytes_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    write_directly(&dir.path().join("meta.redb"), &[0x1a], b"TRIXDB\x99");
    write_directly(&dir.path().join("meta.redb"), &[0x10, 1], b"data");
    let error = match RedbKv::open(dir.path()) {
        Ok(_) => panic!("open must fail"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("unsupported store format marker"),
        "expected unsupported-format error, got: {error}"
    );
}

#[test]
fn wrong_version_marker_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    write_directly(&dir.path().join("meta.redb"), &[0x1a], b"TRIXDB\x02");
    let error = match RedbKv::open(dir.path()) {
        Ok(_) => panic!("open must fail"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("unsupported store format marker")
    );
}

#[test]
fn populated_store_without_marker_is_rejected() {
    // Keys exist but no marker: the bytes are from an unknown or pre-format
    // layout and must never be interpreted silently.
    let dir = tempfile::tempdir().unwrap();
    write_directly(&dir.path().join("meta.redb"), &[0x10, 1], b"legacy");
    let error = match RedbKv::open(dir.path()) {
        Ok(_) => panic!("open must fail"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("no format marker"),
        "expected missing-marker error, got: {error}"
    );
}

#[test]
fn partition_files_without_meta_are_rejected() {
    // A root holding data partition files but no meta.redb is corruption or a
    // partial copy. Bootstrapping a fresh meta over it would orphan real data,
    // so open must refuse before creating anything.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("chunks")).unwrap();
    std::fs::write(dir.path().join("chunks/part_3.redb"), b"not-a-real-redb").unwrap();
    let error = match RedbKv::open(dir.path()) {
        Ok(_) => panic!("open must fail"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("no meta.redb"),
        "expected missing-meta error, got: {error}"
    );
    // And nothing must have been created: no meta.redb appeared.
    assert!(!dir.path().join("meta.redb").exists());
}

#[test]
fn legacy_marker_only_store_still_opens_reads_and_keeps_marker() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("chunks")).unwrap();
    let meta = dir.path().join("meta.redb");
    write_directly(&meta, &[0x1a], b"TRIXDB\x01");
    write_directly(&meta, &[0x10, 1], b"legacy-data");
    let kv = RedbKv::open(dir.path()).unwrap();
    assert_eq!(kv.layout(), StorageLayout::FilePerPartition);
    assert_eq!(
        kv.snapshot().unwrap().get(0, &[0x10, 1]).unwrap(),
        Some(b"legacy-data".to_vec())
    );
    kv.close().unwrap();
    let db = redb::ReadOnlyDatabase::open(&meta).unwrap();
    let table = db.begin_read().unwrap().open_table(KV_TABLE).unwrap();
    assert_eq!(
        table.get(&[0x1a][..]).unwrap().unwrap().value(),
        b"TRIXDB\x01",
        "reading a legacy marker-only store must preserve its marker bytes"
    );
}

#[test]
fn empty_store_without_marker_initializes_normally() {
    // An entirely empty root is the ordinary fresh-create path.
    let dir = tempfile::tempdir().unwrap();
    let kv = RedbKv::open(dir.path()).unwrap();
    kv.close().unwrap();
    assert!(dir.path().join("meta.redb").exists());
}
