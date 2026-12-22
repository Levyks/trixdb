//! `INSERT … SELECT`, whose rows are written together, against what writing
//! them one by one does.

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt as _, Session, SessionConfig};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn ints(session: &mut Session, sql: &str) -> Vec<i64> {
    let result = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| match row.values[0] {
            Value::Int64(value) => value,
            ref other => panic!("not an integer: {other:?}"),
        })
        .collect()
}

/// `source` holds 1..=300, and `target` the odd numbers above 1000.
fn tables(session: &mut Session) {
    for sql in [
        "CREATE TABLE source (n NUMBER(10) PRIMARY KEY, v NUMBER(10))",
        "CREATE TABLE target (id NUMBER(10) PRIMARY KEY, v NUMBER(10) CHECK (v < 1000))",
        "CREATE INDEX target_v ON target (v DESC)",
        "INSERT INTO source SELECT LEVEL, MOD(LEVEL, 7) FROM dual CONNECT BY LEVEL <= 300",
        "INSERT INTO target SELECT 1001 + 2 * (n - 1), v FROM source",
        "COMMIT",
    ] {
        run(session, sql);
    }
}

/// The rows by a full read and through the index.
fn check(session: &mut Session, expected: i64) {
    assert_eq!(ints(session, "SELECT COUNT(*) FROM target"), [expected]);
    let through_index: i64 = (0..7)
        .map(|v| {
            ints(
                session,
                &format!("SELECT COUNT(id) FROM target WHERE v = {v}"),
            )[0]
        })
        .sum();
    assert_eq!(through_index, expected);
}

#[test]
fn rows_in_and_out_of_key_order_are_stored_with_their_index_entries() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    tables(&mut session);
    // Past the end, between the rows there, backwards, and over rows this
    // transaction already wrote around.
    run(
        &mut session,
        "INSERT INTO target SELECT n + 5000, v FROM source",
    );
    check(&mut session, 600);
    run(
        &mut session,
        "INSERT INTO target SELECT 1000 + 2 * n, v FROM source",
    );
    check(&mut session, 900);
    run(
        &mut session,
        "INSERT INTO target SELECT 9000 - n, v FROM source",
    );
    check(&mut session, 1200);
    run(
        &mut session,
        "INSERT INTO target SELECT n, v FROM source WHERE n <= 3",
    );
    check(&mut session, 1203);
    run(&mut session, "COMMIT");
    check(&mut session, 1203);
    let ids = ints(&mut session, "SELECT id FROM target");
    assert!(ids.is_sorted());
    // A table reads itself as it was before the statement.
    run(
        &mut session,
        "INSERT INTO target SELECT id + 100000, v FROM target",
    );
    check(&mut session, 2406);
}

#[test]
fn a_duplicate_leaves_nothing_of_the_statement() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    tables(&mut session);
    run(&mut session, "INSERT INTO target VALUES (7, 1)");
    for source in [
        // With a committed row, with one of this transaction, and with
        // another row of the statement, in and out of key order.
        "SELECT n + 900, v FROM source",
        "SELECT n, v FROM source",
        "SELECT 400 - n, v FROM source WHERE n > 200 UNION ALL SELECT 150, 1 FROM dual",
        "SELECT 20000 + TRUNC(n / 2), v FROM source",
    ] {
        let error = session
            .execute(&format!("INSERT INTO target {source}"), &[])
            .unwrap_err();
        assert!(error.to_string().contains("unique"), "{source}: {error}");
        check(&mut session, 301);
    }
    // A deleted row's key is free again.
    run(
        &mut session,
        "DELETE FROM target WHERE id BETWEEN 1001 AND 1201",
    );
    run(
        &mut session,
        "INSERT INTO target SELECT n + 900, v FROM source WHERE n <= 301 - 0 AND n + 900 <= 1200",
    );
    check(&mut session, 301 - 101 + 300);
    run(&mut session, "ROLLBACK");
    check(&mut session, 300);
}

#[test]
fn the_first_failing_row_decides_the_error() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    tables(&mut session);
    // The rows come in key order: the check fails at 1500, NULL at 1600.
    let insert = |collides: i64| {
        format!(
            "INSERT INTO target SELECT CASE WHEN n = {collides} THEN 1001 \
             WHEN n = 200 THEN NULL ELSE n + 3000 END, \
             CASE WHEN n = 100 THEN 5000 ELSE v END FROM source"
        )
    };
    let mut fails = |sql: String| session.execute(&sql, &[]).unwrap_err().to_string();
    assert!(fails(insert(50)).contains("unique"));
    let check_first = fails(insert(150));
    assert!(check_first.contains("check"), "{check_first}");
    let null_first = fails(insert(250).replace("5000", "5"));
    assert!(null_first.to_lowercase().contains("null"), "{null_first}");
    check(&mut session, 300);
}

#[test]
fn a_foreign_key_may_name_a_row_of_the_same_statement() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    tables(&mut session);
    run(
        &mut session,
        "CREATE TABLE tree (id NUMBER(10) PRIMARY KEY, up NUMBER(10) REFERENCES tree (id))",
    );
    run(
        &mut session,
        "INSERT INTO tree SELECT n, NULLIF(MOD(n + 1, 301), 0) FROM source",
    );
    assert_eq!(ints(&mut session, "SELECT COUNT(*) FROM tree"), [300]);
    assert!(
        session
            .execute(
                "INSERT INTO tree SELECT n + 1000, n + 1001 FROM source",
                &[]
            )
            .is_err()
    );
    assert_eq!(ints(&mut session, "SELECT COUNT(*) FROM tree"), [300]);
}

#[test]
fn sessions_that_insert_the_same_keys_wait_for_each_other() {
    for commits in [true, false] {
        let engine = Engine::in_memory().unwrap();
        let mut first = engine.session(SessionConfig::oracle());
        tables(&mut first);
        run(
            &mut first,
            "INSERT INTO target SELECT n + 5000, v FROM source",
        );
        let other = engine.clone();
        let second = std::thread::spawn(move || {
            let mut session = other.session(SessionConfig::oracle());
            let result = session.execute("INSERT INTO target SELECT n + 5100, v FROM source", &[]);
            run(&mut session, "COMMIT");
            result.map(|_| ()).map_err(|error| error.to_string())
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!second.is_finished(), "the second insert did not wait");
        run(&mut first, if commits { "COMMIT" } else { "ROLLBACK" });
        let outcome = second.join().unwrap();
        if commits {
            assert!(outcome.unwrap_err().contains("unique"));
        } else {
            outcome.unwrap();
        }
        check(&mut first, 600);
    }
}
