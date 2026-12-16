//! P8.7–P8.10 write probe.
//!
//! Every run checks its final state.
//!
//! usage: write_lab insert memory|file [ROWS]
//!        write_lab writers memory|file [TXNS_PER_WRITER]
//!        write_lab retention memory|file [TXNS]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::{Duration, Instant};

use trixdb_core::{DbError, Value};
use trixdb_engine::result::{Outcome};
use trixdb_sql::{Engine, Session, SessionConfig};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().expect("mode").as_str();
    let backend = args.get(1).map_or("memory", String::as_str);
    let count: Option<i64> = args.get(2).map(|v| v.parse().unwrap());
    match mode {
        "insert" => insert(backend, count.unwrap_or(2000)),
        "writers" => writers(backend, count.unwrap_or(300)),
        "retention" => retention(backend, count.unwrap_or(2000)),
        other => panic!("unknown mode {other}"),
    }
}

fn open(backend: &str) -> (Engine, Option<tempfile::TempDir>) {
    match backend {
        "memory" => (Engine::in_memory().unwrap(), None),
        "file" => {
            let dir = tempfile::tempdir().unwrap();
            (Engine::open(dir.path().join("db")).unwrap(), Some(dir))
        }
        other => panic!("unknown backend {other}"),
    }
}

fn schema(session: &mut Session) {
    for ddl in [
        "CREATE TABLE acct(id INTEGER PRIMARY KEY, branch INTEGER NOT NULL, balance INTEGER NOT NULL)",
        "CREATE INDEX acct_branch ON acct(branch)",
        "CREATE INDEX acct_balance ON acct(balance)",
    ] {
        session.execute(ddl, &[]).unwrap();
    }
}

fn row(id: i64) -> Vec<Value> {
    // The multiplier scatters the second index's insertion order.
    vec![
        Value::Int64(id),
        Value::Int64(id % 100),
        Value::Int64((id * 7919) % 100_003),
    ]
}

fn scalar(session: &mut Session, sql: &str) -> Value {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    rows.into_rows().unwrap()[0].values[0].clone()
}

/// Rows per second for each insert method at each rows-per-commit size.
fn insert(backend: &str, rows: i64) {
    const INSERT: &str = "INSERT INTO acct VALUES(?, ?, ?)";
    for batch in [1usize, 10, 100, 1000] {
        for method in ["text", "prepared", "batch", "multi"] {
            let (engine, _dir) = open(backend);
            let mut session = engine.session(SessionConfig::oracle());
            schema(&mut session);
            let prepared = session.prepare(INSERT).unwrap();
            let ids: Vec<i64> = (1..=rows).collect();
            trixdb_storage::reset_commit_metrics();
            let start = Instant::now();
            for chunk in ids.chunks(batch) {
                match method {
                    "text" => {
                        for id in chunk {
                            session.execute(INSERT, &row(*id)).unwrap();
                        }
                    }
                    "prepared" => {
                        for id in chunk {
                            session.execute_prepared(&prepared, &row(*id)).unwrap();
                        }
                    }
                    "batch" => {
                        let batch: Vec<Vec<Value>> = chunk.iter().map(|id| row(*id)).collect();
                        session.execute_many(&prepared, &batch).unwrap();
                    }
                    _ => {
                        let values = vec!["(?, ?, ?)"; chunk.len()].join(", ");
                        let sql = format!("INSERT INTO acct VALUES {values}");
                        let binds: Vec<Value> = chunk.iter().flat_map(|id| row(*id)).collect();
                        match session.execute(&sql, &binds) {
                            Ok(_) => {}
                            Err(error) => {
                                println!("multi: unsupported: {error}");
                                return;
                            }
                        }
                    }
                }
                session.execute("COMMIT", &[]).unwrap();
            }
            let elapsed = start.elapsed();
            let metrics = trixdb_storage::commit_metrics();
            assert_eq!(
                scalar(&mut session, "SELECT COUNT(*) FROM acct"),
                Value::Int64(rows)
            );
            let commits = metrics.applies.max(1);
            println!(
                "{backend} batch={batch} {method}: {:.0} rows/s, {:.0} us/commit, apply {:.0} us/commit",
                rows as f64 / elapsed.as_secs_f64(),
                elapsed.as_secs_f64() * 1e6 / commits as f64,
                metrics.apply_nanos as f64 / 1000.0 / commits as f64
            );
        }
    }
}

fn percentile(sorted: &[Duration], p: usize) -> f64 {
    sorted[(sorted.len() - 1) * p / 100].as_secs_f64() * 1e6
}

