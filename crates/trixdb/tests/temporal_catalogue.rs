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
