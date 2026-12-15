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
        owner.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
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
    let handle = serve(engine, "127.0.0.1:0", MysqlOptions::default()).await.unwrap();
    let port = handle.local_addr().port();

    assert!(connect(port, "wrong").await.is_err(), "a wrong password is refused");
    let mut conn = connect(port, accounts::DEVELOPER_PASSWORD).await.unwrap();
    conn.query_drop("CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(20), score DOUBLE)")
        .await
        .unwrap();
    conn.query_drop("INSERT INTO t VALUES (1, 'ada', 1.5), (2, 'grace', NULL)")
        .await
        .unwrap();
    let rows: Vec<(i64, String, Option<f64>)> =
        conn.query("SELECT id, name, score FROM t ORDER BY id").await.unwrap();
    assert_eq!(rows, vec![(1, "ada".into(), Some(1.5)), (2, "grace".into(), None)]);

    let found: Option<String> = conn.exec_first("SELECT name FROM t WHERE id = ?", (2,)).await.unwrap();
    assert_eq!(found.as_deref(), Some("grace"));
    conn.exec_drop("INSERT INTO t VALUES (?, ?, ?)", (3, "linus", 2.5)).await.unwrap();
    let count: Option<i64> = conn.query_first("SELECT COUNT(*) FROM t").await.unwrap();
    assert_eq!(count, Some(3));

    let error = conn.query_drop("SELECT * FROM missing").await.unwrap_err();
    assert!(error.to_string().contains("1146"), "{error}");
    drop(conn);
    handle.stop().await;
}
