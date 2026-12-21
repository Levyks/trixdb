#![cfg(feature = "test-support")]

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

#[test]
fn catalogue_join_uses_indexed_probes() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE installations (data_id VARCHAR(32) PRIMARY KEY)",
        "CREATE TABLE meters (id VARCHAR(32) PRIMARY KEY, data_id VARCHAR(32), asset_no VARCHAR(50), box_id VARCHAR(32))",
        "CREATE UNIQUE INDEX meters_data ON meters(data_id)",
        "CREATE TABLE boxes (id VARCHAR(32) PRIMARY KEY, asset_no VARCHAR(50))",
        "CREATE VIEW joined AS SELECT i.data_id AS data_id, m.asset_no AS meter_asset_no, b.asset_no AS ed_asset_no FROM installations i LEFT JOIN meters m ON m.data_id=i.data_id LEFT JOIN boxes b ON b.id=m.box_id",
        "SET autocommit = 0",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    let a = s.prepare("INSERT INTO installations VALUES (?)").unwrap();
    let m = s.prepare("INSERT INTO meters VALUES (?,?,?,?)").unwrap();
    let b = s.prepare("INSERT INTO boxes VALUES (?,?)").unwrap();
    for i in 0..100 {
        let v = |prefix| Value::Varchar(format!("{prefix}{i}"));
        s.execute_prepared(&a, &[v("d")]).unwrap();
        if i % 2 == 0 {
            // Default MySQL text collation equates these keys with the
            // lower-case installation identifiers.
            s.execute_prepared(&m, &[v("m"), v("D"), v("a"), v("b")])
                .unwrap();
            if i % 4 == 0 {
                s.execute_prepared(&b, &[v("b"), v("z")]).unwrap();
            }
        }
    }
    s.commit().unwrap();
    s.reset_plan_stats();
    let result = rows(
        &mut s,
        "SELECT data_id, meter_asset_no, ed_asset_no FROM joined",
        &[],
    );
    assert_eq!(result.len(), 100);
    assert_eq!(result.iter().filter(|r| r[1] != Value::Null).count(), 50);
    assert_eq!(result.iter().filter(|r| r[2] != Value::Null).count(), 25);
    assert!(
        result
            .iter()
            .any(|r| r[1] == Value::Null && r[2] == Value::Null)
    );
    assert!(
        result
            .iter()
            .any(|r| r[1] != Value::Null && r[2] == Value::Null)
    );
    let stats = s.plan_stats();
    eprintln!("catalogue join stats: {stats:?}");
    assert!(stats.join_lookup_scans > 0, "{stats:?}");
    assert!(stats.full_scans <= 1, "{stats:?}");
}

#[test]
fn mysql_join_collation_composite_null_and_residual() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE l (id INT PRIMARY KEY, k VARCHAR(32) COLLATE utf8mb4_general_ci, n INT)",
        "CREATE TABLE r (id INT PRIMARY KEY, k VARCHAR(32) COLLATE utf8mb4_general_ci, n INT, flag INT)",
        "CREATE UNIQUE INDEX r_kn ON r(k,n)",
        "CREATE TABLE many (id INT PRIMARY KEY, k VARCHAR(32) COLLATE utf8mb4_general_ci)",
        "CREATE TABLE binary_keys (id INT PRIMARY KEY, k VARCHAR(32) COLLATE utf8mb4_bin)",
        "INSERT INTO l VALUES (1,'É',1),(2,'abc ',2),(3,NULL,1),(4,'missing',1),(5,'skip',3)",
        "INSERT INTO r VALUES (11,'e',1,1),(12,'ABC',2,1),(13,NULL,1,1),(14,'skip',3,0)",
        "INSERT INTO many VALUES (21,'e'),(22,'É'),(23,'ABC'),(24,NULL)",
        "INSERT INTO binary_keys VALUES (31,'e'),(32,'abc '),(33,NULL)",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    let ints = |pairs: &[(i64, Option<i64>)]| {
        pairs
            .iter()
            .map(|(a, b)| vec![Value::Int64(*a), b.map_or(Value::Null, Value::Int64)])
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(
            &mut s,
            "SELECT l.id, r.id FROM l LEFT JOIN r ON l.k=r.k AND l.n=r.n AND r.flag=1 ORDER BY l.id",
            &[]
        ),
        ints(&[
            (1, Some(11)),
            (2, Some(12)),
            (3, None),
            (4, None),
            (5, None)
        ])
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT l.id, many.id FROM l LEFT JOIN many ON l.k=many.k ORDER BY l.id, many.id",
            &[]
        ),
        ints(&[
            (1, Some(21)),
            (1, Some(22)),
            (2, Some(23)),
            (3, None),
            (4, None),
            (5, None)
        ])
    );
    // Different collations must retain the comparison's chosen semantics.
    assert_eq!(
        rows(
            &mut s,
            "SELECT l.id, binary_keys.id FROM l LEFT JOIN binary_keys ON l.k=binary_keys.k ORDER BY l.id",
            &[]
        ),
        ints(&[(1, None), (2, Some(32)), (3, None), (4, None), (5, None)])
    );
}
