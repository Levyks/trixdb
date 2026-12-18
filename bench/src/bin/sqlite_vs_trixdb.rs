//! TrixDB vs bundled SQLite in four configurations (ROADMAP.md#performance).
//!
//!   trixdb-memory  `Engine::in_memory()`
//!   trixdb-file    `Engine::open_with_options`, `RedbDurability::Immediate`
//!   sqlite-memory  `:memory:`
//!   sqlite-file    `journal_mode=WAL`, `synchronous=FULL`
//!
//! All four get the same schema, indexes, rows and bind values (fixed seed).
//! Every read result is materialized into owned values inside the timed
//! region and then, outside it, compared value by value against
//! sqlite-memory: in order when the query orders, as a sorted multiset
//! otherwise. After every write workload the full table and index-driven
//! probes must be equal in all four. A statement one engine cannot run is
//! reported as FAILED; a differing result is reported as MISMATCH; either
//! makes the process exit non-zero.
//!
//! ```text
//! python -B review/roadmap/check.py bench 900 run --release --bin sqlite_vs_trixdb -- [--quick] [--filter NAME[,NAME]] [--out PATH] [--list]
//! ```
//!
//! `--filter` selects workloads whose name contains any of the given
//! substrings. JSON goes to `--out` (default `bench/sqlite_vs_trixdb.json`)
//! and the markdown report to the same path with an `.md` extension.
//!
//! Reported times are microseconds per operation. One sample is a block of
//! `ops_per_sample` operations on one engine; percentiles are over samples.
//! The engine order is reversed on every other sample. For `mixed_80_20_*`
//! a sample is the wall time of all threads finishing a fixed set of
//! operations, divided by the number of operations.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};
use trixdb_sql::EngineExt as _;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::Connection;
use rusqlite::types::{ToSql, ToSqlOutput, Value as LiteValue, ValueRef};
use serde_json::json;
use trixdb_core::{Row, Value};
use trixdb_sql::{
    Engine, EngineOptions, IsolationLevel, Outcome, Prepared, Session, SessionConfig,
};
use trixdb_storage::RedbDurability;

const SEED: u64 = 0x5452_4958_4442_2026;
const CUSTOMERS: i64 = 2_000;
/// Customers above this id never receive orders (exercises LEFT JOIN/EXISTS).
const ORDERING_CUSTOMERS: u64 = 1_800;
const ORDERS: i64 = 10_000;
const WIDE: i64 = 10_000;
const T0: i64 = 1_700_000_000;
const NAMES: [&str; 4] = [
    "trixdb-memory",
    "trixdb-file",
    "sqlite-memory",
    "sqlite-file",
];
const REFERENCE: usize = 2;

// ---------- deterministic randomness ----------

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
    /// Uniform in `lo..=hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
}

// ---------- statements, operations, results ----------

/// One statement in both placeholder/limit spellings. Only `:n` -> `?n` and
/// `FETCH FIRST n ROWS ONLY` -> `LIMIT n` differ.
#[derive(Clone)]
struct Stmt {
    trix: Arc<str>,
    lite: Arc<str>,
}

impl Stmt {
    fn new(trix: &str) -> Self {
        let mut lite = trix.replace(':', "?");
        if let Some(at) = lite.find("FETCH FIRST ") {
            let tail = &lite[at + "FETCH FIRST ".len()..];
            let n: String = tail.chars().take_while(char::is_ascii_digit).collect();
            let old = format!("FETCH FIRST {n} ROWS ONLY");
            lite = lite.replace(&old, &format!("LIMIT {n}"));
        }
        Stmt {
            trix: trix.into(),
            lite: lite.into(),
        }
    }
}

enum Op {
    Query(Stmt, Vec<Value>),
    Exec(Stmt, Vec<Value>),
    Batch(Stmt, Vec<Vec<Value>>),
}

/// How a statement is submitted.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Trix: explicit `Prepared` handle. SQLite: cached prepared statement.
    Prepared,
    /// Same SQL text with binds each call through the engine's own text API
    /// (trix `execute`, SQLite `prepare_cached`).
    Text,
    /// Distinct SQL text with inlined literals: parsed on every call.
    Literal,
}

/// Engine-native materialized result.
enum Native {
    Trix(Vec<Row>),
    Lite(Vec<Vec<LiteValue>>),
    Affected(u64),
}

/// Canonical value used for cross-engine comparison. Integral numbers of any
/// representation are `Int`; fractional ones are rounded to 1e-6.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Cell {
    Null,
    Int(i64),
    Micro(i64),
    Text(String),
}

type Table = Vec<Vec<Cell>>;

fn real_cell(x: f64) -> Cell {
    if x.fract() == 0.0 && x.abs() < 9.0e15 {
        Cell::Int(x as i64)
    } else {
        Cell::Micro((x * 1e6).round() as i64)
    }
}

fn trix_cell(value: &Value) -> Result<Cell> {
    Ok(match value {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Int(i64::from(*b)),
        Value::Int64(v) => Cell::Int(*v),
        Value::Float64(v) => real_cell(*v),
        Value::Decimal(n) => {
            let text = n.to_string();
            match text.parse::<i64>() {
                Ok(v) => Cell::Int(v),
                Err(_) => real_cell(text.parse::<f64>().context("decimal result")?),
            }
        }
        Value::Varchar(s) => Cell::Text(s.clone()),
        other => bail!("unexpected result type {other:?}"),
    })
}

fn lite_cell(value: &LiteValue) -> Result<Cell> {
    Ok(match value {
        LiteValue::Null => Cell::Null,
        LiteValue::Integer(v) => Cell::Int(*v),
        LiteValue::Real(v) => real_cell(*v),
        LiteValue::Text(s) => Cell::Text(s.clone()),
        LiteValue::Blob(_) => bail!("unexpected blob result"),
    })
}

