//! J1 verification: covering index probes engage and reconstruct correctly.
#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, account_id INTEGER, amount INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_t_account ON t(account_id)", &[])
        .await
        .unwrap();
    let ins = session
        .prepare("INSERT INTO t VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=100i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i % 7), Value::Int64(i * 3)])
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

fn scalar(result: Execution) -> Value {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("rows expected")
    };
    rows.next_row().unwrap().expect("one row").values[0].clone()
}

#[tokio::test]
async fn covering_scan_engages_on_generic_index_scan() {
    let mut session = fixture().await;
    let before = session.plan_stats();
    let result = session
        .execute(
            "SELECT COUNT(account_id) FROM t WHERE account_id >= 0 AND id + 1 > 0",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(100));
    let after = session.plan_stats();
    assert!(
        after.covering_index_scans > before.covering_index_scans,
        "covering scan did not engage: before={} after={}",
        before.covering_index_scans,
        after.covering_index_scans
    );
}

#[tokio::test]
async fn non_covered_column_disables_covering() {
    let mut session = fixture().await;
    let before = session.plan_stats();
    let result = session
        .execute(
            "SELECT COUNT(amount) FROM t WHERE account_id >= 0 AND id + 1 > 0",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(100));
    let after = session.plan_stats();
    assert_eq!(
        after.covering_index_scans, before.covering_index_scans,
        "amount is not in the index — covering must not engage"
    );
}

#[tokio::test]
async fn covering_reconstructs_output_values_exactly() {
    let mut session = fixture().await;
    let result = session
        .execute(
            "SELECT account_id FROM t WHERE account_id >= 3 AND account_id <= 3 AND id + 1 > 0",
            &[],
        )
        .await
        .unwrap();
    let value = scalar(result);
    // account_id values are i % 7 — exact integer reconstruction.
    assert_eq!(value, Value::Int64(3));
}

async fn decimal_fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE a(id NUMBER PRIMARY KEY, branch NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE t(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER(10,2))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_a_branch ON a(branch)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_t_account ON t(account_id)", &[])
        .await
        .unwrap();
    let ins_a = session.prepare("INSERT INTO a VALUES(?, ?)").await.unwrap();
    let batch: Vec<Vec<Value>> = (1..=50i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i % 5)])
        .collect();
    session.execute_many(&ins_a, &batch).await.unwrap();
    let ins_t = session
        .prepare("INSERT INTO t VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=50i64)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64((i * 7 % 50) + 1),
                // Scale-preserving decimal payloads: 1.00 vs 1.0 must survive.
                Value::Decimal(if i % 2 == 0 {
                    "1.00".parse().unwrap()
                } else {
                    "1.0".parse().unwrap()
                }),
            ]
        })
        .collect();
    session.execute_many(&ins_t, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

#[tokio::test]
async fn decimal_join_key_covers_when_not_output_reachable() {
    let mut session = decimal_fixture().await;
    let before = session.plan_stats();
    // COUNT(*) reads nothing downstream; account_id is referenced only in
    // the join constraint — canonical covering is sound and must engage.
    let result = session
        .execute(
            "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 3",
            &[],
        )
        .await
        .unwrap();
    let count = scalar(result);
    let after = session.plan_stats();
    assert!(
        after.covering_index_scans > before.covering_index_scans,
        "decimal join probe must cover when the key never leaves join machinery"
    );
    // Correctness oracle: the same count through a base-scan plan.
    let truth = session
        .execute(
            "SELECT COUNT(*) FROM a, t WHERE t.account_id = a.id AND a.branch = 3",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(count, scalar(truth));
}

#[tokio::test]
async fn decimal_output_column_forbids_covering() {
    let mut session = decimal_fixture().await;
    // amount is projected — representation-sensitive. Any scan needing it
    // must not reconstruct canonically.
    let before = session.plan_stats();
    let result = session
        .execute(
            "SELECT t.amount FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 3 ORDER BY t.amount",
            &[],
        )
        .await
        .unwrap();
    let mut values = Vec::new();
    if let Outcome::Rows(mut rows) = result.outcome {
        while let Some(row) = rows.next_row().unwrap() {
            values.push(row.values[0].clone());
        }
    }
    // Scale preservation is the corruption detector: 1.00 and 1.0 must
    // round-trip distinctly, never canonicalized into one form.
    let has_scale2 = values
        .iter()
        .any(|value| matches!(value, Value::Decimal(d) if d.scale() == 2));
    let has_scale1 = values
        .iter()
        .any(|value| matches!(value, Value::Decimal(d) if d.scale() == 1));
    assert!(
        has_scale2 && has_scale1,
        "scale-preserving output corrupted: {values:?}"
    );
    let after = session.plan_stats();
    let delta = after.covering_index_scans - before.covering_index_scans;
    assert_eq!(
        delta, 0,
        "output-reachable decimal column must not cover-reconstruct"
    );
}

#[tokio::test]
async fn decimal_join_key_output_forbids_key_covering() {
    let mut session = decimal_fixture().await;
    let before = session.plan_stats();
    // account_id is projected here — output-reachable — so the probe must
    // fall back to base rows even though the join itself would cover.
    let result = session
        .execute(
            "SELECT t.account_id FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 3",
            &[],
        )
        .await
        .unwrap();
    let _ = scalar(result);
    let after = session.plan_stats();
    // Probes may still cover nothing: the count must not increase beyond
    // scans that legitimately cover exact columns. The assertion pins the
    // exact invariant: no covering scan reconstructed this output column.
    // (Exact-type scans elsewhere in the plan may still count.)
    let delta = after.covering_index_scans - before.covering_index_scans;
    assert_eq!(
        delta, 0,
        "output-reachable decimal key must not cover-reconstruct"
    );
}

/// Exact JOIN.md motivating fixture and query shape — covering engagement
/// on the real target, not just the simplified fixture above.
#[tokio::test]
async fn motivating_query_probe_covers() {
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
        .execute(
            "CREATE INDEX idx_accounts_branch ON bench_accounts(branch)",
            &[],
        )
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
        .execute(
            "CREATE INDEX idx_audit_account ON bench_audit(account_id)",
            &[],
        )
        .await
        .unwrap();
    let ins = session
        .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=500i64)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64((i - 1) % 100 + 1),
                Value::Int64(i * 3),
            ]
        })
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    let ins = session
        .prepare("INSERT INTO bench_audit VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=50i64)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64((i * 37 % 500) + 1),
                Value::Int64(i),
            ]
        })
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    let before = session.plan_stats();
    let result = session
        .execute(
            "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7",
            &[],
        )
        .await
        .unwrap();
    let _ = scalar(result);
    let after = session.plan_stats();
    let delta = after.covering_index_scans - before.covering_index_scans;
    assert!(
        delta > 0,
        "motivating query probes must cover — delta {delta}, counters {before:?} -> {after:?}"
    );
}

