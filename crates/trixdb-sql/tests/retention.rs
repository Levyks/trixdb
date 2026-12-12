use trixdb_sql::catalog::scan_partitions;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::test]
async fn retention_drops_expired_partition_metadata() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(100)) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
             RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO events VALUES (1, TIMESTAMP '2020-01-15 12:00:00', 'old')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    let table = engine
        .catalog()
        .tables()
        .into_iter()
        .find(|table| table.name == "EVENTS")
        .expect("events table");
    let txn = engine.storage().begin().unwrap();
    assert_eq!(scan_partitions(&txn, table.id).unwrap().len(), 1);
    txn.rollback();

    assert_eq!(engine.run_retention_now().await.unwrap(), 1);

    let txn = engine.storage().begin().unwrap();
    assert!(scan_partitions(&txn, table.id).unwrap().is_empty());
    txn.rollback();
}
