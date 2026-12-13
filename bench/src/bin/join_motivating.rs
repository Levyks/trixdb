//! The exact JOIN.md motivating query: COUNT(*) of an indexed nested loop
//! join with a selective branch predicate. Measures end-to-end SQL latency
//! at the lab's fixture so join optimization slices have a fast local
//! signal. Fixture: 5,000 accounts over 100 branches, audit population as
//! parameter.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let audit_rows: i64 = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(500);
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
                &[],
            )
            .await
            .unwrap();
        session
            .execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[])
            .await
            .unwrap();
        session
            .execute(
                "CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
                &[],
            )
            .await
            .unwrap();
        session
            .execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[])
            .await
            .unwrap();
        // 5,000 accounts over 100 branches — 50 ids per branch.
        let insert = session
            .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
            .await
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=5000i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i - 1) % 100 + 1),
                    Value::Int64(i * 3),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
        let insert = session
            .prepare("INSERT INTO bench_audit VALUES(?, ?, ?)")
            .await
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=audit_rows)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i * 37 % 5000) + 1),
                    Value::Int64(i),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();

        let sql = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7";
        let mut times = Vec::new();
        for round in 0..8 {
            let start = Instant::now();
            let result = session.execute(sql, &[]).await.unwrap();
            let elapsed = start.elapsed();
            if round >= 1 {
                times.push(elapsed);
            }
            let rows = match result.outcome {
                trixdb_sql::Outcome::Rows(rows) => rows.into_rows().unwrap(),
                _ => panic!(),
            };
            if round == 0 {
                println!("count result: {:?}", rows[0].values[0]);
            }
        }
        times.sort();
        let median = times[times.len() / 2];
        println!(
            "audit={audit_rows}: median {:.1}us min {:.1}us",
            median.as_secs_f64() * 1e6,
            times[0].as_secs_f64() * 1e6
        );
    });
}
