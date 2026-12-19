//! Campaign 3: allocations and latency of statements sent over the wire.
//!
//! One process serves an in-memory database on loopback through the TNS and
//! MySQL listeners and drives each with its real client: `oracle-rs` for TNS,
//! `mysql_async` for MySQL. One pattern runs per invocation; measurement starts
//! after the dataset, the connection and a warmup.
//!
//! ```text
//! wire_patterns --protocol tns|mysql --pattern NAME [--iters N=2000] [--warmup N=200]
//! wire_patterns --list
//! ```
//!
//! With the default counting allocator it prints p50 latency and allocations
//! per request; those count the client as well as the server. Built with
//! `--features dhat-heap` it writes `dhat-heap.json` for the measured requests
//! only, whose stacks tell the server's allocations from the client's
//! (`bench/campaign3/wire_sites.py`).

use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use mysql_async::prelude::*;
use trixdb::Database;

#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOC: g07::alloc::CountingAlloc = g07::alloc::CountingAlloc;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const PASSWORD: &str = "wire-pw";
const ROWS: i64 = 10_000;

/// The statements of one request of each pattern, for both protocols.
const PATTERNS: &[(&str, &str)] = &[
    ("pk_point", "one row by primary key, prepared"),
    ("pk_point_text", "one row by primary key, literal text"),
    ("range_100", "100 rows by primary-key range, prepared"),
    (
        "range_1000",
        "1000 rows by primary-key range, prepared: against range_100, the per-row cost",
    ),
    ("insert_commit", "insert one row and commit"),
    ("update_commit", "update one row by key and commit"),
];

struct Args {
    protocol: String,
    pattern: String,
    iters: usize,
    warmup: usize,
}

fn args() -> Result<Option<Args>> {
    let mut protocol = None;
    let mut pattern = None;
    let (mut iters, mut warmup) = (2000, 200);
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| anyhow!("{flag} needs a value"));
        match flag.as_str() {
            "--protocol" => protocol = Some(value()?),
            "--pattern" => pattern = Some(value()?),
            "--iters" => iters = value()?.parse()?,
            "--warmup" => warmup = value()?.parse()?,
            "--list" => {
                for (name, about) in PATTERNS {
                    println!("{name}\t{about}");
                }
                return Ok(None);
            }
            other => bail!("unknown flag {other}"),
        }
    }
    Ok(Some(Args {
        protocol: protocol.context("--protocol tns|mysql")?,
        pattern: pattern.context("--pattern NAME")?,
        iters,
        warmup,
    }))
}

