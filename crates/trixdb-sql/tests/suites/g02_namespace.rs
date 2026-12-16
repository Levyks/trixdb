//! G02: MySQL namespace DDL must not be partially destructive.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_sql::{Engine, Session, SessionConfig};

fn session() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::mysql());
    (engine, session)
}

fn count(session: &mut Session, sql: &str) -> usize {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    match execution.outcome {
        trixdb_sql::prepared::Outcome::Rows(rows) => rows.into_rows().unwrap().len(),
        _ => panic!("rows expected"),
    }
}

#[test]
fn drop_database_with_objects_is_rejected_without_changing_anything() {
    let (_engine, mut s) = session();
    s.execute("CREATE DATABASE keep", &[]).unwrap();
    s.execute("CREATE TABLE keep.a (id INT PRIMARY KEY)", &[])
        .unwrap();
    s.execute("CREATE TABLE keep.b (id INT PRIMARY KEY, a INT)", &[])
        .unwrap();
    s.execute("INSERT INTO keep.a VALUES (1)", &[]).unwrap();
    s.execute("COMMIT", &[]).unwrap();
    let err = s
        .execute("DROP DATABASE keep", &[])
        .expect_err("non-atomic drop must be refused");
    assert!(err.to_string().contains("keep"), "{err}");
    // Nothing was dropped: namespace and every table survive with their rows.
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'keep'"), 1);
    assert_eq!(count(&mut s, "SELECT * FROM keep.a"), 1);
    assert_eq!(count(&mut s, "SELECT * FROM keep.b"), 0);
}

#[test]
fn drop_empty_database_still_works_and_is_repeatable_with_if_exists() {
    let (_engine, mut s) = session();
    s.execute("CREATE DATABASE gone", &[]).unwrap();
    s.execute("DROP DATABASE gone", &[]).unwrap();
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'gone'"), 0);
    s.execute("DROP DATABASE IF EXISTS gone", &[]).unwrap();
    assert!(s.execute("DROP DATABASE gone", &[]).is_err());
}

fn ids(session: &mut Session, sql: &str) -> Vec<i64> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let trixdb_sql::prepared::Outcome::Rows(rows) = execution.outcome else {
        panic!("rows")
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| match r.values[0] {
            trixdb_core::Value::Int64(n) => n,
            ref other => panic!("{other:?}"),
        })
        .collect()
}

fn changed(e: &trixdb_engine::result::Execution) -> u64 {
    match &e.outcome {
        trixdb_sql::prepared::Outcome::Mutation(m) => m.affected,
        other => panic!("{other:?}"),
    }
}

/// Ordered/limited MySQL UPDATE and DELETE, checked against MariaDB 11.8.10 and
/// MySQL 8.4.13 (G02 probe): rows are chosen after the full predicate, NULL
/// sorts lowest, and UPDATE reports rows *changed*, not rows matched.
#[test]
fn ordered_limited_dml_and_changed_row_counts() {
    let (_engine, mut s) = session();
    s.execute("CREATE TABLE o (id INT PRIMARY KEY, k INT, v INT)", &[])
        .unwrap();
    for (id, k) in [(1, "NULL"), (2, "5"), (3, "5"), (4, "1"), (5, "9")] {
        s.execute(&format!("INSERT INTO o VALUES ({id}, {k}, 0)"), &[])
            .unwrap();
    }
    s.execute("COMMIT", &[]).unwrap();
    // Predicate first, then ORDER BY, then LIMIT: k=5 rows are ids 2 and 3.
    let u = s
        .execute(
            "UPDATE o SET v = 1 WHERE k >= 5 ORDER BY k DESC, id DESC LIMIT 2",
            &[],
        )
        .unwrap();
    assert_eq!(changed(&u), 2);
    assert_eq!(
        ids(&mut s, "SELECT id FROM o WHERE v = 1 ORDER BY id"),
        vec![3, 5]
    );
    // NULL sorts lowest ascending, so id 1 goes first.
    let u = s
        .execute("UPDATE o SET v = 2 ORDER BY k LIMIT 1", &[])
        .unwrap();
    assert_eq!(changed(&u), 1);
    assert_eq!(ids(&mut s, "SELECT id FROM o WHERE v = 2"), vec![1]);
    // Rewriting the same value changes nothing.
    let u = s.execute("UPDATE o SET v = 2 WHERE id = 1", &[]).unwrap();
    assert_eq!(changed(&u), 0);
    let u = s
        .execute("UPDATE o SET v = 2 WHERE id IN (1, 2)", &[])
        .unwrap();
    assert_eq!(changed(&u), 1);
    let d = s
        .execute("DELETE FROM o WHERE k IS NOT NULL ORDER BY k LIMIT 2", &[])
        .unwrap();
    assert_eq!(changed(&d), 2);
    assert_eq!(ids(&mut s, "SELECT id FROM o ORDER BY id"), vec![1, 3, 5]);
}

