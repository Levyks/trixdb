//! B8 direct Rust facade comparison for the B6 bounded-fetch workload.
//! Consumes only the public `trixdb` crate, with no FFI/JNI layer.

use std::num::NonZeroUsize;
use std::time::Instant;

use trixdb::{BoundParam, Database, FetchLimits, SessionConfig, StatementRef, Value};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rows: i64 = 1024;
    let fetch_size: usize = 512;
    let iterations: usize = 20;
    let db = Database::builder()
        .retention_janitor_interval(None)
        .in_memory()?;
    let mut session = db.session_with(SessionConfig::mysql())?;
    session.execute_statement_ref(
        StatementRef::Sql(
            "CREATE TABLE bench (id BIGINT PRIMARY KEY, a BIGINT, b VARCHAR(64), c DECIMAL(18,4), d DOUBLE)",
        ),
        &[],
    )?;
    let insert = "INSERT INTO bench (id, a, b, c, d) VALUES (?, ?, ?, ?, ?)";
    for id in 1..=rows {
        let bound = [
            BoundParam::value(Value::Int64(id)),
            BoundParam::value(Value::Int64(id * 7)),
            BoundParam::value(Value::Varchar(format!("row-{id}"))),
            BoundParam::value(Value::Decimal(format!("{id:.4}").parse()?)),
            BoundParam::value(Value::Float64(id as f64 * 0.5)),
        ];
        session.execute_statement_ref(StatementRef::Sql(insert), &bound)?;
    }
    let prepared = session.prepare("SELECT id, a, b, c, d FROM bench WHERE id >= ? ORDER BY id")?;
    let params = [BoundParam::value(Value::Int64(1))];
    let limits = FetchLimits::new(NonZeroUsize::new(fetch_size).unwrap(), 4 * 1024 * 1024);

    let mut fetch_calls = 0u64;
    let mut fetched_rows = 0u64;
    let mut engine_bytes = 0u64;
    for _ in 0..3 {
        drain(
            &mut session,
            &prepared,
            &params,
            limits,
            &mut fetch_calls,
            &mut fetched_rows,
            &mut engine_bytes,
        )?;
    }
    fetch_calls = 0;
    fetched_rows = 0;
    engine_bytes = 0;
    let started = Instant::now();
    for _ in 0..iterations {
        drain(
            &mut session,
            &prepared,
            &params,
            limits,
            &mut fetch_calls,
            &mut fetched_rows,
            &mut engine_bytes,
        )?;
    }
    let elapsed = started.elapsed();
    let per_iter = elapsed.as_nanos() as f64 / iterations as f64;
    println!(
        "mode=direct-rust rows={rows} fetchSize={fetch_size} iterations={iterations} fetchCalls={} fetchedRows={} engineBytes={} elapsedNanosPerOp={:.0}",
        fetch_calls / iterations as u64,
        fetched_rows / iterations as u64,
        engine_bytes / iterations as u64,
        per_iter
    );
    Ok(())
}

fn drain(
    session: &mut trixdb::Session,
    prepared: &trixdb::Prepared,
    params: &[BoundParam],
    limits: FetchLimits,
    fetch_calls: &mut u64,
    fetched_rows: &mut u64,
    engine_bytes: &mut u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cursor = session.query_prepared_bound(prepared, params)?;
    loop {
        let batch = cursor.fetch_bounded(limits)?;
        *fetch_calls += 1;
        *fetched_rows += batch.rows.len() as u64;
        *engine_bytes += batch.bytes as u64;
        let done = batch.eof;
        if done {
            break;
        }
    }
    cursor.close()?;
    Ok(())
}