impl Native {
    fn canon(&self) -> Result<Table> {
        match self {
            Native::Trix(rows) => rows
                .iter()
                .map(|row| row.values.iter().map(trix_cell).collect())
                .collect(),
            Native::Lite(rows) => rows
                .iter()
                .map(|row| row.iter().map(lite_cell).collect())
                .collect(),
            Native::Affected(n) => Ok(vec![vec![Cell::Int(*n as i64)]]),
        }
    }
}

// ---------- engines ----------

struct Bind<'a>(&'a Value);

impl ToSql for Bind<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self.0 {
            Value::Null => ValueRef::Null,
            Value::Int64(v) => ValueRef::Integer(*v),
            Value::Varchar(s) => ValueRef::Text(s.as_bytes()),
            other => {
                return Err(rusqlite::Error::ToSqlConversionFailure(
                    format!("unsupported bind {other:?}").into(),
                ));
            }
        }))
    }
}

enum Db {
    Trix {
        engine: Engine,
        session: Box<Session>,
        prepared: HashMap<Arc<str>, Prepared>,
    },
    Lite {
        conn: Connection,
    },
}

fn trix_err(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{error}")
}

/// Every TrixDB session starts with isolation and autocommit set explicitly
/// and read back, never inherited from a dialect default.
fn trix_db(engine: Engine) -> Result<Db> {
    let config = SessionConfig {
        autocommit: true,
        ..SessionConfig::oracle()
    };
    let session = Box::new(engine.session(config));
    let mut db = Db::Trix {
        engine,
        session,
        prepared: HashMap::new(),
    };
    db.set_isolation(IsolationLevel::ReadCommitted)?;
    Ok(db)
}

fn lite_file(path: &Path) -> Result<Db> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(60))?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        bail!("sqlite refused WAL mode: {mode}");
    }
    conn.execute_batch("PRAGMA synchronous = FULL")?;
    Ok(Db::Lite { conn })
}

impl Db {
    fn open(index: usize, dir: &Path) -> Result<Db> {
        Ok(match index {
            0 => trix_db(Engine::in_memory().map_err(trix_err)?)?,
            1 => {
                let options = EngineOptions {
                    redb_durability: RedbDurability::Immediate,
                    ..EngineOptions::default()
                };
                trix_db(
                    Engine::open_with_options(dir.join("trix.redb"), options).map_err(trix_err)?,
                )?
            }
            2 => Db::Lite {
                conn: Connection::open_in_memory()?,
            },
            _ => lite_file(&dir.join("lite.db"))?,
        })
    }

    /// Set the TrixDB session isolation explicitly and assert it (and
    /// autocommit) by reading both back. SQLite has one mode; nothing to set.
    fn set_isolation(&mut self, level: IsolationLevel) -> Result<()> {
        if let Db::Trix { session, .. } = self {
            let sql = match level {
                IsolationLevel::ReadCommitted => {
                    "ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED"
                }
                IsolationLevel::Snapshot => "ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE",
                // The comparison runs Oracle sessions; these levels exist only in MySQL.
                IsolationLevel::RepeatableRead
                | IsolationLevel::ReadUncommitted
                | IsolationLevel::Serializable => {
                    bail!("the comparison runs Oracle sessions, which have no {level:?} isolation")
                }
            };
            session.execute(sql, &[]).map_err(trix_err)?;
            if session.isolation_level() != level {
                bail!(
                    "isolation read back {:?}, expected {level:?}",
                    session.isolation_level()
                );
            }
            if !session.config().autocommit {
                bail!("autocommit read back false, expected true");
            }
        }
        Ok(())
    }

    fn ddl(&mut self, sql: &str) -> Result<()> {
        match self {
            Db::Trix { session, .. } => {
                session.execute(sql, &[]).map_err(trix_err)?;
            }
            Db::Lite { conn } => conn.execute_batch(sql)?,
        }
        Ok(())
    }

    fn prepared<'a>(
        session: &mut Session,
        cache: &'a mut HashMap<Arc<str>, Prepared>,
        sql: &Arc<str>,
    ) -> Result<&'a Prepared> {
        if !cache.contains_key(sql) {
            let handle = session.prepare(sql).map_err(trix_err)?;
            cache.insert(sql.clone(), handle);
        }
        Ok(&cache[sql])
    }

    fn run(&mut self, op: &Op, mode: Mode) -> Result<Native> {
        match self {
            Db::Trix {
                session, prepared, ..
            } => match op {
                Op::Query(stmt, params) | Op::Exec(stmt, params) => {
                    let execution = if mode == Mode::Prepared {
                        let handle = Self::prepared(session, prepared, &stmt.trix)?;
                        session.execute_prepared(handle, params)
                    } else {
                        session.execute(&stmt.trix, params)
                    }
                    .map_err(trix_err)?;
                    match execution.outcome {
                        Outcome::Rows(cursor) => {
                            Ok(Native::Trix(cursor.into_rows().map_err(trix_err)?))
                        }
                        Outcome::Mutation(m) => Ok(Native::Affected(m.affected)),
                        _ => bail!("unexpected outcome for {}", stmt.trix),
                    }
                }
                Op::Batch(stmt, rows) => {
                    let handle = Self::prepared(session, prepared, &stmt.trix)?;
                    let result = session.execute_many(handle, rows).map_err(trix_err)?;
                    Ok(Native::Affected(result.affected))
                }
            },
            Db::Lite { conn } => match op {
                Op::Query(stmt, params) => {
                    if mode == Mode::Literal {
                        let mut prepared = conn.prepare(&stmt.lite)?;
                        lite_rows(&mut prepared, params)
                    } else {
                        let mut prepared = conn.prepare_cached(&stmt.lite)?;
                        lite_rows(&mut prepared, params)
                    }
                }
                Op::Exec(stmt, params) => {
                    let mut prepared = conn.prepare_cached(&stmt.lite)?;
                    let n =
                        prepared.execute(rusqlite::params_from_iter(params.iter().map(Bind)))?;
                    Ok(Native::Affected(n as u64))
                }
                Op::Batch(stmt, rows) => {
                    let txn = conn.unchecked_transaction()?;
                    let mut affected = 0;
                    {
                        let mut prepared = txn.prepare_cached(&stmt.lite)?;
                        for row in rows {
                            affected += prepared
                                .execute(rusqlite::params_from_iter(row.iter().map(Bind)))?
                                as u64;
                        }
                    }
                    txn.commit()?;
                    Ok(Native::Affected(affected))
                }
            },
        }
    }
}

