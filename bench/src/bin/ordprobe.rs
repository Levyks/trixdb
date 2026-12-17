use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE big (id NUMBER PRIMARY KEY, amount NUMBER)",
        &[],
    )
    .unwrap();
    let stmt = s
        .prepare("INSERT INTO big (id, amount) VALUES (?, ?)")
        .unwrap();
    for chunk in (1..=100_000i64).collect::<Vec<_>>().chunks(1000) {
        let rows: Vec<_> = chunk
            .iter()
            .map(|&i| vec![Value::Int64(i), Value::Int64(i)])
            .collect();
        s.execute_many(&stmt, &rows).unwrap();
    }
    s.commit().unwrap();

    for _ in 0..3 {
        let start = Instant::now();
        let out = s
            .execute(
                "SELECT id, amount FROM big ORDER BY id DESC FETCH FIRST 10 ROWS ONLY",
                &[],
            )
            .unwrap();
        let trixdb_sql::Outcome::Rows(rows) = out.outcome else {
            panic!()
        };
        let n = rows.into_rows().unwrap().len();
        println!("fetch-first-10 desc: {:?} ({} rows)", start.elapsed(), n);
    }
    // Control: plain desc without fetch-first.
    let start = Instant::now();
    let out = s
        .execute("SELECT id, amount FROM big ORDER BY id DESC", &[])
        .unwrap();
    let trixdb_sql::Outcome::Rows(rows) = out.outcome else {
        panic!()
    };
    let n = rows.into_rows().unwrap().len();
    println!("full desc scan+sort: {:?} ({} rows)", start.elapsed(), n);
}
