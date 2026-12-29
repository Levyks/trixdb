#![cfg(feature = "tns")]
use oracle_thin::{
    Config as OracleConfig, Connection as OracleConnection, Lob, OracleType, Value as OracleValue,
};
#[path = "support/facade.rs"]
mod facade;

fn config(port: u16) -> OracleConfig {
    OracleConfig::new(
        "127.0.0.1",
        port,
        "TRIXDB",
        facade::accounts::DEVELOPER,
        facade::accounts::DEVELOPER_PASSWORD,
    )
}

async fn connect(port: u16) -> OracleConnection {
    let mut last = None;
    for _ in 0..40 {
        match OracleConnection::connect_with(config(port)).await {
            Ok(conn) => return conn,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
    panic!("oracle-thin could not connect: {:?}", last);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_connects_and_executes_over_tns() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();

    let conn = connect(port).await;
    let result = conn.query("SELECT 1 FROM DUAL", ()).await.unwrap();
    assert_eq!(result.len(), 1);
    // Describe metadata must expose a true Oracle NUMBER.
    assert_eq!(result[0].columns()[0].oracle_type, OracleType::Number);
    assert_eq!(result[0].columns()[0].precision, 38);
    assert_eq!(result[0].columns()[0].scale, 0);
    assert_eq!(result[0].get::<i64>(0).unwrap(), 1);

    conn.execute(
        "CREATE TABLE wire_people (id NUMBER PRIMARY KEY, name VARCHAR2(100))",
        (),
    )
    .await
    .unwrap();
    conn.execute("INSERT INTO wire_people VALUES (:1, :2)", (1, "network"))
        .await
        .unwrap();
    conn.commit().await.unwrap();

    let result = conn
        .query("SELECT name FROM wire_people WHERE id = :1", (1,))
        .await
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].get::<&str>(0).unwrap(), "network");

    conn.execute(
        "CREATE VIEW wire_people_view (person_id, person_name) AS SELECT id, name FROM wire_people",
        (),
    )
    .await
    .unwrap();
    let result = conn
        .query(
            "SELECT person_name FROM wire_people_view WHERE person_id = :1",
            (1,),
        )
        .await
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].get::<&str>(0).unwrap(), "network");
    conn.execute("DROP VIEW wire_people_view", ())
        .await
        .unwrap();

    conn.close().await.unwrap();
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_transaction_rollback_over_tns() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;

    conn.execute("CREATE TABLE txn_test (id NUMBER PRIMARY KEY)", ())
        .await
        .unwrap();
    conn.execute("INSERT INTO txn_test VALUES (1)", ())
        .await
        .unwrap();
    conn.rollback().await.unwrap();
    let result = conn
        .query("SELECT COUNT(*) FROM txn_test", ())
        .await
        .unwrap();
    assert_eq!(result[0].get::<i64>(0).unwrap(), 0);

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
    let result = conn.query("SELECT 1 FROM DUAL", ()).await.unwrap();
    assert_eq!(result.len(), 1);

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
    let outcome = conn.query("SELECT 1 FROM DUAL", ()).await;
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
    let result = conn.query("SELECT 1 FROM DUAL", ()).await.unwrap();
    assert_eq!(result.len(), 1);
    drop(conn);
    drop(listener);
    // Give the abort a moment to land, then a fresh connect must fail.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let outcome = OracleConnection::connect_with(config(port)).await;
    assert!(outcome.is_err(), "connect after handle drop must fail");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_many_rows_stream_across_fetch_batches() {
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
        (),
    )
    .await
    .unwrap();
    conn.execute("CREATE TABLE digits (x NUMBER)", ())
        .await
        .unwrap();
    for x in 0..10 {
        conn.execute(&format!("INSERT INTO digits VALUES ({x})"), ())
            .await
            .unwrap();
    }
    // Cross-join generator: 10×10×30 = 3000 rows in one insert-select.
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100, (a.x + b.x * 10 + c.x * 100) * 3 FROM digits a, digits b, digits c",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100 + 1000, (a.x + b.x * 10 + c.x * 100 + 1000) * 3 FROM digits a, digits b, digits c",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO big_fetch SELECT a.x + b.x * 10 + c.x * 100 + 2000, (a.x + b.x * 10 + c.x * 100 + 2000) * 3 FROM digits a, digits b, digits c",
        (),
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();

    // The first batch arrives with the execute, and each fetch is another
    // round trip into the same server-side streaming cursor.
    let select = "SELECT id, v FROM big_fetch ORDER BY id";
    let mut result = conn.execute(select, ()).await.unwrap();
    let mut all_rows = std::mem::take(&mut result.rows);
    let mut round_trips = 0usize;
    while result.has_more_rows {
        result = conn.fetch_more(&result, 100).await.unwrap();
        round_trips += 1;
        all_rows.append(&mut result.rows);
        assert!(round_trips < 100, "fetch loop must terminate");
    }
    assert!(
        round_trips >= 20,
        "3000 rows at 100 per fetch must span many round-trips, got {round_trips}"
    );
    let whole = conn.query(select, ()).await.unwrap();
    for rows in [all_rows, whole] {
        assert_eq!(rows.len(), 3000, "every row streams exactly once");
        for (i, row) in (0i64..).zip(&rows) {
            assert_eq!(row.get::<i64>(0).unwrap(), i, "row {i} id");
            assert_eq!(row.get::<i64>(1).unwrap(), i * 3, "row {i} v");
        }
    }

    conn.close().await.unwrap();
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_abandoned_cursor_then_successful_query() {
    // A cursor abandoned mid-stream (client drops the result early) must
    // release server resources without poisoning the session: a subsequent
    // query on the same connection succeeds.
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = connect(port).await;

    conn.execute("CREATE TABLE abandon_t (id NUMBER PRIMARY KEY)", ())
        .await
        .unwrap();
    conn.execute("CREATE TABLE digits (x NUMBER)", ())
        .await
        .unwrap();
    for x in 0..10 {
        conn.execute(&format!("INSERT INTO digits VALUES ({x})"), ())
            .await
            .unwrap();
    }
    // 10×10×10 = 1000 rows via one insert-select; the test only needs a
    // result larger than one fetch batch.
    conn.execute(
        "INSERT INTO abandon_t SELECT a.x + b.x * 10 + c.x * 100 FROM digits a, digits b, digits c",
        (),
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();

    // Open a streaming query and consume only part of it — the cursor
    // drops with rows outstanding.
    {
        let mut rows = conn
            .rows("SELECT id FROM abandon_t ORDER BY id", ())
            .await
            .unwrap();
        assert!(rows.next().await.unwrap().is_some());
        // `rows` drops here mid-stream, abandoning the server cursor.
    }

    // The session must remain fully usable.
    let result = conn
        .query("SELECT COUNT(*) FROM abandon_t", ())
        .await
        .unwrap();
    assert_eq!(result[0].get::<i64>(0).unwrap(), 1000);
    let result = conn.query("SELECT 1 FROM DUAL", ()).await.unwrap();
    assert_eq!(result[0].get::<i64>(0).unwrap(), 1);

    conn.close().await.unwrap();
    listener.stop().await;
}

/// Declared CLOB and BLOB columns arrive as locators and are read through the
/// LOB RPC (G20.B).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_reads_lobs_through_locators_in_chunks() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE docs (id NUMBER PRIMARY KEY, c CLOB, b BLOB)",
        (),
    )
    .await
    .unwrap();
    let text = "abc\u{e9}".repeat(1000);
    for id in 1..=3 {
        conn.execute(
            "INSERT INTO docs VALUES (:1, :2, HEXTORAW('000100'))",
            (id, text.as_str()),
        )
        .await
        .unwrap();
    }
    conn.commit().await.unwrap();

    let result = conn
        .query("SELECT c, b FROM docs ORDER BY id", ())
        .await
        .unwrap();
    assert_eq!(result[0].columns()[0].oracle_type, OracleType::Clob);
    assert_eq!(result[0].columns()[1].oracle_type, OracleType::Blob);
    let clob: Lob = result[0].get(0).unwrap();
    assert_eq!(clob.size(), Some(4000));
    let OracleValue::String(read) = conn.read_lob(&clob).await.unwrap() else {
        panic!("CLOB text");
    };
    assert_eq!(read, text);
    let blob: Lob = result[0].get(1).unwrap();
    let OracleValue::Bytes(bytes) = conn.read_lob(&blob).await.unwrap() else {
        panic!("BLOB bytes");
    };
    assert_eq!(bytes, [0, 1, 0]);

    // The same contents, asked for along with the rows.
    let config = config(listener.local_addr().port()).inline_lobs(true);
    let conn = OracleConnection::connect_with(config).await.unwrap();
    let rows = conn
        .query("SELECT c, b FROM docs ORDER BY id", ())
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.get::<&str>(0).unwrap(), text);
        assert_eq!(row.get::<&[u8]>(1).unwrap(), [0, 1, 0]);
    }
}

