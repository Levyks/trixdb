//! Calendar bounds and filtered CASE projections over outer joins.

use trixdb::{Database, Session, Value};

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap();
}

fn rows(s: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    s.query(sql, binds)
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[test]
fn calendar_bounds_are_execution_local_and_errors_stay_lazy() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE dates (id NUMBER PRIMARY KEY, tv DATE)",
    );
    let sql = "SELECT id FROM dates WHERE tv BETWEEN TO_DATE(:1, 'YYYY-MM-DD HH24:MI:SS') AND TO_DATE(:2, 'YYYY-MM-DD HH24:MI:SS') ORDER BY id";
    let text = |v: &str| Value::Varchar(v.into());
    assert!(rows(&mut s, sql, &[text("bad"), text("bad")]).is_empty());
    run(
        &mut s,
        "INSERT INTO dates VALUES (1, TO_DATE('2026-11-04 12:34:56', 'YYYY-MM-DD HH24:MI:SS'))",
    );
    run(
        &mut s,
        "INSERT INTO dates VALUES (2, TO_DATE('2026-11-05 12:34:56', 'YYYY-MM-DD HH24:MI:SS'))",
    );
    assert_eq!(
        rows(
            &mut s,
            sql,
            &[text("2026-11-04 00:00:00"), text("2026-11-04 23:59:59")]
        ),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(
            &mut s,
            sql,
            &[text("2026-11-05 00:00:00"), text("2026-11-05 23:59:59")]
        ),
        vec![vec![Value::Int64(2)]]
    );
    assert!(
        s.query(sql, &[text("bad"), text("bad")])
            .and_then(|c| c.into_rows())
            .is_err()
    );
    // Explicit numeric models do not depend on the language. Implicit models
    // retain the session's date format and language.
    run(&mut s, "ALTER SESSION SET NLS_DATE_LANGUAGE = 'FRENCH'");
    run(&mut s, "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'");
    assert_eq!(
        rows(
            &mut s,
            "SELECT CASE WHEN TO_DATE('2026-11-04') = TO_DATE('2026-11-04', 'YYYY-MM-DD') THEN 1 ELSE 0 END FROM DUAL",
            &[]
        ),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT CASE WHEN 1 = 1 THEN TO_DATE('2026-11-04', 'YYYY-MM-DD') ELSE TO_DATE('bad', 'YYYY-MM-DD') END FROM DUAL",
            &[]
        ),
        rows(
            &mut s,
            "SELECT TO_DATE('2026-11-04', 'YYYY-MM-DD') FROM DUAL",
            &[]
        )
    );
}

#[test]
fn case_filter_preserves_discarded_unmatched_and_duplicate_rows() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE installations (id NUMBER PRIMARY KEY, discarded_at NUMBER, asset VARCHAR2(20))",
        "CREATE TABLE meters (installation_id NUMBER, asset VARCHAR2(20))",
        "CREATE TABLE boxes (asset VARCHAR2(20))",
        "INSERT INTO installations VALUES (1, NULL, 'old')",
        "INSERT INTO installations VALUES (2, 1, 'wanted')",
        "INSERT INTO installations VALUES (3, NULL, 'wanted')",
        "INSERT INTO installations VALUES (4, NULL, 'wanted')",
        "INSERT INTO meters VALUES (1, 'wanted')",
        "INSERT INTO meters VALUES (1, 'other')",
        "INSERT INTO meters VALUES (2, 'other')",
        "INSERT INTO meters VALUES (3, 'other')",
        "CREATE VIEW catalogue AS SELECT i.id, CASE WHEN i.discarded_at IS NULL THEN m.asset ELSE i.asset END AS asset FROM installations i LEFT JOIN meters m ON m.installation_id = i.id AND i.discarded_at IS NULL LEFT JOIN boxes b ON b.asset = m.asset",
    ] {
        run(&mut s, sql);
    }
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM catalogue WHERE asset = 'wanted' ORDER BY id",
            &[]
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM catalogue WHERE asset = 'other' ORDER BY id",
            &[]
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(3)]]
    );
    assert!(rows(&mut s, "SELECT id FROM catalogue WHERE asset = NULL", &[]).is_empty());
    run(&mut s, "INSERT INTO meters VALUES (2, 'second')");
    run(
        &mut s,
        "CREATE VIEW crossed AS SELECT i.id, CASE WHEN i.discarded_at IS NULL THEN m.asset ELSE i.asset END AS asset FROM installations i LEFT JOIN meters m ON m.installation_id = i.id",
    );
    // The ON clause lacks the CASE condition. Both matches for the discarded
    // installation must survive, even though neither meter has that asset.
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM crossed WHERE asset = 'wanted' ORDER BY id",
            &[]
        ),
        vec![
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(2)]
        ]
    );
}

