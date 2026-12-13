//! P1.2 commit-cost attribution: measures the instrumented pipeline stages
//! (validation/grouping/apply/publication/reply) for memory-inline and
//! redb-group commits, plus payload bytes cloned per commit. Run release;
//! compare ratios, not absolute overhead, against a clean build.

use std::time::Instant;

use anyhow::Result;
use trixdb_storage::{Storage, commit_metrics, reset_commit_metrics};

fn key(index: u64) -> Vec<u8> {
    index.to_be_bytes().to_vec()
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<()> {
    println!(
        "backend,commits,batch_txns,validation_ns_per_commit,apply_ns_per_commit,publication_ns_per_commit,payload_bytes_per_commit,history_keys_per_commit,wall_us_per_commit"
    );

    // Memory inline.
    let memory = Storage::in_memory()?;
    measure(&memory, "memory-inline", 2000).await?;

    // Redb group commit.
    let dir = tempfile::tempdir()?;
    let redb = Storage::redb(dir.path().join("db"))?;
    measure(&redb, "redb-group", 2000).await?;
    Ok(())
}

async fn measure(storage: &Storage, label: &str, commits: u64) -> Result<()> {
    // Warmup.
    for index in 0..100u64 {
        let mut txn = storage.begin()?;
        txn.put(0, key(index), vec![1u8; 32]);
        txn.commit().await?;
    }
    reset_commit_metrics();
    let wall = Instant::now();
    for index in 0..commits {
        let mut txn = storage.begin()?;
        txn.put(0, key(1000 + index), vec![1u8; 32]);
        txn.commit().await?;
    }
    let elapsed = wall.elapsed().as_micros();
    let metrics = commit_metrics();
    println!(
        "{label},{},{},{},{},{},{},{},{}",
        commits,
        metrics.batch_transactions,
        metrics.validation_nanos / commits.max(1),
        metrics.apply_nanos / commits.max(1),
        metrics.publication_nanos / commits.max(1),
        metrics.payload_bytes_cloned / commits.max(1),
        metrics.history_keys_retained / commits.max(1),
        elapsed / commits.max(1) as u128,
    );
    Ok(())
}
