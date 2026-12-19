//! Campaign 3 query-pattern profile: the query shapes applications send,
//! through the public `Session`, in both dialects, as unprepared text and as
//! prepared statements, on the memory or the durable file backend.
//!
//! Each pattern runs `--warmup` untimed executions, then `--iters` timed ones.
//! Every execution drains and checksums its rows. Latency is per execution;
//! allocation counts, bytes, peak and retained memory cover the timed loop
//! (all threads, including the commit coordinator) and are divided per
//! execution. A pattern that fails records its error and the run continues.
//!
//! ```text
//! query_patterns --backend memory|file --out <new.json> [--iters N] [--warmup N]
//!                [--dialect both|oracle|mysql] [--mode both|text|prepared]
//!                [--filter substring] [--seed N] [--budget-seconds N]
//!                [--loop-forever-for-profiler SECONDS]
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use g07::alloc;
use g07::hist::Histogram;
use g07::manifest;
use serde::Serialize;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, Outcome, Session, SessionConfig};

#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOC: alloc::CountingAlloc = alloc::CountingAlloc;

/// With `dhat-heap` the dhat profiler is the allocator: allocation sites are
/// written to `dhat-heap.json` at exit, and the counting fields stay null.
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const CUSTOMERS: i64 = 10_000;
const ORDERS: i64 = 50_000;
const LINES: i64 = 100_000;
const DOCS: i64 = 100;
const DOC_BYTES: usize = 100 * 1024;
const REGIONS: [&str; 8] = [
    "north", "south", "east", "west", "central", "coast", "hills", "lakes",
];
const STATUSES: [&str; 5] = ["new", "paid", "packed", "shipped", "closed"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Dialect {
    Oracle,
    Mysql,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Text,
    Prepared,
}

/// Deterministic splitmix64 so every run and dialect sees the same data and
/// parameters.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: i64) -> i64 {
        (self.next() % n as u64) as i64
    }
}

/// One statement of a pattern with the parameters of one execution.
struct Step {
    sql: String,
    binds: Vec<Value>,
}

/// Builds one execution's statements from the dialect, the generator and the
/// execution number.
type StepFn = Box<dyn Fn(Dialect, &mut Rng, u64) -> Vec<Step>>;

/// A pattern: what it exercises, and the statements of execution `i`.
struct Pattern {
    name: &'static str,
    family: &'static str,
    description: &'static str,
    /// Steps of one execution. Writes end with a COMMIT step.
    steps: StepFn,
}

fn step(sql: impl Into<String>, binds: Vec<Value>) -> Step {
    Step {
        sql: sql.into(),
        binds,
    }
}

fn int(v: i64) -> Value {
    Value::Int64(v)
}

fn text(v: impl Into<String>) -> Value {
    Value::Varchar(v.into())
}

fn limit(dialect: Dialect, n: u32) -> String {
    match dialect {
        Dialect::Oracle => format!("FETCH FIRST {n} ROWS ONLY"),
        Dialect::Mysql => format!("LIMIT {n}"),
    }
}

fn commit() -> Step {
    step("COMMIT", vec![])
}

