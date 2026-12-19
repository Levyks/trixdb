#![cfg(feature = "tns")]
#[allow(unused_imports)]
use oracle_rs::{
    Config as OracleConfig, Connection as OracleConnection, OracleType, Value as OracleValue,
};
#[path = "support/facade.rs"]
mod facade;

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
            facade::accounts::DEVELOPER,
            facade::accounts::DEVELOPER_PASSWORD,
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
    let db = facade::developer_database();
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
    let db = facade::developer_database();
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
    let db = facade::developer_database();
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
    let db = facade::developer_database();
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
        facade::accounts::DEVELOPER,
        facade::accounts::DEVELOPER_PASSWORD,
    ))
    .await;
    assert!(outcome.is_err(), "connect after handle drop must fail");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_many_rows_stream_across_fetch_batches() {
    // P3.1.3 wire exploitation: a result far larger than one fetch batch
    // streams through protocol round-trips without server-side
    // materialization. Content correctness across batch boundaries is the
    // observable proof.
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;

    conn.execute(
        "CREATE TABLE big_fetch (id NUMBER PRIMARY KEY, v NUMBER)",
        &[],
    )
    .await
    .unwrap();
    conn.execute("CREATE TABLE digits (x NUMBER)", &[])
        .await
        .unwrap();
    for x in 0..10 {
        conn.execute(&format!("INSERT INTO digits VALUES ({x})"), &[])
            .await
            .unwrap();
    }
    // Cross-join generator: 10×10×30 = 3000 rows in one insert-select.
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100, (a.x + b.x * 10 + c.x * 100) * 3 FROM digits a, digits b, digits c",
        &[],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100 + 1000, (a.x + b.x * 10 + c.x * 100 + 1000) * 3 FROM digits a, digits b, digits c",
        &[],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100 + 2000, (a.x + b.x * 10 + c.x * 100 + 2000) * 3 FROM digits a, digits b, digits c",
        &[],
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();

    // Drain the cursor through explicit fetch round-trips: the first batch
    // arrives with the execute, each fetch_more is another protocol
    // round-trip into the same server-side streaming cursor.
    // oracle-rs 0.1.7 does not surface the continuation flag from its
    // execute-response parse (client limitation; the server framing is
    // proven byte-correct by the python-oracledb reference driver), so the
    // loop drives fetch_more manually and terminates on the empty final
    // batch instead of `has_more_rows`.
    let mut result = conn
        .query("SELECT id, v FROM big_fetch ORDER BY id", &[])
        .await
        .unwrap();
    let cursor_id = result.cursor_id;
    let columns = result.columns.clone();
    let mut all_rows = std::mem::take(&mut result.rows);
    let mut round_trips = 0usize;
    loop {
        result = conn.fetch_more(cursor_id, &columns, 100).await.unwrap();
        round_trips += 1;
        if result.rows.is_empty() {
            break;
        }
        all_rows.extend(result.rows.iter().cloned());
        assert!(round_trips < 100, "fetch loop must terminate");
    }
    assert!(
        round_trips >= 20,
        "3000 rows at 100 per fetch must span many round-trips, got {round_trips}"
    );
    assert_eq!(all_rows.len(), 3000, "every row streams exactly once");
    for (index, row) in all_rows.iter().enumerate() {
        let i = index as i64;
        assert_eq!(row_i64(row, 0), Some(i), "row {index} id");
        assert_eq!(row_i64(row, 1), Some(i * 3), "row {index} v");
    }

    conn.close().await.unwrap();
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_abandoned_cursor_then_successful_query() {
    // A cursor abandoned mid-stream (client drops the result early) must
    // release server resources without poisoning the session: a subsequent
    // query on the same connection succeeds.
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;

    conn.execute("CREATE TABLE abandon_t (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    conn.execute("CREATE TABLE digits (x NUMBER)", &[])
        .await
        .unwrap();
    for x in 0..10 {
        conn.execute(&format!("INSERT INTO digits VALUES ({x})"), &[])
            .await
            .unwrap();
    }
    // 10×10×10 = 1000 rows via one insert-select; the test only needs a
    // result larger than one fetch batch.
    conn.execute(
        "INSERT INTO abandon_t SELECT a.x + b.x * 10 + c.x * 100 FROM digits a, digits b, digits c",
        &[],
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();

    // Open a streaming query and consume only part of it — the cursor
    // drops with rows outstanding.
    {
        let result = conn
            .query("SELECT id FROM abandon_t ORDER BY id", &[])
            .await
            .unwrap();
        assert!(!result.rows.is_empty());
        // `result` drops here mid-stream, abandoning the server cursor.
    }

    // The session must remain fully usable.
    let result = conn
        .query("SELECT COUNT(*) FROM abandon_t", &[])
        .await
        .unwrap();
    assert_eq!(row_i64(&result.rows[0], 0), Some(1000));
    let result = conn.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
    assert_eq!(row_i64(&result.rows[0], 0), Some(1));

    conn.close().await.unwrap();
    listener.stop().await;
}

/// Declared CLOB and BLOB columns arrive as locators and are read through the
/// LOB RPC (G20.B).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_reads_lobs_through_locators_in_chunks() {
    use oracle_rs::types::{LobData, LobValue};
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE docs (id NUMBER PRIMARY KEY, c CLOB, b BLOB)",
        &[],
    )
    .await
    .unwrap();
    let text = "abc\u{e9}".repeat(1000);
    for id in 1..=3 {
        conn.execute(
            "INSERT INTO docs VALUES (:1, :2, HEXTORAW('000100'))",
            &[OracleValue::Integer(id), OracleValue::String(text.clone())],
        )
        .await
        .unwrap();
    }
    conn.commit().await.unwrap();

    let result = conn
        .query("SELECT c, b FROM docs ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(result.columns[0].oracle_type, OracleType::Clob);
    assert_eq!(result.columns[1].oracle_type, OracleType::Blob);
    let row = &result.rows[0];
    let Some(OracleValue::Lob(LobValue::Locator(clob))) = row.get(0) else {
        panic!("CLOB locator");
    };
    assert_eq!(clob.size(), 4000);
    let LobData::String(read) = conn.read_lob(clob).await.unwrap() else {
        panic!("CLOB text");
    };
    assert_eq!(read, text);
    let Some(OracleValue::Lob(LobValue::Locator(blob))) = row.get(1) else {
        panic!("BLOB locator");
    };
    let LobData::Bytes(bytes) = conn.read_lob(blob).await.unwrap() else {
        panic!("BLOB bytes");
    };
    assert_eq!(&bytes[..], &[0, 1, 0]);
}

/// One connection re-executes the same texts around DDL: the adapter's
/// per-statement routing, its cached column description and the session's
/// typed handle must all follow the new table shape, not replay the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_repeated_statements_follow_ddl() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE ddl_shape (id NUMBER PRIMARY KEY, a VARCHAR2(10))",
        &[],
    )
    .await
    .unwrap();
    conn.execute("INSERT INTO ddl_shape VALUES (1, 'one')", &[])
        .await
        .unwrap();
    let select = "SELECT * FROM ddl_shape WHERE id = :1";
    for _ in 0..3 {
        let result = conn
            .query(select, &[OracleValue::Integer(1)])
            .await
            .unwrap();
        assert_eq!(result.columns.len(), 2);
        assert_eq!(result.rows.len(), 1);
    }
    conn.execute("ALTER TABLE ddl_shape ADD (b NUMBER DEFAULT 5)", &[])
        .await
        .unwrap();
    let result = conn
        .query(select, &[OracleValue::Integer(1)])
        .await
        .unwrap();
    let names: Vec<_> = result.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["ID", "A", "B"]);
    assert_eq!(result.columns[2].oracle_type, OracleType::Number);
    assert_eq!(row_i64(&result.rows[0], 2), Some(5));
    conn.execute("DROP TABLE ddl_shape", &[]).await.unwrap();
    conn.execute(
        "CREATE TABLE ddl_shape (id NUMBER PRIMARY KEY, a NUMBER)",
        &[],
    )
    .await
    .unwrap();
    conn.execute("INSERT INTO ddl_shape VALUES (1, 42)", &[])
        .await
        .unwrap();
    let result = conn
        .query(select, &[OracleValue::Integer(1)])
        .await
        .unwrap();
    assert_eq!(result.columns.len(), 2);
    assert_eq!(result.columns[1].oracle_type, OracleType::Number);
    assert_eq!(row_i64(&result.rows[0], 1), Some(42));
}

