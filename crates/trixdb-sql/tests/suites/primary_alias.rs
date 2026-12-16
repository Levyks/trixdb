//! K3.1 primary-key alias tests: the catalog-visible PK identity is a logical
//! alias backed by the row key, never a physical secondary.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let result = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("{sql}: expected rows");
    };
    match rows.next_row().unwrap() {
        Some(row) => row.values[0].clone(),
        None => panic!("{sql}: expected one row"),
    }
}

#[test]
fn primary_key_constraint_is_enforced_without_physical_secondary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE pka(id INTEGER PRIMARY KEY, v VARCHAR2(10))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO pka VALUES (1, 'a')", &[])
        .unwrap();
    session.commit().unwrap();
    let dup = session.execute("INSERT INTO pka VALUES (1, 'b')", &[]);
    assert!(
        dup.is_err(),
        "duplicate PK must violate without physical entries"
    );
    session.rollback().unwrap();
    session
        .execute("INSERT INTO pka VALUES (2, 'b')", &[])
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM pka WHERE id = 1"),
        Value::Int64(1)
    );
}

#[test]
fn primary_alias_is_visible_in_dictionary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pkb(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session.commit().unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM USER_INDEXES WHERE TABLE_NAME = 'PKB'",
    );
    assert_eq!(
        count,
        Value::Int64(1),
        "the PK alias must remain dictionary-visible"
    );
}

#[test]
fn drop_index_on_primary_alias_is_rejected() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pkc(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session.commit().unwrap();
    let alias_name = {
        let result = session
            .execute(
                "SELECT INDEX_NAME FROM USER_INDEXES WHERE TABLE_NAME = 'PKC'",
                &[],
            )
            .unwrap();
        let Outcome::Rows(mut rows) = result.outcome else {
            panic!("expected rows");
        };
        match rows.next_row().unwrap() {
            Some(row) => match &row.values[0] {
                Value::Varchar(name) => name.clone(),
                other => panic!("unexpected index name value {other:?}"),
            },
            None => panic!("primary alias must exist in the dictionary"),
        }
    };
    let error = session
        .execute(&format!("DROP INDEX {alias_name}"), &[])
        .expect_err("dropping a primary-key alias must fail");
    assert!(
        error.to_string().contains("primary key"),
        "expected constraint-protection error, got: {error}"
    );
    // And the constraint still holds afterwards.
    session.execute("INSERT INTO pkc VALUES (1)", &[]).unwrap();
    let dup = session.execute("INSERT INTO pkc VALUES (1)", &[]);
    assert!(dup.is_err(), "PK enforcement must survive the failed drop");
}

#[test]
fn hidden_rowid_tables_have_no_primary_alias() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE TABLE pkd(v INTEGER)", &[]).unwrap();
    session.commit().unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM USER_INDEXES WHERE TABLE_NAME = 'PKD'",
    );
    assert_eq!(
        count,
        Value::Int64(0),
        "hidden-only PK must not create a synthetic alias"
    );
}

#[test]
fn pk_point_and_range_access_still_exact_without_secondary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pke(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    for n in 1..=20 {
        session
            .execute(&format!("INSERT INTO pke VALUES ({n}, {n}00)"), &[])
            .unwrap();
    }
    session.commit().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM pke WHERE id = 7"),
        Value::Int64(700)
    );
    assert_eq!(
        scalar(
            &mut session,
            "SELECT COUNT(*) FROM pke WHERE id >= 5 AND id < 8"
        ),
        Value::Int64(3)
    );
}


use trixdb_sql::EngineExt as _;
