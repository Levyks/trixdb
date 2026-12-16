//! D3.1 single deterministic identifier policy: ordinary identifiers fold to
//! Oracle uppercase canonical in both dialects, double quotes preserve exact
//! spelling, backticks fold like ordinary names, and fold collisions are
//! duplicate objects.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

#[test]
fn unquoted_folds_uppercase_in_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        session
            .execute("CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .unwrap();
        session
            .execute("insert into ITEMS values (1, 7)", &[])
            .unwrap();
        // Mixed-case references in any spelling resolve identically.
        let result = rows(&mut session, "SELECT v FROM ItEmS WHERE Id = 1");
        assert_eq!(result, vec![vec![Value::Int64(7)]]);
        session.rollback().unwrap();
        session.execute("DROP TABLE items", &[]).unwrap();
        session.commit().unwrap();
    }
}

#[test]
fn double_quoted_exact_spelling_requires_exact_reference() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            r#"CREATE TABLE "MixedCase"(id INTEGER PRIMARY KEY, v INTEGER)"#,
            &[],
        )
        .unwrap();
    session
        .execute(r#"INSERT INTO "MixedCase" VALUES (1, 9)"#, &[])
        .unwrap();
    session.commit().unwrap();
    // Exact reference resolves.
    let exact = rows(&mut session, r#"SELECT v FROM "MixedCase""#);
    assert_eq!(exact, vec![vec![Value::Int64(9)]]);
    // Unquoted folds to MIXEDCASE Ã¢â‚¬â€ a different object that does not exist.
    let folded = session.execute("SELECT v FROM mixedcase", &[]);
    assert!(
        folded.is_err(),
        "folded spelling must not reach the exact object"
    );
    // Double-quoted uppercase is yet another distinct exact spelling.
    let upper = session.execute(r#"SELECT v FROM "MIXEDCASE""#, &[]);
    assert!(upper.is_err());
}

#[test]
fn case_fold_collision_is_a_duplicate_object() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE collide(id INTEGER)", &[])
        .unwrap();
    // Unquoted fold collides with the existing object.
    let dup = session.execute("CREATE TABLE COLLIDE(id INTEGER)", &[]);
    assert!(dup.is_err(), "fold-colliding CREATE TABLE must fail");
    // Quoted exact uppercase is the same canonical object Ã¢â‚¬â€ also a duplicate.
    let dup_quoted = session.execute(r#"CREATE TABLE "COLLIDE"(id INTEGER)"#, &[]);
    assert!(dup_quoted.is_err());
    // Columns: `id` and `ID` in one table fold to the same canonical column.
    let cols = session.execute("CREATE TABLE colcollide(id INTEGER, ID INTEGER)", &[]);
    assert!(cols.is_err(), "fold-colliding columns must fail");
}

#[test]
fn same_name_in_two_schemas_coexists() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE shared(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("CREATE TABLE other.shared(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO other.shared VALUES (1)", &[])
        .unwrap();
    session.commit().unwrap();
    let result = rows(&mut session, "SELECT id FROM other.shared");
    assert_eq!(result, vec![vec![Value::Int64(1)]]);
}

#[test]
fn mysql_backticks_fold_like_ordinary_names() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE bt(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO bt VALUES (1, 5)", &[])
        .unwrap();
    session.commit().unwrap();
    // Backtick spelling of the lowercase name folds up to the same object.
    let result = rows(&mut session, "SELECT `v` FROM `bt`");
    assert_eq!(result, vec![vec![Value::Int64(5)]]);
}

#[test]
fn output_labels_use_canonical_spelling() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE lbl(id INTEGER PRIMARY KEY, mycol INTEGER)",
            &[],
        )
        .unwrap();
    let Outcome::Rows(result) = session
        .execute("SELECT mycol FROM lbl", &[])
        .unwrap()
        .outcome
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
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    assert_eq!(aliased.schema()[0].name, "MyLabel", "quoted alias is exact");
}

#[test]
fn reserved_word_columns_need_quoting_but_still_fold_exactly() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            r#"CREATE TABLE rw(id INTEGER PRIMARY KEY, "select" VARCHAR(10))"#,
            &[],
        )
        .unwrap();
    session
        .execute(r#"INSERT INTO rw VALUES (1, 'x')"#, &[])
        .unwrap();
    session.commit().unwrap();
    let result = rows(&mut session, r#"SELECT "select" FROM rw"#);
    assert_eq!(result, vec![vec![Value::Varchar("x".into())]]);
}


use trixdb_sql::EngineExt as _;
