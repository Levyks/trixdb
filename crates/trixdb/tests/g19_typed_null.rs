//! Typed NULL retention on the prepared execution path, and in-memory commit
//! durability. Not part of the source-only campaign's executed checks.

use trixdb::{DataType, Database, Domain, OwnedBind, Value};

#[test]
fn prepared_point_read_rejects_text_null_for_numeric_key() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, name VARCHAR2(20))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO items VALUES (:1, :2)",
            &[Value::Int64(1), Value::Varchar("a".into())],
        )
        .unwrap();
    let prepared = session
        .prepare("SELECT name FROM items WHERE id = :1")
        .unwrap();
    let text_null = OwnedBind::null(
        Domain::from_data_type(&DataType::Varchar { max_len: None }).unwrap(),
    );
    let rejected = session.execute_prepared_typed(&prepared, &[text_null]);
    assert!(
        rejected.is_err(),
        "a text NULL must not bind to a numeric key"
    );

    let numeric_null = OwnedBind::null(Domain::from_data_type(&DataType::Int64).unwrap());
    let execution = session
        .execute_prepared_typed(&prepared, &[numeric_null])
        .unwrap();
    let trixdb::Outcome::Rows(cursor) = execution.outcome else {
        panic!("point read returns a cursor");
    };
    assert!(cursor.into_rows().unwrap().is_empty());
}

#[test]
fn in_memory_commit_receipt_is_not_durable() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let guard = trixdb::TransactionGuard::begin(&mut session).unwrap();
    let receipt = guard.commit().unwrap();
    assert!(!receipt.durable);
}
