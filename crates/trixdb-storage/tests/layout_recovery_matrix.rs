//! Fault and crash matrix for the single-file and grouped redb layouts.
//!
//! Compiled only with `--features fault-injection`. In-process tests inject
//! returned errors at each commit stop point; child-process tests exit inside
//! the commit and replay paths, then validate convergence on reopen.

#![cfg(feature = "fault-injection")]

#[cfg(feature = "grouped-layouts")]
use redb::{ReadableDatabase as _, ReadableTable as _};
use std::process::Command;

use trixdb_core::DbError;
use trixdb_storage::{FaultMode, FaultPoint, OrderedKv, SingleFileRedbKv, WriteOp};
#[cfg(feature = "grouped-layouts")]
use trixdb_storage::{GroupedRedbKv, StorageLayout};

type Batch = Vec<(u64, Vec<(Vec<u8>, WriteOp)>)>;

#[cfg(feature = "grouped-layouts")]
const KV_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");
#[cfg(feature = "grouped-layouts")]
const WAL_KEY: [u8; 2] = [0x00, 0x04];

fn multi_group_batch() -> Batch {
    vec![
        (0, vec![(b"meta-m".to_vec(), WriteOp::Put(b"M".to_vec()))]),
        (1, vec![(b"data-a".to_vec(), WriteOp::Put(b"A".to_vec()))]),
        (4, vec![(b"data-b".to_vec(), WriteOp::Put(b"B".to_vec()))]),
    ]
}

fn prepare(kv: &SingleFileRedbKv) {
    for partition in [1u64, 4] {
        kv.ensure_partition(partition).unwrap();
    }
}

fn assert_all_new(kv: &SingleFileRedbKv) {
    let snapshot = kv.snapshot().unwrap();
    assert_eq!(snapshot.get(0, b"meta-m").unwrap(), Some(b"M".to_vec()));
    assert_eq!(snapshot.get(1, b"data-a").unwrap(), Some(b"A".to_vec()));
    assert_eq!(snapshot.get(4, b"data-b").unwrap(), Some(b"B".to_vec()));
}

fn assert_all_old(kv: &SingleFileRedbKv) {
    let snapshot = kv.snapshot().unwrap();
    assert_eq!(snapshot.get(0, b"meta-m").unwrap(), None);
    assert_eq!(snapshot.get(1, b"data-a").unwrap(), None);
    assert_eq!(snapshot.get(4, b"data-b").unwrap(), None);
}

#[cfg(feature = "grouped-layouts")]
fn journal_present(dir: &std::path::Path, layout: StorageLayout) -> bool {
    let name = match layout {
        StorageLayout::SingleFile => "single.redb".to_string(),
        _ => "group-0000000000000000.redb".to_string(),
    };
    let db = redb::Database::open(dir.join(name)).unwrap();
    let read = db.begin_read().unwrap();
    let table = read.open_table(KV_TABLE).unwrap();
    table.get(&WAL_KEY[..]).unwrap().is_some()
}

#[test]
fn single_file_single_transaction_faults() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = SingleFileRedbKv::open_with_durability(
            dir.path(),
            trixdb_storage::RedbDurability::Immediate,
        )
        .unwrap();
        prepare(&kv);
        kv.arm_fault(FaultPoint::BeforeSingleFileCommit, FaultMode::Error);
        let error = kv.apply_batch(&multi_group_batch()).unwrap_err();
        assert!(matches!(error, DbError::Storage(_)));
        assert_all_old(&kv);
        kv.disarm_fault();
        kv.arm_fault(
            FaultPoint::SingleFileCommitAcknowledgement,
            FaultMode::Error,
        );
        let error = kv.apply_batch(&multi_group_batch()).unwrap_err();
        assert!(matches!(error, DbError::CommitOutcomeUnknown { .. }));
        assert!(matches!(kv.snapshot(), Err(DbError::RecoveryRequired(_))));
        assert!(matches!(
            kv.apply_batch(&multi_group_batch()),
            Err(DbError::RecoveryRequired(_))
        ));
        kv.close().unwrap();
    }
    let reopened = SingleFileRedbKv::open(dir.path()).unwrap();
    assert_all_new(&reopened);
    reopened.close().unwrap();
}

