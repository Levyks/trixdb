//! Release P0 regression tests: findings A (failed DDL commit path),
//! B (torn snapshot/template capture) and C (cancelled execute_many).
//!
//! These tests assert correct behavior. They are red on the unfixed engine
//! and must never be weakened: the review reproduced persistent index
//! corruption, torn template captures and partial batch commits with these
//! exact schedules.

use crate::support;

use std::sync::mpsc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
use std::time::Duration;

use support::{Backend, Fixture, error_category, rows};
use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, SessionConfig};
use trixdb_storage::{InMemoryKv, KvSnapshot, MemoryImage, OrderedKv, PartitionWrites, Storage};

/// Finding A, exact review schedule on both backends. A failed DDL must not
/// grant the next writer the DDL commit path: the stale writer commit must
/// be rejected, and after a correct retry the unique index, the base rows
/// and reopen state must agree exactly.
async fn finding_a(backend: Backend) {
    let mut fixture = Fixture::new(backend).await;
    let a = &mut fixture.alice;
    let b = &mut fixture.bob;
    a.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .await
        .unwrap();
    a.execute("INSERT INTO t VALUES(1,10)", &[]).await.unwrap();
    a.execute("COMMIT", &[]).await.unwrap();
    let error = a
        .execute("CREATE TABLE t(id INTEGER)", &[])
        .await
        .unwrap_err();
    assert_eq!(error_category(&error), "table_already_exists");
    a.execute("INSERT INTO t VALUES(2,20)", &[]).await.unwrap();
    b.execute("CREATE UNIQUE INDEX uk ON t(k)", &[])
        .await
        .unwrap();

    // A's transaction started before the destructive index build: the writer
    // is stale and the commit must be rejected. If it is not rejected, row 2
    // commits without index entries â€” the reproduced corruption.
    let outcome = a.execute("COMMIT", &[]).await;
    assert!(
        outcome
            .as_ref()
            .err()
            .is_some_and(|e| error_category(e) == "serialization_conflict"),
        "stale writer commit must be rejected with SerializationConflict, got {outcome:?}"
    );

    // Row 2 never committed: both access paths must agree it is absent.
    let indexed = rows(b.execute("SELECT id FROM t WHERE k=20", &[]).await.unwrap()).await;
    let forced_base = rows(
        b.execute("SELECT id FROM t WHERE k+0=20", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        indexed,
        Vec::<Vec<Value>>::new(),
        "indexed read after reject"
    );
    assert_eq!(
        forced_base,
        Vec::<Vec<Value>>::new(),
        "base read after reject"
    );

    // Retry the insert from scratch in a fresh transaction: this one is
    // shaped by the live schema and commits with correct index entries.
    a.execute("INSERT INTO t VALUES(2,20)", &[]).await.unwrap();
    a.execute("COMMIT", &[]).await.unwrap();
    // B's reads above ran inside one snapshot-isolated transaction (Oracle
    // autocommit is off): end it so the retry commit becomes visible.
    b.execute("COMMIT", &[]).await.unwrap();
    let indexed = rows(b.execute("SELECT id FROM t WHERE k=20", &[]).await.unwrap()).await;
    let forced_base = rows(
        b.execute("SELECT id FROM t WHERE k+0=20", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(indexed, vec![vec![Value::Int64(2)]]);
    assert_eq!(indexed, forced_base, "access paths disagree after retry");

    // The committed row 2 makes k=20 duplicates impossible everywhere.
    let duplicate = b.execute("INSERT INTO t VALUES(3,20)", &[]).await;
    assert!(
        duplicate
            .as_ref()
            .err()
            .is_some_and(|e| error_category(e) == "unique_violation"),
        "duplicate k=20 must be rejected, got {duplicate:?}"
    );
    b.execute("ROLLBACK", &[]).await.unwrap();

    if backend == Backend::File {
        fixture.reopen().await;
        let indexed = rows(
            fixture
                .bob
                .execute("SELECT id FROM t WHERE k=20", &[])
                .await
                .unwrap(),
        )
        .await;
        let forced_base = rows(
            fixture
                .bob
                .execute("SELECT id FROM t WHERE k+0=20", &[])
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(indexed, vec![vec![Value::Int64(2)]], "indexed after reopen");
        assert_eq!(indexed, forced_base, "access paths disagree after reopen");
    }
}

#[tokio::test]
async fn finding_a_memory() {
    finding_a(Backend::Memory).await;
}

#[tokio::test]
async fn finding_a_file() {
    finding_a(Backend::File).await;
}

/// KV wrapper that pauses once inside `snapshot` (mode 1) or once after
/// physically applying a catalog write batch (mode 2). Synchronization uses
/// bounded channels: the pause lifts after at most 10 seconds even if the
/// test harness misbehaves, so a corrected lock ordering can never deadlock
/// the suite.
struct PauseKv {
    inner: InMemoryKv,
    mode: AtomicU8,
    reached: mpsc::Sender<u8>,
    release: Mutex<Option<mpsc::Receiver<u8>>>,
}

impl PauseKv {
    fn new() -> (Arc<Self>, mpsc::Receiver<u8>, mpsc::Sender<u8>) {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Arc::new(Self {
                inner: InMemoryKv::new(),
                mode: AtomicU8::new(0),
                reached: reached_tx,
                release: Mutex::new(Some(release_rx)),
            }),
            reached_rx,
            release_tx,
        )
    }

    fn pause(&self, point: u8) {
        if self
            .mode
            .compare_exchange(point, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let _ = self.reached.send(point);
            let receiver = self.release.lock().unwrap().take();
            if let Some(receiver) = receiver {
                // Bounded: even a hung harness releases within 2 seconds.
                // After the repair the pause can hold the publication write
                // gate against a correctly excluded template capture â€” the
                // bound is what lets that capture proceed without deadlock.
                let _ = receiver.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

impl OrderedKv for PauseKv {
    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        self.pause(1);
        self.inner.snapshot()
    }
    fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
        // Mode 3 pauses BEFORE applying any batch: a commit accepted by the
        // coordinator is held unresolved for exactly the bounded window, so
        // cancellation tests can drop a future while its commit outcome is
        // deterministically in flight.
        self.pause(3);
        self.inner.apply_batch(writes)?;
        if writes.iter().any(|(_, ops)| {
            ops.iter()
                .any(|(key, _)| key.first() == Some(&trixdb_storage::key_codec::META_TABLE_CATALOG))
        }) {
            self.pause(2);
        }
        Ok(())
    }
    fn ensure_partition(&self, partition: u64) -> Result<(), DbError> {
        self.inner.ensure_partition(partition)
    }
    fn mark_partition_dropped(&self, partition: u64) -> Result<(), DbError> {
        self.inner.mark_partition_dropped(partition)
    }
    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        self.inner.memory_image()
    }
}

/// Finding B schedule 1: a transaction whose catalog pin, physical snapshot
/// and schema generation are captured at different times must never commit
/// row writes shaped by stale definitions. Either the whole capture precedes
/// the DDL publication (stale-write rejection) or follows it (the insert
/// writes correct index entries). The committed database must be consistent
/// across access paths in every interleaving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_b_split_snapshot() {
    let (kv, reached_rx, release_tx) = PauseKv::new();
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let mut a = engine.session(SessionConfig::oracle());
    let mut b = engine.session(SessionConfig::oracle());
    b.execute("CREATE TABLE items(id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .await
        .unwrap();

    kv.mode.store(1, Ordering::SeqCst);
    let handle = tokio::runtime::Handle::current();
    let a_thread = std::thread::spawn(move || {
        handle.block_on(async move {
            // savepoint forces the transaction open: pin, snapshot and
            // generation capture happen here.
            a.savepoint("start").await.unwrap();
            a.execute("INSERT INTO items VALUES(1,11)", &[])
                .await
                .unwrap();
            let outcome = a.execute("COMMIT", &[]).await;
            outcome.err().map(|e| error_category(&e).to_string())
        })
    });

    reached_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("A reaches the snapshot pause");
    let handle = tokio::runtime::Handle::current();
    let (b_done_tx, b_done_rx) = mpsc::channel();
    let b_thread = std::thread::spawn(move || {
        let b = handle.block_on(async move {
            b.execute("CREATE UNIQUE INDEX item_k ON items(k)", &[])
                .await
                .unwrap();
            b
        });
        let _ = b_done_tx.send(());
        b
    });
    // The tear requires B's publication to land inside A's pause. Before the
    // repair nothing blocks B, so it always completes within the bound. A
    // correct lock ordering may mutually exclude the pause and the DDL
    // publication: then B simply does not finish in time and the release
    // below still happens â€” the test never waits for B before releasing A.
    let _ = b_done_rx.recv_timeout(Duration::from_secs(5));
    // A moot release is fine: the pause may already have timed out.
    let _ = release_tx.send(1);
    let a_conflict = a_thread.join().expect("A thread finishes");
    let mut b = b_thread.join().expect("B thread finishes");

    // Exactly one of two consistent outcomes is acceptable.
    let indexed = rows(
        b.execute("SELECT id FROM items WHERE k=11", &[])
            .await
            .unwrap(),
    )
    .await;
    let forced_base = rows(
        b.execute("SELECT id FROM items WHERE k+0=11", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        indexed, forced_base,
        "access paths disagree: indexed {indexed:?} vs base {forced_base:?} \
         (commit outcome: {a_conflict:?})"
    );
    match a_conflict.as_deref() {
        Some("serialization_conflict") => assert_eq!(
            indexed,
            Vec::<Vec<Value>>::new(),
            "rejected commit must leave no row"
        ),
        None => assert_eq!(
            indexed,
            vec![vec![Value::Int64(1)]],
            "a successful commit must be visible through the index"
        ),
        other => panic!("unexpected commit outcome {other:?}"),
    }
}

/// Finding B schedule 2: a template capture must be one consistent cut. The
/// child built from the captured (image, pin) pair and a fresh decode of the
/// same image are two views of identical committed state; they must agree on
/// the entire schema, not just individual rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_b_template_cut() {
    let (kv, reached_rx, release_tx) = PauseKv::new();
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let mut b = engine.session(SessionConfig::oracle());

    kv.mode.store(2, Ordering::SeqCst);
    let handle = tokio::runtime::Handle::current();
    let b_thread = std::thread::spawn(move || {
        handle.block_on(async move {
            b.execute("CREATE TABLE late(id INTEGER PRIMARY KEY)", &[])
                .await
                .unwrap();
        })
    });
    reached_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("B reaches the post-apply pause");
    let (image, pin) = engine.memory_template_cut().unwrap();
    let _ = release_tx.send(2);
    b_thread.join().expect("B thread finishes");

    let mut child =
        Engine::from_template_child(image.open_storage().unwrap(), Default::default(), pin)
            .unwrap()
            .session(SessionConfig::oracle());
    let mut reloaded = Engine::new(image.open_storage().unwrap())
        .unwrap()
        .session(SessionConfig::oracle());
    let child_outcome = child.execute("SELECT COUNT(*) FROM late", &[]).await;
    let reloaded_outcome = reloaded.execute("SELECT COUNT(*) FROM late", &[]).await;
    match (&child_outcome, &reloaded_outcome) {
        (Ok(_), Ok(_)) => {}
        (Err(c), Err(r)) => assert_eq!(
            error_category(c),
            error_category(r),
            "child and reload disagree on error: {c:?} vs {r:?}"
        ),
        _ => panic!("torn template cut: child {child_outcome:?} vs reload {reloaded_outcome:?}"),
    }
}

/// Finding C, scenario 1: dropping an execute_many future mid-batch must
/// never leak a partial batch or mutate session configuration. The schedule
/// uses an interval-partitioned table where the second batch row requires an
/// asynchronous metadata commit; the commit coordinator is paused inside
/// physical application, so the first poll pends inside the batch
/// deterministically â€” the batch frame holds row 2, row 3 not yet written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_c_cancelled_batch_mid_batch() {
    use std::task::{Context, Waker};
    let (kv, _reached_rx, release_tx) = PauseKv::new();
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let mut seed = engine.session(SessionConfig::oracle());
    seed.execute(
        "CREATE TABLE ev(id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1,'MONTH'))",
        &[],
    )
    .await
    .unwrap();
    seed.execute(
        "INSERT INTO ev VALUES(1,TIMESTAMP '1970-01-02 00:00:00')",
        &[],
    )
    .await
    .unwrap();
    seed.execute("COMMIT", &[]).await.unwrap();

    let mut m = engine.session(SessionConfig::mysql());
    let autocommit_before = m.config().autocommit;
    let prepared = m.prepare("INSERT INTO ev VALUES(?,?)").await.unwrap();
    let batch = vec![
        vec![Value::Int64(2), Value::Timestamp(86_400_000_000)],
        vec![Value::Int64(3), Value::Timestamp(40 * 86_400_000_000)],
    ];
    // Arm the pause after seeding: the partition-creation commit for the
    // second batch row is held inside physical application, so the batch
    // cannot slip past row 3 within one poll no matter how fast the
    // coordinator thread runs.
    kv.mode.store(3, Ordering::SeqCst);
    {
        let mut future = Box::pin(m.execute_many(&prepared, &batch));
        let poll = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        assert!(
            poll.is_pending(),
            "test requires the batch to pend mid-batch"
        );
    }
    assert_eq!(
        m.config().autocommit,
        autocommit_before,
        "dropping the batch future must not mutate session autocommit"
    );
    // Let the held metadata commit finish; it is additive and independent of
    // the batch outcome either way.
    let _ = release_tx.send(3);
    // Committing afterwards finalizes only preexisting user state: repair
    // undoes the batch frame first, so the cancelled batch contributes
    // nothing â€” not even the row whose insert had fully completed.
    m.execute("COMMIT", &[]).await.unwrap();
    seed.execute("COMMIT", &[]).await.unwrap();
    let visible = rows(
        seed.execute("SELECT id FROM ev ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        visible,
        vec![vec![Value::Int64(1)]],
        "cancelled batch rows must never become visible"
    );
}

/// Finding C, scenario 2: dropping the future while its final commit is
/// accepted but unresolved must not lose the outcome. The waiter is
/// installed in the session before the post-acceptance await, so the next
/// operation settles the commit instead of guessing: a committed batch is
/// visible whole, the session is not invalidated, and later work proceeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_c_commit_drop_settles_not_invalidates() {
    use std::task::{Context, Waker};
    let (kv, _reached_rx, release_tx) = PauseKv::new();
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let mut m = engine.session(SessionConfig::mysql());
    m.execute("CREATE TABLE ev(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    m.execute("INSERT INTO ev VALUES(1)", &[]).await.unwrap();
    let prepared = m.prepare("INSERT INTO ev VALUES(?)").await.unwrap();
    let batch = vec![vec![Value::Int64(2)], vec![Value::Int64(3)]];

    kv.mode.store(3, Ordering::SeqCst);
    {
        let mut future = Box::pin(m.execute_many(&prepared, &batch));
        let poll = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        assert!(
            poll.is_pending(),
            "test requires the final commit to pend in flight"
        );
    }
    // Release the physical application; the accepted commit now resolves.
    let _ = release_tx.send(3);
    // The next operation settles the in-flight outcome. A settled commit â€”
    // whichever way it went â€” is a consistent resolution: the session must
    // keep working, never invalidate over a decidable outcome.
    m.execute("INSERT INTO ev VALUES(4)", &[]).await.unwrap();
    let visible = rows(
        m.execute("SELECT id FROM ev ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .await;
    // Batch committed whole or not at all â€” never partially. With the pause
    // released before settlement the coordinator applies the batch, so the
    // expected outcome is the committed whole batch plus the follow-up row.
    assert!(
        visible
            == vec![
                vec![Value::Int64(1)],
                vec![Value::Int64(2)],
                vec![Value::Int64(3)],
                vec![Value::Int64(4)],
            ]
            || visible == vec![vec![Value::Int64(1)], vec![Value::Int64(4)]],
        "batch must be all-or-nothing across a dropped commit, got {visible:?}"
    );
}
