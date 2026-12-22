//! C4 guard-debt sweeping: retention and partition drop must never enumerate
//! rows to delete constraint guards. Retired-owner guards become reclaimable
//! debt validated by catalog membership, and the incremental sweeper reclaims
//! the debt keys transactionally without ever decoding a row payload.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, EngineOptions, Outcome, SessionConfig};

// Manual maintenance assertions require exclusive control of maintenance.
fn maintenance_options() -> EngineOptions {
    EngineOptions {
        retention_janitor_interval: None,
        ..EngineOptions::default()
    }
}

fn count_guard_keys(engine: &Engine) -> usize {
    let txn = engine.storage().begin().unwrap();
    let scanned = txn.scan(0, &[0x00], &[0x10]).unwrap();
    let count = scanned
        .iter()
        .filter(|(key, _)| {
            trixdb_storage::key_codec::split_table_key(key)
                .is_some_and(|(_, rest)| matches!(rest[0], 0x03 | 0x04))
        })
        .count();
    txn.rollback();
    count
}

fn exec(session: &mut trixdb_sql::Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn setup_unique_table(engine: &Engine) -> trixdb_sql::Session {
    let mut session = engine.session(SessionConfig::oracle());
    exec(
        &mut session,
        "CREATE TABLE sw (id INTEGER PRIMARY KEY, email VARCHAR2(30) UNIQUE)",
    );
    session
}

#[test]
fn retention_debt_swept_incrementally() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE ru (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    exec(
        &mut session,
        "INSERT INTO ru VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
    );
    session.commit().unwrap();
    let before = count_guard_keys(&engine);
    assert!(
        before >= 2,
        "PK guard + unique guard present before retention: {before}"
    );

    assert_eq!(engine.run_retention_now().unwrap(), 1);
    assert_eq!(
        count_guard_keys(&engine),
        before,
        "retention leaves owner-bearing guards as debt"
    );

    let report = engine.sweep_guards_now().unwrap();
    assert_eq!(report.rows_decoded, 0, "sweep never decodes row payloads");
    assert_eq!(
        report.reclaimed, before,
        "all retired-owner debt reclaimed: {report:?}"
    );
    assert_eq!(count_guard_keys(&engine), 0, "namespace empty after sweep");

    // Idempotent: a second sweep finds nothing.
    let second = engine.sweep_guards_now().unwrap();
    assert_eq!(second.reclaimed, 0);
}

#[test]
fn manual_partition_drop_leaves_debt_that_sweep_reclaims() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE md (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    exec(
        &mut session,
        "INSERT INTO md VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example')",
    );
    session.commit().unwrap();
    let before = count_guard_keys(&engine);
    assert!(before >= 2, "guards present before drop: {before}");

    exec(&mut session, "ALTER TABLE md DROP PARTITION P_2020_01");
    session.commit().unwrap();
    assert_eq!(
        count_guard_keys(&engine),
        before,
        "manual partition drop leaves guard debt (no row enumeration)"
    );

    // The value is logically free immediately: validation resolves the debt
    // owner as retired through membership, not physical bytes.
    exec(
        &mut session,
        "INSERT INTO md VALUES (2, TIMESTAMP '2020-02-15 00:00:00', 'jan@example')",
    );
    session.commit().unwrap();

    let report = engine.sweep_guards_now().unwrap();
    assert_eq!(report.rows_decoded, 0);
    // The unique guard was already reclaimed by the reinsertion overwriting
    // the debt bytes (the reclaim-by-write fast path); only the never-reused
    // PK guard remained for the sweeper.
    assert!(
        report.reclaimed >= 1,
        "debt reclaimed while the live replacement survives: {report:?}"
    );
    // Exactly the replacement's guards remain.
    assert_eq!(count_guard_keys(&engine), 2);
}

#[test]
fn live_replacement_survives_sweep() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = setup_unique_table(&engine);
    exec(&mut session, "INSERT INTO sw VALUES (1, 'x')");
    session.commit().unwrap();
    exec(&mut session, "DELETE FROM sw WHERE id = 1");
    session.commit().unwrap();

    // The deleted row's unique guard is now debt. Reinsert the same value in
    // a new row: the replacement owns the guard and must survive sweeping.
    exec(&mut session, "INSERT INTO sw VALUES (2, 'x')");
    session.commit().unwrap();

    let report = engine.sweep_guards_now().unwrap();
    assert_eq!(report.rows_decoded, 0);
    assert_eq!(
        count_guard_keys(&engine),
        1,
        "exactly the live replacement guard remains"
    );

    // The live guard still enforces uniqueness.
    assert!(
        session
            .execute("INSERT INTO sw VALUES (3, 'x')", &[])
            .is_err(),
        "replacement guard enforces uniqueness"
    );
    session.rollback().unwrap();
}

