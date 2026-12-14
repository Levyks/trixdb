//! P3.3 sort-elimination correctness: elimination must never change row
//! order. Every case compares against the semantically required order.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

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

fn ids(result: Execution) -> Vec<i64> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    rows.into_rows().unwrap()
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
    // DESC must NOT be eliminated â€” and must produce descending order.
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
    // whatever order â€” verify sort keys are non-decreasing.
    let result = session
        .execute("SELECT id, v FROM items ORDER BY v", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let rows = rows.into_rows().unwrap();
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
            // Expression ordering may be unsupported â€” that is fine, wrong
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

    // Full key order â€” elimination applies.
    let result = session
        .execute("SELECT a, b FROM pairs ORDER BY a, b", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let pairs: Vec<(i64, i64)> = rows
        .into_rows().unwrap()
        .iter()
        .map(|row| match (&row.values[0], &row.values[1]) {
            (Value::Int64(a), Value::Int64(b)) => (*a, *b),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(pairs, vec![(1, 1), (1, 2), (1, 3), (2, 0), (2, 1), (2, 2)]);

    // Prefix order â€” elimination applies to the prefix.
    let result = session
        .execute("SELECT a, b FROM pairs ORDER BY a", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let rows = rows.into_rows().unwrap();
    // Within each a-group, scan order gives ascending b â€” verify grouping.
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
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let bs: Vec<i64> = rows
        .into_rows().unwrap()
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
    // Filters preserve scan order â€” elimination applies and must be exact.
    let result = session
        .execute("SELECT id FROM items WHERE id > 10 ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(ids(result), vec![13, 22, 40, 50, 67, 88, 91]);
}

#[tokio::test]
async fn index_scan_never_eliminates_pk_sort() {
    // Regression: a query whose access path is a secondary index produces
    // rows in INDEX order, so ORDER BY pk must still sort â€” elimination here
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
    // the group â€” which coincides with pk order. Use TWO groups so index
    // order diverges: grp-major ordering interleaves ids.
    let batch: Vec<Vec<Value>> = [(90i64, 1i64), (5, 2), (80, 1), (15, 2), (70, 1), (25, 2)]
        .iter()
        .map(|(id, grp)| vec![Value::Int64(*id), Value::Int64(*grp)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    // Range over both groups through the index: index order is grp-major â€”
    // (1: 70,80,90) then (2: 5,15,25) â€” but ORDER BY id demands id order.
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
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    let rows = rows.into_rows().unwrap();
    assert_eq!(rows.len(), 10);
    // v = (id * 37) % 100 â€” verify the id sequence implied by v ordering is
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

// ---- P3.1.3 reverse-scan adversarial battery ----

async fn big_fixture(rows: i64) -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE big (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO big (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    // Insert in scrambled order so physical write order never coincides
    // with key order.
    let mut order: Vec<i64> = (1..=rows).collect();
    order.rotate_left((97 % rows) as usize);
    order.reverse();
    let batch: Vec<Vec<Value>> = order
        .iter()
        .map(|id| vec![Value::Int64(*id), Value::Int64(id * 7 % 1000)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

#[tokio::test]
async fn descending_scan_exact_across_chunk_boundaries() {
    // 300 rows straddle the 128-row scan chunk twice. Every key must arrive
    // exactly once, strictly descending â€” validating the exclusive upper
    // bound resume skips nothing and re-emits nothing.
    let rows = 300i64;
    let mut session = big_fixture(rows).await;
    let result = session
        .execute("SELECT id FROM big ORDER BY id DESC", &[])
        .await
        .unwrap();
    let got = ids(result);
    let expected: Vec<i64> = (1..=rows).rev().collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn descending_with_predicate_range_exact() {
    // A bounded range scan in reverse: only keys inside the predicate range,
    // descending, exactly once.
    let rows = 300i64;
    let mut session = big_fixture(rows).await;
    let result = session
        .execute(
            "SELECT id FROM big WHERE id >= 50 AND id < 250 ORDER BY id DESC",
            &[],
        )
        .await
        .unwrap();
    let got = ids(result);
    let expected: Vec<i64> = (50..250).rev().collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn descending_fetch_first_returns_top_keys() {
    let rows = 300i64;
    let mut session = big_fixture(rows).await;
    let result = session
        .execute(
            "SELECT id FROM big ORDER BY id DESC FETCH FIRST 10 ROWS ONLY",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(ids(result), (291..=300).rev().collect::<Vec<_>>());
}

#[tokio::test]
async fn rownum_numbering_unaffected_by_desc_order() {
    // ROWNUM numbers rows in scan production order BEFORE the sort. With
    // reversal forbidden under needs_rownum, rownum 1 must be the smallest
    // key (forward scan), even though final output is descending.
    let rows = 50i64;
    let mut session = big_fixture(rows).await;
    let result = session
        .execute(
            "SELECT id, ROWNUM FROM big WHERE ROWNUM <= 5 ORDER BY id DESC",
            &[],
        )
        .await
        .unwrap();
    let Outcome::Rows(rows_out) = result.outcome else {
        panic!()
    };
    let pairs: Vec<(i64, i64)> = rows_out
        .into_rows().unwrap()
        .iter()
        .map(|row| match (&row.values[0], &row.values[1]) {
            (Value::Int64(id), Value::Int64(rn)) => (*id, *rn),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    // The first five rows of the FORWARD scan numbered 1..5, output
    // descending: ids 5,4,3,2,1 carrying rownums 5,4,3,2,1 respectively.
    assert_eq!(
        pairs,
        vec![(5, 5), (4, 4), (3, 3), (2, 2), (1, 1)],
        "ROWNUM must follow forward scan production order"
    );
}

#[tokio::test]
async fn mixed_direction_keys_keep_correct_order() {
    // ORDER BY id DESC, v ASC can never match a single scan direction: the
    // sort must remain â€” and produce correct results.
    let rows = 60i64;
    let mut session = big_fixture(rows).await;
    let result = session
        .execute("SELECT id, v FROM big ORDER BY id DESC, v ASC", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows_out) = result.outcome else {
        panic!()
    };
    let got: Vec<i64> = rows_out
        .into_rows().unwrap()
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    let expected: Vec<i64> = (1..=rows).rev().collect();
    assert_eq!(got, expected, "id DESC dominates; v ties impossible here");
}

#[tokio::test]
async fn descending_scan_sees_uncommitted_overlay() {
    // The reverse overlay merge: rows written in the same transaction must
    // appear in reverse scans before commit.
    let rows = 140i64;
    let mut session = big_fixture(rows).await;
    session
        .execute("INSERT INTO big (id, v) VALUES (500, 1)", &[])
        .await
        .unwrap();
    let result = session
        .execute(
            "SELECT id FROM big ORDER BY id DESC FETCH FIRST 3 ROWS ONLY",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(ids(result), vec![500, rows, rows - 1]);
    session.execute("ROLLBACK", &[]).await.unwrap();
}

/// Performance regression pin (P3.1.3): ORDER BY pk DESC FETCH FIRST must
/// stream the reverse scan â€” touching only the rows it returns â€” never
/// materialize-and-sort the table. The structural proof is a ratio against
/// the full descending scan over the same table in the same session:
/// machine speed and noise cancel out, while a materializing plan costs the
/// whole scan plus sort regardless of the limit. This test exists because
/// the elimination once regressed silently for months: every correctness
/// test kept passing while the optimization was dead.
#[tokio::test]
async fn descending_fetch_first_is_bounded_work_not_full_sort() {
    let rows = 20_000i64;
    let mut session = big_fixture(rows).await;

    // Control: full descending scan+sort cost on this table.
    let full_start = std::time::Instant::now();
    let result = session
        .execute("SELECT id FROM big ORDER BY id DESC", &[])
        .await
        .unwrap();
    assert_eq!(ids(result).len(), rows as usize);
    let full_elapsed = full_start.elapsed();

    // Measured: warm repetitions of the fetch-first shape.
    let mut best = std::time::Duration::MAX;
    for _ in 0..10 {
        let start = std::time::Instant::now();
        let result = session
            .execute(
                "SELECT id FROM big ORDER BY id DESC FETCH FIRST 10 ROWS ONLY",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(ids(result).len(), 10);
        best = best.min(start.elapsed());
    }
    assert!(
        best < full_elapsed / 10,
        "fetch-first-10 ({best:?}) must be bounded well below the full scan+sort ({full_elapsed:?}) â€” \
         a ratio near 1 means the reverse-scan elimination regressed to materialize-and-sort"
    );
}
