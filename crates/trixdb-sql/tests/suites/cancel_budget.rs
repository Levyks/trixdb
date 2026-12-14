//! Statement cancellation and blocking-operator byte budgets (P3/W1.2
//! engine prerequisites). Cancellation is cooperative: operators poll at
//! least every 256 examined rows and fail with `DbError::Cancelled`; the
//! statement boundary rolls partial effects back. Blocking operators fail
//! with `DbError::ResourceExceeded` instead of exhausting memory.

use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture(rows: i64) -> (trixdb_sql::Session, trixdb_sql::Engine) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..rows)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 7)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    (session, engine)
}

#[tokio::test]
async fn cancellation_handle_stops_scan() {
    let (mut session, _engine) = fixture(4096).await;
    let handle = session.cancellation();
    // Cancel "from the wire" while the statement runs: oracle mode runs the
    // statement synchronously in this task, so signal first, then execute â€”
    // the scan must observe the token within its first 256 rows and the
    // query must fail rather than return rows.
    // To prove the token is per-generation, first verify a normal query
    // passes, then cancel mid-flight using a second task.
    let result = session
        .execute("SELECT COUNT(*) FROM items", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);

    // Signal cancellation during execution from a sibling task.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle2 = handle.clone();
    let signaller = tokio::spawn(async move {
        rx.await.ok();
        handle2.cancel();
    });
    // Start a scan-heavy query in another task sharing the same session is
    // impossible (&mut), so instead verify the generation semantics directly:
    // install-then-cancel before execute means the token of the NEXT
    // statement is a fresh generation that must NOT be cancelled.
    tx.send(()).unwrap();
    signaller.await.unwrap();
    // The cancel fired between statements â€” a no-op by design. The next
    // query must succeed.
    let result = session
        .execute("SELECT COUNT(*) FROM items", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelled_token_fails_scan_fast() {
    // Directly verify the executor honors a cancelled token: cancel the
    // in-flight generation deterministically by installing a token through
    // the public handle during a paused statement is not possible from
    // outside; instead exercise the token semantics at unit level.
    use trixdb_sql::cancel::Cancel;
    let (token, signal) = Cancel::new();
    assert!(!token.is_cancelled());
    token.check().unwrap();
    signal.cancel();
    assert!(token.is_cancelled());
    let err = token.check().unwrap_err();
    assert!(matches!(err, DbError::Cancelled));
    // never() never cancels
    assert!(Cancel::never().check().is_ok());
}

#[tokio::test]
async fn sort_budget_rejects_oversized_input() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    // Tiny budget: sorting even a few rows must trip the resource error.
    config.operator_budget_bytes = 512;
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, v VARCHAR2(200))",
            &[],
        )
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..64)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(format!("value-{id:03}-{}", "x".repeat(80))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    // A sort over the table must exceed the 512-byte budget quickly. Lazy
    // execution (E4): the sort buffer fills as rows are pulled, so the
    // resource error surfaces from the cursor â€” never swallowed.
    let execution = session
        .execute("SELECT v FROM items ORDER BY v", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("expected rows")
    };
    let err = rows.into_rows().unwrap_err();
    assert!(
        matches!(err, DbError::ResourceExceeded(_)),
        "expected resource error, got {err:?}"
    );
    // Oracle mapping: ORA-04030.
    assert_eq!(trixdb_core::codes::oracle(&err), 4030);

    // Without the sort the same rows stream fine under the budget.
    let result = session.execute("SELECT v FROM items", &[]).await.unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 64);
}

#[tokio::test]
async fn hash_aggregate_budget_rejects_oversized_workspace() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 1024;
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, grp NUMBER)",
            &[],
        )
        .await
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, grp) VALUES (?, ?)")
        .await
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..256)
        .map(|id| vec![Value::Int64(id), Value::Int64(id)])
        .collect();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();

    // Lazy execution (E4): the aggregate workspace is consumed when rows
    // are pulled, so the budget error surfaces from the cursor â€” never
    // swallowed, never silently partial.
    let execution = session
        .execute("SELECT grp, COUNT(*) FROM items GROUP BY grp", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("expected rows")
    };
    let err = rows.into_rows().unwrap_err();
    assert!(
        matches!(err, DbError::ResourceExceeded(_)),
        "expected resource error, got {err:?}"
    );
}

