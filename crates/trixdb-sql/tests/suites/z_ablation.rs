//! Scan cost ablation probe (P3.2): measures each layer of the scan stack
//! over the SAME 100k-row table in the memory backend, pinning exactly where
//! per-row cost enters. Run with:
//!   cargo test -p trixdb-sql --release --test z_ablation -- --nocapture --test-threads=1

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::Instant;
use trixdb_core::{DataType, Row, Value};
use trixdb_executor::LazyScan;
use trixdb_ir::access::AccessPath;
use trixdb_sql::catalog::{Catalog, ColumnDef, TableDef};
use trixdb_sql::config::CreationContextExt as _;
use trixdb_sql::rowstore::write_row_and_indexes;
use trixdb_storage::{Storage, Visit};

const ROWS: i64 = 100_000;
const ITERS: u32 = 30;

fn table(id: u32, name: &str, columns: Vec<ColumnDef>, primary_key: Vec<usize>) -> TableDef {
    TableDef {
        id,
        schema: "DEFAULT".into(),
        spelling: String::new(),
        name: name.into(),
        columns,
        primary_key,
        indexes: Vec::new(),
        partition: None,
        creation: trixdb_sql::config::CreationContext::capture(&trixdb_sql::LanguageState::oracle()),
        checks: Vec::new(),
        foreign_keys: Vec::new(),
        definition_version: 1,
        dependencies: Vec::new(),
    }
}

fn visible(name: &str, data_type: DataType) -> ColumnDef {
    ColumnDef::visible(name, data_type, true).unwrap()
}

fn per_row(best: std::time::Duration) -> u64 {
    best.as_nanos() as u64 / ROWS as u64
}

macro_rules! time_min {
    ($body:expr) => {{
        let mut best = std::time::Duration::MAX;
        for _ in 0..ITERS {
            let started = Instant::now();
            $body;
            let elapsed = started.elapsed();
            if elapsed < best {
                best = elapsed;
            }
        }
        best
    }};
}

