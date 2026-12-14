//! Regression: DELETE/UPDATE through covering secondary-index scans.
//!
//! audit-b10419b follow-up: covering index reconstruction emitted rows with
//! an empty `LocatedRow.key` because "no covering consumer" needed it â€” but
//! DELETE and UPDATE locate rows through exactly this scan. The mutation
//! then targeted an empty key: the row survived, `affected` still counted
//! it, and the commit later panicked decoding the malformed empty key in
//! the catalog diff (`catalog.rs` index-out-of-bounds). Any table whose
//! columns are all either indexed or part of the primary key â€” the common
//! narrow-table shape â€” engaged the covering path, so this corrupted every
//! indexed DELETE/UPDATE on such tables regardless of column types.

use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

fn session(engine: &Engine) -> Session {
    engine.session(SessionConfig::oracle())
}

async fn count(session: &mut Session, sql: &str) -> i64 {
    let execution = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected")
    };
    match &rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(v) => *v,
        other => panic!("count integer expected, got {other:?}"),
    }
}

async fn affected(session: &mut Session, sql: &str) -> u64 {
    let execution = session
        .execute(sql, &[])
        .await
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    match execution.outcome {
        Outcome::Mutation(m) => m.affected,
        other => panic!("mutation expected for {sql}, got {other:?}"),
    }
}

#[tokio::test]
async fn delete_through_covering_index_removes_row_and_commits() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .await
        .unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    // Index created after rows: backfill path.
    s.execute("CREATE INDEX tv ON t(v)", &[]).await.unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v = 200").await, 1);
    // Own writes visible before commit.
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 1);
    // The commit must not panic on malformed keys.
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 1);
    let execution = s.execute("SELECT id FROM t", &[]).await.unwrap();
    let Outcome::Rows(rows) = execution.outcome else { panic!() };
    assert_eq!(
        rows.into_rows().unwrap()[0].values,
        vec![Value::Int64(1)]
    );
}

#[tokio::test]
async fn delete_through_preexisting_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).await.unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .await
        .unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v = 200").await, 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 1);
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 1);
}

#[tokio::test]
async fn update_through_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).await.unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .await
        .unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    // In-place update (v unchanged in key terms â€” the predicate column is
    // indexed, so the scan engages covering reconstruction).
    assert_eq!(
        affected(&mut s, "UPDATE t SET v = 250 WHERE v = 200").await,
        1
    );
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 250").await, 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 200").await, 0);
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 250").await, 1);
    // Key-changing update exercises the delete+rewrite branch.
    assert_eq!(
        affected(&mut s, "UPDATE t SET id = 3 WHERE v = 250").await,
        1
    );
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE id = 3").await, 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 2);
}

#[tokio::test]
async fn delete_all_rows_through_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).await.unwrap();
    for i in 1..=50 {
        s.execute(&format!("INSERT INTO t VALUES ({i}, {i})", ), &[])
            .await
            .unwrap();
    }
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v >= 10").await, 41);
    s.execute("COMMIT", &[]).await.unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t").await, 9);
}
