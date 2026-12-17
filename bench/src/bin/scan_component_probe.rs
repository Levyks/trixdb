//! Component-level decomposition of per-probe scan cost.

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

        // Reference: primary-key point select (fast path) — measures the
        // SQL+parse+plan floor shared by every statement.
        for (label, sql) in [
            ("pk point", "SELECT * FROM t WHERE id = 7"),
            ("idx point", "SELECT * FROM t WHERE account_id = 7"),
            (
                "idx point empty",
                "SELECT * FROM t WHERE account_id = 999999",
            ),
            (
                "idx count empty",
                "SELECT COUNT(*) FROM t WHERE account_id = 999999",
            ),
            ("pk count empty", "SELECT COUNT(*) FROM t WHERE id = 999999"),
        ] {
            let mut times = Vec::new();
            for round in 0..12 {
                let start = Instant::now();
                for _ in 0..100 {
                    let _ = session.execute(sql, &[]).unwrap();
                }
                if round >= 2 {
                    times.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
                }
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{label}: {:.2}us", times[times.len() / 2]);
        }
    });
}
