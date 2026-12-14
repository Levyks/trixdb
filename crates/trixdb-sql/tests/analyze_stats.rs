//! ANALYZE TABLE acceptance and statistics-column honesty: the statement
//! is a semantic no-op (statistics are optimizer cost inputs, never result
//! inputs, and this engine's planner consumes none), the target table must
//! exist, and dictionary statistics columns report NULL rather than
//! invented cardinalities.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .await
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

async fn fixture() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    (engine, session)
}

#[tokio::test]
async fn analyze_table_is_accepted_as_noop() {
    let (_engine, mut session) = fixture().await;
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .await
        .unwrap();
    session
        .execute("ANALYZE TABLE SYSTEM.t COMPUTE STATISTICS", &[])
        .await
        .expect_err("SYSTEM.t does not exist and must error");
    // data path unaffected
    assert_eq!(rows(&mut session, "SELECT id FROM t").await.len(), 0);
}

#[tokio::test]
async fn statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture().await;
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .await
        .unwrap();
    let rows = rows(
        &mut session,
        "SELECT num_rows, blocks FROM all_tables WHERE table_name = 'T'",
    )
    .await;
    assert_eq!(rows.len(), 1, "table row present: {rows:?}");
    assert!(rows[0][0].is_null(), "num_rows honest NULL");
    assert!(rows[0][1].is_null(), "blocks honest NULL");
}

#[tokio::test]
async fn index_statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture().await;
    session
        .execute("CREATE UNIQUE INDEX ux ON t(v)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let rows = rows(
        &mut session,
        "SELECT uniqueness, table_owner, distinct_keys, leaf_blocks \
         FROM all_indexes WHERE table_name = 'T' AND index_name = 'UX'",
    )
    .await;
    assert_eq!(rows.len(), 1, "index row present: {rows:?}");
    assert_eq!(rows[0][0], Value::Varchar("UNIQUE".into()));
    assert!(rows[0][2].is_null(), "distinct_keys honest NULL");
    assert!(rows[0][3].is_null(), "leaf_blocks honest NULL");
}