fn main() -> Result<()> {
    let Some(args) = args()? else {
        return Ok(());
    };
    if !PATTERNS.iter().any(|(name, _)| *name == args.pattern) {
        bail!("unknown pattern {}", args.pattern);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let db = Database::in_memory()?;
    {
        let mut owner = db.session()?;
        owner.execute(
            &format!("CREATE USER shop IDENTIFIED BY \"{PASSWORD}\""),
            &[],
        )?;
        owner.execute("GRANT DBA TO shop", &[])?;
    }
    let latencies = match args.protocol.as_str() {
        "tns" => runtime.block_on(tns(&db, &args))?,
        "mysql" => runtime.block_on(mysql(&db, &args))?,
        other => bail!("unknown protocol {other}"),
    };
    report(&args, latencies);
    Ok(())
}

/// Measured requests: the dhat profiler or the counting scope covers exactly
/// these.
struct Measure {
    #[cfg(feature = "dhat-heap")]
    profiler: Option<dhat::Profiler>,
    latencies: Vec<u64>,
}

impl Measure {
    fn start() -> Self {
        Self {
            #[cfg(feature = "dhat-heap")]
            profiler: Some(dhat::Profiler::new_heap()),
            latencies: {
                #[cfg(not(feature = "dhat-heap"))]
                g07::alloc::begin_scope();
                Vec::new()
            },
        }
    }

    #[cfg_attr(not(feature = "dhat-heap"), allow(unused_mut))]
    fn finish(mut self, iters: usize) -> Vec<u64> {
        #[cfg(feature = "dhat-heap")]
        drop(self.profiler.take());
        #[cfg(not(feature = "dhat-heap"))]
        if let Some(report) = g07::alloc::end_scope() {
            println!(
                "allocs/request {:.1}  bytes/request {:.0}",
                report.allocs as f64 / iters as f64,
                report.bytes as f64 / iters as f64
            );
        }
        self.latencies
    }
}

/// Optional correctness pass for the same wire workload. Keep validation out
/// of latency measurements and allocation profiles.
fn tns_integer(row: &oracle_rs::Row, index: usize) -> Option<i64> {
    row.get_i64(index)
        .or_else(|| row.get_string(index)?.parse().ok())
}

fn verify_tns_rows(rows: &[oracle_rs::Row], checksum: &mut u64) -> Result<()> {
    for row in rows {
        let id = tns_integer(row, 0).with_context(|| format!("missing integer id: {row:?}"))?;
        let name = row.get_string(1).context("missing name")?;
        let value = tns_integer(row, 2).context("missing value")?;
        if name != format!("item {id}") || value != id % 97 {
            bail!("unexpected row for id {id}");
        }
        *checksum = checksum.wrapping_add((id as u64).wrapping_mul(97) ^ value as u64);
    }
    Ok(())
}

async fn tns(db: &Database, args: &Args) -> Result<Vec<u64>> {
    let handle = db
        .serve_tns("127.0.0.1:0")
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let port = handle.local_addr().port();
    let config = oracle_rs::Config::new("127.0.0.1", port, "TRIXDB", "shop", PASSWORD);
    let conn = oracle_rs::Connection::connect_with_config(config)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let run = |sql: String| async {
        let sql = sql;
        conn.execute(&sql, &[])
            .await
            .map_err(|e| anyhow!("{sql}: {e}"))
    };
    run("CREATE TABLE items (id NUMBER PRIMARY KEY, name VARCHAR2(24), v NUMBER)".into()).await?;
    for start in (0..ROWS).step_by(500) {
        let values: Vec<String> = (start..start + 500)
            .map(|id| format!("SELECT {id}, 'item {id}', {} FROM DUAL", id % 97))
            .collect();
        run(format!(
            "INSERT INTO items (id, name, v) {}",
            values.join(" UNION ALL ")
        ))
        .await?;
    }
    conn.commit().await.map_err(|e| anyhow!("{e}"))?;
    use oracle_rs::Value as V;
    let mut next_id = ROWS;
    let verify = std::env::var_os("WIRE_PATTERNS_VERIFY").is_some();
    let mut checksum = 0u64;
    let mut updates = std::collections::HashMap::<i64, i64>::new();
    let mut step = |i: usize| -> (String, Vec<V>, bool) {
        let key = (i as i64 * 7919) % ROWS;
        match args.pattern.as_str() {
            "pk_point" => (
                "SELECT id, name, v FROM items WHERE id = :1".into(),
                vec![V::Integer(key)],
                false,
            ),
            "pk_point_text" => (
                format!("SELECT id, name, v FROM items WHERE id = {key}"),
                vec![],
                false,
            ),
            "range_100" => (
                "SELECT id, name, v FROM items WHERE id BETWEEN :1 AND :2".into(),
                vec![
                    V::Integer(key.min(ROWS - 100)),
                    V::Integer(key.min(ROWS - 100) + 99),
                ],
                false,
            ),
            "range_1000" => (
                "SELECT id, name, v FROM items WHERE id BETWEEN :1 AND :2".into(),
                vec![
                    V::Integer(key.min(ROWS - 1000)),
                    V::Integer(key.min(ROWS - 1000) + 999),
                ],
                false,
            ),
            "insert_commit" => {
                next_id += 1;
                (
                    "INSERT INTO items (id, name, v) VALUES (:1, :2, :3)".into(),
                    vec![
                        V::Integer(next_id),
                        V::String("new item".into()),
                        V::Integer(1),
                    ],
                    true,
                )
            }
            _ => (
                "UPDATE items SET v = v + 1 WHERE id = :1".into(),
                vec![V::Integer(key)],
                true,
            ),
        }
    };
    let mut once = async |i: usize| -> Result<()> {
        let (sql, binds, write) = step(i);
        if write {
            let affected = conn
                .execute(&sql, &binds)
                .await
                .map_err(|e| anyhow!("{sql}: {e}"))?;
            let affected = affected.rows_affected;
            if affected != 1 {
                bail!("expected one affected row, got {affected}");
            }
            conn.commit().await.map_err(|e| anyhow!("{e}"))?;
            if verify {
                let inserting = args.pattern == "insert_commit";
                let id = if inserting {
                    ROWS + 1 + i as i64
                } else {
                    (i as i64 * 7919) % ROWS
                };
                let expected = if inserting {
                    1
                } else {
                    let count = updates.entry(id).or_default();
                    *count += 1;
                    id % 97 + *count
                };
                let result = conn
                    .query(
                        "SELECT id, name, v FROM items WHERE id = :1",
                        &[V::Integer(id)],
                    )
                    .await
                    .map_err(|e| anyhow!("{e}"))?;
                let row = result.rows.first().context("missing written row")?;
                let actual = tns_integer(row, 2).context("missing written value")?;
                let name = if inserting {
                    "new item".to_string()
                } else {
                    format!("item {id}")
                };
                if result.rows.len() != 1
                    || tns_integer(row, 0) != Some(id)
                    || row.get_string(1) != Some(name.as_str())
                    || actual != expected
                {
                    bail!("unexpected written row {id}");
                }
                checksum = checksum.wrapping_add((id as u64).wrapping_mul(97) ^ actual as u64);
            }
        } else {
            let mut result = conn
                .query(&sql, &binds)
                .await
                .map_err(|e| anyhow!("{sql}: {e}"))?;
            // Every row is read, as an application reads a result. oracle-rs
            // does not surface the continuation flag of an execute, so a full
            // first batch is followed by fetches until an empty one.
            if verify {
                verify_tns_rows(&result.rows, &mut checksum)?;
            }
            let mut rows = result.rows.len();
            let (cursor_id, columns) = (result.cursor_id, std::mem::take(&mut result.columns));
            let mut last = rows;
            while last == 100 {
                result = conn
                    .fetch_more(cursor_id, &columns, 100)
                    .await
                    .map_err(|e| anyhow!("{sql}: {e}"))?;
                if verify {
                    verify_tns_rows(&result.rows, &mut checksum)?;
                }
                last = result.rows.len();
                rows += last;
            }
            if std::env::var_os("WIRE_PATTERNS_ROWS").is_some() {
                eprintln!("run {i}: rows {rows}");
            }
            std::hint::black_box(rows);
        }
        Ok(())
    };
    for i in 0..args.warmup {
        once(i).await?;
    }
    let mut measure = Measure::start();
    for i in 0..args.iters {
        let started = Instant::now();
        once(args.warmup + i).await?;
        measure.latencies.push(started.elapsed().as_nanos() as u64);
    }
    let latencies = measure.finish(args.iters);
    if verify {
        println!("verified checksum {checksum:016x}");
    }
    conn.close().await.ok();
    handle.stop().await;
    Ok(latencies)
}

async fn mysql(db: &Database, args: &Args) -> Result<Vec<u64>> {
    let handle = db.serve_mysql("127.0.0.1:0").await?;
    let port = handle.local_addr().port();
    let options = mysql_async::OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .user(Some("shop"))
        .pass(Some(PASSWORD))
        .db_name(Some("shop"));
    let mut conn = mysql_async::Conn::new(options).await?;
    conn.query_drop("CREATE TABLE items (id INT PRIMARY KEY, name VARCHAR(24), v INT)")
        .await?;
    for start in (0..ROWS).step_by(500) {
        let values: Vec<String> = (start..start + 500)
            .map(|id| format!("({id}, 'item {id}', {})", id % 97))
            .collect();
        conn.query_drop(format!(
            "INSERT INTO items (id, name, v) VALUES {}",
            values.join(", ")
        ))
        .await?;
    }
    let mut next_id = ROWS;
    let mut checksum = 0u64;
    let pattern = args.pattern.clone();
    let mut once = async |conn: &mut mysql_async::Conn, i: usize| -> Result<()> {
        let key = (i as i64 * 7919) % ROWS;
        match pattern.as_str() {
            "pk_point" => {
                let rows: Vec<(i64, String, i64)> = conn
                    .exec("SELECT id, name, v FROM items WHERE id = ?", (key,))
                    .await?;
                for (id, name, value) in rows {
                    if name != format!("item {id}") || value != id % 97 {
                        bail!("unexpected row {id}: {name}, {value}");
                    }
                    checksum = checksum.wrapping_add((id as u64).wrapping_mul(97) ^ value as u64);
                }
            }
            "pk_point_text" => {
                let rows: Vec<(i64, String, i64)> = conn
                    .query(format!("SELECT id, name, v FROM items WHERE id = {key}"))
                    .await?;
                for (id, name, value) in rows {
                    if name != format!("item {id}") || value != id % 97 {
                        bail!("unexpected row {id}: {name}, {value}");
                    }
                    checksum = checksum.wrapping_add((id as u64).wrapping_mul(97) ^ value as u64);
                }
            }
            "range_100" | "range_1000" => {
                let span = if pattern == "range_100" { 100 } else { 1000 };
                let low = key.min(ROWS - span);
                let rows: Vec<(i64, String, i64)> = conn
                    .exec(
                        "SELECT id, name, v FROM items WHERE id BETWEEN ? AND ?",
                        (low, low + span - 1),
                    )
                    .await?;
                for (id, name, value) in rows {
                    if name != format!("item {id}") || value != id % 97 {
                        bail!("unexpected row {id}: {name}, {value}");
                    }
                    checksum = checksum.wrapping_add((id as u64).wrapping_mul(97) ^ value as u64);
                }
            }
            "insert_commit" => {
                next_id += 1;
                conn.exec_drop(
                    "INSERT INTO items (id, name, v) VALUES (?, ?, ?)",
                    (next_id, "new item", 1),
                )
                .await?;
                checksum = checksum.wrapping_add(conn.affected_rows());
            }
            _ => {
                conn.exec_drop("UPDATE items SET v = v + 1 WHERE id = ?", (key,))
                    .await?;
                checksum = checksum.wrapping_add(conn.affected_rows());
            }
        }
        Ok(())
    };
    for i in 0..args.warmup {
        once(&mut conn, i).await?;
    }
    let mut measure = Measure::start();
    for i in 0..args.iters {
        let started = Instant::now();
        once(&mut conn, args.warmup + i).await?;
        measure.latencies.push(started.elapsed().as_nanos() as u64);
    }
    let latencies = measure.finish(args.iters);
    println!("verified checksum {checksum:016x}");
    conn.disconnect().await.ok();
    handle.stop().await;
    Ok(latencies)
}

fn report(args: &Args, mut latencies: Vec<u64>) {
    let total_ns: u128 = latencies.iter().map(|&ns| u128::from(ns)).sum();
    let rate = latencies.len() as f64 * 1e9 / total_ns as f64;
    latencies.sort_unstable();
    let at = |q: f64| latencies[((latencies.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
    println!(
        "[{} {}] p50 {:.1} us  p99 {:.1} us  {:.1} req/s  ({} requests)",
        args.protocol,
        args.pattern,
        at(0.5),
        at(0.99),
        rate,
        latencies.len()
    );
}
