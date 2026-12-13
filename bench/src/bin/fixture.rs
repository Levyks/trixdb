//! M2.4 fixture-cost measurement: migrate-each vs fork-read vs
//! fork-write-drop vs rollback-only, at 0/5k/50k seeds and 1/8/32 concurrent
//! tests. Evidence includes coordinator thread counts and retained bytes
//! after teardown through a counting global allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use trixdb_storage::{Storage, live_commit_coordinators};

/// Counting allocator: live byte total across the process.
static LIVE_BYTES: AtomicU64 = AtomicU64::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn key(index: u64) -> Vec<u8> {
    index.to_be_bytes().to_vec()
}

async fn seed(storage: &Storage, rows: u64) {
    if rows == 0 {
        return;
    }
    // Batch seeds in transactions of 256 writes — the inline small-batch
    // boundary — so seeding cost reflects realistic fixture setup.
    for chunk in 0..rows.div_ceil(256) {
        let mut txn = storage.begin().unwrap();
        for index in chunk * 256..((chunk + 1) * 256).min(rows) {
            txn.put(0, key(index), vec![1u8; 32]);
        }
        txn.commit().await.unwrap();
    }
}

fn live_bytes() -> u64 {
    LIVE_BYTES.load(Ordering::Relaxed)
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(8)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(run());
}

async fn run() {
    println!("workload,seed,concurrency,total_ms,per_test_us,coordinators,retained_bytes");
    for &seed_rows in &[0u64, 5_000, 50_000] {
        for &concurrency in &[1usize, 8, 32] {
            measure("fork-write-drop", seed_rows, concurrency).await;
        }
        measure("migrate-each", seed_rows, 8).await;
        measure("fork-read", seed_rows, 8).await;
        measure("rollback-only", seed_rows, 8).await;
    }
    // The 1000-small-tests headline number at the middle seed.
    measure_n("fork-write-drop-1000", 5_000, 8, 1_000).await;
}

async fn measure(workload: &'static str, seed_rows: u64, concurrency: usize) {
    measure_n(workload, seed_rows, concurrency, 32).await;
}

async fn measure_n(workload: &'static str, seed_rows: u64, concurrency: usize, tests: usize) {
    // Template parent seeded once; migrate-each ignores it.
    let parent = Storage::in_memory().unwrap();
    seed(&parent, seed_rows).await;
    let image = parent.memory_image().unwrap();

    let baseline_bytes = live_bytes();
    let baseline_threads = live_commit_coordinators();
    let start = Instant::now();
    let mut test_indices: Vec<usize> = (0..tests).collect();
    let mut completed = 0usize;
    while !test_indices.is_empty() {
        let batch: Vec<usize> = test_indices
            .drain(..concurrency.min(test_indices.len()))
            .collect();
        let mut handles = Vec::new();
        for test_index in batch {
            let image = image.clone();
            let parent = parent.clone();
            handles.push(tokio::spawn(async move {
                match workload {
                    "migrate-each" => {
                        let fresh = Storage::in_memory().unwrap();
                        seed(&fresh, seed_rows).await;
                        let txn = fresh.begin().unwrap();
                        black_box(txn.get(0, &key(0)).unwrap());
                        txn.rollback();
                    }
                    "fork-read" => {
                        let child = image.open_storage().unwrap();
                        let txn = child.begin().unwrap();
                        black_box(txn.get(0, &key(0)).unwrap());
                        txn.rollback();
                        drop(child);
                    }
                    "rollback-only" => {
                        let child = image.open_storage().unwrap();
                        let mut txn = child.begin().unwrap();
                        txn.put(0, key(9_000_000 + test_index as u64), b"r".to_vec());
                        txn.rollback();
                        drop(child);
                    }
                    _ => {
                        // fork-write-drop
                        let child = image.open_storage().unwrap();
                        let mut txn = child.begin().unwrap();
                        txn.put(0, key(9_000_000 + test_index as u64), b"w".to_vec());
                        txn.commit().await.unwrap();
                        drop(child);
                    }
                }
                drop(parent);
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        completed += concurrency.min(tests);
    }
    let total = start.elapsed();
    // Teardown: every child dropped before measuring retained bytes.
    let retained = live_bytes().saturating_sub(baseline_bytes);
    let threads = live_commit_coordinators() - baseline_threads;
    println!(
        "{workload},{seed_rows},{concurrency},{},{},{},{}",
        total.as_millis(),
        total.as_micros() / completed.max(1) as u128,
        threads,
        retained
    );
}
