//! MySQL procedure calls use session variables for OUT parameters.
#![cfg(feature = "mysql")]
use mysql_async::prelude::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_large_values_update_and_null() {
    let db = trixdb::Database::in_memory().unwrap();
    {
        let mut owner = db.session().unwrap();
        owner
            .execute("CREATE USER scott IDENTIFIED BY \"fixture-scott-pw\"", &[])
            .unwrap();
        owner.execute("GRANT DBA TO scott", &[]).unwrap();
    }
    let listener = db.serve_mysql("127.0.0.1:0").await.unwrap();
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(listener.local_addr().port())
        .user(Some("scott"))
        .pass(Some("fixture-scott-pw"))
        .db_name(Some("scott"));
    let mut c = mysql_async::Conn::new(opts).await.unwrap();
    c.query_drop("CREATE TABLE lob_items (id INT PRIMARY KEY, c LONGTEXT, b LONGBLOB)")
        .await
        .unwrap();
    let text = "a日😀".repeat(20000);
    let bytes: Vec<u8> = (0..100000).map(|i| (i * 31) as u8).collect();
    c.exec_drop("INSERT INTO lob_items VALUES (?, ?, ?)", (1, &text, &bytes))
        .await
        .unwrap();
    let row: Option<(String, Vec<u8>)> = c
        .exec_first("SELECT c,b FROM lob_items WHERE id=?", (1,))
        .await
        .unwrap();
    assert_eq!(row, Some((text.clone(), bytes.clone())));
    c.exec_drop(
        "UPDATE lob_items SET c=?, b=? WHERE id=?",
        (&text, &bytes, 1),
    )
    .await
    .unwrap();
    c.exec_drop(
        "UPDATE lob_items SET c=?, b=? WHERE id=?",
        (None::<String>, None::<Vec<u8>>, 1),
    )
    .await
    .unwrap();
    let row: Option<(Option<String>, Option<Vec<u8>>)> = c
        .query_first("SELECT c,b FROM lob_items WHERE id=1")
        .await
        .unwrap();
    assert_eq!(row, Some((None, None)));
    c.disconnect().await.unwrap();
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn procedure_outputs_and_rollback() {
    let db = trixdb::Database::in_memory().unwrap();
    {
        let mut owner = db.session().unwrap();
        owner
            .execute("CREATE USER scott IDENTIFIED BY \"fixture-scott-pw\"", &[])
            .unwrap();
        owner.execute("GRANT DBA TO scott", &[]).unwrap();
    }
    let listener = db.serve_mysql("127.0.0.1:0").await.unwrap();
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(listener.local_addr().port())
        .user(Some("scott"))
        .pass(Some("fixture-scott-pw"))
        .db_name(Some("scott"));
    let mut c = mysql_async::Conn::new(opts).await.unwrap();
    for sql in [
        "CREATE TABLE proc_items (id INT PRIMARY KEY, v INT)",
        "CREATE PROCEDURE put_item(IN p_id INT, IN p_v INT, OUT p_result INT) BEGIN INSERT INTO proc_items VALUES (p_id, p_v); SET p_result = p_v + 1; END",
        "START TRANSACTION",
        "CALL put_item(1, 40, @result)",
    ] {
        c.query_drop(sql).await.unwrap();
    }
    let result: Option<i64> = c.query_first("SELECT @result").await.unwrap();
    assert_eq!(result, Some(41));
    c.query_drop("ROLLBACK").await.unwrap();
    let count: Option<i64> = c
        .query_first("SELECT COUNT(*) FROM proc_items")
        .await
        .unwrap();
    assert_eq!(count, Some(0));
    c.query_drop("CALL put_item(1, 40, @result)").await.unwrap();
    assert!(c.query_drop("CALL put_item(1, 40, @result)").await.is_err());
    c.query_drop("CALL put_item(2, 40, @result)").await.unwrap();
    let sum: Option<i64> = c
        .query_first("SELECT SUM(v) FROM proc_items")
        .await
        .unwrap();
    assert_eq!(sum, Some(80));
    c.disconnect().await.unwrap();
    listener.stop().await;
}
