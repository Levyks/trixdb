//! READ COMMITTED restart and statement count regression cases (G17.C).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::Duration;

use trixdb::{Database, Outcome, Session, SessionConfig, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

/// The restarted attempt undoes what its triggers wrote; the sequence values
/// they took are not given back.
#[test]
fn a_restart_undoes_trigger_writes_and_keeps_sequence_values() {
    let db = Database::in_memory().unwrap();
    let mut a = db.session().unwrap();
    run(&mut a, "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)");
    run(&mut a, "CREATE TABLE log (n NUMBER PRIMARY KEY)");
    run(&mut a, "CREATE SEQUENCE q");
    run(
        &mut a,
        "CREATE TRIGGER t_bu BEFORE UPDATE ON t BEGIN INSERT INTO log VALUES (q.NEXTVAL); END;",
    );
    run(&mut a, "INSERT INTO t VALUES (1, 0)");
    a.commit().unwrap();
    run(&mut a, "UPDATE t SET v = 1 WHERE id = 1");

    let mut b = db.session_with(SessionConfig::oracle()).unwrap();
    let writer = std::thread::spawn(move || {
        run(&mut b, "UPDATE t SET v = v + 1 WHERE id = 1");
        b.commit().unwrap();
    });
    // Let the second writer reach the row lock.
    std::thread::sleep(Duration::from_millis(500));
    a.commit().unwrap();
    writer.join().unwrap();

    let Outcome::Rows(cursor) = a
        .execute("SELECT n FROM log ORDER BY n", &[])
        .unwrap()
        .outcome
    else {
        panic!("query returns a cursor");
    };
    let logged: Vec<Value> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values[0].clone())
        .collect();
    assert_eq!(logged, [Value::Int64(1), Value::Int64(3)]);
}

#[test]
fn inserts_and_merges_report_matched_and_changed() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)");
    let counts = |s: &mut Session, sql: &str| match s.execute(sql, &[]).unwrap().outcome {
        Outcome::Mutation(result) => (result.matched, result.changed),
        other => panic!("{sql} returned {other:?}"),
    };
    assert_eq!(
        counts(&mut s, "INSERT INTO t VALUES (1, 1)"),
        (Some(1), Some(1))
    );
    assert_eq!(
        counts(
            &mut s,
            "MERGE INTO t USING (SELECT 1 AS id FROM DUAL) x ON (t.id = x.id) \
             WHEN MATCHED THEN UPDATE SET v = 1"
        ),
        (Some(1), Some(0))
    );
}



