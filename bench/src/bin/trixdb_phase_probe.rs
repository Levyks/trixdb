use std::hint::black_box;
use std::time::{Duration, Instant};

use anyhow::Result;

fn main() -> Result<()> {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "memory".into());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let options = trixdb::EngineOptions {
        retention_janitor_interval: None,
            unique_build_budget: 1_000_000,
        redb_durability: if mode == "file-volatile" {
            trixdb_storage::RedbDurability::None
        } else {
            trixdb_storage::RedbDurability::Immediate
        },
    };
    let _tempdir;
    let db = if mode == "file" || mode == "file-volatile" {
        _tempdir = tempfile::tempdir()?;
        trixdb::Database::open_with_options(_tempdir.path().join("db"), options)?
    } else {
        trixdb::Database::in_memory_with_options(options)?
    };
    let mut session = db.session();

    let point_sql = "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1";
    let insert_sql =
        "INSERT INTO bench_accounts(id, branch, balance_cents, name) VALUES ($1, $2, $3, $4)";
    let update_sql = "UPDATE bench_accounts SET balance_cents = balance_cents + $1 WHERE id = $2";

    timeit("parse point select", 20_000, |_| {
        black_box(
            trixdb_sql::parser::parse_statement(point_sql, trixdb_sql::Dialect::Oracle).unwrap(),
        );
    });
    timeit("parse insert", 20_000, |_| {
        black_box(
            trixdb_sql::parser::parse_statement(insert_sql, trixdb_sql::Dialect::Oracle).unwrap(),
        );
    });
    timeit("parse update", 20_000, |_| {
        black_box(
            trixdb_sql::parser::parse_statement(update_sql, trixdb_sql::Dialect::Oracle).unwrap(),
        );
    });

    let codec_row = vec![
        trixdb::Value::Int64(2500),
        trixdb::Value::Int64(25),
        trixdb::Value::Int64(102_500),
        trixdb::Value::Varchar("account-00002500-benchmark-key".to_string()),
    ];
    let encoded_codec_row = trixdb_storage::key_codec::encode_row(&codec_row).unwrap();
    timeit("postcard encode bench row", 50_000, |_| {
        black_box(trixdb_storage::key_codec::encode_row(black_box(&codec_row)).unwrap());
    });
    timeit("postcard decode bench row", 50_000, |_| {
        black_box(trixdb_storage::key_codec::decode_row(black_box(&encoded_codec_row)).unwrap());
    });

    runtime.block_on(async {
        session.execute(
            "CREATE TABLE bench_accounts (id INTEGER PRIMARY KEY, branch INTEGER NOT NULL, balance_cents INTEGER NOT NULL, name TEXT NOT NULL)",
            &[],
        ).await.unwrap();
        session.execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[]).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();
    });

    // Load enough rows that scans and commit-time copy behavior are visible.
    runtime.block_on(async {
        for batch in 0..50i64 {
            for i in 0..100i64 {
                let id = batch * 100 + i + 1;
                session
                    .execute(
                        insert_sql,
                        &[
                            trixdb::Value::Int64(id),
                            trixdb::Value::Int64(id % 100),
                            trixdb::Value::Int64(10_000 + id),
                            trixdb::Value::Varchar(format!("account-{id:08}-benchmark-key")),
                        ],
                    )
                    .await
                    .unwrap();
            }
            session.execute("COMMIT", &[]).await.unwrap();
        }
    });

    timeit("empty COMMIT through session", 5_000, |_| {
        runtime.block_on(session.execute("COMMIT", &[])).unwrap();
    });
    timeit("SELECT 1 FROM DUAL", 10_000, |_| {
        runtime
            .block_on(session.execute("SELECT 1 FROM DUAL", &[]))
            .unwrap();
    });
    timeit("point select execute", 10_000, |_| {
        runtime
            .block_on(session.execute(point_sql, &[trixdb::Value::Int64(2500)]))
            .unwrap();
    });
    timeit("EXPLAIN point select plan-only", 10_000, |_| {
        runtime
            .block_on(session.execute(
                "EXPLAIN SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id = $1",
                &[trixdb::Value::Int64(2500)],
            ))
            .unwrap();
    });
    timeit("range scan 100 rows execute", 2_000, |_| {
        runtime.block_on(session.execute(
            "SELECT id, branch, balance_cents, name FROM bench_accounts WHERE id >= $1 AND id < $2 ORDER BY id",
            &[trixdb::Value::Int64(2400), trixdb::Value::Int64(2500)],
        )).unwrap();
    });
    timeit("aggregate group execute", 100, |_| {
        runtime.block_on(session.execute(
            "SELECT branch, COUNT(*), SUM(balance_cents) FROM bench_accounts GROUP BY branch ORDER BY branch",
            &[],
        )).unwrap();
    });

    let mut uncommitted_id = 10_000i64;
    timeit("insert one row inside one large txn", 2_000, |_| {
        uncommitted_id += 1;
        let id = uncommitted_id;
        runtime
            .block_on(session.execute(
                insert_sql,
                &[
                    trixdb::Value::Int64(id),
                    trixdb::Value::Int64(id % 100),
                    trixdb::Value::Int64(id),
                    trixdb::Value::Varchar(format!("account-{id:08}-benchmark-key")),
                ],
            ))
            .unwrap();
    });
    runtime.block_on(session.execute("ROLLBACK", &[])).unwrap();

    let mut commit_id = 20_000i64;
    timeit("single-row insert + commit", 1_000, |_| {
        commit_id += 1;
        runtime
            .block_on(session.execute(
                insert_sql,
                &[
                    trixdb::Value::Int64(commit_id),
                    trixdb::Value::Int64(commit_id % 100),
                    trixdb::Value::Int64(commit_id),
                    trixdb::Value::Varchar(format!("account-{commit_id:08}-benchmark-key")),
                ],
            ))
            .unwrap();
        runtime.block_on(session.execute("COMMIT", &[])).unwrap();
    });

    timeit("point update + commit", 1_000, |iteration| {
        let id = (iteration % 5_000 + 1) as i64;
        runtime
            .block_on(session.execute(
                update_sql,
                &[trixdb::Value::Int64(1), trixdb::Value::Int64(id)],
            ))
            .unwrap();
        runtime.block_on(session.execute("COMMIT", &[])).unwrap();
    });

    Ok(())
}

fn timeit(name: &str, iterations: usize, mut operation: impl FnMut(usize)) {
    // Small warmup so first-use costs do not dominate steady-state numbers.
    for iteration in 0..(iterations / 100 + 1).min(100) {
        operation(iteration);
    }
    let started = Instant::now();
    for iteration in 0..iterations {
        operation(iteration);
    }
    let elapsed: Duration = started.elapsed();
    println!(
        "{name:<42} {:>10.1} ns/op  ({:.2} ops/s)",
        elapsed.as_secs_f64() * 1e9 / iterations as f64,
        iterations as f64 / elapsed.as_secs_f64().max(f64::EPSILON),
    );
}
