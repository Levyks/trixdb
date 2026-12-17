//! `LOCK TABLE` against every kind of writer. Blocking is observed through
//! `NOWAIT` from the other side wherever possible, so no test sleeps to prove
//! that something did not happen.

use std::sync::mpsc;
use std::time::Duration;

use trixdb_core::DbError;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

const EXCLUSIVE: &str = "LOCK TABLE t IN EXCLUSIVE MODE NOWAIT";
const SHARE: &str = "LOCK TABLE t IN SHARE MODE NOWAIT";

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

#[track_caller]
fn busy(session: &mut Session, sql: &str) {
    let error = session
        .execute(sql, &[])
        .err()
        .unwrap_or_else(|| panic!("`{sql}` should have found the table locked"));
    assert!(
        matches!(error, DbError::ResourceBusy(_)),
        "{sql}: {error:?}"
    );
    assert_eq!(trixdb_sql::oracle::code(&error), 54, "{sql}");
}

fn count(session: &mut Session) -> i64 {
    let Outcome::Rows(cursor) = session
        .execute("SELECT COUNT(*) FROM t", &[])
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    cursor.into_rows().unwrap()[0].values[0]
        .as_i64_lossless()
        .unwrap()
}

/// A table of three rows and two sessions on it.
fn world() -> (Engine, Session, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::oracle());
    run(
        &mut a,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, grp NUMBER, note VARCHAR2(10))",
    );
    run(&mut a, "CREATE INDEX t_grp ON t (grp)");
    for id in 1..=3 {
        run(&mut a, &format!("INSERT INTO t VALUES ({id}, {id}, 'x')"));
    }
    a.commit().unwrap();
    let b = engine.session(SessionConfig::oracle());
    (engine, a, b)
}

#[test]
fn every_kind_of_write_excludes_an_explicit_lock_until_it_ends() {
    let (_engine, mut writer, mut locker) = world();
    for write in [
        "INSERT INTO t VALUES (10, 10, 'n')",
        "INSERT INTO t SELECT id + 20, grp, note FROM t",
        // No key changes: the row is rewritten in place.
        "UPDATE t SET note = 'y' WHERE id = 1",
        "UPDATE t SET grp = 9 WHERE id = 1",
        "UPDATE t SET id = 99 WHERE id = 1",
        "DELETE FROM t WHERE id = 2",
        "MERGE INTO t USING (SELECT 1 id FROM dual) s ON (t.id = s.id) \
         WHEN MATCHED THEN UPDATE SET note = 'm'",
        "SELECT * FROM t WHERE id = 1 FOR UPDATE",
    ] {
        let outcome = writer.execute(write, &[]).unwrap().outcome;
        if let Outcome::Rows(cursor) = outcome {
            cursor.into_rows().unwrap();
        }
        busy(&mut locker, EXCLUSIVE);
        busy(&mut locker, SHARE);
        writer.rollback().unwrap();
        run(&mut locker, EXCLUSIVE);
        locker.rollback().unwrap();
    }
    assert_eq!(count(&mut locker), 3, "every write was rolled back");
}

#[test]
fn a_lock_on_an_empty_table_stops_the_first_insert() {
    let (_engine, mut locker, mut writer) = world();
    run(&mut locker, "DELETE FROM t");
    locker.commit().unwrap();
    run(&mut locker, "LOCK TABLE t IN EXCLUSIVE MODE");
    let (started, has_started) = mpsc::channel();
    let insert = std::thread::spawn(move || {
        started.send(()).unwrap();
        run(&mut writer, "INSERT INTO t VALUES (1, 1, 'late')");
        writer.commit().unwrap();
        writer
    });
    has_started.recv().unwrap();
    // Whatever the writer has reached, its row cannot be there yet.
    assert_eq!(count(&mut locker), 0);
    run(&mut locker, "INSERT INTO t VALUES (2, 2, 'own')");
    assert_eq!(count(&mut locker), 1, "the owner may write");
    locker.commit().unwrap();
    let mut writer = insert.join().unwrap();
    assert_eq!(count(&mut writer), 2, "the waiting insert went on");
}

