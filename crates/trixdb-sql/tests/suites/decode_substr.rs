//! DECODE and SUBSTR Oracle builtins â€” the function surface ojdbc metadata
//! queries depend on.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn session() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    engine.session(SessionConfig::oracle())
}

async fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let execution = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].values[0].clone()
}

#[tokio::test]
async fn decode_basic_and_default() {
    let mut s = session().await;
    let v = scalar(&mut s, "SELECT DECODE('NUMBER', 'CHAR', 1, 'NUMBER', 2, 99) FROM dual").await;
    assert!(matches!(v, Value::Int64(2)), "got {v:?}");
    let v = scalar(&mut s, "SELECT DECODE('X', 'CHAR', 1, 'NUMBER', 2, 99) FROM dual").await;
    assert!(matches!(v, Value::Int64(99)), "default fires, got {v:?}");
    let v = scalar(&mut s, "SELECT DECODE('X', 'CHAR', 1, 'NUMBER', 2) FROM dual").await;
    assert!(matches!(v, Value::Null), "no default yields null, got {v:?}");
}

#[tokio::test]
async fn decode_null_equals_null() {
    let mut s = session().await;
    let v = scalar(&mut s, "SELECT DECODE(NULL, NULL, 'hit', 'miss') FROM dual").await;
    assert!(matches!(v, Value::Varchar(ref t) if t.as_str() == "hit"), "oracle null-equality, got {v:?}");
}

#[tokio::test]
async fn substr_oracle_semantics() {
    let mut s = session().await;
    let v = scalar(&mut s, "SELECT SUBSTR('TIMESTAMP(6)', 1, 9) FROM dual").await;
    assert!(matches!(v, Value::Varchar(ref t) if t.as_str() == "TIMESTAMP"), "got {v:?}");
    let v = scalar(&mut s, "SELECT SUBSTR('abcdef', -2) FROM dual").await;
    assert!(matches!(v, Value::Varchar(ref t) if t.as_str() == "ef"), "negative position, got {v:?}");
    let v = scalar(&mut s, "SELECT SUBSTR('abcdef', 2, 3) FROM dual").await;
    assert!(matches!(v, Value::Varchar(ref t) if t.as_str() == "bcd"), "got {v:?}");
}

#[tokio::test]
async fn decode_nested_in_driver_shape() {
    let mut s = session().await;
    // The nested DECODE/substr cascade shape from the ojdbc getColumns query.
    let v = scalar(
        &mut s,
        "SELECT DECODE(substr('NUMBER', 1, 9), 'TIMESTAMP', -1, 'INTERVAL ', -2,
           DECODE('NUMBER', 'NUMBER', 2, 'VARCHAR2', 12, 1111)) FROM dual",
    )
    .await;
    assert!(matches!(v, Value::Int64(2)), "NUMBER decodes to jdbc type 2, got {v:?}");
}
