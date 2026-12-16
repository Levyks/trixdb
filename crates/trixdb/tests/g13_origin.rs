//! Definition provenance and diagnostic origin regression cases (G13).
//! Not executed during the source-only campaign.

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
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY, extra NUMBER)");
    run(&mut s, "CREATE VIEW v AS SELECT id, extra FROM t");
    run(&mut s, "CREATE TABLE gone (id NUMBER PRIMARY KEY)");
    run(
        &mut s,
        "CREATE PROCEDURE p IS BEGIN DELETE FROM gone; END;",
    );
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