#[test]
fn reinsert_before_sweep_uses_membership_not_bytes() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE mp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    exec(
        &mut session,
        "INSERT INTO mp VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'v')",
    );
    session.commit().unwrap();
    assert_eq!(engine.run_retention_now().unwrap(), 1);

    // Before any sweep runs, the value is logically free.
    exec(
        &mut session,
        "INSERT INTO mp VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'v')",
    );
    session.commit().unwrap();

    let Outcome::Rows(mut rows) = session.execute("SELECT id FROM mp", &[]).unwrap().outcome else {
        panic!("not rows");
    };
    let row = rows.next_row().unwrap().unwrap();
    assert_eq!(row.values[0], Value::Int64(2));
    assert!(rows.next_row().unwrap().is_none());
}

#[test]
fn malformed_owner_bytes_fail_closed_during_sweep() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = setup_unique_table(&engine);
    exec(&mut session, "INSERT INTO sw VALUES (1, 'x')");
    session.commit().unwrap();

    // Corrupt the first guard key in partition zero.
    let mut txn = engine.storage().begin().unwrap();
    let scanned = txn.scan(0, &[0x00], &[0x10]).unwrap();
    let victim = scanned
        .iter()
        .find(|(key, _)| {
            trixdb_storage::key_codec::split_table_key(key)
                .is_some_and(|(_, rest)| matches!(rest[0], 0x03 | 0x04))
        })
        .map(|(key, _)| key.clone())
        .expect("a guard key exists");
    txn.put(0, victim, vec![0xEE]);
    txn.commit().unwrap();

    let outcome = engine.sweep_guards_now();
    assert!(
        outcome.is_err(),
        "malformed owner bytes fail closed: {outcome:?}"
    );
}

#[test]
fn sweep_reclaims_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open_with_options(&path, maintenance_options()).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session.execute(
            "CREATE TABLE rp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        ).unwrap();
        exec(
            &mut session,
            "INSERT INTO rp VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
        );
        session.commit().unwrap();
        assert_eq!(engine.run_retention_now().unwrap(), 1);
    }
    // Reopen: debt survives restart, sweep reclaims it, repeat is idempotent.
    let engine = Engine::open_with_options(&path, maintenance_options()).unwrap();
    assert!(count_guard_keys(&engine) > 0, "debt survives reopen");
    let report = engine.sweep_guards_now().unwrap();
    assert!(report.reclaimed > 0);
    assert_eq!(count_guard_keys(&engine), 0);
    let second = engine.sweep_guards_now().unwrap();
    assert_eq!(second.reclaimed, 0);
}