fn lite_rows(stmt: &mut rusqlite::Statement<'_>, params: &[Value]) -> Result<Native> {
    let columns = stmt.column_count();
    let mut rows = stmt.query(rusqlite::params_from_iter(params.iter().map(Bind)))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Vec::with_capacity(columns);
        for i in 0..columns {
            values.push(row.get::<_, LiteValue>(i)?);
        }
        out.push(values);
    }
    Ok(Native::Lite(out))
}

// ---------- schema and data ----------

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

const TIERS: [&str; 4] = ["BRONZE", "SILVER", "GOLD", "PLATINUM"];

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

/// `total` and `created_at` are permutations (unique), so every ORDER BY and
/// window ordering used below has no ties.
fn dataset() -> Vec<Op> {
    let mut rng = Rng::new(&[1]);
    let customers = (1..=CUSTOMERS)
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
    let orders = (1..=ORDERS)
        .map(|id| {
            let total = (id * 7919 % ORDERS) * 97 + 100;
            let created_at = T0 + (id * 6173 % ORDERS) * 60;
            order_row(id, created_at, total, &mut rng)
        })
        .collect();
    let wide = (1..=WIDE)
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
    vec![
        Op::Batch(
            Stmt::new("INSERT INTO customers VALUES (:1, :2, :3, :4, :5, :6)"),
            customers,
        ),
        Op::Batch(Stmt::new(INSERT_ORDER), orders),
        Op::Batch(
            Stmt::new(
                "INSERT INTO wide_12col VALUES (:1, :2, :3, :4, :5, :6, :7, :8, :9, :10, :11, :12)",
            ),
            wide,
        ),
    ]
}

/// A loaded database of one configuration.
struct Loaded {
    db: Arc<Mutex<Db>>,
    dir: tempfile::TempDir,
}

fn load(index: usize, data: &[Op]) -> Result<Loaded> {
    let dir = tempfile::tempdir()?;
    let mut db = Db::open(index, dir.path())?;
    for sql in SCHEMA {
        db.ddl(sql).with_context(|| sql.to_string())?;
    }
    for op in data {
        db.run(op, Mode::Prepared).context("load")?;
    }
    Ok(Loaded {
        db: Arc::new(Mutex::new(db)),
        dir,
    })
}

// ---------- workloads ----------

enum Shape {
    /// `ops` builds the operations of one sample.
    Serial {
        mode: Mode,
        ordered: bool,
        snapshot: bool,
        ops: Box<dyn Fn(u64, usize) -> Vec<Op>>,
    },
    Mixed {
        threads: usize,
    },
}

struct Workload {
    name: &'static str,
    writes: bool,
    /// Operations per sample.
    batch: usize,
    samples: (usize, usize), // (full, quick)
    shape: Shape,
}

fn read(
    name: &'static str,
    batch: usize,
    ordered: bool,
    sql: &str,
    params: impl Fn(&mut Rng) -> Vec<Value> + 'static,
) -> Workload {
    read_mode(name, Mode::Prepared, batch, ordered, sql, params)
}

fn read_mode(
    name: &'static str,
    mode: Mode,
    batch: usize,
    ordered: bool,
    sql: &str,
    params: impl Fn(&mut Rng) -> Vec<Value> + 'static,
) -> Workload {
    let stmt = Stmt::new(sql);
    Workload {
        name,
        writes: false,
        batch,
        samples: (100, 12),
        shape: Shape::Serial {
            mode,
            ordered,
            snapshot: false,
            // Same parameter stream for the three point-lookup modes.
            ops: Box::new(move |sample, batch| {
                let mut rng = Rng::new(&[2, sample]);
                (0..batch)
                    .map(|_| Op::Query(stmt.clone(), params(&mut rng)))
                    .collect()
            }),
        },
    }
}

fn write(
    name: &'static str,
    batch: usize,
    snapshot: bool,
    ops: impl Fn(u64, usize) -> Vec<Op> + 'static,
) -> Workload {
    Workload {
        name,
        writes: true,
        batch,
        samples: (100, 12),
        shape: Shape::Serial {
            mode: Mode::Prepared,
            ordered: true,
            snapshot,
            ops: Box::new(ops),
        },
    }
}

/// Fresh order rows above the loaded id range.
fn new_orders(first: i64, count: usize, rng: &mut Rng) -> Vec<Vec<Value>> {
    (first..first + count as i64)
        .map(|id| {
            let total = rng.range(100, 1_000_000);
            order_row(id, T0 + id * 60, total, rng)
        })
        .collect()
}

fn single_inserts(sample: u64, batch: usize) -> Vec<Op> {
    let stmt = Stmt::new(INSERT_ORDER);
    let mut rng = Rng::new(&[3, sample]);
    new_orders(1_000_000 + sample as i64 * batch as i64, batch, &mut rng)
        .into_iter()
        .map(|row| Op::Exec(stmt.clone(), row))
        .collect()
}

const PK_SQL: &str = "SELECT customer_id, total, status FROM orders WHERE id = :1";