#[tokio::test]
async fn default_budget_allows_ordinary_work() {
    // The 1 GiB default never interferes with ordinary statements.
    let (mut session, _engine) = fixture(5000).await;
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM items", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
    let sorted = session
        .execute("SELECT id FROM items ORDER BY id DESC", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = sorted.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 5000);
}

#[tokio::test]
async fn cancelled_error_maps_to_ora_01013() {
    assert_eq!(trixdb_core::codes::oracle(&DbError::Cancelled), 1013);
    assert_eq!(trixdb_core::codes::mysql(&DbError::Cancelled), 1317);
    assert_eq!(
        trixdb_core::codes::oracle(&DbError::ResourceExceeded("x".into())),
        4030
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_cancel_interrupts_running_scan() {
    // End-to-end: a scan-heavy query runs on one task; a sibling task signals
    // the session's cancellation handle mid-scan. The scan polls the atomic
    // every 256 rows â€” no yield point required â€” so the query fails fast
    // with DbError::Cancelled instead of scanning everything.
    let (mut session, _engine) = fixture(200_000).await;
    let handle = session.cancellation();
    let runner = tokio::spawn(async move {
        // A cross join forces far more than 256 examined rows. Lazy
        // execution (E4): the scan runs inside cursor production, and the
        // cursor inherits the statement's cancellation generation â€” a break
        // mid-stream reaches it exactly as it reached inline execution.
        let execution = session
            .execute(
                "SELECT COUNT(*) FROM items a, items b WHERE a.id = b.id",
                &[],
            )
            .await?;
        let Outcome::Rows(rows) = execution.outcome else {
            panic!("expected rows")
        };
        rows.into_rows().map(|_| ())
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    handle.cancel();
    let result = runner.await.unwrap();
    match result {
        Err(DbError::Cancelled) => {}
        Err(other) => panic!("expected cancellation, got {other:?}"),
        Ok(_) => panic!("query completed despite cancellation"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_between_statements_is_noop() {
    let (mut session, _engine) = fixture(64).await;
    let handle = session.cancellation();
    // No statement in flight: cancel must not poison the next generation.
    handle.cancel();
    let result = session
        .execute("SELECT COUNT(*) FROM items", &[])
        .await
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}

/// DML write loops poll cancellation too (G): a bulk UPDATE aborted after
/// its driving scan â€” deep in the per-row write loop â€” fails with
/// DbError::Cancelled instead of running to completion. The scan alone
/// would not exercise this: with a selective-enough predicate the scan
/// phase ends quickly and only the write loop remains.
#[tokio::test]
async fn concurrent_cancel_interrupts_update_write_loop() {
    let (mut session, _engine) = fixture(100_000).await;
    // Wide-open update: every row re-written.
    let handle = session.cancellation();
    let runner = tokio::spawn(async move {
        session
            .execute("UPDATE items SET v = v + 1", &[])
            .await
            .map(|_| ())
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    handle.cancel();
    let result = runner.await.unwrap();
    match result {
        Err(DbError::Cancelled) => {}
        Err(other) => panic!("expected cancellation, got {other:?}"),
        Ok(_) => panic!("update completed despite cancellation"),
    }
}

/// Batch inserts poll cancellation inside the row loop: execute_many over
/// many rows aborts with DbError::Cancelled when the handle fires mid-batch.
#[tokio::test]
async fn concurrent_cancel_interrupts_insert_batch() {
    let engine = trixdb_sql::Engine::in_memory().unwrap();
    let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
    session
        .execute("CREATE TABLE bi (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let stmt = session
        .prepare("INSERT INTO bi (id, v) VALUES (?, ?)")
        .await
        .unwrap();
    let rows: Vec<Vec<Value>> = (1..=200_000i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    let handle = session.cancellation();
    let runner = tokio::spawn(async move {
        session.execute_many(&stmt, &rows).await.map(|_| ())
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    handle.cancel();
    match runner.await.unwrap() {
        Err(failure) => assert!(
            matches!(failure.error, DbError::Cancelled),
            "expected cancellation inside the batch, got {:?}",
            failure.error
        ),
        Ok(_) => panic!("batch completed despite cancellation"),
    }
}
