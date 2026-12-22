#![cfg(feature = "redb")]

use trixdb_storage::key_codec::meta_partition_key;
use trixdb_storage::{OrderedKv, RedbDurability, RedbKv, WriteOp};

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
fn redb_persists_and_reopens_partitions() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.ensure_partition(7).unwrap();
        kv.apply_batch(&[
            (0, vec![(b"meta".to_vec(), WriteOp::Put(b"m".to_vec()))]),
            (7, vec![(b"data".to_vec(), WriteOp::Put(b"d".to_vec()))]),
        ])
        .unwrap();
        kv.close().unwrap();
    }
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        let snapshot = kv.snapshot().unwrap();
        assert_eq!(snapshot.get(0, b"meta").unwrap(), Some(b"m".to_vec()));
        assert_eq!(snapshot.get(7, b"data").unwrap(), Some(b"d".to_vec()));
        kv.close().unwrap();
    }
}

#[test]
fn volatile_redb_commits_are_flushed_by_clean_close() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open_with_options(dir.path(), RedbDurability::None.into()).unwrap();
        kv.apply_batch(&[(
            0,
            vec![(b"volatile".to_vec(), WriteOp::Put(b"flushed".to_vec()))],
        )])
        .unwrap();
        kv.close().unwrap();
    }
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_eq!(
            kv.snapshot().unwrap().get(0, b"volatile").unwrap(),
            Some(b"flushed".to_vec())
        );
        kv.close().unwrap();
    }
}

#[test]
fn pending_partition_orphan_is_not_resurrected_and_id_can_be_reused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chunks").join("part_11.redb");
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.ensure_partition(11).unwrap();
        // Simulate lazy partition creation followed by transaction rollback:
        // the file exists as process-local pending state, but no commit
        // publishes the partition as live in partition zero.
        kv.close().unwrap();
    }
    assert!(path.exists());
    write_directly(&path, b"stale", b"orphaned-by-crash");

    {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert!(
            !path.exists(),
            "startup cleanup should remove a pending orphan file"
        );
        assert!(
            kv.apply_batch(&[(11, vec![(b"x".to_vec(), WriteOp::Put(b"bad".to_vec()))])])
                .is_err(),
            "a pending orphan must not be present in the live partition map"
        );

        // Rollback also rolls back the SQL partition-id counter, so the same
        // id may be reused. Reuse must start empty rather than exposing the
        // orphaned bytes that were injected into the old file.
        kv.ensure_partition(11).unwrap();
        assert_eq!(kv.snapshot().unwrap().get(11, b"stale").unwrap(), None);
        kv.apply_batch(&[(11, vec![(b"live".to_vec(), WriteOp::Put(b"yes".to_vec()))])])
            .unwrap();
        kv.close().unwrap();
    }

    let kv = RedbKv::open(dir.path()).unwrap();
    assert_eq!(
        kv.snapshot().unwrap().get(11, b"live").unwrap(),
        Some(b"yes".to_vec())
    );
    assert_eq!(kv.snapshot().unwrap().get(11, b"stale").unwrap(), None);
    kv.close().unwrap();
}

#[test]
fn stale_file_for_dropped_partition_is_not_resurrected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chunks").join("part_12.redb");
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.ensure_partition(12).unwrap();
        kv.apply_batch(&[(12, vec![(b"k".to_vec(), WriteOp::Put(b"v".to_vec()))])])
            .unwrap();
        kv.mark_partition_dropped(12).unwrap();
        kv.close().unwrap();
    }

    // Simulate a drop unlink that could not complete (for example because a
    // reader had the file open on Windows) before the process closed. The
    // durable dropped tombstone must win over the mere presence of this file.
    write_directly(&path, b"stale", b"dropped");
    assert!(path.exists());
    let kv = RedbKv::open(dir.path()).unwrap();
    assert!(
        !path.exists(),
        "startup cleanup should remove a stale dropped file"
    );
    assert!(
        kv.apply_batch(&[(12, vec![(b"x".to_vec(), WriteOp::Put(b"bad".to_vec()))])])
            .is_err()
    );
    assert!(kv.ensure_partition(12).is_err());
    kv.close().unwrap();
}