/// One connection re-executes the same texts around DDL: the adapter's
/// per-statement routing, its cached column description and the session's
/// typed handle must all follow the new table shape, not replay the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_repeated_statements_follow_ddl() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE ddl_shape (id NUMBER PRIMARY KEY, a VARCHAR2(10))",
        (),
    )
    .await
    .unwrap();
    conn.execute("INSERT INTO ddl_shape VALUES (1, 'one')", ())
        .await
        .unwrap();
    let select = "SELECT * FROM ddl_shape WHERE id = :1";
    for _ in 0..3 {
        let result = conn.query(select, (1,)).await.unwrap();
        assert_eq!(result[0].columns().len(), 2);
        assert_eq!(result.len(), 1);
    }
    conn.execute("ALTER TABLE ddl_shape ADD (b NUMBER DEFAULT 5)", ())
        .await
        .unwrap();
    let result = conn.query(select, (1,)).await.unwrap();
    let names: Vec<_> = result[0]
        .columns()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["ID", "A", "B"]);
    assert_eq!(result[0].columns()[2].oracle_type, OracleType::Number);
    assert_eq!(result[0].get::<i64>(2).unwrap(), 5);
    conn.execute("DROP TABLE ddl_shape", ()).await.unwrap();
    conn.execute(
        "CREATE TABLE ddl_shape (id NUMBER PRIMARY KEY, a NUMBER)",
        (),
    )
    .await
    .unwrap();
    conn.execute("INSERT INTO ddl_shape VALUES (1, 42)", ())
        .await
        .unwrap();
    let result = conn.query(select, (1,)).await.unwrap();
    assert_eq!(result[0].columns().len(), 2);
    assert_eq!(result[0].columns()[1].oracle_type, OracleType::Number);
    assert_eq!(result[0].get::<i64>(1).unwrap(), 42);
}

