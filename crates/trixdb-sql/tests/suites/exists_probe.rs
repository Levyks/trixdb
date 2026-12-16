#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, SessionConfig};

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE E1 (ID NUMBER PRIMARY KEY, V VARCHAR2(10))",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE TABLE E2 (ID NUMBER PRIMARY KEY, E1ID NUMBER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO E1 (ID, V) VALUES (1, 'one')", &[])
        .unwrap();
    session
        .execute("INSERT INTO E1 (ID, V) VALUES (2, 'two')", &[])
        .unwrap();
    session
        .execute("INSERT INTO E1 (ID, V) VALUES (3, 'three')", &[])
        .unwrap();
    session
        .execute("INSERT INTO E2 (ID, E1ID) VALUES (1, 1)", &[])
        .unwrap();
    session
        .execute("INSERT INTO E2 (ID, E1ID) VALUES (2, 1)", &[])
        .unwrap();
    session
        .execute("INSERT INTO E2 (ID, E1ID) VALUES (3, 2)", &[])
        .unwrap();
    session.commit().unwrap();
    session
}

fn query_ids(session: &mut trixdb_sql::Session, sql: &str) -> Vec<String> {
    let execution = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{:?}", r.values[0]))
        .collect()
}

fn expect(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

#[test]
fn exists_uncorrelated_returns_all_rows_when_nonempty() {
    let mut session = fixture();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE EXISTS (SELECT 1 FROM E2) ORDER BY ID",
    );
    assert_eq!(rows, expect(&["Int64(1)", "Int64(2)", "Int64(3)"]));
}

#[test]
fn exists_correlated_filters_per_row() {
    let mut session = fixture();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE EXISTS (SELECT 1 FROM E2 WHERE E2.E1ID = E1.ID) ORDER BY ID",
    );
    assert_eq!(rows, expect(&["Int64(1)", "Int64(2)"]));
}

#[test]
fn not_exists_correlated_with_null_projection() {
    let mut session = fixture();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE NOT EXISTS (SELECT NULL FROM E2 WHERE E2.E1ID = E1.ID)",
    );
    assert_eq!(rows, expect(&["Int64(3)"]));
}

#[test]
fn exists_multirow_subquery_is_not_an_error() {
    let mut session = fixture();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE ID = 1 AND EXISTS (SELECT 1 FROM E2 WHERE E2.E1ID = 1)",
    );
    assert_eq!(rows, expect(&["Int64(1)"]));
}

#[test]
fn exists_over_empty_relation_is_false() {
    let mut session = fixture();
    session
        .execute("CREATE TABLE E3 (ID NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session.commit().unwrap();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE EXISTS (SELECT 1 FROM E3)",
    );
    assert!(rows.is_empty());
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE NOT EXISTS (SELECT 1 FROM E3)",
    );
    assert_eq!(rows.len(), 3);
}

#[test]
fn exists_inside_composed_predicate() {
    let mut session = fixture();
    let rows = query_ids(
        &mut session,
        "SELECT ID FROM E1 WHERE ID > 1 AND EXISTS (SELECT 1 FROM E2 WHERE E2.E1ID = E1.ID)",
    );
    assert_eq!(rows, expect(&["Int64(2)"]));
}

#[test]
fn rownum_reference_with_exists_probe() {
    let mut session = fixture();
    // ROWNUM referenced alongside EXISTS: scope indexes rownum at scan
    // width, but evaluation slots physically precede it Ã¢â‚¬â€ the reference
    // must not silently read the wrong slot.
    let rows = query_ids(
        &mut session,
        "SELECT ROWNUM FROM E1 WHERE EXISTS (SELECT 1 FROM E2 WHERE E2.E1ID = E1.ID) ORDER BY ID",
    );
    println!("rownum+exists: {:?}", rows);
}

#[test]
fn plain_select_type_baseline() {
    let mut session = fixture();
    let rows = query_ids(&mut session, "SELECT ID FROM E1 ORDER BY ID");
    println!("plain: {:?}", rows);
}


use trixdb_sql::EngineExt as _;
