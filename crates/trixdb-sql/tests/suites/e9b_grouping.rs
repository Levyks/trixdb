//! E9b grouping rewrite regression tests: exact group semantics for the
//! drain-based hash aggregate, the integer-key specialization and the
//! general keyed path.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

fn rows(result: Execution) -> Vec<trixdb_core::Row> {
    match result.outcome {
        Outcome::Rows(rows) => rows.into_rows().unwrap(),
        other => panic!("expected rows, got {other:?}"),
    }
}

async fn setup() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE g (id NUMBER(10) PRIMARY KEY, k NUMBER(10), d NUMBER(10,2), t VARCHAR2(50))",
            &[],
        )
        .await
        .unwrap();
    session
}

#[tokio::test]
async fn integer_groups_exact_counts() {
    let mut session = setup().await;
    // Skewed distribution: key 1 dominates, keys 2..=5 sparse, one NULL key.
    let mut values = Vec::new();
    let mut id = 1i64;
    for _ in 0..100 {
        values.push(format!("({id}, 1, 1.00, 'x')"));
        id += 1;
    }
    for k in 2..=5 {
        for _ in 0..3 {
            values.push(format!("({id}, {k}, 2.00, 'y')"));
            id += 1;
        }
    }
    values.push(format!("({id}, NULL, 3.00, 'z')"));
    session
        .execute(
            &format!("INSERT INTO g VALUES {}", values.join(",")),
            &[],
        )
        .await
        .unwrap();
    let out = rows(
        session
            .execute("SELECT k, COUNT(*) FROM g GROUP BY k ORDER BY k", &[])
            .await
            .unwrap(),
    );
    assert_eq!(out.len(), 6, "five keys plus the NULL group: {out:?}");
    let count_for = |key: &Value| {
        out.iter()
            .find(|row| &row.values[0] == key)
            .map(|row| row.values[1].clone())
    };
    assert_eq!(count_for(&Value::Int64(1)), Some(Value::Int64(100)));
    assert_eq!(count_for(&Value::Int64(2)), Some(Value::Int64(3)));
    assert_eq!(count_for(&Value::Int64(5)), Some(Value::Int64(3)));
    // NULL keys coalesce into a single group.
    assert_eq!(count_for(&Value::Null), Some(Value::Int64(1)));
}

#[tokio::test]
async fn all_distinct_keys_one_group_each() {
    let mut session = setup().await;
    let values: Vec<String> = (1..=200i64)
        .map(|i| format!("({i}, {i}, 1.00, 'x')"))
        .collect();
    session
        .execute(
            &format!("INSERT INTO g VALUES {}", values.join(",")),
            &[],
        )
        .await
        .unwrap();
    let grouped = rows(
        session
            .execute("SELECT k, COUNT(*) FROM g GROUP BY k", &[])
            .await
            .unwrap(),
    );
    assert_eq!(grouped.len(), 200);
    assert!(grouped.iter().all(|row| row.values[1] == Value::Int64(1)));
}

#[tokio::test]
async fn decimal_keys_normalize_into_one_group() {
    let mut session = setup().await;
    // 1, 1.0 and 1.00 are numerically equal: exact decimal grouping must
    // normalize scale and produce ONE group, not three.
    session
        .execute(
            "INSERT INTO g VALUES (1, 1, 1.0, 'a'), (2, 1, 1.00, 'b'), (3, 1, 1.000, 'c'), (4, 1, 2.00, 'd')",
            &[],
        )
        .await
        .unwrap();
    let out = rows(
        session
            .execute("SELECT d, COUNT(*) FROM g GROUP BY d ORDER BY d", &[])
            .await
            .unwrap(),
    );
    assert_eq!(out.len(), 2, "scale-normalized groups: {out:?}");
    assert_eq!(out[0].values[1], Value::Int64(3));
    assert_eq!(out[1].values[1], Value::Int64(1));
}

#[tokio::test]
async fn empty_input_grouped_produces_no_rows() {
    let mut session = setup().await;
    let out = rows(
        session
            .execute("SELECT k, COUNT(*) FROM g GROUP BY k", &[])
            .await
            .unwrap(),
    );
    assert!(out.is_empty());
    // Global aggregation on empty input still emits exactly one row.
    let out = rows(
        session.execute("SELECT COUNT(*) FROM g", &[]).await.unwrap(),
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].values[0], Value::Int64(0));
}

#[tokio::test]
async fn having_and_null_slot() {
    let mut session = setup().await;
    session
        .execute(
            "INSERT INTO g VALUES (1, NULL, 1.00, 'a'), (2, NULL, 1.00, 'b'), (3, 7, 1.00, 'c')",
            &[],
        )
        .await
        .unwrap();
    let out = rows(
        session
            .execute(
                "SELECT k, COUNT(*) FROM g GROUP BY k HAVING COUNT(*) > 1",
                &[],
            )
            .await
            .unwrap(),
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].values[0], Value::Null);
    assert_eq!(out[0].values[1], Value::Int64(2));
}

#[tokio::test]
async fn text_and_multikey_groups() {
    let mut session = setup().await;
    session
        .execute(
            "INSERT INTO g VALUES (1, 1, 1.00, 'a'), (2, 1, 1.00, 'a'), (3, 1, 2.00, 'a'), (4, 2, 1.00, 'b')",
            &[],
        )
        .await
        .unwrap();
    let out = rows(
        session
            .execute(
                "SELECT t, d, COUNT(*) FROM g GROUP BY t, d ORDER BY t, d",
                &[],
            )
            .await
            .unwrap(),
    );
    assert_eq!(out.len(), 3, "composite groups: {out:?}");
    assert_eq!(out[0].values[2], Value::Int64(2));
    assert_eq!(out[1].values[2], Value::Int64(1));
    assert_eq!(out[2].values[2], Value::Int64(1));
}

#[tokio::test]
async fn aggregate_values_correct_across_groups() {
    let mut session = setup().await;
    session
        .execute(
            "INSERT INTO g VALUES (1, 1, 10.00, 'a'), (2, 1, 20.00, 'b'), (3, 2, 5.00, 'c')",
            &[],
        )
        .await
        .unwrap();
    let out = rows(
        session
            .execute(
                "SELECT k, COUNT(*), SUM(d), MIN(d), MAX(d), AVG(d) FROM g GROUP BY k ORDER BY k",
                &[],
            )
            .await
            .unwrap(),
    );
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].values[1], Value::Int64(2));
    assert_eq!(out[1].values[1], Value::Int64(1));
    // Exact decimal sums: 30.00 in group 1, 5.00 in group 2.
    let sum1 = out[0].values[2].clone();
    let sum2 = out[1].values[2].clone();
    assert!(
        matches!(sum1, Value::Decimal(_) | Value::Int64(_) | Value::Float64(_)),
        "sum type: {sum1:?}"
    );
    let as_f64 = |v: &Value| match v {
        Value::Int64(i) => *i as f64,
        Value::Float64(f) => *f,
        Value::Decimal(d) => d.to_string().parse::<f64>().unwrap(),
        other => panic!("not numeric: {other:?}"),
    };
    assert_eq!(as_f64(&sum1), 30.0);
    assert_eq!(as_f64(&sum2), 5.0);
    assert_eq!(as_f64(&out[0].values[5]), 15.0);
}