/// Statements that differ only in their literals share one analysis on a
/// connection, never one result: each spelling reads and writes its own
/// values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_literal_spellings_keep_their_own_values() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE lit_shape (id NUMBER PRIMARY KEY, v NUMBER)",
        &[],
    )
    .await
    .unwrap();
    for id in 1..=5 {
        conn.execute(
            &format!("INSERT INTO lit_shape VALUES ({id}, {})", id * 10),
            &[],
        )
        .await
        .unwrap();
    }
    for id in [3, 1, 5, 3] {
        let result = conn
            .query(&format!("SELECT v FROM lit_shape WHERE id = {id}"), &[])
            .await
            .unwrap();
        assert_eq!(row_i64(&result.rows[0], 0), Some(id * 10));
    }
    conn.execute("UPDATE lit_shape SET v = 99 WHERE id = 2", &[])
        .await
        .unwrap();
    let result = conn
        .query("SELECT id FROM lit_shape WHERE v = 99", &[])
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(row_i64(&result.rows[0], 0), Some(2));
}

/// oracle-rs counts its fetch request two bytes short; tnswire reads the
/// request to its real end, and the listener's packet guard must follow it.
/// A guard that went by the declared length lost its place after a fetch and
/// closed the connection a few statements later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_rs_fetches_keep_the_packet_guard_in_step() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE exact_batch (id NUMBER PRIMARY KEY, name VARCHAR2(24), v NUMBER)",
        &[],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO exact_batch SELECT LEVEL, 'item ' || LEVEL, LEVEL * 3 FROM DUAL CONNECT BY LEVEL <= 2000",
        &[],
    )
    .await
    .unwrap();
    for run in 0..10 {
        let mut result = conn
            .query(
                "SELECT id, name, v FROM exact_batch WHERE id BETWEEN :1 AND :2",
                &[
                    OracleValue::Integer(run * 150 + 1),
                    OracleValue::Integer(run * 150 + 100),
                ],
            )
            .await
            .unwrap_or_else(|e| panic!("run {run}: {e}"));
        // oracle-rs does not surface the continuation flag: read past a full
        // first batch until an empty one, as the client must.
        let mut rows = result.rows.len();
        let (cursor_id, columns) = (result.cursor_id, std::mem::take(&mut result.columns));
        let mut last = rows;
        while last == 100 {
            result = conn
                .fetch_more(cursor_id, &columns, 100)
                .await
                .unwrap_or_else(|e| panic!("run {run} fetch: {e}"));
            last = result.rows.len();
            rows += last;
        }
        assert_eq!(rows, 100, "run {run}");
    }
}
