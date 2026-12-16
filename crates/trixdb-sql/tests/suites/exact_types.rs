//! Exact `NUMBER` and distinct temporal types through SQL, on both backends
//! and across a reopen.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::support;

use support::{Backend, Fixture, rows};
use trixdb_core::{DataType, Value};
use trixdb_sql::{Session, SessionConfig};

fn query(session: &mut Session, sql: &str) -> Vec<Vec<String>> {
    rows(session.execute(sql, &[]).unwrap())
        .into_iter()
        .map(|row| row.iter().map(text).collect())
        .collect()
}

fn text(value: &Value) -> String {
    trixdb_ir::value::value_to_display_string(value)
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

const BIG: &str = "12345678901234567890.123456789012345678";

#[test]
fn thirty_eight_digit_numbers_survive_keys_scans_and_arithmetic() {
    for backend in [Backend::Memory, Backend::File] {
        let fixture = Fixture::new(backend);
        let mut s = fixture.engine.session(SessionConfig::oracle());
        run(&mut s, "CREATE TABLE n (id NUMBER PRIMARY KEY, v NUMBER)");
        run(&mut s, "CREATE INDEX n_v ON n (v)");
        for (id, v) in [
            (BIG, "1"),
            ("12345678901234567890.123456789012345679", "-1E125"),
            ("-1E-130", "99999999999999999999999999999999999999"),
            ("7", BIG),
        ] {
            run(&mut s, &format!("INSERT INTO n VALUES ({id}, {v})"));
        }
        assert_eq!(
            query(&mut s, "SELECT id FROM n ORDER BY id"),
            [
                ["-0.".to_string() + &"0".repeat(129) + "1"],
                ["7".to_string()],
                [BIG.to_string()],
                ["12345678901234567890.123456789012345679".to_string()],
            ],
            "{backend:?}: neighbouring 38-digit keys stay distinct and ordered"
        );
        assert_eq!(
            query(&mut s, &format!("SELECT v FROM n WHERE id = {BIG}")),
            [["1"]]
        );
        assert_eq!(
            query(&mut s, &format!("SELECT id FROM n WHERE v = {BIG}")),
            [["7"]]
        );
        assert_eq!(
            query(
                &mut s,
                "SELECT SUM(id), COUNT(*) FROM n WHERE id > 100 GROUP BY 1 = 1"
            )
            .len(),
            1
        );
        assert_eq!(
            query(&mut s, "SELECT SUM(v) FROM n WHERE id > 0 AND v > 0"),
            [["12345678901234567891.123456789012345678"]]
        );
        assert_eq!(
            query(
                &mut s,
                "SELECT v + 1, v * 10, v / 3, ROUND(v / 7, 4), MOD(v, 7) FROM n WHERE id = 7"
            ),
            [[
                "12345678901234567891.123456789012345678",
                "123456789012345678901.23456789012345678",
                "4115226300411522630.041152263004115226",
                "1763668414462081127.1605",
                "1.123456789012345678",
            ]]
        );
    }
}

#[test]
fn declared_precision_and_scale_are_enforced() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::oracle());
    run(
        &mut s,
        "CREATE TABLE p (a NUMBER(38,0), b NUMBER(5,2), c NUMBER(2,4), d DECIMAL(5,-2), e INTEGER)",
    );
    run(
        &mut s,
        "INSERT INTO p VALUES (99999999999999999999999999999999999999, 999.994, 0.00994, 1234567, 2.5)",
    );
    assert_eq!(
        query(&mut s, "SELECT * FROM p"),
        [[
            "99999999999999999999999999999999999999",
            "999.99",
            "0.0099",
            "1234600",
            "3",
        ]]
    );
    for bad in [
        "INSERT INTO p (b) VALUES (999.995)",
        "INSERT INTO p (c) VALUES (0.01)",
        "INSERT INTO p (d) VALUES (9999999)",
        "INSERT INTO p (a) VALUES (1E38)",
        "CREATE TABLE q (a NUMBER(39))",
        "CREATE TABLE q (a NUMBER(10,128))",
    ] {
        assert!(s.execute(bad, &[]).is_err(), "{bad}");
    }
}

