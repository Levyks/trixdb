//! Where a prepared point read spends its time, by stage. Stages nest, so the
//! lines are not additive. Needs `--features instrument`.
use trixdb_core::{Value, stage};
use trixdb_sql::{Engine, EngineExt as _, SessionConfig};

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
    let q = s.prepare("SELECT id, v FROM pt WHERE id = ?").unwrap();
    for _ in 0..100 {
        let r = s.execute_prepared(&q, &[Value::Int64(50)]).unwrap();
        drop(r);
    }

    stage::reset();
    let wall = std::time::Instant::now();
    let n = 5000u64;
    for _ in 0..n {
        let r = s.execute_prepared(&q, &[Value::Int64(50)]).unwrap();
        if let trixdb_sql::Outcome::Rows(rows) = r.outcome {
            std::hint::black_box(rows.into_rows().unwrap().len());
        }
    }
    let elapsed = wall.elapsed();
    let per_op = |nanos: u64| nanos as f64 / n as f64 / 1000.0;
    println!(
        "wall:     {:.2}us/op ({n} stmts)",
        elapsed.as_micros() as f64 / n as f64
    );
    for (stage, nanos, calls) in stage::stages() {
        if calls > 0 {
            println!("{stage:?}: {:.2}us/op ({calls} calls)", per_op(nanos));
        }
    }
}
