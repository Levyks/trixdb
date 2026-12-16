//! Release E3 finding D regression tests: numeric domain exactness.
//! Float-to-integer bounds, exact decimal conversion and timestamp
//! fractional precision must reject lossy input rather than silently
//! changing keys, equality or stored values.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::support;

use support::{Backend, Fixture, rows};
use trixdb_core::Value;
use trixdb_sql::SessionConfig;

/// 2^63 as f64 must never become a valid INTEGER: it is outside the i64
/// domain, and the saturation cast turns it into a wrong key.
#[test]
fn float_two_pow_63_is_rejected_everywhere() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend);
        let mut s = fixture.engine.session(SessionConfig::mysql());
        // BIGINT is the i64 domain; MySQL INTEGER is 32-bit (see the next tests).
        s.execute("CREATE TABLE t(id BIGINT PRIMARY KEY, v BIGINT)", &[])
            .unwrap();
        let two_pow_63 = Value::Float64(9223372036854775808.0);
        let outcome = s.execute(
            "INSERT INTO t VALUES(?, ?)",
            &[two_pow_63.clone(), Value::Int64(1)],
        );
        assert!(
            outcome.is_err(),
            "{backend:?}: 2^63 float must be rejected as INTEGER input, got {outcome:?}"
        );
        // The largest exactly-representable valid float input is fine.
        let valid = s.execute(
            "INSERT INTO t VALUES(?, ?)",
            &[
                Value::Float64(9223372036854775807.0 - 1024.0),
                Value::Int64(1),
            ],
        );
        // 2^63-1024 is the largest representable float below 2^63; it must
        // be accepted exactly.
        assert!(
            valid.is_ok(),
            "{backend:?}: adjacent representable float must be accepted: {valid:?}"
        );
        s.execute("ROLLBACK", &[]).unwrap();
    }
}

/// MySQL INTEGER is the 32-bit domain: the range check precedes any cast, with
/// exact integral floats accepted at the limits and the next value rejected.
#[test]
fn mysql_int_and_unsigned_limits_reject_before_lossy_cast() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend);
        let mut s = fixture.engine.session(SessionConfig::mysql());
        s.execute("CREATE TABLE i(id INTEGER PRIMARY KEY)", &[])
            .unwrap();
        s.execute("CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY)", &[])
            .unwrap();
        let put = |s: &mut trixdb_sql::Session, table: &str, v: Value| {
            s.execute(&format!("INSERT INTO {table} VALUES(?)"), &[v])
        };
        for (value, ok) in [
            (2147483647.0, true),
            (-2147483648.0, true),
            (2147483648.0, false),
            (-2147483649.0, false),
            (9223372036854775808.0, false),
        ] {
            let outcome = put(&mut s, "i", Value::Float64(value));
            assert_eq!(
                outcome.is_ok(),
                ok,
                "{backend:?}: INTEGER {value}: {outcome:?}"
            );
        }
        for (value, ok) in [
            (9223372036854775808.0, true),
            (18446744073709549568.0, true), // 2^64 - 2048, the largest float below 2^64
            (18446744073709551616.0, false),
            (-1.0, false),
        ] {
            let outcome = put(&mut s, "u", Value::Float64(value));
            assert_eq!(
                outcome.is_ok(),
                ok,
                "{backend:?}: BIGINT UNSIGNED {value}: {outcome:?}"
            );
        }
        s.execute("ROLLBACK", &[]).unwrap();
    }
}

