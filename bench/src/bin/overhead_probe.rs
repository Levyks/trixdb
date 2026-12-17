//! Statement overhead ladder: progressively richer statements through the same machinery.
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
    let rows: Vec<_> = (1..=100i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    s.execute_many(&stmt, &rows).unwrap();
    s.commit().unwrap();

    let n = 3000u64;
    async fn measure(s: &mut trixdb_engine::Session, label: &str, sql: &str, n: u64) {
        let q = s.prepare(sql).unwrap();
        for _ in 0..50 {
            let r = s.execute_prepared(&q, &[]).unwrap();
            drop(r);
        }
        let start = Instant::now();
        for _ in 0..n {
            let r = s.execute_prepared(&q, &[]).unwrap();
            if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
                std::hint::black_box(rows.into_rows().unwrap().len());
            }
        }
        println!(
            "{label:38} {:.2}us/op",
            start.elapsed().as_micros() as f64 / n as f64
        );
    }
    measure(&mut s, "SELECT 1 (no table)", "SELECT 1", n).await;
    measure(&mut s, "SELECT 1 FROM DUAL", "SELECT 1 FROM DUAL", n).await;
    measure(&mut s, "scan whole tiny table", "SELECT id, v FROM pt", n).await;
    measure(
        &mut s,
        "point by pk (1 row)",
        "SELECT id, v FROM pt WHERE id = 50",
        n,
    )
    .await;
    measure(
        &mut s,
        "count whole tiny table",
        "SELECT COUNT(*) FROM pt",
        n,
    )
    .await;

    // Bind-carrying variant: does bind substitution cost?
    let q = s.prepare("SELECT id, v FROM pt WHERE id = ?").unwrap();
    for _ in 0..50 {
        let r = s.execute_prepared(&q, &[Value::Int64(50)]).unwrap();
        drop(r);
    }
    let start = Instant::now();
    for _ in 0..n {
        let r = s.execute_prepared(&q, &[Value::Int64(50)]).unwrap();
        if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
            std::hint::black_box(rows.into_rows().unwrap().len());
        }
    }
    println!(
        "{:38} {:.2}us/op",
        "point by pk bind (1 row)",
        start.elapsed().as_micros() as f64 / n as f64
    );
}
