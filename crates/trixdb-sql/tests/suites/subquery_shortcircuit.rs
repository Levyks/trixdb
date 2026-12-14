//! Demand-driven scalar subquery evaluation: Oracle-verified short-circuit
//! semantics. Unselected CASE/COALESCE branches must never evaluate their
//! subquery â€” a multi-row scalar subquery in an unselected branch does not
//! raise ORA-01427, and a zero-row branch does not produce its NULL. Probe
//! verified against Oracle 23.4: `CASE WHEN 1=2 THEN (multi-row) ELSE 7 END`
//! returns 7.

use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

async fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE m (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session.execute("INSERT INTO m VALUES (1), (2)", &[]).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn scalar(session: &mut Session, sql: &str) -> Result<Value, String> {
    match session.execute(sql, &[]).await {
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else {
                panic!("rows expected for {sql}");
            };
            match rows.into_rows() {
                Ok(all) => {
                    assert_eq!(all.len(), 1, "{sql} should produce exactly one row");
                    assert_eq!(all[0].values.len(), 1);
                    Ok(all[0].values[0].clone())
                }
                Err(e) => Err(format!("{e}")),
            }
        }
        Err(e) => Err(format!("{e}")),
    }
}

#[tokio::test]
async fn unselected_case_branch_never_raises_multi_row_error() {
    // The Oracle probe result was literally 7: the THEN branch holds a
    // subquery returning two rows, which would be ORA-01427 if evaluated.
    let mut session = fixture().await;
    let value = scalar(
        &mut session,
        "SELECT CASE WHEN 1=2 THEN (SELECT id FROM m) ELSE 7 END FROM dual",
    )
    .await
    .expect("unselected branch must not raise");
    assert_eq!(value, Value::Int64(7));
}

#[tokio::test]
async fn selected_branch_does_raise_multi_row_error() {
    // Symmetric obligation: when the branch IS selected, the cardinality
    // error must surface â€” demand-driven evaluation must not weaken the
    // scalar contract.
    let mut session = fixture().await;
    let err = scalar(&mut session, "SELECT CASE WHEN 1=1 THEN (SELECT id FROM m) ELSE 7 END FROM dual")
        .await
        .expect_err("selected multi-row branch must raise");
    assert!(err.contains("single-row subquery returns more than one row"), "structured message expected: {err}");
}

#[tokio::test]
async fn coalesce_short_circuits_after_first_non_null() {
    // The first argument is non-null, so the multi-row subquery argument
    // must never evaluate.
    let mut session = fixture().await;
    let value = scalar(&mut session, "SELECT COALESCE(5, (SELECT id FROM m)) FROM dual")
        .await
        .expect("short-circuited COALESCE must not raise");
    assert_eq!(value, Value::Int64(5));
}

#[tokio::test]
async fn coalesce_evaluates_when_first_is_null() {
    let mut session = fixture().await;
    let err = scalar(&mut session, "SELECT COALESCE(NULL, (SELECT id FROM m)) FROM dual")
        .await
        .expect_err("demanded multi-row subquery must raise");
    assert!(err.contains("single-row subquery returns more than one row"), "structured message expected: {err}");
}

#[tokio::test]
async fn zero_row_selected_branch_yields_null() {
    // When the branch IS selected and the subquery yields zero rows, the
    // scalar value is NULL â€” demand-driven evaluation preserves the
    // zero-row contract exactly.
    let mut session = fixture().await;
    let value = scalar(
        &mut session,
        "SELECT CASE WHEN 1=1 THEN (SELECT id FROM m WHERE id > 100) ELSE 7 END FROM dual",
    )
    .await
    .expect("zero-row selected branch must yield null, not error");
    assert_eq!(value, Value::Null);
}

#[tokio::test]
async fn correlated_subquery_in_projection_still_correct() {
    // Demand-driven evaluation must preserve correlated re-planning: the
    // outer reference binds per row.
    let mut session = fixture().await;
    let execution = session
        .execute("SELECT id, (SELECT COUNT(*) FROM m x WHERE x.id = m.id) FROM m ORDER BY id", &[])
        .await;
    match execution {
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else {
                panic!("rows expected");
            };
            let all = rows.into_rows().unwrap();
            assert_eq!(all.len(), 2);
            assert_eq!(all[0].values[1], Value::Int64(1));
            assert_eq!(all[1].values[1], Value::Int64(1));
        }
        Err(e) => panic!("correlated projection failed: {e}"),
    }
}
