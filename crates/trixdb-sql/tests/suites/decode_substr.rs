//! DECODE and SUBSTR Oracle builtins Ã¢â‚¬â€ the function surface ojdbc metadata
//! queries depend on.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn session() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    engine.session(SessionConfig::oracle())
}

fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let execution = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].values[0].clone()
}

#[test]
fn decode_basic_and_default() {
    let mut s = session();
    let v = scalar(
        &mut s,
        "SELECT DECODE('NUMBER', 'CHAR', 1, 'NUMBER', 2, 99) FROM dual",
    );
    assert!(matches!(v, Value::Int64(2)), "got {v:?}");
    let v = scalar(
        &mut s,
        "SELECT DECODE('X', 'CHAR', 1, 'NUMBER', 2, 99) FROM dual",
    );
    assert!(matches!(v, Value::Int64(99)), "default fires, got {v:?}");
    let v = scalar(
        &mut s,
        "SELECT DECODE('X', 'CHAR', 1, 'NUMBER', 2) FROM dual",
    );
    assert!(
        matches!(v, Value::Null),
        "no default yields null, got {v:?}"
    );
}

#[test]
fn decode_null_equals_null() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT DECODE(NULL, NULL, 'hit', 'miss') FROM dual");
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == "hit"),
        "oracle null-equality, got {v:?}"
    );
}

#[test]
fn substr_oracle_semantics() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT SUBSTR('TIMESTAMP(6)', 1, 9) FROM dual");
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == "TIMESTAMP"),
        "got {v:?}"
    );
    let v = scalar(&mut s, "SELECT SUBSTR('abcdef', -2) FROM dual");
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == "ef"),
        "negative position, got {v:?}"
    );
    let v = scalar(&mut s, "SELECT SUBSTR('abcdef', 2, 3) FROM dual");
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == "bcd"),
        "got {v:?}"
    );
}

#[test]
fn decode_nested_in_driver_shape() {
    let mut s = session();
    // The nested DECODE/substr cascade shape from the ojdbc getColumns query.
    let v = scalar(
        &mut s,
        "SELECT DECODE(substr('NUMBER', 1, 9), 'TIMESTAMP', -1, 'INTERVAL ', -2,
           DECODE('NUMBER', 'NUMBER', 2, 'VARCHAR2', 12, 1111)) FROM dual",
    );
    assert!(
        matches!(v, Value::Int64(2)),
        "NUMBER decodes to jdbc type 2, got {v:?}"
    );
}


use trixdb_sql::EngineExt as _;
