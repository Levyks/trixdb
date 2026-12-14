//! EXISTS cardinality semantics: audit-b10419b repair coverage.
//!
//! Oracle-verified (23.4): an ungrouped aggregate query produces exactly one
//! row even over empty input, so `EXISTS(SELECT COUNT(*) ... WHERE false)`
//! is TRUE. EXISTS is defined over row presence alone â€” never over the
//! projection's values or their nullness.

use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

async fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO a VALUES (1, 1), (2, 2), (3, 1)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .await
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

async fn exists_scalar(session: &mut Session, inner: &str) -> bool {
    let sql = format!("SELECT 1 FROM dual WHERE EXISTS({inner})");
    !rows_of(session, &sql).await.is_empty()
}

#[tokio::test]
async fn ungrouped_aggregate_over_empty_input_exists() {
    let mut s = fixture().await;
    // The audit case: COUNT over empty input is one row, so EXISTS is true.
    assert!(exists_scalar(&mut s, "SELECT COUNT(*) FROM a WHERE id = 0").await);
    assert!(!exists_scalar(&mut s, "SELECT COUNT(*) FROM a WHERE id = 0 HAVING COUNT(*) > 5").await);
    // MAX over empty input produces a row whose value is NULL â€” presence
    // must not depend on the value's nullness.
    assert!(exists_scalar(&mut s, "SELECT MAX(id) FROM a WHERE id = 0").await);
}

#[tokio::test]
async fn not_exists_inverts_aggregate_cardinality() {
    let mut s = fixture().await;
    let rows = rows_of(
        &mut s,
        "SELECT 1 FROM dual WHERE NOT EXISTS(SELECT COUNT(*) FROM a WHERE id = 0)",
    )
    .await;
    assert!(rows.is_empty(), "NOT EXISTS over an aggregate row must be false");
    let rows = rows_of(
        &mut s,
        "SELECT 1 FROM dual WHERE NOT EXISTS(SELECT id FROM a WHERE id = 0)",
    )
    .await;
    assert_eq!(rows.len(), 1, "NOT EXISTS over truly empty input must be true");
}

#[tokio::test]
async fn group_by_and_having_cardinality() {
    let mut s = fixture().await;
    // GROUP BY over empty input: no groups, no rows â€” false.
    assert!(!exists_scalar(&mut s, "SELECT k, COUNT(*) FROM a WHERE id = 0 GROUP BY k").await);
    // GROUP BY over nonempty input: groups exist â€” true.
    assert!(exists_scalar(&mut s, "SELECT k, COUNT(*) FROM a GROUP BY k").await);
    // HAVING can filter all groups away.
    assert!(!exists_scalar(&mut s, "SELECT k, COUNT(*) FROM a GROUP BY k HAVING COUNT(*) > 100").await);
    assert!(exists_scalar(&mut s, "SELECT k, COUNT(*) FROM a GROUP BY k HAVING COUNT(*) >= 1").await);
}

#[tokio::test]
async fn distinct_and_null_projection_preserve_presence() {
    let mut s = fixture().await;
    // DISTINCT collapses duplicates but never creates or destroys presence.
    assert!(exists_scalar(&mut s, "SELECT DISTINCT k FROM a").await);
    assert!(!exists_scalar(&mut s, "SELECT DISTINCT k FROM a WHERE id = 0").await);
    // NULL-projection rows exist â€” presence is not nullness.
    assert!(exists_scalar(&mut s, "SELECT NULL FROM a").await);
    // LIMIT preserves presence of at least one row.
    assert!(exists_scalar(&mut s, "SELECT id FROM a FETCH FIRST 1 ROW ONLY").await);
}

#[tokio::test]
async fn correlated_exists_and_limits() {
    let mut s = fixture().await;
    // Correlated: rows whose k matches some other row's id.
    let rows = rows_of(
        &mut s,
        "SELECT id FROM a x WHERE EXISTS(SELECT 1 FROM a b WHERE b.k = x.id) ORDER BY id",
    )
    .await;
    assert_eq!(rows, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    // Correlated against an aggregate projection.
    let rows = rows_of(
        &mut s,
        "SELECT id FROM a x WHERE EXISTS(SELECT COUNT(*) FROM a b WHERE b.k = x.k) ORDER BY id",
    )
    .await;
    // Aggregate rows always exist â€” every outer row qualifies.
    assert_eq!(rows.len(), 3);
}

#[tokio::test]
async fn exists_over_set_operation() {
    let mut s = fixture().await;
    // Set operations are a documented unsupported boundary; whatever the
    // outcome it must be explicit, never a wrong answer.
    let result = s
        .execute(
            "SELECT 1 FROM dual WHERE EXISTS(SELECT id FROM a UNION ALL SELECT id FROM a)",
            &[],
        )
        .await;
    match result {
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else { panic!() };
            assert!(
                !rows.into_rows().unwrap().is_empty(),
                "UNION ALL of nonempty inputs exists"
            );
        }
        Err(error) => {
            let text = format!("{error:?}");
            assert!(
                text.contains("Unsupported") || text.contains("not supported"),
                "unsupported shapes must fail explicitly: {text}"
            );
        }
    }
}