fn patterns() -> Vec<Pattern> {
    let mut p: Vec<Pattern> = Vec::new();
    macro_rules! pat {
        ($name:expr, $family:expr, $desc:expr, $body:expr) => {
            p.push(Pattern {
                name: $name,
                family: $family,
                description: $desc,
                steps: Box::new($body),
            })
        };
    }
    pat!(
        "pk_point",
        "point",
        "primary-key lookup of one row",
        |_, r, _| {
            vec![step(
                "SELECT id, name, region, balance FROM customers WHERE id = ?",
                vec![int(1 + r.below(CUSTOMERS))],
            )]
        }
    );
    pat!(
        "pk_miss",
        "point",
        "primary-key lookup of an absent key",
        |_, r, _| {
            vec![step(
                "SELECT id, name FROM customers WHERE id = ?",
                vec![int(CUSTOMERS + 1 + r.below(CUSTOMERS))],
            )]
        }
    );
    pat!(
        "in_list_10",
        "point",
        "IN list of 10 primary keys",
        |_, r, _| {
            let binds: Vec<Value> = (0..10).map(|_| int(1 + r.below(CUSTOMERS))).collect();
            vec![step(
                "SELECT id, balance FROM customers WHERE id IN (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                binds,
            )]
        }
    );
    pat!(
        "secondary_eq",
        "index",
        "secondary-index equality, ~5 rows",
        |_, r, _| {
            vec![step(
                "SELECT id, amount, status FROM orders WHERE customer_id = ?",
                vec![int(1 + r.below(CUSTOMERS))],
            )]
        }
    );
    pat!(
        "pk_range_100",
        "range",
        "primary-key range of 100 rows in key order",
        |_, r, _| {
            let lo = 1 + r.below(ORDERS - 100);
            vec![step(
                "SELECT id, customer_id, amount FROM orders WHERE id BETWEEN ? AND ? ORDER BY id",
                vec![int(lo), int(lo + 99)],
            )]
        }
    );
    pat!(
        "index_order_limit",
        "range",
        "secondary-index filter with ORDER BY on the indexed suffix and a row limit",
        |d, r, _| {
            vec![step(
                format!(
                    "SELECT id, amount, created FROM orders WHERE status = ? ORDER BY created DESC {}",
                    limit(d, 20)
                ),
                vec![text(STATUSES[r.below(STATUSES.len() as i64) as usize])],
            )]
        }
    );
    pat!(
        "count_star",
        "scan",
        "COUNT(*) over 50k orders",
        |_, _, _| { vec![step("SELECT COUNT(*) FROM orders", vec![])] }
    );
    pat!(
        "scan_filter",
        "scan",
        "unindexed filter over 50k orders, ~10% match, aggregated",
        |_, r, _| {
            vec![step(
                "SELECT COUNT(*), SUM(amount) FROM orders WHERE amount > ?",
                vec![int(9_000 + r.below(100))],
            )]
        }
    );
    pat!(
        "group_by_status",
        "aggregate",
        "GROUP BY over 50k orders into 5 groups",
        |_, _, _| {
            vec![step(
                "SELECT status, COUNT(*), SUM(amount), MAX(amount) FROM orders GROUP BY status ORDER BY status",
                vec![],
            )]
        }
    );
    pat!(
        "join_group_region",
        "aggregate",
        "join 10k customers to 50k orders, GROUP BY region",
        |_, _, _| {
            vec![step(
                "SELECT c.region, COUNT(*), SUM(o.amount) FROM customers c JOIN orders o ON o.customer_id = c.id GROUP BY c.region ORDER BY c.region",
                vec![],
            )]
        }
    );
    pat!(
        "distinct_region",
        "aggregate",
        "DISTINCT over 10k customers",
        |_, _, _| {
            vec![step(
                "SELECT DISTINCT region FROM customers ORDER BY region",
                vec![],
            )]
        }
    );
    pat!(
        "join_pk_2",
        "join",
        "customer by key joined to its orders",
        |_, r, _| {
            vec![step(
                "SELECT c.name, o.id, o.amount FROM customers c JOIN orders o ON o.customer_id = c.id WHERE c.id = ?",
                vec![int(1 + r.below(CUSTOMERS))],
            )]
        }
    );
    pat!(
        "left_join_3",
        "join",
        "customer LEFT JOIN orders LEFT JOIN order lines, by customer key",
        |_, r, _| {
            vec![step(
                "SELECT c.id, o.id, l.line_no, l.qty FROM customers c LEFT JOIN orders o ON o.customer_id = c.id LEFT JOIN order_lines l ON l.order_id = o.id WHERE c.id = ?",
                vec![int(1 + r.below(CUSTOMERS))],
            )]
        }
    );
    pat!(
        "join_range_100",
        "join",
        "100 orders by key range joined to their customers",
        |_, r, _| {
            let lo = 1 + r.below(ORDERS - 100);
            vec![step(
                "SELECT o.id, c.name, o.amount FROM orders o JOIN customers c ON c.id = o.customer_id WHERE o.id BETWEEN ? AND ?",
                vec![int(lo), int(lo + 99)],
            )]
        }
    );
    pat!(
        "top_n_sort",
        "sort",
        "ORDER BY amount DESC with a 10-row limit over 50k orders",
        |d, _, _| {
            vec![step(
                format!(
                    "SELECT id, amount FROM orders ORDER BY amount DESC, id {}",
                    limit(d, 10)
                ),
                vec![],
            )]
        }
    );
    pat!(
        "window_row_number",
        "window",
        "ROW_NUMBER per customer over ~100 orders of 20 customers",
        |_, r, _| {
            let lo = 1 + r.below(CUSTOMERS - 20);
            vec![step(
                "SELECT id, customer_id, amount, ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY amount DESC) FROM orders WHERE customer_id BETWEEN ? AND ?",
                vec![int(lo), int(lo + 19)],
            )]
        }
    );
    pat!(
        "exists_correlated",
        "subquery",
        "customers of one region with a large order (correlated EXISTS)",
        |_, r, _| {
            vec![step(
                "SELECT c.id FROM customers c WHERE c.region = ? AND EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.amount > ?)",
                vec![
                    text(REGIONS[r.below(REGIONS.len() as i64) as usize]),
                    int(9_500),
                ],
            )]
        }
    );
    pat!(
        "scalar_subquery",
        "subquery",
        "20 customers each with a correlated MAX over their orders",
        |_, r, _| {
            let lo = 1 + r.below(CUSTOMERS - 20);
            vec![step(
                "SELECT c.id, (SELECT MAX(o.amount) FROM orders o WHERE o.customer_id = c.id) FROM customers c WHERE c.id BETWEEN ? AND ?",
                vec![int(lo), int(lo + 19)],
            )]
        }
    );
    pat!(
        "scalar_correlated_projection",
        "subquery",
        "20 orders each with a correlated customer expression",
        |_, r, _| {
            let lo = 1 + r.below(ORDERS - 20);
            vec![step(
                "SELECT o.id, (SELECT c.id + 1 FROM customers c WHERE c.id = o.customer_id) FROM orders o WHERE o.id BETWEEN ? AND ?",
                vec![int(lo), int(lo + 19)],
            )]
        }
    );
    pat!(
        "correlated_first_order",
        "subquery",
        "20 customers each with the first order amount",
        |d, r, _| {
            let lo = 1 + r.below(CUSTOMERS - 20);
            let limit = match d {
                Dialect::Oracle => "FETCH FIRST 1 ROW ONLY",
                Dialect::Mysql => "LIMIT 1",
            };
            vec![step(
                format!(
                    "SELECT c.id, (SELECT o.amount FROM orders o WHERE o.customer_id = c.id ORDER BY o.id {limit}) FROM customers c WHERE c.id BETWEEN ? AND ?"
                ),
                vec![int(lo), int(lo + 19)],
            )]
        }
    );
    pat!(
        "lob_read_100k",
        "lob",
        "read one ~100 KB text document",
        |_, r, _| {
            vec![step(
                "SELECT body FROM docs WHERE id = ?",
                vec![int(1 + r.below(DOCS))],
            )]
        }
    );
    pat!(
        "insert_commit",
        "write",
        "insert one event row and commit",
        |_, _, i| {
            let id = 1_000_000 + i as i64;
            vec![
                step(
                    "INSERT INTO events (id, customer_id, kind, amount) VALUES (?, ?, ?, ?)",
                    vec![
                        int(id),
                        int(1 + id % CUSTOMERS),
                        text("click"),
                        int(id % 997),
                    ],
                ),
                commit(),
            ]
        }
    );
    pat!(
        "insert_100_commit",
        "write",
        "insert 100 event rows in one transaction",
        |_, _, i| {
            let base = 10_000_000 + i as i64 * 100;
            let mut steps: Vec<Step> = (0..100)
                .map(|k| {
                    let id = base + k;
                    step(
                        "INSERT INTO events (id, customer_id, kind, amount) VALUES (?, ?, ?, ?)",
                        vec![
                            int(id),
                            int(1 + id % CUSTOMERS),
                            text("view"),
                            int(id % 991),
                        ],
                    )
                })
                .collect();
            steps.push(commit());
            steps
        }
    );
    pat!(
        "update_pk_commit",
        "write",
        "update one customer balance by key and commit",
        |_, r, _| {
            vec![
                step(
                    "UPDATE customers SET balance = balance + 1 WHERE id = ?",
                    vec![int(1 + r.below(CUSTOMERS))],
                ),
                commit(),
            ]
        }
    );
    pat!(
        "update_index_range_commit",
        "write",
        "update the indexed status of one customer's ~5 orders and commit",
        |_, r, i| {
            vec![
                step(
                    "UPDATE orders SET status = ? WHERE customer_id = ?",
                    vec![
                        text(STATUSES[(i % STATUSES.len() as u64) as usize]),
                        int(1 + r.below(CUSTOMERS)),
                    ],
                ),
                commit(),
            ]
        }
    );
    pat!(
        "delete_insert_commit",
        "write",
        "delete and re-insert one event row in one transaction",
        |_, _, i| {
            let id = 50_000_000 + (i % 1000) as i64;
            vec![
                step("DELETE FROM events WHERE id = ?", vec![int(id)]),
                step(
                    "INSERT INTO events (id, customer_id, kind, amount) VALUES (?, ?, ?, ?)",
                    vec![
                        int(id),
                        int(1 + id % CUSTOMERS),
                        text("churn"),
                        int(i as i64 % 89),
                    ],
                ),
                commit(),
            ]
        }
    );
    pat!(
        "upsert_commit",
        "write",
        "upsert one counter row (MERGE / ON DUPLICATE KEY) and commit",
        |d, r, _| {
            let id = 1 + r.below(1_000);
            let sql = match d {
                Dialect::Oracle => {
                    "MERGE INTO counters t USING (SELECT ? AS id FROM DUAL) s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET t.hits = t.hits + 1 WHEN NOT MATCHED THEN INSERT (id, hits) VALUES (s.id, 1)"
                }
                Dialect::Mysql => {
                    "INSERT INTO counters (id, hits) VALUES (?, 1) ON DUPLICATE KEY UPDATE hits = hits + 1"
                }
            };
            vec![step(sql, vec![int(id)]), commit()]
        }
    );
    pat!(
        "lob_write_100k",
        "write",
        "replace one ~100 KB document and commit",
        |_, r, i| {
            let body = doc_body(i as i64 + 7);
            vec![
                step(
                    "UPDATE docs SET body = ? WHERE id = ?",
                    vec![text(body), int(1 + r.below(DOCS))],
                ),
                commit(),
            ]
        }
    );
    p
}

