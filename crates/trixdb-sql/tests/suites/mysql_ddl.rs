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
