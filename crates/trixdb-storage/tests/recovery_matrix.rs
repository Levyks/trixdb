//! Recovery-matrix tests for multi-file commit outcomes.
//!
//! Compiled only with `--features fault-injection`; the fault machinery is
//! per-instance and never part of production builds. The in-process tests
//! inject returned errors at every commit stop point; the crash tests spawn
//! this same test binary as a child process that exits mid-commit, then the
//! parent validates recovery on reopen. No timing sleeps: child completion
//! is observed through process exit, and the error paths are synchronous.
#![cfg(feature = "fault-injection")]

use redb::{ReadableDatabase as _, ReadableTable as _};
use std::process::Command;

use trixdb_core::DbError;
use trixdb_storage::key_codec::meta_2pc_key;
use trixdb_storage::{FaultMode, FaultPoint, OrderedKv, RedbKv, WriteOp};

const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");

type Batch = Vec<(u64, Vec<(Vec<u8>, WriteOp)>)>;

/// Two data partitions plus metadata: the batch touches three files, so the
/// multi-file WAL protocol is mandatory.
fn multi_file_batch() -> Batch {
    vec![
        (1, vec![(b"data-a".to_vec(), WriteOp::Put(b"A".to_vec()))]),
        (2, vec![(b"data-b".to_vec(), WriteOp::Put(b"B".to_vec()))]),
        (0, vec![(b"meta-m".to_vec(), WriteOp::Put(b"M".to_vec()))]),
    ]
}

fn prepare_partitions(kv: &RedbKv) {
    kv.ensure_partition(1).unwrap();
    kv.ensure_partition(2).unwrap();
}

fn assert_all_new(kv: &RedbKv) {
    let snapshot = kv.snapshot().unwrap();
    assert_eq!(snapshot.get(1, b"data-a").unwrap(), Some(b"A".to_vec()));
    assert_eq!(snapshot.get(2, b"data-b").unwrap(), Some(b"B".to_vec()));
    assert_eq!(snapshot.get(0, b"meta-m").unwrap(), Some(b"M".to_vec()));
}

fn assert_all_old(kv: &RedbKv) {
    let snapshot = kv.snapshot().unwrap();
    assert_eq!(snapshot.get(1, b"data-a").unwrap(), None);
    assert_eq!(snapshot.get(2, b"data-b").unwrap(), None);
    assert_eq!(snapshot.get(0, b"meta-m").unwrap(), None);
}

/// Scan the partition-zero file directly for leftover commit-WAL records.
fn raw_wal_records(dir: &std::path::Path) -> Vec<Vec<u8>> {
    let path = dir.join("meta.redb");
    let db = redb::Database::open(path).unwrap();
    let read = db.begin_read().unwrap();
    let table = read.open_table(KV_TABLE).unwrap();
    let low = meta_2pc_key(0);
    let high = meta_2pc_key(u64::MAX);
    let mut out = Vec::new();
    for item in table.range(&low[..]..=&high[..]).unwrap() {
        let (key, _) = item.unwrap();
        out.push(key.value().to_vec());
    }
    out
}

// ---------------------------------------------------------------------------
// In-process injected-error matrix
// ---------------------------------------------------------------------------

#[test]
fn failure_before_wal_write_is_ordinary_and_backend_stays_usable() {
    let dir = tempfile::tempdir().unwrap();
    let kv = RedbKv::open(dir.path()).unwrap();
    prepare_partitions(&kv);
    kv.arm_fault(FaultPoint::BeforeWalWrite, FaultMode::Error);
    let error = kv.apply_batch(&multi_file_batch()).unwrap_err();
    assert!(
        matches!(error, DbError::Storage(_)),
        "pre-commit failure must be ordinary, got {error:?}"
    );
    assert!(
        !matches!(error, DbError::CommitOutcomeUnknown { .. }),
        "nothing could be durable before the WAL write"
    );

    // Nothing was applied and the backend is not poisoned: new work
    // succeeds immediately.
    assert_all_old(&kv);
    kv.apply_batch(&multi_file_batch()).unwrap();
    assert_all_new(&kv);
    kv.close().unwrap();
}

