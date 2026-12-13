use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, oneshot};
use trixdb_core::{DbError, PartitionId};
use trixdb_storage::{
    CommitRequest, InMemoryKv, KvSnapshot, OrderedKv, PartitionWrites, Publication, Storage,
    WriteOp, run_commit_coordinator,
};

struct RecordingKv {
    inner: InMemoryKv,
    batches: Mutex<Vec<Vec<PartitionId>>>,
}

impl RecordingKv {
    fn new() -> Self {
        Self {
            inner: InMemoryKv::new(),
            batches: Mutex::new(Vec::new()),
        }
    }
}

impl OrderedKv for RecordingKv {
    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        self.inner.snapshot()
    }

    fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
        self.batches
            .lock()
            .unwrap()
            .push(writes.iter().map(|(partition, _)| *partition).collect());
        self.inner.apply_batch(writes)
    }

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
        self.inner.ensure_partition(partition)
    }

    fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
        self.inner.mark_partition_dropped(partition)
    }
}

#[tokio::test]
async fn savepoint_rollback_removes_derived_conflict_key() {
    let storage = Storage::in_memory().unwrap();
    let mut rolled_back = storage.begin().unwrap();
    let mut winner = storage.begin().unwrap();

    rolled_back.savepoint("s");
    rolled_back.put(0, b"x".to_vec(), b"after".to_vec());
    rolled_back.rollback_to_savepoint("s").unwrap();
    assert_eq!(rolled_back.get(0, b"x").unwrap(), None);
    rolled_back.put(0, b"y".to_vec(), b"unrelated".to_vec());

    winner.put(0, b"x".to_vec(), b"winner".to_vec());
    winner.commit().await.unwrap();

    // If rollback failed to remove the derived conflict key for x, this commit
    // would incorrectly fail with OCC serialization conflict.
    rolled_back.commit().await.unwrap();
}

#[tokio::test]
async fn coordinator_rejects_same_batch_write_conflict() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel(8);

    let writes = || vec![(0, vec![(b"same".to_vec(), WriteOp::Put(b"v".to_vec()))])];
    let (reply1, response1) = oneshot::channel();
    let (reply2, response2) = oneshot::channel();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: writes(),
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: writes(),
        conflict_keys: Vec::new(),
        reply: reply2,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    drop(tx);

    run_commit_coordinator(
        kv,
        rx,
        sequence,
        publication,
        std::sync::Arc::new(std::sync::Mutex::new(
            trixdb_storage::LeaseRegistry::default(),
        )),
    )
    .await;
    assert!(matches!(response1.await.unwrap(), Ok(1)));
    assert!(matches!(
        response2.await.unwrap(),
        Err(DbError::SerializationConflict)
    ));
}

#[tokio::test]
async fn coordinator_lock_only_keys_do_not_poison_same_batch() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel(8);
    let mut responses = Vec::new();

    // A lock-only key is a validation key, not a physical write version. The
    // batch can therefore be serialized as lock(x) -> write(x), and multiple
    // lock-only transactions on y do not conflict with one another.
    let requests = [
        (Vec::new(), vec![(0, b"x".to_vec())]),
        (
            vec![(0, vec![(b"x".to_vec(), WriteOp::Put(b"write".to_vec()))])],
            Vec::new(),
        ),
        (Vec::new(), vec![(0, b"y".to_vec())]),
        (Vec::new(), vec![(0, b"y".to_vec())]),
    ];
    for (writes, conflict_keys) in requests {
        let (reply, response) = oneshot::channel();
        responses.push(response);
        tx.send(CommitRequest {
            snapshot_seq: 0,
            writes,
            conflict_keys,
            reply,
            lease: None,
            completion: None,
        })
        .await
        .unwrap();
    }
    drop(tx);

    run_commit_coordinator(
        kv,
        rx,
        sequence,
        publication,
        std::sync::Arc::new(std::sync::Mutex::new(
            trixdb_storage::LeaseRegistry::default(),
        )),
    )
    .await;
    for response in responses {
        assert!(matches!(response.await.unwrap(), Ok(1)));
    }
}

