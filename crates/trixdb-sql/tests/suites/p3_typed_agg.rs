//! P3.2 typed aggregate states: the integer fast path must be bit-identical
//! to the generic pairwise left-fold â€” same results, same overflow error
//! positions, same mixed-type coercion order, same NULL handling.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn insert_rows(session: &mut trixdb_sql::Session, rows: &[(i64, Value)]) {
    let insert = session
        .prepare("INSERT INTO t (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = rows
        .iter()
        .map(|(id, v)| vec![Value::Int64(*id), v.clone()])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
}

/// Extract a single-value result, propagating mid-stream errors honestly
/// (E4 laziness): evaluation errors surface during collection, so the
/// error must propagate rather than panic inside a map closure.
fn scalar(result: Execution) -> Result<Value, trixdb_core::DbError> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    Ok(rows.into_rows()?[0].values[0].clone())
}

async fn sum_of(
    session: &mut trixdb_sql::Session,
    expr: &str,
) -> Result<Value, trixdb_core::DbError> {
    scalar(session.execute(&format!("SELECT SUM({expr}) FROM t"), &[]).await?)
}

#[tokio::test]
async fn integer_sum_exact_large_batch() {
    let mut session = fixture().await;
    let rows: Vec<(i64, Value)> = (1..=2000)
        .map(|i| (i, Value::Int64(i * 7 - 3000)))
        .collect();
    insert_rows(&mut session, &rows).await;
    let expected: i64 = (1..=2000i64).map(|i| i * 7 - 3000).sum();
    let result = sum_of(&mut session, "v").await.unwrap();
    assert_eq!(result, Value::Int64(expected));
}

#[tokio::test]
async fn integer_sum_overflow_errors() {
    let mut session = fixture().await;
    insert_rows(
        &mut session,
        &[(1, Value::Int64(i64::MAX - 1)), (2, Value::Int64(10))],
    )
    .await;
    let result = sum_of(&mut session, "v").await;
    assert!(
        result.is_err(),
        "overflowing sum must error, got {result:?}"
    );
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("integer arithmetic overflow"),
        "unexpected error: {message}"
    );
}

#[tokio::test]
async fn integer_sum_exactly_at_boundary_succeeds() {
    let mut session = fixture().await;
    insert_rows(
        &mut session,
        &[(1, Value::Int64(i64::MAX - 1)), (2, Value::Int64(1))],
    )
    .await;
    let result = sum_of(&mut session, "v").await.unwrap();
    assert_eq!(result, Value::Int64(i64::MAX));
}

#[tokio::test]
async fn nulls_are_skipped_in_sum_and_count() {
    let mut session = fixture().await;
    insert_rows(
        &mut session,
        &[
            (1, Value::Int64(5)),
            (2, Value::Null),
            (3, Value::Int64(7)),
            (4, Value::Null),
        ],
    )
    .await;
    assert_eq!(sum_of(&mut session, "v").await.unwrap(), Value::Int64(12));
    let count = scalar(session.execute("SELECT COUNT(v) FROM t", &[]).await.unwrap()).unwrap();
    assert_eq!(count, Value::Int64(2));
}

#[tokio::test]
async fn empty_set_sum_is_null_count_zero() {
    let mut session = fixture().await;
    assert_eq!(sum_of(&mut session, "v").await.unwrap(), Value::Null);
    let count = scalar(session.execute("SELECT COUNT(*) FROM t", &[]).await.unwrap()).unwrap();
    assert_eq!(count, Value::Int64(0));
}

#[tokio::test]
async fn expression_input_uses_generic_path() {
    let mut session = fixture().await;
    insert_rows(&mut session, &[(1, Value::Int64(3)), (2, Value::Int64(4))]).await;
    // SUM(v*2) â€” not a bare column â€” must still compute exactly.
    assert_eq!(sum_of(&mut session, "v*2").await.unwrap(), Value::Int64(14));
}

#[tokio::test]
async fn avg_of_integers_is_decimal_division() {
    let mut session = fixture().await;
    insert_rows(&mut session, &[(1, Value::Int64(10)), (2, Value::Int64(7))]).await;
    let result = scalar(session.execute("SELECT AVG(v) FROM t", &[]).await.unwrap()).unwrap();
    // 17/2 = 8.5 in decimal arithmetic.
    let Value::Decimal(d) = result else {
        panic!("avg must be decimal, got {result:?}")
    };
    assert_eq!(d, rust_decimal::Decimal::new(85, 1));
}

#[tokio::test]
async fn negative_and_positive_ints_fold_exactly() {
    let mut session = fixture().await;
    insert_rows(
        &mut session,
        &[
            (1, Value::Int64(-100)),
            (2, Value::Int64(40)),
            (3, Value::Int64(-5)),
            (4, Value::Int64(65)),
        ],
    )
    .await;
    assert_eq!(sum_of(&mut session, "v").await.unwrap(), Value::Int64(0));
}

#[tokio::test]
async fn single_row_sum_and_avg() {
    let mut session = fixture().await;
    insert_rows(&mut session, &[(1, Value::Int64(42))]).await;
    assert_eq!(sum_of(&mut session, "v").await.unwrap(), Value::Int64(42));
    let avg = scalar(session.execute("SELECT AVG(v) FROM t", &[]).await.unwrap()).unwrap();
    let Value::Decimal(d) = avg else {
        panic!("avg must be decimal, got {avg:?}")
    };
    assert_eq!(d, rust_decimal::Decimal::new(42, 0));
}

#[tokio::test]
async fn grouped_aggregation_still_correct() {
    let mut session = fixture().await;
    session
        .execute(
            "CREATE TABLE g (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let insert = session
        .prepare("INSERT INTO g (id, k, v) VALUES (?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=100)
        .map(|i| vec![Value::Int64(i), Value::Int64(i % 3), Value::Int64(i * 2)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let Outcome::Rows(rows) = session
        .execute("SELECT k, SUM(v) FROM g GROUP BY k ORDER BY k", &[])
        .await
        .unwrap().outcome
    else {
        panic!()
    };
    let rows = rows.into_rows().unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        let Value::Int64(k) = row.values[0] else {
            panic!()
        };
        let Value::Int64(sum) = row.values[1] else {
            panic!()
        };
        let expected: i64 = (1..=100i64).filter(|i| i % 3 == k).map(|i| i * 2).sum();
        assert_eq!(sum, expected, "group {k}");
    }
}
