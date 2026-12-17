//! Isolate per-probe cost components: LazyScan construction vs first pull.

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
                "CREATE TABLE t(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
                &[],
            )
            .unwrap();
        session
            .execute("CREATE INDEX idx_account ON t(account_id)", &[])
            .unwrap();
        let insert = session.prepare("INSERT INTO t VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i), Value::Int64(i)])
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();

        // Point-select cost as a reference for one full scan+decode cycle.
        let sql = "SELECT * FROM t WHERE account_id = 7";
        let mut times = Vec::new();
        for round in 0..10 {
            let start = Instant::now();
            for _ in 0..50 {
                let _ = session.execute(sql, &[]).unwrap();
            }
            if round >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e6 / 50.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "full SQL point select: {:.2}us per query",
            times[times.len() / 2]
        );

        // COUNT(*) variant — isolates row construction.
        let sql = "SELECT COUNT(*) FROM t WHERE account_id = 7";
        let mut times = Vec::new();
        for round in 0..10 {
            let start = Instant::now();
            for _ in 0..50 {
                let _ = session.execute(sql, &[]).unwrap();
            }
            if round >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e6 / 50.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "full SQL count point: {:.2}us per query",
            times[times.len() / 2]
        );
    });
}
