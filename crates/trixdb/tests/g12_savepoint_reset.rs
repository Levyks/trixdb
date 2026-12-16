//! SQL savepoints and pool reset go through `TxnState`.
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Value};

fn rows(session: &mut trixdb::Session, sql: &str) -> Vec<trixdb::Row> {
    let execution = session.execute(sql, &[]).unwrap();
    let trixdb::Outcome::Rows(cursor) = execution.outcome else {
        panic!("query returns a cursor");
    };
    cursor.into_rows().unwrap()
}

#[test]
fn rollback_to_savepoint_undoes_only_later_insert() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    session.execute("SAVEPOINT mark", &[]).unwrap();
    session.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    session.execute("ROLLBACK TO SAVEPOINT mark", &[]).unwrap();
    let kept = rows(&mut session, "SELECT id FROM t ORDER BY id");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].values[0], Value::Int64(1));
    session.execute("RELEASE SAVEPOINT mark", &[]).unwrap();
    let missing = session.execute("ROLLBACK TO SAVEPOINT mark", &[]);
    assert!(missing.is_err(), "a released savepoint is gone");
}

#[test]
fn reset_rolls_back_open_work_and_restores_opening_schema() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    session.execute("SAVEPOINT mark", &[]).unwrap();
    session.reset().unwrap();
    assert_eq!(session.config().schema, "DEFAULT");
    assert!(!session.config().autocommit);
    assert_eq!(session.config().last_insert_id, 0);
    let after = rows(&mut session, "SELECT id FROM t");
    assert!(after.is_empty());
}



