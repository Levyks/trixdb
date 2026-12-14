//! D3.1 single deterministic identifier policy: ordinary identifiers fold to
//! Oracle uppercase canonical in both dialects, double quotes preserve exact
//! spelling, backticks fold like ordinary names, and fold collisions are
//! duplicate objects.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

#[tokio::test]
async fn unquoted_folds_uppercase_in_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        session
            .execute("CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .await
            .unwrap();
        session
            .execute("insert into ITEMS values (1, 7)", &[])
            .await
            .unwrap();
        // Mixed-case references in any spelling resolve identically.
        let result = rows(&mut session, "SELECT v FROM ItEmS WHERE Id = 1").await;
        assert_eq!(result, vec![vec![Value::Int64(7)]]);
        session.rollback().await.unwrap();
        session.execute("DROP TABLE items", &[]).await.unwrap();
        session.commit().await.unwrap();
    }
}

#[tokio::test]
async fn double_quoted_exact_spelling_requires_exact_reference() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            r#"CREATE TABLE "MixedCase"(id INTEGER PRIMARY KEY, v INTEGER)"#,
            &[],
        )
        .await
        .unwrap();
    session
        .execute(r#"INSERT INTO "MixedCase" VALUES (1, 9)"#, &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    // Exact reference resolves.
    let exact = rows(&mut session, r#"SELECT v FROM "MixedCase""#).await;
    assert_eq!(exact, vec![vec![Value::Int64(9)]]);
    // Unquoted folds to MIXEDCASE â€” a different object that does not exist.
    let folded = session.execute("SELECT v FROM mixedcase", &[]).await;
    assert!(
        folded.is_err(),
        "folded spelling must not reach the exact object"
    );
    // Double-quoted uppercase is yet another distinct exact spelling.
    let upper = session.execute(r#"SELECT v FROM "MIXEDCASE""#, &[]).await;
    assert!(upper.is_err());
}

#[tokio::test]
async fn case_fold_collision_is_a_duplicate_object() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE collide(id INTEGER)", &[])
        .await
        .unwrap();
    // Unquoted fold collides with the existing object.
    let dup = session
        .execute("CREATE TABLE COLLIDE(id INTEGER)", &[])
        .await;
    assert!(dup.is_err(), "fold-colliding CREATE TABLE must fail");
    // Quoted exact uppercase is the same canonical object â€” also a duplicate.
    let dup_quoted = session
        .execute(r#"CREATE TABLE "COLLIDE"(id INTEGER)"#, &[])
        .await;
    assert!(dup_quoted.is_err());
    // Columns: `id` and `ID` in one table fold to the same canonical column.
    let cols = session
        .execute("CREATE TABLE colcollide(id INTEGER, ID INTEGER)", &[])
        .await;
    assert!(cols.is_err(), "fold-colliding columns must fail");
}

#[tokio::test]
async fn same_name_in_two_schemas_coexists() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE shared(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE other.shared(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO other.shared VALUES (1)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(&mut session, "SELECT id FROM other.shared").await;
    assert_eq!(result, vec![vec![Value::Int64(1)]]);
}

#[tokio::test]
async fn mysql_backticks_fold_like_ordinary_names() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE bt(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO bt VALUES (1, 5)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    // Backtick spelling of the lowercase name folds up to the same object.
    let result = rows(&mut session, "SELECT `v` FROM `bt`").await;
    assert_eq!(result, vec![vec![Value::Int64(5)]]);
}

#[tokio::test]
async fn output_labels_use_canonical_spelling() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE lbl(id INTEGER PRIMARY KEY, mycol INTEGER)",
            &[],
        )
        .await
        .unwrap();
    let Outcome::Rows(result) = session.execute("SELECT mycol FROM lbl", &[]).await.unwrap().outcome
    else {
        panic!("expected rows");
    };
    let schema = result.schema();
    assert_eq!(
        schema[0].name, "MYCOL",
        "unquoted column labels are canonical"
    );
    // Explicit aliases keep their written quoting semantics.
    let Outcome::Rows(aliased) = session
        .execute(r#"SELECT mycol AS "MyLabel" FROM lbl"#, &[])
        .await
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    assert_eq!(aliased.schema()[0].name, "MyLabel", "quoted alias is exact");
}

#[tokio::test]
async fn reserved_word_columns_need_quoting_but_still_fold_exactly() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            r#"CREATE TABLE rw(id INTEGER PRIMARY KEY, "select" VARCHAR(10))"#,
            &[],
        )
        .await
        .unwrap();
    session
        .execute(r#"INSERT INTO rw VALUES (1, 'x')"#, &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(&mut session, r#"SELECT "select" FROM rw"#).await;
    assert_eq!(result, vec![vec![Value::Varchar("x".into())]]);
}