#[test]
fn catalogue_text_filter_drives_partitioned_fact_lookup() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE installations (id NUMBER PRIMARY KEY, discarded_at NUMBER, asset VARCHAR2(20))",
        "CREATE TABLE meters (id NUMBER PRIMARY KEY, installation_id NUMBER UNIQUE, asset VARCHAR2(20) UNIQUE)",
        "CREATE TABLE facts (id NUMBER, tv DATE, v NUMBER, PRIMARY KEY (id, tv)) PARTITION BY RANGE (tv) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        "CREATE VIEW catalogue AS SELECT i.id, CASE WHEN i.discarded_at IS NULL THEN m.asset ELSE i.asset END AS asset FROM installations i LEFT JOIN meters m ON m.installation_id = i.id AND i.discarded_at IS NULL",
    ] {
        run(&mut s, sql);
    }
    for id in 0..20 {
        run(
            &mut s,
            &format!("INSERT INTO installations VALUES ({id}, NULL, 'old')"),
        );
        run(
            &mut s,
            &format!("INSERT INTO meters VALUES ({id}, {id}, 'asset{id}')"),
        );
        for day in 1..=20 {
            run(
                &mut s,
                &format!("INSERT INTO facts VALUES ({id}, DATE '2026-11-{day:02}', {day})"),
            );
        }
    }
    let sql = "SELECT f.v FROM catalogue a JOIN facts f ON a.id = f.id WHERE a.asset = 'asset0' AND f.tv BETWEEN DATE '2026-11-01' AND DATE '2026-11-20'";
    assert_eq!(rows(&mut s, sql, &[]).len(), 20);
    let plan = rows(&mut s, &format!("EXPLAIN ANALYZE {sql}"), &[]);
    let Value::Varchar(plan) = &plan[0][0] else {
        panic!("{plan:?}")
    };
    let examined = plan
        .lines()
        .find_map(|line| line.strip_prefix("SCAN ENTRIES examined="))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("{plan}"));
    assert!(examined < 200, "{plan}");
    let max_sql = "SELECT MAX(b.tv) FROM catalogue a JOIN facts b ON a.id = b.id LEFT JOIN facts f ON b.id = f.id AND b.tv = f.tv WHERE a.asset = 'asset0' AND b.tv BETWEEN DATE '2026-11-01' AND DATE '2026-11-20'";
    let actual = rows(&mut s, max_sql, &[]);
    assert_eq!(
        actual,
        rows(&mut s, "SELECT MAX(tv) FROM facts WHERE id = 0", &[])
    );
    let plan = rows(&mut s, &format!("EXPLAIN ANALYZE {max_sql}"), &[]);
    let Value::Varchar(plan) = &plan[0][0] else {
        panic!("{plan:?}")
    };
    let examined = plan
        .lines()
        .find_map(|line| line.strip_prefix("SCAN ENTRIES examined="))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("{plan}"));
    assert!(examined < 200, "{plan}");
}

