//! P3.1.5 acceptance measurement: a nonblocking unfiltered first batch must
//! cost proportionally to the requested batch, independent of total table
//! size â€” the streaming cursor touches only what it returns.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, SessionConfig};

async fn fixture(rows: i64) -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let insert = session
        .prepare("INSERT INTO t (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let mut batch = Vec::new();
    for i in 1..=rows {
        batch.push(vec![Value::Int64(i), Value::Int64(i * 7)]);
        if batch.len() == 2000 {
            session.execute_many(&insert, &batch).await.unwrap();
            batch.clear();
        }
    }
    if !batch.is_empty() {
        session.execute_many(&insert, &batch).await.unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn first_batch_cost(session: &mut trixdb_sql::Session, fetch_rows: usize) -> (u128, usize) {
    // Generic pipeline guaranteed by the non-simple conjunct.
    let stmt = session
        .prepare("SELECT id, v FROM t WHERE id + 1 > 0 ORDER BY id")
        .await
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).await.unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!()
    };
    let start = Instant::now();
    let batch = cursor.fetch(fetch_rows, usize::MAX).unwrap();
    let elapsed = start.elapsed().as_micros();
    (elapsed, batch.len())
}

#[tokio::test]
async fn first_batch_scales_with_batch_not_table_size() {
    // 5k vs 100k rows (memory backend keeps the test fast; the scaling
    // property is what matters, not the constant).
    let mut small = fixture(5_000).await;
    let mut big = fixture(100_000).await;

    // Warm-up so one-time costs (plan caches) do not pollute either side.
    let _ = first_batch_cost(&mut small, 100).await;
    let _ = first_batch_cost(&mut big, 100).await;

    let mut small_times = Vec::new();
    let mut big_times = Vec::new();
    for _ in 0..10 {
        let (elapsed, len) = first_batch_cost(&mut small, 100).await;
        assert_eq!(len, 100);
        small_times.push(elapsed);
        let (elapsed, len) = first_batch_cost(&mut big, 100).await;
        assert_eq!(len, 100);
        big_times.push(elapsed);
    }
    let small_min = *small_times.iter().min().unwrap();
    let big_min = *big_times.iter().min().unwrap();
    println!(
        "first batch of 100: 5k table = {small_min}Âµs, 100k table = {big_min}Âµs, ratio = {:.2}",
        big_min as f64 / small_min.max(1) as f64
    );
    // The batch is identical (100 rows); the 20x table must not cost
    // meaningfully more. Generous bound for CI noise: the spec property is
    // independence, so any small constant factor passes; a scan-all-then-
    // batch implementation would cost ~20x.
    assert!(
        big_min < small_min * 4 + 500,
        "first batch on 100k rows ({big_min}Âµs) must not scale with table size (5k = {small_min}Âµs)"
    );
}

#[tokio::test]
async fn first_batch_cost_tracks_requested_size() {
    let mut session = fixture(100_000).await;
    let _ = first_batch_cost(&mut session, 10).await;
    let mut t10 = u128::MAX;
    let mut t1000 = u128::MAX;
    for _ in 0..10 {
        let (elapsed, len) = first_batch_cost(&mut session, 10).await;
        assert_eq!(len, 10);
        t10 = t10.min(elapsed);
        let (elapsed, len) = first_batch_cost(&mut session, 1000).await;
        assert_eq!(len, 1000);
        t1000 = t1000.min(elapsed);
    }
    let (t_full, full_len) = first_batch_cost(&mut session, 100_000).await;
    assert_eq!(full_len, 100_000);
    println!("batch 10 = {t10}µs, batch 1000 = {t1000}µs, full 100k = {t_full}µs");
    // 1000 rows (1% of the 100k table) must stay far below a full-table scan
    // regardless of debug optimization level or host speed.
    assert!(
        t1000 * 10 < t_full,
        "batch of 1000 ({t1000}µs) must be far below full-scan cost ({t_full}µs)"
    );
}
