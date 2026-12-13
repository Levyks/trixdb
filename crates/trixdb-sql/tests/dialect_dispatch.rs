//! D3.2 dialect dispatch: Oracle preprocessing never shapes MySQL statements,
//! ROWNUM is Oracle-only, WHERE applies exactly once in both modes, and the
//! Oracle dictionary does not resolve in MySQL sessions.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

async fn fixture(engine: &Engine, config: SessionConfig) -> trixdb_sql::Session {
    let mut session = engine.session(config);
    session
        .execute("CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 10)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (2, 20)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    session
}

#[tokio::test]
async fn no_from_where_false_returns_no_rows_in_both_modes() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        let result = rows(&mut session, "SELECT 7 WHERE 1=0").await;
        assert!(
            result.is_empty(),
            "WHERE 1=0 must filter the single constant row"
        );
        let positive = rows(&mut session, "SELECT 7 WHERE 1=1").await;
        assert_eq!(positive, vec![vec![Value::Int64(7)]]);
    }
}

#[tokio::test]
async fn where_filters_exactly_once_in_both_modes() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine, SessionConfig::oracle()).await;
    // Both dialects query the same shared objects under the one policy.
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT id FROM items WHERE id=2").await;
    assert_eq!(result, vec![vec![Value::Int64(2)]]);
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(&mut mysql, "SELECT id FROM items WHERE id=2").await;
    assert_eq!(result, vec![vec![Value::Int64(2)]]);
}

#[tokio::test]
async fn rownum_is_oracle_only() {
    let engine = Engine::in_memory().unwrap();
    {
        fixture(&engine, SessionConfig::oracle()).await;
        let mut oracle = engine.session(SessionConfig::oracle());
        let result = rows(&mut oracle, "SELECT ROWNUM, id FROM items ORDER BY id").await;
        assert_eq!(
            result,
            vec![
                vec![Value::Int64(1), Value::Int64(1)],
                vec![Value::Int64(2), Value::Int64(2)]
            ],
            "Oracle numbers rows"
        );
    }
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = mysql.execute("SELECT ROWNUM FROM items", &[]).await;
    assert!(result.is_err(), "ROWNUM must not resolve in MySQL mode");
}

#[tokio::test]
async fn oracle_dictionary_hidden_from_mysql() {
    let engine = Engine::in_memory().unwrap();
    {
        fixture(&engine, SessionConfig::oracle()).await;
        let mut oracle = engine.session(SessionConfig::oracle());
        // Oracle dictionary resolves in Oracle sessions.
        let result = oracle
            .execute("SELECT COUNT(*) FROM USER_TABLES", &[])
            .await;
        assert!(result.is_ok(), "USER_TABLES resolves in Oracle mode");
    }
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = mysql.execute("SELECT COUNT(*) FROM USER_TABLES", &[]).await;
    assert!(
        result.is_err(),
        "Oracle dictionary must not resolve in MySQL mode"
    );
}

#[tokio::test]
async fn oracle_sequence_syntax_rejected_in_mysql() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let create = mysql.execute("CREATE SEQUENCE s START WITH 1", &[]).await;
    assert!(create.is_err(), "CREATE SEQUENCE is Oracle-only");
}

#[tokio::test]
async fn oracle_partition_syntax_not_preprocessed_in_mysql() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    // Oracle interval partition syntax must not silently parse through the
    // Oracle extraction path in a MySQL session.
    let result = mysql
        .execute(
            "CREATE TABLE ip(id INTEGER, ts TIMESTAMP) PARTITION BY RANGE (ts) INTERVAL (numtodsinterval(1,'DAY')) (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2024-01-01 00:00:00'))",
            &[],
        )
        .await;
    assert!(
        result.is_err(),
        "Oracle partition DDL must fail in MySQL mode"
    );
}