fn workloads() -> Vec<Workload> {
    let pk = |rng: &mut Rng| vec![int(rng.range(1, ORDERS))];
    let literal = Workload {
        name: "point_pk_literal_text",
        writes: false,
        batch: 200,
        samples: (100, 12),
        shape: Shape::Serial {
            mode: Mode::Literal,
            ordered: false,
            snapshot: false,
            ops: Box::new(|sample, batch| {
                let mut rng = Rng::new(&[2, sample]);
                (0..batch)
                    .map(|_| {
                        let id = rng.range(1, ORDERS);
                        let sql = PK_SQL.replace(":1", &id.to_string());
                        Op::Query(Stmt::new(&sql), Vec::new())
                    })
                    .collect()
            }),
        },
    };
    let mut list = vec![
        read("point_pk_prepared", 200, false, PK_SQL, pk),
        read_mode("point_pk_text", Mode::Text, 200, false, PK_SQL, pk),
        literal,
        read(
            "secondary_unique_lookup",
            200,
            false,
            "SELECT id, name, tier, credit_limit FROM customers WHERE email = :1",
            |rng| {
                vec![text(format!(
                    "user{}@example.test",
                    rng.range(1, CUSTOMERS)
                ))]
            },
        ),
        read(
            "secondary_multi_lookup",
            100,
            false,
            "SELECT id, total, status, note FROM orders WHERE customer_id = :1",
            |rng| vec![int(rng.range(1, ORDERING_CUSTOMERS as i64))],
        ),
        read(
            "topk_range_filter",
            10,
            true,
            "SELECT id, customer_id, total, status FROM orders WHERE created_at >= :1 \
             AND status = 'PAID' ORDER BY created_at DESC FETCH FIRST 25 ROWS ONLY",
            |rng| vec![int(T0 + rng.range(0, ORDERS / 2) * 60)],
        ),
        read(
            "wide_projected_scan",
            1,
            false,
            "SELECT id, total, note FROM wide_12col WHERE amount > :1 AND flag = 1",
            |rng| vec![int(rng.range(8_800, 9_200))],
        ),
        read(
            "join_selective_topk",
            1,
            true,
            "SELECT o.id, o.total, c.name, c.tier FROM orders o JOIN customers c \
             ON o.customer_id = c.id WHERE o.status = 'OPEN' AND c.tier = :1 \
             ORDER BY o.id FETCH FIRST 50 ROWS ONLY",
            |rng| vec![text(TIERS[rng.below(4) as usize])],
        ),
        read(
            "join_10k_x_2k",
            1,
            false,
            "SELECT o.id, o.total, o.status, c.name, c.tier, c.credit_limit FROM orders o \
             JOIN customers c ON o.customer_id = c.id \
             WHERE o.total > c.credit_limit AND c.active = :1",
            |_| vec![int(1)],
        ),
        read(
            "report_leftjoin_groupby_having",
            1,
            true,
            "SELECT c.tier, COUNT(*), SUM(o.total), AVG(o.total) FROM customers c \
             LEFT JOIN orders o ON o.customer_id = c.id WHERE c.active = 1 \
             GROUP BY c.tier HAVING SUM(o.total) > 1000 ORDER BY c.tier",
            |_| Vec::new(),
        ),
        read(
            "exists_semijoin",
            1,
            false,
            "SELECT c.id, c.name FROM customers c WHERE EXISTS \
             (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.total > :1)",
            |rng| vec![int(rng.range(850_000, 900_000))],
        ),
        read(
            "window_row_number",
            1,
            false,
            "SELECT id, customer_id, total, ROW_NUMBER() OVER \
             (PARTITION BY customer_id ORDER BY total DESC) AS rn FROM orders \
             WHERE status = 'PAID'",
            |_| Vec::new(),
        ),
        read(
            "window_top3_per_group",
            1,
            false,
            "SELECT id, customer_id, total, rn FROM (SELECT id, customer_id, total, \
             ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY total DESC) AS rn \
             FROM orders WHERE status = 'PAID') ranked WHERE rn <= :1",
            |_| vec![int(3)],
        ),
        // The same single-row inserts in three labelled modes. `insert_single` is
        // the session as loaded (READ COMMITTED, set explicitly and asserted at
        // load); `insert_single_read_committed` re-sets and re-asserts READ
        // COMMITTED so it matches the committed baselines' variant name;
        // `insert_single_snapshot` is the additional SERIALIZABLE/snapshot variant.
        write("insert_single", 10, false, single_inserts),
        write("insert_single_read_committed", 10, false, single_inserts),
        write("insert_single_snapshot", 10, true, single_inserts),
        write("insert_batch_1000", 1000, false, |sample, batch| {
            let mut rng = Rng::new(&[4, sample]);
            let rows = new_orders(1_000_000 + sample as i64 * batch as i64, batch, &mut rng);
            vec![Op::Batch(Stmt::new(INSERT_ORDER), rows)]
        }),
        write("update_nonindexed", 10, false, |sample, batch| {
            let stmt = Stmt::new("UPDATE orders SET total = :1 WHERE id = :2");
            let mut rng = Rng::new(&[5, sample]);
            (0..batch)
                .map(|_| {
                    let params = vec![int(rng.range(100, 1_000_000)), int(rng.range(1, ORDERS))];
                    Op::Exec(stmt.clone(), params)
                })
                .collect()
        }),
        write("update_indexed", 10, false, |sample, batch| {
            let stmt = Stmt::new("UPDATE orders SET customer_id = :1 WHERE id = :2");
            let mut rng = Rng::new(&[6, sample]);
            (0..batch)
                .map(|_| {
                    let params = vec![
                        int(rng.range(1, ORDERING_CUSTOMERS as i64)),
                        int(rng.range(1, ORDERS)),
                    ];
                    Op::Exec(stmt.clone(), params)
                })
                .collect()
        }),
        // Each delete removes its own 20-row slice of created_at.
        write("delete_indexed_range", 2, false, |sample, batch| {
            let stmt = Stmt::new("DELETE FROM orders WHERE created_at >= :1 AND created_at < :2");
            (0..batch)
                .map(|k| {
                    let slot = (sample as i64 * batch as i64 + k as i64) % (ORDERS / 20);
                    let lo = T0 + slot * 20 * 60;
                    Op::Exec(stmt.clone(), vec![int(lo), int(lo + 20 * 60)])
                })
                .collect()
        }),
    ];
    for (name, threads) in [
        ("mixed_80_20_t1", 1),
        ("mixed_80_20_t4", 4),
        ("mixed_80_20_t8", 8),
    ] {
        list.push(Workload {
            name,
            writes: true,
            batch: 400,
            samples: (40, 6),
            shape: Shape::Mixed { threads },
        });
    }
    list
}

