//! M1 adoption-gate comparison: persistent B+ tree vs stock clone-on-write
//! `Arc<BTreeMap>` under the G0-derived structural workloads. Two separate
//! series, same harness, same operations — never a substituted workload.
//!
//! Gates from the roadmap:
//! - seed 50k rows, one row written with a live snapshot: p50 total at
//!   least 10x lower than stock
//! - 50k/5k p50 first-write ratio at most 3 (no size-dependent copying)
//! - copied bytes must not grow linearly with tree size

use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use trixdb_storage::memory_tree::{Tree, copy_metrics, reset_copy_metrics};

fn key(index: u64) -> Arc<[u8]> {
    index.to_be_bytes().into()
}

fn percentile(sorted: &mut [u128], p: f64) -> u128 {
    sorted.sort_unstable();
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

fn main() {
    println!("series,rows,metric,p50_ns");
    for &rows in &[5_000u64, 50_000] {
        measure_tree(rows);
        measure_stock(rows);
    }
}

/// Tree series: seed, hold a snapshot clone, measure one write.
fn measure_tree(rows: u64) {
    let mut tree = Tree::new();
    for index in 0..rows {
        tree.insert(key(index), key(index));
    }
    let mut write_times = Vec::new();
    let mut copied_bytes_growth = Vec::new();
    let iterations = 200;
    for round in 0..iterations {
        let snapshot = tree.clone();
        reset_copy_metrics();
        let start = Instant::now();
        tree.insert(key(rows + round), key(round));
        write_times.push(start.elapsed().as_nanos());
        let metrics = copy_metrics();
        copied_bytes_growth.push(metrics.slots_copied);
        black_box(&snapshot);
    }
    let p50 = percentile(&mut write_times, 0.5);
    println!("tree,{rows},first_write_p50,{p50}");
    println!(
        "tree,{rows},max_slots_copied,{}",
        copied_bytes_growth.iter().max().unwrap()
    );
}

/// Stock series: the pre-M1 design — `Arc<BTreeMap>` shared with snapshots,
/// `Arc::make_mut` cloning the whole map on first write.
/// The stock persistent map: shared byte keys to shared byte values.
type StockMap = Arc<BTreeMap<Arc<[u8]>, Arc<[u8]>>>;

fn measure_stock(rows: u64) {
    let mut map: StockMap = Arc::new(BTreeMap::new());
    for index in 0..rows {
        Arc::make_mut(&mut map).insert(key(index), key(index));
    }
    let mut write_times = Vec::new();
    let iterations = 200;
    for round in 0..iterations {
        let snapshot = map.clone();
        let start = Instant::now();
        Arc::make_mut(&mut map).insert(key(rows + round), key(round));
        write_times.push(start.elapsed().as_nanos());
        black_box(&snapshot);
    }
    let p50 = percentile(&mut write_times, 0.5);
    println!("stock,{rows},first_write_p50,{p50}");
}
