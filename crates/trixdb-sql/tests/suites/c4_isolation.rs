//! C4.3 isolation-level contract: the MySQL default and Oracle SERIALIZABLE are Ã¢â‚¬â€
//! snapshot isolation Ã¢â‚¬â€ through an explicit session accessor. These tests
//! pin the documented guarantees: repeatable reads, read-your-writes, and
//! same-key write conflicts, plus rejection of unsupported isolation
//! requests.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, IsolationLevel, SessionConfig};

fn count(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("not rows: {sql}");
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("{other:?}"),
    }
}

fn setup() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE iso (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO iso VALUES (1, 10)", &[])
        .unwrap();
    session.commit().unwrap();
    engine
}

#[test]
fn sessions_start_at_their_dialects_default_isolation() {
    let engine = Engine::in_memory().unwrap();
    let oracle = engine.session(SessionConfig::oracle());
    assert_eq!(oracle.isolation_level(), IsolationLevel::ReadCommitted);
    let mysql = engine.session(SessionConfig::mysql());
    assert_eq!(mysql.isolation_level(), IsolationLevel::Snapshot);
}

#[test]
fn repeatable_reads_within_one_transaction() {
    let engine = setup();
    // Oracle mode: no autocommit, so both reads run in one transaction.
    let mut reader = engine.session(SessionConfig::oracle());
    reader
        .execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1"),
        10
    );

    // A concurrent writer commits a change.
    let mut writer = engine.session(SessionConfig::oracle());
    writer
        .execute("UPDATE iso SET v = 99 WHERE id = 1", &[])
        .unwrap();
    writer.commit().unwrap();

    // The open transaction still reads its original snapshot.
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1"),
        10
    );
    reader.commit().unwrap();

    // A fresh transaction sees the committed write.
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1"),
        99
    );
}

#[test]
fn read_your_writes_within_transaction() {
    let engine = setup();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("INSERT INTO iso VALUES (2, 20)", &[])
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM iso"), 2);
    assert_eq!(
        count(&mut session, "SELECT v FROM iso WHERE id = 2"),
        20
    );
    session.rollback().unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM iso"), 1);
}

#[test]
fn same_key_write_conflict_aborts_later_commit() {
    let engine = setup();
    let mut first = engine.session(SessionConfig::oracle());
    first
        .execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();
    let mut second = engine.session(SessionConfig::oracle());
    second
        .execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();

    // Both transactions begin and write the same physical key.
    first
        .execute("UPDATE iso SET v = 100 WHERE id = 1", &[])
        .unwrap();
    second
        .execute("UPDATE iso SET v = 200 WHERE id = 1", &[])
        .unwrap();

    first.commit().unwrap();
    let outcome = second.commit();
    assert!(
        outcome.is_err(),
        "same-key conflict must abort the later commit"
    );

    // The winner's write is the only one visible.
    let mut check = engine.session(SessionConfig::oracle());
    assert_eq!(
        count(&mut check, "SELECT v FROM iso WHERE id = 1"),
        100
    );
}

#[test]
fn read_only_transactions_refuse_dml() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ro_t (id NUMBER)", &[])
        .unwrap();
    session.execute("SET TRANSACTION READ ONLY", &[]).unwrap();
    assert!(matches!(
        session.execute("INSERT INTO ro_t VALUES (1)", &[]),
        Err(trixdb_core::DbError::Oracle { code: 1456, .. })
    ));
    session.commit().unwrap();
    session.execute("INSERT INTO ro_t VALUES (1)", &[]).unwrap();
    session.commit().unwrap();
    // Supported transaction characteristics: READ WRITE and READ COMMITTED / SERIALIZABLE.
    for sql in [
        "SET TRANSACTION READ WRITE",
        "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(session.isolation_level(), IsolationLevel::ReadCommitted);
}
