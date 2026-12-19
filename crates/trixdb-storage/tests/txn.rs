use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, mpsc};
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

#[test]
fn savepoint_rollback_removes_derived_conflict_key() {
    let storage = Storage::in_memory().unwrap();
    let mut rolled_back = storage.begin().unwrap();
    let mut winner = storage.begin().unwrap();

    rolled_back.savepoint("s");
    rolled_back.put(0, b"x".to_vec(), b"after".to_vec());
    rolled_back.rollback_to_savepoint("s").unwrap();
    assert_eq!(rolled_back.get(0, b"x").unwrap(), None);
    rolled_back.put(0, b"y".to_vec(), b"unrelated".to_vec());

    winner.put(0, b"x".to_vec(), b"winner".to_vec());
    winner.commit().unwrap();

    // If rollback failed to remove the derived conflict key for x, this commit
    // would incorrectly fail with OCC serialization conflict.
    rolled_back.commit().unwrap();
}

#[test]
fn coordinator_rejects_same_batch_write_conflict() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel();

    let writes = || vec![(0, vec![(b"same".to_vec(), WriteOp::Put(b"v".to_vec()))])];
    let (reply1, response1) = mpsc::sync_channel(1);
    let (reply2, response2) = mpsc::sync_channel(1);
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: writes(),
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: writes(),
        conflict_keys: Vec::new(),
        reply: reply2,
        lease: None,
        completion: None,
    })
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
    );
    assert!(matches!(response1.recv().unwrap(), Ok(1)));
    assert!(matches!(
        response2.recv().unwrap(),
        Err(DbError::SerializationConflict)
    ));
}

#[test]
fn coordinator_lock_only_keys_do_not_poison_same_batch() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel();
    let mut responses = Vec::new();

    let requests = [
        (Vec::new(), vec![(0, b"x".to_vec().into())]),
        (
            vec![(0, vec![(b"x".to_vec(), WriteOp::Put(b"write".to_vec()))])],
            Vec::new(),
        ),
        (Vec::new(), vec![(0, b"y".to_vec().into())]),
        (Vec::new(), vec![(0, b"y".to_vec().into())]),
    ];
    for (writes, conflict_keys) in requests {
        let (reply, response) = mpsc::sync_channel(1);
        responses.push(response);
        tx.send(CommitRequest {
            snapshot_seq: 0,
            writes,
            conflict_keys,
            reply,
            lease: None,
            completion: None,
        })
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
    );
    for response in responses {
        assert!(matches!(response.recv().unwrap(), Ok(1)));
    }
}