#[cfg(feature = "fault-injection")]
fn spawn_single_file_crash_child(dir: &std::path::Path, point: &str) -> std::process::ExitStatus {
    use std::process::Command;
    let exe = std::env::current_exe().unwrap();
    Command::new(exe)
        .args([
            "single_file_crash_child_entrypoint",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("TRIXDB_SINGLE_CRASH_CHILD", point)
        .env("TRIXDB_SINGLE_CRASH_DIR", dir)
        .output()
        .unwrap()
        .status
}

#[cfg(feature = "fault-injection")]
#[test]
fn single_file_crash_child_entrypoint() {
    let Ok(point) = std::env::var("TRIXDB_SINGLE_CRASH_CHILD") else {
        return;
    };
    let dir = std::env::var("TRIXDB_SINGLE_CRASH_DIR").unwrap();
    let dir = std::path::PathBuf::from(dir);
    let kv = SingleFileRedbKv::open(&dir).unwrap();
    prepare(&kv);
    let fault = match point.as_str() {
        "before_commit" => FaultPoint::BeforeSingleFileCommit,
        "after_commit" => FaultPoint::SingleFileCommitAcknowledgement,
        other => panic!("unknown single-file crash child scenario {other}"),
    };
    kv.arm_fault(fault, FaultMode::ExitProcess);
    let _ = kv.apply_batch(&multi_group_batch());
    panic!("single-file crash fault {point} did not fire");
}

#[cfg(feature = "fault-injection")]
#[test]
fn single_file_abrupt_crash_before_commit_leaves_no_mixed_state() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = SingleFileRedbKv::open(dir.path()).unwrap();
        prepare(&kv);
        kv.close().unwrap();
    }
    let status = spawn_single_file_crash_child(dir.path(), "before_commit");
    assert!(
        !status.success(),
        "crash child must die before acknowledgement: {status:?}"
    );
    {
        let kv = SingleFileRedbKv::open(dir.path()).unwrap();
        assert_all_old(&kv);
        // A refused/killed pre-commit leaves the store usable.
        kv.apply_batch(&multi_group_batch()).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
    }
    for _ in 0..2 {
        let kv = SingleFileRedbKv::open(dir.path()).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
    }
}

#[cfg(feature = "fault-injection")]
#[test]
fn single_file_abrupt_crash_after_commit_recovers_the_whole_cut() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = SingleFileRedbKv::open(dir.path()).unwrap();
        prepare(&kv);
        kv.close().unwrap();
    }
    let status = spawn_single_file_crash_child(dir.path(), "after_commit");
    assert!(
        !status.success(),
        "crash child must die after durable commit before reply: {status:?}"
    );
    for _ in 0..2 {
        let kv = SingleFileRedbKv::open(dir.path()).unwrap();
        assert_all_new(&kv);
        assert_eq!(kv.live_partition_ids().unwrap(), vec![0, 1, 4]);
        let snapshot = kv.snapshot().unwrap();
        assert_eq!(snapshot.get(0, b"meta-m").unwrap(), Some(b"M".to_vec()));
        assert_eq!(snapshot.get(1, b"data-a").unwrap(), Some(b"A".to_vec()));
        assert_eq!(snapshot.get(4, b"data-b").unwrap(), Some(b"B".to_vec()));
        drop(snapshot);
        kv.close().unwrap();
    }
}

