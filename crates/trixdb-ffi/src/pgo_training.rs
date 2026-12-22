//! The work a release build is profiled on before it is optimized
//! (`review/release/pgo.py`).
//!
//! It runs what applications do, in both dialects, in memory and on disk, and
//! then serves both listeners to a client in another process. It is part of
//! the library, built only for this, because a profile names functions by the
//! build they are in: one taken from a program that links the library fits
//! none of them.
//!
//! What it does not run the compiler takes for rare, so a path that must be
//! fast belongs here. Any failing statement fails the training.

use std::error::Error;
use std::ffi::{CStr, c_char};
use std::process::Command;

use crate::{
    FfiParam, FfiValue, ParamRow, SessionOptions, SqlDialect, TrixCursor, TrixDatabase,
    TrixPrepared, TrixSession, open_file, open_in_memory,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const CUSTOMERS: i64 = 2_000;
const ORDERS: i64 = 20_000;
const REGIONS: [&str; 8] = [
    "north", "south", "east", "west", "central", "coast", "hills", "lakes",
];
const STATES: [&str; 5] = ["new", "paid", "packed", "shipped", "closed"];
/// The password of the user the wire client signs in as.
const PASSWORD: &str = "training";

/// A fixed sequence of numbers that look random.
struct Scatter(u64);

impl Scatter {
    fn below(&mut self, limit: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((mixed ^ (mixed >> 31)) % limit as u64) as i64
    }
}

fn int(value: i64) -> FfiValue {
    FfiValue::Int64 { value }
}

fn text(value: impl Into<String>) -> FfiValue {
    FfiValue::Varchar {
        value: value.into(),
    }
}

fn hundredths(value: i64) -> FfiValue {
    FfiValue::Decimal {
        text: format!("{}.{:02}", value / 100, value % 100),
    }
}

fn params(values: Vec<FfiValue>) -> Vec<FfiParam> {
    values
        .into_iter()
        .map(|value| FfiParam {
            value,
            null_type: None,
        })
        .collect()
}

fn drain(cursor: Option<TrixCursor>) -> std::result::Result<(), crate::TrixError> {
    let Some(cursor) = cursor else {
        return Ok(());
    };
    loop {
        let batch = cursor.fetch_packed(256, 1 << 20, Some(4096))?;
        // The fourth word of a batch says whether it is the last.
        if batch[12] != 0 {
            return cursor.close_checked();
        }
    }
}

struct Runner {
    session: TrixSession,
    oracle: bool,
}

impl Runner {
    fn open(db: &TrixDatabase, oracle: bool) -> Result<Self> {
        let session = db.connect(SessionOptions {
            dialect: if oracle {
                SqlDialect::Oracle
            } else {
                SqlDialect::MySql
            },
            schema: None,
            user: None,
            autocommit: Some(false),
            read_only: false,
            empty_string_as_null: None,
            operator_budget_bytes: None,
            strict_vendor: false,
        });
        Ok(Self {
            session: session.map_err(|error| format!("{error:?}"))?,
            oracle,
        })
    }

    fn run(&self, sql: &str) -> Result<()> {
        self.session
            .execute(sql.into(), Vec::new())
            .and_then(|execution| drain(execution.take_cursor()?))
            .map_err(|error| format!("{error:?}\n{sql}").into())
    }

    fn all(&self, times: usize, statements: &[&str]) -> Result<()> {
        for sql in statements {
            for _ in 0..times {
                self.run(sql)?;
            }
        }
        Ok(())
    }

    /// `sql` with `?` for its parameters, prepared in either dialect.
    fn prepare(&self, sql: &str) -> Result<TrixPrepared> {
        let mut own = String::new();
        let mut number = 0;
        for piece in sql.split_inclusive('?') {
            match piece.strip_suffix('?') {
                Some(before) if self.oracle => {
                    number += 1;
                    own.push_str(&format!("{before}:{number}"));
                }
                _ => own.push_str(piece),
            }
        }
        self.session
            .prepare(own)
            .map_err(|error| format!("{error:?}\n{sql}").into())
    }

    fn run_prepared(&self, statement: &TrixPrepared, values: Vec<FfiValue>) -> Result<()> {
        self.session
            .execute_prepared(statement, params(values))
            .and_then(|execution| drain(execution.take_cursor()?))
            .map_err(|error| format!("{error:?}").into())
    }

    fn insert(&self, sql: &str, rows: impl Iterator<Item = Vec<FfiValue>>) -> Result<()> {
        let statement = self.prepare(sql)?;
        let mut rows = rows.peekable();
        while rows.peek().is_some() {
            let batch = rows.by_ref().take(500).map(|row| ParamRow {
                params: params(row),
            });
            self.session
                .execute_batch_prepared(&statement, batch.collect(), true, 500)
                .map_err(|error| format!("{error:?}\n{sql}"))?;
        }
        Ok(())
    }

    fn create(&self) -> Result<()> {
        let (whole, number, string, time) = if self.oracle {
            ("NUMBER(19)", "NUMBER(12,2)", "VARCHAR2(60)", "TIMESTAMP")
        } else {
            ("BIGINT", "DECIMAL(12,2)", "VARCHAR(60)", "DATETIME")
        };
        for sql in [
            format!(
                "CREATE TABLE customers (id {whole} PRIMARY KEY, name {string} NOT NULL, \
                 region {string} NOT NULL, balance {number} NOT NULL)"
            ),
            format!(
                "CREATE TABLE orders (id {whole} PRIMARY KEY, customer_id {whole} NOT NULL, \
                 status {string} NOT NULL, amount {whole} NOT NULL, price {number} NOT NULL, \
                 created {time} NOT NULL, note {string}, \
                 CONSTRAINT orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id), \
                 CONSTRAINT orders_amount CHECK (amount >= 0))"
            ),
            format!(
                "CREATE TABLE order_lines (order_id {whole} NOT NULL, line_no {whole} NOT NULL, \
                 sku {string} NOT NULL, qty {whole} NOT NULL, PRIMARY KEY (order_id, line_no))"
            ),
            format!(
                "CREATE TABLE archive (id {whole} PRIMARY KEY, customer_id {whole}, \
                 status {string}, amount {whole}, price {number}, created {time}, note {string})"
            ),
            format!("CREATE TABLE totals (region {string} PRIMARY KEY, amount {number})"),
        ] {
            self.run(&sql)?;
        }
        let mut scatter = Scatter(77);
        self.insert(
            "INSERT INTO customers (id, name, region, balance) VALUES (?, ?, ?, ?)",
            (1..=CUSTOMERS).map(|id| {
                vec![
                    int(id),
                    text(format!("customer {id:06}")),
                    text(REGIONS[scatter.below(8) as usize]),
                    hundredths(scatter.below(10_000_000)),
                ]
            }),
        )?;
        let mut scatter = Scatter(78);
        self.insert(
            "INSERT INTO orders (id, customer_id, status, amount, price, created, note) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            (1..=ORDERS).map(|id| {
                vec![
                    int(id),
                    int(1 + scatter.below(CUSTOMERS)),
                    text(STATES[scatter.below(5) as usize]),
                    int(scatter.below(10_000)),
                    hundredths(scatter.below(1_000_000)),
                    FfiValue::Timestamp {
                        micros: 1_704_067_200_000_000 + scatter.below(31_536_000) * 1_000_000,
                    },
                    if id % 3 == 0 {
                        FfiValue::Null
                    } else {
                        text(format!("Nota número {id}"))
                    },
                ]
            }),
        )?;
        let mut scatter = Scatter(79);
        self.insert(
            "INSERT INTO order_lines (order_id, line_no, sku, qty) VALUES (?, ?, ?, ?)",
            (0..ORDERS * 2).map(|line| {
                vec![
                    int(1 + line / 2),
                    int(1 + line % 2),
                    text(format!("sku-{:04}", scatter.below(1000))),
                    int(1 + scatter.below(9)),
                ]
            }),
        )?;
        self.all(
            1,
            &[
                "CREATE INDEX orders_customer_ix ON orders (customer_id)",
                "CREATE INDEX orders_status_ix ON orders (status, created)",
                "COMMIT",
            ],
        )
    }

    /// Short statements by key: most of what an application sends.
    fn keyed(&self, rounds: i64) -> Result<()> {
        let mut scatter = Scatter(5);
        let point = self.prepare("SELECT id, name, region, balance FROM customers WHERE id = ?")?;
        let by_index =
            self.prepare("SELECT id, amount, status, created FROM orders WHERE customer_id = ?")?;
        let range = self.prepare(
            "SELECT id, customer_id, amount, price, note FROM orders \
             WHERE id BETWEEN ? AND ? ORDER BY id",
        )?;
        let joined = self.prepare(
            "SELECT c.name, o.id, l.line_no, l.qty FROM customers c \
             JOIN orders o ON o.customer_id = c.id JOIN order_lines l ON l.order_id = o.id \
             WHERE c.id = ? AND o.amount > ?",
        )?;
        let update =
            self.prepare("UPDATE orders SET amount = amount + 1, note = ? WHERE id = ?")?;
        let insert = self
            .prepare("INSERT INTO order_lines (order_id, line_no, sku, qty) VALUES (?, ?, ?, ?)")?;
        let delete = self.prepare("DELETE FROM order_lines WHERE order_id = ? AND line_no = ?")?;
        for round in 0..rounds {
            let id = 1 + scatter.below(ORDERS);
            let customer = 1 + scatter.below(CUSTOMERS);
            for _ in 0..8 {
                self.run_prepared(&point, vec![int(1 + scatter.below(CUSTOMERS))])?;
            }
            self.run_prepared(&by_index, vec![int(customer)])?;
            self.run_prepared(&range, vec![int(id), int(id + 99)])?;
            self.run_prepared(&joined, vec![int(customer), int(500)])?;
            self.run_prepared(&update, vec![text(format!("round {round}")), int(id)])?;
            self.run_prepared(&insert, vec![int(id), int(10), text("sku-new"), int(3)])?;
            self.run("COMMIT")?;
            self.run_prepared(&delete, vec![int(id), int(10)])?;
            self.run("COMMIT")?;
            // New text every time, as programs that paste values in send.
            self.run(&format!(
                "SELECT id, name, balance FROM customers WHERE id = {customer}"
            ))?;
            self.run(&format!(
                "UPDATE customers SET balance = balance + 1.25 WHERE id = {customer}"
            ))?;
            self.run(if round % 5 == 0 { "ROLLBACK" } else { "COMMIT" })?;
        }
        Ok(())
    }

    /// Statements over whole tables.
    fn reports(&self, times: usize) -> Result<()> {
        self.all(
            times,
            &[
                "SELECT id, customer_id, status, amount, price, created, note FROM orders",
                "SELECT COUNT(*), SUM(amount) FROM orders WHERE amount > 5000",
                "SELECT SUM(price * 2 + 1), MAX(price), AVG(price) FROM orders WHERE price > 100",
                "SELECT COUNT(*) FROM order_lines WHERE sku LIKE '%77%'",
                "SELECT COUNT(*) FROM orders WHERE status IN ('new', 'paid') AND amount < 700 \
                 OR note IS NULL",
                "SELECT status, COUNT(*), SUM(amount), MIN(price), MAX(created) FROM orders \
                 GROUP BY status ORDER BY status",
                "SELECT customer_id, COUNT(*), SUM(price) FROM orders GROUP BY customer_id \
                 HAVING COUNT(*) > 12",
                "SELECT COUNT(DISTINCT customer_id) FROM orders",
                "SELECT DISTINCT status, customer_id FROM orders",
                "SELECT c.region, COUNT(*), SUM(o.price) FROM customers c \
                 JOIN orders o ON o.customer_id = c.id GROUP BY c.region ORDER BY c.region",
                "SELECT COUNT(*), SUM(l.qty) FROM orders o \
                 JOIN order_lines l ON l.order_id = o.id WHERE o.amount < 5000",
                "SELECT c.id, o.id FROM customers c LEFT JOIN orders o \
                 ON o.customer_id = c.id AND o.amount > 9000",
                "SELECT COUNT(*) FROM order_lines a JOIN order_lines b ON a.sku = b.sku \
                 AND a.order_id < b.order_id WHERE a.order_id < 2000",
                "SELECT id, amount FROM orders ORDER BY amount, id",
                "SELECT id, name FROM customers ORDER BY region, name DESC",
                "SELECT customer_id, id, ROW_NUMBER() OVER \
                 (PARTITION BY customer_id ORDER BY amount DESC) rn, \
                 SUM(amount) OVER (PARTITION BY customer_id ORDER BY id) running FROM orders",
                "SELECT COUNT(*) FROM customers c WHERE EXISTS \
                 (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.amount > 9900)",
                "SELECT COUNT(*) FROM customers c WHERE NOT EXISTS \
                 (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.amount > 9000)",
                "SELECT COUNT(*) FROM orders WHERE customer_id IN \
                 (SELECT id FROM customers WHERE region = 'north')",
                "SELECT id, (SELECT COUNT(*) FROM orders o WHERE o.customer_id = c.id) \
                 FROM customers c WHERE id <= 300",
                "SELECT customer_id FROM orders UNION SELECT order_id FROM order_lines",
                "SELECT UPPER(name), LOWER(region), LENGTH(name), SUBSTR(name, 3, 5), \
                 TRIM(region), REPLACE(name, 'c', 'k'), ROUND(balance / 3, 1), \
                 COALESCE(region, name), CASE WHEN balance > 5000 THEN 'big' ELSE 'small' END \
                 FROM customers",
            ],
        )?;
        let own: &[&str] = if self.oracle {
            &[
                "SELECT TO_CHAR(created, 'YYYY-MM'), COUNT(*), SUM(price) FROM orders \
                 GROUP BY TO_CHAR(created, 'YYYY-MM')",
                "SELECT COUNT(*) FROM orders WHERE created >= TO_DATE('2024-03-01', 'YYYY-MM-DD') \
                 AND TRUNC(created) < DATE '2024-09-01'",
                "SELECT NVL(note, '-'), DECODE(status, 'new', 1, 'paid', 2, 0), TO_CHAR(price), \
                 name || '/' || region FROM orders o, customers c WHERE c.id = o.customer_id",
                "SELECT id, amount, created FROM orders WHERE status = 'paid' \
                 ORDER BY created DESC FETCH FIRST 20 ROWS ONLY",
                "SELECT * FROM (SELECT id, amount FROM orders ORDER BY amount DESC, id) \
                 WHERE ROWNUM <= 10",
                "WITH big AS (SELECT customer_id, SUM(amount) total FROM orders \
                 GROUP BY customer_id) SELECT c.name, b.total FROM big b \
                 JOIN customers c ON c.id = b.customer_id WHERE b.total > 60000",
                "SELECT LEVEL, LEVEL * 2 FROM DUAL CONNECT BY LEVEL <= 1000",
                "MERGE INTO totals t USING (SELECT c.region, SUM(o.price) amount FROM customers c \
                 JOIN orders o ON o.customer_id = c.id GROUP BY c.region) s \
                 ON (t.region = s.region) WHEN MATCHED THEN UPDATE SET t.amount = s.amount \
                 WHEN NOT MATCHED THEN INSERT (region, amount) VALUES (s.region, s.amount)",
                "DECLARE total NUMBER := 0; label VARCHAR2(40); BEGIN \
                 FOR r IN (SELECT id, amount FROM orders WHERE id <= 500) LOOP \
                 IF MOD(r.amount, 2) = 0 THEN total := total + r.amount; \
                 ELSE label := 'odd ' || r.id; END IF; END LOOP; \
                 FOR i IN 1..200 LOOP UPDATE customers SET balance = balance + 1 \
                 WHERE id = i; END LOOP; END;",
            ]
        } else {
            &[
                "SELECT DATE_FORMAT(created, '%Y-%m'), COUNT(*), SUM(price) FROM orders \
                 GROUP BY DATE_FORMAT(created, '%Y-%m')",
                "SELECT COUNT(*) FROM orders WHERE created >= '2024-03-01' \
                 AND DATE(created) < '2024-09-01'",
                "SELECT IFNULL(note, '-'), IF(status = 'new', 1, 0), CAST(price AS CHAR), \
                 CONCAT(name, '/', region) FROM orders o, customers c WHERE c.id = o.customer_id",
                "SELECT id, amount, created FROM orders WHERE status = 'paid' \
                 ORDER BY created DESC LIMIT 20",
                "SELECT id, amount FROM orders ORDER BY amount DESC, id LIMIT 10 OFFSET 5",
                "WITH big AS (SELECT customer_id, SUM(amount) total FROM orders \
                 GROUP BY customer_id) SELECT c.name, b.total FROM big b \
                 JOIN customers c ON c.id = b.customer_id WHERE b.total > 60000",
                "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) \
                 SELECT i, i * 2 FROM n",
                "INSERT INTO totals (region, amount) SELECT c.region, SUM(o.price) \
                 FROM customers c JOIN orders o ON o.customer_id = c.id GROUP BY c.region \
                 ON DUPLICATE KEY UPDATE amount = VALUES(amount)",
            ]
        };
        self.all(times, own)
    }

    /// Statements that write many rows.
    fn bulk(&self) -> Result<()> {
        self.all(
            1,
            &[
                "INSERT INTO archive SELECT * FROM orders WHERE id <= 8000",
                "UPDATE archive SET amount = amount + 1 WHERE id BETWEEN 1 AND 4000",
                "UPDATE orders SET customer_id = MOD(customer_id, 1000) + 1 \
                 WHERE id BETWEEN 100 AND 3000",
                "UPDATE orders SET status = 'closed' WHERE status = 'shipped' AND amount < 2000",
                "COMMIT",
                "DELETE FROM archive WHERE amount > 5000",
                "CREATE INDEX archive_ix ON archive (amount, id)",
                "DELETE FROM archive",
                "COMMIT",
                if self.oracle {
                    "DROP INDEX archive_ix"
                } else {
                    "DROP INDEX archive_ix ON archive"
                },
            ],
        )
    }

    fn workload(&self, rounds: i64, times: usize) -> Result<()> {
        self.keyed(rounds)?;
        self.reports(times)?;
        for _ in 0..times {
            self.bulk()?;
        }
        for table in ["customers", "orders", "order_lines"] {
            self.run(&if self.oracle {
                format!(
                    "BEGIN DBMS_STATS.GATHER_TABLE_STATS(NULL, '{}'); END;",
                    table.to_uppercase()
                )
            } else {
                format!("ANALYZE TABLE {table}")
            })?;
        }
        self.reports(times)
    }
}

