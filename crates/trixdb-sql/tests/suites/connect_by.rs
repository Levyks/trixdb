//! Oracle hierarchical queries: CONNECT BY / START WITH / PRIOR / LEVEL.
//! Semantics verified against Oracle's documented behavior: depth-first
//! pre-order emission, siblings in scan order, WHERE filtering the output
//! without trimming traversal, NOCYCLE cutting loop edges, ORA-01436 without
//! it, and the `LEVEL <= n` row-generator idiom over DUAL.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, SessionConfig, prepared::Outcome as Outcome};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE emp (id NUMBER PRIMARY KEY, mgr NUMBER, name VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
    //      1 (root, mgr null)
    //     / \
    //    2   3
    //   /       \
    //  4         5
    for (id, mgr, name) in [
        (1, None, "king"),
        (2, Some(1), "blake"),
        (3, Some(1), "clark"),
        (4, Some(2), "allen"),
        (5, Some(3), "jones"),
    ] {
        let mgr_sql = mgr.map(|m| m.to_string()).unwrap_or("NULL".into());
        session
            .execute(
                &format!("INSERT INTO emp (id, mgr, name) VALUES ({id}, {mgr_sql}, '{name}')"),
                &[],
            )
            .await
            .unwrap();
    }
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    rows.into_rows().unwrap().into_iter().map(|r| r.values).collect()
}

fn int(value: &Value) -> i64 {
    match value {
        Value::Int64(v) => *v,
        Value::Decimal(d) => d.to_string().parse::<f64>().unwrap() as i64,
        other => panic!("expected integer, got {other:?}"),
    }
}

#[tokio::test]
async fn hierarchy_preorder_levels_and_prior() {
    let mut s = fixture().await;
    let result = s
        .execute(
            "SELECT id, mgr, name, LEVEL FROM emp START WITH mgr IS NULL CONNECT BY mgr = PRIOR id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    let shape: Vec<(i64, i64)> = rows
        .iter()
        .map(|row| (int(&row[0]), int(&row[3])))
        .collect();
    // pre-order: 1(1), 2(2), 4(3), 3(2), 5(3) â€” depth first, scan-order siblings.
    assert_eq!(
        shape,
        vec![(1, 1), (2, 2), (4, 3), (3, 2), (5, 3)],
        "hierarchical pre-order with levels"
    );
}

#[tokio::test]
async fn row_generator_idiom_over_dual() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    let result = s
        .execute("SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= 5", &[])
        .await
        .unwrap();
    let rows = rows(result);
    let levels: Vec<i64> = rows.iter().map(|row| int(&row[0])).collect();
    assert_eq!(levels, vec![1, 2, 3, 4, 5], "row generator must yield exactly 5 rows");
}