/// Statements that differ only in their literals share one analysis on a
/// connection, never one result: each spelling reads and writes its own
/// values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_literal_spellings_keep_their_own_values() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE lit_shape (id NUMBER PRIMARY KEY, v NUMBER)",
        (),
    )
    .await
    .unwrap();
    for id in 1..=5 {
        conn.execute(
            &format!("INSERT INTO lit_shape VALUES ({id}, {})", id * 10),
            (),
        )
        .await
        .unwrap();
    }
    for id in [3, 1, 5, 3] {
        let result = conn
            .query(&format!("SELECT v FROM lit_shape WHERE id = {id}"), ())
            .await
            .unwrap();
        assert_eq!(result[0].get::<i64>(0).unwrap(), id * 10);
    }
    conn.execute("UPDATE lit_shape SET v = 99 WHERE id = 2", ())
        .await
        .unwrap();
    let result = conn
        .query("SELECT id FROM lit_shape WHERE v = 99", ())
        .await
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].get::<i64>(0).unwrap(), 2);
}

/// A connection that fetches again and again stays in step with the
/// listener's packet guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_fetches_keep_the_packet_guard_in_step() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE exact_batch (id NUMBER PRIMARY KEY, name VARCHAR2(24), v NUMBER)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO exact_batch SELECT LEVEL, 'item ' || LEVEL, LEVEL * 3 FROM DUAL CONNECT BY LEVEL <= 2000",
        (),
    )
    .await
    .unwrap();
    for run in 0..10 {
        let first = run * 150 + 1;
        let mut result = conn
            .execute(
                "SELECT id, name, v FROM exact_batch WHERE id BETWEEN :1 AND :2",
                (first, first + 299),
            )
            .await
            .unwrap_or_else(|e| panic!("run {run}: {e}"));
        let mut rows = std::mem::take(&mut result.rows);
        while result.has_more_rows {
            result = conn
                .fetch_more(&result, 100)
                .await
                .unwrap_or_else(|e| panic!("run {run} fetch: {e}"));
            rows.append(&mut result.rows);
        }
        assert_eq!(rows.len(), 300, "run {run}");
    }
}

