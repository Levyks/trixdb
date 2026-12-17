//! MySQL definitions whose failure leaves nothing to compare in the corpus.

use trixdb_sql::{Engine, EngineExt as _, SessionConfig};

#[test]
fn derived_columns_collide_without_regard_to_case() {
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    session.execute("CREATE TABLE t (id INT)", &[]).unwrap();
    let error = session
        .execute("CREATE TABLE c AS SELECT id AS a, id AS A FROM t", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1060);
    assert!(session.execute("SELECT * FROM c", &[]).is_err());
}

#[test]
fn an_oracle_number_is_shown_as_a_type_that_holds_it() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE n (free NUMBER, whole NUMBER(5), money NUMBER(7,2), thousands NUMBER(5,-3), small NUMBER(2,5))",
            &[],
        )
        .unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let trixdb_sql::Outcome::Rows(cursor) = mysql
        .execute(
            "SELECT COLUMN_TYPE, NUMERIC_PRECISION, NUMERIC_SCALE FROM information_schema.COLUMNS WHERE TABLE_NAME = 'n' ORDER BY ORDINAL_POSITION",
            &[],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    let shown: Vec<String> = cursor
        .into_rows()
        .unwrap()
        .iter()
        .map(|row| format!("{:?}", row.values))
        .collect();
    let wanted = [(65, 27), (5, 0), (7, 2), (8, 0), (5, 5)]
        .map(|(p, s)| format!("[Varchar(\"decimal({p},{s})\"), Int64({p}), Int64({s})]"));
    assert_eq!(shown, wanted);
}