#[test]
fn temporal_types_stay_distinct_across_reopen() {
    let mut fixture = Fixture::new(Backend::File);
    {
        let mut s = fixture.engine.session(SessionConfig::oracle());
        run(
            &mut s,
            "CREATE TABLE t (id NUMBER PRIMARY KEY, d DATE, t0 TIMESTAMP(0), t3 TIMESTAMP(3), \
             ts TIMESTAMP, z TIMESTAMP(3) WITH TIME ZONE)",
        );
        run(&mut s, "CREATE INDEX t_z ON t (z)");
        let value = "'2024-03-01 12:00:00.555555'";
        run(
            &mut s,
            &format!(
                "INSERT INTO t VALUES (1, TIMESTAMP {value}, TIMESTAMP {value}, \
                 TIMESTAMP {value}, TIMESTAMP {value}, \
                 TIMESTAMP '2024-03-01 12:00:00.555555 +05:30')"
            ),
        );
        run(
            &mut s,
            "INSERT INTO t (id, z) VALUES (2, TIMESTAMP '2024-03-01 07:00:00 +00:00')",
        );
        run(&mut s, "COMMIT");
    }
    fixture.reopen();
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let outcome = rows(
        s.execute("SELECT d, t0, t3, ts, z FROM t WHERE id = 1", &[])
            .unwrap(),
    );
    let shown: Vec<String> = outcome[0].iter().map(text).collect();
    assert_eq!(
        shown,
        [
            "2024-03-01 12:00:00",
            "2024-03-01 12:00:01",
            "2024-03-01 12:00:00.556",
            "2024-03-01 12:00:00.555555",
            "2024-03-01 12:00:00.556 +05:30",
        ]
    );
    // Instants order the zone-aware column: 06:30:00.556Z precedes 07:00Z.
    assert_eq!(query(&mut s, "SELECT id FROM t ORDER BY z"), [["1"], ["2"]]);
    assert_eq!(
        query(
            &mut s,
            "SELECT id FROM t WHERE z = TIMESTAMP '2024-03-01 09:00:00 +02:00'"
        ),
        [["2"]]
    );
    assert_eq!(
        query(&mut s, "SELECT EXTRACT(HOUR FROM z) FROM t WHERE id = 1"),
        [["6"]]
    );
    assert_eq!(
        query(
            &mut s,
            "SELECT data_type FROM user_tab_columns WHERE table_name = 'T' \
             AND column_name IN ('T3', 'Z') ORDER BY column_name"
        ),
        [["TIMESTAMP(3)"], ["TIMESTAMP(3) WITH TIME ZONE"]]
    );
    for bad in [
        "CREATE TABLE u (z TIMESTAMP WITH TIME ZONE PRIMARY KEY)",
        "CREATE UNIQUE INDEX t_zu ON t (z)",
        "CREATE TABLE u (t TIMESTAMP(10))",
    ] {
        assert!(s.execute(bad, &[]).is_err(), "{bad}");
    }
}

#[test]
fn mysql_temporal_types_keep_their_own_defaults() {
    let fixture = Fixture::new(Backend::Memory);
    let mut s = fixture.engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE m (d DATE, dt DATETIME, dt6 DATETIME(6), n DECIMAL(38,10), i BIGINT)",
    );
    run(
        &mut s,
        "INSERT INTO m VALUES ('2024-03-01 23:59:59', '2024-03-01 12:00:00.5', \
         '2024-03-01 12:00:00.000001', '18446744073709551615.5', 5)",
    );
    let outcome = s.execute("SELECT * FROM m", &[]).unwrap();
    let trixdb_sql::prepared::Outcome::Rows(cursor) = outcome.outcome else {
        panic!("expected rows")
    };
    let types: Vec<DataType> = cursor
        .schema()
        .iter()
        .map(|c| c.data_type.clone())
        .collect();
    assert_eq!(types[0], DataType::DateOnly);
    assert_eq!(types[1], DataType::Timestamp { precision: 0 });
    assert_eq!(types[2], DataType::timestamp());
    assert_eq!(types[4], DataType::Int64);
    let values: Vec<String> = cursor.into_rows().unwrap()[0]
        .values
        .iter()
        .map(text)
        .collect();
    assert_eq!(
        values,
        [
            "2024-03-01 00:00:00",
            "2024-03-01 12:00:01",
            "2024-03-01 12:00:00.000001",
            "18446744073709551615.5",
            "5",
        ]
    );
}

#[test]
fn time_and_intervals_are_their_own_types() {
    let mut fixture = Fixture::new(Backend::File);
    {
        let mut s = fixture.engine.session(SessionConfig::mysql());
        run(&mut s, "CREATE TABLE tm (t TIME(3) PRIMARY KEY)");
        for t in ["10:00:00", "-838:59:59", "100:00:00.1235"] {
            run(&mut s, &format!("INSERT INTO tm VALUES ('{t}')"));
        }
        run(&mut s, "COMMIT");
    }
    fixture.reopen();
    let mut s = fixture.engine.session(SessionConfig::mysql());
    assert_eq!(
        query(&mut s, "SELECT t FROM tm ORDER BY t"),
        [["-838:59:59"], ["10:00:00"], ["100:00:00.124"]]
    );
    let mut o = fixture.engine.session(SessionConfig::oracle());
    assert_eq!(
        query(
            &mut o,
            "SELECT INTERVAL '1-2' YEAR TO MONTH, INTERVAL '3 04:05:06' DAY TO SECOND, \
             INTERVAL '90' MINUTE FROM dual"
        ),
        [["+01-02", "+03 04:05:06", "+00 01:30:00"]]
    );
}

#[test]
fn oracle_interval_columns_can_be_declared() {
    let engine = trixdb_sql::Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE spans (id INTEGER PRIMARY KEY, \
             ym INTERVAL YEAR TO MONTH, ym4 INTERVAL YEAR(4) TO MONTH NOT NULL ENABLE, \
             ds INTERVAL DAY TO SECOND, ds3 INTERVAL DAY(3) TO SECOND(0))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO spans VALUES (1, '1-2', '1000-0', '1 02:03:04.5', '100 00:00:00')",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows(
            session
                .execute("SELECT ym, ym4, ds, ds3 FROM spans", &[])
                .unwrap()
        ),
        vec![vec![
            Value::IntervalYm(14),
            Value::IntervalYm(12_000),
            Value::IntervalDs(93_784_500_000),
            Value::IntervalDs(8_640_000_000_000),
        ]]
    );
    // The declared leading precision is enforced.
    assert!(
        session
            .execute(
                "INSERT INTO spans (id, ym, ym4) VALUES (2, '100-0', '0-1')",
                &[]
            )
            .is_err()
    );
}


use trixdb_sql::EngineExt as _;
