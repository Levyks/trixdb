//! Focused grouped-aggregate probe: 5000 rows, GROUP BY integer column.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE acct (id NUMBER(10) PRIMARY KEY, branch NUMBER(10), balance NUMBER(10,2))", &[])
            .await
            .unwrap();
        let insert = session.prepare("INSERT INTO acct VALUES(?, ?, ?)").await.unwrap();
        let batch: Vec<Vec<Value>> = (1..=5000i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i - 1) % 25 + 1),
                    Value::Int64(i * 7),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();

        let sql = "SELECT branch, COUNT(*), SUM(balance) FROM acct GROUP BY branch";
        for _ in 0..3 {
            let _ = session.execute(sql, &[]).await.unwrap();
        }
        let mut times = Vec::new();
        let mut row_len = 0usize;
        for _ in 0..15 {
            let start = Instant::now();
            let result = session.execute(sql, &[]).await.unwrap();
            times.push(start.elapsed().as_secs_f64() * 1e6);
            if let trixdb_sql::Outcome::Rows(rows) = result.outcome {
                row_len = rows.into_rows().unwrap().len();
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "grouped aggregate 5k rows/{} groups: median {:.1}us min {:.1}us",
            row_len,
            times[times.len() / 2],
            times[0]
        );

        let sql = "SELECT branch * 100000 + id / 2, COUNT(*) FROM acct GROUP BY branch * 100000 + id / 2";
        for _ in 0..2 {
            let _ = session.execute(sql, &[]).await.unwrap();
        }
        let mut times = Vec::new();
        let mut row_len = 0usize;
        for _ in 0..12 {
            let start = Instant::now();
            let result = session.execute(sql, &[]).await.unwrap();
            times.push(start.elapsed().as_secs_f64() * 1e6);
            if let trixdb_sql::Outcome::Rows(rows) = result.outcome {
                row_len = rows.into_rows().unwrap().len();
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "grouped aggregate high-cardinality {} groups: median {:.1}us min {:.1}us",
            row_len,
            times[times.len() / 2],
            times[0]
        );
    });
}
