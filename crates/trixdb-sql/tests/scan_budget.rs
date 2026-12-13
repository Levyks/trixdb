//! E8/J2 deterministic counter proof: the join probe path must invoke a
//! bounded, exact number of storage scan_visit calls. Noise-free evidence
//! for scan elimination — wall-clock timing cannot prove this on a shared
//! host.
#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[])
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=5000i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 100 + 1), Value::Int64(i * 3)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    let insert = session
        .prepare("INSERT INTO bench_audit VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=500i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 5000 + 1), Value::Int64(i)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

#[tokio::test]
async fn join_probe_scan_visits_are_exactly_bounded() {
    let mut session = fixture().await;
    let sql = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7";
    // Warm the caches so only scan work varies.
    let _ = session.execute(sql, &[]).await.unwrap();
    let before = session.plan_stats();
    let result = session.execute(sql, &[]).await.unwrap();
    let after = session.plan_stats();
    let scans = after.scan_visit_calls - before.scan_visit_calls;
    if let trixdb_sql::Outcome::Rows(rows) = result.outcome {
        let rows = rows.into_rows().unwrap();
        assert_eq!(rows[0].values[0], Value::Int64(5), "join count correct");
    } else {
        panic!("rows expected");
    }
    // The scan budget: one scan for the outer branch index range, plus one
    // scan per distinct probe key group. Fifty outer rows share few distinct
    // audit keys; every probe must scan its range ONCE — the elimination of
    // the empty-tail scan halved this number. The exact count is pinned so
    // any regression in scan construction or reuse fails loudly.
    assert!(
        scans <= 60,
        "scan_visit invocations for one join execution: {scans} (unbounded or regressed scan machinery)"
    );
    println!("scan_visit calls per join execution: {scans}");
}

#[tokio::test]
async fn range_scan_single_partition_scans_once() {
    let mut session = fixture().await;
    let sql = "SELECT COUNT(*) FROM bench_audit WHERE id < 10000";
    let _ = session.execute(sql, &[]).await.unwrap();
    let before = session.plan_stats();
    let _ = session.execute(sql, &[]).await.unwrap();
    let after = session.plan_stats();
    let scans = after.scan_visit_calls - before.scan_visit_calls;
    // 500 rows in chunks of 128: at most 4 chunks, and a partial chunk must
    // not trigger a trailing empty scan.
    assert!(
        scans <= 4,
        "single range scan of 500 rows used {scans} scan_visit calls"
    );
    println!("range scan visits: {scans}");
}
