//! Raw storage-layer write cost vs SQL-layer insert cost — locates the overhead boundary.
use std::time::Instant;

#[tokio::main]
async fn main() {
    let storage = trixdb_storage::Storage::in_memory().unwrap();
    let n = 5000u64;

    // Raw MVCC transaction put cost (keys pre-encoded, no SQL).
    let mut txn = storage.begin().unwrap();
    let start = Instant::now();
    for i in 0..n {
        let key = format!("k{:08x}", i).into_bytes();
        let val = format!("v{:08x}", i).into_bytes();
        txn.put(0, key, val);
    }
    let el = start.elapsed();
    println!(
        "raw txn.put:         {:.3}us/op",
        el.as_micros() as f64 / n as f64
    );
    let start = Instant::now();
    txn.commit().unwrap();
    println!("commit 5000 pending: {:?}", start.elapsed());

    // Statement-frame cost: how much does undo framing add per statement?
    let mut txn = storage.begin().unwrap();
    let start = Instant::now();
    for i in 0..n {
        let token = txn.push_statement_frame();
        let key = format!("s{:08x}", i).into_bytes();
        txn.put(0, key, b"x".to_vec());
        txn.commit_statement_frame(token).unwrap();
    }
    println!(
        "framed put:          {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );
    drop(txn);

    // Key encoding cost.
    let start = Instant::now();
    for i in 0..n {
        let key =
            trixdb_storage::key_codec::encode_row(&[trixdb_core::Value::Int64(i as i64)]).unwrap();
        std::hint::black_box(&key);
    }
    println!(
        "encode_key 1col:     {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );

    // Row encoding cost.
    let row = vec![
        trixdb_core::Value::Int64(1),
        trixdb_core::Value::Int64(2),
        trixdb_core::Value::Int64(3),
        trixdb_core::Value::Varchar("account-x".into()),
    ];
    let start = Instant::now();
    for _ in 0..n {
        let enc = trixdb_storage::key_codec::encode_row(&row).unwrap();
        std::hint::black_box(&enc);
    }
    println!(
        "encode_row 4col:     {:.3}us/op",
        start.elapsed().as_micros() as f64 / n as f64
    );
}
