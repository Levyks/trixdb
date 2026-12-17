//! E9d evidence: execute_many batch insert throughput, rows/sec.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for batch_size in [10usize, 100, 1000] {
            let engine = Engine::in_memory().unwrap();
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    "CREATE TABLE blk (id NUMBER PRIMARY KEY, v NUMBER, w NUMBER)",
                    &[],
                )
                .unwrap();
            let insert = session.prepare("INSERT INTO blk VALUES(?, ?, ?)").unwrap();
            let total = 10_000usize;
            let mut inserted = 0usize;
            let mut id = 1i64;
            // warmup
            for _ in 0..2 {
                let batch: Vec<Vec<Value>> = (0..batch_size)
                    .map(|_| {
                        let row =
                            vec![Value::Int64(id), Value::Int64(id * 2), Value::Int64(id * 3)];
                        id += 1;
                        row
                    })
                    .collect();
                session.execute_many(&insert, &batch).unwrap();
                inserted += batch_size;
            }
            let start = Instant::now();
            while inserted < total + batch_size * 2 {
                let batch: Vec<Vec<Value>> = (0..batch_size)
                    .map(|_| {
                        let row =
                            vec![Value::Int64(id), Value::Int64(id * 2), Value::Int64(id * 3)];
                        id += 1;
                        row
                    })
                    .collect();
                session.execute_many(&insert, &batch).unwrap();
                inserted += batch_size;
            }
            let elapsed = start.elapsed().as_secs_f64();
            let rows_per_sec = (inserted - batch_size * 2) as f64 / elapsed;
            println!(
                "execute_many batch={}: {:.0} rows/s ({:.2}us/row)",
                batch_size,
                rows_per_sec,
                elapsed * 1e6 / (inserted - batch_size * 2) as f64
            );
        }
    });
}
