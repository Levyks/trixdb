//! D3.5 persisted creation context: stored expressions â€” view query text and
//! column defaults â€” re-parse and re-bind under the dialect, schema and
//! empty-string policy captured at DDL time, never the caller's language.
//! Behavior therefore cannot shift when the same object is used from a
//! session in the other dialect, including across close/reopen.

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

#[tokio::test]
async fn oracle_view_keeps_oracle_builtins_when_queried_from_mysql() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE ovc(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    oracle
        .execute("INSERT INTO ovc VALUES (1, NULL)", &[])
        .await
        .unwrap();
    // NVL is Oracle-only; the view definition is stored Oracle SQL.
    oracle
        .execute(
            "CREATE VIEW ov_oracle AS SELECT id, NVL(v, 7) AS fixed FROM ovc",
            &[],
        )
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // A MySQL session cannot even parse NVL itself...
    let mut mysql = engine.session(SessionConfig::mysql());
    let direct = mysql.execute("SELECT NVL(1, 2)", &[]).await;
    assert!(direct.is_err(), "mysql must reject NVL directly");
    // ...but querying the view works, because the stored text rebinds under
    // the view's own Oracle creation context.
    let result = rows(&mut mysql, "SELECT id, fixed FROM ov_oracle").await;
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(7)]]);

    // And the Oracle session sees the same outcome.
    let result = rows(&mut oracle, "SELECT id, fixed FROM ov_oracle").await;
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(7)]]);
}

#[tokio::test]
async fn mysql_view_keeps_mysql_builtins_when_queried_from_oracle() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE mvf(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    mysql
        .execute("INSERT INTO mvf VALUES (1, NULL)", &[])
        .await
        .unwrap();
    mysql
        .execute(
            "CREATE VIEW vm_mysql AS SELECT id, IFNULL(v, 9) AS fixed FROM mvf",
            &[],
        )
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    let mut oracle = engine.session(SessionConfig::oracle());
    let direct = oracle.execute("SELECT IFNULL(1, 2) FROM dual", &[]).await;
    assert!(direct.is_err(), "oracle must reject IFNULL directly");
    let result = rows(&mut oracle, "SELECT id, fixed FROM vm_mysql").await;
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(9)]]);
}

#[tokio::test]
async fn view_rebinding_survives_close_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("db");
    {
        let engine = Engine::open(&dir).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        oracle
            .execute("CREATE TABLE rvt(id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .await
            .unwrap();
        oracle
            .execute("INSERT INTO rvt VALUES (1, NULL)", &[])
            .await
            .unwrap();
        oracle
            .execute(
                "CREATE VIEW vr AS SELECT id, NVL(v, 11) AS fixed FROM rvt",
                &[],
            )
            .await
            .unwrap();
        oracle.commit().await.unwrap();
    }
    {
        let engine = Engine::open(&dir).unwrap();
        // After reopen the persisted creation context still governs: the
        // MySQL session reads the Oracle-defined view correctly.
        let mut mysql = engine.session(SessionConfig::mysql());
        let result = rows(&mut mysql, "SELECT id, fixed FROM vr").await;
        assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(11)]]);
    }
}

#[tokio::test]
async fn column_defaults_bind_under_table_creation_context() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE dft(id INTEGER PRIMARY KEY, v INTEGER DEFAULT NVL(NULL, 5))",
            &[],
        )
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // The insert comes from a MySQL session, which could not even parse the
    // Oracle default expression â€” but the default binds under the table's
    // creation context, so the row materializes correctly.
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("INSERT INTO dft(id) VALUES (1)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();
    let result = rows(&mut mysql, "SELECT id, v FROM dft").await;
    assert_eq!(result, vec![vec![Value::Int64(1), Value::Int64(5)]]);
}

#[tokio::test]
async fn empty_string_storage_is_not_mutated_by_reader_dialect() {
    let engine = Engine::in_memory().unwrap();
    // MySQL mode stores empty strings as empty strings.
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE estr(id INTEGER PRIMARY KEY, s VARCHAR(20))",
            &[],
        )
        .await
        .unwrap();
    mysql
        .execute("INSERT INTO estr VALUES (1, '')", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();

    // Reading from an Oracle session never mutates the stored row: the
    // empty string stays an empty string physically.
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT s FROM estr WHERE id = 1").await;
    assert_eq!(result, vec![vec![Value::Varchar(String::new())]]);
    // While Oracle ingress still normalizes its own empty literals to NULL.
    let result = rows(&mut oracle, "SELECT '' FROM dual").await;
    assert_eq!(result, vec![vec![Value::Null]]);
}

#[tokio::test]
async fn constraints_behave_identically_from_either_session() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE cst(id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    oracle
        .execute("INSERT INTO cst VALUES (1, 10)", &[])
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // Unique enforcement is a physical table property: violating it from a
    // MySQL session fails exactly as it would from Oracle.
    let mut mysql = engine.session(SessionConfig::mysql());
    let duplicate = mysql.execute("INSERT INTO cst VALUES (2, 10)", &[]).await;
    assert!(
        duplicate.is_err(),
        "duplicate unique key must fail: {duplicate:?}"
    );
    mysql.rollback().await.unwrap();
    mysql
        .execute("INSERT INTO cst VALUES (2, 20)", &[])
        .await
        .unwrap();
    mysql.commit().await.unwrap();
    let result = rows(&mut oracle, "SELECT id, u FROM cst ORDER BY id").await;
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(20)]
        ]
    );
}
