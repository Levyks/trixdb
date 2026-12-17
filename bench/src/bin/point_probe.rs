//! Decompose the fixed per-statement cost of a point select.
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE pt (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let stmt = s.prepare("INSERT INTO pt (id, v) VALUES (?, ?)").unwrap();
    let rows: Vec<_> = (1..=5000i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    s.execute_many(&stmt, &rows).unwrap();
    s.commit().unwrap();

    // Full path: prepared point select, rows consumed.
    let q = s.prepare("SELECT id, v FROM pt WHERE id = ?").unwrap();
    let n = 3000u64;
    // warmup
    for i in 1..=100i64 {
        let r = s.execute_prepared(&q, &[Value::Int64(i)]).unwrap();
        drop(r);
    }
    let start = Instant::now();
    for i in 1..=n {
        let r = s
            .execute_prepared(&q, &[Value::Int64(((i % 4900) + 1) as i64)])
            .unwrap();
        if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
            std::hint::black_box(rows.into_rows().unwrap().len());
        }
    }
    println!(
        "point select full:  {:.2}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // Floor probe: session overhead only — a statement that touches no rows (WHERE false).
    let qf = s
        .prepare("SELECT id, v FROM pt WHERE id = ? AND 1 = 0")
        .unwrap();
    for i in 1..=100i64 {
        let r = s.execute_prepared(&qf, &[Value::Int64(i)]).unwrap();
        drop(r);
    }
    let start = Instant::now();
    for i in 1..=n {
        let r = s
            .execute_prepared(&qf, &[Value::Int64(((i % 4900) + 1) as i64)])
            .unwrap();
        if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
            std::hint::black_box(rows.into_rows().unwrap().len());
        }
    }
    println!(
        "empty result floor: {:.2}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // Non-query floor: transaction-less control — COMMIT statement parsing only.
    let start = Instant::now();
    for _ in 0..n {
        std::hint::black_box(1u64);
    }
    println!(
        "loop overhead:      {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );
}
