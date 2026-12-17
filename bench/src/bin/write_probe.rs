//! Write-path decomposition: where does bulk-insert time go (memory backend)?
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    // Shape A: harness-style — prepared inserts, 100 rows per txn.
    {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE wt (id NUMBER PRIMARY KEY, v NUMBER, s VARCHAR(20))",
                &[],
            )
            .unwrap();
        let stmt = session
            .prepare("INSERT INTO wt (id, v, s) VALUES (?, ?, ?)")
            .unwrap();
        let mut id = 0i64;
        let start = Instant::now();
        let mut total = 0u64;
        for _ in 0..50 {
            let rows: Vec<Vec<Value>> = (0..100)
                .map(|_| {
                    id += 1;
                    vec![
                        Value::Int64(id),
                        Value::Int64(id * 7),
                        Value::Varchar("abcdefghij".into()),
                    ]
                })
                .collect();
            total += rows.len() as u64;
            session.execute_many(&stmt, &rows).unwrap();
            session.commit().unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "A prepared 100-row txns: {:.0} rows/s ({} rows in {:?})",
            total as f64 / elapsed.as_secs_f64(),
            total,
            elapsed
        );
    }
    // Shape B: same but no secondary indexes and minimal columns — baseline insert cost.
    {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE wt2 (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        let stmt = session.prepare("INSERT INTO wt2 (id) VALUES (?)").unwrap();
        let mut id = 0i64;
        let start = Instant::now();
        let mut total = 0u64;
        for _ in 0..50 {
            let rows: Vec<Vec<Value>> = (0..100)
                .map(|_| {
                    id += 1;
                    vec![Value::Int64(id)]
                })
                .collect();
            total += rows.len() as u64;
            session.execute_many(&stmt, &rows).unwrap();
            session.commit().unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "B single-column 100-row txns: {:.0} rows/s",
            total as f64 / elapsed.as_secs_f64()
        );
    }
    // Shape C: autocommit per row — per-statement overhead exposure.
    {
        let engine = Engine::in_memory().unwrap();
        let mut config = SessionConfig::oracle();
        config.autocommit = true;
        let mut session = engine.session(config);
        session
            .execute("CREATE TABLE wt3 (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        let stmt = session.prepare("INSERT INTO wt3 (id) VALUES (?)").unwrap();
        let start = Instant::now();
        let total = 2000u64;
        for i in 0..total {
            session
                .execute_prepared(&stmt, &[Value::Int64(i as i64 + 1)])
                .unwrap();
        }
        let elapsed = start.elapsed();
        println!(
            "C autocommit single rows: {:.0} rows/s",
            total as f64 / elapsed.as_secs_f64()
        );
    }
    // Shape D: one big batch in one transaction.
    {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE wt4 (id NUMBER PRIMARY KEY, v NUMBER, s VARCHAR(20))",
                &[],
            )
            .unwrap();
        let stmt = session
            .prepare("INSERT INTO wt4 (id, v, s) VALUES (?, ?, ?)")
            .unwrap();
        let rows: Vec<Vec<Value>> = (1..=5000i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64(i * 7),
                    Value::Varchar("abcdefghij".into()),
                ]
            })
            .collect();
        let start = Instant::now();
        session.execute_many(&stmt, &rows).unwrap();
        session.commit().unwrap();
        let elapsed = start.elapsed();
        println!(
            "D single 5000-row txn: {:.0} rows/s",
            5000.0 / elapsed.as_secs_f64()
        );
    }
}
