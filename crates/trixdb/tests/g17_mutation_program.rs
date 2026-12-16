//! Referential actions, compiled writes, RETURNING and stored definitions.
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, Outcome, Session, SessionConfig, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn column(session: &mut Session, sql: &str) -> Vec<Value> {
    let Outcome::Rows(cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("query returns a cursor");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values[0].clone())
        .collect()
}

fn ints(values: &[i64]) -> Vec<Value> {
    values.iter().map(|value| Value::Int64(*value)).collect()
}

fn family(session: &mut Session) {
    run(session, "CREATE TABLE p (id NUMBER PRIMARY KEY)");
    run(
        session,
        "CREATE TABLE c (id NUMBER PRIMARY KEY, \
         p_id NUMBER REFERENCES p (id) ON DELETE CASCADE)",
    );
    run(
        session,
        "CREATE TABLE n (id NUMBER PRIMARY KEY, \
         p_id NUMBER REFERENCES p (id) ON DELETE SET NULL)",
    );
    run(session, "CREATE TABLE audit_log (tag VARCHAR2(10))");
    run(
        session,
        "CREATE TRIGGER c_gone AFTER DELETE ON c FOR EACH ROW \
         BEGIN INSERT INTO audit_log VALUES ('cascade'); END;",
    );
    run(
        session,
        "CREATE TRIGGER n_nulled AFTER UPDATE ON n FOR EACH ROW \
         BEGIN INSERT INTO audit_log VALUES ('setnull'); END;",
    );
    run(session, "INSERT INTO p VALUES (1)");
    run(session, "INSERT INTO c VALUES (10, 1)");
    run(session, "INSERT INTO n VALUES (20, 1)");
}

#[test]
fn referential_actions_fire_child_triggers() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    family(&mut s);
    run(&mut s, "DELETE FROM p WHERE id = 1");
    assert_eq!(column(&mut s, "SELECT COUNT(*) FROM audit_log"), ints(&[2]));
    assert_eq!(column(&mut s, "SELECT COUNT(*) FROM c"), ints(&[0]));
    assert_eq!(column(&mut s, "SELECT p_id FROM n"), vec![Value::Null]);
}

#[test]
fn replacing_a_parent_key_does_not_run_on_delete_actions() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    family(&mut s);
    assert!(matches!(
        s.execute("UPDATE p SET id = 2 WHERE id = 1", &[]),
        Err(DbError::ForeignKeyChildExists(_))
    ));
    assert_eq!(column(&mut s, "SELECT COUNT(*) FROM c"), ints(&[1]));
}

#[test]
fn a_prepared_update_reuses_its_program_with_new_parameters_and_cuts() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)");
    run(&mut s, "INSERT INTO t VALUES (1, 0)");
    run(&mut s, "INSERT INTO t VALUES (2, 0)");
    for (id, v) in [(1, 5), (2, 6)] {
        s.execute(
            "UPDATE t SET v = :1 WHERE id = :2",
            &[Value::Int64(v), Value::Int64(id)],
        )
        .unwrap();
    }
    assert_eq!(column(&mut s, "SELECT v FROM t ORDER BY id"), ints(&[5, 6]));
    // A new cut: the constraint added since must apply.
    run(&mut s, "ALTER TABLE t ADD CONSTRAINT small CHECK (v < 10)");
    assert!(
        s.execute(
            "UPDATE t SET v = :1 WHERE id = :2",
            &[Value::Int64(50), Value::Int64(1)]
        )
        .is_err()
    );
}

#[test]
fn returning_into_sees_the_trigger_adjusted_row() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)");
    run(&mut s, "CREATE TABLE seen (v NUMBER)");
    run(
        &mut s,
        "CREATE TRIGGER t_bump BEFORE INSERT OR UPDATE ON t FOR EACH ROW \
         BEGIN :NEW.v := :NEW.v + 100; END;",
    );
    run(
        &mut s,
        "DECLARE x NUMBER; BEGIN \
         INSERT INTO t VALUES (1, 1) RETURNING v INTO x; INSERT INTO seen VALUES (x); \
         UPDATE t SET v = 2 WHERE id = 1 RETURNING v INTO x; INSERT INTO seen VALUES (x); \
         DELETE FROM t WHERE id = 1 RETURNING v INTO x; INSERT INTO seen VALUES (x); \
         END;",
    );
    assert_eq!(
        column(&mut s, "SELECT v FROM seen ORDER BY v"),
        ints(&[101, 102, 102])
    );
    // A client receives the trigger-adjusted value as a row.
    assert_eq!(
        column(&mut s, "INSERT INTO t VALUES (2, 2) RETURNING v"),
        ints(&[102])
    );
}

#[test]
fn a_row_trigger_reads_the_currval_of_its_own_row() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE SEQUENCE ids");
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    run(&mut s, "CREATE TABLE seen (v NUMBER)");
    run(
        &mut s,
        "CREATE TRIGGER t_seen AFTER INSERT ON t FOR EACH ROW \
         BEGIN INSERT INTO seen SELECT ids.CURRVAL FROM dual; END;",
    );
    run(&mut s, "INSERT INTO t VALUES (ids.NEXTVAL)");
    run(&mut s, "INSERT INTO t VALUES (ids.NEXTVAL)");
    assert_eq!(
        column(&mut s, "SELECT v FROM seen ORDER BY v"),
        ints(&[1, 2])
    );
}

#[test]
fn a_view_is_invalid_only_while_its_table_is_missing() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER)");
    run(&mut s, "CREATE VIEW v AS SELECT id FROM t");
    let status = "SELECT status FROM user_objects WHERE object_name = 'V'";
    run(&mut s, "DROP TABLE t");
    assert_eq!(
        column(&mut s, status),
        vec![Value::Varchar("INVALID".into())]
    );
    run(&mut s, "CREATE TABLE t (id NUMBER)");
    assert_eq!(column(&mut s, status), vec![Value::Varchar("VALID".into())]);
    run(&mut s, "SELECT id FROM v");
}

#[test]
fn a_mysql_session_calls_stored_oracle_units() {
    let db = Database::in_memory().unwrap();
    let mut oracle = db.session().unwrap();
    run(&mut oracle, "CREATE TABLE t (v NUMBER)");
    run(
        &mut oracle,
        "CREATE FUNCTION twice(n NUMBER) RETURN NUMBER IS BEGIN RETURN n * 2; END;",
    );
    run(
        &mut oracle,
        "CREATE PROCEDURE put(n NUMBER) IS BEGIN INSERT INTO t VALUES (n); END;",
    );
    let mut mysql = db.session_with(SessionConfig::mysql()).unwrap();
    run(&mut mysql, "CALL put(21)");
    assert_eq!(column(&mut mysql, "SELECT twice(v) FROM t"), ints(&[42]));
}



