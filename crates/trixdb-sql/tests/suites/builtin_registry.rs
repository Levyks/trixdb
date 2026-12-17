//! D3.3 builtin registry: each dialect resolves function names to typed
//! primitives through its own registry. Oracle spellings are unreachable in
//! MySQL sessions and vice versa; NOW() is one stable UTC statement instant;
//! concatenation NULL semantics differ per dialect and MySQL `||` follows
//! the session's PIPES_AS_CONCAT mode.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn err(session: &mut trixdb_sql::Session, sql: &str) -> String {
    session.execute(sql, &[]).unwrap_err().to_string()
}

#[test]
fn null_coalescing_spellings_are_dialect_scoped() {
    let engine = Engine::in_memory().unwrap();

    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT NVL(NULL, 7) FROM dual");
    assert_eq!(result, vec![vec![Value::Int64(7)]]);
    let message = err(&mut oracle, "SELECT IFNULL(NULL, 7) FROM dual");
    assert!(
        message.contains("unsupported scalar function"),
        "oracle must reject mysql IFNULL: {message}"
    );

    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(&mut mysql, "SELECT IFNULL(NULL, 7)");
    assert_eq!(result, vec![vec![Value::Int64(7)]]);
    let result = rows(&mut mysql, "SELECT IFNULL(3, 7)");
    assert_eq!(result, vec![vec![Value::Int64(3)]]);
    let message = err(&mut mysql, "SELECT NVL(NULL, 7)");
    assert!(
        message.contains("unsupported scalar function"),
        "mysql must reject oracle NVL: {message}"
    );
    // IFNULL's two-argument contract is enforced exactly.
    err(&mut mysql, "SELECT IFNULL(1)");
    err(&mut mysql, "SELECT IFNULL(1, 2, 3)");
}

#[test]
fn coalesce_is_common_to_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        let result = rows(&mut session, "SELECT COALESCE(NULL, NULL, 9)");
        assert_eq!(result, vec![vec![Value::Int64(9)]]);
    }
}

#[test]
fn now_is_one_stable_instant_per_statement() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE nwt(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    for id in 1..=50 {
        mysql
            .execute(&format!("INSERT INTO nwt VALUES ({id})"), &[])
            .unwrap();
    }
    mysql.commit().unwrap();

    // Every row of one statement observes exactly the same reading.
    let result = rows(&mut mysql, "SELECT NOW() FROM nwt");
    assert_eq!(result.len(), 50);
    let first = result[0][0].clone();
    assert!(
        matches!(first, Value::Timestamp(_)),
        "NOW() must be a timestamp, got {first:?}"
    );
    for row in &result {
        assert_eq!(row[0], first, "NOW() must be stable within a statement");
    }
    // Within-row repeated occurrences agree as well.
    let result = rows(&mut mysql, "SELECT NOW() = NOW() FROM nwt WHERE id = 1");
    assert_eq!(result, vec![vec![Value::Bool(true)]]);
    // MySQL keeps at most six fraction digits (error 1426).
    let message = err(&mut mysql, "SELECT NOW(7)");
    assert!(message.contains("maximum is 6"), "{message}");
}

#[test]
fn oracle_statement_clock_is_stable_per_statement() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE ock(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    for id in 1..=20 {
        oracle
            .execute(&format!("INSERT INTO ock VALUES ({id})"), &[])
            .unwrap();
    }
    oracle.commit().unwrap();
    let result = rows(&mut oracle, "SELECT SYSDATE FROM ock");
    assert_eq!(result.len(), 20);
    let first = result[0][0].clone();
    assert!(matches!(first, Value::Timestamp(_)));
    for row in &result {
        assert_eq!(row[0], first, "SYSDATE must be stable within a statement");
    }
    let result = rows(&mut oracle, "SELECT SYSTIMESTAMP FROM dual");
    assert!(matches!(
        result[0][0],
        Value::TimestampTz {
            offset_minutes: 0,
            ..
        }
    ));
}