#[tokio::test]
async fn covering_scan_desc_index_column() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE d(id INTEGER PRIMARY KEY, k INTEGER, pad INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_d_k ON d(k DESC)", &[])
        .await
        .unwrap();
    let ins = session
        .prepare("INSERT INTO d VALUES(?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=20i64)
        .map(|i| vec![Value::Int64(i), Value::Int64((i * 3) % 11), Value::Int64(i)])
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // DESC-encoded components must invert back to the exact stored value.
    let before = session.plan_stats();
    let result = session
        .execute("SELECT k FROM d WHERE k = 6 AND id + 1 > 0", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(6));
    let after = session.plan_stats();
    assert!(
        after.covering_index_scans > before.covering_index_scans,
        "desc covering must engage"
    );
}

#[tokio::test]
async fn covering_scan_composite_index_and_pk_suffix() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE c(id INTEGER PRIMARY KEY, a INTEGER, b INTEGER, pad INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_c_ab ON c(a, b)", &[])
        .await
        .unwrap();
    let ins = session
        .prepare("INSERT INTO c VALUES(?, ?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=30i64)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64(i % 4),
                Value::Int64(i % 3),
                Value::Int64(i),
            ]
        })
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // a and b reconstruct from index components; id from the pk suffix.
    // All three are read by the query and covered by the key.
    let result = session
        .execute(
            "SELECT id, b FROM c WHERE a = 2 AND b = 2 AND id + 1 > 0 ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    let mut pairs = Vec::new();
    if let Outcome::Rows(mut rows) = result.outcome {
        while let Some(row) = rows.next_row().unwrap() {
            pairs.push((row.values[0].clone(), row.values[1].clone()));
        }
    }
    // a = 2 means id % 4 == 2; b = 2 means id % 3 == 2 — CRT: id ≡ 2 mod 12.
    let expected: Vec<(Value, Value)> = [2i64, 14, 26]
        .iter()
        .map(|id| (Value::Int64(*id), Value::Int64(2)))
        .collect();
    assert_eq!(pairs, expected);
}

#[tokio::test]
async fn covering_respects_delete_visibility() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE v(id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX idx_v_k ON v(k)", &[])
        .await
        .unwrap();
    let ins = session.prepare("INSERT INTO v VALUES(?, ?)").await.unwrap();
    let batch: Vec<Vec<Value>> = (1..=10i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(7)])
        .collect();
    session.execute_many(&ins, &batch).await.unwrap();
    session
        .execute("DELETE FROM v WHERE id <= 5", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // Deleted rows must never reconstruct: their index entries vanish in
    // the same commit as their base rows.
    let result = session
        .execute("SELECT COUNT(k) FROM v WHERE k = 7 AND id + 1 > 0", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(5));
}

#[tokio::test]
async fn covering_respects_uncommitted_overlay() {
    let mut session = {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE u(id INTEGER PRIMARY KEY, k INTEGER)", &[])
            .await
            .unwrap();
        session
            .execute("CREATE INDEX idx_u_k ON u(k)", &[])
            .await
            .unwrap();
        session.execute("COMMIT", &[]).await.unwrap();
        session
    };
    // Oracle transactions begin implicitly and autocommit is off: the
    // insert lives in the transaction overlay. Covering reads merge
    // overlay entries exactly like base-probing scans.
    session
        .execute("INSERT INTO u VALUES(1, 7)", &[])
        .await
        .unwrap();
    let result = session
        .execute("SELECT COUNT(k) FROM u WHERE k = 7 AND id + 1 > 0", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(1));
    session.execute("ROLLBACK", &[]).await.unwrap();
    let result = session
        .execute("SELECT COUNT(k) FROM u WHERE k = 7 AND id + 1 > 0", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(0));
}