fn unknown_outcome_case(point: FaultPoint) {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        prepare_partitions(&kv);
        kv.arm_fault(point, FaultMode::Error);
        let error = kv.apply_batch(&multi_file_batch()).unwrap_err();
        match error {
            DbError::CommitOutcomeUnknown { batch_id, detail } => {
                assert!(batch_id.is_some(), "batch id must be retained: {detail}");
            }
            other => panic!("expected CommitOutcomeUnknown at {point:?}, got {other:?}"),
        }

        // New work is rejected as recovery-required — no snapshots, no new
        // commits, no partition lifecycle operations.
        let snapshot_result = kv.snapshot();
        assert!(
            matches!(snapshot_result, Err(DbError::RecoveryRequired(_))),
            "snapshot after in-doubt failure must be RecoveryRequired"
        );
        let commit_error = kv.apply_batch(&multi_file_batch()).unwrap_err();
        assert!(
            matches!(commit_error, DbError::RecoveryRequired(_)),
            "new commit after in-doubt failure must be RecoveryRequired, got {commit_error:?}"
        );
        let sync_result = kv.sync();
        assert!(
            matches!(sync_result, Err(DbError::RecoveryRequired(_))),
            "sync after in-doubt failure must be RecoveryRequired"
        );
        // close is always permitted — cleanup must not invalidate recovery.
        kv.close().unwrap();
    }

    // Reopen runs startup recovery: the batch rolls forward completely.
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
    }
    // The WAL record is consumed by replay; no residue remains.
    assert!(
        raw_wal_records(dir.path()).is_empty(),
        "recovery must remove rolled-forward WAL records"
    );
}

#[test]
fn wal_commit_lost_acknowledgement_is_unknown() {
    unknown_outcome_case(FaultPoint::WalCommit);
}

#[test]
fn first_data_commit_failure_is_unknown() {
    unknown_outcome_case(FaultPoint::FirstDataCommit);
}

#[test]
fn second_data_commit_failure_is_unknown() {
    unknown_outcome_case(FaultPoint::SecondDataCommit);
}

#[test]
fn final_metadata_commit_failure_is_unknown() {
    unknown_outcome_case(FaultPoint::FinalMetadataCommit);
}

#[test]
fn old_snapshot_finishes_pinned_reads_after_failure() {
    let dir = tempfile::tempdir().unwrap();
    let kv = RedbKv::open(dir.path()).unwrap();
    prepare_partitions(&kv);
    // A complete immutable snapshot taken before the failure may finish its
    // already pinned reads even while the backend is poisoned.
    let pinned = kv.snapshot().unwrap();
    kv.arm_fault(FaultPoint::FirstDataCommit, FaultMode::Error);
    let _ = kv.apply_batch(&multi_file_batch()).unwrap_err();
    assert!(
        kv.snapshot().is_err(),
        "new snapshots must be rejected while in doubt"
    );
    assert_eq!(
        pinned.get(1, b"data-a").unwrap(),
        None,
        "the pinned snapshot keeps its own consistent view"
    );
    kv.close().unwrap();
}

#[test]
fn malformed_wal_record_fails_closed_and_preserves_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let garbage_key = meta_2pc_key(77);
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        kv.close().unwrap();
    }
    // Write a corrupt record straight into the WAL keyspace of partition 0.
    let path = dir.path().join("meta.redb");
    {
        let db = redb::Database::open(&path).unwrap();
        let write = db.begin_write().unwrap();
        {
            let mut table = write.open_table(KV_TABLE).unwrap();
            table
                .insert(garbage_key.as_slice(), &[0xde, 0xad, 0xbe, 0xef][..])
                .unwrap();
        }
        write.commit().unwrap();
    }

    let open_result = RedbKv::open(dir.path());
    assert!(
        matches!(open_result, Err(DbError::Storage(_))),
        "corrupt WAL must fail startup closed with an explicit error"
    );
    // Evidence is preserved: the corrupt record is not guessed at or cleaned.
    let db = redb::Database::open(&path).unwrap();
    let read = db.begin_read().unwrap();
    let table = read.open_table(KV_TABLE).unwrap();
    assert!(
        table.get(garbage_key.as_slice()).unwrap().is_some(),
        "corrupt WAL evidence must survive the failed open"
    );
}

// ---------------------------------------------------------------------------
// Reader/writer race: deterministic scheduling through the pre-lock barrier
// ---------------------------------------------------------------------------

#[test]
fn reader_waiting_at_pre_lock_gets_recovery_required_after_writer_failure() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let kv = Arc::new(RedbKv::open(dir.path()).unwrap());
    prepare_partitions(&kv);

    // The reader is scheduled into snapshot() before the writer poisons the
    // backend: it passes the fast pre-lock reject, then parks at the barrier.
    let barrier = Arc::new(Barrier::new(2));
    kv.arm_snapshot_pre_lock_barrier(barrier.clone());

    let reader_kv = kv.clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let reader = std::thread::spawn(move || {
        // Handshake: the parent must not start the failing commit until the
        // reader is inside snapshot(), so the reader provably passes the fast
        // pre-lock check before poisoning and parks at the barrier. Without
        // this the parent could wait on the barrier forever if the reader
        // were scheduled only after poisoning.
        let _ = entered_tx.send(());
        reader_kv.snapshot().map(|_| ())
    });
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reader thread must enter snapshot");
    // The writer fails after the first data file, poisons, and releases the
    // consistency lock — all synchronously inside apply_batch.
    kv.arm_fault(FaultPoint::FirstDataCommit, FaultMode::Error);
    let error = kv.apply_batch(&multi_file_batch()).unwrap_err();
    assert!(matches!(error, DbError::CommitOutcomeUnknown { .. }));

    // Release the parked reader: it acquires the consistency read lock after
    // the poisoned writer released it, and the decisive in-guard check must
    // reject it even though its fast pre-lock check passed before poisoning.
    barrier.wait();
    let result = reader
        .join()
        .unwrap_or_else(|_| panic!("reader thread panicked"));
    match result {
        Err(DbError::RecoveryRequired(_)) => {}
        other => panic!(
            "reader must observe RecoveryRequired, got ok={}",
            other.is_ok()
        ),
    }
    kv.close().unwrap();
}

