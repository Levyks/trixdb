//! P2 evidence probe: text-warm vs prepared-hot execution cost for point
//! queries and point inserts. The comparison decides how much headroom the
//! deep operator-tree caching refactor can actually win back.

use std::time::Instant;

use anyhow::Result;
use trixdb_core::Value;
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, ExecResult, SessionConfig};

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<()> {
    let engine = Engine::in_memory()?;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await?;
    for index in 0..1000i64 {
        session
            .execute(
                "INSERT INTO items (id, v) VALUES (?, ?)",
                &[Value::Int64(index), Value::Int64(index)],
            )
            .await?;
    }
    session.execute("COMMIT", &[]).await?;

    const ROUNDS: u64 = 2000;

    // Text-warm point select.
    let start = Instant::now();
    for index in 0..ROUNDS {
        let key = (index % 1000) as i64;
        let result = session
            .execute("SELECT v FROM items WHERE id = ?", &[Value::Int64(key)])
            .await?;
        debug_assert!(matches!(result, ExecResult::Rows(_)));
    }
    let text_select = start.elapsed().as_micros() as f64 / ROUNDS as f64;

    // Prepared-hot point select.
    let stmt = session.prepare("SELECT v FROM items WHERE id = ?").await?;
    let start = Instant::now();
    for index in 0..ROUNDS {
        let key = (index % 1000) as i64;
        let execution = session
            .execute_prepared(&stmt, &[Value::Int64(key)])
            .await?;
        let Outcome::Rows(mut cursor) = execution.outcome else {
            panic!()
        };
        let rows = cursor.fetch(10, 1 << 20)?;
        debug_assert_eq!(rows.len(), 1);
    }
    let prepared_select = start.elapsed().as_micros() as f64 / ROUNDS as f64;

    // Text-warm point insert.
    let start = Instant::now();
    for index in 0..ROUNDS {
        session
            .execute(
                "INSERT INTO items (id, v) VALUES (?, ?)",
                &[Value::Int64(10_000 + index as i64), Value::Int64(1)],
            )
            .await?;
    }
    session.execute("ROLLBACK", &[]).await?;
    let text_insert = start.elapsed().as_micros() as f64 / ROUNDS as f64;

    // Prepared point insert.
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .await?;
    let start = Instant::now();
    for index in 0..ROUNDS {
        session
            .execute_prepared(
                &insert,
                &[Value::Int64(20_000 + index as i64), Value::Int64(1)],
            )
            .await?;
    }
    session.execute("ROLLBACK", &[]).await?;
    let prepared_insert = start.elapsed().as_micros() as f64 / ROUNDS as f64;

    println!("workload,text_us,prepared_us,ratio");
    println!(
        "point-select,{text_select:.1},{prepared_select:.1},{:.2}",
        text_select / prepared_select
    );
    println!(
        "point-insert,{text_insert:.1},{prepared_insert:.1},{:.2}",
        text_insert / prepared_insert
    );
    Ok(())
}
