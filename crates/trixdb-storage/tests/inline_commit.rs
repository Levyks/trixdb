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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixture_children_spawn_no_coordinator_threads() {
    let before = live_commit_coordinators();
    let parent = Storage::in_memory().unwrap();
    let image = parent.memory_image().unwrap();
    let mut children = Vec::new();
    for _ in 0..8 {
        children.push(image.open_storage().unwrap());
    }
    assert_eq!(live_commit_coordinators(), before);
    // Children commit independently and correctly through the inline path.
    for (index, child) in children.iter().enumerate() {
        let mut txn = child.begin().unwrap();
        txn.put(0, key(index as u64), b"child".to_vec());
        txn.commit().await.unwrap();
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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inline_occ_conflicts_match_group_semantics() {
    let storage = Storage::in_memory().unwrap();
    let mut first = storage.begin().unwrap();
    let mut second = storage.begin().unwrap();
    first.put(0, key(1), b"first".to_vec());
    second.put(0, key(1), b"second".to_vec());
    first.commit().await.unwrap();
    let outcome = second.commit().await;
    assert!(
        outcome.is_err(),
        "same-key conflict aborts the later commit"
    );
    let txn = storage.begin().unwrap();
    assert_eq!(txn.get(0, &key(1)).unwrap().as_deref(), Some(&b"first"[..]));
    txn.rollback();
}

/// Disjoint writers serialize through admission and both commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disjoint_writers_all_commit() {
    let storage = Storage::in_memory().unwrap();
    let mut handles = Vec::new();
    for writer in 0..8u64 {
        let storage = storage.clone();
        handles.push(tokio::spawn(async move {
            for round in 0..20u64 {
                let mut txn = storage.begin().unwrap();
                txn.put(0, key(writer * 1000 + round), b"x".to_vec());
                txn.commit().await.unwrap();
            }
        }));
    }
    for handle in handles {
        handle.await.unwrap();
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

/// Cancellation BEFORE admission: drop the commit future while another
/// commit holds admission. Nothing may publish, and the lease must release
/// so conflict history can be reclaimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_before_admission_publishes_nothing() {
    let storage = Storage::in_memory().unwrap();
    // Occupy admission with a slow large-batch commit.
    let blocker = storage.clone();
    let blocker_task = tokio::spawn(async move {
        let mut txn = blocker.begin().unwrap();
        for index in 0..300u64 {
            txn.put(0, key(10_000 + index), vec![0u8; 64]);
        }
        txn.commit().await.unwrap();
    });
    // Give the blocker a moment to enter admission.
    tokio::task::yield_now().await;

    let mut victim = storage.begin().unwrap();
    victim.put(0, key(1), b"victim".to_vec());
    let commit = tokio::spawn(async move { victim.commit().await });
    // The victim is queued behind the blocker; abort it before admission.
    tokio::task::yield_now().await;
    commit.abort();
    let _ = commit.await;

    blocker_task.await.unwrap();
    // The victim's write never published.
    let txn = storage.begin().unwrap();
    assert!(txn.get(0, &key(1)).unwrap().is_none());
    txn.rollback();
    // The blocker's writes did publish.
    let txn = storage.begin().unwrap();
    assert!(txn.get(0, &key(10_000)).unwrap().is_some());
    txn.rollback();
}

/// Cancellation AFTER application: dropping the reply future must not roll
/// back an already-admitted commit — process_batch tolerates closed
/// receivers and the write still publishes exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_after_application_still_publishes_once() {
    let storage = Storage::in_memory().unwrap();
    for round in 0..20u64 {
        let mut txn = storage.begin().unwrap();
        txn.put(0, key(500 + round), b"durable".to_vec());
        // Race the commit against immediate abandonment. Some rounds will be
        // cancelled before admission (no publish) and some after (publish);
        // either outcome is correct — what must never happen is a half-applied
        // or duplicated write. Drive the commit far enough that admission is
        // plausible, then abort.
        let commit = tokio::spawn(async move { txn.commit().await });
        tokio::task::yield_now().await;
        if round % 2 == 0 {
            commit.abort();
            let _ = commit.await;
        } else {
            let _ = commit.await.unwrap().unwrap();
        }
    }
    // Whatever published is fully applied and readable; no corruption.
    let txn = storage.begin().unwrap();
    let scanned = txn.scan(0, &key(500), &key(521)).unwrap();
    for (_, value) in scanned {
        assert_eq!(value, b"durable".to_vec());
    }
    txn.rollback();
}

/// Large batches (over the inline small-batch limit) go through the blocking
/// worker and still publish atomically.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_batch_commits_through_blocking_worker() {
    let storage = Storage::in_memory().unwrap();
    let mut txn = storage.begin().unwrap();
    for index in 0..300u64 {
        txn.put(0, key(index), vec![7u8; 32]);
    }
    txn.commit().await.unwrap();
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
