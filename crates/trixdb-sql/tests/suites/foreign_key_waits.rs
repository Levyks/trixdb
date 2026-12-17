//! A foreign key seen from two transactions: the second one waits for the
//! first and is then judged by what that one left, never by a conflict at
//! COMMIT.

use std::sync::mpsc;
use std::time::Duration;

use trixdb_core::{DbError, Dialect};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let Outcome::Rows(cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("{sql}: expected rows");
    };
    cursor.into_rows().unwrap()[0].values[0]
        .as_i64_lossless()
        .unwrap()
}

fn world(config: fn() -> SessionConfig, action: &str) -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(config());
    run(&mut s, "CREATE TABLE p (id INT PRIMARY KEY, u INT UNIQUE)");
    run(
        &mut s,
        &format!(
            "CREATE TABLE c (id INT PRIMARY KEY, p_id INT, \
             FOREIGN KEY (p_id) REFERENCES p (id) {action})"
        ),
    );
    run(&mut s, "INSERT INTO p VALUES (1, 10)");
    run(&mut s, "INSERT INTO p VALUES (2, 20)");
    run(&mut s, "COMMIT");
    engine
}

/// `first` holds its transaction open while `second` runs on another thread;
/// then `first` ends with `end`. Returns what `second` got and its COMMIT.
fn race(
    engine: &Engine,
    config: fn() -> SessionConfig,
    first: &str,
    end: &str,
    second: &'static str,
) -> (Result<(), DbError>, Result<(), DbError>) {
    let mut one = engine.session(config());
    let mut two = engine.session(config());
    let mysql = config().dialect == Dialect::MySql;
    if mysql {
        run(&mut one, "START TRANSACTION");
        run(&mut two, "START TRANSACTION");
    }
    // An older snapshot than the first transaction's commit.
    count(&mut two, "SELECT COUNT(*) FROM p");
    run(&mut one, first);
    let (started, waiting) = mpsc::channel();
    let other = std::thread::spawn(move || {
        started.send(()).unwrap();
        let result = two.execute(second, &[]).map(drop);
        let commit = two.execute("COMMIT", &[]).map(drop);
        (result, commit)
    });
    waiting.recv().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(!other.is_finished(), "`{second}` waits for `{first}`");
    run(&mut one, end);
    other.join().unwrap()
}

const CONFIGS: [fn() -> SessionConfig; 2] = [SessionConfig::oracle, SessionConfig::mysql];

#[test]
fn a_child_waits_for_the_removal_of_its_parent() {
    for config in CONFIGS {
        let engine = world(config, "");
        let delete = "DELETE FROM p WHERE id = 1";
        let insert = "INSERT INTO c VALUES (1, 1)";
        let (result, commit) = race(&engine, config, delete, "ROLLBACK", insert);
        result.unwrap();
        commit.unwrap();
        run(&mut engine.session(config()), "DELETE FROM c");
        let engine = world(config, "");
        let (result, commit) = race(&engine, config, delete, "COMMIT", insert);
        assert!(
            matches!(result, Err(DbError::ForeignKeyParentMissing(_))),
            "{result:?}"
        );
        commit.unwrap();
    }
}

#[test]
fn the_removal_of_a_parent_waits_for_its_new_child() {
    for config in CONFIGS {
        for second in [
            "DELETE FROM p WHERE id = 1",
            "UPDATE p SET id = 9 WHERE id = 1",
        ] {
            let insert = "INSERT INTO c VALUES (1, 1)";
            let engine = world(config, "");
            let (result, commit) = race(&engine, config, insert, "ROLLBACK", second);
            result.unwrap();
            commit.unwrap();
            let engine = world(config, "");
            let (result, commit) = race(&engine, config, insert, "COMMIT", second);
            assert!(
                matches!(result, Err(DbError::ForeignKeyChildExists(_))),
                "{second}: {result:?}"
            );
            commit.unwrap();
            let mut s = engine.session(config());
            assert_eq!(count(&mut s, "SELECT COUNT(*) FROM p WHERE id = 1"), 1);
        }
    }
}

#[test]
fn a_cascade_takes_the_child_it_waited_for() {
    for config in CONFIGS {
        let engine = world(config, "ON DELETE CASCADE");
        let (result, commit) = race(
            &engine,
            config,
            "INSERT INTO c VALUES (1, 1)",
            "COMMIT",
            "DELETE FROM p WHERE id = 1",
        );
        result.unwrap();
        commit.unwrap();
        let mut s = engine.session(config());
        assert_eq!(count(&mut s, "SELECT COUNT(*) FROM c"), 0);
    }
}

#[test]
fn what_does_not_touch_the_key_does_not_wait() {
    for config in CONFIGS {
        let engine = world(config, "");
        let mut one = engine.session(config());
        let mut two = engine.session(config());
        if config().dialect == Dialect::MySql {
            run(&mut one, "START TRANSACTION");
            run(&mut two, "START TRANSACTION");
        }
        run(&mut one, "INSERT INTO c VALUES (1, 1)");
        run(&mut two, "INSERT INTO c VALUES (2, 1)");
        run(&mut two, "DELETE FROM p WHERE id = 2");
        run(&mut two, "COMMIT");
        run(&mut one, "COMMIT");
        assert_eq!(count(&mut one, "SELECT COUNT(*) FROM c"), 2);
    }
}

/// An earlier removal that the statement's snapshot already knows, inside a
/// transaction that is older still, is no conflict.
#[test]
fn a_removal_between_two_statements_is_no_conflict() {
    for config in CONFIGS {
        let engine = world(config, "");
        let mut one = engine.session(config());
        let mut two = engine.session(config());
        if config().dialect == Dialect::MySql {
            run(&mut one, "START TRANSACTION");
        }
        run(&mut one, "INSERT INTO c VALUES (1, 2)");
        run(&mut two, "DELETE FROM p WHERE id = 1");
        run(&mut two, "COMMIT");
        run(&mut two, "INSERT INTO p VALUES (1, 10)");
        run(&mut two, "COMMIT");
        run(&mut one, "INSERT INTO c VALUES (2, 1)");
        run(&mut one, "COMMIT");
    }
}