fn doc_body(seed: i64) -> String {
    let unit = format!("document {seed} paragraph text with some words to fill the body. ");
    unit.repeat(DOC_BYTES / unit.len() + 1)[..DOC_BYTES].to_string()
}

fn schema(dialect: Dialect) -> Vec<String> {
    let (int_ty, num_ty, text_ty, ts_ty, lob_ty) = match dialect {
        Dialect::Oracle => (
            "NUMBER(19)",
            "NUMBER(12,2)",
            "VARCHAR2(60)",
            "TIMESTAMP",
            "CLOB",
        ),
        Dialect::Mysql => (
            "BIGINT",
            "DECIMAL(12,2)",
            "VARCHAR(60)",
            "DATETIME(6)",
            "LONGTEXT",
        ),
    };
    vec![
        format!(
            "CREATE TABLE customers (id {int_ty} PRIMARY KEY, name {text_ty} NOT NULL, region {text_ty} NOT NULL, balance {num_ty} NOT NULL)"
        ),
        "CREATE INDEX customers_region ON customers (region)".to_string(),
        format!(
            "CREATE TABLE orders (id {int_ty} PRIMARY KEY, customer_id {int_ty} NOT NULL, status {text_ty} NOT NULL, amount {int_ty} NOT NULL, created {ts_ty} NOT NULL)"
        ),
        "CREATE INDEX orders_customer ON orders (customer_id)".to_string(),
        "CREATE INDEX orders_status_created ON orders (status, created)".to_string(),
        format!(
            "CREATE TABLE order_lines (order_id {int_ty} NOT NULL, line_no {int_ty} NOT NULL, sku {text_ty} NOT NULL, qty {int_ty} NOT NULL, PRIMARY KEY (order_id, line_no))"
        ),
        format!(
            "CREATE TABLE events (id {int_ty} PRIMARY KEY, customer_id {int_ty} NOT NULL, kind {text_ty} NOT NULL, amount {int_ty} NOT NULL)"
        ),
        "CREATE INDEX events_customer ON events (customer_id)".to_string(),
        format!("CREATE TABLE counters (id {int_ty} PRIMARY KEY, hits {int_ty} NOT NULL)"),
        format!("CREATE TABLE docs (id {int_ty} PRIMARY KEY, body {lob_ty})"),
    ]
}

