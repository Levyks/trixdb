//! Statement section attribution using the built-in counters.
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE pt (id NUMBER PRIMARY KEY, v NUMBER)", &[]).await.unwrap();
    let stmt = s.prepare("INSERT INTO pt (id, v) VALUES (?, ?)").await.unwrap();
    let rows: Vec<_> = (1..=100i64).map(|i| vec![Value::Int64(i), Value::Int64(i)]).collect();
    s.execute_many(&stmt, &rows).await.unwrap();
    s.commit().await.unwrap();
    let q = s.prepare("SELECT id, v FROM pt WHERE id = ?").await.unwrap();
    for _ in 0..100 { let r = s.execute_prepared(&q, &[Value::Int64(50)]).await.unwrap(); drop(r); }

    trixdb_sql::session::reset_stmt_section_times();
    let wall = std::time::Instant::now();
    let n = 5000u64;
    for _ in 0..n {
        let r = s.execute_prepared(&q, &[Value::Int64(50)]).await.unwrap();
        if let trixdb_sql::prepared::Outcome::Rows(rows) = r.outcome {
            std::hint::black_box(rows.into_rows().unwrap().len());
        }
    }
    let elapsed = wall.elapsed();
    let t = trixdb_sql::session::stmt_section_times();
    println!("wall:     {:.2}us/op ({} stmts)", elapsed.as_micros() as f64 / n as f64, t.statements);
    println!("entry:    {:.2}us/op", t.entry_nanos as f64 / t.statements as f64 / 1000.0);
    println!("exec:     {:.2}us/op  (plan+execute inside execute_statement)", t.exec_nanos as f64 / t.statements as f64 / 1000.0);
    println!("close:    {:.2}us/op", t.close_nanos as f64 / t.statements as f64 / 1000.0);
    let accounted = (t.entry_nanos + t.exec_nanos + t.close_nanos) as f64 / t.statements as f64 / 1000.0;
    println!("accounted: {:.2}us/op", accounted);
    let e = trixdb_sql::session::stmt_extra_times();
    let n = t.statements as f64;
    println!("simple-select interior:");
    println!("  predicate instantiation: {:.3}us/op", e[0] as f64 / n / 1000.0);
    println!("  partition resolution:    {:.3}us/op", e[1] as f64 / n / 1000.0);
    println!("  frozen capture:          {:.3}us/op", e[2] as f64 / n / 1000.0);
    println!("  scan+decode:             {:.3}us/op", e[3] as f64 / n / 1000.0);
    println!("  residual+projection:     {:.3}us/op", e[4] as f64 / n / 1000.0);
    println!("  scan interior: storage get {:.3}us/op, row decode {:.3}us/op", e[5] as f64 / n / 1000.0, e[6] as f64 / n / 1000.0);
    println!("  scan glue: analyze_pred {:.3}us/op, key encode {:.3}us/op", e[7] as f64 / n / 1000.0, e[8] as f64 / n / 1000.0);
}
