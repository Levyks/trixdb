//! Bounded partition-directory probe. Compare the same release build and host.
//! Run with `python -B review/roadmap/check.py root 1800 run --locked --release -p trixdb-sql --example partition_directory_probe`.
//! Static RANGE COLUMNS uses UTC DATETIME values, one hour per partition.

use std::time::Instant;

use chrono::{DateTime, Utc};
use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt as _, Session, SessionConfig};

const BASE: i64 = 1_704_067_200_000_000;
const HOUR: i64 = 3_600_000_000;

fn count(session: &mut Session, statement: &trixdb_engine::Prepared, lo: i64, hi: i64) -> i64 {
    let result = session
        .execute_prepared(statement, &[Value::Timestamp(lo), Value::Timestamp(hi)])
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    match rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(n) => n,

        ref other => panic!("unexpected count {other:?}"),
    }
}

fn run(file: bool, partitions: i64, automatic: bool) {
    let dir = tempfile::tempdir().unwrap();
    let engine = if file {
        Engine::open(dir.path().join("probe.redb")).unwrap()
    } else {
        Engine::in_memory().unwrap()
    };
    let mut session = engine.session(SessionConfig::mysql());
    if automatic {
        session.execute(
            "CREATE TABLE t (id BIGINT NOT NULL, ts DATETIME(6) NOT NULL, PRIMARY KEY(id, ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 HOUR",
            &[],
        ).unwrap();
    } else {
        let definitions = (0..partitions)
            .map(|i| {
                let upper = DateTime::<Utc>::from_timestamp_micros(BASE + (i + 1) * HOUR)
                    .unwrap()
                    .format("%Y-%m-%d %H:%M:%S");
                format!("PARTITION p{i} VALUES LESS THAN ('{upper}')")
            })
            .collect::<Vec<_>>()
            .join(",");
        session.execute(
            &format!("CREATE TABLE t (id BIGINT NOT NULL, ts DATETIME(6) NOT NULL, PRIMARY KEY(id, ts)) PARTITION BY RANGE COLUMNS(ts) ({definitions})"),
            &[],
        ).unwrap();
    }
    let insert = session.prepare("INSERT INTO t VALUES (?, ?)").unwrap();
    let query = session
        .prepare("SELECT COUNT(*) FROM t WHERE ts >= ? AND ts < ?")
        .unwrap();
    let seed: Vec<i64> = (0..64)
        .map(|i| BASE + (i * (partitions - 1) / 63) * HOUR)
        .collect();
    for (i, ts) in seed.iter().enumerate() {
        session
            .execute_prepared(
                &insert,
                &[Value::Int64(i as i64 + 1), Value::Timestamp(*ts)],
            )
            .unwrap();
    }
    let middle = BASE + (partitions / 2) * HOUR;
    let expected = seed
        .iter()
        .filter(|&&ts| ts >= middle && ts < middle + HOUR)
        .count() as i64;
    for round in 0..5 {
        for (kind, lo, hi, want, n) in [
            ("narrow", middle, middle + HOUR, expected, 50),
            (
                "empty",
                BASE + partitions * HOUR,
                BASE + (partitions + 1) * HOUR,
                0,
                50,
            ),
            (
                "broad",
                BASE,
                BASE + partitions * HOUR,
                seed.len() as i64,
                3,
            ),
        ] {
            let start = Instant::now();
            for _ in 0..n {
                assert_eq!(count(&mut session, &query, lo, hi), want);
            }
            println!(
                "{},{partitions},{round},{kind},{n},{}",
                if file { "file" } else { "memory" },
                start.elapsed().as_nanos() / n as u128
            );
        }
        let start = Instant::now();
        for j in 0..10 {
            let id = 100_000 + round * 10 + j;
            session
                .execute_prepared(&insert, &[Value::Int64(id), Value::Timestamp(middle)])
                .unwrap();
        }
        println!(
            "{},{partitions},{round},insert,10,{}",
            if file { "file" } else { "memory" },
            start.elapsed().as_nanos() / 10
        );
        // The next round's reads use the original seed only.
        for j in 0..10 {
            let id = 100_000 + round * 10 + j;
            session
                .execute(
                    "DELETE FROM t WHERE id = ? AND ts = ?",
                    &[Value::Int64(id), Value::Timestamp(middle)],
                )
                .unwrap();
        }
    }
}

fn main() {
    println!("backend,partitions,round,workload,operations,ns_per_op");
    let automatic = std::env::args().any(|arg| arg == "--automatic");
    for file in [false, true] {
        for partitions in [12, 365, 1024] {
            run(file, partitions, automatic);
        }
    }
}
