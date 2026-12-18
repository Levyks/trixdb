//! File-backend scan/probe cost decomposition: where does the join penalty come from?
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

async fn seed(engine: &trixdb_engine::Engine, rows: i64) -> trixdb_engine::Session {
    let mut s = engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE acct (id NUMBER PRIMARY KEY, branch NUMBER)",
        &[],
    )
    .unwrap();
    s.execute(
        "CREATE TABLE audit (id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX idx_audit_acct ON audit (account_id)", &[])
        .unwrap();
    let stmt = s
        .prepare("INSERT INTO acct (id, branch) VALUES (?, ?)")
        .unwrap();
    let batch: Vec<_> = (1..=rows)
        .map(|i| vec![Value::Int64(i), Value::Int64(i % 10)])
        .collect();
    s.execute_many(&stmt, &batch).unwrap();
    let stmt = s
        .prepare("INSERT INTO audit (id, account_id, amount) VALUES (?, ?, ?)")
        .unwrap();
    let batch: Vec<_> = (1..=rows)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64((i % 5000) + 1),
                Value::Int64(i),
            ]
        })
        .collect();
    s.execute_many(&stmt, &batch).unwrap();
    s.commit().unwrap();
    s
}

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join(format!("redbprobe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // File backend.
    let file_engine = trixdb_engine::Engine::open(dir.join("probe.redb")).unwrap();
    let mut fs = seed(&file_engine, 5000).await;
    // Memory backend control.
    let mem_engine = Engine::in_memory().unwrap();
    let mut ms = seed(&mem_engine, 5000).await;

    let join_sql =
        "SELECT COUNT(*) FROM acct a JOIN audit u ON u.account_id = a.id WHERE a.branch = 3";
    for (label, s) in [("file", &mut fs), ("memory", &mut ms)] {
        // warmup
        for _ in 0..3 {
            let r = s.execute(join_sql, &[]).unwrap();
            if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
                std::hint::black_box(rows.into_rows().unwrap());
            }
        }
        let start = Instant::now();
        let n = 200;
        for _ in 0..n {
            let r = s.execute(join_sql, &[]).unwrap();
            if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
                std::hint::black_box(rows.into_rows().unwrap());
            }
        }
        println!(
            "{label} join: {:.1}us/op",
            start.elapsed().as_micros() as f64 / n as f64
        );
    }
    // Decompose: point select on file vs memory — isolates probe-vs-scan.
    let point_sql = "SELECT id, branch FROM acct WHERE id = 100";
    for (label, s) in [("file", &mut fs), ("memory", &mut ms)] {
        for _ in 0..3 {
            let r = s.execute(point_sql, &[]).unwrap();
            drop(r);
        }
        let start = Instant::now();
        let n = 1000;
        for _ in 0..n {
            let r = s.execute(point_sql, &[]).unwrap();
            drop(r);
        }
        println!(
            "{label} point: {:.2}us/op",
            start.elapsed().as_micros() as f64 / n as f64
        );
    }
    // Decompose: pure index scan on file vs memory.
    let scan_sql = "SELECT COUNT(*) FROM audit WHERE account_id = 100";
    for (label, s) in [("file", &mut fs), ("memory", &mut ms)] {
        for _ in 0..3 {
            let r = s.execute(scan_sql, &[]).unwrap();
            if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
                std::hint::black_box(rows.into_rows().unwrap());
            }
        }
        let start = Instant::now();
        let n = 500;
        for _ in 0..n {
            let r = s.execute(scan_sql, &[]).unwrap();
            if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
                std::hint::black_box(rows.into_rows().unwrap());
            }
        }
        println!(
            "{label} 1-key index count: {:.2}us/op",
            start.elapsed().as_micros() as f64 / n as f64
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
