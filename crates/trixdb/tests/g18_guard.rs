//! Guarded transaction and savepoint regression cases (G18.C).
//! Not executed during the source-only campaign.

use trixdb::{Database, Session, TransactionGuard, Value, params};

fn count(session: &mut Session) -> Value {
    let cursor = session.query("SELECT COUNT(*) FROM t", &[]).unwrap();
    cursor.into_rows().unwrap()[0].values[0].clone()
}

fn database() -> (Database, Session) {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[]).unwrap();
    s.execute("CREATE PROCEDURE keep_it IS BEGIN COMMIT; END;", &[])
        .unwrap();
    s.execute("CREATE PROCEDURE lose_it IS BEGIN ROLLBACK; END;", &[])
        .unwrap();
    (db, s)
}

#[test]
fn stored_code_cannot_end_a_guarded_transaction() {
    let (_db, mut s) = database();
    let mut tx = TransactionGuard::begin(&mut s).unwrap();
    // Also as the first statement, before the guard holds a snapshot.
    assert!(tx.execute("CALL keep_it()", params![]).is_err());
    tx.execute("INSERT INTO t VALUES (1)", params![]).unwrap();
    assert!(tx.execute("CALL keep_it()", params![]).is_err());
    assert!(tx.execute("CALL lose_it()", params![]).is_err());
    tx.rollback().unwrap();
    assert_eq!(count(&mut s), Value::Int64(0));
}

#[test]
fn savepoint_guards_nest_release_and_roll_back() {
    let (_db, mut s) = database();
    let mut tx = TransactionGuard::begin(&mut s).unwrap();
    tx.execute("INSERT INTO t VALUES (1)", params![]).unwrap();
    {
        let mut outer = tx.savepoint("a").unwrap();
        outer.execute("INSERT INTO t VALUES (2)", params![]).unwrap();
        {
            let mut inner = outer.savepoint("a").unwrap();
            inner.execute("INSERT INTO t VALUES (3)", params![]).unwrap();
            inner.release().unwrap();
        }
        {
            let mut inner = outer.savepoint("b").unwrap();
            inner.execute("INSERT INTO t VALUES (4)", params![]).unwrap();
            // Dropped unsettled: 4 is undone.
        }
        outer.release().unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(count(&mut s), Value::Int64(3));
}