fn timestamp(dialect: Dialect, day: i64, second: i64) -> Value {
    let _ = dialect;
    // 2024-01-01 plus `day` days and `second` seconds, in microseconds.
    Value::Timestamp(1_704_067_200_000_000 + day * 86_400_000_000 + second * 1_000_000)
}

fn load(session: &mut Session, dialect: Dialect, seed: u64) -> Result<BTreeMap<String, i64>> {
    for ddl in schema(dialect) {
        session.execute(&ddl, &[]).with_context(|| ddl.clone())?;
    }
    session.execute("COMMIT", &[])?;
    let mut rng = Rng(seed);
    let batch = |session: &mut Session,
                 rows: i64,
                 sql: &str,
                 row: &mut dyn FnMut(i64) -> Vec<Value>|
     -> Result<()> {
        let prepared = session.prepare(sql).with_context(|| sql.to_string())?;
        // MySQL autocommits each statement; load in explicit transactions.
        if dialect == Dialect::Mysql {
            session.execute("START TRANSACTION", &[])?;
        }
        for id in 1..=rows {
            session.execute_prepared(&prepared, &row(id))?;
            if id % 2_000 == 0 {
                session.execute("COMMIT", &[])?;
                if dialect == Dialect::Mysql {
                    session.execute("START TRANSACTION", &[])?;
                }
            }
        }
        session.execute("COMMIT", &[])?;
        Ok(())
    };
    let mut r1 = Rng(rng.next());
    batch(
        session,
        CUSTOMERS,
        "INSERT INTO customers (id, name, region, balance) VALUES (?, ?, ?, ?)",
        &mut |id| {
            vec![
                int(id),
                text(format!("customer {id:06}")),
                text(REGIONS[r1.below(REGIONS.len() as i64) as usize]),
                int(r1.below(100_000)),
            ]
        },
    )?;
    let mut r2 = Rng(rng.next());
    batch(
        session,
        ORDERS,
        "INSERT INTO orders (id, customer_id, status, amount, created) VALUES (?, ?, ?, ?, ?)",
        &mut |id| {
            vec![
                int(id),
                int(1 + r2.below(CUSTOMERS)),
                text(STATUSES[r2.below(STATUSES.len() as i64) as usize]),
                int(r2.below(10_000)),
                timestamp(dialect, r2.below(365), r2.below(86_400)),
            ]
        },
    )?;
    let mut r3 = Rng(rng.next());
    batch(
        session,
        LINES,
        "INSERT INTO order_lines (order_id, line_no, sku, qty) VALUES (?, ?, ?, ?)",
        &mut |n| {
            vec![
                int(1 + (n - 1) / 2),
                int(1 + (n - 1) % 2),
                text(format!("sku-{:04}", r3.below(1_000))),
                int(1 + r3.below(9)),
            ]
        },
    )?;
    batch(
        session,
        1_000,
        "INSERT INTO counters (id, hits) VALUES (?, ?)",
        &mut |id| vec![int(id), int(0)],
    )?;
    batch(
        session,
        DOCS,
        "INSERT INTO docs (id, body) VALUES (?, ?)",
        &mut |id| vec![int(id), text(doc_body(id))],
    )?;
    let mut sizes = BTreeMap::new();
    for (table, rows) in [
        ("customers", CUSTOMERS),
        ("orders", ORDERS),
        ("order_lines", LINES),
        ("counters", 1_000),
        ("docs", DOCS),
    ] {
        sizes.insert(table.to_string(), rows);
    }
    Ok(sizes)
}