#[test]
fn share_locks_coexist_and_an_upgrade_needs_the_table_alone() {
    let (_engine, mut a, mut b) = world();
    run(&mut a, SHARE);
    run(&mut b, SHARE);
    busy(&mut a, EXCLUSIVE);
    b.commit().unwrap();
    run(&mut a, EXCLUSIVE);
    busy(&mut b, SHARE);
    // Writing under a share lock is an upgrade as well.
    a.commit().unwrap();
    run(&mut a, SHARE);
    run(&mut a, "INSERT INTO t VALUES (7, 7, 'n')");
    busy(&mut b, SHARE);
    a.rollback().unwrap();
    run(&mut b, EXCLUSIVE);
}

#[test]
fn rolling_back_to_a_savepoint_gives_back_the_lock_taken_after_it() {
    let (_engine, mut a, mut b) = world();
    run(&mut a, "SAVEPOINT before");
    run(&mut a, EXCLUSIVE);
    busy(&mut b, SHARE);
    run(&mut a, "ROLLBACK TO SAVEPOINT before");
    run(&mut b, EXCLUSIVE);
    b.commit().unwrap();
    // The lock is taken again, not remembered as held.
    run(&mut a, "UPDATE t SET note = 'z' WHERE id = 1");
    busy(&mut b, SHARE);

    // Back from an upgrade to the share lock it started from.
    a.rollback().unwrap();
    run(&mut a, SHARE);
    run(&mut a, "SAVEPOINT shared");
    run(&mut a, EXCLUSIVE);
    busy(&mut b, SHARE);
    run(&mut a, "ROLLBACK TO SAVEPOINT shared");
    run(&mut b, SHARE);
    b.commit().unwrap();
    busy(&mut b, EXCLUSIVE);
}

#[test]
fn writers_of_different_rows_do_not_exclude_each_other() {
    let (_engine, mut a, mut b) = world();
    run(&mut a, "UPDATE t SET note = 'a' WHERE id = 1");
    run(&mut b, "UPDATE t SET note = 'b' WHERE id = 2");
    run(&mut b, "INSERT INTO t VALUES (8, 8, 'b')");
    a.commit().unwrap();
    b.commit().unwrap();
    assert_eq!(count(&mut a), 4);
}

#[test]
fn schema_changes_are_refused_while_another_transaction_holds_the_table() {
    let (_engine, mut owner, mut other) = world();
    for mode in ["EXCLUSIVE", "SHARE"] {
        run(&mut owner, &format!("LOCK TABLE t IN {mode} MODE"));
        for ddl in [
            "TRUNCATE TABLE t",
            "ALTER TABLE t ADD (extra NUMBER)",
            "CREATE INDEX t_note ON t (note)",
            "DROP INDEX t_grp",
            "ALTER TABLE t RENAME TO t2",
            "DROP TABLE t",
        ] {
            busy(&mut other, ddl);
        }
        assert_eq!(count(&mut owner), 3);
        owner.commit().unwrap();
    }
    run(&mut other, "DROP TABLE t");
}

#[test]
fn dropping_a_user_is_refused_while_one_of_its_tables_is_locked() {
    let (_engine, mut owner, mut other) = world();
    run(&mut owner, "CREATE USER bob IDENTIFIED BY pw");
    run(&mut owner, "CREATE TABLE bob.b (id NUMBER PRIMARY KEY)");
    run(&mut owner, "LOCK TABLE bob.b IN SHARE MODE");
    busy(&mut other, "DROP USER bob CASCADE");
    owner.commit().unwrap();
    run(&mut other, "DROP USER bob CASCADE");
}

#[test]
fn several_tables_are_locked_by_one_statement_and_released_together() {
    let (_engine, mut a, mut b) = world();
    run(&mut a, "CREATE TABLE u (id NUMBER PRIMARY KEY)");
    run(&mut a, "LOCK TABLE t, u IN EXCLUSIVE MODE");
    busy(&mut b, SHARE);
    busy(&mut b, "LOCK TABLE u IN SHARE MODE NOWAIT");
    // A statement that cannot have all of them keeps none.
    a.commit().unwrap();
    run(&mut a, "LOCK TABLE u IN EXCLUSIVE MODE");
    busy(&mut b, "LOCK TABLE t, u IN EXCLUSIVE MODE NOWAIT");
    run(&mut a, EXCLUSIVE);
}

