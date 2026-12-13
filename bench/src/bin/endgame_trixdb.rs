//! Endgame comparison: trixdb in-process, FILE MODE (redb, immediate
//! durability) running the same logical workloads as `endgame_oracle.py`
//! runs against a real Oracle database in Docker. Emits one JSON document
//! with per-op latency/throughput statistics; the comparison report merges
//! the two sides.
//!
//! Ops split into two families, mirroring the sybil bench methodology:
//!   latency ops    — tiny statements, many iterations, per-op wall clock
//!   throughput ops — scan/sort/aggregate/bulk-write over a large table
//!
//! Environment:
//!   ENDGAME_ITERS        latency iterations   (default 2000)
//!   ENDGAME_HEAVY_ITERS  throughput iterations(default 30)
//!   ENDGAME_BIG_ROWS     rows in bench_big    (default 100000)
//!   ENDGAME_OUT          write JSON here      (default stdout)

use std::time::Instant;

use anyhow::Result;
use trixdb::{Database, prepared::Outcome as Outcome, Value};

fn iters() -> usize {
    std::env::var("ENDGAME_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000)
}
fn heavy_iters() -> usize {
    std::env::var("ENDGAME_HEAVY_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30)
}
fn big_rows() -> i64 {
    std::env::var("ENDGAME_BIG_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000)
}

const SMALL_ROWS: i64 = 5000;

struct Stats {
    samples_us: Vec<u64>,
}

impl Stats {
    fn new() -> Self {
        Self {
            samples_us: Vec::new(),
        }
    }
    fn record(&mut self, started: Instant) {
        self.samples_us.push(started.elapsed().as_micros() as u64);
    }
    fn json(&self, op: &str) -> String {
        let mut sorted = self.samples_us.clone();
        sorted.sort_unstable();
        let total: u64 = sorted.iter().sum();
        let n = sorted.len().max(1) as u64;
        let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        let p95 = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(0);
        let mean = total / n;
        let ops_per_sec = if total == 0 {
            0.0
        } else {
            sorted.len() as f64 * 1_000_000.0 / total as f64
        };
        format!(
            "    \"{op}\": {{\"iterations\": {}, \"mean_us\": {mean}, \"p50_us\": {p50}, \"p95_us\": {p95}, \"ops_per_sec\": {ops_per_sec:.1}}}",
            sorted.len()
        )
    }
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

fn batch_rows(start: i64, count: i64, label: &str) -> Vec<Vec<Value>> {
    (0..count)
        .map(|j| {
            let id = start + j;
            vec![
                Value::Int64(id),
                Value::Int64(id % 5000 * 733),
                Value::Varchar(format!("{label}-{}", id % 997)),
            ]
        })
        .collect()
}

async fn run() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::open(dir.path().join("endgame.redb"))?;
    let mut session = db.session();

    // ---- schema ----
    for sql in [
        "CREATE TABLE bench_small (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
        "CREATE TABLE bench_big (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
        "CREATE TABLE bench_scratch (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
    ] {
        session.execute(sql, &[]).await?;
    }
    session.commit().await?;

    // ---- seed bench_small ----
    let seed = Instant::now();
    let insert_small = session
        .prepare("INSERT INTO bench_small VALUES (?, ?, ?)")
        .await?;
    let mut base = 1i64;
    while base <= SMALL_ROWS {
        let rows = batch_rows(base, 500.min(SMALL_ROWS - base + 1), "label");
        session
            .execute_many(&insert_small, &rows)
            .await
            .map_err(|e| anyhow::anyhow!(e.error.to_string()))?;
        session.commit().await?;
        base += 500;
    }
    println!("seeded bench_small in {:?}", seed.elapsed());

    // ---- seed bench_big ----
    let seed = Instant::now();
    let insert_big = session
        .prepare("INSERT INTO bench_big VALUES (?, ?, ?)")
        .await?;
    let rows_total = big_rows();
    let mut base = 1i64;
    while base <= rows_total {
        let rows = batch_rows(base, 1000.min(rows_total - base + 1), "big-label");
        session
            .execute_many(&insert_big, &rows)
            .await
            .map_err(|e| anyhow::anyhow!(e.error.to_string()))?;
        session.commit().await?;
        base += 1000;
    }
    println!(
        "seeded bench_big ({rows_total} rows) in {:?}",
        seed.elapsed()
    );

    let mut results: Vec<String> = Vec::new();
    let light = iters();
    let heavy = heavy_iters();

    // ---- latency: point select by pk ----
    let mut stats = Stats::new();
    for i in 0..light + 200 {
        let key = (i as i64 * 37) % SMALL_ROWS + 1;
        let started = Instant::now();
        let outcome = session
            .execute(
                "SELECT amount, label FROM bench_small WHERE id = :1",
                &[Value::Int64(key)],
            )
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!("point select returned no rows")
        };
        // Lazy execution: the pull is the work — it must be inside the timing.
        assert_eq!(rows.into_rows().unwrap().len(), 1, "point select missed key {key}");
        if i >= 200 {
            stats.record(started);
        }
    }
    results.push(stats.json("point_select"));

    // ---- latency: single-row insert + commit ----
    let mut stats = Stats::new();
    let mut scratch_id = 10_000_000i64;
    for i in 0..light + 200 {
        scratch_id += 1;
        let started = Instant::now();
        session
            .execute(
                "INSERT INTO bench_scratch VALUES (:1, :2, :3)",
                &[
                    Value::Int64(scratch_id),
                    Value::Int64(4242),
                    Value::Varchar("scratch".into()),
                ],
            )
            .await?;
        session.commit().await?;
        if i >= 200 {
            stats.record(started);
        }
    }
    results.push(stats.json("point_insert_commit"));

    // ---- latency: point update + commit ----
    let mut stats = Stats::new();
    for i in 0..light + 200 {
        let key = (i as i64 * 53) % SMALL_ROWS + 1;
        let started = Instant::now();
        session
            .execute(
                "UPDATE bench_small SET amount = amount + 1 WHERE id = :1",
                &[Value::Int64(key)],
            )
            .await?;
        session.commit().await?;
        if i >= 200 {
            stats.record(started);
        }
    }
    results.push(stats.json("point_update_commit"));

    // ---- throughput: bulk insert rows/sec ----
    let insert_scratch = session
        .prepare("INSERT INTO bench_scratch VALUES (?, ?, ?)")
        .await?;
    let mut stats = Stats::new();
    let mut bulk_rows_total = 0u64;
    for i in 0..heavy + 3 {
        let rows = batch_rows(scratch_id + 1, 1000, "bulk");
        scratch_id += 1000;
        let started = Instant::now();
        session
            .execute_many(&insert_scratch, &rows)
            .await
            .map_err(|e| anyhow::anyhow!(e.error.to_string()))?;
        session.commit().await?;
        if i >= 3 {
            stats.record(started);
            bulk_rows_total += 1000;
        }
    }
    let bulk_total_us: u64 = stats.samples_us.iter().sum();
    let bulk_rows_per_sec = if bulk_total_us == 0 {
        0.0
    } else {
        bulk_rows_total as f64 * 1_000_000.0 / bulk_total_us as f64
    };
    results.push(format!(
        "    \"bulk_insert\": {{\"iterations\": {}, \"batch_rows\": 1000, \"rows_per_sec\": {bulk_rows_per_sec:.1}, \"mean_us\": {}}}",
        stats.samples_us.len(),
        bulk_total_us / stats.samples_us.len().max(1) as u64
    ));

    // ---- throughput: full scan count over the big table ----
    let mut stats = Stats::new();
    for i in 0..heavy + 3 {
        let started = Instant::now();
        let outcome = session
            .execute("SELECT COUNT(*) FROM bench_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!("count returned no rows")
        };
        let rows = rows.into_rows().unwrap();
        assert_eq!(
            rows[0].values[0],
            Value::Int64(rows_total),
            "row count drifted"
        );
        if i >= 3 {
            stats.record(started);
        }
    }
    results.push(stats.json("full_scan_count"));

    // ---- throughput: sum aggregate ----
    let mut stats = Stats::new();
    for i in 0..heavy + 3 {
        let started = Instant::now();
        let outcome = session
            .execute("SELECT SUM(amount) FROM bench_big", &[])
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!("sum returned no rows")
        };
        assert_eq!(rows.into_rows().unwrap().len(), 1);
        if i >= 3 {
            stats.record(started);
        }
    }
    results.push(stats.json("sum_aggregate"));

    // ---- throughput: ordered scan, first page ----
    let mut stats = Stats::new();
    for i in 0..heavy + 3 {
        let started = Instant::now();
        let outcome = session
            .execute(
                "SELECT id, amount FROM bench_big ORDER BY id DESC FETCH FIRST 10 ROWS ONLY",
                &[],
            )
            .await?;
        let Outcome::Rows(rows) = outcome.outcome else {
            panic!("ordered scan returned no rows")
        };
        assert_eq!(rows.into_rows().unwrap().len(), 10);
        if i >= 3 {
            stats.record(started);
        }
    }
    results.push(stats.json("ordered_first_page"));

    let document = format!(
        "{{\n  \"side\": \"trixdb-in-process-file\",\n  \"big_rows\": {rows_total},\n  \"small_rows\": {SMALL_ROWS},\n  \"ops\": {{\n{}\n  }}\n}}",
        results.join(",\n")
    );
    match std::env::var("ENDGAME_OUT") {
        Ok(path) => std::fs::write(&path, &document)?,
        Err(_) => println!("{document}"),
    }
    println!("endgame trixdb side complete");
    Ok(())
}
