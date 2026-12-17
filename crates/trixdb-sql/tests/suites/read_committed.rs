#[allow(unused_imports)]
use std::sync::{Arc, Barrier};

use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, IsolationLevel, Outcome, SessionConfig};

fn val_i64(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for: {sql}");
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("expected Int64, got {other:?}"),
    }
}

fn all_i64(session: &mut trixdb_sql::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for: {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        match row.values[0] {
            Value::Int64(v) => out.push(v),
            ref other => panic!("expected Int64, got {other:?}"),
        }
    }
    out
}

fn setup_rows(rows: &[(i64, i64)]) -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE rc_t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    for (id, v) in rows {
        s.execute(
            "INSERT INTO rc_t VALUES (:1, :2)",
            &[Value::Int64(*id), Value::Int64(*v)],
        )
        .unwrap();
    }
    s.commit().unwrap();
    engine
}

#[test]
fn isolation_switch_and_ora_01453_lifecycle() {
    let engine = setup_rows(&[(1, 10)]);
    let mut s = engine.session(SessionConfig::oracle());
    assert_eq!(s.isolation_level(), IsolationLevel::ReadCommitted);

    s.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
        .unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::Snapshot);
    assert_eq!(val_i64(&mut s, "SELECT v FROM rc_t WHERE id = 1"), 10);

    // Once a transaction is active (txn is open), SET TRANSACTION must raise ORA-01453.
    let err = s
        .execute("SET TRANSACTION ISOLATION LEVEL READ COMMITTED", &[])
        .unwrap_err();
    assert!(
        matches!(
            err,
            DbError::Rule(trixdb_core::Rule::SetTransactionNotFirst)
        ),
        "expected structured ORA-01453 rule, got {err:?}"
    );

    // Commit clears txn_isolation back to session default.
    s.commit().unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::ReadCommitted);

    // Rollback also clears txn_isolation.
    s.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
        .unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::Snapshot);
    s.rollback().unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::ReadCommitted);

    // ALTER SESSION changes session_isolation persistently across commits.
    s.execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::Snapshot);
    let _ = val_i64(&mut s, "SELECT v FROM rc_t WHERE id = 1");
    s.commit().unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::Snapshot);

    s.execute("ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED", &[])
        .unwrap();
    assert_eq!(s.isolation_level(), IsolationLevel::ReadCommitted);
}

#[test]
fn read_committed_refreshes_snapshot_and_preserves_own_writes() {
    let engine = setup_rows(&[(1, 10), (2, 20)]);
    let mut reader = engine.session(SessionConfig::oracle());
    reader
        .execute("ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED", &[])
        .unwrap();

    // Own uncommitted insert on id=3 plus initial read of id=1.
    reader
        .execute("INSERT INTO rc_t VALUES (3, 30)", &[])
        .unwrap();
    assert_eq!(val_i64(&mut reader, "SELECT v FROM rc_t WHERE id = 1"), 10);

    // Concurrent session updates id=1 -> 99 and inserts id=4 -> 40, then commits.
    let mut writer = engine.session(SessionConfig::oracle());
    writer
        .execute("UPDATE rc_t SET v = 99 WHERE id = 1", &[])
        .unwrap();
    writer
        .execute("INSERT INTO rc_t VALUES (4, 40)", &[])
        .unwrap();
    writer.commit().unwrap();

    // Next statement in the same transaction sees committed updates AND keeps own uncommitted write.
    assert_eq!(val_i64(&mut reader, "SELECT v FROM rc_t WHERE id = 1"), 99);
    assert_eq!(val_i64(&mut reader, "SELECT v FROM rc_t WHERE id = 3"), 30);
    assert_eq!(val_i64(&mut reader, "SELECT COUNT(*) FROM rc_t"), 4);
    reader.commit().unwrap();
}

#[test]
fn read_committed_concurrent_updates_no_lost_update() {
    let engine = setup_rows(&[(1, 100)]);
    let mut s1 = engine.session(SessionConfig::oracle());
    s1.execute("ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED", &[])
        .unwrap();
    // s1 updates row 1 (+10) without committing yet, acquiring Exclusive lock.
    s1.execute("UPDATE rc_t SET v = v + 10 WHERE id = 1", &[])
        .unwrap();

    let engine2 = engine.clone();
    let handle = std::thread::spawn(move || {
        let mut s2 = engine2.session(SessionConfig::oracle());
        s2.execute("ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED", &[])
            .unwrap();
        // Blocks on s1's lock, then retries against committed 110 -> sets 115.
        s2.execute("UPDATE rc_t SET v = v + 5 WHERE id = 1", &[])
            .unwrap();
        s2.commit().unwrap();
    });

    std::thread::sleep(std::time::Duration::from_millis(80));
    s1.commit().unwrap();
    handle.join().unwrap();

    let mut check = engine.session(SessionConfig::oracle());
    assert_eq!(val_i64(&mut check, "SELECT v FROM rc_t WHERE id = 1"), 115);
}

