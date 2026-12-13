#![cfg(feature = "tns")]
use oracle_rs::{
    Config as OracleConfig, Connection as OracleConnection, OracleType, Value as OracleValue,
};
use trixdb::Database;

fn row_i64(row: &oracle_rs::Row, index: usize) -> Option<i64> {
    match row.get(index)? {
        OracleValue::Integer(value) => Some(*value),
        OracleValue::Number(value) => value.to_i64().ok(),
        // oracle-rs' row-data parser exposes NUMBER wire values as strings even
        // when describe metadata is correct; parse that representation here.
        OracleValue::String(value) => value.parse().ok(),
        _ => None,
    }
}

async fn connect(port: u16) -> OracleConnection {
    let mut last = None;
    for _ in 0..40 {
        match OracleConnection::connect_with_config(OracleConfig::new(
            "127.0.0.1",
            port,
            "TRIXDB",
            "scott",
            "trixdb",
        ))
        .await
        {
            Ok(conn) => return conn,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
    panic!("oracle-rs could not connect: {:?}", last);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_connects_and_executes_over_tns() {
    let db = Database::in_memory().unwrap();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();

    let conn = connect(port).await;
    let result = conn.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
    assert_eq!(result.rows.len(), 1);
    // Describe metadata must expose a true Oracle NUMBER. oracle-rs' row-data
    // path intentionally materializes NUMBER as its decimal string form, so
    // `row_i64` above performs the client-side conversion after this metadata
    // assertion proves the wire type was not VARCHAR.
    assert_eq!(result.columns[0].oracle_type, OracleType::Number);
    assert_eq!(result.columns[0].precision, 38);
    assert_eq!(result.columns[0].scale, 0);
    assert_eq!(row_i64(&result.rows[0], 0), Some(1));

    conn.execute(
        "CREATE TABLE wire_people (id NUMBER PRIMARY KEY, name VARCHAR2(100))",
        &[],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO wire_people VALUES (:1, :2)",
        &[
            OracleValue::Integer(1),
            OracleValue::String("network".into()),
        ],
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();

    let result = conn
        .query(
            "SELECT name FROM wire_people WHERE id = :1",
            &[OracleValue::Integer(1)],
        )
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].get_string(0), Some("network"));

    conn.execute(
        "CREATE VIEW wire_people_view (person_id, person_name) AS SELECT id, name FROM wire_people",
        &[],
    )
    .await
    .unwrap();
    let result = conn
        .query(
            "SELECT person_name FROM wire_people_view WHERE person_id = :1",
            &[OracleValue::Integer(1)],
        )
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].get_string(0), Some("network"));
    conn.execute("DROP VIEW wire_people_view", &[])
        .await
        .unwrap();

    conn.close().await.unwrap();
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_transaction_rollback_over_tns() {
    let db = Database::in_memory().unwrap();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;

    conn.execute("CREATE TABLE txn_test (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    conn.execute("INSERT INTO txn_test VALUES (1)", &[])
        .await
        .unwrap();
    conn.rollback().await.unwrap();
    let result = conn
        .query("SELECT COUNT(*) FROM txn_test", &[])
        .await
        .unwrap();
    assert_eq!(row_i64(&result.rows[0], 0), Some(0));

    conn.close().await.unwrap();
    listener.stop().await;
}

/// W1 regression: the historical `stop` aborted only the accept task — an
/// already-connected client could still run queries after stop returned.
/// Shutdown must end every session: a query on the pre-shutdown connection
/// fails, and the report accounts for the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_live_sessions_and_reports() {
    use std::time::Duration;
    let db = Database::in_memory().unwrap();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();

    let conn = connect(port).await;
    let result = conn.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
    assert_eq!(result.rows.len(), 1);

    let report = listener.shutdown(Duration::from_millis(500)).await.unwrap();
    assert_eq!(report.accepted, 1, "exactly one client connected: {report}");
    assert_eq!(
        report.drained + report.cancelled,
        1,
        "the session must be accounted for: {report}"
    );
    assert_eq!(
        report.timed_out, 0,
        "nothing may outlive the abort wait: {report}"
    );

    // The pre-shutdown connection is dead: the server end is gone, so any
    // further use must fail rather than silently execute.
    let outcome = conn.query("SELECT 1 FROM DUAL", &[]).await;
    assert!(
        outcome.is_err(),
        "query after shutdown must fail, got {outcome:?}"
    );
}

/// W1 regression: dropping the handle without an explicit shutdown still
/// stops the listener — connecting afterwards must fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_handle_stops_listener() {
    let db = Database::in_memory().unwrap();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;
    let result = conn.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
    assert_eq!(result.rows.len(), 1);
    drop(conn);
    drop(listener);
    // Give the abort a moment to land, then a fresh connect must fail.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let outcome = OracleConnection::connect_with_config(OracleConfig::new(
        "127.0.0.1",
        port,
        "TRIXDB",
        "scott",
        "trixdb",
    ))
    .await;
    assert!(outcome.is_err(), "connect after handle drop must fail");
}
