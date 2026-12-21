//! Composite range and view predicates used by measurement workloads.

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn rows(s: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = s.execute(sql, binds).unwrap().outcome else {
        panic!("expected rows: {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[test]
fn composite_partition_ranges_and_delete() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    s.execute("CREATE TABLE readings (data_id VARCHAR(32) NOT NULL, tv DATETIME NOT NULL, v BIGINT, PRIMARY KEY(data_id,tv)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH", &[]).unwrap();
    let insert = s.prepare("INSERT INTO readings VALUES (?, ?, ?)").unwrap();
    for id in 0..32 {
        for day in 1..=12 {
            s.execute_prepared(
                &insert,
                &[
                    Value::Varchar(format!("meter{id:02}")),
                    Value::Timestamp(1_735_689_600_000_000 + (day - 1) * 86_400_000_000),
                    Value::Int64(id),
                ],
            )
            .unwrap();
        }
    }
    s.commit().unwrap();
    s.execute("SET autocommit = 0", &[]).unwrap();
    let bounds = [
        Value::Varchar("meter03".into()),
        Value::Timestamp(1_735_689_600_000_000 + 3 * 86_400_000_000),
        Value::Timestamp(1_735_689_600_000_000 + 5 * 86_400_000_000),
    ];
    s.reset_plan_stats();
    assert_eq!(
        rows(
            &mut s,
            "SELECT COUNT(*) FROM readings WHERE data_id = ? AND tv BETWEEN ? AND ?",
            &bounds
        ),
        vec![vec![Value::Int64(3)]]
    );
    assert_eq!(s.plan_stats().full_scans, 0);
    assert!(s.plan_stats().index_scans > 0);
    s.reset_plan_stats();
    let result = rows(
        &mut s,
        "SELECT data_id, v FROM readings WHERE data_id IN ('meter03','meter07','meter03') AND tv BETWEEN '2025-01-04 00:00:00' AND '2025-01-06 00:00:00' ORDER BY data_id DESC, tv DESC",
        &[],
    );
    assert_eq!(result.len(), 6);
    assert_eq!(result[0][0], Value::Varchar("meter07".into()));
    assert_eq!(s.plan_stats().full_scans, 0);
    assert!(s.plan_stats().index_scans > 0);
    s.execute("DELETE FROM readings WHERE data_id IN ('meter03','meter07','meter03') AND tv BETWEEN '2025-01-04 00:00:00' AND '2025-01-06 00:00:00'", &[]).unwrap();
    assert_eq!(
        rows(&mut s, "SELECT COUNT(*) FROM readings", &[]),
        vec![vec![Value::Int64(378)]]
    );
    s.rollback().unwrap();
    assert_eq!(
        rows(&mut s, "SELECT COUNT(*) FROM readings", &[]),
        vec![vec![Value::Int64(384)]]
    );

    // A time-only predicate needs a time-leading index within a monthly
    // partition. The composite primary key alone cannot seek by its suffix.
    s.execute("CREATE INDEX readings_by_tv ON readings(tv)", &[])
        .unwrap();
    s.reset_plan_stats();
    let time_range = "tv BETWEEN '2025-01-04 00:00:00' AND '2025-01-06 00:00:00'";
    assert_eq!(
        rows(
            &mut s,
            &format!("SELECT COUNT(*) FROM readings WHERE {time_range}"),
            &[]
        ),
        vec![vec![Value::Int64(96)]]
    );
    assert_eq!(s.plan_stats().full_scans, 0);
    assert!(s.plan_stats().index_scans > 0);
    s.execute(&format!("DELETE FROM readings WHERE {time_range}"), &[])
        .unwrap();
    assert_eq!(
        rows(&mut s, "SELECT COUNT(*) FROM readings", &[]),
        vec![vec![Value::Int64(288)]]
    );
    s.rollback().unwrap();
}

#[test]
fn view_filter_reaches_join_input_without_crossing_limit() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE a (id BIGINT PRIMARY KEY, v BIGINT)",
        "CREATE TABLE b (id BIGINT PRIMARY KEY, v BIGINT)",
        "CREATE VIEW joined AS SELECT a.id AS k, a.v AS av, b.v AS bv FROM a LEFT JOIN b ON b.id = a.id",
        "CREATE VIEW limited AS SELECT id FROM a ORDER BY id LIMIT 1",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    for id in 1..=30 {
        s.execute(&format!("INSERT INTO a VALUES ({id}, {id})"), &[])
            .unwrap();
        if id % 2 == 0 {
            s.execute(&format!("INSERT INTO b VALUES ({id}, {id})"), &[])
                .unwrap();
        }
    }
    s.commit().unwrap();
    s.reset_plan_stats();
    assert_eq!(
        rows(&mut s, "SELECT k, bv FROM joined WHERE k = 7", &[]),
        vec![vec![Value::Int64(7), Value::Null]]
    );
    assert!(s.plan_stats().point_scans > 0, "{:?}", s.plan_stats());
    assert_eq!(s.plan_stats().full_scans, 0, "{:?}", s.plan_stats());
    assert!(rows(&mut s, "SELECT id FROM limited WHERE id = 7", &[]).is_empty());
}