#[test]
fn partitioned_join_probes_preserve_ranges_and_outer_rows() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE drivers (id NUMBER PRIMARY KEY, meter NUMBER, tv TIMESTAMP)",
        "CREATE TABLE facts (meter NUMBER, tv TIMESTAMP, v NUMBER, PRIMARY KEY (meter, tv)) PARTITION BY RANGE (tv) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        "INSERT INTO drivers VALUES (1, 7, TIMESTAMP '2026-01-15 00:00:00'), (2, 7, TIMESTAMP '2026-02-15 00:00:00'), (3, 8, TIMESTAMP '2026-03-15 00:00:00'), (4, NULL, NULL)",
        "INSERT INTO facts VALUES (7, TIMESTAMP '2026-01-15 00:00:00', 11), (7, TIMESTAMP '2026-02-15 00:00:00', 22), (7, TIMESTAMP '2026-03-15 00:00:00', 33), (8, TIMESTAMP '2026-03-15 00:00:00', 44)",
    ] {
        run(&mut s, sql);
    }
    let jan = "SELECT d.id, f.v FROM drivers d JOIN facts f ON d.meter = f.meter WHERE f.tv BETWEEN TO_TIMESTAMP(:1, 'YYYY-MM-DD HH24:MI:SS') AND TO_TIMESTAMP(:2, 'YYYY-MM-DD HH24:MI:SS') ORDER BY d.id, f.v";
    let text = |v: &str| Value::Varchar(v.into());
    assert_eq!(
        rows(
            &mut s,
            jan,
            &[text("2026-01-01 00:00:00"), text("2026-01-31 23:59:59")]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(11)],
            vec![Value::Int64(2), Value::Int64(11)]
        ]
    );
    assert_eq!(
        rows(
            &mut s,
            jan,
            &[text("2026-03-01 00:00:00"), text("2026-03-31 23:59:59")]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(33)],
            vec![Value::Int64(2), Value::Int64(33)],
            vec![Value::Int64(3), Value::Int64(44)]
        ]
    );
    // Without a time bound the same meter may match in several partitions.
    assert_eq!(
        rows(
            &mut s,
            "SELECT d.id, f.v FROM drivers d LEFT JOIN facts f ON d.meter = f.meter ORDER BY d.id, f.v DESC",
            &[]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(33)],
            vec![Value::Int64(1), Value::Int64(22)],
            vec![Value::Int64(1), Value::Int64(11)],
            vec![Value::Int64(2), Value::Int64(33)],
            vec![Value::Int64(2), Value::Int64(22)],
            vec![Value::Int64(2), Value::Int64(11)],
            vec![Value::Int64(3), Value::Int64(44)],
            vec![Value::Int64(4), Value::Null]
        ]
    );
    // The partition key itself can be supplied by the outer row.
    assert_eq!(
        rows(
            &mut s,
            "SELECT d.id, f.v FROM drivers d LEFT JOIN facts f ON d.tv = f.tv AND d.meter = f.meter ORDER BY d.id",
            &[]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(11)],
            vec![Value::Int64(2), Value::Int64(22)],
            vec![Value::Int64(3), Value::Int64(44)],
            vec![Value::Int64(4), Value::Null]
        ]
    );
}

#[test]
fn case_join_text_filters_preserve_mysql_collation_matches() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(trixdb::SessionConfig::mysql()).unwrap();
    for sql in [
        "CREATE TABLE installations (id BIGINT PRIMARY KEY, discarded_at BIGINT, asset VARCHAR(20))",
        "CREATE TABLE meters (installation_id BIGINT, asset VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, binary_asset VARCHAR(20) COLLATE utf8mb4_bin)",
        "INSERT INTO installations VALUES (1, NULL, 'old'), (2, 1, 'CAFE'), (3, NULL, 'other')",
        "INSERT INTO meters VALUES (1, 'café', 'café'), (1, 'other', 'other')",
        "CREATE VIEW catalogue AS SELECT i.id, CASE WHEN i.discarded_at IS NULL THEN m.asset ELSE i.asset END AS asset, CASE WHEN i.discarded_at IS NULL THEN m.binary_asset ELSE i.asset END AS binary_asset FROM installations i LEFT JOIN meters m ON m.installation_id = i.id AND i.discarded_at IS NULL",
    ] {
        run(&mut s, sql);
    }
    let expected = vec![vec![Value::Int64(1)], vec![Value::Int64(2)]];
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM catalogue WHERE asset = ? ORDER BY id",
            &[Value::Varchar("CAFE".into())]
        ),
        expected
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM catalogue WHERE binary_asset = ? ORDER BY id",
            &[Value::Varchar("CAFE".into())]
        ),
        vec![vec![Value::Int64(2)]]
    );
}

