//! G07 diagnosis: why does loading rows into an interval-partitioned table cost ~160 ms per row?
//! Loads N rows through `execute_many` into plain and partitioned tables and prints wall time with the
//! process-wide commit counters (`trixdb_storage::commit_metrics`: one `enqueued` per physical commit).
//!
//!     python -B review/roadmap/check.py bench 900 run --release --bin partition_load_probe -- [rows]

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, EngineOptions, SessionConfig};
use trixdb_storage::{RedbDurability, commit_metrics, reset_commit_metrics};

const DAY: i64 = 86_400_000_000;
const BASE: i64 = 1_700_000_000_000_000 - (1_700_000_000_000_000 % DAY);

fn run(label: &str, file: bool, partitioned: bool, days: i64, rows: i64, per_row_commit: bool) {
    let dir = tempfile::tempdir().unwrap();
    let opts = EngineOptions {
        retention_janitor_interval: None,
        redb_durability: RedbDurability::Immediate,
        ..EngineOptions::default()
    };
    let engine = if file {
        Engine::open_with_options(dir.path().join("e.redb"), opts).unwrap()
    } else {
        Engine::in_memory_with_options(opts).unwrap()
    };
    let mut s = engine.session(SessionConfig {
        autocommit: false,
        ..SessionConfig::oracle()
    });
    let part = if partitioned {
        " PARTITION BY RANGE (ts) INTERVAL (NUMTODSINTERVAL(1, 'DAY'))"
    } else {
        ""
    };
    s.execute(
        &format!("CREATE TABLE t (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, v INTEGER){part}"),
        &[],
    )
    .unwrap();
    s.commit().unwrap();
    let ins = s.prepare("INSERT INTO t VALUES (:1, :2, :3)").unwrap();
    let data: Vec<Vec<Value>> = (1..=rows)
        .map(|i| {
            vec![
                Value::Int64(i),
                Value::Timestamp(BASE + (i % days) * DAY),
                Value::Int64(i),
            ]
        })
        .collect();
    reset_commit_metrics();
    let t = Instant::now();
    if per_row_commit {
        for r in &data {
            let ins = s.prepare("INSERT INTO t VALUES (:1, :2, :3)").unwrap();
            s.execute_many(&ins, std::slice::from_ref(r)).unwrap();
            s.commit().unwrap();
        }
    } else {
        s.execute_many(&ins, &data).unwrap();
        s.commit().unwrap();
    }
    let el = t.elapsed();
    let m = commit_metrics();
    println!(
        "{label:<46} rows={rows:<4} total={:>8.1} ms  per_row={:>8.2} ms  commits(enqueued)={:<5} applies={:<5} publications={}",
        el.as_secs_f64() * 1e3,
        el.as_secs_f64() * 1e3 / rows as f64,
        m.enqueued,
        m.applies,
        m.publications
    );
}

fn main() {
    let rows: i64 = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    for file in [true, false] {
        let b = if file { "file" } else { "memory" };
        run(
            &format!("{b}: plain table, one batch"),
            file,
            false,
            1,
            rows,
            false,
        );
        run(
            &format!("{b}: partitioned, 1 day, one batch"),
            file,
            true,
            1,
            rows,
            false,
        );
        run(
            &format!("{b}: partitioned, 10 days, one batch"),
            file,
            true,
            10,
            rows,
            false,
        );
        run(
            &format!("{b}: partitioned, 1 day, commit per row"),
            file,
            true,
            1,
            rows,
            true,
        );
        run(
            &format!("{b}: plain, commit per row"),
            file,
            false,
            1,
            rows,
            true,
        );
    }
}