/// Train in the empty directory `work`, with `client` as the program that
/// talks to the listeners. Returns zero if all of it ran.
///
/// # Safety
///
/// Both arguments are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trixdb_pgo_training(work: *const c_char, client: *const c_char) -> i32 {
    // SAFETY: the caller passes strings.
    let (work, client) = unsafe { (CStr::from_ptr(work), CStr::from_ptr(client)) };
    let trained = std::panic::catch_unwind(|| train(work.to_str()?, client.to_str()?));
    match trained {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            eprintln!("training failed: {error}");
            1
        }
        Err(_) => 2,
    }
}

fn train(work: &str, client: &str) -> Result<()> {
    let failed = |error| format!("{error:?}");
    for oracle in [true, false] {
        let db = open_in_memory().map_err(failed)?;
        let runner = Runner::open(&db, oracle)?;
        runner.create()?;
        runner.workload(1500, 4)?;
        drop(runner);
        db.close_checked().map_err(failed)?;

        let path = std::path::Path::new(work).join(if oracle { "oracle.db" } else { "mysql.db" });
        let path = path.to_str().ok_or("the work directory is not Unicode")?;
        let db = open_file(path.into()).map_err(failed)?;
        let runner = Runner::open(&db, oracle)?;
        runner.create()?;
        runner.keyed(150)?;
        drop(runner);
        db.close_checked().map_err(failed)?;
        let db = open_file(path.into()).map_err(failed)?;
        Runner::open(&db, oracle)?.workload(150, 1)?;
        db.close_checked().map_err(failed)?;
    }

    let db = open_in_memory().map_err(failed)?;
    let owner = Runner::open(&db, true)?;
    owner.run(&format!(
        "CREATE USER training IDENTIFIED BY \"{PASSWORD}\""
    ))?;
    owner.run("GRANT DBA TO training")?;
    let mysql = db.serve_mysql("127.0.0.1:0".into()).map_err(failed)?;
    let tns = db
        .serve_tns("127.0.0.1:0".into(), "TRIXDB".into())
        .map_err(failed)?;
    let status = Command::new(client)
        .args([mysql.local_address(), tns.local_address(), PASSWORD.into()])
        .status()?;
    if !status.success() {
        return Err(format!("the wire client failed: {status}").into());
    }
    mysql.close_checked(1000).map_err(failed)?;
    tns.close_checked(1000).map_err(failed)?;
    drop(owner);
    db.close_checked().map_err(failed)?;
    Ok(())
}