// ---------- mixed concurrency ----------

/// Operations of one worker. Reads only touch columns and rows that no
/// writer changes, so each read has one correct answer whatever the
/// interleaving. Worker `w` updates only ids congruent to `w` and inserts
/// ids of its own, so the final state is deterministic too.
fn mixed_ops(sample: u64, worker: usize, threads: usize, per_worker: usize) -> Vec<(bool, Op)> {
    let order =
        Stmt::new("SELECT id, customer_id, status, created_at, note FROM orders WHERE id = :1");
    let customer = Stmt::new("SELECT id, name, tier, credit_limit FROM customers WHERE id = :1");
    let update = Stmt::new("UPDATE orders SET total = :1 WHERE id = :2");
    let insert = Stmt::new(INSERT_ORDER);
    let mut rng = Rng::new(&[7, sample, worker as u64]);
    (0..per_worker)
        .map(|k| match k % 10 {
            4 => {
                let slot = rng.below(ORDERS as u64 / threads as u64) as i64;
                let id = slot * threads as i64 + worker as i64 + 1;
                let params = vec![int(rng.range(100, 1_000_000)), int(id)];
                (true, Op::Exec(update.clone(), params))
            }
            9 => {
                let id =
                    1_000_000 + (sample as i64 * per_worker as i64 + k as i64) * 64 + worker as i64;
                let row = new_orders(id, 1, &mut rng).remove(0);
                (true, Op::Exec(insert.clone(), row))
            }
            n if n % 2 == 0 => (
                false,
                Op::Query(order.clone(), vec![int(rng.range(1, ORDERS))]),
            ),
            _ => (
                false,
                Op::Query(customer.clone(), vec![int(rng.range(1, CUSTOMERS))]),
            ),
        })
        .collect()
}

/// One connection per thread; SQLite `:memory:` has a single connection,
/// which the threads share behind a mutex.
fn workers(index: usize, loaded: &Loaded, threads: usize) -> Result<Vec<Arc<Mutex<Db>>>> {
    (0..threads)
        .map(|_| {
            let mut db = match index {
                0 | 1 => match &*loaded.db.lock().unwrap() {
                    Db::Trix { engine, .. } => trix_db(engine.clone())?,
                    Db::Lite { .. } => unreachable!(),
                },
                2 => return Ok(loaded.db.clone()),
                _ => lite_file(&loaded.dir.path().join("lite.db"))?,
            };
            db.set_isolation(IsolationLevel::ReadCommitted)?;
            Ok(Arc::new(Mutex::new(db)))
        })
        .collect()
}

/// Run all workers once; returns wall time and results in (worker, op) order.
fn mixed_sample(
    workers: &[Arc<Mutex<Db>>],
    plans: &[Vec<(bool, Op)>],
) -> Result<(Duration, Vec<Native>)> {
    let barrier = Barrier::new(workers.len() + 1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = workers
            .iter()
            .zip(plans)
            .map(|(db, plan)| {
                let barrier = &barrier;
                scope.spawn(move || -> Result<Vec<Native>> {
                    barrier.wait();
                    plan.iter()
                        .map(|(_, op)| {
                            // Uncontended except for the shared sqlite-memory
                            // connection.
                            db.lock()
                                .map_err(|_| anyhow!("connection poisoned"))?
                                .run(op, Mode::Prepared)
                        })
                        .collect()
                })
            })
            .collect();
        barrier.wait();
        let started = Instant::now();
        let joined: Vec<_> = handles.into_iter().map(|h| h.join()).collect();
        let elapsed = started.elapsed();
        let mut results = Vec::new();
        for worker in joined {
            results.extend(worker.map_err(|_| anyhow!("worker thread panicked"))??);
        }
        Ok((elapsed, results))
    })
}

// ---------- verification ----------

fn first_difference(expected: &Table, actual: &Table) -> String {
    let at = expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| expected.len().min(actual.len()));
    format!(
        "rows expected {} got {}; first difference at row {at}: sqlite-memory {:?} vs {:?}",
        expected.len(),
        actual.len(),
        expected.get(at),
        actual.get(at)
    )
}

/// Full table plus reads that go through both orders indexes.
fn state_probes() -> Vec<(bool, Op)> {
    let mut probes = vec![
        (
            true,
            Op::Query(
                Stmt::new(
                    "SELECT id, customer_id, status, total, created_at, note FROM orders ORDER BY id",
                ),
                Vec::new(),
            ),
        ),
        (
            true,
            Op::Query(
                Stmt::new(
                    "SELECT id, name, email, tier, active, credit_limit FROM customers ORDER BY id",
                ),
                Vec::new(),
            ),
        ),
        (
            true,
            Op::Query(
                Stmt::new(
                    "SELECT id, created_at, total FROM orders WHERE created_at >= :1 \
                     ORDER BY created_at",
                ),
                vec![int(0)],
            ),
        ),
    ];
    let by_customer = Stmt::new("SELECT id, total FROM orders WHERE customer_id = :1");
    for k in 0..50 {
        let id = 1 + k * (ORDERING_CUSTOMERS as i64 / 50);
        probes.push((false, Op::Query(by_customer.clone(), vec![int(id)])));
    }
    probes
}

