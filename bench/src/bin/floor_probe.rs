//! Measure fixed execution pipeline overhead with trivial queries.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
                &[],
            )
            .unwrap();
        let insert = session
            .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=100i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i), Value::Int64(i)])
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();
        let queries = [
            ("select 1 dual", "SELECT 1 FROM DUAL"),
            (
                "point pk count",
                "SELECT COUNT(*) FROM bench_accounts WHERE id = 7",
            ),
            ("point pk row", "SELECT id FROM bench_accounts WHERE id = 7"),
        ];
        for (name, sql) in queries {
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
    });
}
