//! C3 exit-criteria cancellation schedules. Cancelling means dropping the
//! execute or commit future at various points in the DDL/commit pipeline.
//! Whatever point the cancellation lands at, the engine must stay healthy:
//! catalog publication is all-or-nothing, the schema admission permit is
//! never leaked, and subsequent work proceeds normally.
//!
//! Every case here drives cancellation through `CancelHandle::cancel_after_polls`,
//! a test-support hook, so the whole module is compiled only with that feature.
#![cfg(feature = "test-support")]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn oracle() -> SessionConfig {
    SessionConfig::oracle()
}

fn count(session: &mut trixdb_sql::Session, sql: &str) -> Option<i64> {
    let Ok(execution) = session.execute(sql, &[]) else {
        return None;
    };
    let Outcome::Rows(mut rows) = execution.outcome else {
        return None;
    };
    let row = rows.next_row().unwrap()?;
    match row.values[0] {
        Value::Int64(v) => Some(v),
        _ => None,
    }
}

/// Cancellation is driven by the statement's own poll count (see
/// `CancelHandle::cancel_after_polls`), so every schedule below is
/// deterministic. Dropping a join handle would not cancel anything: the
/// earlier version of these tests ran the DDL to completion in a detached
/// thread and asserted nothing about the cancellation.
const POLL_SCHEDULE: [u64; 6] = [1, 2, 3, 5, 9, 1_000_000];

/// A cancelled CREATE INDEX either published completely or not at all; in
/// both cases the admission permit is released and later DDL proceeds.
#[test]
fn cancelled_index_build_is_all_or_nothing() {
    let mut cancelled = 0;
    for polls in POLL_SCHEDULE {
        let engine = engine();
        let mut session = engine.session(oracle());
        session
            .execute("CREATE TABLE cx (id INTEGER PRIMARY KEY, k INTEGER)", &[])
            .unwrap();
        // 1000 rows: several 256-row polling intervals inside the build.
        for i in 0..1000 {
            session
                .execute(
                    "INSERT INTO cx VALUES (:1, :2)",
                    &[Value::Int64(i), Value::Int64(i * 7)],
                )
                .unwrap();
        }
        session.commit().unwrap();

        session.cancellation().cancel_after_polls(polls);
        let outcome = session.execute("CREATE UNIQUE INDEX cxk ON cx (k)", &[]);
        match outcome {
            Err(DbError::Cancelled) => cancelled += 1,
            Ok(_) => {}
            Err(other) => panic!("polls {polls}: unexpected {other:?}"),
        }
        // Schema admission released: later DDL and reads proceed.
        session
            .execute("CREATE TABLE after_cancel (id INTEGER PRIMARY KEY)", &[])
            .unwrap();
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM cx"),
            Some(1000),
            "polls {polls}"
        );
        assert_eq!(
            count(&mut session, "SELECT COUNT(*) FROM cx WHERE k = 6993"),
            Some(1),
            "polls {polls}"
        );
    }
    assert!(
        cancelled > 0,
        "the index build never reached a cancellation poll"
    );
}

/// Cancelling a commit must never leave a half-published transaction: either
/// everything or nothing is visible, and the engine stays healthy.
#[test]
fn cancelled_commit_is_all_or_nothing() {
    let mut cancelled = 0;
    for polls in POLL_SCHEDULE {
        let engine = engine();
        let mut session = engine.session(oracle());
        session
            .execute("CREATE TABLE cc (id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .unwrap();
        session.commit().unwrap();
        for i in 0..20 {
            session
                .execute(
                    "INSERT INTO cc VALUES (:1, :2)",
                    &[Value::Int64(i), Value::Int64(i)],
                )
                .unwrap();
        }
        session.cancellation().cancel_after_polls(polls);
        match session.commit() {
            Err(DbError::Cancelled) => cancelled += 1,
            Ok(()) => {}
            Err(other) => panic!("polls {polls}: unexpected {other:?}"),
        }
        let mut check = engine.session(oracle());
        let visible = count(&mut check, "SELECT COUNT(*) FROM cc");
        assert!(
            visible == Some(0) || visible == Some(20),
            "polls {polls}: commit must be all-or-nothing, got {visible:?}"
        );
        check
            .execute("INSERT INTO cc VALUES (100, 100)", &[])
            .unwrap();
    }
    let _ = cancelled; // a commit may not poll at all; both outcomes are checked above
}

/// Cancelling a DROP TABLE mid-statement: afterwards the table either exists
/// completely or not at all, never in a half-dropped state.
#[test]
fn cancelled_drop_table_is_all_or_nothing() {
    for polls in POLL_SCHEDULE {
        let engine = engine();
        let mut session = engine.session(oracle());
        session
            .execute("CREATE TABLE cd (id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .unwrap();
        session
            .execute("INSERT INTO cd VALUES (1, 1)", &[])
            .unwrap();
        session.commit().unwrap();

        session.cancellation().cancel_after_polls(polls);
        let outcome = session.execute("DROP TABLE cd", &[]);
        let dropped = match outcome {
            Ok(_) => true,
            Err(DbError::Cancelled) => false,
            Err(other) => panic!("polls {polls}: unexpected {other:?}"),
        };
        let mut check = engine.session(oracle());
        let visible = count(&mut check, "SELECT COUNT(*) FROM cd");
        if dropped {
            assert!(
                visible.is_none(),
                "polls {polls}: a completed drop must remove the table"
            );
        } else {
            assert_eq!(
                visible,
                Some(1),
                "polls {polls}: a cancelled drop must leave the table whole"
            );
        }
        check
            .execute("CREATE TABLE after_drop (id INTEGER PRIMARY KEY)", &[])
            .unwrap();
    }
}


use trixdb_sql::EngineExt as _;
