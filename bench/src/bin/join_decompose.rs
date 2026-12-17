//! Decompose join cost: outer branch scan alone vs the full join.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session.execute("CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)", &[]).unwrap();
        session.execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[]).unwrap();
        session.execute("CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)", &[]).unwrap();
        session.execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[]).unwrap();
        let insert = session.prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=5000i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 100 + 1), Value::Int64(i * 3)]).collect();
        session.execute_many(&insert, &batch).unwrap();
        let insert = session.prepare("INSERT INTO bench_audit VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 5000 + 1), Value::Int64(i)]).collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();

        let cases = [
            ("outer scan only", "SELECT COUNT(*) FROM bench_accounts a WHERE a.branch = 7"),
            ("join", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7"),
            ("pure join count", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id"),
            ("audit full scan", "SELECT COUNT(*) FROM bench_audit"),
        ];
        for (name, sql) in cases {
            for _ in 0..5 { let _ = session.execute(sql, &[]).unwrap(); }
            let mut times = Vec::new();
            for _ in 0..30 {
                let start = Instant::now();
                let _ = session.execute(sql, &[]).unwrap();
                times.push(start.elapsed().as_secs_f64() * 1e6);
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{}: median {:.1}us min {:.1}us", name, times[times.len()/2], times[0]);
        }
    });
}
