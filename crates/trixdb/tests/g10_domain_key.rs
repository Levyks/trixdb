//! Stored keys and comparisons use the same domain as assignment.

#[allow(unused_imports)]
use trixdb::{Database, SessionConfig, Value};

fn rows(session: &mut trixdb::Session, sql: &str) -> Vec<trixdb::Row> {
    let execution = session.execute(sql, &[]).unwrap();
    let trixdb::Outcome::Rows(cursor) = execution.outcome else {
        panic!("query returns a cursor");
    };
    cursor.into_rows().unwrap()
}

#[test]
fn number_primary_key_matches_an_equal_scaled_literal() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (n NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO t VALUES (5)", &[]).unwrap();
    let hit = rows(&mut session, "SELECT n FROM t WHERE n = 5.00");
    assert_eq!(hit.len(), 1);
    let miss = rows(&mut session, "SELECT n FROM t WHERE n = 6");
    assert!(miss.is_empty());
}

#[test]
fn mysql_year_comparison_uses_the_assignment_domain() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session
        .execute("CREATE TABLE y (id INT PRIMARY KEY, yr YEAR)", &[])
        .unwrap();
    session
        .execute("INSERT INTO y VALUES (1, 99)", &[])
        .unwrap();
    let stored = rows(&mut session, "SELECT yr FROM y WHERE id = 1");
    assert_eq!(stored[0].values[0], Value::Int64(1999));
    let by_full = rows(&mut session, "SELECT id FROM y WHERE yr = 1999");
    assert_eq!(by_full.len(), 1);
    let by_short = rows(&mut session, "SELECT id FROM y WHERE yr = 99");
    assert_eq!(by_short.len(), 1);
    let by_bound = session
        .execute("SELECT id FROM y WHERE yr = ?", &[Value::Int64(99)])
        .unwrap();
    let trixdb::Outcome::Rows(cursor) = by_bound.outcome else {
        panic!("query returns a cursor");
    };
    assert_eq!(cursor.into_rows().unwrap().len(), 1);
}

#[test]
fn decimal_group_by_collapses_equal_scales() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session.execute("CREATE TABLE g (n NUMBER)", &[]).unwrap();
    session.execute("INSERT INTO g VALUES (1.0)", &[]).unwrap();
    session.execute("INSERT INTO g VALUES (1.00)", &[]).unwrap();
    session.execute("INSERT INTO g VALUES (2)", &[]).unwrap();
    let grouped = rows(&mut session, "SELECT COUNT(*) FROM g GROUP BY n");
    assert_eq!(grouped.len(), 2);
}

#[test]
fn mysql_full_u64_unsigned_preserves_exact_key_and_value() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session
        .execute("CREATE TABLE u (id BIGINT UNSIGNED PRIMARY KEY)", &[])
        .unwrap();
    let max = "18446744073709551615";
    session
        .execute("INSERT INTO u VALUES (?)", &[Value::Varchar(max.into())])
        .unwrap();
    let hit = rows(&mut session, &format!("SELECT id FROM u WHERE id = {max}"));
    assert_eq!(hit.len(), 1);
    match &hit[0].values[0] {
        Value::Decimal(value) => assert_eq!(value.to_string(), max),
        other => panic!("expected exact Decimal for u64::MAX, got {other:?}"),
    }
    let over = session.execute(
        "INSERT INTO u VALUES (?)",
        &[Value::Varchar("18446744073709551616".into())],
    );
    assert!(
        over.is_err(),
        "2^64 must be rejected by the unsigned domain"
    );
}

#[test]
fn mysql_declared_width_applies_to_default_and_upsert_paths() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session
        .execute(
            "CREATE TABLE t (id INT PRIMARY KEY, v INT DEFAULT 2147483647)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO t (id) VALUES (1)", &[])
        .unwrap();
    assert!(
        session
            .execute("UPDATE t SET v = 2147483648 WHERE id = 1", &[])
            .is_err()
    );
    assert!(
        session
            .execute("UPDATE t SET v = -2147483649 WHERE id = 1", &[])
            .is_err()
    );
    session
        .execute("UPDATE t SET v = 2147483647 WHERE id = 1", &[])
        .unwrap();
    let updated = rows(&mut session, "SELECT v FROM t WHERE id = 1");
    assert_eq!(updated[0].values[0], Value::Int64(2147483647));
}

#[test]
fn mysql_bool_primary_key_writes_and_probes_one_key() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session
        .execute("CREATE TABLE b (flag BOOLEAN PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO b VALUES (TRUE)", &[]).unwrap();
    assert!(session.execute("INSERT INTO b VALUES (1)", &[]).is_err());
    assert_eq!(
        rows(&mut session, "SELECT flag FROM b WHERE flag = TRUE").len(),
        1
    );
}

#[test]
fn mysql_decimal_scale_above_precision_is_refused_at_definition() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    assert!(
        session
            .execute("CREATE TABLE d (v DECIMAL(2,5))", &[])
            .is_err()
    );
}

#[test]
fn memory_template_forks_do_not_share_catalog_or_rows() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (n NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("CREATE VIEW v AS SELECT n FROM t", &[])
        .unwrap();
    let template = db.memory_template().unwrap();
    session.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    session.execute("DROP VIEW v", &[]).unwrap();

    let first = template.fork().unwrap();
    let second = template.fork().unwrap();
    let mut first_session = first.session().unwrap();
    first_session
        .execute("INSERT INTO t VALUES (2)", &[])
        .unwrap();
    first_session
        .execute("CREATE TABLE only_first (n NUMBER)", &[])
        .unwrap();

    let mut second_session = second.session().unwrap();
    assert!(rows(&mut second_session, "SELECT n FROM v").is_empty());
    assert!(
        second_session
            .execute("SELECT n FROM only_first", &[])
            .is_err()
    );
}