#[test]
fn a_wait_ends_at_its_limit_or_when_the_statement_is_cancelled() {
    let (_engine, mut owner, mut waiter) = world();
    run(&mut owner, EXCLUSIVE);
    let error = waiter
        .execute("LOCK TABLE t IN SHARE MODE WAIT 0", &[])
        .unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout | DbError::ResourceBusy(_)),
        "{error:?}"
    );

    for statement in [
        "LOCK TABLE t IN SHARE MODE WAIT 600",
        "SELECT * FROM t WHERE id = 1 FOR UPDATE WAIT 600",
    ] {
        let cancel = waiter.cancellation();
        let (done, finished) = mpsc::channel();
        let waiting = std::thread::spawn(move || {
            let error = waiter.execute(statement, &[]).map(|_| ()).unwrap_err();
            done.send(()).unwrap();
            (waiter, error)
        });
        // A cancel that arrives before the statement runs does not count, so
        // it is repeated until the wait ends.
        while finished.recv_timeout(Duration::from_millis(5)).is_err() {
            cancel.cancel();
        }
        let (back, error) = waiting.join().unwrap();
        waiter = back;
        assert!(
            matches!(error, DbError::Cancelled),
            "{statement}: {error:?}"
        );
    }
    // The session goes on, and the lock it gave up waiting for is not held.
    owner.commit().unwrap();
    run(&mut waiter, EXCLUSIVE);
    assert_eq!(count(&mut waiter), 3);
}

fn mysql_world() -> (Engine, Session, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::mysql());
    run(&mut a, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
    run(&mut a, "CREATE TABLE u (id INT PRIMARY KEY, v INT)");
    run(&mut a, "INSERT INTO t VALUES (1, 10)");
    run(&mut a, "INSERT INTO u VALUES (1, 10)");
    run(&mut a, "COMMIT");
    let b = engine.session(SessionConfig::mysql());
    (engine, a, b)
}

fn mysql_count(session: &mut Session, table: &str) -> i64 {
    let Outcome::Rows(cursor) = session
        .execute(&format!("SELECT COUNT(*) FROM {table}"), &[])
        .unwrap_or_else(|error| panic!("count {table}: {error}"))
        .outcome
    else {
        panic!("expected rows");
    };
    cursor.into_rows().unwrap()[0].values[0]
        .as_i64_lossless()
        .unwrap()
}

fn mysql_error(error: &DbError) -> (u16, String) {
    (
        trixdb_sql::mysql::code(error),
        error.to_string(),
    )
}

#[test]
fn mysql_lock_tables_enforces_the_set_and_read_write_modes() {
    let (_engine, mut a, mut _b) = mysql_world();
    run(&mut a, "LOCK TABLES t READ");
    assert_eq!(mysql_count(&mut a, "t"), 1);

    let error = a.execute("SELECT * FROM u", &[]).unwrap_err();
    let (code, text) = mysql_error(&error);
    assert_eq!(code, 1100, "{error:?}");
    assert_eq!(text, "Table 'u' was not locked with LOCK TABLES");

    for sql in [
        "INSERT INTO t VALUES (2, 20)",
        "UPDATE t SET v = 2 WHERE id = 1",
        "DELETE FROM t WHERE id = 1",
    ] {
        let error = a.execute(sql, &[]).unwrap_err();
        let (code, text) = mysql_error(&error);
        assert_eq!(code, 1099, "{sql}: {error:?}");
        assert_eq!(
            text,
            "Table 't' was locked with a READ lock and can't be updated",
            "{sql}"
        );
    }

    // A new LOCK TABLES replaces the previous session set.
    run(&mut a, "LOCK TABLES u WRITE");
    let error = a.execute("SELECT * FROM t", &[]).unwrap_err();
    assert_eq!(mysql_error(&error).0, 1100, "{error:?}");
    assert_eq!(mysql_count(&mut a, "u"), 1);
    run(&mut a, "INSERT INTO u VALUES (2, 20)");
    assert_eq!(mysql_count(&mut a, "u"), 2);

    run(&mut a, "UNLOCK TABLES");
    assert_eq!(mysql_count(&mut a, "t"), 1);
    run(&mut a, "INSERT INTO t VALUES (2, 20)");
    assert_eq!(mysql_count(&mut a, "t"), 2);
}

