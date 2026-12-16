//! Dependency edges follow views, triggers and routines through later
//! creation and replacement (G11.B).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Session, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn edges(session: &mut Session, table: &str) -> Vec<String> {
    session
        .query(
            &format!(
                "SELECT name FROM user_dependencies WHERE referenced_name = '{table}' ORDER BY name"
            ),
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| match &row.values[0] {
            Value::Varchar(name) => name.clone(),
            other => panic!("name expected, got {other:?}"),
        })
        .collect()
}

#[test]
fn edges_track_replacement_later_creation_and_drop() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE a (id NUMBER)");
    run(&mut s, "CREATE TABLE b (id NUMBER)");
    run(&mut s, "CREATE VIEW v1 AS SELECT id FROM a");
    run(&mut s, "CREATE VIEW v2 AS SELECT id FROM v1");
    assert_eq!(edges(&mut s, "A"), ["V1", "V2"]);
    // Replacing v1 moves the view that reads through it as well.
    run(&mut s, "CREATE OR REPLACE VIEW v1 AS SELECT id FROM b");
    assert!(edges(&mut s, "A").is_empty());
    assert_eq!(edges(&mut s, "B"), ["V1", "V2"]);
    // A table created again under the name picks its dependents up.
    run(&mut s, "DROP TABLE b");
    run(&mut s, "CREATE TABLE b (id NUMBER)");
    assert_eq!(edges(&mut s, "B"), ["V1", "V2"]);
    run(&mut s, "DROP VIEW v2");
    assert_eq!(edges(&mut s, "B"), ["V1"]);
}

#[test]
fn renaming_a_column_moves_its_comment_text_only() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE c (old NUMBER)");
    run(&mut s, "COMMENT ON COLUMN c.old IS 'kept'");
    run(&mut s, "ALTER TABLE c RENAME COLUMN old TO renamed");
    let rows = s
        .query(
            "SELECT comments FROM user_col_comments WHERE table_name = 'C' AND column_name = 'RENAMED'",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows[0].values[0], Value::Varchar("kept".into()));
}