// Measurement harness, not a correctness gate: ignored in workspace runs.
// Run explicitly with:
//   cargo test -p trixdb-sql --release --test z_ablation -- --nocapture --test-threads=1 -- --ignored
#[ignore]
#[test]
fn scan_ablation() {
    let storage = Storage::in_memory().unwrap();
    let catalog = Catalog::default();
    let big = table(
        7,
        "BIG",
        vec![
            visible("ID", DataType::Int64),
            visible("AMOUNT", DataType::Int64),
            visible("LABEL", DataType::Varchar { max_len: None }),
        ],
        vec![0],
    );
    // Seed in 1k-row commits.
    for chunk in 0..100i64 {
        let mut txn = storage.begin().unwrap();
        for j in 0..1000i64 {
            let id = chunk * 1000 + j + 1;
            write_row_and_indexes(
                &mut txn,
                &big,
                0,
                &[
                    Value::Int64(id),
                    Value::Int64(id % 5000 * 733),
                    Value::Varchar(format!("label-{}", id % 997)),
                ],
            )
            .unwrap();
        }
        txn.commit().unwrap();
    }
    catalog.insert_table_cache(big.clone());
    let partitions = vec![trixdb_core::PartitionMeta {
        id: 0,
        name: "P0".into(),
        low_bound: i64::MIN,
        high_bound: i64::MAX,
    }];

    // Layer A: raw scan_visit over the row keyrange, no decode.
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let mut count = 0u64;
        let start = trixdb_storage::key_codec::row_prefix(big.id);
        let end = trixdb_storage::key_codec::row_prefix_end(big.id);
        txn.scan_visit(0, &start, &end, &mut |_key, _value| {
            count += 1;
            Ok(Visit::Continue)
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!("A raw scan_visit row range: {} ns/row", per_row(best));

    // Layer B: scan_visit + full decode into scratch (no scan machinery).
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let mut count = 0u64;
        let mut scratch = Vec::new();
        let start = trixdb_storage::key_codec::row_prefix(big.id);
        let end = trixdb_storage::key_codec::row_prefix_end(big.id);
        txn.scan_visit(0, &start, &end, &mut |_key, value| {
            trixdb_storage::key_codec::decode_row_into(value, &mut scratch).unwrap();
            count += 1;
            Ok(Visit::Continue)
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!("B scan_visit + scratch decode: {} ns/row", per_row(best));

    // Layer C: LazyScan pull loop, no projection (empty needed columns).
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
        let mut scan = LazyScan::new(
            frozen,
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            Some(vec![false, false, false]),
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        while scan.next_row().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!(
        "C LazyScan pull, empty projection: {} ns/row",
        per_row(best)
    );

    // Layer D: LazyScan scan_each push, empty projection.
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
        let mut scan = LazyScan::new(
            frozen,
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            Some(vec![false, false, false]),
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        scan.scan_each(&mut |_row| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!(
        "D LazyScan scan_each, empty projection: {} ns/row",
        per_row(best)
    );

    // Layer E: LazyScan pull loop, amount column projected (SUM shape).
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
        let mut scan = LazyScan::new(
            frozen,
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            Some(vec![false, true, false]),
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        let mut total = 0i64;
        while let Some(located) = scan.next_row().unwrap() {
            count += 1;
            if let Value::Int64(v) = located.values[1] {
                total = total.wrapping_add(v);
            }
        }
        assert_eq!(count, ROWS as u64);
        std::hint::black_box(total);
        txn.rollback();
    });
    println!("E LazyScan pull, amount decode: {} ns/row", per_row(best));

    // Layer F: LazyScan scan_each push, amount column projected.
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
        let mut scan = LazyScan::new(
            frozen,
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            Some(vec![false, true, false]),
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        let mut total = 0i64;
        scan.scan_each(&mut |row| {
            count += 1;
            if let Value::Int64(v) = row.values[1] {
                total = total.wrapping_add(v);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        std::hint::black_box(total);
        txn.rollback();
    });
    println!(
        "F LazyScan scan_each, amount decode: {} ns/row",
        per_row(best)
    );

    // Layer G: Row construction per row on top of scan_each (what pull adds).
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn));
        let mut scan = LazyScan::new(
            frozen,
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            Some(vec![false, true, false]),
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        scan.scan_each(&mut |row| {
            count += 1;
            let owned = Row::new(row.values.clone());
            std::hint::black_box(&owned);
            Ok(())
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!("G scan_each + Row clone per row: {} ns/row", per_row(best));

    // Layer H: full SQL COUNT(*) through an engine session on the SAME table
    // shape (fresh engine, same row sizes) Ã¢â‚¬â€ the end-to-end reference.
    let engine = trixdb_sql::Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE big2 (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO big2 VALUES (?, ?, ?)")
        .unwrap();
    for chunk in 0..100i64 {
        let batch: Vec<Vec<Value>> = (0..1000i64)
            .map(|j| {
                let id = chunk * 1000 + j + 1;
                vec![
                    Value::Int64(id),
                    Value::Int64(id % 5000 * 733),
                    Value::Varchar(format!("label-{}", id % 997)),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();
    }
    let best = time_min!({
        let outcome = session.execute("SELECT COUNT(*) FROM big2", &[]).unwrap();
        std::hint::black_box(&outcome);
    });
    println!("H SQL COUNT(*) end-to-end: {} ns/row", per_row(best));

    // Layer K: filtered COUNT Ã¢â‚¬â€ exercises the FilterExec drain pass-through
    // when the residual predicate wraps the scan.
    let best = time_min!({
        let outcome = session
            .execute("SELECT COUNT(*) FROM big2 WHERE amount > 0", &[])
            .unwrap();
        std::hint::black_box(&outcome);
    });
    println!("K SQL COUNT(*) WHERE amount>0: {} ns/row", per_row(best));

    // Layer L: filtered SUM Ã¢â‚¬â€ filter + typed aggregate over the drain chain.
    let best = time_min!({
        let outcome = session
            .execute("SELECT SUM(amount) FROM big2 WHERE amount > 0", &[])
            .unwrap();
        std::hint::black_box(&outcome);
    });
    println!("L SQL SUM(amount) WHERE amount>0: {} ns/row", per_row(best));

    // Layer I: full SQL SUM(amount) end-to-end.
    let best = time_min!({
        let outcome = session
            .execute("SELECT SUM(amount) FROM big2", &[])
            .unwrap();
        std::hint::black_box(&outcome);
    });
    println!("I SQL SUM(amount) end-to-end: {} ns/row", per_row(best));

    // Layer J: the scan-only machinery with FULL width decode of all three
    // columns Ã¢â‚¬â€ how much of H/I is decode width?
    let best = time_min!({
        let txn = storage.begin().unwrap();
        let mut scan = LazyScan::new(
            std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&txn)),
            std::sync::Arc::new(big.clone()),
            partitions.clone(),
            &AccessPath::Full,
            false,
            None,
            None,
            None,
        )
        .unwrap();
        let mut count = 0u64;
        scan.scan_each(&mut |_row| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, ROWS as u64);
        txn.rollback();
    });
    println!("J scan_each full-width decode: {} ns/row", per_row(best));
}


use trixdb_sql::EngineExt as _;
