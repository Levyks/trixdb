//! Decompose the join floor: outer-only cost vs per-probe marginal cost.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)", &[])
            .await.unwrap();
        session
            .execute("CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)", &[])
            .await.unwrap();
        session.execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[]).await.unwrap();
        session.execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[]).await.unwrap();
        let ins_a = session.prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)").await.unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i % 10), Value::Int64(i * 3)])
            .collect();
        session.execute_many(&ins_a, &batch).await.unwrap();
        let ins_t = session.prepare("INSERT INTO bench_audit VALUES(?, ?, ?)").await.unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| vec![Value::Int64(i), Value::Int64((i * 37 % 500) + 1), Value::Int64(i)])
            .collect();
        session.execute_many(&ins_t, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();

        let cases: Vec<(&str, String)> = vec![
            ("join, no outer rows", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 999".into()),
            ("join, 50 outer rows", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7".into()),
            ("outer scan only, 50 rows", "SELECT COUNT(*) FROM bench_accounts a WHERE a.branch = 7".into()),
            ("outer scan only, 0 rows", "SELECT COUNT(*) FROM bench_accounts a WHERE a.branch = 999".into()),
            ("join, all 500 outer", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch >= 0".into()),
        ];
        for (label, sql) in &cases {
            let mut times = Vec::new();
            for round in 0..10 {
                let start = Instant::now();
                for _ in 0..30 {
                    let _ = session.execute(sql, &[]).await.unwrap();
                }
                if round >= 2 {
                    times.push(start.elapsed().as_secs_f64() * 1e6 / 30.0);
                }
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{label}: {:.2}us", times[times.len() / 2]);
        }
    });
}
