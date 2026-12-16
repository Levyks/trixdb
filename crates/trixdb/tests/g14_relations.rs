//! Typed virtual relations: column and filter pushdown keep the answers of a
//! full scan (G14.D).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Session, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    session
        .query(sql, &[])
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn text(value: &str) -> Value {
    Value::Varchar(value.into())
}

#[test]
fn pushed_columns_and_filters_match_an_unpushed_scan() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE a (x NUMBER NOT NULL, CONSTRAINT a_pos CHECK (x > 0))",
    );
    run(&mut s, "CREATE TABLE b (y NUMBER)");
    run(&mut s, "CREATE VIEW v AS SELECT x FROM a");

    assert_eq!(
        rows(
            &mut s,
            "SELECT table_name FROM user_tables WHERE table_name = 'A'"
        ),
        vec![vec![text("A")]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT column_name FROM user_tab_columns \
             WHERE table_name IN ('B', 'V') ORDER BY column_name"
        ),
        vec![vec![text("X")], vec![text("Y")]]
    );
    // A column only the filter reads is still produced.
    assert_eq!(
        rows(
            &mut s,
            "SELECT object_name FROM user_objects WHERE status = 'VALID' AND object_name = 'V'"
        ),
        vec![vec![text("V")]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT column_name FROM user_cons_columns WHERE constraint_name = 'A_POS'"
        ),
        vec![vec![text("X")]]
    );
    // A wildcard in any branch reads every column.
    let all = rows(
        &mut s,
        "SELECT * FROM user_tables WHERE table_name = 'A' \
         UNION ALL SELECT * FROM user_tables WHERE table_name = 'B'",
    );
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|row| row[1] == text("TABLE")));

    // A hierarchical query filters after the walk, not beneath it.
    assert_eq!(
        rows(
            &mut s,
            "SELECT table_name FROM user_tables WHERE table_name = 'B' \
             START WITH table_name = 'A' \
             CONNECT BY PRIOR table_name = 'A' AND table_name = 'B'"
        ),
        vec![vec![text("B")]]
    );
}



