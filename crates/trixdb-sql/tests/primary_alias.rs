//! K3.1 primary-key alias tests: the catalog-visible PK identity is a logical
//! alias backed by the row key, never a physical secondary.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let result = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("{sql}: expected rows");
    };
    match rows.next_row().unwrap() {
        Some(row) => row.values[0].clone(),
        None => panic!("{sql}: expected one row"),
    }
}

#[tokio::test]
async fn primary_key_constraint_is_enforced_without_physical_secondary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE pka(id INTEGER PRIMARY KEY, v VARCHAR2(10))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO pka VALUES (1, 'a')", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let dup = session
        .execute("INSERT INTO pka VALUES (1, 'b')", &[])
        .await;
    assert!(
        dup.is_err(),
        "duplicate PK must violate without physical entries"
    );
    session.rollback().await.unwrap();
    session
        .execute("INSERT INTO pka VALUES (2, 'b')", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM pka WHERE id = 1").await,
        Value::Int64(1)
    );
}

#[tokio::test]
async fn primary_alias_is_visible_in_dictionary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pkb(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM USER_INDEXES WHERE TABLE_NAME = 'PKB'",
    )
    .await;
    assert_eq!(
        count,
        Value::Int64(1),
        "the PK alias must remain dictionary-visible"
    );
}

#[tokio::test]
async fn drop_index_on_primary_alias_is_rejected() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pkc(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let alias_name = {
        let result = session
            .execute(
                "SELECT INDEX_NAME FROM USER_INDEXES WHERE TABLE_NAME = 'PKC'",
                &[],
            )
            .await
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
        .await
        .expect_err("dropping a primary-key alias must fail");
    assert!(
        error.to_string().contains("primary key"),
        "expected constraint-protection error, got: {error}"
    );
    // And the constraint still holds afterwards.
    session
        .execute("INSERT INTO pkc VALUES (1)", &[])
        .await
        .unwrap();
    let dup = session.execute("INSERT INTO pkc VALUES (1)", &[]).await;
    assert!(dup.is_err(), "PK enforcement must survive the failed drop");
}

#[tokio::test]
async fn hidden_rowid_tables_have_no_primary_alias() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pkd(v INTEGER)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let count = scalar(
        &mut session,
        "SELECT COUNT(*) FROM USER_INDEXES WHERE TABLE_NAME = 'PKD'",
    )
    .await;
    assert_eq!(
        count,
        Value::Int64(0),
        "hidden-only PK must not create a synthetic alias"
    );
}

#[tokio::test]
async fn pk_point_and_range_access_still_exact_without_secondary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE pke(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    for n in 1..=20 {
        session
            .execute(&format!("INSERT INTO pke VALUES ({n}, {n}00)"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM pke WHERE id = 7").await,
        Value::Int64(700)
    );
    assert_eq!(
        scalar(
            &mut session,
            "SELECT COUNT(*) FROM pke WHERE id >= 5 AND id < 8"
        )
        .await,
        Value::Int64(3)
    );
}