#[test]
fn mysql_sysdate_resolves_as_an_ordinary_column() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute(
            "CREATE TABLE sdt(sysdate INTEGER PRIMARY KEY, v INTEGER)",
            &[],
        )
        .unwrap();
    mysql
        .execute("INSERT INTO sdt VALUES (42, 1)", &[])
        .unwrap();
    mysql.commit().unwrap();
    // A user column named sysdate resolves normally in MySQL mode; no
    // builtin shadows it.
    let result = rows(&mut mysql, "SELECT sysdate FROM sdt");
    assert_eq!(result, vec![vec![Value::Int64(42)]]);
    // And the bare Oracle keyword form is a function in Oracle sessions.
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT SYSDATE FROM dual");
    assert!(matches!(result[0][0], Value::Timestamp(_)));
}

#[test]
fn concat_null_semantics_follow_the_dialect() {
    let engine = Engine::in_memory().unwrap();

    // Oracle: one NULL operand is the empty string; all-NULL yields NULL.
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT 'a' || NULL FROM dual");
    assert_eq!(result, vec![vec![Value::Varchar("a".into())]]);
    let result = rows(&mut oracle, "SELECT NULL || NULL FROM dual");
    assert_eq!(result, vec![vec![Value::Null]]);
    let result = rows(&mut oracle, "SELECT CONCAT('x', NULL) FROM dual");
    assert_eq!(result, vec![vec![Value::Varchar("x".into())]]);
    let result = rows(&mut oracle, "SELECT CONCAT(NULL, NULL) FROM dual");
    assert_eq!(result, vec![vec![Value::Null]]);

    // MySQL: CONCAT propagates any NULL; in the default mode `||` is a
    // logical OR rather than concatenation.
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(&mut mysql, "SELECT CONCAT('a', NULL)");
    assert_eq!(result, vec![vec![Value::Null]]);
    let result = rows(&mut mysql, "SELECT CONCAT('a', 'b', 'c')");
    assert_eq!(result, vec![vec![Value::Varchar("abc".into())]]);
    let result = rows(&mut mysql, "SELECT 1 || 0, 'a' || 'b'");
    assert_eq!(result, vec![vec![Value::Bool(true), Value::Bool(false)]]);
    // PIPES_AS_CONCAT restores string concatenation for `||`.
    mysql
        .execute("SET SESSION sql_mode = 'PIPES_AS_CONCAT'", &[])
        .unwrap();
    let result = rows(&mut mysql, "SELECT 'a' || 'b'");
    assert_eq!(result, vec![vec![Value::Varchar("ab".into())]]);
}

#[test]
fn oracle_empty_string_is_null_through_concat() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    // Oracle normalizes the empty string to NULL at ingress; concatenating
    // it therefore behaves like concatenating NULL.
    let result = rows(&mut oracle, "SELECT 'a' || '' || 'b' FROM dual");
    assert_eq!(result, vec![vec![Value::Varchar("ab".into())]]);
    let result = rows(&mut oracle, "SELECT '' || '' FROM dual");
    assert_eq!(result, vec![vec![Value::Null]]);
    // LENGTH of the empty string is NULL in Oracle, never zero.
    let result = rows(&mut oracle, "SELECT LENGTH('') FROM dual");
    assert_eq!(result, vec![vec![Value::Null]]);
}

#[test]
fn oracle_to_date_is_dialect_scoped() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(
        &mut oracle,
        "SELECT TO_DATE('2024-01-15', 'YYYY-MM-DD') FROM dual",
    );
    assert!(matches!(result[0][0], Value::Timestamp(_)));
    let mut mysql = engine.session(SessionConfig::mysql());
    let message = err(&mut mysql, "SELECT TO_DATE('2024-01-15', 'YYYY-MM-DD')");
    assert!(
        message.contains("unsupported scalar function"),
        "mysql must reject oracle TO_DATE: {message}"
    );
}

use trixdb_sql::EngineExt as _;
