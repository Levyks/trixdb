//! Release E3 finding D regression tests: numeric domain exactness.
//! Float-to-integer bounds, exact decimal conversion and timestamp
//! fractional precision must reject lossy input rather than silently
//! changing keys, equality or stored values.

use crate::support;

use support::{Backend, Fixture, rows};
use trixdb_core::Value;
use trixdb_sql::SessionConfig;

/// 2^63 as f64 must never become a valid INTEGER: it is outside the i64
/// domain, and the saturation cast turns it into a wrong key.
#[tokio::test]
async fn float_two_pow_63_is_rejected_everywhere() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend).await;
        let mut s = fixture.engine.session(SessionConfig::oracle());
        s.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .await
            .unwrap();
        let two_pow_63 = Value::Float64(9223372036854775808.0);
        let outcome = s
            .execute(
                "INSERT INTO t VALUES(:1, :2)",
                &[two_pow_63.clone(), Value::Int64(1)],
            )
            .await;
        assert!(
            outcome.is_err(),
            "{backend:?}: 2^63 float must be rejected as INTEGER input, got {outcome:?}"
        );
        // The largest exactly-representable valid float input is fine.
        let valid = s
            .execute(
                "INSERT INTO t VALUES(:1, :2)",
                &[
                    Value::Float64(9223372036854775807.0 - 1024.0),
                    Value::Int64(1),
                ],
            )
            .await;
        // 2^63-1024 is the largest representable float below 2^63; it must
        // be accepted exactly.
        assert!(
            valid.is_ok(),
            "{backend:?}: adjacent representable float must be accepted: {valid:?}"
        );
        s.execute("ROLLBACK", &[]).await.unwrap();
    }
}

/// A decimal literal one final nonzero digit beyond exact representation
/// must be rejected rather than rounded into equality with another value.
#[tokio::test]
async fn lossy_decimal_literal_is_rejected() {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let outcome = s
        .execute(
            "SELECT 1 FROM dual WHERE 1.00000000000000000000000000001 = 1",
            &[],
        )
        .await;
    assert!(
        outcome.is_err(),
        "lossy decimal literal must be rejected, got {outcome:?}"
    );
    // Exact decimals still compare correctly.
    let exact = rows(
        s.execute(
            "SELECT 1 FROM dual WHERE 1.0000000000000000000000000000 = 1",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    // Trailing zeros are exact â€” this must return the row.
    assert_eq!(
        exact.len(),
        1,
        "exact decimal with trailing zeros compares equal"
    );
}

/// Decimal input with nonzero digits outside the exact domain must be
/// rejected in string casts as well.
#[tokio::test]
async fn lossy_decimal_string_cast_is_rejected() {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    // Lazy execution (E4): cast evaluation happens at row production, so
    // the rejection surfaces from the cursor â€” never swallowed.
    let execution = s
        .execute(
            "SELECT CAST('1.00000000000000000000000000001' AS NUMBER) FROM dual",
            &[],
        )
        .await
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
#[tokio::test]
async fn scientific_notation_is_exact() {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let result = rows(s.execute("SELECT 1.5e3 FROM dual", &[]).await.unwrap()).await;
    assert_eq!(
        result,
        vec![vec![Value::Decimal("1500".parse().unwrap())]],
        "1.5e3 must be exactly 1500"
    );
}

/// Timestamp fractional seconds beyond microseconds with nonzero digits
/// must be rejected, never truncated.
#[tokio::test]
async fn timestamp_excess_fraction_is_rejected() {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE ts(v TIMESTAMP)", &[])
        .await
        .unwrap();
    let outcome = s
        .execute(
            "INSERT INTO ts VALUES(TIMESTAMP '2024-01-01 00:00:00.1234567')",
            &[],
        )
        .await;
    assert!(
        outcome.is_err(),
        "nonzero digits beyond microseconds must be rejected, got {outcome:?}"
    );
    // Trailing zeros beyond the sixth digit are exact and accepted.
    let exact = s
        .execute(
            "INSERT INTO ts VALUES(TIMESTAMP '2024-01-01 00:00:00.123456000')",
            &[],
        )
        .await;
    assert!(exact.is_ok(), "trailing zeros are exact: {exact:?}");
    // Negative epochs keep full microsecond precision.
    let negative = s
        .execute(
            "INSERT INTO ts VALUES(TIMESTAMP '1969-12-31 23:59:59.123456')",
            &[],
        )
        .await;
    assert!(
        negative.is_ok(),
        "negative epoch microseconds are exact: {negative:?}"
    );
    s.execute("ROLLBACK", &[]).await.unwrap();
}