#[tokio::test]
async fn where_filters_output_without_trimming_traversal() {
    let mut s = fixture().await;
    // Exclude blake (2) with WHERE: his child allen (4) must still appear â€”
    // Oracle evaluates WHERE after hierarchy construction.
    let result = s
        .execute(
            "SELECT id, LEVEL FROM emp WHERE id <> 2 START WITH mgr IS NULL CONNECT BY mgr = PRIOR id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    let ids: Vec<i64> = rows.iter().map(|row| int(&row[0])).collect();
    assert_eq!(ids, vec![1, 4, 3, 5], "allen survives his filtered-out parent");
}

#[tokio::test]
async fn start_with_selects_roots() {
    let mut s = fixture().await;
    let result = s
        .execute(
            "SELECT id, LEVEL FROM emp START WITH id = 2 CONNECT BY mgr = PRIOR id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    let shape: Vec<(i64, i64)> = rows
        .iter()
        .map(|row| (int(&row[0]), int(&row[1])))
        .collect();
    assert_eq!(shape, vec![(2, 1), (4, 2)], "subtree rooted at blake");
}

#[tokio::test]
async fn cycle_without_nocycle_errors() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE cyc (id NUMBER PRIMARY KEY, parent NUMBER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO cyc (id, parent) VALUES (1, 2)", &[]).await.unwrap();
    s.execute("INSERT INTO cyc (id, parent) VALUES (2, 1)", &[]).await.unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    let result = s
        .execute(
            "SELECT id, LEVEL FROM cyc START WITH id = 1 CONNECT BY parent = PRIOR id",
            &[],
        )
        .await;
    // The loop may surface at execute time or at row-pull time depending on
    // where the pipeline materializes; either way ORA-01436 must be the error.
    let err = match result {
        Err(err) => err,
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else {
                panic!("expected rows outcome")
            };
            rows.into_rows().expect_err("cycle must raise ORA-01436")
        }
    };
    assert!(
        err.to_string().contains("CONNECT BY loop"),
        "got {err}"
    );
}

#[tokio::test]
async fn nocycle_cuts_loop_edges() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE cyc2 (id NUMBER PRIMARY KEY, parent NUMBER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO cyc2 (id, parent) VALUES (1, 2)", &[]).await.unwrap();
    s.execute("INSERT INTO cyc2 (id, parent) VALUES (2, 1)", &[]).await.unwrap();
    s.execute("INSERT INTO cyc2 (id, parent) VALUES (3, 1)", &[]).await.unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    let result = s
        .execute(
            "SELECT id, LEVEL FROM cyc2 START WITH id = 1 CONNECT BY NOCYCLE parent = PRIOR id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    let shape: Vec<(i64, i64)> = rows
        .iter()
        .map(|row| (int(&row[0]), int(&row[1])))
        .collect();
    // 1 -> children {2,3}; 2's child is 1 (an ancestor â€” cut); 3's child is 1 (cut).
    assert_eq!(shape, vec![(1, 1), (2, 2), (3, 2)], "loop edges cut, no repetition");
}

#[tokio::test]
async fn multiple_roots_traverse_independently() {
    // Without START WITH every row is a root. A row that is both a root and
    // another root's descendant emits once per traversal â€” the ancestor path
    // resets per root, so this must not false-trigger loop detection.
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE mr (id NUMBER PRIMARY KEY, parent NUMBER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO mr (id, parent) VALUES (1, NULL)", &[]).await.unwrap();
    s.execute("INSERT INTO mr (id, parent) VALUES (2, 1)", &[]).await.unwrap();
    s.execute("INSERT INTO mr (id, parent) VALUES (3, NULL)", &[]).await.unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    let result = s
        .execute(
            "SELECT id, LEVEL FROM mr CONNECT BY parent = PRIOR id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    let shape: Vec<(i64, i64)> = rows
        .iter()
        .map(|row| (int(&row[0]), int(&row[1])))
        .collect();
    // Root 1 emits subtree (1,L1),(2,L2); root 2 emits itself alone (2,L1);
    // root 3 alone. Scan order of roots: 1, 2, 3.
    assert_eq!(
        shape,
        vec![(1, 1), (2, 2), (2, 1), (3, 1)],
        "row 2 appears once per independent traversal"
    );
}

#[tokio::test]
async fn budget_bounded_level_generator_streams_first_row() {
    // audit-b10419b regression: `SELECT LEVEL FROM dual CONNECT BY LEVEL <=
    // 1000 FETCH FIRST 1 ROW ONLY` with a 4096-byte workspace budget failed
    // under the eager implementation, which materialized and charged all
    // 1000 output rows before the first emission. The incremental operator
    // emits the root after examining one base row â€” total live state is a
    // handful of frames.
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 4096;
    let mut session = engine.session(config);
    let result = session
        .execute(
            "SELECT LEVEL FROM dual CONNECT BY LEVEL <= 1000 FETCH FIRST 1 ROW ONLY",
            &[],
        )
        .await
        .expect("budget-bounded level query must succeed");
    let got = rows(result);
    assert_eq!(got, vec![vec![Value::Int64(1)]]);
}

#[tokio::test]
async fn budget_bounded_level_generator_streams_all_rows() {
    // Even without FETCH FIRST the streaming operator must complete at
    // honest depths: output rows are handed off and dropped â€” only the
    // O(depth) frame stack is retained workspace (24 bytes per ancestor).
    // Depth 100 needs ~2.4KiB of frames, inside the 4KiB budget; the eager
    // implementation additionally charged every output row and blew it.
    // Depth 1000 legitimately exceeds the budget â€” retained state really
    // does grow with depth â€” and fails honestly with ResourceExceeded.
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 4096;
    let mut session = engine.session(config);
    let result = session
        .execute("SELECT COUNT(*) FROM (SELECT LEVEL AS l FROM dual CONNECT BY LEVEL <= 100)", &[])
        .await;
    match result {
        Ok(execution) => {
            let got = rows(execution);
            assert_eq!(got, vec![vec![Value::Int64(100)]]);
        }
        Err(e) => panic!("streaming traversal at depth 100 must fit the budget: {e}"),
    }

    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 4096;
    let mut session = engine.session(config);
    let result = session
        .execute("SELECT COUNT(*) FROM (SELECT LEVEL AS l FROM dual CONNECT BY LEVEL <= 1000)", &[])
        .await;
    // Honest accounting: depth 1000 retains ~24KiB of frame state â€” over
    // the budget. The failure must surface as resource exhaustion either at
    // execute time or row-materialization time, never as a wrong result.
    match result {
        Ok(execution) => {
            let outcome = execution.outcome;
            let trixdb_sql::prepared::Outcome::Rows(cursor) = outcome else {
                panic!("rows expected");
            };
            match cursor.into_rows() {
                Err(trixdb_core::DbError::ResourceExceeded(_)) => {}
                other => panic!("depth-1000 under 4KiB must exhaust the budget, got {other:?}"),
            }
        }
        Err(trixdb_core::DbError::ResourceExceeded(_)) => {}
        Err(e) => panic!("unexpected error class: {e}"),
    }
}