#[test]
fn catalog_delete_tombstones_partition_before_physical_drop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chunks").join("part_14.redb");
    let meta_key = meta_partition_key(42, 14);
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.ensure_partition(14).unwrap();
        kv.apply_batch(&[
            (0, vec![(meta_key.clone(), WriteOp::Put(vec![1]))]),
            (14, vec![(b"k".to_vec(), WriteOp::Put(b"v".to_vec()))]),
        ])
        .unwrap();
        // Commit only the catalog removal, as retention does before it gets a
        // chance to call mark_partition_dropped. The same metadata transaction
        // must tombstone storage lifecycle so a crash here cannot resurrect the
        // still-present data file on reopen.
        kv.apply_batch(&[(0, vec![(meta_key, WriteOp::Delete)])])
            .unwrap();
        kv.close().unwrap();
    }
    assert!(path.exists());

    let kv = RedbKv::open(dir.path()).unwrap();
    assert!(!path.exists());
    assert!(
        kv.apply_batch(&[(14, vec![(b"x".to_vec(), WriteOp::Put(b"bad".to_vec()))])])
            .is_err()
    );
    kv.close().unwrap();
}

#[test]
fn unknown_partition_file_is_never_adopted_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chunks").join("part_99.redb");
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.close().unwrap();
    }
    write_directly(&path, b"stale", b"unknown");

    let kv = RedbKv::open(dir.path()).unwrap();
    assert!(!path.exists());
    assert!(
        kv.apply_batch(&[(99, vec![(b"x".to_vec(), WriteOp::Put(b"bad".to_vec()))])])
            .is_err()
    );
    kv.close().unwrap();
}

#[test]
fn catalog_registration_publishes_empty_partition_as_live() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.ensure_partition(13).unwrap();
        // A partition can become visible through catalog metadata even when
        // the creating commit writes no row bytes to the data partition.
        kv.apply_batch(&[(0, vec![(meta_partition_key(42, 13), WriteOp::Put(vec![1]))])])
            .unwrap();
        kv.close().unwrap();
    }

    let kv = RedbKv::open(dir.path()).unwrap();
    kv.apply_batch(&[(13, vec![(b"k".to_vec(), WriteOp::Put(b"v".to_vec()))])])
        .unwrap();
    assert_eq!(
        kv.snapshot().unwrap().get(13, b"k").unwrap(),
        Some(b"v".to_vec())
    );
    kv.close().unwrap();
}

#[test]
fn redb_dropped_partition_unlinks_after_last_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let kv = RedbKv::open(dir.path()).unwrap();
    kv.ensure_partition(9).unwrap();
    kv.apply_batch(&[(9, vec![(b"k".to_vec(), WriteOp::Put(b"v".to_vec()))])])
        .unwrap();
    let path = dir.path().join("chunks").join("part_9.redb");
    assert!(path.exists());

    let snapshot = kv.snapshot().unwrap();
    kv.mark_partition_dropped(9).unwrap();
    assert_eq!(snapshot.get(9, b"k").unwrap(), Some(b"v".to_vec()));
    assert!(
        path.exists(),
        "file must remain while an old snapshot keeps the partition handle alive"
    );

    drop(snapshot);
    for _ in 0..100 {
        if !path.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        !path.exists(),
        "dropped redb partition file was not unlinked after the last snapshot closed"
    );
    kv.close().unwrap();
}

#[test]
fn scan_with_reversed_range_is_empty() {
    let kv = RedbKv::open(tempfile::tempdir().unwrap().path()).unwrap();
    let snapshot = kv.snapshot().unwrap();
    assert!(
        snapshot
            .scan(0, b"z", b"a")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .is_empty()
    );
}