fn state(db: &Mutex<Db>) -> Result<Vec<Table>> {
    let mut db = db.lock().map_err(|_| anyhow!("connection poisoned"))?;
    state_probes()
        .iter()
        .map(|(ordered, op)| {
            let mut table = db.run(op, Mode::Prepared)?.canon()?;
            if !ordered {
                table.sort_unstable();
            }
            Ok(table)
        })
        .collect()
}

// ---------- measurement ----------

#[derive(Default)]
struct EngineResult {
    /// Microseconds per operation, one entry per sample.
    samples: Vec<f64>,
    failed: Option<String>,
    mismatch: Option<String>,
}

impl EngineResult {
    fn ok(&self) -> bool {
        self.failed.is_none() && self.mismatch.is_none() && !self.samples.is_empty()
    }
    /// (min, p50, p95, p99), nearest rank.
    fn stats(&self) -> Option<(f64, f64, f64, f64)> {
        if !self.ok() {
            return None;
        }
        let mut s = self.samples.clone();
        s.sort_by(f64::total_cmp);
        let rank = |p: f64| s[((p * s.len() as f64).ceil() as usize).clamp(1, s.len()) - 1];
        Some((s[0], rank(0.50), rank(0.95), rank(0.99)))
    }
}

struct Report {
    name: &'static str,
    ops_per_sample: usize,
    samples: usize,
    rows_per_op: f64,
    checksum: u64,
    engines: [EngineResult; 4],
}

fn guarded<T>(body: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        Err(anyhow!("panic: {message}"))
    })
}

struct Sample {
    per_op_us: f64,
    tables: Vec<Table>,
}

fn run_workload(
    workload: &Workload,
    quick: bool,
    data: &[Op],
    shared: &mut [Option<Loaded>; 4],
) -> Report {
    let mut engines: [EngineResult; 4] = Default::default();
    // Write workloads start from a fresh copy; reads share one.
    let mut fresh: [Option<Loaded>; 4] = Default::default();
    let dbs = if workload.writes { &mut fresh } else { shared };
    let mut threads_dbs: [Vec<Arc<Mutex<Db>>>; 4] = Default::default();
    for (index, slot) in dbs.iter_mut().enumerate() {
        let prepared = guarded(|| {
            if slot.is_none() {
                *slot = Some(load(index, data)?);
            }
            let loaded = slot.as_ref().unwrap();
            match &workload.shape {
                Shape::Mixed { threads } => {
                    threads_dbs[index] = workers(index, loaded, *threads)?;
                }
                Shape::Serial { snapshot: true, .. } => loaded
                    .db
                    .lock()
                    .unwrap()
                    .set_isolation(IsolationLevel::Snapshot)?,
                Shape::Serial { .. } if workload.name == "insert_single_read_committed" => loaded
                    .db
                    .lock()
                    .unwrap()
                    .set_isolation(IsolationLevel::ReadCommitted)?,
                Shape::Serial { .. } => {}
            }
            Ok(())
        });
        if let Err(error) = prepared {
            engines[index].failed = Some(format!("setup: {error:#}"));
        }
    }

    let samples = if quick {
        workload.samples.1
    } else {
        workload.samples.0
    };
    // Stop early once any engine has used this much measured time.
    let cap_us = if quick { 3.0e6 } else { 30.0e6 };
    let mut used = [0.0f64; 4];
    let mut hasher = DefaultHasher::new();
    let (mut rows, mut ops_seen, mut done) = (0usize, 0usize, 0usize);

    // Sample 0 is an unmeasured warmup (still verified).
    for sample in 0..=samples as u64 {
        let (serial, plans) = match &workload.shape {
            Shape::Serial { ops, .. } => (ops(sample, workload.batch), Vec::new()),
            Shape::Mixed { threads } => {
                let per_worker = workload.batch / threads;
                let plans: Vec<_> = (0..*threads)
                    .map(|w| mixed_ops(sample, w, *threads, per_worker))
                    .collect();
                (Vec::new(), plans)
            }
        };
        let mut order = [0, 1, 2, 3];
        if sample % 2 == 1 {
            order.reverse();
        }
        let mut outputs: [Option<Sample>; 4] = Default::default();
        for index in order {
            if engines[index].failed.is_some() {
                continue;
            }
            let Some(loaded) = dbs[index].as_ref() else {
                continue;
            };
            let run = guarded(|| {
                let (elapsed, results) = match &workload.shape {
                    Shape::Serial { mode, .. } => {
                        let mut db = loaded
                            .db
                            .lock()
                            .map_err(|_| anyhow!("connection poisoned"))?;
                        let mut results = Vec::with_capacity(serial.len());
                        let started = Instant::now();
                        for op in &serial {
                            results.push(db.run(op, *mode)?);
                        }
                        (started.elapsed(), results)
                    }
                    Shape::Mixed { .. } => mixed_sample(&threads_dbs[index], &plans)?,
                };
                let mut tables = results
                    .iter()
                    .map(Native::canon)
                    .collect::<Result<Vec<_>>>()?;
                if matches!(&workload.shape, Shape::Serial { ordered: false, .. }) {
                    tables.iter_mut().for_each(|t| t.sort_unstable());
                }
                Ok(Sample {
                    per_op_us: elapsed.as_secs_f64() * 1e6 / workload.batch as f64,
                    tables,
                })
            });
            match run {
                Ok(output) => {
                    used[index] += output.per_op_us * workload.batch as f64;
                    if sample > 0 {
                        engines[index].samples.push(output.per_op_us);
                    }
                    outputs[index] = Some(output);
                }
                Err(error) => engines[index].failed = Some(format!("{error:#}")),
            }
        }
        if let Some(reference) = &outputs[REFERENCE] {
            reference.tables.hash(&mut hasher);
            rows += reference.tables.iter().map(Vec::len).sum::<usize>();
            ops_seen += reference.tables.len();
            for (index, output) in outputs.iter().enumerate() {
                let Some(output) = output else { continue };
                if engines[index].mismatch.is_some() {
                    continue;
                }
                let diff = reference
                    .tables
                    .iter()
                    .zip(&output.tables)
                    .position(|(a, b)| a != b);
                if let Some(op) = diff {
                    let message = format!(
                        "sample {sample} op {op}: {}",
                        first_difference(&reference.tables[op], &output.tables[op])
                    );
                    eprintln!(
                        "!!! MISMATCH {} on {}: {message}",
                        workload.name, NAMES[index]
                    );
                    engines[index].mismatch = Some(message);
                }
            }
        }
        done = sample as usize;
        if done >= 5 && used.iter().any(|&us| us > cap_us) {
            break;
        }
    }

    if workload.writes {
        let mut states: [Option<Vec<Table>>; 4] = Default::default();
        for index in 0..4 {
            if engines[index].failed.is_some() {
                continue;
            }
            let Some(loaded) = dbs[index].as_ref() else {
                continue;
            };
            match guarded(|| state(&loaded.db)) {
                Ok(s) => states[index] = Some(s),
                Err(error) => {
                    engines[index].failed = Some(format!("state verification: {error:#}"));
                }
            }
        }
        if let Some(reference) = &states[REFERENCE] {
            reference.hash(&mut hasher);
            for (index, other) in states.iter().enumerate() {
                let Some(other) = other else { continue };
                if let Some(probe) = reference.iter().zip(other).position(|(a, b)| a != b) {
                    let message = format!(
                        "final state probe {probe}: {}",
                        first_difference(&reference[probe], &other[probe])
                    );
                    eprintln!(
                        "!!! MISMATCH {} on {}: {message}",
                        workload.name, NAMES[index]
                    );
                    engines[index].mismatch.get_or_insert(message);
                }
            }
        }
    } else {
        // Do not let a failed or poisoned session leak into later workloads.
        for (index, engine) in engines.iter().enumerate() {
            if engine.failed.is_some() {
                dbs[index] = None;
            }
        }
    }
    for (index, engine) in engines.iter().enumerate() {
        if let Some(error) = &engine.failed {
            eprintln!("!!! FAILED {} on {}: {error}", workload.name, NAMES[index]);
        }
    }

    Report {
        name: workload.name,
        ops_per_sample: workload.batch,
        samples: done,
        rows_per_op: rows as f64 / ops_seen.max(1) as f64,
        checksum: hasher.finish(),
        engines,
    }
}

