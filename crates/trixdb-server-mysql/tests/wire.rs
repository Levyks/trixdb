#[allow(unused_imports)]
use mysql_async::prelude::*;
use trixdb_server_mysql::{MysqlOptions, serve};
use trixdb_sql::{Engine, SessionConfig};

#[path = "../../trixdb/tests/support/accounts.rs"]
mod accounts;

/// A catalog-only listener's engine with the developer account provisioned
/// through a trusted embedded owner session.
fn provisioned_engine() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::oracle());
    accounts::provision_developer(&mut |sql| {
        owner
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    });
    engine
}

async fn connect(port: u16, password: &str) -> mysql_async::Result<mysql_async::Conn> {
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .user(Some(accounts::DEVELOPER))
        .pass(Some(password));
    mysql_async::Conn::new(opts).await
}

#[tokio::test]
async fn text_and_prepared_statements_round_trip() {
    let engine = provisioned_engine();
    let handle = serve(engine, "127.0.0.1:0", MysqlOptions::default())
        .await
        .unwrap();
    let port = handle.local_addr().port();

    assert!(
        connect(port, "wrong").await.is_err(),
        "a wrong password is refused"
    );
    let mut conn = connect(port, accounts::DEVELOPER_PASSWORD).await.unwrap();
    conn.query_drop("CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(20), score DOUBLE)")
        .await
        .unwrap();
    conn.query_drop("INSERT INTO t VALUES (1, 'ada', 1.5), (2, 'grace', NULL)")
        .await
        .unwrap();
    let rows: Vec<(i64, String, Option<f64>)> = conn
        .query("SELECT id, name, score FROM t ORDER BY id")
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![(1, "ada".into(), Some(1.5)), (2, "grace".into(), None)]
    );

    let found: Option<String> = conn
        .exec_first("SELECT name FROM t WHERE id = ?", (2,))
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some("grace"));
    conn.exec_drop("INSERT INTO t VALUES (?, ?, ?)", (3, "linus", 2.5))
        .await
        .unwrap();
    let count: Option<i64> = conn.query_first("SELECT COUNT(*) FROM t").await.unwrap();
    assert_eq!(count, Some(3));

    let error = conn.query_drop("SELECT * FROM missing").await.unwrap_err();
    assert!(error.to_string().contains("1146"), "{error}");
    drop(conn);
    handle.stop().await;
}

/// Many credit round trips, then a row past the hard cap: the result ends with
/// an error rather than a clean end, and the connection stays usable (G20.B).
#[tokio::test]
async fn small_batches_stream_every_row_and_an_oversized_row_is_an_error() {
    let engine = provisioned_engine();
    let options = MysqlOptions {
        fetch_rows: 3,
        max_batch_bytes: 1024,
        max_single_row_bytes: 1024,
        ..MysqlOptions::default()
    };
    let handle = serve(engine, "127.0.0.1:0", options).await.unwrap();
    let mut conn = connect(handle.local_addr().port(), accounts::DEVELOPER_PASSWORD)
        .await
        .unwrap();
    conn.query_drop("CREATE TABLE s (id INT PRIMARY KEY, body VARCHAR(4000))")
        .await
        .unwrap();
    for id in 0..50 {
        conn.query_drop(format!("INSERT INTO s VALUES ({id}, 'x')"))
            .await
            .unwrap();
    }
    let ids: Vec<i64> = conn.query("SELECT id FROM s ORDER BY id").await.unwrap();
    assert_eq!(ids, (0..50).collect::<Vec<i64>>());

    conn.query_drop(format!("INSERT INTO s VALUES (50, '{}')", "y".repeat(2000)))
        .await
        .unwrap();
    assert!(
        conn.query::<(i64, String), _>("SELECT id, body FROM s ORDER BY id")
            .await
            .is_err()
    );
    let one: Option<i64> = conn.query_first("SELECT COUNT(*) FROM s").await.unwrap();
    assert_eq!(one, Some(51));
    drop(conn);
    let report = handle.shutdown(std::time::Duration::from_secs(5)).await;
    assert_eq!(report.outstanding_workers, 0);
}

/// A prepared handle outlives DDL on the server side.
#[tokio::test]
async fn a_prepared_statement_survives_a_catalog_change() {
    let handle = serve(provisioned_engine(), "127.0.0.1:0", MysqlOptions::default())
        .await
        .unwrap();
    let mut conn = connect(handle.local_addr().port(), accounts::DEVELOPER_PASSWORD)
        .await
        .unwrap();
    conn.query_drop("CREATE TABLE p (id INT PRIMARY KEY)")
        .await
        .unwrap();
    conn.query_drop("INSERT INTO p VALUES (1)").await.unwrap();
    let statement = conn.prep("SELECT id FROM p WHERE id = ?").await.unwrap();
    let before: Option<i64> = conn.exec_first(&statement, (1,)).await.unwrap();
    assert_eq!(before, Some(1));
    conn.query_drop("CREATE TABLE unrelated (id INT)")
        .await
        .unwrap();
    let after: Option<i64> = conn.exec_first(&statement, (1,)).await.unwrap();
    assert_eq!(after, Some(1));
    drop(conn);
    handle.stop().await;
}