#[test]
fn view_scan_hints_do_not_bypass_failing_filters() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE t (id NUMBER PRIMARY KEY)",
        "INSERT INTO t VALUES (1)",
        "INSERT INTO t VALUES (2)",
        "CREATE VIEW guarded AS SELECT id FROM t WHERE 1 / (id - 1) > 0",
    ] {
        run(&mut s, sql);
    }
    assert!(
        s.query("SELECT id FROM guarded WHERE id = 2", &[])
            .and_then(|cursor| cursor.into_rows())
            .is_err()
    );
}

#[test]
fn calendar_hints_do_not_raise_before_join_matches() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE a (id NUMBER PRIMARY KEY)",
        "CREATE TABLE dates (id NUMBER PRIMARY KEY, tv DATE)",
        "INSERT INTO dates VALUES (1, TO_DATE('2026-11-04', 'YYYY-MM-DD'))",
    ] {
        run(&mut s, sql);
    }
    let sql =
        "SELECT d.id FROM dates d JOIN a ON a.id = d.id WHERE d.tv >= TO_DATE(:1, 'YYYY-MM-DD')";
    let bad = [Value::Varchar("bad".into())];
    run(&mut s, "INSERT INTO a VALUES (2)");
    assert!(rows(&mut s, sql, &bad).is_empty());
    run(&mut s, "INSERT INTO a VALUES (1)");
    assert!(
        s.query(sql, &bad)
            .and_then(|cursor| cursor.into_rows())
            .is_err()
    );
}

#[test]
fn partitioned_join_preserves_broad_and_bound_counts() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE meters (id NUMBER PRIMARY KEY)",
        "CREATE TABLE readings (id NUMBER NOT NULL, tv DATE NOT NULL, PRIMARY KEY (id, tv)) PARTITION BY RANGE(tv) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        "INSERT INTO meters VALUES (1), (2), (3)",
        "INSERT INTO readings VALUES (1, TO_DATE('2026-11-01', 'YYYY-MM-DD')), (1, TO_DATE('2026-12-01', 'YYYY-MM-DD')), (2, TO_DATE('2026-12-02', 'YYYY-MM-DD'))",
    ] {
        run(&mut s, sql);
    }
    assert_eq!(
        rows(
            &mut s,
            "SELECT COUNT(*) FROM meters m JOIN readings r ON r.id = m.id",
            &[]
        ),
        vec![vec![Value::Int64(3)]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT m.id, COUNT(*) FROM meters m LEFT JOIN readings r ON r.id = m.id GROUP BY m.id ORDER BY m.id",
            &[]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(2)],
            vec![Value::Int64(2), Value::Int64(1)],
            vec![Value::Int64(3), Value::Int64(1)]
        ]
    );
    let sql = "SELECT COUNT(*) FROM meters m JOIN readings r ON r.id = m.id WHERE r.tv >= TO_DATE(:1, 'YYYY-MM-DD') AND r.tv < TO_DATE(:2, 'YYYY-MM-DD')";
    let text = |s: &str| Value::Varchar(s.into());
    let plan = rows(
        &mut s,
        &format!("EXPLAIN ANALYZE {sql}"),
        &[text("2026-12-01"), text("2027-01-01")],
    );
    assert!(
        matches!(&plan[0][0], Value::Varchar(plan) if plan.contains("partitions_pruned=1")),
        "{plan:?}"
    );
    assert_eq!(
        rows(&mut s, sql, &[text("2026-12-01"), text("2027-01-01")]),
        vec![vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows(&mut s, sql, &[text("2026-11-01"), text("2026-12-01")]),
        vec![vec![Value::Int64(1)]]
    );
}