// ---------- reporting ----------

fn ratio(
    report: &Report,
    trix: usize,
    lite: usize,
    pick: fn((f64, f64, f64, f64)) -> f64,
) -> Option<f64> {
    Some(pick(report.engines[trix].stats()?) / pick(report.engines[lite].stats()?))
}

fn markdown(reports: &[Report], quick: bool) -> String {
    let fmt_ratio = |r: Option<f64>| r.map_or("n/a".to_string(), |r| format!("{r:.2}x"));
    let mut out = format!(
        "# TrixDB vs SQLite {} ({} run)\n\n\
         Ratio = trixdb time / sqlite time; above 1.00x means TrixDB is slower.\n\n\
         | workload | rows/op | mem p50 | mem min | file p50 | file min |\n\
         |---|---:|---:|---:|---:|---:|\n",
        rusqlite::version(),
        if quick { "quick" } else { "full" }
    );
    for r in reports {
        out += &format!(
            "| {} | {:.1} | {} | {} | {} | {} |\n",
            r.name,
            r.rows_per_op,
            fmt_ratio(ratio(r, 0, 2, |s| s.1)),
            fmt_ratio(ratio(r, 0, 2, |s| s.0)),
            fmt_ratio(ratio(r, 1, 3, |s| s.1)),
            fmt_ratio(ratio(r, 1, 3, |s| s.0)),
        );
    }
    out += "\nMicroseconds per operation.\n\n\
            | workload | engine | samples x ops | min | p50 | p95 | p99 |\n\
            |---|---|---:|---:|---:|---:|---:|\n";
    for r in reports {
        for (index, engine) in r.engines.iter().enumerate() {
            let cells = match engine.stats() {
                Some((min, p50, p95, p99)) => {
                    format!("{min:.2} | {p50:.2} | {p95:.2} | {p99:.2}")
                }
                None if engine.failed.is_some() => "FAILED | | |".to_string(),
                None => "MISMATCH | | |".to_string(),
            };
            out += &format!(
                "| {} | {} | {}x{} | {cells} |\n",
                r.name, NAMES[index], r.samples, r.ops_per_sample
            );
        }
    }
    let problems: Vec<String> = reports
        .iter()
        .flat_map(|r| {
            r.engines.iter().enumerate().flat_map(move |(i, e)| {
                [("FAILED", &e.failed), ("MISMATCH", &e.mismatch)]
                    .into_iter()
                    .filter_map(move |(kind, m)| {
                        m.as_ref()
                            .map(|m| format!("- {kind} `{}` on {}: {m}\n", r.name, NAMES[i]))
                    })
            })
        })
        .collect();
    out += "\n## Failures and mismatches\n\n";
    if problems.is_empty() {
        out += "None.\n";
    } else {
        out += &problems.concat();
    }
    out
}