/// Results that the client leaves, and more statements than a session may
/// have open: the listener closes what the client says it is done with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_reads_results_in_turns_and_runs_many_statements() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    let numbers = "SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= ";
    let mut first = conn.rows(&format!("{numbers}50000"), ()).await.unwrap();
    let mut second = conn.rows(&format!("{numbers}40000"), ()).await.unwrap();
    for expected in 1..=40_000 {
        for rows in [&mut first, &mut second] {
            let row = rows.next().await.unwrap().unwrap();
            assert_eq!(row.get::<i64>(0).unwrap(), expected);
        }
    }
    assert!(second.next().await.unwrap().is_none());
    drop((first, second));
    for id in 0..400 {
        let row = conn
            .query_one(&format!("SELECT {id}, :1 FROM DUAL"), (id * 2,))
            .await
            .unwrap();
        assert_eq!(row.read::<(i64, i64)>().unwrap(), (id, id * 2));
        let mut left = conn
            .rows(&format!("{numbers}{}", id + 500), ())
            .await
            .unwrap();
        assert!(left.next().await.unwrap().is_some());
    }
}

/// A batch, `RETURNING`, and a block with places to fill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_batches_and_output_values() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    conn.execute(
        "CREATE TABLE batch_t (id NUMBER PRIMARY KEY, name VARCHAR2(40))",
        (),
    )
    .await
    .unwrap();
    let rows = (0..1000i64).map(|id| (id, format!("name {id}")));
    let sent = conn
        .execute_batch("INSERT INTO batch_t VALUES (:1, :2)", rows)
        .await
        .unwrap();
    assert_eq!(sent.rows_affected, 1000);
    conn.commit().await.unwrap();
    let count = conn
        .query_one("SELECT COUNT(*), MAX(id) FROM batch_t", ())
        .await
        .unwrap();
    assert_eq!(count.read::<(i64, i64)>().unwrap(), (1000, 999));

    let updated = conn
        .execute(
            "UPDATE batch_t SET name = 'new' WHERE id = :1 RETURNING id INTO :2",
            (7, OracleValue::out(OracleType::Number)),
        )
        .await
        .unwrap();
    assert_eq!(updated.rows_affected, 1);
    assert_eq!(updated.output::<i64>(0).unwrap(), 7);

    let block = conn
        .execute(
            "BEGIN :1 := :2 * 2; END;",
            (OracleValue::out(OracleType::Number), 21),
        )
        .await
        .unwrap();
    assert_eq!(block.output::<i64>(0).unwrap(), 42);
}

/// The dictionary has `LONG` columns, which carry more than their value, in
/// the first rows and in the ones that are fetched later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oracle_thin_reads_long_columns() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let conn = connect(listener.local_addr().port()).await;
    let partitions: Vec<String> = (1..=300)
        .map(|p| format!("PARTITION p{p:03} VALUES LESS THAN ({p})"))
        .collect();
    conn.execute(
        &format!(
            "CREATE TABLE part_high (id NUMBER) PARTITION BY RANGE (id) ({})",
            partitions.join(", ")
        ),
        (),
    )
    .await
    .unwrap();
    let select = "SELECT high_value, partition_position FROM user_tab_partitions \
                  WHERE table_name = 'PART_HIGH' ORDER BY partition_position";
    let mut result = conn.execute(select, ()).await.unwrap();
    assert_eq!(result.columns[0].oracle_type, OracleType::Long);
    let mut rows = std::mem::take(&mut result.rows);
    while result.has_more_rows {
        result = conn.fetch_more(&result, 50).await.unwrap();
        rows.append(&mut result.rows);
    }
    assert_eq!(rows.len(), 300);
    for (p, row) in (1i64..).zip(&rows) {
        assert_eq!(row.read::<(String, i64)>().unwrap(), (p.to_string(), p));
    }
}
