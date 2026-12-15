//! Release-mode profiler for TrixDB hot paths (phase timings, storage/join
//! sub-phase timers via `join-profile`, execution counters, and exact heap
//! allocation counts per operation) across `trixdb-memory` and `trixdb-file`.
//!
//! Run:
//!   cargo run --release --manifest-path bench/Cargo.toml --features join-profile --bin profile_hotpaths

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use trixdb_core::Value;
use trixdb_sql::{
    Engine, EngineOptions, Outcome, Session, SessionConfig,
    prepared::Prepared,
    session::{reset_stmt_section_times, stmt_section_times},
};
use trixdb_storage::{RedbDurability, profile};

// ---------- Exact allocation counter (disabled during wall timing) ----------

static ALLOC_ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static REALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

struct CountingAlloc;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ALLOC_ACTIVE.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if ALLOC_ACTIVE.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ALLOC_ACTIVE.load(Ordering::Relaxed) {
            REALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            if new_size > layout.size() {
                ALLOC_BYTES.fetch_add((new_size - layout.size()) as u64, Ordering::Relaxed);
            }
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn reset_alloc() {
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    REALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
}

// ---------- Deterministic seed matching sqlite_vs_trixdb.rs ----------

const SEED: u64 = 0x5452_4958_4442_2026;
const CUSTOMERS: i64 = 2_000;
const ORDERING_CUSTOMERS: u64 = 1_800;
const ORDERS: i64 = 10_000;
const WIDE: i64 = 10_000;
const T0: i64 = 1_700_000_000;
const TIERS: [&str; 4] = ["BRONZE", "SILVER", "GOLD", "PLATINUM"];

const SCHEMA: [&str; 6] = [
    "CREATE TABLE customers (id INTEGER PRIMARY KEY, name VARCHAR2(40) NOT NULL, \
     email VARCHAR2(60) NOT NULL, tier VARCHAR2(10) NOT NULL, active INTEGER NOT NULL, \
     credit_limit INTEGER NOT NULL)",
    "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL, \
     status VARCHAR2(12) NOT NULL, total INTEGER NOT NULL, created_at INTEGER NOT NULL, \
     note VARCHAR2(80) NOT NULL)",
    "CREATE TABLE wide_12col (id INTEGER PRIMARY KEY, code VARCHAR2(20) NOT NULL, \
     qty INTEGER NOT NULL, price INTEGER NOT NULL, label VARCHAR2(30) NOT NULL, \
     category VARCHAR2(20) NOT NULL, amount INTEGER NOT NULL, flag INTEGER NOT NULL, \
     total INTEGER NOT NULL, note VARCHAR2(80) NOT NULL, owner VARCHAR2(20) NOT NULL, \
     updated_at INTEGER NOT NULL)",
    "CREATE UNIQUE INDEX idx_customers_email ON customers (email)",
    "CREATE INDEX idx_orders_customer ON orders (customer_id)",
    "CREATE INDEX idx_orders_created ON orders (created_at)",
];

const INSERT_ORDER: &str = "INSERT INTO orders (id, customer_id, status, total, created_at, note) \
     VALUES (:1, :2, :3, :4, :5, :6)";

struct Rng(u64);
impl Rng {
    fn new(parts: &[u64]) -> Self {
        let mut rng = Rng(SEED);
        for &part in parts {
            rng.0 ^= part.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            rng.next();
        }
        rng
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
}

fn int(v: i64) -> Value {
    Value::Int64(v)
}

fn text(v: impl Into<String>) -> Value {
    Value::Varchar(v.into())
}

fn status(roll: u64) -> &'static str {
    match roll % 10 {
        0..=4 => "PAID",
        5..=6 => "OPEN",
        7..=8 => "SHIPPED",
        _ => "CANCELLED",
    }
}

fn order_row(id: i64, created_at: i64, total: i64, rng: &mut Rng) -> Vec<Value> {
    vec![
        int(id),
        int(1 + rng.below(ORDERING_CUSTOMERS) as i64),
        text(status(rng.next())),
        int(total),
        int(created_at),
        text(format!("order note {id} ref-{:08x}", rng.next() as u32)),
    ]
}

fn new_orders(first: i64, count: usize, rng: &mut Rng) -> Vec<Vec<Value>> {
    (first..first + count as i64)
        .map(|id| {
            let total = rng.range(100, 1_000_000);
            order_row(id, T0 + id * 60, total, rng)
        })
        .collect()
}

fn trix_err(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{e}")
}

fn seed_engine(engine: &Engine) -> Result<Session> {
    let mut session = engine.session(SessionConfig {
        autocommit: true,
        ..SessionConfig::oracle()
    });
    for sql in SCHEMA {
        session.execute(sql, &[]).map_err(trix_err)?;
    }
    let mut rng = Rng::new(&[1]);
    let customers: Vec<Vec<Value>> = (1..=CUSTOMERS)
        .map(|id| {
            vec![
                int(id),
                text(format!("customer-{id:05}")),
                text(format!("user{id}@example.test")),
                text(TIERS[rng.below(4) as usize]),
                int(i64::from(rng.below(5) != 0)),
                int(rng.range(1_000, 900_000)),
            ]
        })
        .collect();
    let orders: Vec<Vec<Value>> = (1..=ORDERS)
        .map(|id| {
            let total = (id * 7919 % ORDERS) * 97 + 100;
            let created_at = T0 + (id * 6173 % ORDERS) * 60;
            order_row(id, created_at, total, &mut rng)
        })
        .collect();
    let wide: Vec<Vec<Value>> = (1..=WIDE)
        .map(|id| {
            vec![
                int(id),
                text(format!("SKU-{:06}", rng.below(1_000_000))),
                int(rng.range(1, 100)),
                int(rng.range(1, 100_000)),
                text(format!("item label {id}")),
                text(format!("cat-{}", rng.below(20))),
                int(rng.range(0, 9_999)),
                int(rng.below(2) as i64),
                int(rng.range(100, 1_000_000)),
                text(format!("wide row note {id} {:08x}", rng.next() as u32)),
                text(format!("owner-{}", rng.below(50))),
                int(T0 + id),
            ]
        })
        .collect();

    let p_c = session
        .prepare("INSERT INTO customers VALUES (:1, :2, :3, :4, :5, :6)")
        .map_err(trix_err)?;
    session.execute_many(&p_c, &customers).map_err(trix_err)?;
    let p_o = session.prepare(INSERT_ORDER).map_err(trix_err)?;
    session.execute_many(&p_o, &orders).map_err(trix_err)?;
    let p_w = session
        .prepare("INSERT INTO wide_12col VALUES (:1, :2, :3, :4, :5, :6, :7, :8, :9, :10, :11, :12)")
        .map_err(trix_err)?;
    session.execute_many(&p_w, &wide).map_err(trix_err)?;
    Ok(session)
}

#[derive(Clone)]
enum CallOp {
    QueryPrepared(&'static str, Vec<Value>),
    QueryText(String, Vec<Value>),
    ExecPrepared(&'static str, Vec<Value>),
    BatchPrepared(&'static str, Vec<Vec<Value>>),
}

fn run_op(
    session: &mut Session,
    prepared: &mut HashMap<&'static str, Prepared>,
    op: &CallOp,
) -> Result<usize> {
    match op {
        CallOp::QueryPrepared(sql, binds) => {
            if !prepared.contains_key(sql) {
                prepared.insert(sql, session.prepare(sql).map_err(trix_err)?);
            }
            let stmt = &prepared[sql];
            let Outcome::Rows(mut cursor) = session.execute_prepared(stmt, binds).map_err(trix_err)?.outcome else {
                anyhow::bail!("expected rows");
            };
            let mut rows = 0usize;
            while cursor.next_row().map_err(trix_err)?.is_some() {
                rows += 1;
            }
            Ok(rows)
        }
        CallOp::QueryText(sql, binds) => {
            let mut cursor = session.query(sql, binds).map_err(trix_err)?;
            let mut rows = 0usize;
            while cursor.next_row().map_err(trix_err)?.is_some() {
                rows += 1;
            }
            Ok(rows)
        }
        CallOp::ExecPrepared(sql, binds) => {
            if !prepared.contains_key(sql) {
                prepared.insert(sql, session.prepare(sql).map_err(trix_err)?);
            }
            let stmt = &prepared[sql];
            let Outcome::Mutation(m) = session.execute_prepared(stmt, binds).map_err(trix_err)?.outcome else {
                anyhow::bail!("expected mutation");
            };
            Ok(m.affected as usize)
        }
        CallOp::BatchPrepared(sql, rows) => {
            if !prepared.contains_key(sql) {
                prepared.insert(sql, session.prepare(sql).map_err(trix_err)?);
            }
            let stmt = &prepared[sql];
            let m = session.execute_many(stmt, rows).map_err(trix_err)?;
            Ok(m.affected as usize)
        }
    }
}

struct Case {
    name: &'static str,
    warmup: usize,
    iters: usize,
    ops: Vec<CallOp>,
}

fn build_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let pk_sql = "SELECT customer_id, total, status FROM orders WHERE id = :1";

    // 1. point_pk_prepared
    {
        let mut rng = Rng::new(&[10]);
        let ops = (0..1100)
            .map(|_| CallOp::QueryPrepared(pk_sql, vec![int(rng.range(1, ORDERS))]))
            .collect();
        cases.push(Case {
            name: "point_pk_prepared",
            warmup: 100,
            iters: 1000,
            ops,
        });
    }

    // 2. point_pk_literal_text
    {
        let mut rng = Rng::new(&[11]);
        let ops = (0..1100)
            .map(|_| {
                CallOp::QueryText(
                    format!("SELECT customer_id, total, status FROM orders WHERE id = {}", rng.range(1, ORDERS)),
                    Vec::new(),
                )
            })
            .collect();
        cases.push(Case {
            name: "point_pk_literal_text",
            warmup: 100,
            iters: 1000,
            ops,
        });
    }

    // 3. secondary_unique_lookup
    {
        let sql = "SELECT id, name, tier, credit_limit FROM customers WHERE email = :1";
        let mut rng = Rng::new(&[12]);
        let ops = (0..1100)
            .map(|_| CallOp::QueryPrepared(sql, vec![text(format!("user{}@example.test", rng.range(1, CUSTOMERS)))]))
            .collect();
        cases.push(Case {
            name: "secondary_unique_lookup",
            warmup: 100,
            iters: 1000,
            ops,
        });
    }

    // 4. secondary_multi_lookup
    {
        let sql = "SELECT id, total, status, note FROM orders WHERE customer_id = :1";
        let mut rng = Rng::new(&[13]);
        let ops = (0..330)
            .map(|_| CallOp::QueryPrepared(sql, vec![int(rng.range(1, ORDERING_CUSTOMERS as i64))]))
            .collect();
        cases.push(Case {
            name: "secondary_multi_lookup",
            warmup: 30,
            iters: 300,
            ops,
        });
    }

    // 5. topk_range_filter
    {
        let sql = "SELECT id, customer_id, total, status FROM orders WHERE created_at >= :1 \
             AND status = 'PAID' ORDER BY created_at DESC FETCH FIRST 25 ROWS ONLY";
        let mut rng = Rng::new(&[14]);
        let ops = (0..110)
            .map(|_| CallOp::QueryPrepared(sql, vec![int(T0 + rng.range(0, ORDERS / 2) * 60)]))
            .collect();
        cases.push(Case {
            name: "topk_range_filter",
            warmup: 10,
            iters: 100,
            ops,
        });
    }

    // 6. wide_projected_scan
    {
        let sql = "SELECT id, total, note FROM wide_12col WHERE amount > :1 AND flag = 1";
        let mut rng = Rng::new(&[15]);
        let ops = (0..24)
            .map(|_| CallOp::QueryPrepared(sql, vec![int(rng.range(8_800, 9_200))]))
            .collect();
        cases.push(Case {
            name: "wide_projected_scan",
            warmup: 4,
            iters: 20,
            ops,
        });
    }

    // 7. join_selective_topk
    {
        let sql = "SELECT o.id, o.total, c.name, c.tier FROM orders o JOIN customers c \
             ON o.customer_id = c.id WHERE o.status = 'OPEN' AND c.tier = :1 \
             ORDER BY o.id FETCH FIRST 50 ROWS ONLY";
        let mut rng = Rng::new(&[16]);
        let ops = (0..24)
            .map(|_| CallOp::QueryPrepared(sql, vec![text(TIERS[rng.below(4) as usize])]))
            .collect();
        cases.push(Case {
            name: "join_selective_topk",
            warmup: 4,
            iters: 20,
            ops,
        });
    }

    // 8. join_10k_x_2k
    {
        let sql = "SELECT o.id, o.total, o.status, c.name, c.tier, c.credit_limit FROM orders o \
             JOIN customers c ON o.customer_id = c.id \
             WHERE o.total > c.credit_limit AND c.active = :1";
        let ops = (0..13)
            .map(|_| CallOp::QueryPrepared(sql, vec![int(1)]))
            .collect();
        cases.push(Case {
            name: "join_10k_x_2k",
            warmup: 3,
            iters: 10,
            ops,
        });
    }

    // 9. report_leftjoin_groupby_having
    {
        let sql = "SELECT c.tier, COUNT(*), SUM(o.total), AVG(o.total) FROM customers c \
             LEFT JOIN orders o ON o.customer_id = c.id WHERE c.active = 1 \
             GROUP BY c.tier HAVING SUM(o.total) > 1000 ORDER BY c.tier";
        let ops = (0..13)
            .map(|_| CallOp::QueryPrepared(sql, Vec::new()))
            .collect();
        cases.push(Case {
            name: "report_leftjoin_groupby_having",
            warmup: 3,
            iters: 10,
            ops,
        });
    }

    // 10. update_nonindexed
    {
        let sql = "UPDATE orders SET total = :1 WHERE id = :2";
        let mut rng = Rng::new(&[17]);
        let ops = (0..110)
            .map(|_| CallOp::ExecPrepared(sql, vec![int(rng.range(100, 1_000_000)), int(rng.range(1, ORDERS))]))
            .collect();
        cases.push(Case {
            name: "update_nonindexed",
            warmup: 10,
            iters: 100,
            ops,
        });
    }

    // 11. update_indexed
    {
        let sql = "UPDATE orders SET customer_id = :1 WHERE id = :2";
        let mut rng = Rng::new(&[18]);
        let ops = (0..110)
            .map(|_| {
                CallOp::ExecPrepared(
                    sql,
                    vec![int(rng.range(1, ORDERING_CUSTOMERS as i64)), int(rng.range(1, ORDERS))],
                )
            })
            .collect();
        cases.push(Case {
            name: "update_indexed",
            warmup: 10,
            iters: 100,
            ops,
        });
    }

    // 12. insert_batch_1000
    {
        let mut rng = Rng::new(&[19]);
        let ops = (0..8)
            .map(|k| {
                let rows = new_orders(2_000_000 + k * 1000, 1000, &mut rng);
                CallOp::BatchPrepared(INSERT_ORDER, rows)
            })
            .collect();
        cases.push(Case {
            name: "insert_batch_1000",
            warmup: 2,
            iters: 6,
            ops,
        });
    }

    // 13. delete_indexed_range
    {
        let sql = "DELETE FROM orders WHERE created_at >= :1 AND created_at < :2";
        let ops = (0..22)
            .map(|k| {
                let lo = T0 + (k as i64) * 20 * 60;
                CallOp::ExecPrepared(sql, vec![int(lo), int(lo + 20 * 60)])
            })
            .collect();
        cases.push(Case {
            name: "delete_indexed_range",
            warmup: 2,
            iters: 20,
            ops,
        });
    }

    cases
}

fn phase_label(p: profile::Phase) -> &'static str {
    match p {
        profile::Phase::OuterPull => "OuterPull",
        profile::Phase::Grouping => "Grouping",
        profile::Phase::ProbeSetup => "ProbeSetup",
        profile::Phase::ProbeNext => "ProbeNext",
        profile::Phase::KeyCheck => "KeyCheck",
        profile::Phase::BaseGet => "BaseGet",
        profile::Phase::KeyDecode => "KeyDecode",
        profile::Phase::TableHandle => "TableHandle",
        profile::Phase::RangeSetup => "RangeSetup",
        profile::Phase::Visit => "Visit",
        profile::Phase::Visitor => "Visitor",
    }
}

fn profile_backend(label: &str, engine: &Engine, cases: &[Case]) -> Result<()> {
    let mut session = seed_engine(engine)?;
    let mut prepared = HashMap::new();

    println!("\n==================== {label} ====================");
    for case in cases {
        let mut idx = 0usize;
        for _ in 0..case.warmup {
            let _ = run_op(&mut session, &mut prepared, &case.ops[idx])?;
            idx += 1;
        }

        // Timed run + phase breakdown (allocator instrumentation OFF).
        reset_stmt_section_times();
        let _ = profile::take();
        let stats_before = session.plan_stats();

        let t0 = Instant::now();
        let mut total_rows = 0usize;
        for i in 0..case.iters {
            let op_idx = idx + (i % (case.ops.len() - idx));
            total_rows += run_op(&mut session, &mut prepared, &case.ops[op_idx])?;
        }
        let elapsed_ns = t0.elapsed().as_nanos() as u64;
        let sec = stmt_section_times();
        let extra = [0u64; 16]; // fine-grained interior sections removed in G08.B
        let prof = profile::take();
        let stats_after = session.plan_stats();

        // Allocation count run (on same slice for read cases; remaining slice or mod for write).
        reset_alloc();
        ALLOC_ACTIVE.store(true, Ordering::SeqCst);
        for i in 0..case.iters.min(50) {
            let op_idx = if case.name.starts_with("insert_") {
                // avoid duplicate PK in alloc check: shift batch ids past 5_000_000
                i % idx.max(1)
            } else {
                idx + (i % (case.ops.len() - idx))
            };
            if case.name == "insert_batch_1000" {
                // Build a clean non-conflicting batch outside ALLOC_ACTIVE? Skip insert_batch alloc pass or build fresh:
                break;
            }
            let _ = run_op(&mut session, &mut prepared, &case.ops[op_idx])?;
        }
        if case.name == "insert_batch_1000" {
            ALLOC_ACTIVE.store(false, Ordering::SeqCst);
            let mut rng = Rng::new(&[99]);
            let fresh = new_orders(9_000_000, 1000, &mut rng);
            let op = CallOp::BatchPrepared(INSERT_ORDER, fresh);
            reset_alloc();
            ALLOC_ACTIVE.store(true, Ordering::SeqCst);
            let _ = run_op(&mut session, &mut prepared, &op)?;
            ALLOC_ACTIVE.store(false, Ordering::SeqCst);
            let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
            let reallocs = REALLOC_COUNT.load(Ordering::SeqCst);
            let bytes = ALLOC_BYTES.load(Ordering::SeqCst);
            print_report(
                case,
                total_rows,
                elapsed_ns,
                &sec,
                &extra,
                &prof,
                &stats_before,
                &stats_after,
                allocs,
                reallocs,
                bytes,
                1,
            );
            continue;
        }
        ALLOC_ACTIVE.store(false, Ordering::SeqCst);
        let alloc_iters = case.iters.min(50) as u64;
        let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
        let reallocs = REALLOC_COUNT.load(Ordering::SeqCst);
        let bytes = ALLOC_BYTES.load(Ordering::SeqCst);

        print_report(
            case,
            total_rows,
            elapsed_ns,
            &sec,
            &extra,
            &prof,
            &stats_before,
            &stats_after,
            allocs,
            reallocs,
            bytes,
            alloc_iters,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn print_report(
    case: &Case,
    total_rows: usize,
    elapsed_ns: u64,
    sec: &trixdb_sql::session::StmtSectionTimes,
    extra: &[u64; 16],
    prof: &[(profile::Phase, u64, u64)],
    sb: &trixdb_sql::PlanStatsSnapshot,
    sa: &trixdb_sql::PlanStatsSnapshot,
    allocs: u64,
    reallocs: u64,
    bytes: u64,
    alloc_iters: u64,
) {
    let n = case.iters as f64;
    let total_us = (elapsed_ns as f64 / 1000.0) / n;
    let entry_us = (sec.entry_nanos as f64 / 1000.0) / n;
    let exec_us = (sec.exec_nanos as f64 / 1000.0) / n;
    let close_us = (sec.close_nanos as f64 / 1000.0) / n;
    let cursor_pull_us = (total_us - exec_us - close_us).max(0.0);
    let rows_per_op = total_rows as f64 / n;

    println!(
        "\n--- {:<30} ({:.1} rows/op, {:.2} us/op total) ---",
        case.name, rows_per_op, total_us
    );
    println!(
        "  sections/op : entry={:.2} us | exec={:.2} us | close={:.2} us | cursor_or_post={:.2} us",
        entry_us, exec_us, close_us, cursor_pull_us
    );
    println!(
        "  allocs/op   : {:.1} allocs, {:.1} reallocs, {:.0} bytes ({} sample ops)",
        allocs as f64 / alloc_iters as f64,
        reallocs as f64 / alloc_iters as f64,
        bytes as f64 / alloc_iters as f64,
        alloc_iters
    );
    let simple = sa.simple_selects - sb.simple_selects;
    let generic = sa.generic_selects - sb.generic_selects;
    let point = sa.point_scans - sb.point_scans;
    let idx = sa.index_scans - sb.index_scans;
    let cov = sa.covering_index_scans - sb.covering_index_scans;
    let full = sa.full_scans - sb.full_scans;
    let jlook = sa.join_lookup_scans - sb.join_lookup_scans;
    let proj_dec = sa.projected_row_decodes - sb.projected_row_decodes;
    let full_dec = sa.full_row_decodes - sb.full_row_decodes;
    let visits = sa.scan_visit_calls - sb.scan_visit_calls;
    println!(
        "  counters/{}ops: simple={} generic={} | point={} idx={} cov={} full={} jlook={} | proj_dec={} full_dec={} visits={}",
        case.iters, simple, generic, point, idx, cov, full, jlook, proj_dec, full_dec, visits
    );

    let extra_nonzero: Vec<String> = extra
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > 0)
        .map(|(i, v)| format!("e{i}={:.2}us", (*v as f64 / 1000.0) / n))
        .collect();
    if !extra_nonzero.is_empty() {
        println!("  simple/scan extra/op: {}", extra_nonzero.join(" "));
    }

    let prof_nonzero: Vec<String> = prof
        .iter()
        .filter(|(_, ns, calls)| *calls > 0 && *ns > 0)
        .map(|(p, ns, calls)| {
            format!(
                "{}={:.2}us({:.1}/op)",
                phase_label(*p),
                (*ns as f64 / 1000.0) / n,
                *calls as f64 / n
            )
        })
        .collect();
    if !prof_nonzero.is_empty() {
        println!("  profile::take/op    : {}", prof_nonzero.join(" | "));
    }
}

fn main() -> Result<()> {
    let cases = build_cases();

    let mem = Engine::in_memory().map_err(trix_err)?;
    profile_backend("TRIXDB-MEMORY (InMemoryKv)", &mem, &cases)
        .context("profile memory")?;

    let dir = tempfile::tempdir()?;
    let file_opts = EngineOptions {
        redb_durability: RedbDurability::Immediate,
        ..EngineOptions::default()
    };
    let file = Engine::open_with_options(dir.path().join("prof.redb"), file_opts)
        .map_err(trix_err)?;
    profile_backend("TRIXDB-FILE (redb Immediate)", &file, &cases)
        .context("profile file")?;

    Ok(())
}
