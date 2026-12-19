//! MERGE reads the target rows its source keys select, and a correlated
//! subquery in MySQL reaches its table through the correlated key. Results
//! are checked against the expected final state; access is checked through
//! the plan counters where the read is instrumented.

use trixdb_core::Value;
use trixdb_engine::result::Execution;
use trixdb_sql::{Engine, EngineExt, Outcome, Session, SessionConfig};

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn query(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    rows(session.execute(sql, &[]).unwrap())
}

fn int(value: i64) -> Value {
    Value::Int64(value)
}

fn oracle() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE counters (id NUMBER PRIMARY KEY, hits NUMBER)",
        "CREATE TABLE labels (code CHAR(4) PRIMARY KEY, n NUMBER)",
        "CREATE TABLE incoming (id NUMBER, delta NUMBER)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    let insert = session
        .prepare("INSERT INTO counters (id, hits) VALUES (?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=100).map(|id| vec![int(id), int(0)]).collect();
    session.execute_many(&insert, &batch).unwrap();
    session
        .execute("INSERT INTO labels VALUES ('ab', 1)", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    (engine, session)
}

const UPSERT: &str = "MERGE INTO counters t USING (SELECT ? AS id FROM DUAL) s ON (t.id = s.id) \
    WHEN MATCHED THEN UPDATE SET t.hits = t.hits + 1 WHEN NOT MATCHED THEN INSERT (id, hits) VALUES (s.id, 1)";

#[test]
fn keyed_merge_updates_and_inserts_like_a_full_read() {
    let (_engine, mut session) = oracle();
    let upsert = session.prepare(UPSERT).unwrap();
    for id in [5, 5, 7, 200, 200, 5] {
        session.execute_prepared(&upsert, &[int(id)]).unwrap();
    }
    // A NULL key matches nothing; inserting it violates the primary key.
    assert!(session.execute_prepared(&upsert, &[Value::Null]).is_err());
    assert_eq!(
        query(
            &mut session,
            "SELECT id, hits FROM counters WHERE hits > 0 ORDER BY id"
        ),
        vec![
            vec![int(5), int(3)],
            vec![int(7), int(1)],
            vec![int(200), int(2)],
        ]
    );

    // Several source rows, some matching, one key twice.
    for (id, delta) in [(1, 10), (2, 20), (300, 30), (301, 31)] {
        session
            .execute(&format!("INSERT INTO incoming VALUES ({id}, {delta})"), &[])
            .unwrap();
    }
    session
        .execute(
            "MERGE INTO counters t USING incoming s ON (t.id = s.id) \
             WHEN MATCHED THEN UPDATE SET t.hits = s.delta WHEN NOT MATCHED THEN INSERT (id, hits) VALUES (s.id, s.delta)",
            &[],
        )
        .unwrap();
    assert_eq!(
        query(
            &mut session,
            "SELECT id, hits FROM counters WHERE id IN (1, 2, 300, 301) ORDER BY id"
        ),
        vec![
            vec![int(1), int(10)],
            vec![int(2), int(20)],
            vec![int(300), int(30)],
            vec![int(301), int(31)],
        ]
    );
    session
        .execute("INSERT INTO incoming VALUES (1, 99)", &[])
        .unwrap();
    let unstable = session.execute(
        "MERGE INTO counters t USING incoming s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET t.hits = s.delta",
        &[],
    );
    assert!(
        unstable.is_err(),
        "two source rows for one target row must be refused"
    );

    // An ON condition on a column without a key still finds its rows: 20 is
    // held already, 77 is not.
    for hits in [20, 77] {
        session
            .execute(
                &format!(
                    "MERGE INTO counters t USING (SELECT {hits} AS h FROM DUAL) s ON (t.hits = s.h) \
                     WHEN NOT MATCHED THEN INSERT (id, hits) VALUES ({hits} + 1000, s.h)"
                ),
                &[],
            )
            .unwrap();
    }
    assert_eq!(
        query(&mut session, "SELECT id FROM counters WHERE id > 1000"),
        vec![vec![int(1077)]]
    );

    // Blank-padded keys take the whole-table read and still match.
    session
        .execute(
            "MERGE INTO labels t USING (SELECT 'ab  ' AS code FROM DUAL) s ON (t.code = s.code) \
             WHEN MATCHED THEN UPDATE SET t.n = t.n + 1 WHEN NOT MATCHED THEN INSERT (code, n) VALUES (s.code, 100)",
            &[],
        )
        .unwrap();
    assert_eq!(
        query(&mut session, "SELECT n FROM labels"),
        vec![vec![int(2)]]
    );
}

#[cfg(feature = "test-support")]
#[test]
fn mysql_correlated_subquery_probes_its_key() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE customers (id INT PRIMARY KEY)",
        "CREATE TABLE orders (id INT PRIMARY KEY, customer_id INT, amount INT)",
        "CREATE INDEX orders_customer ON orders (customer_id)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    session.execute("START TRANSACTION", &[]).unwrap();
    let insert = session
        .prepare("INSERT INTO customers (id) VALUES (?)")
        .unwrap();
    session
        .execute_many(
            &insert,
            &(1..=500).map(|id| vec![int(id)]).collect::<Vec<_>>(),
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO orders (id, customer_id, amount) VALUES (?, ?, ?)")
        .unwrap();
    let orders: Vec<Vec<Value>> = (1..=2000)
        .map(|id| vec![int(id), int(1 + id % 400), int(id % 97)])
        .collect();
    session.execute_many(&insert, &orders).unwrap();
    session.execute("COMMIT", &[]).unwrap();

    let sql = "SELECT c.id, (SELECT MAX(o.amount) FROM orders o WHERE o.customer_id = c.id) \
               FROM customers c WHERE c.id BETWEEN ? AND ? ORDER BY c.id";
    let prepared = session.prepare(sql).unwrap();
    let before = session.plan_stats();
    let got = rows(
        session
            .execute_prepared(&prepared, &[int(395), int(405)])
            .unwrap(),
    );
    let after = session.plan_stats();
    let expected: Vec<Vec<Value>> = (395..=405)
        .map(|customer| {
            let best = (1..=2000)
                .filter(|id| 1 + id % 400 == customer)
                .map(|id| id % 97)
                .max();
            vec![int(customer), best.map_or(Value::Null, int)]
        })
        .collect();
    assert_eq!(got, expected);
    assert_eq!(
        after.full_scans - before.full_scans,
        0,
        "the subquery read every order for some customer"
    );
    // Counters do reach the subquery's reads: one index probe per customer.
    assert!(
        after.index_scans - before.index_scans >= 11,
        "{before:?} {after:?}"
    );
}
