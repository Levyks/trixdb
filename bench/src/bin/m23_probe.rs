//! M2.3 measurement: does catalog reload dominate memory-template forks as
//! table count grows? Creates databases with 1/100/1000 tables, then times
//! memory_template() capture and fork() per child.

use std::time::Instant;

use anyhow::Result;

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<()> {
    println!("tables,capture_us,fork_us");
    for &tables in &[1usize, 100, 1000] {
        let db = trixdb::Database::in_memory()?;
        let mut session = db.session();
        for index in 0..tables {
            session
                .execute(
                    &format!("CREATE TABLE t{index} (id INTEGER PRIMARY KEY, v INTEGER)"),
                    &[],
                )
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        session.commit().await.map_err(|e| anyhow::anyhow!("{e}"))?;

        let start = Instant::now();
        let template = db.memory_template().map_err(|e| anyhow::anyhow!("{e}"))?;
        let capture = start.elapsed().as_micros();

        let mut fork_times = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            let child = template.fork().map_err(|e| anyhow::anyhow!("{e}"))?;
            fork_times.push(start.elapsed().as_micros());
            drop(child);
        }
        fork_times.sort();
        let p50 = fork_times[fork_times.len() / 2];
        println!("{tables},{capture},{p50}");
    }
    Ok(())
}
