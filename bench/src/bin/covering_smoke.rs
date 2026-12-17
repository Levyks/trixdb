//! Covering probe correctness + performance smoke test with exact types.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn main() {
    #[allow(unused_variables)]
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        // INTEGER columns — exact-reconstruction types.
        session
            .execute(
                "CREATE TABLE a(id INTEGER PRIMARY KEY, branch INTEGER, balance INTEGER)",
                &[],
            )
            .unwrap();
        session
            .execute(
                "CREATE TABLE t(id INTEGER PRIMARY KEY, account_id INTEGER, amount INTEGER)",
                &[],
            )
            .unwrap();
        session
            .execute("CREATE INDEX idx_a_branch ON a(branch)", &[])
            .unwrap();
        session
            .execute("CREATE INDEX idx_t_account ON t(account_id)", &[])
            .unwrap();
        let ins_a = session.prepare("INSERT INTO a VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i % 10), Value::Int64(i * 3)])
            .collect();
        session.execute_many(&ins_a, &batch).unwrap();
        let ins_t = session.prepare("INSERT INTO t VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i * 37 % 500) + 1),
                    Value::Int64(i * 7),
                ]
            })
            .collect();
        session.execute_many(&ins_t, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();

        // Correctness: counts and SUM over the join, values must match base-table truth.
        println!("correctness:");
        for sql in [
            "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 7",
            "SELECT COUNT(*) FROM t WHERE account_id = 42",
            "SELECT SUM(amount) FROM t WHERE account_id = 42",
        ] {
            let result = session.execute(sql, &[]).unwrap();
            if let Outcome::Rows(mut rows) = result.outcome {
                let row = rows.next_row().unwrap().expect("one row");
                println!("  {sql} -> {:?}", row);
            }
        }
        // Output correctness: select actual values through the index.
        let result = session
            .execute(
                "SELECT id, amount FROM t WHERE account_id = 42 ORDER BY id",
                &[],
            )
            .unwrap();
        if let Outcome::Rows(mut rows) = result.outcome {
            let mut count = 0;
            while let Some(row) = rows.next_row().unwrap() {
                count += 1;
                if count == 1 {
                    println!("  first row: {:?}", row);
                }
            }
            println!("  output rows: {count}");
        }

        // Performance: the motivating join shape.
        let sql = "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.id WHERE a.branch = 7";
        let mut times = Vec::new();
        for round in 0..10 {
            let start = Instant::now();
            for _ in 0..30 {
                let _ = session.execute(sql, &[]).unwrap();
            }
            if round >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e6 / 30.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("int join count: {:.2}us", times[times.len() / 2]);

        let sql = "SELECT COUNT(*) FROM t WHERE account_id = 7";
        let mut times = Vec::new();
        for round in 0..10 {
            let start = Instant::now();
            for _ in 0..100 {
                let _ = session.execute(sql, &[]).unwrap();
            }
            if round >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("int idx count point: {:.2}us", times[times.len() / 2]);

        // Scaling: entries-per-probe marginal cost. account_id 42 matches 1
        // row; build a dense key matching many rows via modulo.
        for (label, sql) in [
            (
                "count empty key",
                "SELECT COUNT(*) FROM t WHERE account_id = 999999",
            ),
            (
                "count 1 match",
                "SELECT COUNT(*) FROM t WHERE account_id = 42",
            ),
            (
                "count all 500 (range)",
                "SELECT COUNT(*) FROM t WHERE account_id >= 1",
            ),
            (
                "count(amount) range - NOT covered",
                "SELECT COUNT(amount) FROM t WHERE account_id >= 1",
            ),
            (
                "count(account_id) range - covered",
                "SELECT COUNT(account_id) FROM t WHERE account_id >= 1",
            ),
            (
                "sum(amount) range - NOT covered",
                "SELECT SUM(amount) FROM t WHERE account_id >= 1",
            ),
            (
                "GENERIC covered",
                "SELECT COUNT(account_id) FROM t WHERE account_id >= 1 AND id + 1 > 0",
            ),
            (
                "GENERIC not covered",
                "SELECT COUNT(amount) FROM t WHERE account_id >= 1 AND id + 1 > 0",
            ),
        ] {
            let mut times = Vec::new();
            for round in 0..10 {
                let start = Instant::now();
                for _ in 0..100 {
                    let _ = session.execute(sql, &[]).unwrap();
                }
                if round >= 2 {
                    times.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
                }
            }
            times.sort_by(|x, y| x.partial_cmp(y).unwrap());
            println!("{label}: {:.2}us", times[times.len() / 2]);
        }
    });
}
