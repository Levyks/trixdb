//! Commit pipeline stage attribution using built-in counters.
use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE t1 (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let stmt = s.prepare("INSERT INTO t1(id) VALUES (?)").unwrap();

    trixdb_storage::reset_commit_metrics();
    let wall = Instant::now();
    let n = 5000i64;
    for chunk in (1..=n).collect::<Vec<_>>().chunks(100) {
        let rows: Vec<_> = chunk.iter().map(|&i| vec![Value::Int64(i)]).collect();
        s.execute_many(&stmt, &rows).unwrap();
        s.commit().unwrap();
    }
    let el = wall.elapsed();
    let m = trixdb_storage::commit_metrics();
    println!("wall: {:.2}us/row total", el.as_micros() as f64 / n as f64);
    println!(
        "validation: {:.2}us/txn  apply: {:.2}us/txn  publication: {:.2}us/txn",
        m.validation_nanos as f64 / m.validations as f64 / 1000.0,
        m.apply_nanos as f64 / m.applies as f64 / 1000.0,
        m.publication_nanos as f64 / m.publications as f64 / 1000.0
    );
    println!(
        "txns: {} applies: {} payload_bytes_cloned: {}",
        m.validations, m.applies, m.payload_bytes_cloned
    );
    println!(
        "apply per row: {:.2}us",
        m.apply_nanos as f64 / n as f64 / 1000.0
    );
}
