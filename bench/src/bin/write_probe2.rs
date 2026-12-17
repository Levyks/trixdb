//! Per-row insert cost decomposition with the harness table shape.
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

const DDL: &str = "CREATE TABLE bench_accounts (id NUMBER PRIMARY KEY, branch NUMBER NOT NULL, balance_cents NUMBER NOT NULL, name VARCHAR(40) NOT NULL)";
const INS: &str = "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES (?, ?, ?, ?)";

fn row(i: i64) -> Vec<Value> {
    vec![
        Value::Int64(i),
        Value::Int64(i % 100),
        Value::Int64(i * 100),
        Value::Varchar(format!("account-{i}")),
    ]
}

#[tokio::main]
async fn main() {
    let n = 5000i64;
    // Shape T: text execute per row inside txns of 100 (harness shape).
    {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute(DDL, &[]).unwrap();
        let start = Instant::now();
        for chunk in (1..=n).collect::<Vec<_>>().chunks(100) {
            for &i in chunk {
                s.execute(INS, &row(i)).unwrap();
            }
            s.commit().unwrap();
        }
        let el = start.elapsed();
        println!(
            "T text per-row:    {:.2}us/row",
            el.as_micros() as f64 / n as f64
        );
    }
    // Shape P: prepared per row.
    {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute(DDL, &[]).unwrap();
        let stmt = s.prepare(INS).unwrap();
        let start = Instant::now();
        for chunk in (1..=n).collect::<Vec<_>>().chunks(100) {
            for &i in chunk {
                s.execute_prepared(&stmt, &row(i)).unwrap();
            }
            s.commit().unwrap();
        }
        let el = start.elapsed();
        println!(
            "P prepared per-row:{:.2}us/row",
            el.as_micros() as f64 / n as f64
        );
    }
    // Shape M: execute_many batches.
    {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute(DDL, &[]).unwrap();
        let stmt = s.prepare(INS).unwrap();
        let start = Instant::now();
        for chunk in (1..=n).collect::<Vec<_>>().chunks(100) {
            let rows: Vec<_> = chunk.iter().map(|&i| row(i)).collect();
            s.execute_many(&stmt, &rows).unwrap();
            s.commit().unwrap();
        }
        let el = start.elapsed();
        println!(
            "M execute_many:    {:.2}us/row",
            el.as_micros() as f64 / n as f64
        );
    }
    // Shape N: no-index single-column control (pure MVCC write cost).
    {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute("CREATE TABLE t1 (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        let stmt = s.prepare("INSERT INTO t1(id) VALUES (?)").unwrap();
        let start = Instant::now();
        for chunk in (1..=n).collect::<Vec<_>>().chunks(100) {
            let rows: Vec<_> = chunk.iter().map(|&i| vec![Value::Int64(i)]).collect();
            s.execute_many(&stmt, &rows).unwrap();
            s.commit().unwrap();
        }
        let el = start.elapsed();
        println!(
            "N 1-col control:   {:.2}us/row",
            el.as_micros() as f64 / n as f64
        );
    }
    // Shape C: commit cost — empty transactions.
    {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(SessionConfig::oracle());
        s.execute("CREATE TABLE t2 (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        let stmt = s.prepare("INSERT INTO t2(id) VALUES (?)").unwrap();
        s.execute_prepared(&stmt, &[Value::Int64(1)]).unwrap();
        let start = Instant::now();
        for _ in 0..500 {
            s.commit().unwrap();
            s.execute_prepared(&stmt, &[Value::Int64(1)]).unwrap();
        }
        let el = start.elapsed();
        println!(
            "C commit+1row:     {:.2}us/txn",
            el.as_micros() as f64 / 500.0
        );
    }
}
