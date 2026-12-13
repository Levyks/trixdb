//! Decompose outer-side join costs with query variants.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session.execute("CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)", &[]).await.unwrap();
        session.execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[]).await.unwrap();
        session.execute("CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)", &[]).await.unwrap();
        session.execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[]).await.unwrap();
        let insert = session.prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)").await.unwrap();
        let batch: Vec<Vec<Value>> = (1..=5000i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 100 + 1), Value::Int64(i * 3)]).collect();
        session.execute_many(&insert, &batch).await.unwrap();
        let insert = session.prepare("INSERT INTO bench_audit VALUES(?, ?, ?)").await.unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 5000 + 1), Value::Int64(i)]).collect();
        session.execute_many(&insert, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();

        let queries = [
            ("q1 scan count", "SELECT COUNT(*) FROM bench_accounts WHERE branch = 7"),
            ("q2 scan decode count", "SELECT COUNT(id) FROM bench_accounts WHERE branch = 7"),
            ("q3 scan materialize", "SELECT id, branch FROM bench_accounts WHERE branch = 7"),
            ("q4 join count", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7"),
        ];
        // prepared re-execution of q1/q4: isolates planning cost
        for (name, sql) in [("q1p", "SELECT COUNT(*) FROM bench_accounts WHERE branch = ?"), ("q4p", "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = ?")] {
            let prepared = session.prepare(sql).await.unwrap();
            async fn run_once(session: &mut trixdb_sql::Session, prepared: &trixdb_sql::prepared::Prepared) {
                let execution = session.execute_prepared(prepared, &[Value::Int64(7)]).await.unwrap();
                let trixdb_sql::prepared::Outcome::Rows(mut cursor) = execution.outcome else { panic!() };
                let _ = cursor.fetch(1000, 1 << 20).unwrap();
            }
            for _ in 0..5 { run_once(&mut session, &prepared).await; }
            let mut times = Vec::new();
            for _ in 0..40 {
                let start = Instant::now();
                run_once(&mut session, &prepared).await;
                times.push(start.elapsed().as_nanos());
            }
            times.sort();
            println!("{name} prepared: min {:.1}us median {:.1}us", times[0] as f64 / 1000.0, times[times.len()/2] as f64 / 1000.0);
        }
        for (name, sql) in queries {
            for _ in 0..5 { let _ = session.execute(sql, &[]).await.unwrap(); }
            let mut times = Vec::new();
            for _ in 0..40 {
                let start = Instant::now();
                let _ = session.execute(sql, &[]).await.unwrap();
                times.push(start.elapsed().as_nanos());
            }
            times.sort();
            println!("{name}: min {:.1}us median {:.1}us", times[0] as f64 / 1000.0, times[times.len()/2] as f64 / 1000.0);
        }
    });
}