#[test]
fn for_update_nowait_wait_skip_locked_and_release() {
    let engine = setup_rows(&[(1, 10), (2, 20), (3, 30)]);
    let mut s1 = engine.session(SessionConfig::oracle());
    let rows = all_i64(
        &mut s1,
        "SELECT id FROM rc_t WHERE id = 1 FOR UPDATE OF v NOWAIT",
    );
    assert_eq!(rows, vec![1]);

    // s2 with NOWAIT hits ResourceBusy (ORA-00054).
    let mut s2 = engine.session(SessionConfig::oracle());
    let err = s2
        .execute("SELECT id FROM rc_t WHERE id = 1 FOR UPDATE NOWAIT", &[])
        .unwrap_err();
    assert!(
        matches!(err, DbError::ResourceBusy(_)),
        "expected ResourceBusy, got {err:?}"
    );

    // s2 with WAIT 0 fails fast with LockWaitTimeout (ORA-30006).
    let err = s2
        .execute("SELECT id FROM rc_t WHERE id = 1 FOR UPDATE WAIT 0", &[])
        .unwrap_err();
    assert!(
        matches!(err, DbError::LockWaitTimeout),
        "expected LockWaitTimeout, got {err:?}"
    );

    // s2 with SKIP LOCKED skips row 1 and locks rows 2 and 3.
    let skipped = all_i64(
        &mut s2,
        "SELECT id FROM rc_t ORDER BY id FOR UPDATE SKIP LOCKED",
    );
    assert_eq!(skipped, vec![2, 3]);

    // Rollback in s2 releases locks on 2 and 3; rollback in s1 releases row 1.
    s2.rollback().unwrap();
    s1.commit().unwrap();

    let mut s3 = engine.session(SessionConfig::oracle());
    let all = all_i64(&mut s3, "SELECT id FROM rc_t ORDER BY id FOR UPDATE NOWAIT");
    assert_eq!(all, vec![1, 2, 3]);

    // Test savepoint rollback releases locks acquired after savepoint.
    s3.rollback().unwrap();
    assert_eq!(
        all_i64(&mut s3, "SELECT id FROM rc_t WHERE id = 1 FOR UPDATE"),
        vec![1]
    );
    s3.savepoint("sp1").unwrap();
    assert_eq!(
        all_i64(&mut s3, "SELECT id FROM rc_t WHERE id = 2 FOR UPDATE"),
        vec![2]
    );
    // Partial failure on id <= 2 NOWAIT when row 3 fails or check row 2 held vs row 1 held:
    let mut s4 = engine.session(SessionConfig::oracle());
    assert!(
        s4.execute("SELECT id FROM rc_t WHERE id = 2 FOR UPDATE NOWAIT", &[])
            .is_err()
    );
    s3.rollback_to_savepoint("sp1").unwrap();
    // Row 2 released by ROLLBACK TO sp1, row 1 still locked!
    assert_eq!(
        all_i64(
            &mut s4,
            "SELECT id FROM rc_t WHERE id = 2 FOR UPDATE NOWAIT"
        ),
        vec![2]
    );
    assert!(
        s4.execute("SELECT id FROM rc_t WHERE id = 1 FOR UPDATE NOWAIT", &[])
            .is_err()
    );
    s4.rollback().unwrap();
    s3.rollback().unwrap();
}

#[test]
fn for_update_deadlock_detected() {
    let engine = setup_rows(&[(1, 10), (2, 20)]);
    let barrier = Arc::new(Barrier::new(2));

    let e1 = engine.clone();
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        let mut s = e1.session(SessionConfig::oracle());
        s.execute("SELECT id FROM rc_t WHERE id = 1 FOR UPDATE", &[])
            .unwrap();
        b1.wait();
        let res = s.execute("SELECT id FROM rc_t WHERE id = 2 FOR UPDATE WAIT 5", &[]);
        let _ = s.rollback();
        res
    });

    let e2 = engine.clone();
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        let mut s = e2.session(SessionConfig::oracle());
        s.execute("SELECT id FROM rc_t WHERE id = 2 FOR UPDATE", &[])
            .unwrap();
        b2.wait();
        let res = s.execute("SELECT id FROM rc_t WHERE id = 1 FOR UPDATE WAIT 5", &[]);
        let _ = s.rollback();
        res
    });

    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    assert!(
        matches!(r1, Err(DbError::DeadlockDetected))
            || matches!(r2, Err(DbError::DeadlockDetected)),
        "expected at least one DeadlockDetected, got r1={r1:?}, r2={r2:?}"
    );
}