/// Per-workload execution settings. TrixDB's isolation and autocommit are
/// set and asserted in `trix_db` / `Db::set_isolation`; everything else is
/// what the workload definition above does.
fn settings(name: &str) -> serde_json::Value {
    let snapshot = name == "insert_single_snapshot";
    let prepare = match name {
        "point_pk_text" => "text_with_binds_each_call",
        n if n.contains("literal") => "literal_sql_parsed_each_call",
        _ => "prepared_handle",
    };
    let txn_rows = if name == "insert_batch_1000" {
        json!(1000)
    } else {
        json!("1 statement per transaction (autocommit)")
    };
    json!({
        "isolation": {
            "trixdb": if snapshot { "snapshot" } else { "read_committed" },
            "trixdb_set_explicitly_and_read_back": true,
            "sqlite": "serializable (WAL, single writer)",
        },
        "autocommit": {"trixdb": true, "trixdb_read_back": true, "sqlite": true},
        "prepare": prepare,
        "durability": {
            "trixdb-memory": "not_applicable",
            "trixdb-file": "redb:Immediate (set at open; no engine getter to read it back)",
            "sqlite-memory": "not_applicable",
            "sqlite-file": "journal_mode=WAL synchronous=FULL (asserted at open)",
        },
        "result_ownership": "owned values materialized inside the timed region",
        "txn_size_rows": txn_rows,
    })
}

fn to_json(reports: &[Report], quick: bool) -> serde_json::Value {
    let workloads: Vec<_> = reports
        .iter()
        .map(|r| {
            let engines: serde_json::Map<_, _> = r
                .engines
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    let stats = e.stats().map(|(min, p50, p95, p99)| {
                        json!({"min": min, "p50": p50, "p95": p95, "p99": p99})
                    });
                    (
                        NAMES[i].to_string(),
                        json!({"us_per_op": stats, "samples_us_per_op": e.samples,
                               "failed": e.failed, "mismatch": e.mismatch}),
                    )
                })
                .collect();
            json!({
                "name": r.name,
                "settings": settings(r.name),
                "samples": r.samples,
                "ops_per_sample": r.ops_per_sample,
                "rows_per_op": r.rows_per_op,
                "checksum": format!("{:016x}", r.checksum),
                "ratio_p50": {"memory": ratio(r, 0, 2, |s| s.1), "file": ratio(r, 1, 3, |s| s.1)},
                "ratio_min": {"memory": ratio(r, 0, 2, |s| s.0), "file": ratio(r, 1, 3, |s| s.0)},
                "engines": engines,
            })
        })
        .collect();
    let mut comparable = std::collections::BTreeMap::new();
    comparable.insert(
        "sqlite_version".to_string(),
        rusqlite::version().to_string(),
    );
    comparable.insert(
        "data".to_string(),
        format!("customers={CUSTOMERS} orders={ORDERS} wide={WIDE}"),
    );
    let manifest =
        g07::manifest::build_manifest("sqlite_vs_trixdb", SEED, Vec::new(), quick, comparable);
    json!({
        "schema_version": 2,
        "kind": "trixdb.g07.sqlite-vs-trixdb",
        "schema_note": "version 1 was the unversioned file without manifest or per-workload settings; insert_single_read_committed is the explicitly asserted READ COMMITTED variant (as in the committed baselines); insert_single_snapshot is an additional SERIALIZABLE/snapshot variant",
        "manifest": manifest,
        "seed": SEED,
        "quick": quick,
        "sqlite_version": rusqlite::version(),
        "data": {"customers": CUSTOMERS, "orders": ORDERS, "wide_12col": WIDE},
        "workloads": workloads,
    })
}

fn main() -> Result<()> {
    let mut quick = false;
    let mut list = false;
    let mut filter: Vec<String> = Vec::new();
    let mut out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sqlite_vs_trixdb.json");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--quick" => quick = true,
            "--list" => list = true,
            "--filter" => filter.extend(
                args.next()
                    .context("--filter needs a value")?
                    .split(',')
                    .map(str::to_string),
            ),
            "--out" => out = args.next().context("--out needs a path")?.into(),
            other => bail!("unknown argument {other}"),
        }
    }
    let selected: Vec<_> = workloads()
        .into_iter()
        .filter(|w| filter.is_empty() || filter.iter().any(|f| w.name.contains(f.as_str())))
        .collect();
    if list {
        selected.iter().for_each(|w| println!("{}", w.name));
        return Ok(());
    }
    if selected.is_empty() {
        bail!("no workload matches the filter");
    }

    let data = dataset();
    let mut shared: [Option<Loaded>; 4] = Default::default();
    if selected.iter().any(|w| !w.writes) {
        // The four loads must be identical before anything is measured.
        let mut reference = None;
        for index in [REFERENCE, 0, 1, 3] {
            let loaded = guarded(|| load(index, &data));
            let loaded = match loaded {
                Ok(loaded) => loaded,
                Err(error) => {
                    eprintln!("!!! load failed on {}: {error:#}", NAMES[index]);
                    continue;
                }
            };
            match state(&loaded.db) {
                Ok(s) if index == REFERENCE => reference = Some(s),
                Ok(s) if Some(&s) != reference.as_ref() => {
                    bail!("loaded data differs on {}", NAMES[index])
                }
                Ok(_) => {}
                Err(error) => eprintln!("!!! state check on {}: {error:#}", NAMES[index]),
            }
            shared[index] = Some(loaded);
        }
    }

    let mut reports = Vec::new();
    for workload in &selected {
        eprintln!("running {}", workload.name);
        let mut report = run_workload(workload, quick, &data, &mut shared);
        // A query that selects nothing would measure nothing.
        if report.rows_per_op == 0.0 && report.engines[REFERENCE].ok() {
            report.engines[REFERENCE].mismatch = Some("workload returned no rows".into());
        }
        reports.push(report);
    }

    let table = markdown(&reports, quick);
    println!("{table}");
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&to_json(&reports, quick))?,
    )?;
    std::fs::write(out.with_extension("md"), &table)?;
    eprintln!(
        "wrote {} and {}",
        out.display(),
        out.with_extension("md").display()
    );
    let bad = reports
        .iter()
        .flat_map(|r| &r.engines)
        .filter(|e| !e.ok())
        .count();
    if bad > 0 {
        bail!("{bad} engine/workload results FAILED or MISMATCHED (see above)");
    }
    Ok(())
}