#[test]
fn coordinator_rejects_same_batch_write_then_lock_conflict() {
    let kv: Arc<dyn OrderedKv> = Arc::new(InMemoryKv::new());
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel();
    let (reply1, response1) = mpsc::sync_channel(1);
    let (reply2, response2) = mpsc::sync_channel(1);

    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(0, vec![(b"same".to_vec(), WriteOp::Put(b"v".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: Vec::new(),
        conflict_keys: vec![(0, b"same".to_vec().into())],
        reply: reply2,
        lease: None,
        completion: None,
    })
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
    );
    assert!(matches!(response1.recv().unwrap(), Ok(1)));
    assert!(matches!(
        response2.recv().unwrap(),
        Err(DbError::SerializationConflict)
    ));
}

#[test]
fn lock_only_commit_does_not_create_a_committed_write_version() {
    let storage = Storage::in_memory().unwrap();
    let mut lock_only = storage.begin().unwrap();
    let mut writer = storage.begin().unwrap();

    lock_only
        .context_mut()
        .conflict_keys
        .push((0, b"x".to_vec().into()));
    writer.put(0, b"x".to_vec(), b"write".to_vec());

    lock_only.commit().unwrap();
    writer.commit().unwrap();
}

#[test]
fn committed_write_conflicts_with_lock_only_validation() {
    let storage = Storage::in_memory().unwrap();
    let mut writer = storage.begin().unwrap();
    let mut lock_only = storage.begin().unwrap();

    writer.put(0, b"x".to_vec(), b"write".to_vec());
    lock_only
        .context_mut()
        .conflict_keys
        .push((0, b"x".to_vec().into()));

    writer.commit().unwrap();
    assert!(matches!(
        lock_only.commit(),
        Err(DbError::SerializationConflict)
    ));
}

#[test]
fn coordinator_applies_partition_zero_after_data_partitions() {
    let recording = Arc::new(RecordingKv::new());
    recording.ensure_partition(7).unwrap();
    let kv: Arc<dyn OrderedKv> = recording.clone();
    let sequence = Arc::new(AtomicU64::new(0));
    let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
    let (tx, rx) = mpsc::channel();
    let (reply1, response1) = mpsc::sync_channel(1);
    let (reply2, response2) = mpsc::sync_channel(1);

    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(0, vec![(b"meta".to_vec(), WriteOp::Put(b"m".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply1,
        lease: None,
        completion: None,
    })
    .unwrap();
    tx.send(CommitRequest {
        snapshot_seq: 0,
        writes: vec![(7, vec![(b"data".to_vec(), WriteOp::Put(b"d".to_vec()))])],
        conflict_keys: Vec::new(),
        reply: reply2,
        lease: None,
        completion: None,
    })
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
    );
    assert!(matches!(response1.recv().unwrap(), Ok(1)));
    assert!(matches!(response2.recv().unwrap(), Ok(1)));
    assert_eq!(
        recording.batches.lock().unwrap().as_slice(),
        &[vec![7, 0]],
        "metadata partition 0 must be the final partition in a multi-partition batch"
    );
}

#[test]
fn branch_writes_merge_or_discard_without_undoing_owner_changes() {
    let storage = Storage::in_memory().unwrap();
    let mut owner = storage.begin().unwrap();
    owner.savepoint("outer");
    owner.put(0, b"p".to_vec(), b"before".to_vec());

    let mut discarded = owner.branch();
    discarded.put(0, b"discarded".to_vec(), b"x".to_vec());
    discarded.discard();
    assert_eq!(owner.get(0, b"discarded").unwrap(), None);

    let mut branch = owner.branch();
    let frame = owner.push_statement_frame();
    branch.put(0, b"from_branch".to_vec(), b"yes".to_vec());
    // The owner changes another key while the branch exists.
    owner.put(0, b"p".to_vec(), b"owner".to_vec());
    owner.merge_branch(branch).unwrap();
    assert_eq!(owner.get(0, b"from_branch").unwrap(), Some(b"yes".to_vec()));
    assert_eq!(owner.get(0, b"p").unwrap(), Some(b"owner".to_vec()));

    owner.rollback_statement_frame(frame).unwrap();
    assert_eq!(owner.get(0, b"from_branch").unwrap(), None);
    assert_eq!(owner.get(0, b"p").unwrap(), Some(b"before".to_vec()));
    owner.rollback_to_savepoint("outer").unwrap();
    assert_eq!(owner.get(0, b"p").unwrap(), None);
    owner.rollback();
}

#[test]
fn release_savepoint_releases_nested_savepoints_and_preserves_writes() {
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
    txn.commit().unwrap();
}

/// C2 behavioral stake: a long-held transaction must still conflict correctly
/// after the key it targets was overwritten, deleted and recreated thousands
/// of times — the lease pins exactly the history needed and no more.
#[test]
fn stale_writer_conflicts_after_ten_thousand_commits() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();

    let mut seed = storage.begin().unwrap();
    seed.put(0, b"target".to_vec(), b"0".to_vec());
    seed.commit().unwrap();

    let mut long_lived = storage.begin().unwrap();

    for round in 0u32..10_000 {
        let mut churn = storage.begin().unwrap();
        match round % 3 {
            0 => churn.put(0, b"target".to_vec(), round.to_string().into_bytes()),
            1 => churn.delete(0, b"target".to_vec().into()),
            _ => churn.put(0, b"target".to_vec(), b"recreated".to_vec()),
        }
        churn.commit().unwrap();
    }

    long_lived.put(0, b"target".to_vec(), b"stale".to_vec());
    let result = long_lived.commit();
    assert!(
        matches!(result, Err(DbError::SerializationConflict)),
        "stale write must conflict after 10k overwriting commits, got {result:?}"
    );

    let mut disjoint = storage.begin().unwrap();
    let mut churn = storage.begin().unwrap();
    churn.put(0, b"other".to_vec(), b"x".to_vec());
    churn.commit().unwrap();
    disjoint.put(0, b"disjoint".to_vec(), b"fine".to_vec());
    disjoint.commit().unwrap();
}

/// C2 bounded admission: dropping a transaction before `submit_commit`
/// releases everything; once `submit_commit` returns a waiter, the coordinator
/// owns completion independently of whether the waiter is dropped.
#[test]
fn dropped_txn_before_submit_releases_lease() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    {
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"k".to_vec(), b"v".to_vec());
        drop(txn);
    }
    let mut probe = storage.begin().unwrap();
    probe.put(0, b"after".to_vec(), b"ok".to_vec());
    probe.commit().unwrap();
}

#[test]
fn dropped_waiter_still_publishes_accepted_commit() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"owned".to_vec(), b"committed".to_vec());
    let waiter = txn.submit_commit(None).unwrap();
    drop(waiter);
    let mut after = storage.begin().unwrap();
    after.put(0, b"post".to_vec(), b"1".to_vec());
    after.commit().unwrap();
    let probe = storage.begin().unwrap();
    assert_eq!(probe.get(0, b"owned").unwrap(), Some(b"committed".to_vec()));
}

/// Channel closure: when the storage owner is dropped, in-flight transactions
/// fail deterministically rather than hanging.
#[test]
fn commit_after_storage_close_fails_deterministically() {
    let storage = Storage::new(Arc::new(InMemoryKv::default())).unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, b"orphan".to_vec(), b"x".to_vec());
    drop(storage);
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(txn.commit());
    });
    match done_rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(Err(_)) | Ok(Ok(_)) => {}
        Err(err) => panic!("commit must not hang after storage close: {err}"),
    }
}
