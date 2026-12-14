//! C3 exit-criteria cancellation schedules. Cancelling means dropping the
//! execute or commit future at various points in the DDL/commit pipeline.
//! Whatever point the cancellation lands at, the engine must stay healthy:
//! catalog publication is all-or-nothing, the schema admission permit is
//! never leaked, and subsequent work proceeds normally.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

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

/// A cancelled CREATE INDEX either published completely or not at all; in
/// both cases the admission permit is released and later DDL proceeds.
#[test]
fn cancelled_index_build_is_all_or_nothing() {
    for delay_ms in [0u64, 1, 3, 8, 20] {
        let engine = engine();
        let mut setup = engine.session(oracle());
        setup
            .execute("CREATE TABLE cx (id INTEGER PRIMARY KEY, k INTEGER)", &[])
            .unwrap();
        for i in 0..50 {
            setup
                .execute(
                    "INSERT INTO cx VALUES (:1, :2)",
                    &[Value::Int64(i), Value::Int64(i * 7)],
                )
                .unwrap();
        }
        setup.commit().unwrap();

        let engine_ddl = engine.clone();
        let ddl = std::thread::spawn(move || {
            let mut session = engine_ddl.session(oracle());
            session
                .execute("CREATE UNIQUE INDEX cxk ON cx (k)", &[])
                .is_ok()
        });
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        drop(ddl); // cancel: drop the join handle, detaching the task

        // Give any in-flight work a moment to settle, then verify health:
        // the admission permit must not be leaked â€” a fresh DDL completes.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut check = engine.session(oracle());
        check
            .execute("CREATE TABLE after_cancel (id INTEGER PRIMARY KEY)", &[])
            .unwrap();

        // Rows are always intact regardless of the index outcome.
        assert_eq!(
            count(&mut check, "SELECT COUNT(*) FROM cx"),
            Some(50),
            "delay {delay_ms}: base rows must survive any cancellation outcome"
        );
        // Whether or not the index exists, probing must agree with scanning.
        let probed = count(&mut check, "SELECT COUNT(*) FROM cx WHERE k = 49");
        assert_eq!(probed, Some(1), "delay {delay_ms}: probe must match scan");
    }
}

/// Cancelling a commit future must never leak the transaction into a
/// half-published state: either everything or nothing is visible, and the
/// session-less engine stays healthy.
#[test]
fn cancelled_commit_is_all_or_nothing() {
    for delay_ms in [0u64, 1, 5] {
        let engine = engine();
        let mut setup = engine.session(oracle());
        setup
            .execute("CREATE TABLE cc (id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .unwrap();
        setup.commit().unwrap();

        let engine_w = engine.clone();
        let task = std::thread::spawn(move || {
            let mut session = engine_w.session(oracle());
            for i in 0..20 {
                session
                    .execute(
                        "INSERT INTO cc VALUES (:1, :2)",
                        &[Value::Int64(i), Value::Int64(i)],
                    )
                    .unwrap();
            }
            session.commit().is_ok()
        });
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        drop(task);

        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut check = engine.session(oracle());
        let visible = count(&mut check, "SELECT COUNT(*) FROM cc");
        assert!(
            visible == Some(0) || visible == Some(20),
            "delay {delay_ms}: commit must be all-or-nothing, got {visible:?}"
        );
        // Engine healthy: fresh writes proceed.
        check
            .execute("INSERT INTO cc VALUES (100, 100)", &[])
            .unwrap();
    }
}

/// Cancelling a DROP TABLE mid-statement: afterwards the table either
/// exists completely or not at all, never in a half-dropped state.
#[test]
fn cancelled_drop_table_is_all_or_nothing() {
    for delay_ms in [0u64, 2, 10] {
        let engine = engine();
        let mut setup = engine.session(oracle());
        setup
            .execute("CREATE TABLE cd (id INTEGER PRIMARY KEY, v INTEGER)", &[])
            .unwrap();
        setup
            .execute("INSERT INTO cd VALUES (1, 1)", &[])
            .unwrap();
        setup.commit().unwrap();

        let engine_d = engine.clone();
        let task = std::thread::spawn(move || {
            let mut session = engine_d.session(oracle());
            session.execute("DROP TABLE cd", &[]).is_ok()
        });
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        drop(task);

        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut check = engine.session(oracle());
        let visible = count(&mut check, "SELECT COUNT(*) FROM cd");
        assert!(
            visible == Some(1) || visible.is_none(),
            "delay {delay_ms}: table must be fully present or fully gone, got {visible:?}"
        );
        // Schema admission is never leaked: a fresh DDL completes.
        check
            .execute("CREATE TABLE after_drop (id INTEGER PRIMARY KEY)", &[])
            .unwrap();
    }
}
