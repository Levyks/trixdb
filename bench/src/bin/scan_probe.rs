//! Scan-path cost attribution probe (P3): isolates the per-row cost at each
//! layer for a 100k-row scan in file mode —
//!   1. raw redb storage scan of 100k synthetic entries (no SQL at all)
//!   2. SELECT COUNT(*) — pipeline with zero-column projection need
//!   3. SELECT SUM(amount) — one decoded column + aggregate
//!   4. SELECT amount, label — full row materialization
//!   5. memory-backend COUNT(*) for the redb/memory split
//! Ratios between layers pin where the ~420ns/row goes.

use std::time::Instant;

use anyhow::Result;
use trixdb::{Database, prepared::Outcome as Outcome, Value};
use trixdb_storage::{Storage, Visit};

fn batch_rows(start: i64, count: i64) -> Vec<Vec<Value>> {
    (0..count)
        .map(|j| {
            let id = start + j;
            vec![
                Value::Int64(id),
                Value::Int64(id % 5000 * 733),
                Value::Varchar(format!("label-{}", id % 997)),
            ]
        })
        .collect()
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

const ROWS: i64 = 100_000;
const ITERS: u64 = 20;

fn per_row(elapsed: std::time::Duration) -> u64 {
    elapsed.as_nanos() as u64 / ITERS / ROWS as u64
}

/// Time each iteration separately and report the MINIMUM per-row cost —
/// robust against interference from concurrent builds on a shared machine,
/// unlike the mean.
macro_rules! measure_min {
    ($iters:expr, $body:expr) => {{
        let mut best = u128::MAX;
        for _ in 0..$iters {
            let started = Instant::now();
            $body;
            best = best.min(started.elapsed().as_nanos());
        }
        best as u64 / ROWS as u64
    }};
}

async fn run() -> Result<()> {
    // ---- Layer 1: raw storage scan, no SQL anywhere. ----
    {
        let dir = tempfile::tempdir()?;
        let storage = Storage::redb(dir.path().join("raw.redb"))?;
        storage.ensure_partition(1)?;
        // Load 100k synthetic rows shaped like real table rows: one partition,
        // 16-byte keys, ~40-byte values.
        for chunk in 0..100u64 {
            let mut txn = storage.begin()?;
            for i in 0..1000u64 {
                let id = chunk * 1000 + i;
                let mut key = Vec::with_capacity(16);
                key.extend_from_slice(b"rowkey01");
                key.extend_from_slice(&id.to_be_bytes());
                let value = vec![b'x'; 40];
                txn.put(1, key, value);
            }
            txn.commit().await?;
        }
        // Measure the merged streaming scan.
        let started = Instant::now();
        let mut seen = 0u64;
        for _ in 0..ITERS {
            let txn = storage.begin()?;
            let mut count = 0u64;
            let mut visitor = |_: &[u8], _: &[u8]| -> Result<Visit, trixdb_core::DbError> {
                count += 1;
                Ok(Visit::Continue)
            };
            txn.scan_visit(1, &[0u8], &[0xffu8; 64], &mut visitor)?;
            seen = count;
        }
        println!(
            "layer1 raw redb scan_visit ({seen} entries): {} ns/row",
            per_row(started.elapsed())
        );
    }

    // ---- SQL layers over a real engine table, file mode. ----
    let dir = tempfile::tempdir()?;
    let db = Database::open(dir.path().join("probe.redb"))?;
    let mut session = db.session();
    session
        .execute(
            "CREATE TABLE probe_big (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
            &[],
        )
        .await?;
    session.commit().await?;
    let insert = session
        .prepare("INSERT INTO probe_big VALUES (?, ?, ?)")
        .await?;
    let mut base = 1i64;
    while base <= ROWS {
        let rows = batch_rows(base, 1000.min(ROWS - base + 1));
        session
            .execute_many(&insert, &rows)
            .await
            .map_err(|e| anyhow::anyhow!(e.error.to_string()))?;
        session.commit().await?;
        base += 1000;
    }
    println!("seeded {ROWS} rows (file mode)");

    // Layer 2: COUNT(*).
    let ns = measure_min!(ITERS, {
        let outcome = session
            .execute("SELECT COUNT(*) FROM probe_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!()
        };
        std::hint::black_box(rows.into_rows().unwrap());
    });
    println!("layer2 SELECT COUNT(*): {ns} ns/row (min)");

    // Layer 3: SUM(amount).
    let ns = measure_min!(ITERS, {
        let outcome = session
            .execute("SELECT SUM(amount) FROM probe_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!()
        };
        std::hint::black_box(rows.into_rows().unwrap());
    });
    println!("layer3 SELECT SUM(amount): {ns} ns/row (min)");

    // Layer 4: full materialization.
    let ns = measure_min!(ITERS, {
        let outcome = session
            .execute("SELECT amount, label FROM probe_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!()
        };
        std::hint::black_box(rows.into_rows().unwrap().len());
    });
    println!("layer4 SELECT amount,label materialized: {ns} ns/row (min)");

    // Layer 5: same queries against the memory backend — splits redb cost
    // from engine-pipeline cost.
    let mem = Database::in_memory()?;
    let mut msession = mem.session();
    msession
        .execute(
            "CREATE TABLE probe_big (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
            &[],
        )
        .await?;
    msession.commit().await?;
    let insert = msession
        .prepare("INSERT INTO probe_big VALUES (?, ?, ?)")
        .await?;
    let mut base = 1i64;
    while base <= ROWS {
        let rows = batch_rows(base, 1000.min(ROWS - base + 1));
        msession
            .execute_many(&insert, &rows)
            .await
            .map_err(|e| anyhow::anyhow!(e.error.to_string()))?;
        msession.commit().await?;
        base += 1000;
    }
    let ns = measure_min!(ITERS, {
        let outcome = msession
            .execute("SELECT COUNT(*) FROM probe_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!()
        };
        std::hint::black_box(rows.into_rows().unwrap());
    });
    println!("layer5 COUNT(*) memory backend: {ns} ns/row (min)");
    let ns = measure_min!(ITERS, {
        let outcome = msession
            .execute("SELECT SUM(amount) FROM probe_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!()
        };
        std::hint::black_box(rows.into_rows().unwrap());
    });
    println!("layer5 SUM(amount) memory backend: {ns} ns/row (min)");
    Ok(())
}
