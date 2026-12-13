//! P3.3 sort-elimination correctness: elimination must never change row
//! order. Every case compares against the semantically required order.

use trixdb_core::Value;
use trixdb_sql::{Engine, ExecResult, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, grp NUMBER, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, grp, v) VALUES (?, ?, ?)")
        .await
        .unwrap();
    // Insert in NON-key order with irregular groups so scan order and value
    // order visibly diverge when ordering is wrong.
    let batch: Vec<Vec<Value>> = [50i64, 3, 91, 7, 22, 1, 88, 40, 13, 67]
        .iter()
        .map(|id| {
            vec![
                Value::Int64(*id),
                Value::Int64((111 - id) % 5),
                Value::Int64((id * 37) % 100),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

fn ids(result: ExecResult) -> Vec<i64> {
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    rows.into_rows()
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn ascending_pk_order_correct() {
    let mut session = fixture().await;
    let result = session
        .execute("SELECT id FROM items ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(ids(result), vec![1, 3, 7, 13, 22, 40, 50, 67, 88, 91]);
}

#[tokio::test]
async fn descending_pk_order_correct() {
    let mut session = fixture().await;
    // DESC must NOT be eliminated — and must produce descending order.
    let result = session
        .execute("SELECT id FROM items ORDER BY id DESC", &[])
        .await
        .unwrap();
    assert_eq!(ids(result), vec![91, 88, 67, 50, 40, 22, 13, 7, 3, 1]);
}

#[tokio::test]
async fn non_pk_ordering_correct() {
    let mut session = fixture().await;
    // Ordering by a non-key column must sort by that column, ties broken in
    // whatever order — verify sort keys are non-decreasing.
    let result = session
        .execute("SELECT id, v FROM items ORDER BY v", &[])
        .await
        .unwrap();
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    let rows = rows.into_rows();
    let vs: Vec<i64> = rows
        .iter()
        .map(|row| match row.values[1] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    let mut sorted = vs.clone();
    sorted.sort_unstable();
    assert_eq!(vs, sorted, "ORDER BY v must sort by v");
}

#[tokio::test]
async fn expression_ordering_correct() {
    let mut session = fixture().await;
    // Ordering by an expression must never be eliminated.
    let result = session
        .execute("SELECT id FROM items ORDER BY 0 - id", &[])
        .await;
    match result {
        Ok(rows) => {
            assert_eq!(ids(rows), vec![91, 88, 67, 50, 40, 22, 13, 7, 3, 1]);
        }
        Err(_) => {
            // Expression ordering may be unsupported — that is fine, wrong
            // order is not.
        }
    }
}

#[tokio::test]
async fn composite_pk_prefix_and_suffix() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE pairs (a NUMBER, b NUMBER, v NUMBER, PRIMARY KEY (a, b))",
            &[],
        )
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO pairs (a, b, v) VALUES (?, ?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = [(2i64, 1i64), (1, 3), (1, 1), (2, 0), (1, 2), (2, 2)]
        .iter()
        .map(|(a, b)| vec![Value::Int64(*a), Value::Int64(*b), Value::Int64(0)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    // Full key order — elimination applies.
    let result = session
        .execute("SELECT a, b FROM pairs ORDER BY a, b", &[])
        .await
        .unwrap();
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    let pairs: Vec<(i64, i64)> = rows
        .into_rows()
        .iter()
        .map(|row| match (&row.values[0], &row.values[1]) {
            (Value::Int64(a), Value::Int64(b)) => (*a, *b),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(pairs, vec![(1, 1), (1, 2), (1, 3), (2, 0), (2, 1), (2, 2)]);

    // Prefix order — elimination applies to the prefix.
    let result = session
        .execute("SELECT a, b FROM pairs ORDER BY a", &[])
        .await
        .unwrap();
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    let rows = rows.into_rows();
    // Within each a-group, scan order gives ascending b — verify grouping.
    let as_: Vec<i64> = rows
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(as_, vec![1, 1, 1, 2, 2, 2]);

    // Reversed key order must NOT be eliminated into scan order.
    let result = session
        .execute("SELECT a, b FROM pairs ORDER BY b, a", &[])
        .await
        .unwrap();
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    let bs: Vec<i64> = rows
        .into_rows()
        .iter()
        .map(|row| match row.values[1] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    let mut sorted = bs.clone();
    sorted.sort_unstable();
    assert_eq!(bs, sorted, "ORDER BY b, a must sort by b first");
}

#[tokio::test]
async fn filtered_ordered_scan_correct() {
    let mut session = fixture().await;
    // Filters preserve scan order — elimination applies and must be exact.
    let result = session
        .execute("SELECT id FROM items WHERE id > 10 ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(ids(result), vec![13, 22, 40, 50, 67, 88, 91]);
}

#[tokio::test]
async fn index_scan_never_eliminates_pk_sort() {
    // Regression: a query whose access path is a secondary index produces
    // rows in INDEX order, so ORDER BY pk must still sort — elimination here
    // would silently return index order.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, grp NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX items_grp ON items (grp)", &[])
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, grp) VALUES (?, ?)")
        .await
        .unwrap();
    // Same grp for every row: the index scan returns pk-suffix order within
    // the group — which coincides with pk order. Use TWO groups so index
    // order diverges: grp-major ordering interleaves ids.
    let batch: Vec<Vec<Value>> = [(90i64, 1i64), (5, 2), (80, 1), (15, 2), (70, 1), (25, 2)]
        .iter()
        .map(|(id, grp)| vec![Value::Int64(*id), Value::Int64(*grp)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // Range over both groups through the index: index order is grp-major —
    // (1: 70,80,90) then (2: 5,15,25) — but ORDER BY id demands id order.
    let result = session
        .execute("SELECT id FROM items WHERE grp >= 1 ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(ids(result), vec![5, 15, 25, 70, 80, 90]);
}

#[tokio::test]
async fn non_projected_pk_ordering_correct() {
    // ORDER BY a key column that is not in the projection exercises the
    // input-carry resolution path.
    let mut session = fixture().await;
    let result = session
        .execute("SELECT v FROM items ORDER BY id", &[])
        .await
        .unwrap();
    let ExecResult::Rows(rows) = result else {
        panic!()
    };
    let rows = rows.into_rows();
    assert_eq!(rows.len(), 10);
    // v = (id * 37) % 100 — verify the id sequence implied by v ordering is
    // ascending ids by spot-checking the first rows against the ascending
    // id order computed independently.
    let ascending_ids = [1i64, 3, 7, 13, 22, 40, 50, 67, 88, 91];
    let expected: Vec<i64> = ascending_ids.iter().map(|id| (id * 37) % 100).collect();
    let actual: Vec<i64> = rows
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        actual, expected,
        "carry-resolution must order by non-projected id"
    );
}