/// C4.2 race matrix: an INSERT reusing the same unique value commits exactly
/// inside the window after the sweeper has read the debt guard and before it
/// deletes. The sweeper's delete and the replacement's write hit the same
/// physical key, so ordinary OCC validation aborts the sweeper batch; on
/// retry the guard is owned by a live row and must survive.
#[cfg(feature = "test-support")]
#[test]
fn replacement_inside_sweep_window_never_deleted() {
    use std::sync::mpsc;

    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE rw (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    exec(
        &mut session,
        "INSERT INTO rw VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'v')",
    );
    session.commit().unwrap();
    assert_eq!(engine.run_retention_now().unwrap(), 1);

    // Barrier: fires after the sweeper scanned and staged deletes, before
    // commit. It signals the test and waits for the replacement to land.
    let (signal_tx, signal_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    engine.install_sweep_pre_commit_barrier(move || {
        signal_tx.send(()).unwrap();
        done_rx.recv().unwrap();
    });

    let sweep_engine = engine.clone();
    let sweep = std::thread::spawn(move || sweep_engine.sweep_guards_now());

    // Inside the window: insert a replacement reusing the same unique value.
    signal_rx.recv().unwrap();
    let mut replacement = engine.session(SessionConfig::oracle());
    exec(
        &mut replacement,
        "INSERT INTO rw VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'v')",
    );
    replacement.commit().unwrap();
    done_tx.send(()).unwrap();

    let report = sweep.join().unwrap().unwrap();
    engine.clear_sweep_pre_commit_barrier();

    // The replacement owns the guard now: its row is present exactly once and
    // a duplicate of the value still violates.
    let mut check = engine.session(SessionConfig::oracle());
    let Outcome::Rows(mut rows) = check.execute("SELECT id FROM rw", &[]).unwrap().outcome else {
        panic!("not rows");
    };
    let row = rows.next_row().unwrap().unwrap();
    assert_eq!(row.values[0], Value::Int64(2));
    assert!(
        rows.next_row().unwrap().is_none(),
        "live replacement row intact after sweep race: {report:?}"
    );
    assert!(
        check
            .execute(
                "INSERT INTO rw VALUES (3, TIMESTAMP '2026-02-15 00:00:00', 'v')",
                &[]
            )
            .is_err(),
        "replacement guard still enforces uniqueness"
    );
}

/// Two sweepers can read the same debt. The later commit must retry against
/// the current snapshot without counting or deleting the debt twice.
#[cfg(feature = "test-support")]
#[test]
fn overlapping_sweeps_revalidate_deleted_debt() {
    use std::sync::mpsc;

    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    exec(
        &mut session,
        "CREATE TABLE sw (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
    );
    exec(
        &mut session,
        "INSERT INTO sw VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
    );
    session.commit().unwrap();
    assert_eq!(engine.run_retention_now().unwrap(), 1);
    let debt = count_guard_keys(&engine);
    assert!(debt > 0);

    let (ready_tx, ready_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    engine.install_sweep_pre_commit_barrier(move || {
        ready_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
    });
    let other = engine.clone();
    let first = std::thread::spawn(move || other.sweep_guards_now());
    ready_rx.recv().unwrap();
    let second = engine.sweep_guards_now().unwrap();
    resume_tx.send(()).unwrap();
    let first = first.join().unwrap().unwrap();
    assert_eq!(second.reclaimed, debt);
    assert_eq!(first.reclaimed, 0);
    assert_eq!(count_guard_keys(&engine), 0);
}

use trixdb_sql::EngineExt as _;

/// The sweep reads guards only: rows and indexes of unpartitioned tables,
/// which have no guards, are seeked past rather than read, and guards past
/// one batch are all reached.
#[test]
fn sweep_reads_only_guard_ranges() {
    let engine = Engine::in_memory_with_options(maintenance_options()).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    exec(
        &mut session,
        "CREATE TABLE plain (id INTEGER PRIMARY KEY, v VARCHAR2(40))",
    );
    exec(&mut session, "CREATE INDEX plain_v ON plain (v)");
    exec(
        &mut session,
        "CREATE TABLE parted (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY LIST (grp) (PARTITION p1 VALUES (1), PARTITION p2 VALUES (2))",
    );
    exec(
        &mut session,
        "CREATE TABLE after_parted (id INTEGER PRIMARY KEY)",
    );
    let plain = session.prepare("INSERT INTO plain VALUES (?, ?)").unwrap();
    let rows: Vec<Vec<Value>> = (0..5000)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(format!("value number {id:08}")),
            ]
        })
        .collect();
    session.execute_many(&plain, &rows).unwrap();
    let parted = session
        .prepare("INSERT INTO parted VALUES (?, ?, ?)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (0..1500)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(1 + id % 2),
                Value::Varchar(format!("e{id}")),
            ]
        })
        .collect();
    session.execute_many(&parted, &rows).unwrap();
    exec(&mut session, "INSERT INTO after_parted VALUES (1)");
    session.commit().unwrap();
    let guards = count_guard_keys(&engine);
    assert!(guards >= 3000, "a guard per key and unique value: {guards}");
    exec(&mut session, "ALTER TABLE parted DROP PARTITION p2");
    session.commit().unwrap();

    let report = engine.sweep_guards_now().unwrap();
    assert_eq!(report.inspected, guards, "{report:?}");
    assert_eq!(report.reclaimed, guards / 2, "{report:?}");
    assert_eq!(count_guard_keys(&engine), guards - guards / 2);
    // The bytes read are the guards' own, far below the 5000 plain rows.
    assert!(report.bytes_inspected < guards * 64, "{report:?}");
}
