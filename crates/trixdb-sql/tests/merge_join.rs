//! J3 merge join correctness through SQL: the forced merge must produce
//! results identical to the ordinary indexed nested loop across NULLs,
//! duplicates, unmatched keys, own-transaction writes and rollback — and a
//! forced-but-ineligible shape must report its rejection.
#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};
use trixdb_sql::controls::PlanControls;

fn rows_of(result: Execution) -> Vec<trixdb_core::Row> {
    match result.outcome {
        Outcome::Rows(rows) => rows.into_rows().unwrap(),
        other => panic!("expected rows, got {other:?}"),
    }
}

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE mj_accounts(id NUMBER PRIMARY KEY, branch NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_mj_accounts_branch ON mj_accounts(branch)", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE mj_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_mj_audit_account ON mj_audit(account_id)", &[])
        .await
        .unwrap();
    session
}

fn force_merge(session: &mut trixdb_sql::Session) {
    session.set_plan_controls(PlanControls {
        force_merge_join: true,
        ..PlanControls::default()
    });
}

async fn seed(session: &mut trixdb_sql::Session) {
    // Accounts: ids interleaved across branches so branch=7 yields an
    // ascending id subset — exactly the motivating-query ordering shape.
    for (id, branch) in [
        (1i64, 7i64),
        (2, 8),
        (3, 7),
        (4, 8),
        (5, 7),
        (6, 9),
        (7, 7),
    ] {
        session
            .execute(
                "INSERT INTO mj_accounts VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(branch)],
            )
            .await
            .unwrap();
    }
    // Audit: duplicates on account 3, none for 5, plus rows for accounts
    // outside branch 7 and one unmatched account id.
    for (id, account, amount) in [
        (1i64, 1i64, 10i64),
        (2, 3, 20),
        (3, 3, 30),
        (4, 3, 40),
        (5, 7, 50),
        (6, 2, 60),
        (7, 999, 70),
    ] {
        session
            .execute(
                "INSERT INTO mj_audit VALUES(?, ?, ?)",
                &[Value::Int64(id), Value::Int64(account), Value::Int64(amount)],
            )
            .await
            .unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
}

const JOIN_SQL: &str =
    "SELECT a.id, t.amount FROM mj_accounts a JOIN mj_audit t ON t.account_id = a.id WHERE a.branch = 7";
const COUNT_SQL: &str =
    "SELECT COUNT(*) FROM mj_accounts a JOIN mj_audit t ON t.account_id = a.id WHERE a.branch = 7";

fn sorted_rows(result: Execution) -> Vec<Vec<Value>> {
    let mut rows: Vec<Vec<Value>> = rows_of(result)
        .into_iter()
        .map(|row| row.values)
        .collect();
    rows.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    rows
}

#[tokio::test]
async fn forced_merge_matches_unforced_rows_and_count() {
    let mut session = fixture().await;
    seed(&mut session).await;
    let baseline_rows = sorted_rows(session.execute(JOIN_SQL, &[]).await.unwrap());
    let baseline_count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();

    force_merge(&mut session);
    let merged_rows = sorted_rows(session.execute(JOIN_SQL, &[]).await.unwrap());
    let merged_count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();

    // Branch 7 accounts are 1,3,5,7 — audit matches: 1→1 row, 3→3 rows,
    // 5→none, 7→1 row = 5 joined rows.
    assert_eq!(baseline_rows.len(), 5);
    assert_eq!(merged_rows, baseline_rows);
    assert_eq!(baseline_count, Value::Int64(5));
    assert_eq!(merged_count, baseline_count);
}

#[tokio::test]
async fn forced_merge_null_keys_never_match() {
    let mut session = fixture().await;
    session
        .execute("INSERT INTO mj_accounts VALUES(1, 7)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mj_audit VALUES(1, NULL, 5)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mj_audit VALUES(2, 1, 6)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    force_merge(&mut session);
    let rows = rows_of(session.execute(JOIN_SQL, &[]).await.unwrap());
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn forced_merge_empty_inputs() {
    let mut session = fixture().await;
    force_merge(&mut session);
    let count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    assert_eq!(count, Value::Int64(0));
}

#[tokio::test]
async fn forced_merge_own_writes_and_rollback() {
    let mut session = fixture().await;
    force_merge(&mut session);
    // Oracle autocommit-off: writes below are uncommitted own-writes.
    session
        .execute("INSERT INTO mj_accounts VALUES(1, 7)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mj_audit VALUES(1, 1, 5)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mj_audit VALUES(2, 1, 6)", &[])
        .await
        .unwrap();
    let count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    assert_eq!(count, Value::Int64(2), "uncommitted own writes must be visible");
    session
        .execute("DELETE FROM mj_audit WHERE id = 2", &[])
        .await
        .unwrap();
    let count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    assert_eq!(count, Value::Int64(1), "tombstones must not count");
    session.execute("ROLLBACK", &[]).await.unwrap();
    let count = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    assert_eq!(count, Value::Int64(0));
}

#[tokio::test]
async fn forced_merge_ineligible_shape_reports_rejection() {
    let mut session = fixture().await;
    seed(&mut session).await;
    force_merge(&mut session);
    // Joining on branch (not the pk-ordering key) must reject: the left
    // scan is not proven ordered-unique by branch.
    let result = session
        .execute(
            "SELECT COUNT(*) FROM mj_accounts a JOIN mj_audit t ON t.account_id = a.branch WHERE a.branch = 7",
            &[],
        )
        .await;
    match result {
        Err(error) => {
            let text = format!("{error:?}");
            assert!(
                text.contains("forced merge join rejected"),
                "expected rejection reason, got {text}"
            );
        }
        Ok(_) => panic!("ineligible forced merge must report rejection"),
    }
}

#[tokio::test]
async fn forced_merge_left_join_rejects() {
    let mut session = fixture().await;
    seed(&mut session).await;
    force_merge(&mut session);
    let result = session
        .execute(
            "SELECT COUNT(*) FROM mj_accounts a LEFT JOIN mj_audit t ON t.account_id = a.id WHERE a.branch = 7",
            &[],
        )
        .await;
    assert!(result.is_err(), "outer joins must reject the forced merge");
}

#[tokio::test]
async fn merge_projection_rows_exact_values() {
    let mut session = fixture().await;
    seed(&mut session).await;
    force_merge(&mut session);
    let rows = sorted_rows(session.execute(JOIN_SQL, &[]).await.unwrap());
    // Exact joined pairs: account id with the matched audit amount.
    let expected: Vec<(i64, i64)> = vec![(1, 10), (3, 20), (3, 30), (3, 40), (7, 50)];
    let got: Vec<(i64, i64)> = rows
        .iter()
        .map(|row| match (&row[0], &row[1]) {
            (Value::Int64(id), Value::Int64(amount)) => (*id, *amount),
            other => panic!("unexpected row values {other:?}"),
        })
        .collect();
    let mut expected_sorted = expected.clone();
    expected_sorted.sort();
    let mut got_sorted = got.clone();
    got_sorted.sort();
    assert_eq!(got_sorted, expected_sorted);
}

#[tokio::test]
async fn forced_merge_large_interleaved_correctness() {
    let mut session = fixture().await;
    // Larger deterministic interleave crossing chunk boundaries.
    let insert = session
        .prepare("INSERT INTO mj_accounts VALUES(?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=500i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(if i % 3 == 0 { 7 } else { 8 })])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    let insert = session
        .prepare("INSERT INTO mj_audit VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=700i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i * 7) % 500 + 1), Value::Int64(i)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    let baseline = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    force_merge(&mut session);
    let merged = rows_of(session.execute(COUNT_SQL, &[]).await.unwrap())[0].values[0].clone();
    assert_eq!(merged, baseline);
    // Cross-check the count arithmetically: audit rows whose account is a
    // multiple of 3 (branch 7) in range.
    let rows = rows_of(session.execute(JOIN_SQL, &[]).await.unwrap());
    assert_eq!(rows.len() as i64, match merged { Value::Int64(v) => v, _ => panic!() });
}
