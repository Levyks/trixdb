//! M2 inline coordinator contract: memory backends commit through the
//! serialized inline path with no dedicated coordinator thread. Tests pin
//! cancellation safety at each pipeline point, OCC correctness identical to
//! group commit, large-batch handoff, and the zero-thread fixture property.

use trixdb_storage::{Storage, live_commit_coordinators};

fn key(index: u64) -> Vec<u8> {
    index.to_be_bytes().to_vec()
}

/// In-memory storage must not spawn a commit coordinator thread at all.
#[test]
fn inline_memory_spawns_no_coordinator_thread() {
    let before = live_commit_coordinators();
    let storage = Storage::in_memory().unwrap();
    assert_eq!(
        live_commit_coordinators(),
        before,
        "memory storage uses the inline coordinator"
    );
    drop(storage);
    assert_eq!(live_commit_coordinators(), before);
}

/// Memory-image children must not cost one commit thread each (M2.4).
#[test]
fn fixture_children_spawn_no_coordinator_threads() {
    let before = live_commit_coordinators();
    let parent = Storage::in_memory().unwrap();
    let image = parent.memory_image().unwrap();
    let mut children = Vec::new();
    for _ in 0..8 {
        children.push(image.open_storage().unwrap());
    }
    assert_eq!(live_commit_coordinators(), before);
    for (index, child) in children.iter().enumerate() {
        let mut txn = child.begin().unwrap();
        txn.put(0, key(index as u64), b"child".to_vec());
        txn.commit().unwrap();
    }
    for (index, child) in children.iter().enumerate() {
        let txn = child.begin().unwrap();
        assert_eq!(
            txn.get(0, &key(index as u64)).unwrap().as_deref(),
            Some(&b"child"[..])
        );
        txn.rollback();
    }
    drop(children);
    drop(parent);
    assert_eq!(live_commit_coordinators(), before);
}

/// OCC conflict detection must be identical through the inline path: two
/// writers on one key, the later commit aborts.
#[test]
fn inline_occ_conflicts_match_group_semantics() {
    let storage = Storage::in_memory().unwrap();
    let mut first = storage.begin().unwrap();
    let mut second = storage.begin().unwrap();
    first.put(0, key(1), b"first".to_vec());
    second.put(0, key(1), b"second".to_vec());
    first.commit().unwrap();
    let outcome = second.commit();
    assert!(
        outcome.is_err(),
        "same-key conflict aborts the later commit"
    );
    let txn = storage.begin().unwrap();
    assert_eq!(txn.get(0, &key(1)).unwrap().as_deref(), Some(&b"first"[..]));
    txn.rollback();
}

/// Disjoint writers serialize cleanly and all commit.
#[test]
fn disjoint_writers_all_commit() {
    let storage = Storage::in_memory().unwrap();
    let mut handles = Vec::new();
    for writer in 0..8u64 {
        let storage = storage.clone();
        handles.push(std::thread::spawn(move || {
            for round in 0..20u64 {
                let mut txn = storage.begin().unwrap();
                txn.put(0, key(writer * 1000 + round), b"x".to_vec());
                txn.commit().unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let txn = storage.begin().unwrap();
    for writer in 0..8u64 {
        for round in 0..20u64 {
            assert!(
                txn.get(0, &key(writer * 1000 + round)).unwrap().is_some(),
                "writer {writer} round {round} present"
            );
        }
    }
    txn.rollback();
}

/// Dropping a transaction before commit publishes nothing and releases its lease.
#[test]
fn drop_before_commit_publishes_nothing() {
    let storage = Storage::in_memory().unwrap();
    let mut victim = storage.begin().unwrap();
    victim.put(0, key(1), b"victim".to_vec());
    drop(victim);
    let txn = storage.begin().unwrap();
    assert!(txn.get(0, &key(1)).unwrap().is_none());
    txn.rollback();
}

/// Dropping the CommitWaiter after submit_commit still publishes once.
#[test]
fn dropped_waiter_after_submit_still_publishes_once() {
    let storage = Storage::in_memory().unwrap();
    for round in 0..20u64 {
        let mut txn = storage.begin().unwrap();
        txn.put(0, key(500 + round), b"durable".to_vec());
        let waiter = txn.submit_commit(None).unwrap();
        drop(waiter);
    }
    let txn = storage.begin().unwrap();
    let scanned = txn.scan(0, &key(500), &key(521)).unwrap();
    assert_eq!(scanned.len(), 20);
    for (_, value) in scanned {
        assert_eq!(value, b"durable".to_vec());
    }
    txn.rollback();
}

/// Large batches publish atomically.
#[test]
fn large_batch_commits_atomically() {
    let storage = Storage::in_memory().unwrap();
    let mut txn = storage.begin().unwrap();
    for index in 0..300u64 {
        txn.put(0, key(index), vec![7u8; 32]);
    }
    txn.commit().unwrap();
    let txn = storage.begin().unwrap();
    for index in 0..300u64 {
        assert_eq!(
            txn.get(0, &key(index)).unwrap().as_deref(),
            Some(&vec![7u8; 32][..]),
            "key {index} present after large-batch commit"
        );
    }
    txn.rollback();
}