/// Drain a result and fold every value into an order-sensitive checksum.
/// Text and bytes are folded a word at a time, so reading a large value costs
/// the harness little beside the engine; other values fold their `Debug` form.
fn consume(outcome: Outcome) -> Result<(u64, u64)> {
    fn fold(hash: &mut u64, tag: u8, bytes: &[u8]) {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        *hash = (*hash ^ u64::from(tag)).wrapping_mul(PRIME);
        let (words, tail) = bytes.as_chunks::<8>();
        for word in words {
            *hash = (*hash ^ u64::from_le_bytes(*word)).wrapping_mul(PRIME);
        }
        for byte in tail {
            *hash = (*hash ^ u64::from(*byte)).wrapping_mul(PRIME);
        }
    }
    let mut rows = 0u64;
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    if let Outcome::Rows(mut cursor) = outcome {
        while let Some(row) = cursor.next_row()? {
            rows += 1;
            for value in &row.values {
                match value {
                    Value::Null => fold(&mut hash, 0, &[]),
                    Value::Varchar(text) => fold(&mut hash, 1, text.as_bytes()),
                    Value::Bytes(bytes) => fold(&mut hash, 2, bytes),
                    Value::Int64(number) => fold(&mut hash, 3, &number.to_le_bytes()),
                    other => fold(&mut hash, 4, format!("{other:?}").as_bytes()),
                }
            }
        }
    }
    Ok((rows, hash))
}

