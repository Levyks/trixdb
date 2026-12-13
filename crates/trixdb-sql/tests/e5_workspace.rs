//! E5 workspace-memory acceptance: retained memory is the budget contract,
//! not rows examined. A long streaming aggregate over many rows fits a tiny
//! workspace, while many distinct groups, large sorts and big distinct sets
//! stop at the cap with a structured resource error.

#![cfg(feature = "test-support")]

use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, Session, SessionConfig};

async fn fixture(rows: i64, budget_bytes: u64) -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = budget_bytes;
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE ws (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    let stmt = session
        .prepare("INSERT INTO ws (id, k, v) VALUES (?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=rows)
        .map(|i| vec![Value::Int64(i), Value::Int64(i % 7), Value::Int64(i)])
        .collect();
    session.execute_many(&stmt, &batch).await.unwrap();
    session.commit().await.unwrap();
    session
}

async fn pull_all(mut cursor: trixdb_sql::prepared::QueryCursor) -> usize {
    let mut count = 0;
    while cursor.next_row().unwrap().is_some() {
        count += 1;
    }
    count
}

/// 20k rows streamed through a global COUNT in a workspace far smaller than
/// the input: rows examined are work, not retention.
#[tokio::test]
async fn streaming_count_fits_tiny_workspace() {
    // Input is ~20k rows * ~100 bytes estimated = ~2MB of row data; the
    // workspace budget is 8 KiB — two orders of magnitude below input size.
    let mut session = fixture(20_000, 8 << 10).await;
    let mut cursor = session
        .query("SELECT COUNT(*), SUM(v) FROM ws", &[])
        .await
        .unwrap();
    let mut rows = 0;
    while cursor.next_row().unwrap().is_some() {
        rows += 1;
    }
    assert_eq!(rows, 1, "one aggregate row, no resource error");
}

/// Grouped aggregation over few distinct keys also fits — retention is
/// per-group, not per-row.
#[tokio::test]
async fn few_groups_fit_tiny_workspace() {
    let mut session = fixture(20_000, 16 << 10).await;
    assert_eq!(
        pull_all(
            session
                .query("SELECT k, COUNT(*) FROM ws GROUP BY k", &[])
                .await
                .unwrap()
        )
        .await,
        7,
        "7 groups stream under a small cap"
    );
}

/// Many distinct groups exceed a small cap with a structured error — the
/// per-group retention is the charged memory.
#[tokio::test]
async fn many_distinct_groups_stop_at_cap() {
    // 20k rows with k = id % 7 — regroup by v instead (20k distinct keys).
    let mut session = fixture(20_000, 16 << 10).await;
    let mut cursor = session
        .query("SELECT v, COUNT(*) FROM ws GROUP BY v", &[])
        .await
        .unwrap();
    let mut error = None;
    loop {
        match cursor.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    let error = error.expect("20k distinct groups must exceed a 16KiB workspace");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "structured resource error, got {error:?}"
    );
}

/// A large sort stops at the cap — sort buffers are retained workspace.
#[tokio::test]
async fn large_sort_stops_at_cap() {
    let mut session = fixture(20_000, 16 << 10).await;
    let mut cursor = session
        .query("SELECT id, v FROM ws ORDER BY v DESC", &[])
        .await
        .unwrap();
    let mut error = None;
    loop {
        match cursor.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    let error = error.expect("20k-row sort must exceed a 16KiB workspace");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "structured resource error, got {error:?}"
    );
}

/// DISTINCT charges retention per distinct key, not per input row: many
/// duplicates of few keys fit, while many distinct keys do not.
#[tokio::test]
async fn distinct_charges_keys_not_rows() {
    // k has only 7 distinct values across 20k rows — fits easily.
    let mut session = fixture(20_000, 16 << 10).await;
    assert_eq!(
        pull_all(
            session
                .query("SELECT DISTINCT k FROM ws", &[])
                .await
                .unwrap()
        )
        .await,
        7
    );
    // id is distinct per row — 20k distinct keys blow the same cap.
    let mut session = fixture(20_000, 16 << 10).await;
    let mut cursor = session.query("SELECT DISTINCT id FROM ws", &[]).await.unwrap();
    let mut error = None;
    loop {
        match cursor.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    assert!(
        matches!(error.expect("distinct ids must exceed the cap"), DbError::ResourceExceeded(_)),
        "distinct keys are the charged retention"
    );
}

/// A long indexed nested loop join does not accumulate chunk memory across
/// the whole input — per-chunk retention is released at refill.
#[tokio::test]
async fn join_chunks_do_not_accumulate() {
    let mut session = fixture(20_000, 64 << 10).await;
    session
        .execute("CREATE TABLE ws_r (id NUMBER PRIMARY KEY, x NUMBER)", &[])
        .await
        .unwrap();
    let stmt = session
        .prepare("INSERT INTO ws_r (id, x) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=20_000i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    session.execute_many(&stmt, &batch).await.unwrap();
    session.commit().await.unwrap();
    // 20k outer rows probe 20k inner rows — chunk memory must cycle, or this
    // exceeds a 64 KiB budget within a few hundred rows.
    let mut cursor = session
        .query("SELECT COUNT(*) FROM ws JOIN ws_r ON ws_r.id = ws.id", &[])
        .await
        .unwrap();
    let mut rows = 0;
    while cursor.next_row().unwrap().is_some() {
        rows += 1;
    }
    assert_eq!(rows, 1, "join count completes within the cycling budget");
}
