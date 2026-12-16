//! Definition provenance and diagnostic origin regression cases (G13).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, Session, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

/// A condition that carries no message of its own still names the definitions
/// it left.
#[test]
fn nested_failures_name_their_definitions() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    run(
        &mut s,
        "CREATE PROCEDURE inner_p IS BEGIN INSERT INTO t VALUES (1); END;",
    );
    run(&mut s, "CREATE PROCEDURE outer_p IS BEGIN inner_p; END;");
    run(&mut s, "INSERT INTO t VALUES (1)");
    let failed = s.execute("CALL outer_p()", &[]).map(|_| ());
    assert!(matches!(failed, Err(DbError::UniqueViolation(_))));
    let origin = s.last_fault_context().origin;
    assert_eq!(origin.len(), 2);
    assert!(origin[0].definition.ends_with(".INNER_P"));
    assert!(origin[0].span.is_some());
    assert!(origin[1].definition.ends_with(".OUTER_P"));
    run(&mut s, "SELECT 1 FROM DUAL");
    assert!(s.last_fault_context().origin.is_empty());
}

#[test]
fn a_dropped_reference_or_column_makes_objects_invalid() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, extra NUMBER)",
    );
    run(&mut s, "CREATE VIEW v AS SELECT id, extra FROM t");
    run(&mut s, "CREATE TABLE gone (id NUMBER PRIMARY KEY)");
    run(&mut s, "CREATE PROCEDURE p IS BEGIN DELETE FROM gone; END;");
    run(&mut s, "ALTER TABLE t DROP COLUMN extra");
    run(&mut s, "DROP TABLE gone");
    let cursor = s
        .query(
            "SELECT status FROM user_objects WHERE object_name IN ('V', 'P') ORDER BY object_name",
            &[],
        )
        .unwrap();
    let statuses: Vec<Value> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values[0].clone())
        .collect();
    assert_eq!(
        statuses,
        [
            Value::Varchar("INVALID".into()),
            Value::Varchar("INVALID".into())
        ]
    );
}

#[test]
fn view_failures_point_into_the_stored_query() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, extra NUMBER)",
    );
    run(&mut s, "CREATE VIEW v AS SELECT id, extra FROM t");
    run(&mut s, "ALTER TABLE t DROP COLUMN extra");
    let failed = s.query("SELECT * FROM v", &[]).map(|_| ());
    assert!(matches!(failed, Err(DbError::InvalidObject(_))));
    let origin = s.last_fault_context().origin;
    let span = origin[0].span.expect("a range in the view query");
    // The stored query is the text after `AS`.
    assert!(span.start < span.end);
}

#[test]
fn check_and_default_failures_name_the_definition() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE SEQUENCE q");
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER DEFAULT q.NEXTVAL PRIMARY KEY, n NUMBER)",
    );
    run(&mut s, "DROP SEQUENCE q");
    let failed = s.execute("INSERT INTO t (n) VALUES (1)", &[]).map(|_| ());
    // The condition keeps its own vendor code; the definition is named beside it.
    assert!(
        matches!(&failed, Err(error) if !matches!(error, DbError::InvalidObject(_))),
        "{failed:?}"
    );
    let origin = s.last_fault_context().origin;
    assert!(
        origin[0].definition.starts_with("default of "),
        "{origin:?}"
    );
}

/// A cached default still reads the clock and the caller of each statement.
#[test]
fn cached_defaults_follow_the_statement() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, at TIMESTAMP DEFAULT SYSTIMESTAMP, \
         who VARCHAR2(30) DEFAULT USER)",
    );
    run(&mut s, "INSERT INTO t (id) VALUES (1)");
    std::thread::sleep(std::time::Duration::from_millis(5));
    run(&mut s, "INSERT INTO t (id) VALUES (2)");
    let rows = s
        .query("SELECT at, who FROM t ORDER BY id", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_ne!(rows[0].values[0], rows[1].values[0]);
    assert_eq!(rows[0].values[1], rows[1].values[1]);
}

/// A definition keeps the owner id it was given; one written before its schema
/// had a user takes that user's id when the user is created.
#[test]
fn a_later_user_takes_over_the_definitions_of_its_schema() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE app.t (id NUMBER PRIMARY KEY)");
    run(&mut s, "CREATE VIEW app.v AS SELECT id FROM app.t");
    run(&mut s, "CREATE USER app IDENTIFIED BY \"Secret_123\"");
    run(&mut s, "SELECT * FROM app.v");
    run(&mut s, "DROP USER app CASCADE");
    run(&mut s, "CREATE USER app IDENTIFIED BY \"Secret_123\"");
    assert!(s.query("SELECT * FROM app.v", &[]).is_err());
}

/// A default that reads a variable is kept per value of the variable.
#[test]
fn a_cached_default_follows_the_variable_it_reads() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(trixdb::SessionConfig::mysql()).unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id INT PRIMARY KEY, n INT DEFAULT (@v))",
    );
    run(&mut s, "SET @v = 1");
    run(&mut s, "INSERT INTO t (id) VALUES (1)");
    run(&mut s, "SET @v = 2");
    run(&mut s, "INSERT INTO t (id) VALUES (2)");
    let rows = s
        .query("SELECT n FROM t ORDER BY id", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_ne!(rows[0].values[0], rows[1].values[0]);
}