#[derive(Serialize)]
struct Sample {
    dialect: Dialect,
    mode: Mode,
    pattern: &'static str,
    family: &'static str,
    description: &'static str,
    sql: Vec<String>,
    statements_per_op: usize,
    iters: u64,
    warmup: u64,
    rows_per_op: f64,
    checksum: String,
    latency: Option<Histogram>,
    ops_per_sec: Option<f64>,
    allocs_per_op: Option<f64>,
    bytes_per_op: Option<f64>,
    high_water_bytes: Option<u64>,
    retained_bytes: Option<i64>,
    alloc_threads: Vec<alloc::ThreadAlloc>,
    error: Option<String>,
}

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    kind: &'static str,
    backend: String,
    seed: u64,
    iters: u64,
    warmup: u64,
    allocator: &'static str,
    profile: &'static str,
    source: g07::report::SourceInfo,
    harness: g07::report::HarnessSourceInfo,
    tnswire: g07::report::WireSourceInfo,
    host: g07::report::HostInfo,
    timer_overhead_ns: u64,
    datasets: BTreeMap<String, BTreeMap<String, i64>>,
    load_seconds: BTreeMap<String, f64>,
    samples: Vec<Sample>,
}

struct Args {
    backend: String,
    out: PathBuf,
    iters: u64,
    warmup: u64,
    dialects: Vec<Dialect>,
    modes: Vec<Mode>,
    filter: Option<String>,
    seed: u64,
    profile_seconds: Option<u64>,
    /// Timed-phase budget per pattern; a pattern stops early once spent, so
    /// slow shapes report fewer executions instead of taking hours.
    budget: Duration,
}

fn args() -> Result<Args> {
    let mut a = Args {
        backend: "memory".into(),
        out: PathBuf::new(),
        iters: 2_000,
        warmup: 200,
        dialects: vec![Dialect::Oracle, Dialect::Mysql],
        modes: vec![Mode::Text, Mode::Prepared],
        filter: None,
        seed: 0x5452_4958_4442_2026,
        profile_seconds: None,
        budget: Duration::from_secs(20),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| anyhow!("{flag} needs a value"));
        match flag.as_str() {
            "--backend" => a.backend = value()?,
            "--out" => a.out = PathBuf::from(value()?),
            "--iters" => a.iters = value()?.parse()?,
            "--warmup" => a.warmup = value()?.parse()?,
            "--seed" => a.seed = value()?.parse()?,
            "--budget-seconds" => a.budget = Duration::from_secs(value()?.parse()?),
            "--filter" => a.filter = Some(value()?),
            "--loop-forever-for-profiler" => a.profile_seconds = Some(value()?.parse()?),
            "--dialect" => {
                a.dialects = match value()?.as_str() {
                    "both" => vec![Dialect::Oracle, Dialect::Mysql],
                    "oracle" => vec![Dialect::Oracle],
                    "mysql" => vec![Dialect::Mysql],
                    other => bail!("unknown dialect {other}"),
                }
            }
            "--mode" => {
                a.modes = match value()?.as_str() {
                    "both" => vec![Mode::Text, Mode::Prepared],
                    "text" => vec![Mode::Text],
                    "prepared" => vec![Mode::Prepared],
                    other => bail!("unknown mode {other}"),
                }
            }
            other => bail!("unknown argument {other}"),
        }
    }
    if !matches!(a.backend.as_str(), "memory" | "file") {
        bail!("--backend is memory or file");
    }
    if a.profile_seconds.is_none() {
        if a.out.as_os_str().is_empty() {
            bail!("--out <new json path> is required");
        }
        if a.out.exists() {
            bail!("refusing to overwrite {}", a.out.display());
        }
    }
    Ok(a)
}

fn open(backend: &str, dir: &tempfile::TempDir, dialect: Dialect) -> Result<Engine> {
    Ok(match backend {
        "memory" => Engine::in_memory()?,
        _ => Engine::open(dir.path().join(format!("{dialect:?}.redb")))?,
    })
}

