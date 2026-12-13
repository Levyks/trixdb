//! Regression tests for conjunct-level enforcement elimination (J4): scan-
//! enforced WHERE conjuncts drop out of the post-join filter, but every
//! conjunct the scan does not exactly enforce must still filter.

#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE enf_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX enf_idx_branch ON enf_accounts(branch)", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE enf_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX enf_idx_account ON enf_audit(account_id)", &[])
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO enf_accounts VALUES(?, ?, ?)")
        .await
        .unwrap();
    let rows: Vec<Vec<Value>> = (1..=100i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 10 + 1), Value::Int64(i * 3)])
        .collect();
    session.execute_many(&insert, &rows).await.unwrap();
    let insert = session
        .prepare("INSERT INTO enf_audit VALUES(?, ?, ?)")
        .await
        .unwrap();
    let rows: Vec<Vec<Value>> = (1..=40i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 100 + 1), Value::Int64(i)])
        .collect();
    session.execute_many(&insert, &rows).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

fn scalar(execution: trixdb_sql::Execution) -> Value {
    match execution.outcome {
        trixdb_sql::Outcome::Rows(rows) => rows.into_rows().unwrap()[0].values[0].clone(),
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn enforced_conjunct_count_matches_unenforced_semantics() {
    let mut session = fixture().await;
    let value = scalar(
        session
            .execute(
                "SELECT COUNT(*) FROM enf_accounts a JOIN enf_audit t ON t.account_id = a.id WHERE a.branch = 3",
                &[],
            )
            .await
            .unwrap(),
    );
    // Accounts with branch 3: ids 3,13,...,93 — audit rows reference
    // account ids 1..40 cyclically, so matches are ids 3,13,23,33 → 4.
    assert_eq!(value, Value::Int64(4));
}

#[tokio::test]
async fn non_enforced_conjunct_still_filters_after_elimination() {
    let mut session = fixture().await;
    // branch = 3 is scan-enforced and may drop; balance > 30 references the
    // same table but is not a scan-enforced conjunct — it must still filter.
    let value = scalar(
        session
            .execute(
                "SELECT COUNT(*) FROM enf_accounts a JOIN enf_audit t ON t.account_id = a.id WHERE a.branch = 3 AND a.balance > 30",
                &[],
            )
            .await
            .unwrap(),
    );
    // Of ids 3,13,23,33 only balance > 30 (id*3 > 30 → id > 10): 13,23,33.
    assert_eq!(value, Value::Int64(3));
}

#[tokio::test]
async fn cross_table_conjuncts_never_drop() {
    let mut session = fixture().await;
    let value = scalar(
        session
            .execute(
                "SELECT COUNT(*) FROM enf_accounts a JOIN enf_audit t ON t.account_id = a.id WHERE a.branch = 3 AND t.amount > 20",
                &[],
            )
            .await
            .unwrap(),
    );
    // Audit rows with amount > 20 are ids 21..40 — account ids in matches
    // 3,13,23,33 → audit rows with account_id in that set and id > 20:
    // id=23 (account 23), id=33 (account 33), id=3+20 hmm — audit account_id
    // cycles (i-1)%100+1 = i for i in 1..=40 — so audit row i references
    // account i; matches need account in {3,13,23,33} and amount id > 20:
    // 23 and 33.
    assert_eq!(value, Value::Int64(2));
}

#[tokio::test]
async fn eliminated_filter_still_correct_under_projection() {
    let mut session = fixture().await;
    let result = session
        .execute(
            "SELECT a.id, t.amount FROM enf_accounts a JOIN enf_audit t ON t.account_id = a.id WHERE a.branch = 3 ORDER BY a.id",
            &[],
        )
        .await
        .unwrap();
    let trixdb_sql::Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let ids: Vec<Value> = rows.into_rows().unwrap().iter().map(|row| row.values[0].clone()).collect();
    assert_eq!(
        ids,
        vec![
            Value::Int64(3),
            Value::Int64(13),
            Value::Int64(23),
            Value::Int64(33)
        ]
    );
}