/// Warnings, status flags and both row counts reach the client (G20.C).
#[tokio::test]
async fn ok_packets_carry_warnings_and_matched_or_changed_rows() {
    let engine = provisioned_engine();
    let handle = serve(engine, "127.0.0.1:0", MysqlOptions::default())
        .await
        .unwrap();
    let port = handle.local_addr().port();
    let mut conn = connect(port, accounts::DEVELOPER_PASSWORD).await.unwrap();
    conn.query_drop("CREATE TABLE w (id INT PRIMARY KEY, v INT)")
        .await
        .unwrap();
    conn.query_drop("INSERT INTO w VALUES (1, 1)")
        .await
        .unwrap();
    conn.query_drop("INSERT IGNORE INTO w VALUES (1, 1)")
        .await
        .unwrap();
    assert_eq!(conn.get_warnings(), 1, "the skipped duplicate is a warning");
    conn.query_drop("UPDATE w SET v = 1").await.unwrap();
    assert_eq!(conn.affected_rows(), 0, "matched but unchanged");

    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .user(Some(accounts::DEVELOPER))
        .pass(Some(accounts::DEVELOPER_PASSWORD))
        .client_found_rows(true);
    let mut found = mysql_async::Conn::new(opts).await.unwrap();
    found.query_drop("UPDATE w SET v = 1").await.unwrap();
    assert_eq!(
        found.affected_rows(),
        1,
        "CLIENT_FOUND_ROWS reports matched"
    );
    found
        .query_drop("INSERT INTO w VALUES (1, 1) ON DUPLICATE KEY UPDATE v = 1")
        .await
        .unwrap();
    assert_eq!(
        found.affected_rows(),
        1,
        "an unchanged duplicate counts as found"
    );
    drop(conn);
    drop(found);
    handle.stop().await;
}

use trixdb_sql::EngineExt as _;

/// `COM_RESET_CONNECTION`, which a pool sends between two users of one
/// connection, against what MySQL 8.4 keeps and forgets.
#[tokio::test]
async fn a_reset_connection_forgets_all_but_its_id_user_and_database() {
    let engine = provisioned_engine();
    let handle = serve(engine, "127.0.0.1:0", MysqlOptions::default())
        .await
        .unwrap();
    let port = handle.local_addr().port();
    let mut conn = connect(port, accounts::DEVELOPER_PASSWORD).await.unwrap();
    let mut other = connect(port, accounts::DEVELOPER_PASSWORD).await.unwrap();
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, n INT)",
        "CREATE TABLE locked (id INT PRIMARY KEY)",
        "INSERT INTO t (n) VALUES (1)",
    ] {
        conn.query_drop(sql).await.unwrap();
    }
    const STATE: &str = "SELECT CONNECTION_ID(), CURRENT_USER(), DATABASE(), \
        @@character_set_client, @@collation_connection";
    type State = (u64, String, Option<String>, String, String);
    let opened: State = conn.query_first(STATE).await.unwrap().unwrap();
    let statement = conn.prep("SELECT n FROM t WHERE id = ?").await.unwrap();
    for sql in [
        "SET NAMES latin1",
        "SET @mine = 5",
        "SET SESSION sql_mode = ''",
        "SET SESSION time_zone = '+03:00'",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
        "CREATE TEMPORARY TABLE scratch (id INT)",
        "SELECT GET_LOCK('held', 0)",
        "SET autocommit = 0",
        "INSERT INTO t (n) VALUES (2)",
    ] {
        conn.query_drop(sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }

    assert!(conn.reset().await.unwrap());

    let state: State = conn.query_first(STATE).await.unwrap().unwrap();
    let (id, user, database, ..) = opened;
    let server = ("utf8mb4".into(), "utf8mb4_0900_ai_ci".into());
    assert_eq!(state, (id, user, database, server.0, server.1));
    let session: (Option<i64>, u64, i64, String, String) = conn
        .query_first(
            "SELECT @mine, LAST_INSERT_ID(), @@autocommit, @@time_zone, @@transaction_isolation",
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        session,
        (None, 0, 1, "SYSTEM".into(), "REPEATABLE-READ".into())
    );
    let modes: Option<String> = conn.query_first("SELECT @@sql_mode").await.unwrap();
    assert!(modes.unwrap().contains("STRICT_TRANS_TABLES"));
    let temporary = conn.query_drop("SELECT * FROM scratch").await.unwrap_err();
    assert!(temporary.to_string().contains("1146"), "{temporary}");
    let forgotten = conn.exec_drop(&statement, (1,)).await.unwrap_err();
    assert!(forgotten.to_string().contains("1243"), "{forgotten}");
    // The transaction was rolled back, and nobody waits for its locks.
    let free: Option<i64> = other
        .query_first("SELECT GET_LOCK('held', 0)")
        .await
        .unwrap();
    assert_eq!(free, Some(1));
    other
        .query_drop("INSERT INTO t (id, n) VALUES (2, 9)")
        .await
        .unwrap();
    let rows: Vec<(i64, i64)> = conn.query("SELECT id, n FROM t ORDER BY id").await.unwrap();
    assert_eq!(rows, [(1, 1), (2, 9)]);

    // Table locks go as well.
    conn.query_drop("LOCK TABLES locked WRITE").await.unwrap();
    assert!(conn.reset().await.unwrap());
    other
        .query_drop("INSERT INTO locked VALUES (1)")
        .await
        .unwrap();
    // What is prepared afterwards works.
    let again: Option<i64> = conn
        .exec_first("SELECT n FROM t WHERE id = ?", (2,))
        .await
        .unwrap();
    assert_eq!(again, Some(9));
    drop((conn, other));
    handle.stop().await;
}