fn run_pattern(
    session: &mut Session,
    dialect: Dialect,
    mode: Mode,
    pattern: &Pattern,
    a: &Args,
    deadline: Option<Instant>,
    op_base: u64,
) -> Sample {
    let mut sample = Sample {
        dialect,
        mode,
        pattern: pattern.name,
        family: pattern.family,
        description: pattern.description,
        sql: Vec::new(),
        statements_per_op: 0,
        iters: a.iters,
        warmup: a.warmup,
        rows_per_op: 0.0,
        checksum: String::new(),
        latency: None,
        ops_per_sec: None,
        allocs_per_op: None,
        bytes_per_op: None,
        high_water_bytes: None,
        retained_bytes: None,
        alloc_threads: Vec::new(),
        error: None,
    };
    // Parameters are generated before timing, from a per-pattern seed.
    let mut rng = Rng(a.seed ^ fnv(pattern.name));
    let total = a.warmup + a.iters;
    let ops: Vec<Vec<Step>> = (0..total)
        .map(|i| {
            let mut steps = (pattern.steps)(dialect, &mut rng, op_base + i);
            // MySQL autocommits each statement; a write pattern is one
            // transaction, so it opens one explicitly as an application would.
            if dialect == Dialect::Mysql && steps.last().is_some_and(|s| s.sql == "COMMIT") {
                steps.insert(0, step("START TRANSACTION", vec![]));
            }
            steps
        })
        .collect();
    let mut seen = Vec::new();
    for s in &ops[0] {
        if !seen.contains(&s.sql) {
            seen.push(s.sql.clone());
        }
    }
    sample.sql = seen;
    sample.statements_per_op = ops[0].len();
    let mut prepared = BTreeMap::new();
    if mode == Mode::Prepared {
        for sql in &sample.sql {
            if sql == "COMMIT" || sql == "START TRANSACTION" {
                continue;
            }
            match session.prepare(sql) {
                Ok(statement) => {
                    prepared.insert(sql.clone(), statement);
                }
                Err(error) => {
                    sample.error = Some(format!("prepare: {error}"));
                    return sample;
                }
            }
        }
    }
    let execute = |session: &mut Session, op: &[Step]| -> Result<(u64, u64)> {
        let mut rows = 0;
        let mut hash = 0;
        for s in op {
            let outcome = match prepared.get(&s.sql) {
                Some(statement) => session.execute_prepared(statement, &s.binds)?.outcome,
                None => session.execute(&s.sql, &s.binds)?.outcome,
            };
            let (r, h) = consume(outcome)?;
            rows += r;
            hash ^= h.rotate_left((rows % 61) as u32);
        }
        Ok((rows, hash))
    };
    for op in &ops[..a.warmup as usize] {
        if let Err(error) = execute(session, op) {
            sample.error = Some(format!("warmup: {error}"));
            let _ = session.execute("ROLLBACK", &[]);
            return sample;
        }
    }
    if let Some(deadline) = deadline {
        // Profiler mode: repeat the timed operations until the deadline.
        let mut i = 0usize;
        while Instant::now() < deadline {
            let op = &ops[a.warmup as usize + i % a.iters as usize];
            if let Err(error) = execute(session, op) {
                sample.error = Some(error.to_string());
                let _ = session.execute("ROLLBACK", &[]);
                return sample;
            }
            i += 1;
        }
        sample.iters = i as u64;
        return sample;
    }
    let mut latencies = Vec::with_capacity(a.iters as usize);
    let mut rows_total = 0u64;
    let mut checksum = 0u64;
    alloc::begin_scope();
    let started = Instant::now();
    let mut done = 0u64;
    for op in &ops[a.warmup as usize..] {
        if started.elapsed() > a.budget && done >= 20 {
            break;
        }
        done += 1;
        let t = Instant::now();
        let result = execute(session, op);
        latencies.push(t.elapsed().as_nanos() as u64);
        match result {
            Ok((rows, hash)) => {
                rows_total += rows;
                checksum = checksum.rotate_left(7) ^ hash;
            }
            Err(error) => {
                alloc::end_scope();
                sample.error = Some(error.to_string());
                let _ = session.execute("ROLLBACK", &[]);
                return sample;
            }
        }
    }
    let elapsed = started.elapsed();
    let allocs = alloc::end_scope();
    sample.iters = done;
    let n = done as f64;
    sample.rows_per_op = rows_total as f64 / n;
    sample.checksum = format!("{checksum:016x}");
    sample.ops_per_sec = Some(n / elapsed.as_secs_f64());
    sample.latency = Some(Histogram::from_ns(latencies));
    if let Some(report) = allocs {
        sample.allocs_per_op = Some(report.allocs as f64 / n);
        sample.bytes_per_op = Some(report.bytes as f64 / n);
        sample.high_water_bytes = Some(report.high_water);
        sample.retained_bytes = Some(report.retained);
        sample.alloc_threads = report.threads;
    }
    sample
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn main() -> Result<()> {
    let a = args()?;
    #[cfg(feature = "dhat-heap")]
    if a.dialects.len() != 1 {
        bail!("a dhat-heap build profiles one dialect per run: pass --dialect oracle or mysql");
    }
    let dir = tempfile::tempdir()?;
    let mut datasets = BTreeMap::new();
    let mut load_seconds = BTreeMap::new();
    let mut samples = Vec::new();
    let all = patterns();
    let selected: Vec<&Pattern> = all
        .iter()
        .filter(|p| {
            a.filter
                .as_ref()
                .is_none_or(|f| p.name.contains(f.as_str()))
        })
        .collect();
    for &dialect in &a.dialects {
        let engine = open(&a.backend, &dir, dialect)?;
        let config = match dialect {
            Dialect::Oracle => SessionConfig::oracle(),
            Dialect::Mysql => SessionConfig::mysql(),
        };
        let mut session = engine.session(config);
        let started = Instant::now();
        let sizes = load(&mut session, dialect, a.seed)?;
        load_seconds.insert(
            format!("{dialect:?}").to_lowercase(),
            started.elapsed().as_secs_f64(),
        );
        datasets.insert(format!("{dialect:?}").to_lowercase(), sizes);
        eprintln!(
            "[{dialect:?}] loaded in {:.1}s",
            started.elapsed().as_secs_f64()
        );
        // Profile allocation sites from here, so the dataset load is left out;
        // dhat writes dhat-heap.json in the working directory when this drops.
        #[cfg(feature = "dhat-heap")]
        let _profiler = dhat::Profiler::new_heap();
        for &mode in &a.modes {
            for pattern in &selected {
                let deadline = a
                    .profile_seconds
                    .map(|s| Instant::now() + Duration::from_secs(s));
                // Each mode writes its own key range, so inserts never collide.
                let op_base = if mode == Mode::Text { 0 } else { 100_000_000 };
                let sample =
                    run_pattern(&mut session, dialect, mode, pattern, &a, deadline, op_base);
                match (&sample.error, &sample.latency) {
                    (Some(error), _) => {
                        eprintln!("[{dialect:?} {mode:?}] {:<26} ERROR {error}", pattern.name)
                    }
                    (None, Some(h)) => eprintln!(
                        "[{dialect:?} {mode:?}] {:<26} p50 {:>9} ns  p99 {:>9} ns  allocs/op {:>9.0}",
                        pattern.name,
                        h.p50_ns,
                        h.p99_ns,
                        sample.allocs_per_op.unwrap_or(f64::NAN)
                    ),
                    (None, None) => eprintln!(
                        "[{dialect:?} {mode:?}] {:<26} profiled {} ops",
                        pattern.name, sample.iters
                    ),
                }
                samples.push(sample);
            }
        }
    }
    if a.profile_seconds.is_some() {
        return Ok(());
    }
    let report = Report {
        schema_version: 1,
        kind: "trixdb.campaign3.query-patterns",
        backend: a.backend.clone(),
        seed: a.seed,
        iters: a.iters,
        warmup: a.warmup,
        allocator: alloc::inner_name(),
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        source: manifest::source(),
        harness: manifest::harness(),
        tnswire: manifest::tnswire(),
        host: manifest::host(),
        timer_overhead_ns: manifest::timer_overhead_ns(),
        datasets,
        load_seconds,
        samples,
    };
    let json = serde_json::to_vec_pretty(&report)?;
    std::fs::write(&a.out, json).with_context(|| a.out.display().to_string())?;
    eprintln!("wrote {}", a.out.display());
    Ok(())
}
