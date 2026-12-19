//! `LEFT JOIN` through the indexed nested loop: every left row comes out,
//! matched rows once per match and unmatched ones (NULL keys included) once
//! with NULLs. Each result is checked against the same query with join
//! lookups disabled, which hashes the right side instead.

use trixdb_core::Value;
use trixdb_engine::result::Execution;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, EngineExt, Outcome, Session, SessionConfig};

/// More customers than one 256-row chunk of the operator, twice over.
const CUSTOMERS: i64 = 600;

fn fixture(config: SessionConfig, int_type: &str, disable_join_lookup: bool) -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config);
    for ddl in [
        format!("CREATE TABLE customers (id {int_type} PRIMARY KEY, region {int_type})"),
        format!(
            "CREATE TABLE orders (id {int_type} PRIMARY KEY, customer_id {int_type}, amount {int_type})"
        ),
        "CREATE INDEX orders_customer ON orders (customer_id)".to_string(),
        format!(
            "CREATE TABLE lines (order_id {int_type}, line_no {int_type}, qty {int_type}, PRIMARY KEY (order_id, line_no))"
        ),
    ] {
        session.execute(&ddl, &[]).unwrap();
    }
    let mut load = |sql: &str, rows: Vec<Vec<Value>>| {
        let insert = session.prepare(sql).unwrap();
        session.execute_many(&insert, &rows).unwrap();
    };
    load(
        "INSERT INTO customers (id, region) VALUES (?, ?)",
        (1..=CUSTOMERS)
            .map(|id| vec![Value::Int64(id), Value::Int64(id % 5)])
            .collect(),
    );
    // Every third customer has no orders; some orders have no customer.
    let mut orders = Vec::new();
    let mut order_id = 0;
    for customer in 1..=CUSTOMERS {
        for n in 0..(customer % 3) {
            order_id += 1;
            orders.push(vec![
                Value::Int64(order_id),
                Value::Int64(customer),
                Value::Int64((customer * 7 + n * 13) % 100),
            ]);
        }
    }
    for _ in 0..20 {
        order_id += 1;
        orders.push(vec![Value::Int64(order_id), Value::Null, Value::Int64(1)]);
    }
    load(
        "INSERT INTO orders (id, customer_id, amount) VALUES (?, ?, ?)",
        orders,
    );
    // Even orders have two lines, the rest none.
    load(
        "INSERT INTO lines (order_id, line_no, qty) VALUES (?, ?, ?)",
        (1..=order_id)
            .filter(|id| id % 2 == 0)
            .flat_map(|id| {
                (1..=2).map(move |line| {
                    vec![
                        Value::Int64(id),
                        Value::Int64(line),
                        Value::Int64(id + line),
                    ]
                })
            })
            .collect(),
    );
    session.execute("COMMIT", &[]).unwrap();
    session.set_plan_controls(PlanControls {
        disable_join_lookup,
        ..Default::default()
    });
    (engine, session)
}

fn bag(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    let mut rows: Vec<Vec<Value>> = rows
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect();
    rows.sort_by_key(|row| format!("{row:?}"));
    rows
}

const QUERIES: &[&str] = &[
    "SELECT c.id, o.id FROM customers c LEFT JOIN orders o ON o.customer_id = c.id",
    "SELECT c.id, o.id, o.amount FROM customers c LEFT JOIN orders o ON o.customer_id = c.id AND o.amount > 50",
    "SELECT c.id, o.id, l.line_no, l.qty FROM customers c LEFT JOIN orders o ON o.customer_id = c.id LEFT JOIN lines l ON l.order_id = o.id",
    "SELECT c.id, o.id, l.line_no FROM customers c LEFT JOIN orders o ON o.customer_id = c.id LEFT JOIN lines l ON l.order_id = o.id WHERE c.id = 7",
    "SELECT c.id FROM customers c LEFT JOIN orders o ON o.customer_id = c.id WHERE o.id IS NULL",
    "SELECT COUNT(*) FROM customers c LEFT JOIN orders o ON o.customer_id = c.id",
    "SELECT c.region, COUNT(o.id) FROM customers c LEFT JOIN orders o ON o.customer_id = c.id GROUP BY c.region",
    "SELECT o.id, l.qty FROM orders o LEFT JOIN lines l ON l.order_id = o.id WHERE o.customer_id IS NULL OR o.id < 40",
];

#[test]
fn left_joins_through_index_match_hash_joins() {
    for (config, int_type) in [
        (SessionConfig::oracle(), "NUMBER"),
        (SessionConfig::mysql(), "INT"),
    ] {
        let (_indexed_engine, mut indexed) = fixture(config.clone(), int_type, false);
        let (_hashed_engine, mut hashed) = fixture(config, int_type, true);
        for sql in QUERIES {
            let lookups_before = indexed.plan_stats().join_lookup_scans;
            let got = bag(indexed.execute(sql, &[]).unwrap());
            let lookups = indexed.plan_stats().join_lookup_scans - lookups_before;
            let expected = bag(hashed.execute(sql, &[]).unwrap());
            assert_eq!(got, expected, "{int_type}: {sql}");
            assert!(!got.is_empty(), "{sql} returned nothing");
            // A key selects the driving customer: probe. A whole table drives:
            // hash the inner side once.
            if sql.contains("WHERE c.id =") {
                assert!(lookups > 0, "{int_type}: {sql} did not probe the index");
            } else if sql.starts_with("SELECT c.") {
                assert_eq!(
                    lookups, 0,
                    "{int_type}: {sql} probed per row of a whole table"
                );
            }
        }
        // The anti-join shape keeps exactly the customers without orders.
        let missing = bag(indexed.execute(QUERIES[4], &[]).unwrap());
        assert_eq!(missing.len() as i64, CUSTOMERS / 3);
    }
}

/// A WHERE conjunct on the first relation of LEFT joins selects its rows
/// before the joins: one point read and one probe per joined table, not a
/// scan of the first table with a probe for each of its rows.
#[test]
fn filter_on_preserved_side_reads_one_row() {
    for (config, int_type) in [
        (SessionConfig::oracle(), "NUMBER"),
        (SessionConfig::mysql(), "INT"),
    ] {
        let (_engine, mut session) = fixture(config, int_type, false);
        let prepared = session
            .prepare("SELECT c.id, o.id, l.line_no FROM customers c LEFT JOIN orders o ON o.customer_id = c.id LEFT JOIN lines l ON l.order_id = o.id WHERE c.id = ?")
            .unwrap();
        for customer in [7, 8, 9] {
            let before = session.plan_stats();
            let rows = bag(session
                .execute_prepared(&prepared, &[Value::Int64(customer)])
                .unwrap());
            let after = session.plan_stats();
            assert!(!rows.is_empty());
            assert_eq!(
                after.full_scans - before.full_scans,
                0,
                "{int_type} {customer}"
            );
            assert_eq!(
                after.point_scans - before.point_scans,
                1,
                "{int_type} {customer}"
            );
            assert!(
                after.index_scans - before.index_scans <= 3,
                "{int_type} {customer}"
            );
        }
    }
}