/// Concurrent update transactions on disjoint rows or on ten hot rows, with
/// every fourth transaction ten times larger.
fn writers(backend: &str, txns: i64) {
    for hot in [false, true] {
        for writers in [1i64, 4, 16] {
            let (engine, _dir) = open(backend);
            let mut session = engine.session(SessionConfig::oracle());
            schema(&mut session);
            let prepared = session.prepare("INSERT INTO acct VALUES(?, ?, ?)").unwrap();
            let seed: Vec<Vec<Value>> = (0..1600).map(row).collect();
            session.execute_many(&prepared, &seed).unwrap();
            session.execute("COMMIT", &[]).unwrap();
            trixdb_storage::reset_commit_metrics();
            let start = Instant::now();
            let handles: Vec<_> = (0..writers)
                .map(|writer| {
                    let engine = engine.clone();
                    std::thread::spawn(move || {
                        let mut session = engine.session(SessionConfig::oracle());
                        let mut latencies = Vec::new();
                        let mut retries = 0u64;
                        let mut updates = 0i64;
                        for txn in 0..txns {
                            let size = if txn % 4 == 0 { 10 } else { 1 };
                            let started = Instant::now();
                            loop {
                                let attempt = (|| -> Result<(), DbError> {
                                    for i in 0..size {
                                        let id = if hot {
                                            (writer + txn + i) % 10
                                        } else {
                                            writer * 100 + (txn * 10 + i) % 100
                                        };
                                        session.execute(
                                            "UPDATE acct SET balance = balance + 1 WHERE id = ?",
                                            &[Value::Int64(id)],
                                        )?;
                                    }
                                    session.execute("COMMIT", &[])?;
                                    Ok(())
                                })();
                                match attempt {
                                    Ok(()) => break,
                                    Err(DbError::SerializationConflict) => {
                                        retries += 1;
                                        session.execute("ROLLBACK", &[]).unwrap();
                                    }
                                    Err(error) => panic!("{error}"),
                                }
                            }
                            updates += size;
                            latencies.push(started.elapsed());
                        }
                        (latencies, retries, updates)
                    })
                })
                .collect();
            let mut latencies = Vec::new();
            let (mut retries, mut updates) = (0u64, 0i64);
            let mut slowest_writer = Duration::ZERO;
            let mut fastest_writer = Duration::MAX;
            for handle in handles {
                let (own, own_retries, own_updates) = handle.join().unwrap();
                let total: Duration = own.iter().sum();
                slowest_writer = slowest_writer.max(total);
                fastest_writer = fastest_writer.min(total);
                latencies.extend(own);
                retries += own_retries;
                updates += own_updates;
            }
            let elapsed = start.elapsed();
            let metrics = trixdb_storage::commit_metrics();
            latencies.sort();
            // Every committed increment must be present exactly once.
            let before: i64 = (0..1600).map(|id| (id * 7919) % 100_003).sum();
            println!(
                "{backend} {} writers={writers}: {:.0} txn/s, p50 {:.0} p95 {:.0} p99 {:.0} max {:.0} us, writer time {:.2}-{:.2}s, retries {retries}, updates {updates}, batch {:.2}, validate {:.1} apply {:.1} publish {:.1} us/batch",
                if hot { "hot" } else { "disjoint" },
                latencies.len() as f64 / elapsed.as_secs_f64(),
                percentile(&latencies, 50),
                percentile(&latencies, 95),
                percentile(&latencies, 99),
                percentile(&latencies, 100),
                fastest_writer.as_secs_f64(),
                slowest_writer.as_secs_f64(),
                metrics.batch_transactions as f64 / metrics.batches.max(1) as f64,
                metrics.validation_nanos as f64 / 1000.0 / metrics.batches.max(1) as f64,
                metrics.apply_nanos as f64 / 1000.0 / metrics.applies.max(1) as f64,
                metrics.publication_nanos as f64 / 1000.0 / metrics.publications.max(1) as f64,
            );
            let actual = scalar(&mut session, "SELECT SUM(balance) FROM acct");
            let expected = before + updates;
            assert!(
                actual == Value::Int64(expected) || actual == Value::Decimal(expected.into()),
                "lost update: {actual:?} vs {expected}"
            );
        }
    }
}

fn directory_bytes(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return std::fs::metadata(path).map_or(0, |m| m.len());
    };
    entries
        .flatten()
        .map(|entry| directory_bytes(&entry.path()))
        .sum()
}

/// Working set of this process in MiB, read from the OS; zero if unavailable.
fn resident_mib() -> u64 {
    let pid = std::process::id();
    std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("(Get-Process -Id {pid}).WorkingSet64"),
        ])
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        .map_or(0, |bytes| bytes >> 20)
}

/// History keys, memory and file size while a reader pins an old snapshot, and after
/// it lets go.
fn retention(backend: &str, txns: i64) {
    let (engine, dir) = open(backend);
    let mut writer = engine.session(SessionConfig::oracle());
    schema(&mut writer);
    let prepared = writer.prepare("INSERT INTO acct VALUES(?, ?, ?)").unwrap();
    let seed: Vec<Vec<Value>> = (0..1000).map(row).collect();
    writer.execute_many(&prepared, &seed).unwrap();
    writer.execute("COMMIT", &[]).unwrap();
    let report = |label: &str, started: Instant| {
        let metrics = trixdb_storage::commit_metrics();
        let size = dir.as_ref().map_or(0, |dir| directory_bytes(dir.path()));
        println!(
            "{backend} {label}: {:.0} us/txn, history keys/commit {:.0}, file {} KiB, resident {} MiB",
            started.elapsed().as_secs_f64() * 1e6 / txns as f64,
            metrics.history_keys_retained as f64 / metrics.batches.max(1) as f64,
            size / 1024,
            resident_mib()
        );
        trixdb_storage::reset_commit_metrics();
    };
    let churn = |writer: &mut Session| {
        for txn in 0..txns {
            writer
                .execute(
                    "UPDATE acct SET balance = balance + 1 WHERE id = ?",
                    &[Value::Int64(txn % 1000)],
                )
                .unwrap();
            writer.execute("COMMIT", &[]).unwrap();
        }
    };
    trixdb_storage::reset_commit_metrics();
    let started = Instant::now();
    churn(&mut writer);
    report("no reader", started);

    let mut reader = engine.session(SessionConfig::oracle());
    let pinned = scalar(&mut reader, "SELECT SUM(balance) FROM acct");
    let started = Instant::now();
    churn(&mut writer);
    report("pinned reader", started);
    assert_eq!(pinned, scalar(&mut reader, "SELECT SUM(balance) FROM acct"));
    reader.execute("COMMIT", &[]).unwrap();

    let started = Instant::now();
    churn(&mut writer);
    report("released", started);
}


use trixdb_sql::EngineExt as _;
