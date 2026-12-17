//! Per-statement primitive costs at the storage layer.
use std::time::Instant;

#[tokio::main]
async fn main() {
    let storage = trixdb_storage::Storage::in_memory().unwrap();
    let n = 5000u64;

    // Statement frame push+commit cycle.
    let mut txn = storage.begin().unwrap();
    let start = Instant::now();
    for _ in 0..n {
        let token = txn.push_statement_frame();
        txn.commit_statement_frame(token).unwrap();
    }
    println!(
        "frame push+commit:   {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // FrozenReadView capture.
    let start = Instant::now();
    for _ in 0..n {
        let frozen = trixdb_storage::FrozenReadView::capture(&txn);
        std::hint::black_box(&frozen);
    }
    println!(
        "frozen capture:      {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // Point get through the frozen view (snapshot read machinery).
    txn.put(0, b"key1".to_vec(), b"val1".to_vec());
    let frozen = trixdb_storage::FrozenReadView::capture(&txn);
    let start = Instant::now();
    for _ in 0..n {
        let v = frozen.get(0, b"key1").unwrap();
        std::hint::black_box(&v);
    }
    println!(
        "frozen point get:    {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // Scan of a tiny range.
    let start = Instant::now();
    for _ in 0..n {
        let mut count = 0;
        frozen
            .scan_visit(0, b"key", b"kez", &mut |_k, _v| {
                count += 1;
                Ok(trixdb_storage::Visit::Continue)
            })
            .unwrap();
        std::hint::black_box(count);
    }
    println!(
        "frozen scan_visit:   {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );
}
