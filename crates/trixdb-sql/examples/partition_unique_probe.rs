//! Bounded unique-secondary insert probe over 12, 365 and 1024 partitions.
//! Run with the release profile on a quiet host. Setup is outside timing.

use std::time::Instant;

use chrono::{DateTime, Utc};
use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, SessionConfig};

const BASE: i64 = 1_704_067_200_000_000;
const HOUR: i64 = 3_600_000_000;

fn run(file: bool, partitions: i64) {
    let dir = tempfile::tempdir().unwrap();
    let engine = if file {
        Engine::open(dir.path().join("probe.redb")).unwrap()
    } else {
        Engine::in_memory().unwrap()
    };
    let mut session = engine.session(SessionConfig::mysql());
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
        &format!("CREATE TABLE t (id BIGINT NOT NULL, ts DATETIME(6) NOT NULL, tag BIGINT NOT NULL, PRIMARY KEY(id, ts), UNIQUE KEY uq(tag, ts)) PARTITION BY RANGE COLUMNS(ts) ({definitions})"),
        &[],
    ).unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    for i in 0..64 {
        let ts = BASE + (i * (partitions - 1) / 63) * HOUR;
        session
            .execute_prepared(
                &insert,
                &[Value::Int64(i), Value::Timestamp(ts), Value::Int64(i)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    let middle = BASE + (partitions / 2) * HOUR;
    for round in 0..5 {
        let start = Instant::now();
        for j in 0..10 {
            let id = 100_000 + round * 10 + j;
            session
                .execute_prepared(
                    &insert,
                    &[Value::Int64(id), Value::Timestamp(middle), Value::Int64(id)],
                )
                .unwrap();
        }
        session.commit().unwrap();
        println!(
            "{},{partitions},{round},10,{}",
            if file { "file" } else { "memory" },
            start.elapsed().as_nanos() / 10
        );
    }
}

fn main() {
    println!("backend,partitions,round,operations,ns_per_op");
    for file in [false, true] {
        for partitions in [12, 365, 1024] {
            run(file, partitions);
        }
    }
}
