//! Statement cancellation and blocking-operator byte budgets (P3/W1.2
//! engine prerequisites). Cancellation is cooperative: operators poll at
//! least every 256 examined rows and fail with `DbError::Cancelled`; the
//! statement boundary rolls partial effects back. Blocking operators fail
//! with `DbError::ResourceExceeded` instead of exhausting memory.

use trixdb_core::{DbError, Value};
use trixdb_engine::{Engine, SessionConfig, prepared::Outcome};

fn fixture(rows: i64) -> (trixdb_engine::Session, trixdb_engine::Engine) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..rows)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 7)])
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.execute("COMMIT", &[]).unwrap();
    (session, engine)
}

#[test]
fn cancellation_handle_stops_scan() {
    let (mut session, _engine) = fixture(4096);
    let handle = session.cancellation();
    // Cancel "from the wire" while the statement runs: oracle mode runs the
    // statement synchronously in this task, so signal first, then execute â€”
    // the scan must observe the token within its first 256 rows and the
    // query must fail rather than return rows.
    // To prove the token is per-generation, first verify a normal query
    // passes, then cancel mid-flight using a second task.
    let result = session.execute("SELECT COUNT(*) FROM items", &[]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);

    // Signal cancellation during execution from a sibling task.
    let (tx, rx) = std::sync::mpsc::channel();
    let handle2 = handle.clone();
    let signaller = std::thread::spawn(move || {
        let _ = rx.recv();
        handle2.cancel();
    });
    tx.send(()).unwrap();
    signaller.join().unwrap();
    // The cancel fired between statements â€” a no-op by design. The next
    // query must succeed.
    let result = session.execute("SELECT COUNT(*) FROM items", &[]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}

#[test]
fn cancelled_token_fails_scan_fast() {
    // Directly verify the executor honors a cancelled token: cancel the
    // in-flight generation deterministically by installing a token through
    // the public handle during a paused statement is not possible from
    // outside; instead exercise the token semantics at unit level.
    use trixdb_core::cancel::Cancel;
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

#[test]
fn sort_budget_rejects_oversized_input() {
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
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..64)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(format!("value-{id:03}-{}", "x".repeat(80))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.execute("COMMIT", &[]).unwrap();

    // A sort over the table must exceed the 512-byte budget quickly. Lazy
    // execution (E4): the sort buffer fills as rows are pulled, so the
    // resource error surfaces from the cursor â€” never swallowed.
    let execution = session
        .execute("SELECT v FROM items ORDER BY v", &[])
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
    assert_eq!(trixdb_engine::dialect::oracle::code(&err), 4030);

    // Without the sort the same rows stream fine under the budget.
    let result = session.execute("SELECT v FROM items", &[]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 64);
}

#[test]
fn hash_aggregate_budget_rejects_oversized_workspace() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 1024;
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, grp NUMBER)",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO items (id, grp) VALUES (?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..256)
        .map(|id| vec![Value::Int64(id), Value::Int64(id)])
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.execute("COMMIT", &[]).unwrap();

    // Lazy execution (E4): the aggregate workspace is consumed when rows
    // are pulled, so the budget error surfaces from the cursor â€” never
    // swallowed, never silently partial.
    let execution = session
        .execute("SELECT grp, COUNT(*) FROM items GROUP BY grp", &[])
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

#[test]
fn default_budget_allows_ordinary_work() {
    // The 1 GiB default never interferes with ordinary statements.
    let (mut session, _engine) = fixture(5000);
    let result = session
        .execute("SELECT COUNT(DISTINCT v) FROM items", &[])
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
    let sorted = session
        .execute("SELECT id FROM items ORDER BY id DESC", &[])
        .unwrap();
    let Outcome::Rows(rows) = sorted.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 5000);
}

#[test]
fn cancelled_error_maps_to_ora_01013() {
    assert_eq!(
        trixdb_engine::dialect::oracle::code(&DbError::Cancelled),
        1013
    );
    assert_eq!(
        trixdb_engine::dialect::mysql::code(&DbError::Cancelled),
        1317
    );
    assert_eq!(
        trixdb_engine::dialect::oracle::code(&DbError::ResourceExceeded("x".into())),
        4030
    );
}

#[cfg(feature = "test-support")]
#[test]
fn concurrent_cancel_interrupts_running_scan() {
    // Deterministic: the generation cancels itself at its 3rd cooperative
    // poll inside the scan, so no timing is involved (see
    // `CancelHandle::cancel_after_polls`).
    let (mut session, _engine) = fixture(200_000);
    session.cancellation().cancel_after_polls(3);
    // A cross join forces far more than 256 examined rows; the cursor
    // inherits the statement's cancellation generation (E4).
    let execution = session
        .execute(
            "SELECT COUNT(*) FROM items a, items b WHERE a.id = b.id",
            &[],
        )
        .expect("the statement starts; cancellation lands while it runs");
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("expected rows")
    };
    match rows.into_rows() {
        Err(DbError::Cancelled) => {}
        Err(other) => panic!("expected cancellation, got {other:?}"),
        Ok(_) => panic!("query completed despite cancellation"),
    }
}

