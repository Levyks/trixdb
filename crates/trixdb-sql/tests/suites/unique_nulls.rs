//! K3.2 unique-constraint NULL policy tests. Oracle semantics: multiple
//! all-NULL keys are allowed, but a repeated partially NULL composite whose
//! remaining values are equal is rejected. The policy is persisted with the
//! constraint at creation; writers never consult the session dialect.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn setup() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE unq(a INTEGER, b INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX unq_ab ON unq(a, b)", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

fn insert_result(session: &mut trixdb_sql::Session, a: &str, b: &str) -> Result<(), String> {
    session
        .execute(&format!("INSERT INTO unq VALUES ({a}, {b})"), &[])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn oracle_all_null_keys_are_exempt() {
    let (_engine, mut session) = setup();
    insert_result(&mut session, "NULL", "NULL").unwrap();
    // Oracle: a second all-NULL key is also exempt Ã¢â‚¬â€ no violation.
    insert_result(&mut session, "NULL", "NULL")
        .expect("all-NULL keys must be exempt under Oracle policy");
}

#[test]
fn oracle_partial_null_composite_conflicts() {
    let (_engine, mut session) = setup();
    insert_result(&mut session, "1", "NULL").unwrap();
    // Oracle: repeating the partially NULL composite with equal remaining
    // values IS a violation Ã¢â‚¬â€ this is where Oracle differs from MySQL.
    let dup = insert_result(&mut session, "1", "NULL");
    assert!(
        dup.is_err(),
        "repeated (1, NULL) must violate under Oracle policy"
    );
    session.rollback().unwrap();

    insert_result(&mut session, "NULL", "1").unwrap();
    let dup = insert_result(&mut session, "NULL", "1");
    assert!(
        dup.is_err(),
        "repeated (NULL, 1) must violate under Oracle policy"
    );
}

#[test]
fn oracle_distinct_partial_nulls_coexist() {
    let (_engine, mut session) = setup();
    insert_result(&mut session, "1", "NULL").unwrap();
    // Different remaining values do not conflict.
    insert_result(&mut session, "2", "NULL").expect("distinct partial keys must coexist");
    insert_result(&mut session, "NULL", "1")
        .expect("(1,NULL) and (NULL,1) differ in the remaining values");
}

#[test]
fn oracle_full_keys_conflict_normally() {
    let (_engine, mut session) = setup();
    insert_result(&mut session, "1", "2").unwrap();
    let dup = insert_result(&mut session, "1", "2");
    assert!(dup.is_err(), "repeated (1, 2) must violate");
}

#[test]
fn policy_applies_to_updates_and_backfill() {
    let (_engine, mut session) = setup();
    insert_result(&mut session, "1", "NULL").unwrap();
    insert_result(&mut session, "2", "2").unwrap();
    session.commit().unwrap();
    // Update collision into the partial-null space of another row.
    let dup = session.execute("UPDATE unq SET a = 1, b = NULL WHERE a = 2", &[]);
    assert!(
        dup.is_err(),
        "update into an existing partial-null key must violate"
    );

    // Backfill: building a unique index over existing duplicate partial-null
    // rows must fail under Oracle policy.
    let (_engine2, mut session2) = {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE bf(a INTEGER, b INTEGER)", &[])
            .unwrap();
        session
            .execute("INSERT INTO bf VALUES (1, NULL)", &[])
            .unwrap();
        session
            .execute("INSERT INTO bf VALUES (1, NULL)", &[])
            .unwrap();
        session.commit().unwrap();
        (engine, session)
    };
    let build = session2.execute("CREATE UNIQUE INDEX bf_ab ON bf(a, b)", &[]);
    assert!(
        build.is_err(),
        "backfill over duplicate partial-null keys must fail under Oracle policy"
    );
}


use trixdb_sql::EngineExt as _;