fn first_text(session: &mut Session, sql: &str) -> String {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let trixdb_sql::prepared::Outcome::Rows(rows) = execution.outcome else {
        panic!("rows")
    };
    match &rows.into_rows().unwrap()[0].values[0] {
        trixdb_core::Value::Varchar(t) => t.clone(),
        other => panic!("{other:?}"),
    }
}

/// ALTER must keep the declared MySQL type and its enforcement in step with
/// the canonical type (reference: MODIFY to BIGINT reports `bigint` and
/// accepts values beyond the old INT range; ADD COLUMN backfills the default).
#[test]
fn alter_keeps_declared_type_and_backfill_consistent() {
    let (_engine, mut s) = session();
    s.execute("CREATE TABLE a (id INT PRIMARY KEY, c INT)", &[])
        .unwrap();
    s.execute("INSERT INTO a VALUES (1, 7)", &[]).unwrap();
    s.execute("ALTER TABLE a MODIFY c BIGINT", &[]).unwrap();
    assert_eq!(
        first_text(
            &mut s,
            "SELECT COLUMN_TYPE FROM information_schema.columns WHERE table_name='a' AND column_name='c'"
        ),
        "bigint"
    );
    s.execute("INSERT INTO a VALUES (2, 3000000000)", &[])
        .expect("BIGINT holds 3e9 after MODIFY");
    s.execute("ALTER TABLE a ADD COLUMN d TINYINT NOT NULL DEFAULT 5", &[])
        .unwrap();
    assert_eq!(ids(&mut s, "SELECT d FROM a ORDER BY id"), vec![5, 5]);
    assert!(
        s.execute("INSERT INTO a VALUES (3, 1, 300)", &[]).is_err(),
        "TINYINT rejects 300"
    );
    // Narrowing with data that does not fit is refused and changes nothing.
    assert!(s.execute("ALTER TABLE a MODIFY c INT", &[]).is_err());
    assert_eq!(
        first_text(
            &mut s,
            "SELECT COLUMN_TYPE FROM information_schema.columns WHERE table_name='a' AND column_name='c'"
        ),
        "bigint"
    );
}

/// Reproduces the interrupted DROP DATABASE. The per-object loop visits
/// tables in name order: a1..a6 are dropped, then `p_parent` (still
/// referenced by `z_child`) fails with a foreign-key error. Expected: nothing
/// changes, so every table keeps its rows.
#[test]
fn drop_database_midway_failure_changes_nothing() {
    let (_engine, mut s) = session();
    s.execute("CREATE DATABASE mid", &[]).unwrap();
    for t in ["a1", "a2", "a3", "a4", "a5", "a6"] {
        s.execute(&format!("CREATE TABLE mid.{t} (id INT PRIMARY KEY)"), &[])
            .unwrap();
        s.execute(&format!("INSERT INTO mid.{t} VALUES (1)"), &[])
            .unwrap();
    }
    s.execute("CREATE TABLE mid.p_parent (id INT PRIMARY KEY)", &[])
        .unwrap();
    s.execute("CREATE TABLE mid.z_child (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES mid.p_parent(id))", &[])
        .unwrap();
    s.execute("INSERT INTO mid.p_parent VALUES (1)", &[])
        .unwrap();
    s.execute("COMMIT", &[]).unwrap();

    assert!(s.execute("DROP DATABASE mid", &[]).is_err());
    for t in ["a1", "a2", "a3", "a4", "a5", "a6"] {
        assert_eq!(
            count(&mut s, &format!("SELECT * FROM mid.{t}")),
            1,
            "{t} must survive a failed drop"
        );
    }
    assert_eq!(count(&mut s, "SELECT * FROM mid.p_parent"), 1);
    assert_eq!(count(&mut s, "SELECT * FROM mid.z_child"), 0);
}


use trixdb_sql::EngineExt as _;
