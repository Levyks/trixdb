//! Q1.3 statement-undo hard assertions.
//!
//! Every statement executes inside a private frame. Failures must leave zero
//! residue â€” depth, undo length and visible rows all return to their prior
//! values â€” even when user savepoints carry names that collide with the
//! historical internal naming scheme, and even when execution is cancelled
//! mid-statement.

use crate::support;

use support::rows;
use trixdb_core::Value;
use trixdb_engine::{Engine, SessionConfig};
use trixdb_storage::Storage;

fn fresh_engine() -> Engine {
    Engine::new(Storage::in_memory().unwrap()).unwrap()
}

fn row_count(engine: &Engine, sql: &str) -> usize {
    let mut session = engine.session(SessionConfig::oracle());
    let result = session.execute(sql, &[]).unwrap();
    rows(result).len()
}

/// 10,000 failing duplicate inserts in one transaction, under a user
/// savepoint whose name mimics the old internal naming scheme. Every failure
/// must be fully invisible and the transaction must stay usable.
#[test]
fn failing_duplicate_inserts_leave_no_residue() {
    let engine = fresh_engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE dupe(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO dupe VALUES (1, 1)", &[])
        .unwrap();
    // The user savepoint intentionally collides with the historical internal
    // statement-savepoint naming scheme.
    session.savepoint("__trixdb_stmt_1").unwrap();

    const FAILURES: usize = 10_000;
    for i in 0..FAILURES {
        let result = session.execute("INSERT INTO dupe VALUES (1, 2)", &[]);
        assert!(result.is_err(), "iteration {i}: duplicate insert must fail");
    }

    // No failed statement inserted anything: exactly the one pre-savepoint row.
    let result = session
        .execute("SELECT COUNT(*) FROM dupe", &[])
        .unwrap();
    let got = rows(result);
    assert_eq!(got[0][0], Value::Int64(1));

    // The transaction is still fully usable after the failure storm.
    session
        .execute("INSERT INTO dupe VALUES (2, 2)", &[])
        .unwrap();

    // ROLLBACK TO the mimicry user savepoint removes the successful insert
    // exactly once and keeps the pre-savepoint row.
    session
        .rollback_to_savepoint("__trixdb_stmt_1")
        .unwrap();
    let result = session
        .execute("SELECT id FROM dupe ORDER BY id", &[])
        .unwrap();
    let got = rows(result);
    assert_eq!(got.len(), 1, "post rollback-to rows: {got:?}");
    assert_eq!(got[0][0], Value::Int64(1));
    session.commit().unwrap();
}

/// A successful insert followed by user rollback-to disappears.
#[test]
fn successful_insert_then_user_rollback_disappears() {
    let engine = fresh_engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session.savepoint("sp").unwrap();
    session
        .execute("INSERT INTO t VALUES (1)", &[])
        .unwrap();
    session.rollback_to_savepoint("sp").unwrap();
    let result = session
        .execute("SELECT COUNT(*) FROM t", &[])
        .unwrap();
    let got = rows(result);
    assert_eq!(got[0][0], Value::Int64(0));
}

/// Multi-row INSERT with a duplicate on the final tuple must insert nothing.
#[test]
fn failure_on_final_tuple_undoes_entire_statement() {
    let engine = fresh_engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (3)", &[])
        .unwrap();
    session.commit().unwrap();
    let result = session
        .execute("INSERT INTO t VALUES (1), (2), (3)", &[]);
    assert!(result.is_err(), "duplicate final tuple must fail");
    let result = session
        .execute("SELECT COUNT(*) FROM t", &[])
        .unwrap();
    let got = rows(result);
    assert_eq!(
        got[0][0],
        Value::Int64(1),
        "no tuple of the failed statement may survive"
    );
}

/// Cancelling a multi-row insert mid-flight must not commit partial rows:
/// the repair hook at the next session operation rolls the frame back.
/// The cancellation lands at a chosen poll of the statement (no timing); a
/// cancelled statement must leave zero rows, not a partial prefix.
#[cfg(feature = "test-support")]
#[test]
fn cancelled_statement_is_repaired_at_next_entry() {
    let wide = (0..500)
        .map(|i| format!("({i})"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("INSERT INTO t VALUES {wide}");
    let mut cancelled_runs = 0;
    for polls in [1u64, 2, 3] {
        let engine = fresh_engine();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE t(id INTEGER PRIMARY KEY)", &[])
            .unwrap();
        session.commit().unwrap();

        session.cancellation().cancel_after_polls(polls);
        let outcome = session.execute(&sql, &[]);
        let cancelled = matches!(outcome, Err(trixdb_core::DbError::Cancelled));
        session.commit().unwrap();
        let count = row_count(&engine, "SELECT * FROM t");
        if cancelled {
            cancelled_runs += 1;
            assert_eq!(count, 0, "polls {polls}: cancelled statement left {count} rows");
        } else {
            assert_eq!(count, 500, "polls {polls}: completed statement must insert all rows");
        }
    }
    assert!(cancelled_runs > 0, "the multi-row insert never reached a cancellation poll");
}

/// Autocommit mode: failing statements must not poison the session and each
/// success must persist independently.
#[test]
fn autocommit_failures_leave_no_residue() {
    let engine = fresh_engine();
    let mut config = SessionConfig::oracle();
    config.autocommit = true;
    let mut session = engine.session(config);
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1)", &[])
        .unwrap();
    for _ in 0..100 {
        assert!(
            session
                .execute("INSERT INTO t VALUES (1)", &[])
                .is_err()
        );
    }
    session
        .execute("INSERT INTO t VALUES (2)", &[])
        .unwrap();
    let result = session
        .execute("SELECT COUNT(*) FROM t", &[])
        .unwrap();
    let got = rows(result);
    assert_eq!(got[0][0], Value::Int64(2));
}