// ---------------------------------------------------------------------------
// Child-process crash harness
// ---------------------------------------------------------------------------

fn spawn_crash_child(dir: &std::path::Path, point: &str) -> std::process::ExitStatus {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .args([
            "crash_child_entrypoint",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("TRIXDB_CRASH_CHILD", point)
        .env("TRIXDB_CRASH_DIR", dir)
        .output()
        .unwrap();
    output.status
}

/// Child entrypoint: when the harness runs this test directly it returns
/// immediately; when spawned by a parent test it executes the crash scenario.
#[test]
fn crash_child_entrypoint() {
    let Ok(point) = std::env::var("TRIXDB_CRASH_CHILD") else {
        return;
    };
    let dir = std::env::var("TRIXDB_CRASH_DIR").unwrap();
    let dir = std::path::PathBuf::from(dir);
    match point.as_str() {
        // Open, arm a mid-commit exit fault, commit — the process dies inside
        // the commit pipeline before any acknowledgement.
        "wal" | "first_data" | "final_meta" => {
            let kv = RedbKv::open(&dir).unwrap();
            prepare_partitions(&kv);
            let fault = match point.as_str() {
                "wal" => FaultPoint::ExitAfterWalDurable,
                "first_data" => FaultPoint::ExitAfterFirstDataCommit,
                _ => FaultPoint::ExitAfterFinalMetadata,
            };
            kv.arm_fault(fault, FaultMode::ExitProcess);
            let _ = kv.apply_batch(&multi_file_batch());
            // If the fault did not fire the test harness setup is broken.
            panic!("crash fault {point} did not fire");
        }
        // Reopen with the replay-crash fault armed: recovery starts replaying
        // a durable WAL record and the process dies mid-replay.
        "replay" => {
            let _ = RedbKv::open_with_fault_armed(
                &dir,
                FaultPoint::ExitDuringReplay,
                FaultMode::ExitProcess,
            );
            panic!("replay crash fault did not fire");
        }
        other => panic!("unknown crash child scenario {other}"),
    }
}

fn crash_reopen_validates(point: &str) {
    let dir = tempfile::tempdir().unwrap();
    // Establish the partitions and a clean baseline first; then the crash
    // child re-opens and dies inside its own commit.
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        prepare_partitions(&kv);
        kv.close().unwrap();
    }
    let status = spawn_crash_child(dir.path(), point);
    assert!(
        !status.success(),
        "crash child must die mid-commit, got {status:?}"
    );

    // Open twice: the first open completes recovery; the second proves the
    // result is stable and the WAL fully consumed.
    for round in 0..2 {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
        if round == 0 {
            assert!(
                raw_wal_records(dir.path()).is_empty(),
                "WAL must be consumed after first recovery for {point}"
            );
        }
    }
}

#[test]
fn crash_after_wal_durable_rolls_forward_on_reopen() {
    crash_reopen_validates("wal");
}

#[test]
fn crash_after_first_data_file_rolls_forward_on_reopen() {
    crash_reopen_validates("first_data");
}

#[test]
fn crash_after_final_metadata_is_not_duplicated() {
    crash_reopen_validates("final_meta");
}

#[test]
fn crash_during_replay_completes_on_next_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = RedbKv::open(dir.path()).unwrap();
        prepare_partitions(&kv);
        kv.close().unwrap();
    }
    // Stage 1: die after the WAL intent is durable — the batch is in doubt.
    let status = spawn_crash_child(dir.path(), "wal");
    assert!(!status.success());
    // Stage 2: die while startup recovery replays the second data file.
    let status = spawn_crash_child(dir.path(), "replay");
    assert!(!status.success());
    // Stage 3: the next open completes the interrupted replay — replay is
    // idempotent exact-final-state application, so partial replay is safe.
    for _ in 0..2 {
        let kv = RedbKv::open(dir.path()).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
    }
    assert!(raw_wal_records(dir.path()).is_empty());
}
