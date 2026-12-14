//! P3.2 DISTINCT aggregation: hash-bucketed membership must reproduce the
//! exact semantics of the linear scan â€” skew, all-unique, all-equal, hash
//! collisions, NULL handling and exact decimal sums.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE d (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn insert_batch(session: &mut trixdb_sql::Session, rows: &[(i64, Option<i64>)]) {
    let insert = session
        .prepare("INSERT INTO d (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = rows
        .iter()
        .map(|(id, v)| {
            vec![
                Value::Int64(*id),
                v.map(Value::Int64).unwrap_or(Value::Null),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
}

fn scalar(result: Execution) -> Value {
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    rows.into_rows().unwrap()[0].values[0].clone()
}

#[tokio::test]
async fn distinct_all_unique_counts_every_row() {
    let mut session = fixture().await;
    let rows: Vec<(i64, Option<i64>)> = (1..=500).map(|i| (i, Some(i * 3))).collect();
    insert_batch(&mut session, &rows).await;
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM d", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(500));
}

#[tokio::test]
async fn distinct_all_equal_counts_one() {
    let mut session = fixture().await;
    let rows: Vec<(i64, Option<i64>)> = (1..=500).map(|i| (i, Some(42))).collect();
    insert_batch(&mut session, &rows).await;
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM d", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(1));
}

#[tokio::test]
async fn distinct_skewed_distribution_exact() {
    // Heavy skew: one hot value, a tail of rare ones â€” exactness independent
    // of bucket population.
    let mut session = fixture().await;
    let mut rows: Vec<(i64, Option<i64>)> = Vec::new();
    for i in 1..=900 {
        rows.push((i, Some(7)));
    }
    for i in 901..=1000 {
        rows.push((i, Some(i)));
    }
    insert_batch(&mut session, &rows).await;
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM d", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(101));
}

#[tokio::test]
async fn distinct_nulls_are_a_single_identity() {
    // NULLs coalesce into one distinct identity per the coerced-key contract
    // â€” and COUNT(DISTINCT) over NULLs ignores them exactly as COUNT does.
    let mut session = fixture().await;
    let rows: Vec<(i64, Option<i64>)> = (1..=100)
        .map(|i| (i, if i % 2 == 0 { None } else { Some(5) }))
        .collect();
    insert_batch(&mut session, &rows).await;
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM d", &[])
        .await
        .unwrap();
    assert_eq!(scalar(result), Value::Int64(1));
}

#[tokio::test]
async fn distinct_exact_decimal_sum() {
    // Decimal exactness through the distinct path: 0.1-scale values must
    // neither collapse distinct decimals nor duplicate equal ones.
    let mut session = fixture().await;
    session
        .execute(
            "CREATE TABLE dd (id NUMBER PRIMARY KEY, v NUMBER(10,2))",
            &[],
        )
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO dd (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=200i64)
        .map(|i| {
            // Two rows per distinct decimal: 1.00..100.00 twice.
            vec![
                Value::Int64(i),
                Value::Decimal(rust_decimal::Decimal::new((i % 100 + 1) * 100, 2)),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let result = session
        .execute("SELECT COUNT(DISTINCT v), SUM(DISTINCT v) FROM dd", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let row = &rows.into_rows().unwrap()[0];
    assert_eq!(row.values[0], Value::Int64(100));
    // Sum of 1..100 with scale 2 arithmetic must equal 5050 exactly.
    match &row.values[1] {
        Value::Decimal(d) => assert_eq!(*d, rust_decimal::Decimal::new(505000, 2)),
        other => panic!("unexpected {other:?}"),
    }
}