#[cfg(feature = "grouped-layouts")]
fn grouped_unknown_outcome_case(point: FaultPoint) {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        prepare(&kv);
        kv.arm_fault(point, FaultMode::Error);
        let error = kv.apply_batch(&multi_group_batch()).unwrap_err();
        match error {
            DbError::CommitOutcomeUnknown { batch_id, .. } => assert!(batch_id.is_some()),
            other => panic!("expected CommitOutcomeUnknown at {point:?}, got {other:?}"),
        }
        assert!(matches!(kv.snapshot(), Err(DbError::RecoveryRequired(_))));
        assert!(matches!(
            kv.apply_batch(&multi_group_batch()),
            Err(DbError::RecoveryRequired(_))
        ));
        assert!(matches!(kv.sync(), Err(DbError::RecoveryRequired(_))));
        kv.close().unwrap();
    }
    for _ in 0..2 {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
        assert!(!journal_present(dir.path(), StorageLayout::Grouped4));
    }
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_before_journal_failure_is_ordinary() {
    let dir = tempfile::tempdir().unwrap();
    let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
    prepare(&kv);
    kv.arm_fault(FaultPoint::BeforeWalWrite, FaultMode::Error);
    let error = kv.apply_batch(&multi_group_batch()).unwrap_err();
    assert!(matches!(error, DbError::Storage(_)));
    assert_all_old(&kv);
    kv.apply_batch(&multi_group_batch()).unwrap();
    assert_all_new(&kv);
    kv.close().unwrap();
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_wal_commit_failure_is_unknown() {
    grouped_unknown_outcome_case(FaultPoint::WalCommit);
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_first_group_failure_is_unknown() {
    grouped_unknown_outcome_case(FaultPoint::FirstDataCommit);
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_second_group_failure_is_unknown() {
    grouped_unknown_outcome_case(FaultPoint::SecondDataCommit);
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn grouped_final_metadata_failure_is_unknown() {
    grouped_unknown_outcome_case(FaultPoint::FinalMetadataCommit);
}

#[cfg(feature = "grouped-layouts")]
fn spawn_crash_child(dir: &std::path::Path, point: &str) -> std::process::ExitStatus {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .args([
            "crash_child_entrypoint",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("TRIXDB_LAYOUT_CRASH_CHILD", point)
        .env("TRIXDB_LAYOUT_CRASH_DIR", dir)
        .output()
        .unwrap();
    output.status
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn crash_child_entrypoint() {
    let Ok(point) = std::env::var("TRIXDB_LAYOUT_CRASH_CHILD") else {
        return;
    };
    let dir = std::env::var("TRIXDB_LAYOUT_CRASH_DIR").unwrap();
    let dir = std::path::PathBuf::from(dir);
    match point.as_str() {
        "wal" | "first_data" | "final_meta" => {
            let kv = GroupedRedbKv::open_grouped(&dir, StorageLayout::Grouped4).unwrap();
            prepare(&kv);
            let fault = match point.as_str() {
                "wal" => FaultPoint::ExitAfterWalDurable,
                "first_data" => FaultPoint::ExitAfterFirstDataCommit,
                _ => FaultPoint::ExitAfterFinalMetadata,
            };
            kv.arm_fault(fault, FaultMode::ExitProcess);
            let _ = kv.apply_batch(&multi_group_batch());
            panic!("crash fault {point} did not fire");
        }
        "replay" => {
            let _ = GroupedRedbKv::open_with_fault_armed(
                &dir,
                StorageLayout::Grouped4,
                FaultPoint::ExitDuringReplay,
                FaultMode::ExitProcess,
            );
            panic!("replay crash fault did not fire");
        }
        other => panic!("unknown layout crash child scenario {other}"),
    }
}

#[cfg(feature = "grouped-layouts")]
fn crash_reopen_validates(point: &str) {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        prepare(&kv);
        kv.close().unwrap();
    }
    let status = spawn_crash_child(dir.path(), point);
    assert!(
        !status.success(),
        "crash child must die mid-commit: {status:?}"
    );
    for round in 0..2 {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
        if round == 0 {
            assert!(!journal_present(dir.path(), StorageLayout::Grouped4));
        }
    }
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn crash_after_journal_durable_rolls_forward() {
    crash_reopen_validates("wal");
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn crash_after_first_group_rolls_forward() {
    crash_reopen_validates("first_data");
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn crash_after_final_metadata_clears_journal() {
    crash_reopen_validates("final_meta");
}

#[cfg(feature = "grouped-layouts")]
#[test]
fn crash_during_grouped_replay_completes_on_next_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        prepare(&kv);
        kv.close().unwrap();
    }
    let status = spawn_crash_child(dir.path(), "wal");
    assert!(!status.success());
    let status = spawn_crash_child(dir.path(), "replay");
    assert!(!status.success());
    for _ in 0..2 {
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        assert_all_new(&kv);
        kv.close().unwrap();
    }
    assert!(!journal_present(dir.path(), StorageLayout::Grouped4));
}