/// Oracle INTEGER is NUMBER(38,0), so 2^63 is an ordinary value there and an
/// integral float converts exactly.
#[test]
fn oracle_integer_holds_two_pow_63_exactly() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE t(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    for value in [9223372036854775808.0, 1152921504606846976.0] {
        s.execute("INSERT INTO t VALUES(:1)", &[Value::Float64(value)])
            .unwrap();
    }
    let stored = rows(s.execute("SELECT id FROM t ORDER BY id", &[]).unwrap());
    let text: Vec<String> = stored
        .iter()
        .map(|row| match &row[0] {
            Value::Decimal(d) => d.to_string(),
            Value::Int64(v) => v.to_string(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(text, ["1152921504606846976", "9223372036854775808"]);
}

/// A decimal literal one final nonzero digit beyond exact representation
/// must be rejected rather than rounded into equality with another value.
#[test]
fn lossy_decimal_literal_is_rejected() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let outcome = s.execute(
        "SELECT 1 FROM dual WHERE 1.00000000000000000000000000000000000001 = 1",
        &[],
    );
    assert!(
        outcome.is_err(),
        "lossy decimal literal must be rejected, got {outcome:?}"
    );
    // 38 significant digits are kept: a value differing in the last one is
    // not equal.
    let distinct = rows(
        s.execute(
            "SELECT 1 FROM dual WHERE 1.0000000000000000000000000000000000001 = 1",
            &[],
        )
        .unwrap(),
    );
    assert!(distinct.is_empty());
    // Exact decimals still compare correctly.
    let exact = rows(
        s.execute(
            "SELECT 1 FROM dual WHERE 1.0000000000000000000000000000 = 1",
            &[],
        )
        .unwrap(),
    );
    // Trailing zeros are exact Ã¢â‚¬â€ this must return the row.
    assert_eq!(
        exact.len(),
        1,
        "exact decimal with trailing zeros compares equal"
    );
}

/// Decimal input with nonzero digits outside the exact domain must be
/// rejected in string casts as well.
#[test]
fn lossy_decimal_string_cast_is_rejected() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    // Lazy execution (E4): cast evaluation happens at row production, so
    // the rejection surfaces from the cursor Ã¢â‚¬â€ never swallowed.
    let execution = s
        .execute(
            "SELECT CAST('1.00000000000000000000000000000000000001' AS NUMBER) FROM dual",
            &[],
        )
        .unwrap();
    let trixdb_sql::prepared::Outcome::Rows(rows) = execution.outcome else {
        panic!("expected rows")
    };
    let outcome = rows.into_rows();
    assert!(
        outcome.is_err(),
        "lossy decimal cast input must be rejected, got {outcome:?}"
    );
}

/// Scientific notation parses exactly when the value is representable.
#[test]
fn scientific_notation_is_exact() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let result = rows(s.execute("SELECT 1.5e3 FROM dual", &[]).unwrap());
    assert_eq!(
        result,
        vec![vec![Value::Decimal("1500".parse().unwrap())]],
        "1.5e3 must be exactly 1500"
    );
}

/// Timestamp fractional seconds beyond microseconds with nonzero digits
/// must be rejected, never truncated.
#[test]
fn timestamp_excess_fraction_is_rejected() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE ts(v TIMESTAMP)", &[]).unwrap();
    let outcome = s.execute(
        "INSERT INTO ts VALUES(TIMESTAMP '2024-01-01 00:00:00.1234567')",
        &[],
    );
    assert!(
        outcome.is_err(),
        "nonzero digits beyond microseconds must be rejected, got {outcome:?}"
    );
    // Trailing zeros beyond the sixth digit are exact and accepted.
    let exact = s.execute(
        "INSERT INTO ts VALUES(TIMESTAMP '2024-01-01 00:00:00.123456000')",
        &[],
    );
    assert!(exact.is_ok(), "trailing zeros are exact: {exact:?}");
    // Negative epochs keep full microsecond precision.
    let negative = s.execute(
        "INSERT INTO ts VALUES(TIMESTAMP '1969-12-31 23:59:59.123456')",
        &[],
    );
    assert!(
        negative.is_ok(),
        "negative epoch microseconds are exact: {negative:?}"
    );
    s.execute("ROLLBACK", &[]).unwrap();
}


use trixdb_sql::EngineExt as _;
