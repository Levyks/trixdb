//! P3.3 lazy scan proofs: bounded-prefix access for short-circuiting
//! pipelines, chunk-boundary correctness, index scan streaming.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture(rows: i64) -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    // Batch inserts for speed.
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    for base in (0..rows).step_by(1000) {
        let batch: Vec<Vec<Value>> = (base..(base + 1000).min(rows))
            .map(|index| vec![Value::Int64(index), Value::Int64(index * 2)])
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
    (engine, session)
}

fn scalar(result: Execution) -> Value {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.next_row().unwrap().unwrap().values.remove(0)
}

#[tokio::test]
async fn limit_one_reads_bounded_prefix() {
    // FETCH FIRST-style short-circuit: LIMIT 1 over a large table must cost
    // the same as over a small one. Measure wall time for both sizes and
    // require the large-table query within a generous factor of the small
    // one â€” the pre-P3.3 eager scan scaled linearly instead.
    let (small_engine, mut small) = fixture(128).await;
    let _ = small_engine;
    let start = std::time::Instant::now();
    for _ in 0..50 {
        let result = small
            .execute(
                "SELECT v FROM items ORDER BY id FETCH FIRST 1 ROWS ONLY",
                &[],
            )
            .await;
        // FETCH FIRST may be unsupported; LIMIT is the portable shape.
        // Lazy execution: rows must be pulled or the loop measures only
        // planning â€” exactly the work this test exists to time.
        match result {
            Err(_) => {
                let mut cursor = small
                    .query("SELECT v FROM items ORDER BY id LIMIT 1", &[])
                    .await
                    .unwrap();
                while cursor.next_row().unwrap().is_some() {}
            }
            Ok(result) => {
                let trixdb_sql::Outcome::Rows(mut cursor) = result.outcome else {
                    panic!("expected rows");
                };
                while cursor.next_row().unwrap().is_some() {}
            }
        }
    }
    let small_time = start.elapsed();

    let (large_engine, mut large) = fixture(8192).await;
    let _ = large_engine;
    let start = std::time::Instant::now();
    for _ in 0..50 {
        let mut cursor = large
            .query("SELECT v FROM items ORDER BY id LIMIT 1", &[])
            .await
            .unwrap();
        while cursor.next_row().unwrap().is_some() {}
    }
    let large_time = start.elapsed();
    // 64x more rows must not cost anywhere near 64x more time. Generous
    // bound to avoid flake: the eager implementation would show ~64x.
    assert!(
        large_time.as_micros() < small_time.as_micros().max(1) * 20,
        "large {large_time:?} vs small {small_time:?} â€” scan is not bounded-prefix"
    );
}

#[tokio::test]
async fn chunked_scan_ordering_is_exact() {
    // 1000 rows â€” many chunk boundaries at size 128 â€” scanned in full must
    // arrive in exact key order with correct values.
    let (_engine, mut session) = fixture(1000).await;
    let result = session
        .execute("SELECT id, v FROM items ORDER BY id", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let rows = rows.into_rows().unwrap();
    assert_eq!(rows.len(), 1000);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.values[0], Value::Int64(index as i64), "row {index}");
        assert_eq!(row.values[1], Value::Int64(index as i64 * 2), "row {index}");
    }
}

#[tokio::test]
async fn unfiltered_scan_ordering_is_exact() {
    // Without ORDER BY the scan arrives in physical key order â€” still exact.
    let (_engine, mut session) = fixture(300).await;
    let result = session.execute("SELECT id FROM items", &[]).await.unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let ids: Vec<i64> = rows
        .into_rows().unwrap()
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(id) => id,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(ids.len(), 300);
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "physical scan order must be ascending keys");
    assert_eq!(ids[0], 0);
    assert_eq!(ids[299], 299);
}

#[tokio::test]
async fn index_scan_streams_correctly() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, grp NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX items_grp ON items (grp)", &[])
        .await
        .unwrap();
    // 400 rows across 4 groups â€” index entries cross chunk boundaries.
    let insert = session
        .prepare("INSERT INTO items (id, grp) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..400i64)
        .map(|index| vec![Value::Int64(index), Value::Int64(index % 4)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let result = session
        .execute("SELECT COUNT(*) FROM items WHERE grp = 2", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(100));
    // Point lookups and range scans still exact through the lazy path.
    let result = session
        .execute("SELECT COUNT(*) FROM items WHERE id >= 350", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(50));
}

#[tokio::test]
async fn limit_independent_of_table_size_correctness() {
    // Result correctness for short limits: the first rows in key order.
    let (_engine, mut session) = fixture(1000).await;
    for (limit, expect_last) in [(1i64, 0i64), (2, 1), (127, 126), (128, 127), (129, 128)] {
        let result = session
            .execute(
                &format!("SELECT id FROM items ORDER BY id LIMIT {limit}"),
                &[],
            )
            .await
            .unwrap();
        let Outcome::Rows(rows) = result.outcome else {
            panic!()
        };
        let rows = rows.into_rows().unwrap();
        assert_eq!(rows.len() as i64, limit, "limit {limit}");
        assert_eq!(rows.last().unwrap().values[0], Value::Int64(expect_last));
    }
}