#[test]
fn for_update_partial_failure_does_not_leak_first_row_lock() {
    let engine = setup_rows(&[(1, 10), (2, 20)]);
    let mut blocker = engine.session(SessionConfig::oracle());
    blocker
        .execute("SELECT id FROM rc_t WHERE id = 2 FOR UPDATE", &[])
        .unwrap();

    // s2 attempts to lock rows 1 and 2 NOWAIT: row 1 succeeds, row 2 fails.
    // Partial acquisition on row 1 MUST be rolled back cleanly even while txn remains open.
    let mut s2 = engine.session(SessionConfig::oracle());
    s2.execute("INSERT INTO rc_t VALUES (9, 90)", &[]).unwrap();
    let err = s2
        .execute(
            "SELECT id FROM rc_t WHERE id IN (1, 2) ORDER BY id FOR UPDATE NOWAIT",
            &[],
        )
        .unwrap_err();
    assert!(matches!(err, DbError::ResourceBusy(_)));

    // Prior uncommitted insert in s2 survives statement error, and row 1 is NOT locked by s2.
    assert_eq!(val_i64(&mut s2, "SELECT v FROM rc_t WHERE id = 9"), 90);
    blocker.commit().unwrap();
    let mut s3 = engine.session(SessionConfig::oracle());
    assert_eq!(
        all_i64(
            &mut s3,
            "SELECT id FROM rc_t WHERE id = 1 FOR UPDATE NOWAIT"
        ),
        vec![1]
    );
    s3.rollback().unwrap();
    s2.rollback().unwrap();
}

#[test]
fn an_open_cursor_keeps_its_snapshot_across_later_statements() {
    let engine = setup_rows(&[(1, 10), (2, 20), (3, 30)]);
    let mut reader = engine.session(SessionConfig::oracle());
    reader
        .execute("INSERT INTO rc_t VALUES (4, 40)", &[])
        .unwrap();
    let Outcome::Rows(mut cursor) = reader.execute("SELECT v FROM rc_t", &[]).unwrap().outcome
    else {
        panic!("expected rows");
    };
    let mut seen = vec![cursor.next_row().unwrap().unwrap().values[0].clone()];

    let mut writer = engine.session(SessionConfig::oracle());
    writer
        .execute("UPDATE rc_t SET v = v + 1 WHERE id < 4", &[])
        .unwrap();
    writer
        .execute("INSERT INTO rc_t VALUES (5, 50)", &[])
        .unwrap();
    writer.commit().unwrap();

    // A new statement reads the new commit and refreshes the transaction.
    assert_eq!(val_i64(&mut reader, "SELECT COUNT(*) FROM rc_t"), 5);
    while let Some(row) = cursor.next_row().unwrap() {
        seen.push(row.values[0].clone());
    }
    seen.sort_by(|a, b| a.cmp_sort(b, true));
    assert_eq!(seen, [10, 20, 30, 40].map(Value::Int64));
}

#[test]
fn a_concurrent_unique_value_is_refused_not_duplicated() {
    let engine = setup_rows(&[(1, 10)]);
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE u (id INTEGER PRIMARY KEY, k INTEGER UNIQUE)",
            &[],
        )
        .unwrap();
    let mut first = engine.session(SessionConfig::oracle());
    first.execute("INSERT INTO u VALUES (1, 7)", &[]).unwrap();
    let other = engine.clone();
    let second = std::thread::spawn(move || {
        let mut second = other.session(SessionConfig::oracle());
        // Waits for the first writer's lock on the unique value.
        let result = second
            .execute("INSERT INTO u VALUES (2, 7)", &[])
            .map(|_| ());
        let _ = second.commit();
        result
    });
    std::thread::sleep(std::time::Duration::from_millis(80));
    first.commit().unwrap();
    assert!(matches!(
        second.join().unwrap(),
        Err(DbError::UniqueViolation(_))
    ));
    assert_eq!(val_i64(&mut first, "SELECT COUNT(*) FROM u"), 1);
}

#[test]
fn a_parent_cannot_go_while_a_checked_child_is_uncommitted() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE p (id INTEGER PRIMARY KEY)",
        "CREATE TABLE c (id INTEGER PRIMARY KEY, p INTEGER REFERENCES p(id))",
        "INSERT INTO p VALUES (1)",
        "COMMIT",
    ] {
        setup.execute(sql, &[]).unwrap();
    }
    let mut child = engine.session(SessionConfig::oracle());
    child.execute("INSERT INTO c VALUES (1, 1)", &[]).unwrap();
    // Oracle and MySQL both make the delete wait for the child's transaction
    // and then refuse it (ORA-02292, 1451). The child never fails at COMMIT.
    assert!(matches!(
        setup.execute("DELETE FROM p", &[]),
        Err(DbError::LockWaitTimeout)
    ));
    setup.rollback().unwrap();
    assert_eq!(val_i64(&mut child, "SELECT COUNT(*) FROM p"), 1);
    child.commit().unwrap();
    assert!(matches!(
        setup.execute("DELETE FROM p", &[]),
        Err(DbError::ForeignKeyChildExists(_))
    ));
}

use trixdb_sql::EngineExt as _;
