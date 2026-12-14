//! E5 resource inventory: zero-budget behavior, early-close bounded work,
//! exact EOF, stuck-midfetch release and lease counting. These tests pin
//! the resource contract â€” memory, snapshot leases and cancellation slots
//! are accounted from acquisition until release, never leaked past the
//! lifetime of the cursor or transaction that owns them.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig};

async fn fixture(rows: i64, budget_bytes: u64) -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = budget_bytes;
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE ri (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    let stmt = session
        .prepare("INSERT INTO ri (id, k, v) VALUES (?, ?, ?)")
        .await
        .unwrap();
    for chunk in (1..=rows).collect::<Vec<_>>().chunks(1000) {
        let batch: Vec<Vec<Value>> = chunk
            .iter()
            .map(|&i| vec![Value::Int64(i), Value::Int64(i % 7), Value::Int64(i)])
            .collect();
        session.execute_many(&stmt, &batch).await.unwrap();
    }
    session.commit().await.unwrap();
    session
}

/// A literal zero byte budget still admits constant-space streaming work:
/// rows examined are work, not retention, and a streaming COUNT retains
/// only a handful of accumulator bytes â€” which even zero tolerance must
/// not charge, because nothing is retained per row.
#[tokio::test]
async fn zero_budget_admits_streaming_count() {
    let mut session = fixture(5_000, 0).await;
    let mut cursor = session
        .query("SELECT COUNT(*) FROM ri", &[])
        .await
        .unwrap();
    let mut rows = 0;
    while cursor.next_row().unwrap().is_some() {
        rows += 1;
    }
    assert_eq!(rows, 1, "streaming COUNT fits a zero workspace budget");
}

/// The same zero budget stops a materializing sort immediately with a
/// structured resource error â€” never a panic, never unbounded growth.
#[tokio::test]
async fn zero_budget_stops_sort_with_structured_error() {
    let mut session = fixture(1_000, 0).await;
    let mut cursor = session
        .query("SELECT v FROM ri ORDER BY v", &[])
        .await
        .unwrap();
    let mut error = None;
    loop {
        match cursor.next_row() {
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    let error = error.expect("a zero-budget sort must fail");
    assert!(
        matches!(error, trixdb_core::DbError::ResourceExceeded(_)),
        "structured resource error, got: {error:?}"
    );
}

/// Exact EOF at the embedded boundary: a cursor yields exactly the rows of
/// the result and then fuses â€” repeated pulls after exhaustion return None
/// without error, never duplicating or inventing rows.
#[tokio::test]
async fn exact_eof_fuses_after_last_row() {
    let mut session = fixture(50, u64::MAX).await;
    let mut cursor = session
        .query("SELECT id FROM ri WHERE id <= 10 ORDER BY id", &[])
        .await
        .unwrap();
    let mut seen = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        seen.push(row.values[0].clone());
    }
    assert_eq!(seen.len(), 10, "exactly the qualifying rows");
    for _ in 0..3 {
        assert!(
            cursor.next_row().unwrap().is_none(),
            "exhausted cursor stays exhausted"
        );
    }
}

/// Early close performs bounded work independent of table size. A
/// close-after-one-row scan over 50k rows must cost a small fraction of
/// the full scan over the same table â€” laziness is structural, so the
/// margin is orders of magnitude rather than noise-level. The control is
/// measured on the same table in the same session, so machine speed and
/// noise cancel out of the ratio.
#[tokio::test]
async fn early_close_is_bounded_work() {
    let mut session = fixture(50_000, u64::MAX).await;

    // Control: full scan cost on this table.
    let full_start = Instant::now();
    let mut cursor = session.query("SELECT id FROM ri", &[]).await.unwrap();
    let mut rows = 0;
    while cursor.next_row().unwrap().is_some() {
        rows += 1;
    }
    assert_eq!(rows, 50_000);
    let full_elapsed = full_start.elapsed();

    // Measured: open, pull exactly one row, drop â€” repeated for stability.
    let mut close_elapsed = std::time::Duration::ZERO;
    for _ in 0..20 {
        let start = Instant::now();
        let mut cursor = session.query("SELECT id FROM ri", &[]).await.unwrap();
        let first = cursor.next_row().unwrap();
        assert!(first.is_some(), "the one fetched row exists");
        drop(cursor);
        close_elapsed += start.elapsed();
    }
    let per_close = close_elapsed / 20;
    assert!(
        per_close < full_elapsed / 5,
        "close-after-one-row ({per_close:?}) must be bounded well below the full scan ({full_elapsed:?})"
    );
}

/// A cursor abandoned mid-stream releases its session-visible resources:
/// the session remains fully usable, a later cancellation cannot reach
/// into the dead cursor's generation, and new statements stream normally.
#[tokio::test]
async fn stuck_midfetch_releases_session_state() {
    let mut session = fixture(5_000, u64::MAX).await;
    {
        let mut cursor = session.query("SELECT id FROM ri", &[]).await.unwrap();
        cursor.next_row().unwrap().expect("row 1");
        cursor.next_row().unwrap().expect("row 2");
        // Drop mid-stream: 4,998 rows never fetched.
    }
    // The session answers new work immediately and correctly.
    let mut cursor = session
        .query("SELECT COUNT(*) FROM ri", &[])
        .await
        .unwrap();
    let row = cursor.next_row().unwrap().expect("count row");
    assert_eq!(row.values[0], Value::Int64(5_000));
    drop(cursor);

    // Cancelling now â€” with no statement in flight â€” must not disturb the
    // next statement: no stale generation may be armed by the dead cursor.
    session.cancellation().cancel();
    let mut cursor = session
        .query("SELECT id FROM ri WHERE id <= 3 ORDER BY id", &[])
        .await
        .unwrap();
    let mut count = 0;
    while cursor.next_row().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 3, "a stale cursor generation must not survive drop");
}

/// Writer-lease counting: transactions pin exactly one lease while open
/// and release it on every terminal path â€” commit, rollback and drop.
#[tokio::test]
async fn writer_leases_are_counted_until_released() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE lt (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    let storage = engine.storage().clone();
    let baseline = storage.live_writer_leases();

    // Oracle config does not autocommit: the DDL above leaves a transaction
    // open. Commit it away to reach a clean baseline first.
    session.commit().await.unwrap();
    let settled = storage.live_writer_leases();
    assert!(
        settled <= baseline,
        "commit releases the lease its transaction pinned"
    );

    // Open transaction: one lease pinned.
    session
        .execute("INSERT INTO lt (id) VALUES (1)", &[])
        .await
        .unwrap();
    let open = storage.live_writer_leases();
    assert_eq!(
        open,
        settled + 1,
        "exactly one lease per open transaction"
    );

    // Commit releases it.
    session.commit().await.unwrap();
    assert_eq!(storage.live_writer_leases(), settled);

    // Rollback releases it.
    session
        .execute("INSERT INTO lt (id) VALUES (2)", &[])
        .await
        .unwrap();
    assert_eq!(storage.live_writer_leases(), settled + 1);
    session.rollback().await.unwrap();
    assert_eq!(storage.live_writer_leases(), settled);

    // Drop of the whole session releases it.
    session
        .execute("INSERT INTO lt (id) VALUES (3)", &[])
        .await
        .unwrap();
    assert_eq!(storage.live_writer_leases(), settled + 1);
    drop(session);
    assert_eq!(
        storage.live_writer_leases(),
        settled,
        "a dropped session must not leak its writer lease"
    );
}