#[test]
fn mysql_lock_tables_locks_wait_and_release_on_unlock_or_close() {
    let (_engine, mut a, mut b) = mysql_world();
    run(&mut a, "LOCK TABLES t READ");
    run(&mut b, "SET SESSION innodb_lock_wait_timeout = 0");
    let error = b.execute("INSERT INTO t VALUES (2, 20)", &[]).unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout),
        "{error:?}"
    );

    // Two READ locks coexist; an upgrading WRITE lock waits for all of them.
    run(&mut b, "LOCK TABLES t READ");
    run(&mut a, "SET SESSION innodb_lock_wait_timeout = 0");
    let error = a.execute("LOCK TABLES t WRITE", &[]).unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout),
        "{error:?}"
    );
    run(&mut b, "UNLOCK TABLES");
    run(&mut a, "LOCK TABLES t WRITE");
    // A WRITE table lock excludes another session's plain read, writer and
    // locking read.
    let error = b.execute("SELECT * FROM t", &[]).unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout),
        "{error:?}"
    );
    let error = b
        .execute("SELECT * FROM t WHERE id = 1 FOR UPDATE", &[])
        .unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout),
        "{error:?}"
    );
    let error = b.execute("INSERT INTO t VALUES (3, 30)", &[]).unwrap_err();
    assert!(
        matches!(error, DbError::LockWaitTimeout),
        "{error:?}"
    );
    // Its owner may write.
    run(&mut a, "INSERT INTO t VALUES (2, 20)");
    run(&mut a, "UNLOCK TABLES");

    // Closing the owning connection releases the session locks.
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::mysql());
    let mut other = engine.session(SessionConfig::mysql());
    run(&mut owner, "CREATE TABLE closed (id INT PRIMARY KEY)");
    run(&mut other, "SET SESSION innodb_lock_wait_timeout = 0");
    run(&mut owner, "LOCK TABLES closed WRITE");
    drop(owner);
    run(&mut other, "INSERT INTO closed VALUES (1)");
    assert_eq!(mysql_count(&mut other, "closed"), 1);
}

#[test]
fn mysql_xa_unknown_and_unsupported_forms_report_reference_errors() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    let rmfail =
        "XAER_RMFAIL: The command cannot be executed when global transaction is in the  NON-EXISTING state";
    for (sql, code, text) in [
        ("XA ROLLBACK 'trixdb_unknown_xid'", 1397, "XAER_NOTA: Unknown XID"),
        ("XA COMMIT 'trixdb_unknown_xid'", 1397, "XAER_NOTA: Unknown XID"),
        ("XA COMMIT 'x', 'b', 1 ONE PHASE", 1397, "XAER_NOTA: Unknown XID"),
        ("XA END 'trixdb_unknown_xid'", 1399, rmfail),
        ("XA PREPARE 'trixdb_unknown_xid'", 1399, rmfail),
        ("XA START 'x'", 1399, rmfail),
    ] {
        let error = session.execute(sql, &[]).unwrap_err();
        let (found, message) = mysql_error(&error);
        assert_eq!((found, message.as_str()), (code, text), "{sql}");
    }
    for malformed in [
        "XA",
        "XA ROLLBACK",
        "XA ROLLBACK 'x' extra",
        "XA FROB 'x'",
        "XA START 'x' JOIN 'y'",
    ] {
        let error = session.execute(malformed, &[]).unwrap_err();
        assert_eq!(
            mysql_error(&error).0,
            1064,
            "{malformed}: {error:?}"
        );
    }
}

#[test]
fn two_writers_that_both_want_the_table_are_told_apart() {
    let (_engine, mut a, mut b) = world();
    run(&mut a, "UPDATE t SET note = 'a' WHERE id = 1");
    run(&mut b, "UPDATE t SET note = 'b' WHERE id = 2");
    let other = std::thread::spawn(move || {
        let result = b.execute("LOCK TABLE t IN EXCLUSIVE MODE WAIT 30", &[]);
        let deadlocked = matches!(result, Err(DbError::DeadlockDetected));
        b.rollback().unwrap();
        (b, deadlocked)
    });
    let result = a.execute("LOCK TABLE t IN EXCLUSIVE MODE WAIT 30", &[]);
    let deadlocked = matches!(result, Err(DbError::DeadlockDetected));
    a.rollback().unwrap();
    let (mut b, other_deadlocked) = other.join().unwrap();
    assert!(
        deadlocked || other_deadlocked,
        "one of them has to be refused"
    );
    assert_eq!(count(&mut b), 3);
}
