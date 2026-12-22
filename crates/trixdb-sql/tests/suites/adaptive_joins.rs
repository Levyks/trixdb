//! A join that probes its inner table goes on as a hash join once probing has
//! cost as much, without statistics. Rows and their order must not tell.

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, EngineExt as _, Session, SessionConfig};

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    let rows = rows.into_rows().unwrap();
    rows.into_iter().map(|row| row.values).collect()
}

/// 6000 orders in three widths of customer ids: some repeat, some are NULL,
/// some name nobody. 1500 customers, the last ones not committed.
fn seed(session: &mut Session) {
    for sql in [
        "CREATE TABLE customers(id NUMBER PRIMARY KEY, city VARCHAR2(20), rank NUMBER)",
        "CREATE INDEX customers_rank ON customers(rank)",
        "CREATE TABLE orders(id NUMBER PRIMARY KEY, customer NUMBER, total NUMBER(10,2))",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 0..6000i64 {
        let customer = match id % 11 {
            0 => Value::Null,
            1 => Value::Int64(5000 + id),
            _ => Value::Int64(id * 7 % 1500),
        };
        let total = Value::Decimal(format!("{}.5", id % 90).parse().unwrap());
        session
            .execute(
                "INSERT INTO orders VALUES(?, ?, ?)",
                &[Value::Int64(id), customer, total],
            )
            .unwrap();
    }
    for id in 0..1500i64 {
        if id == 1400 {
            session.execute("COMMIT", &[]).unwrap();
        }
        session
            .execute(
                "INSERT INTO customers VALUES(?, ?, ?)",
                &[
                    Value::Int64(id),
                    Value::Varchar(format!("city {}", id % 13)),
                    Value::Int64(id % 700),
                ],
            )
            .unwrap();
    }
}

fn check(engine: &Engine) {
    let mut session = engine.session(SessionConfig::oracle());
    seed(&mut session);
    // (query, whether the outer side is large enough to switch)
    for (sql, switches) in [
        // One inner row at most, wanted whole.
        (
            "SELECT o.id, c.city FROM orders o JOIN customers c ON c.id = o.customer",
            true,
        ),
        (
            "SELECT o.id, c.city FROM orders o LEFT JOIN customers c ON c.id = o.customer \
             AND c.rank < 400",
            true,
        ),
        (
            "SELECT o.id, c.city FROM orders o JOIN customers c ON c.id = o.customer \
             WHERE c.city = 'city 4'",
            true,
        ),
        // Several inner rows, found through an index.
        (
            "SELECT o.id, c.id FROM orders o JOIN customers c ON c.rank = o.customer",
            true,
        ),
        (
            "SELECT o.id, c.id FROM orders o JOIN customers c ON c.rank = o.customer \
             AND c.id + o.id > 900 WHERE o.total > 3",
            true,
        ),
        // Few outer rows go on probing.
        (
            "SELECT o.id, c.id FROM orders o JOIN customers c ON c.rank = o.customer \
             WHERE o.id < 900",
            false,
        ),
    ] {
        let ordered = format!("{sql} ORDER BY 1, 2");
        session.set_plan_controls(PlanControls {
            disable_join_lookup: true,
            ..PlanControls::default()
        });
        let expected = rows(&mut session, &ordered);
        session.set_plan_controls(PlanControls::default());
        session.reset_plan_stats();
        assert_eq!(rows(&mut session, &ordered), expected, "{sql}");
        assert_eq!(
            session.plan_stats().adaptive_hash_joins,
            u64::from(switches),
            "{sql}"
        );
        // Switching keeps the outer rows in their own order.
        let plain = rows(&mut session, sql);
        assert_eq!(plain.len(), expected.len(), "{sql}");
        assert!(
            !switches
                || plain.is_sorted_by_key(|row| match row[0] {
                    Value::Int64(id) => id,
                    ref other => panic!("{other:?}"),
                })
        );
    }
}

#[test]
fn a_probing_join_goes_on_by_hash_in_memory() {
    check(&Engine::in_memory().unwrap());
}

#[test]
fn a_probing_join_goes_on_by_hash_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    check(&Engine::open(dir.path().join("db")).unwrap());
}
