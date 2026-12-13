//! C4.4 measurement study: transaction-begin cost and read latency as a
//! function of active partition-file count. Snapshot capture is eager —
//! every partition file receives a redb read transaction at begin — so this
//! binary quantifies how that scales at 1/10/100/1000 files under point and
//! pruned reads. The numbers feed the ledger; they are not a pass/fail gate.

use std::hint::black_box;
use std::time::Instant;

use anyhow::Result;
use trixdb_sql::{prepared::Outcome as Outcome, SessionConfig};

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<()> {
    println!(
        "{:>6} {:>12} {:>12} {:>12} {:>10}",
        "files", "begin_us", "point_us", "pruned_us", "handles"
    );
    for &files in &[1usize, 10, 100, 1000] {
        measure(files).await?;
    }
    Ok(())
}

async fn measure(files: usize) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let engine = trixdb_sql::Engine::open(dir.path().join("db"))?;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE scale_t (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, payload INTEGER) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await?;

    // One row per distinct month partition, so every insert activates one
    // more physical file. Months are spaced from 2020 onward.
    for i in 0..files {
        let year = 2020 + (i / 12);
        let month = (i % 12) + 1;
        session
            .execute(
                &format!(
                    "INSERT INTO scale_t VALUES ({}, TIMESTAMP '{year}-{month:02}-15 00:00:00', {i})",
                    i + 1
                ),
                &[],
            )
            .await?;
        session.commit().await?;
    }

    // Begin latency: transaction begin includes the eager cross-file snapshot.
    let iterations = 20;
    let mut begin_total = 0u128;
    for _ in 0..iterations {
        let start = Instant::now();
        let txn = engine.storage().begin()?;
        begin_total += start.elapsed().as_micros();
        black_box(&txn);
        txn.rollback();
    }

    // Point read through SQL in autocommit-style fresh transactions.
    let mut point_total = 0u128;
    for _ in 0..iterations {
        let mut point_session = engine.session(SessionConfig::oracle());
        let start = Instant::now();
        let result = point_session
            .execute("SELECT payload FROM scale_t WHERE id = 1", &[])
            .await?;
        point_total += start.elapsed().as_micros();
        black_box(&result);
        point_session.rollback().await?;
    }

    // Pruned read: a range predicate that pruning reduces to one partition.
    let mut pruned_total = 0u128;
    for _ in 0..iterations {
        let mut pruned_session = engine.session(SessionConfig::oracle());
        let start = Instant::now();
        let result = pruned_session
            .execute(
                "SELECT payload FROM scale_t WHERE ts = TIMESTAMP '2020-01-15 00:00:00'",
                &[],
            )
            .await?;
        pruned_total += start.elapsed().as_micros();
        if let Outcome::Rows(mut rows) = result.outcome {
            black_box(rows.next_row()?);
        }
        pruned_session.rollback().await?;
    }

    println!(
        "{:>6} {:>12} {:>12} {:>12} {:>10}",
        files,
        begin_total / iterations,
        point_total / iterations,
        pruned_total / iterations,
        files + 1,
    );
    Ok(())
}
