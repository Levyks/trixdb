//! In-place UPDATE of a non-key column must keep the secondary index.
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Value};

#[test]
fn update_non_key_column_keeps_secondary_index() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE items (
                id NUMBER PRIMARY KEY,
                name VARCHAR2(20),
                note VARCHAR2(20)
            )",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX items_name ON items (name)", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 'a', 'old')", &[])
        .unwrap();
    session
        .execute("UPDATE items SET note = 'new' WHERE id = 1", &[])
        .unwrap();
    let execution = session
        .execute("SELECT note FROM items WHERE name = 'a'", &[])
        .unwrap();
    let trixdb::Outcome::Rows(cursor) = execution.outcome else {
        panic!("indexed read returns a cursor");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values[0], Value::Varchar("new".into()));
}



