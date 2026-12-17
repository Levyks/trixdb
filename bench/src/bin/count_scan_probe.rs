//! Isolate the covering count scan cost with stats.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE INDEX idx_accounts_branch ON bench_accounts(branch)",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=5000i64)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Int64((i - 1) % 100 + 1),
                Value::Int64(i * 3),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.execute("COMMIT", &[]).unwrap();
    let sql = "SELECT COUNT(*) FROM bench_accounts WHERE branch = 7";
    let _ = session.execute(sql, &[]).unwrap();
    let stats = session.plan_stats();
    eprintln!(
        "stats: index={} covering={} full={} proj_dec={} full_dec={} visits={}",
        stats.index_scans,
        stats.covering_index_scans,
        stats.full_scans,
        stats.projected_row_decodes,
        stats.full_row_decodes,
        stats.scan_visit_calls
    );
    for (name, sql) in [
        (
            "idx count branch",
            "SELECT COUNT(*) FROM bench_accounts WHERE branch = 7",
        ),
        (
            "pk range count",
            "SELECT COUNT(*) FROM bench_accounts WHERE id >= 1 AND id < 51",
        ),
        ("idx full count", "SELECT COUNT(*) FROM bench_accounts"),
    ] {
        for _ in 0..5 {
            let _ = session.execute(sql, &[]).unwrap();
        }
        let mut times = Vec::new();
        for _ in 0..50 {
            let start = Instant::now();
            let _ = session.execute(sql, &[]).unwrap();
            times.push(start.elapsed().as_nanos());
        }
        times.sort();
        println!(
            "{name}: min {:.2}us median {:.2}us",
            times[0] as f64 / 1000.0,
            times[times.len() / 2] as f64 / 1000.0
        );
    }
}
