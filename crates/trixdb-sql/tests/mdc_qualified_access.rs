#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, SessionConfig};

#[test]
fn qualified_and_parenthesized_mysql_filters_use_the_same_index() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("CREATE TABLE readings (data_id VARCHAR(32) NOT NULL, tv DATETIME NOT NULL, v INT, PRIMARY KEY(data_id, tv))", &[]).unwrap();
    let insert = session
        .prepare("INSERT INTO readings VALUES (?, ?, ?)")
        .unwrap();
    const START: i64 = 1_735_689_600_000_000;
    for id in 0..8 {
        for second in 0..120 {
            session
                .execute_prepared(
                    &insert,
                    &[
                        Value::Varchar(format!("meter{id}")),
                        Value::Timestamp(START + second * 1_000_000),
                        Value::Int64(second),
                    ],
                )
                .unwrap();
        }
    }
    session.commit().unwrap();
    let binds = [
        Value::Varchar("meter3".into()),
        Value::Timestamp(START + 20_000_000),
        Value::Timestamp(START + 30_000_000),
    ];
    for sql in [
        "SELECT tv, v FROM readings WHERE data_id = ? AND tv BETWEEN ? AND ?",
        "SELECT `default`.`readings`.`tv`, `default`.`readings`.`v` FROM `default`.`readings` WHERE (`default`.`readings`.`data_id` = ? AND `default`.`readings`.`tv` BETWEEN ? AND ?)",
        "SELECT default.readings.tv, default.readings.v FROM default.readings WHERE ((default.readings.data_id = ?) AND (default.readings.tv BETWEEN ? AND ?))",
        "SELECT r.tv, r.v FROM readings r WHERE ((r.data_id) = ?) AND ((r.tv) BETWEEN ? AND ?)",
    ] {
        let query = session.prepare(sql).unwrap();
        session.reset_plan_stats();
        let Outcome::Rows(cursor) = session.execute_prepared(&query, &binds).unwrap().outcome
        else {
            panic!("expected rows: {sql}");
        };
        let result: Vec<_> = cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values)
            .collect();
        let expected: Vec<_> = (20..=30)
            .map(|s| vec![Value::Timestamp(START + s * 1_000_000), Value::Int64(s)])
            .collect();
        assert_eq!(result, expected, "{sql}");
        let stats = session.plan_stats();
        assert_eq!(stats.full_scans, 0, "{sql}: {stats:?}");
        assert!(
            stats.index_scans > 0 && stats.projected_row_decodes + stats.full_row_decodes < 50,
            "{sql}: {stats:?}"
        );
    }

    // Identically named tables in different schemas must keep their own
    // predicates and rows when aliases disambiguate them.
    session.execute("CREATE DATABASE other", &[]).unwrap();
    session
        .execute(
            "CREATE TABLE other.readings (data_id VARCHAR(32) PRIMARY KEY, v INT)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO other.readings VALUES ('meter3', 999), ('meter4', 888)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    let Outcome::Rows(cursor) = session.execute(
        "SELECT a.v, b.v FROM default.readings a JOIN other.readings b ON a.data_id = b.data_id WHERE (a.data_id = 'meter3' AND a.tv = '2025-01-01 00:00:20' AND b.v = 999)",
        &[],
    ).unwrap().outcome else { panic!("expected rows") };
    let result: Vec<_> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect();
    assert_eq!(result, vec![vec![Value::Int64(20), Value::Int64(999)]]);
}
