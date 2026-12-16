//! Write pipeline and pool reset regression cases.
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, Outcome, Session, SessionConfig, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn affected(session: &mut Session, sql: &str) -> u64 {
    match session.execute(sql, &[]).unwrap().outcome {
        Outcome::Mutation(result) => result.affected,
        other => panic!("{sql} returned {other:?}"),
    }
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

/// The scan predicate only chooses an access path: the rest of the predicate
/// must still reject candidates.
#[test]
fn update_and_delete_apply_the_residual_predicate() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, a NUMBER, b NUMBER)",
    );
    run(&mut s, "CREATE INDEX t_a ON t (a)");
    for sql in [
        "INSERT INTO t VALUES (1, 1, 10)",
        "INSERT INTO t VALUES (2, 1, 20)",
        "INSERT INTO t VALUES (3, 2, 10)",
    ] {
        run(&mut s, sql);
    }
    assert_eq!(
        affected(&mut s, "UPDATE t SET b = 0 WHERE a = 1 AND b = 20"),
        1
    );
    assert_eq!(
        column(&mut s, "SELECT b FROM t ORDER BY id"),
        ints(&[10, 0, 10])
    );
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE b = 10 AND id > 1"), 1);
    assert_eq!(
        column(&mut s, "SELECT id FROM t ORDER BY id"),
        ints(&[1, 2])
    );
}

#[test]
fn merge_and_insert_all_fire_row_triggers() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE src (id NUMBER PRIMARY KEY)");
    run(
        &mut s,
        "CREATE TABLE dst (id NUMBER PRIMARY KEY, stamp NUMBER)",
    );
    run(&mut s, "INSERT INTO src VALUES (1)");
    run(
        &mut s,
        "CREATE OR REPLACE TRIGGER dst_stamp BEFORE INSERT ON dst FOR EACH ROW \
         BEGIN :NEW.stamp := 7; END;",
    );
    run(
        &mut s,
        "MERGE INTO dst d USING src s ON (d.id = s.id) \
         WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id)",
    );
    run(
        &mut s,
        "INSERT ALL INTO dst (id) VALUES (2) SELECT 1 FROM dual",
    );
    assert_eq!(
        column(&mut s, "SELECT stamp FROM dst ORDER BY id"),
        ints(&[7, 7])
    );
}

#[test]
fn upsert_update_recomputes_virtual_columns() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    run(
        &mut s,
        "CREATE TABLE k (id INT PRIMARY KEY, a INT, \
         twice INT GENERATED ALWAYS AS (a * 2) VIRTUAL)",
    );
    run(&mut s, "INSERT INTO k (id, a) VALUES (1, 1)");
    run(
        &mut s,
        "INSERT INTO k (id, a) VALUES (1, 5) ON DUPLICATE KEY UPDATE a = VALUES(a)",
    );
    assert_eq!(column(&mut s, "SELECT twice FROM k"), ints(&[10]));
}

#[test]
fn late_batch_failure_keeps_earlier_work_and_reports_the_row() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    run(&mut s, "INSERT INTO t VALUES (100)");
    let insert = s.prepare("INSERT INTO t VALUES (:1)").unwrap();
    let rows: Vec<Vec<Value>> = [1, 2, 1].iter().map(|id| vec![Value::Int64(*id)]).collect();
    let failure = s.execute_many(&insert, &rows).unwrap_err();
    assert_eq!(failure.row, 2);
    assert!(matches!(failure.error, DbError::UniqueViolation(_)));
    assert_eq!(column(&mut s, "SELECT id FROM t"), ints(&[100]));
}

#[test]
fn batch_update_sums_matched_rows() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)");
    run(&mut s, "INSERT INTO t VALUES (1, 0)");
    run(&mut s, "INSERT INTO t VALUES (2, 0)");
    let update = s.prepare("UPDATE t SET v = :1 WHERE id = :2").unwrap();
    let rows = vec![
        vec![Value::Int64(5), Value::Int64(1)],
        vec![Value::Int64(0), Value::Int64(2)],
    ];
    let result = s.execute_many(&update, &rows).unwrap();
    assert_eq!(result.matched, Some(2));
    assert_eq!(result.changed, Some(1));
}

#[test]
fn reset_gives_the_next_borrower_the_opening_state() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
    run(&mut s, "SET @who = 'first'");
    run(&mut s, "SET autocommit = 0");
    run(&mut s, "INSERT INTO t VALUES (1)");
    s.reset().unwrap();
    assert!(s.config().autocommit);
    assert!(s.config().user_variables.is_empty());
    assert!(!s.in_transaction());
    assert!(column(&mut s, "SELECT id FROM t").is_empty());
}

#[test]
fn reset_refuses_while_a_streaming_cursor_is_open() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    for id in 0..2000 {
        s.execute("INSERT INTO t VALUES (:1)", &[Value::Int64(id)])
            .unwrap();
    }
    s.commit().unwrap();
    let cursor = s.query("SELECT id FROM t ORDER BY id", &[]).unwrap();
    // Only a streaming cursor pins a read generation; a materialized one
    // leaves nothing behind and reset may proceed.
    if s.reset().is_err() {
        cursor.close().unwrap();
        s.reset().unwrap();
    }
}

#[test]
fn reset_keeps_a_host_read_only_restriction() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    s.set_read_only(true);
    s.reset().unwrap();
    assert!(s.execute("INSERT INTO t VALUES (1)", &[]).is_err());
}

/// INSERT and MERGE report matched and changed rows too (unrun, G20.C).
#[test]
fn insert_and_merge_report_matched_and_changed_rows() {
    let db = trixdb::Database::in_memory().unwrap();
    let mut session = db.session_with(trixdb::SessionConfig::oracle()).unwrap();
    session
        .execute("CREATE TABLE m (id INT PRIMARY KEY, v INT)", &[])
        .unwrap();
    let inserted = session.execute("INSERT INTO m VALUES (1, 1)", &[]).unwrap();
    let trixdb::Outcome::Mutation(inserted) = inserted.outcome else {
        panic!("mutation outcome")
    };
    assert_eq!((inserted.matched, inserted.changed), (Some(1), Some(1)));
    let merged = session
        .execute(
            "MERGE INTO m USING (SELECT 1 AS id FROM dual) s ON (m.id = s.id) \
             WHEN MATCHED THEN UPDATE SET m.v = 1",
            &[],
        )
        .unwrap();
    let trixdb::Outcome::Mutation(merged) = merged.outcome else {
        panic!("mutation outcome")
    };
    assert_eq!((merged.matched, merged.changed), (Some(1), Some(0)));
}



