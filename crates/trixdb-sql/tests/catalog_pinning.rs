//! C3 slice B2: transaction-pinned catalog visibility. A transaction pins
//! one immutable catalog cut at begin; concurrent DDL must never leak newer
//! object definitions into its reads, and lazily created interval partitions
//! must still be read-your-own-writes visible within the creating
//! transaction.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn count(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("not rows");
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn pinned_transaction_does_not_adopt_concurrent_index() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE pin_t (id INTEGER PRIMARY KEY, v INTEGER)",
            &[],
        )
        .await
        .unwrap();
    for i in 0..10 {
        setup
            .execute(
                "INSERT INTO pin_t VALUES (:1, :2)",
                &[Value::Int64(i), Value::Int64(i * 10)],
            )
            .await
            .unwrap();
    }
    setup.commit().await.unwrap();

    // A transaction that starts before CREATE INDEX must keep reading
    // correctly through its pinned definitions even after the DDL commits.
    let mut reader = engine.session(SessionConfig::oracle());
    assert_eq!(count(&mut reader, "SELECT COUNT(*) FROM pin_t").await, 10);

    let mut ddl = engine.session(SessionConfig::oracle());
    ddl.execute("CREATE INDEX pin_v ON pin_t(v)", &[])
        .await
        .unwrap();

    // Same-transaction reads stay correct regardless of access path.
    assert_eq!(count(&mut reader, "SELECT COUNT(*) FROM pin_t").await, 10);
    assert_eq!(
        count(&mut reader, "SELECT COUNT(*) FROM pin_t WHERE v = 50").await,
        1
    );
}

#[tokio::test]
async fn lazy_partition_insert_is_visible_within_its_own_transaction() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE lp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).await.unwrap();
    // Oracle mode: no autocommit, so the insert and the count share one
    // transaction. The insert lazily creates the interval partition in a
    // committed mini-transaction; the pin must still see the row.
    session
        .execute(
            "INSERT INTO lp VALUES (1, TIMESTAMP '2024-03-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM lp").await, 1);
    session
        .execute(
            "INSERT INTO lp VALUES (2, TIMESTAMP '2024-03-20 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM lp").await, 2);
    session.commit().await.unwrap();

    let mut other = engine.session(SessionConfig::oracle());
    assert_eq!(count(&mut other, "SELECT COUNT(*) FROM lp").await, 2);
}

#[tokio::test]
async fn dropped_partition_stays_visible_to_pinned_reader() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup.execute(
        "CREATE TABLE dp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).await.unwrap();
    setup
        .execute(
            "INSERT INTO dp VALUES (1, TIMESTAMP '2020-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    setup.commit().await.unwrap();

    // Reader pins membership including the old partition. Its snapshot
    // contains the row; dropping the partition underneath must not make the
    // pinned read path error or change membership mid-transaction.
    let mut reader = engine.session(SessionConfig::oracle());
    let before = count(&mut reader, "SELECT COUNT(*) FROM dp").await;
    assert_eq!(before, 1);

    assert_eq!(engine.run_retention_now().await.unwrap(), 1);

    // The pinned transaction keeps its consistent membership: the row is in
    // its snapshot and its partition membership is unchanged.
    assert_eq!(count(&mut reader, "SELECT COUNT(*) FROM dp").await, 1);

    // A new transaction sees the partition gone.
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(count(&mut fresh, "SELECT COUNT(*) FROM dp").await, 0);
}

#[tokio::test]
async fn reopened_engine_publishes_consistent_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pin.reopened");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE ro (id INTEGER PRIMARY KEY, v VARCHAR2(10))",
                &[],
            )
            .await
            .unwrap();
        session
            .execute("INSERT INTO ro VALUES (1, 'a')", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        drop(engine);
    }
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM ro").await, 1);
}
