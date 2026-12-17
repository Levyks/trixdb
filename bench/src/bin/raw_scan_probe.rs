//! Isolate storage-layer scan initialization cost: repeated empty-range
//! scan_visit calls through a frozen read view, no SQL machinery at all.

use trixdb_sql::EngineExt as _;
use std::time::Instant;
use trixdb_engine::Engine;

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let storage = engine.storage();
        let txn = storage.begin().unwrap();
        let frozen = trixdb_storage::FrozenReadView::capture(&txn);
        // Fabricated index-ish keys: table 100, index 1, probe ranges that hit nothing.
        let mut times = Vec::new();
        for round in 0..12 {
            let start = Instant::now();
            for i in 0..1000u32 {
                let mut s = vec![0, 0, 0, 100, 2, 0, 0, 0, 1];
                s.extend_from_slice(&[1u8]);
                s.extend_from_slice(&((i as u64) ^ (1u64 << 63)).to_be_bytes());
                let mut e = s.clone();
                e.push(0);
                let mut count = 0usize;
                frozen
                    .scan_visit(0, &s, &e, &mut |_k, _v| {
                        count += 1;
                        Ok(trixdb_storage::Visit::Continue)
                    })
                    .unwrap();
                std::hint::black_box(count);
            }
            if round >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e9 / 1000.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("scan_visit empty range: {:.0}ns", times[times.len() / 2]);
    });
}
