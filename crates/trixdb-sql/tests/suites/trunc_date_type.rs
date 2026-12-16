//! TRUNC builtin and the Oracle DATE type: whole-second coercion, day/month
//! truncation semantics, numeric truncation, and the DATE/TIMESTAMP type
//! distinction the wire describe depends on (application acceptance surface:
//! `GROUP BY TRUNC(tv)` and `TO_DATE(..)` typed DATE).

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

fn micros(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    use chrono::{NaiveDate, NaiveTime};
    NaiveDate::from_ymd_opt(y, mo, d)
        .unwrap()
        .and_time(NaiveTime::from_hms_opt(h, mi, s).unwrap())
        .and_utc()
        .timestamp_micros()
}

#[test]
fn trunc_defaults_to_day_midnight() {
    let mut s = session();
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 8, 23, 0, 0, 0)));
}

#[test]
fn trunc_units() {
    let mut s = session();
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'MM') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 8, 1, 0, 0, 0)));
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'YYYY') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 1, 1, 0, 0, 0)));
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'HH24') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 8, 23, 8, 0, 0)));
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'MI') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 8, 23, 8, 26, 0)));
}

#[test]
fn trunc_to_quarter() {
    let mut s = session();
    let v = scalar(
        &mut s,
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'Q') FROM dual",
    );
    assert_eq!(v, Value::Timestamp(micros(2022, 7, 1, 0, 0, 0)));
}

#[test]
fn trunc_unsupported_unit_fails_honestly() {
    let mut s = session();
    // TRUNC evaluates per-row, so the honest error surfaces when the cursor
    // is consumed rather than at plan time.
    let execution = s.execute(
        "SELECT TRUNC(TIMESTAMP '2022-08-23 08:26:48', 'XX') FROM dual",
        &[],
    );
    let failed = match execution {
        Err(_) => true,
        Ok(execution) => match execution.outcome {
            Outcome::Rows(cursor) => cursor.into_rows().is_err(),
            _ => false,
        },
    };
    assert!(failed, "an unknown unit must fail");
}

#[test]
fn trunc_numeric() {
    let mut s = session();
    let v = scalar(&mut s, "SELECT TRUNC(12.567) FROM dual");
    assert_eq!(v, Value::Decimal(trixdb_core::Decimal::new(12, 0)));
    let v = scalar(&mut s, "SELECT TRUNC(12.567, 1) FROM dual");
    assert_eq!(v, Value::Decimal(trixdb_core::Decimal::new(125, 1)));
    let v = scalar(&mut s, "SELECT TRUNC(1256.7, -2) FROM dual");
    assert_eq!(v, Value::Decimal(trixdb_core::Decimal::new(1200, 0)));
}

#[test]
fn date_column_truncates_fractional_seconds() {
    let mut s = session();
    s.execute("CREATE TABLE dt (id NUMBER PRIMARY KEY, tv DATE)", &[])
        .unwrap();
    s.execute(
        "INSERT INTO dt (id, tv) VALUES (1, TIMESTAMP '2022-08-23 08:26:48.500000')",
        &[],
    )
    .unwrap();
    s.execute("COMMIT", &[]).unwrap();
    let v = scalar(&mut s, "SELECT tv FROM dt WHERE id = 1");
    assert_eq!(
        v,
        Value::Timestamp(micros(2022, 8, 23, 8, 26, 48)),
        "Oracle DATE precision is one second"
    );
}

#[test]
fn to_date_result_types_as_date() {
    let mut s = session();
    s.execute("CREATE TABLE dt2 (id NUMBER PRIMARY KEY, tv DATE)", &[])
        .unwrap();
    s.execute(
        "INSERT INTO dt2 (id, tv) VALUES (1, DATE '2022-08-23')",
        &[],
    )
    .unwrap();
    s.execute("COMMIT", &[]).unwrap();
    // DATE column compared against TO_DATE output Ã¢â‚¬â€ the application query
    // shape; both sides share the whole-second DATE domain.
    let execution = s
        .execute(
            "SELECT id FROM dt2 WHERE tv BETWEEN TO_DATE('2022-08-23', 'YYYY-MM-DD') AND TO_DATE('2022-08-24', 'YYYY-MM-DD')",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows");
    };
    assert_eq!(cursor.into_rows().unwrap().len(), 1);
}

#[test]
fn group_by_trunc_expression() {
    // The exact application acceptance shape: GROUP BY a non-projected
    // scalar expression with aggregates in the projection.
    let mut s = session();
    s.execute(
        "CREATE TABLE fe (data_id VARCHAR2(32), tv DATE, fa NUMBER)",
        &[],
    )
    .unwrap();
    for (id, tv, fa) in [
        ("x", "2022-08-23 01:00:00", 1),
        ("x", "2022-08-23 02:00:00", 2),
        ("x", "2022-08-24 01:00:00", 3),
    ] {
        s.execute(
            &format!(
                "INSERT INTO fe (data_id, tv, fa) VALUES ('{id}', TIMESTAMP '{tv}.000000', {fa})"
            ),
            &[],
        )
        .unwrap();
    }
    s.execute("COMMIT", &[]).unwrap();
    let execution = s
        .execute(
            "SELECT data_id, MAX(fa) FROM fe GROUP BY data_id, TRUNC(tv) ORDER BY data_id",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows");
    };
    let rows = cursor.into_rows().unwrap();
    // Two day-groups: (23rd, fa<=2) and (24th, fa=3).
    assert_eq!(rows.len(), 2, "one row per truncated day: {rows:?}");
}


use trixdb_sql::EngineExt as _;
