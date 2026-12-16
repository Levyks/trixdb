#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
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

/// A prepared handle outlives DDL on the server side (unrun).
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

/// Warnings, status flags and both row counts reach the client (unrun, G20.C).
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
