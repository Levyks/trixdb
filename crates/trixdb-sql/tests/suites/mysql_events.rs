//! Scheduled events: who runs them, when, and what stays afterwards. Times are
//! passed in, so nothing here waits.

use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

const HOUR: i64 = 3_600_000_000;
/// 2030-01-01 00:00:00 UTC.
const START: i64 = 1_893_456_000_000_000;

fn database() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    run(&mut session, "CREATE TABLE log (m VARCHAR(20))");
    (engine, session)
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let Outcome::Rows(mut cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    match cursor.next_row().unwrap().unwrap().values[0] {
        trixdb_core::Value::Int64(count) => count,
        ref other => panic!("{other:?}"),
    }
}

#[test]
fn a_recurring_event_runs_once_for_the_latest_occurrence_due() {
    let (engine, mut session) = database();
    run(
        &mut session,
        "CREATE EVENT e ON SCHEDULE EVERY 1 HOUR STARTS '2030-01-01 00:00:00' DO INSERT INTO log VALUES ('run')",
    );
    assert_eq!(engine.next_event(), Some(START));
    assert!(engine.run_due_events(START - 1).unwrap().is_empty());
    let runs = engine.run_due_events(START + 3 * HOUR + 1).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].scheduled, START + 3 * HOUR);
    runs[0].result.as_ref().unwrap();
    assert!(
        engine
            .run_due_events(START + 3 * HOUR + 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(engine.next_event(), Some(START + 4 * HOUR));
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM log"), 1);
}

#[test]
fn a_finished_event_is_dropped_unless_preserved() {
    let (engine, mut session) = database();
    run(
        &mut session,
        "CREATE EVENT gone ON SCHEDULE AT '2030-01-01 00:00:00' DO INSERT INTO log VALUES ('gone')",
    );
    run(
        &mut session,
        "CREATE EVENT kept ON SCHEDULE AT '2030-01-01 00:00:00' ON COMPLETION PRESERVE DO INSERT INTO log VALUES ('kept')",
    );
    assert_eq!(engine.run_due_events(START).unwrap().len(), 2);
    assert!(engine.run_due_events(START + HOUR).unwrap().is_empty());
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM log"), 2);
    assert!(session.execute("DROP EVENT gone", &[]).is_err());
    run(&mut session, "DROP EVENT kept");
}

#[test]
fn a_disabled_event_waits_and_a_failing_one_does_not_stop_the_others() {
    let (engine, mut session) = database();
    run(
        &mut session,
        "CREATE EVENT off ON SCHEDULE EVERY 1 HOUR STARTS '2030-01-01 00:00:00' DISABLE DO INSERT INTO log VALUES ('off')",
    );
    assert_eq!(engine.next_event(), None);
    run(
        &mut session,
        "CREATE EVENT bad ON SCHEDULE EVERY 1 HOUR STARTS '2030-01-01 00:00:00' DO BEGIN INSERT INTO log VALUES ('kept'); INSERT INTO missing VALUES (1); END",
    );
    run(
        &mut session,
        "CREATE EVENT good ON SCHEDULE EVERY 1 HOUR STARTS '2030-01-01 00:30:00' DO INSERT INTO log VALUES ('good')",
    );
    let runs = engine.run_due_events(START + HOUR / 2).unwrap();
    assert_eq!(runs.len(), 2);
    assert!(
        runs[0].result.is_err() && runs[1].result.is_ok(),
        "{runs:?}"
    );
    // Each statement of a body commits by itself.
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM log"), 2);
    run(&mut session, "ALTER EVENT off ENABLE");
    assert_eq!(engine.next_event(), Some(START));
}