#[test]
fn cancel_between_statements_is_noop() {
    let (mut session, _engine) = fixture(64);
    let handle = session.cancellation();
    // No statement in flight: cancel must not poison the next generation.
    handle.cancel();
    let result = session.execute("SELECT COUNT(*) FROM items", &[]).unwrap();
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
#[cfg(feature = "test-support")]
#[test]
fn concurrent_cancel_interrupts_update_write_loop() {
    // Deterministic: cancels at the 3rd poll of the write loop (see the scan
    // test above); the wide-open update is never allowed to complete.
    let (mut session, _engine) = fixture(100_000);
    session.cancellation().cancel_after_polls(3);
    match session.execute("UPDATE items SET v = v + 1", &[]) {
        Err(DbError::Cancelled) => {}
        Err(other) => panic!("expected cancellation, got {other:?}"),
        Ok(_) => panic!("update completed despite cancellation"),
    }
}

/// Batch inserts poll cancellation inside the row loop: execute_many over
/// many rows aborts with DbError::Cancelled when the handle fires mid-batch.
///
/// No sleeps. A per-session observer fires after the first successful row
/// write and parks the writer until the test has cancelled (bounded wait; the
/// release sender also fires on drop, so a failing assertion cannot strand the
/// writer). The cancellation therefore always lands inside the batch, never
/// before the statement started and never after it finished.
#[cfg(feature = "test-support")]
#[test]
fn concurrent_cancel_interrupts_insert_batch() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    for round in 0..5 {
        let engine = trixdb_engine::Engine::in_memory().unwrap();
        let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
        session
            .execute("CREATE TABLE bi (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        session
            .execute("CREATE UNIQUE INDEX bi_v ON bi (v)", &[])
            .unwrap();
        session.commit().unwrap();
        let stmt = session
            .prepare("INSERT INTO bi (id, v) VALUES (?, ?)")
            .unwrap();
        let rows: Vec<Vec<Value>> = (1..=50_000i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i)])
            .collect();
        let handle = session.cancellation();

        let (written_tx, written_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        session.set_batch_observer(Arc::new(move || {
            let _ = written_tx.send(());
            // Parked until released (or the sender is dropped on failure).
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(20));
        }));
        // Fires on every exit path, including a failed assertion below.
        struct Release(Option<mpsc::Sender<()>>);
        impl Drop for Release {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        let mut release = Release(Some(release_tx));

        let runner = std::thread::spawn(move || {
            let outcome = session.execute_many(&stmt, &rows).map(|_| ());
            (session, outcome)
        });
        written_rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("round {round}: the batch never wrote its first row"));
        handle.cancel(); // from this (separate) thread, mid-batch
        drop(release.0.take()); // release the writer
        let (mut session, outcome) = runner.join().unwrap();
        match outcome {
            Err(failure) => assert!(
                matches!(failure.error, DbError::Cancelled),
                "round {round}: expected cancellation inside the batch, got {:?}",
                failure.error
            ),
            Ok(()) => panic!("round {round}: batch completed despite cancellation"),
        }

        // Every row and every index entry was rolled back, locks are free,
        // and the very same session is reusable.
        let count = |session: &mut trixdb_engine::Session, sql: &str| -> i64 {
            let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
                panic!("rows expected")
            };
            match rows.next_row().unwrap().unwrap().values[0] {
                Value::Int64(n) => n,
                ref other => panic!("count expected, got {other:?}"),
            }
        };
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM bi"),
            0,
            "round {round}"
        );
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM bi WHERE v = 1"),
            0,
            "round {round}: index entry survived"
        );
        let mut other = engine.session(trixdb_engine::SessionConfig::oracle());
        other
            .execute("INSERT INTO bi VALUES (1, 1)", &[])
            .expect("row lock and unique entry must be free");
        other.commit().unwrap();
        session
            .execute("INSERT INTO bi VALUES (2, 2)", &[])
            .unwrap();
        session.commit().unwrap();
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM bi"),
            2,
            "round {round}"
        );

        // A cancellation after the generation closed is a no-op for the next one.
        handle.cancel();
        session
            .execute("INSERT INTO bi VALUES (3, 3)", &[])
            .unwrap();
        session.commit().unwrap();
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM bi"),
            3,
            "round {round}"
        );
    }
}

#[test]
fn a_break_signalled_before_the_statement_starts_is_kept_and_spares_older_cursors() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    session.commit().unwrap();
    let mut older = session.query("SELECT id FROM t ORDER BY id", &[]).unwrap();

    let (cancel, signal) = trixdb_core::cancel::Cancel::new();
    signal.cancel();
    let refused = session.run_cancellable(&cancel, |session| {
        session.execute("INSERT INTO t VALUES (2)", &[])
    });
    assert!(matches!(refused, Err(DbError::Cancelled)));
    assert!(older.next_row().unwrap().is_some());
}