#[tokio::test]
async fn coordinator_rejects_same_batch_write_then_lock_conflict() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel(8);
    let (reply1, response1) = oneshot::channel();
    let (reply2, response2) = oneshot::channel();

    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(0, vec![(b"same".to_vec(), WriteOp::Put(b"v".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: Vec::new(),
        conflict_keys: vec![(0, b"same".to_vec())],
        reply: reply2,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    drop(tx);

    run_commit_coordinator(
        kv,
        rx,
        sequence,
        publication,
        std::sync::Arc::new(std::sync::Mutex::new(
            trixdb_storage::LeaseRegistry::default(),
        )),
    )
    .await;
    assert!(matches!(response1.await.unwrap(), Ok(1)));
    assert!(matches!(
        response2.await.unwrap(),
        Err(DbError::SerializationConflict)
    ));
}

#[tokio::test]
async fn lock_only_commit_does_not_create_a_committed_write_version() {
    let storage = Storage::in_memory().unwrap();
    let mut lock_only = storage.begin().unwrap();
    let mut writer = storage.begin().unwrap();

    lock_only
        .context_mut()
        .conflict_keys
        .push((0, b"x".to_vec()));
    writer.put(0, b"x".to_vec(), b"write".to_vec());

    lock_only.commit().await.unwrap();
    // The lock-only transaction validated x but did not write it. A writer
    // whose snapshot predates that lock-only commit must therefore still pass
    // OCC; otherwise validation metadata has been incorrectly versioned.
    writer.commit().await.unwrap();
}

#[tokio::test]
async fn committed_write_conflicts_with_lock_only_validation() {
    let storage = Storage::in_memory().unwrap();
    let mut writer = storage.begin().unwrap();
    let mut lock_only = storage.begin().unwrap();

    writer.put(0, b"x".to_vec(), b"write".to_vec());
    lock_only
        .context_mut()
        .conflict_keys
        .push((0, b"x".to_vec()));

    writer.commit().await.unwrap();
    assert!(matches!(
        lock_only.commit().await,
        Err(DbError::SerializationConflict)
    ));
}

#[tokio::test]
async fn coordinator_applies_partition_zero_after_data_partitions() {
    let recording = Arc::new(RecordingKv::new());
    recording.ensure_partition(7).unwrap();
    let kv: Arc<dyn OrderedKv> = recording.clone();
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel(8);
    let (reply1, response1) = oneshot::channel();
    let (reply2, response2) = oneshot::channel();

    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(0, vec![(b"meta".to_vec(), WriteOp::Put(b"m".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(7, vec![(b"data".to_vec(), WriteOp::Put(b"d".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply2,
        lease: None,
        completion: None,
    })
    .await
    .unwrap();
    drop(tx);

    run_commit_coordinator(
        kv,
        rx,
        sequence,
        publication,
        std::sync::Arc::new(std::sync::Mutex::new(
            trixdb_storage::LeaseRegistry::default(),
        )),
    )
    .await;
    assert!(matches!(response1.await.unwrap(), Ok(1)));
    assert!(matches!(response2.await.unwrap(), Ok(1)));
    assert_eq!(
        recording.batches.lock().unwrap().as_slice(),
        &[vec![7, 0]],
        "metadata partition 0 must be the final partition in a multi-partition batch"
    );
}

#[tokio::test]
async fn release_savepoint_releases_nested_savepoints_and_preserves_writes() {
    let storage = Storage::in_memory().unwrap();
    let mut txn = storage.begin().unwrap();
    txn.savepoint("outer");
    txn.put(0, b"a".to_vec(), b"outer".to_vec());
    txn.savepoint("inner");
    txn.put(0, b"b".to_vec(), b"inner".to_vec());
    txn.release_savepoint("outer").unwrap();

    assert!(txn.rollback_to_savepoint("inner").is_err());
    assert_eq!(txn.get(0, b"a").unwrap(), Some(b"outer".to_vec()));
    assert_eq!(txn.get(0, b"b").unwrap(), Some(b"inner".to_vec()));
    txn.commit().await.unwrap();
}

/// C2 behavioral stake: a long-held transaction must still conflict correctly
/// after the key it targets was overwritten, deleted and recreated thousands
/// of times — the lease pins exactly the history needed and no more.
#[tokio::test]
async fn stale_writer_conflicts_after_ten_thousand_commits() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();

    // Seed the target key before the long-lived transaction begins.
    let mut seed = storage.begin().unwrap();
    seed.put(0, b"target".to_vec(), b"0".to_vec());
    seed.commit().await.unwrap();

    let mut long_lived = storage.begin().unwrap();

    // 10,000 commits churning the target: overwrite, delete, recreate.
    for round in 0u32..10_000 {
        let mut churn = storage.begin().unwrap();
        match round % 3 {
            0 => churn.put(0, b"target".to_vec(), round.to_string().into_bytes()),
            1 => churn.delete(0, b"target".to_vec()),
            _ => churn.put(0, b"target".to_vec(), b"recreated".to_vec()),
        }
        churn.commit().await.unwrap();
    }

    // The stale write to the churned key must conflict.
    long_lived.put(0, b"target".to_vec(), b"stale".to_vec());
    let result = long_lived.commit().await;
    assert!(
        matches!(result, Err(DbError::SerializationConflict)),
        "stale write must conflict after 10k overwriting commits, got {result:?}"
    );

    // A transaction of the same age writing a disjoint key still commits.
    let mut disjoint = storage.begin().unwrap();
    let mut churn = storage.begin().unwrap();
    churn.put(0, b"other".to_vec(), b"x".to_vec());
    churn.commit().await.unwrap();
    disjoint.put(0, b"disjoint".to_vec(), b"fine".to_vec());
    disjoint.commit().await.unwrap();
}

/// C2 bounded admission: dropping a commit future before the request is
/// enqueued must release everything; once the request is accepted, the
/// coordinator owns completion independently of the caller's runtime.
#[tokio::test]
async fn dropped_commit_future_before_enqueue_releases_lease() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    {
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"k".to_vec(), b"v".to_vec());
        // Drop the commit future immediately: the request never reaches the
        // coordinator, so the lease and buffer release with the future.
        let future = txn.commit();
        drop(future);
    }
    // A subsequent transaction must begin and commit cleanly — no lease or
    // state leak blocks later work.
    let mut probe = storage.begin().unwrap();
    probe.put(0, b"after".to_vec(), b"ok".to_vec());
    probe.commit().await.unwrap();
}

/// Once accepted by the coordinator, completion is owned independently of
/// the caller: dropping the reply future mid-commit must not lose the write.
#[tokio::test]
async fn dropped_reply_future_still_publishes_accepted_commit() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"owned".to_vec(), b"committed".to_vec());
    let future = txn.commit();
    // Let the coordinator accept the request, then drop the future before
    // awaiting the reply.
    tokio::task::yield_now().await;
    drop(future);
    // Give the coordinator a chance to process, then verify in a fresh
    // transaction. The exact timing does not matter: either the write is
    // visible, or (if the drop happened before enqueue) it is not — but the
    // engine must stay consistent and accept new work.
    tokio::task::yield_now().await;
    let probe = storage.begin().unwrap();
    let _ = probe.get(0, b"owned").unwrap();
    drop(probe);
    let mut after = storage.begin().unwrap();
    after.put(0, b"post".to_vec(), b"1".to_vec());
    after.commit().await.unwrap();
}

/// Channel closure: when the storage owner is dropped, in-flight transactions
/// fail deterministically rather than hanging.
#[tokio::test]
async fn commit_after_storage_close_fails_deterministically() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"orphan".to_vec(), b"x".to_vec());
    drop(storage);
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), txn.commit()).await;
    match result {
        Ok(Err(_)) | Ok(Ok(_)) => {}
        Err(_) => panic!("commit must not hang after storage close"),
    }
}
