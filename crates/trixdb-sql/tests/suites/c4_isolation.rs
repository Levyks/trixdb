//! C4.3 isolation-level contract: the engine exposes exactly one model â€”
//! snapshot isolation â€” through an explicit session accessor. These tests
//! pin the documented guarantees: repeatable reads, read-your-writes, and
//! same-key write conflicts, plus rejection of unsupported isolation
//! requests.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, IsolationLevel, SessionConfig};

async fn count(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("not rows: {sql}");
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("{other:?}"),
    }
}

async fn setup() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE iso (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO iso VALUES (1, 10)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    engine
}

#[tokio::test]
async fn session_reports_snapshot_isolation() {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::oracle());
    assert_eq!(session.isolation_level(), IsolationLevel::Snapshot);
}

#[tokio::test]
async fn repeatable_reads_within_one_transaction() {
    let engine = setup().await;
    // Oracle mode: no autocommit, so both reads run in one transaction.
    let mut reader = engine.session(SessionConfig::oracle());
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1").await,
        10
    );

    // A concurrent writer commits a change.
    let mut writer = engine.session(SessionConfig::oracle());
    writer
        .execute("UPDATE iso SET v = 99 WHERE id = 1", &[])
        .await
        .unwrap();
    writer.commit().await.unwrap();

    // The open transaction still reads its original snapshot.
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1").await,
        10
    );
    reader.commit().await.unwrap();

    // A fresh transaction sees the committed write.
    assert_eq!(
        count(&mut reader, "SELECT v FROM iso WHERE id = 1").await,
        99
    );
}

#[tokio::test]
async fn read_your_writes_within_transaction() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("INSERT INTO iso VALUES (2, 20)", &[])
        .await
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM iso").await, 2);
    assert_eq!(
        count(&mut session, "SELECT v FROM iso WHERE id = 2").await,
        20
    );
    session.rollback().await.unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM iso").await, 1);
}

#[tokio::test]
async fn same_key_write_conflict_aborts_later_commit() {
    let engine = setup().await;
    let mut first = engine.session(SessionConfig::oracle());
    let mut second = engine.session(SessionConfig::oracle());

    // Both transactions begin and write the same physical key.
    first
        .execute("UPDATE iso SET v = 100 WHERE id = 1", &[])
        .await
        .unwrap();
    second
        .execute("UPDATE iso SET v = 200 WHERE id = 1", &[])
        .await
        .unwrap();

    first.commit().await.unwrap();
    let outcome = second.commit().await;
    assert!(
        outcome.is_err(),
        "same-key conflict must abort the later commit"
    );

    // The winner's write is the only one visible.
    let mut check = engine.session(SessionConfig::oracle());
    assert_eq!(
        count(&mut check, "SELECT v FROM iso WHERE id = 1").await,
        100
    );
}

#[tokio::test]
async fn unsupported_isolation_requests_are_rejected() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
        "SET TRANSACTION READ ONLY",
    ] {
        assert!(
            session.execute(sql, &[]).await.is_err(),
            "{sql} must be rejected"
        );
    }
    // The one acceptable form: default read-write access mode.
    session
        .execute("SET TRANSACTION READ WRITE", &[])
        .await
        .unwrap();
}
