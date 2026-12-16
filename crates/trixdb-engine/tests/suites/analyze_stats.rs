//! ANALYZE TABLE acceptance and statistics-column honesty: the statement
//! is a semantic no-op (statistics are optimizer cost inputs, never result
//! inputs, and this engine's planner consumes none), the target table must
//! exist, and dictionary statistics columns report NULL rather than
//! invented cardinalities.

use trixdb_core::Value;
use trixdb_engine::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_engine::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn fixture() -> (Engine, trixdb_engine::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

#[test]
fn analyze_table_is_accepted_as_noop() {
    let (_engine, mut session) = fixture();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    session
        .execute("ANALYZE TABLE SYSTEM.t COMPUTE STATISTICS", &[])
        .expect_err("SYSTEM.t does not exist and must error");
    // data path unaffected
    assert_eq!(rows(&mut session, "SELECT id FROM t").len(), 0);
}

#[test]
fn statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let rows = rows(
        &mut session,
        "SELECT num_rows, blocks FROM all_tables WHERE table_name = 'T'",
    );
    assert_eq!(rows.len(), 1, "table row present: {rows:?}");
    assert!(rows[0][0].is_null(), "num_rows honest NULL");
    assert!(rows[0][1].is_null(), "blocks honest NULL");
}

#[test]
fn index_statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture();
    session
        .execute("CREATE UNIQUE INDEX ux ON t(v)", &[])
        .unwrap();
    session.commit().unwrap();
    let rows = rows(
        &mut session,
        "SELECT uniqueness, table_owner, distinct_keys, leaf_blocks \
         FROM all_indexes WHERE table_name = 'T' AND index_name = 'UX'",
    );
    assert_eq!(rows.len(), 1, "index row present: {rows:?}");
    assert_eq!(rows[0][0], Value::Varchar("UNIQUE".into()));
    assert!(rows[0][2].is_null(), "distinct_keys honest NULL");
    assert!(rows[0][3].is_null(), "leaf_blocks honest NULL");
}
