//! TO_CHAR Oracle builtin Ã¢â‚¬â€ no-format numeric conversion. Format models and
//! datetime inputs are honestly rejected until implemented.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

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

fn expect_text(v: Value, want: &str) {
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == want),
        "want {want:?}, got {v:?}"
    );
}

#[test]
fn to_char_integer() {
    let mut s = session();
    expect_text(scalar(&mut s, "SELECT TO_CHAR(42) FROM dual"), "42");
    expect_text(scalar(&mut s, "SELECT TO_CHAR(-7) FROM dual"), "-7");
}

#[test]
fn to_char_decimal_strips_trailing_zeros() {
    let mut s = session();
    // NUMBER(10,2) storage carries scale; Oracle's no-format TO_CHAR prints
    // the canonical decimal form without trailing zeros.
    s.execute("CREATE TABLE tc (n NUMBER(10,2))", &[]).unwrap();
    s.execute("INSERT INTO tc VALUES (1234.56)", &[]).unwrap();
    s.execute("INSERT INTO tc VALUES (2.50)", &[]).unwrap();
    expect_text(
        scalar(&mut s, "SELECT TO_CHAR(n) FROM tc WHERE n = 1234.56"),
        "1234.56",
    );
    expect_text(
        scalar(&mut s, "SELECT TO_CHAR(n) FROM tc WHERE n = 2.5"),
        "2.5",
    );
}

#[test]
fn to_char_null_input_yields_null() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT TO_CHAR(NULL) FROM dual");
    assert!(matches!(v, Value::Null), "got {v:?}");
}

#[test]
fn to_char_null_format_yields_null() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT TO_CHAR(5, NULL) FROM dual");
    assert!(
        matches!(v, Value::Null),
        "oracle null-format semantics, got {v:?}"
    );
}

#[test]
fn to_char_fill_mode_number_and_unknown_element() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT TO_CHAR(5, 'FM999') FROM dual");
    assert_eq!(v, Value::Varchar("5".into()));
    // Fifteen columns, as on Oracle 23 Free.
    let v = scalar(&mut s, "SELECT TO_CHAR(12, 'RN') FROM dual");
    assert_eq!(v, Value::Varchar(format!("{:>15}", "XII")));
    let failed = match s.execute("SELECT TO_CHAR(5, 'abc') FROM dual", &[]) {
        Err(_) => true,
        Ok(execution) => match execution.outcome {
            Outcome::Rows(cursor) => cursor.into_rows().is_err(),
            _ => false,
        },
    };
    assert!(failed);
}

#[test]
fn to_char_in_nvl_idiom() {
    // The ODP.NET probe shape: NVL(TO_CHAR(nullable_number), 'none').
    let mut s = session();
    expect_text(
        scalar(
            &mut s,
            "SELECT NVL(TO_CHAR(CAST(NULL AS NUMBER)), 'none') FROM dual",
        ),
        "none",
    );
}

use trixdb_sql::EngineExt as _;
