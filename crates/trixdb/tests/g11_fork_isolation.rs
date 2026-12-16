//! A memory-template fork shares immutable catalog objects only: parsed view
//! text, the trigger index and compiled program units are private (G11.D).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Session, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn one(session: &mut Session, sql: &str) -> Value {
    let rows = session.query(sql, &[]).unwrap().into_rows().unwrap();
    rows[0].values[0].clone()
}

#[test]
fn forks_compile_their_own_views_triggers_and_routines() {
    let parent = Database::in_memory().unwrap();
    let mut session = parent.session().unwrap();
    run(
        &mut session,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)",
    );
    run(
        &mut session,
        "CREATE VIEW w AS SELECT v FROM t WHERE id = 1",
    );
    run(
        &mut session,
        "CREATE TRIGGER bt BEFORE INSERT ON t FOR EACH ROW BEGIN :NEW.v := :NEW.v + 1; END;",
    );
    run(
        &mut session,
        "CREATE FUNCTION f RETURN NUMBER IS BEGIN RETURN 10; END;",
    );
    run(&mut session, "INSERT INTO t VALUES (1, 1)");
    run(&mut session, "COMMIT");
    // Fill the parent's caches before forking.
    assert_eq!(one(&mut session, "SELECT v FROM w"), Value::Int64(2));
    assert_eq!(one(&mut session, "SELECT f() FROM DUAL"), Value::Int64(10));

    let fork = parent.fork_in_memory().unwrap();
    let mut child = fork.session().unwrap();
    run(
        &mut child,
        "CREATE OR REPLACE FUNCTION f RETURN NUMBER IS BEGIN RETURN 20; END;",
    );
    run(
        &mut child,
        "CREATE OR REPLACE TRIGGER bt BEFORE INSERT ON t FOR EACH ROW BEGIN :NEW.v := :NEW.v + 100; END;",
    );
    run(
        &mut child,
        "CREATE OR REPLACE VIEW w AS SELECT v FROM t WHERE id = 2",
    );
    run(&mut child, "INSERT INTO t VALUES (2, 1)");
    run(&mut child, "COMMIT");
    assert_eq!(one(&mut child, "SELECT v FROM w"), Value::Int64(101));
    assert_eq!(one(&mut child, "SELECT f() FROM DUAL"), Value::Int64(20));

    run(&mut session, "INSERT INTO t VALUES (2, 1)");
    assert_eq!(one(&mut session, "SELECT v FROM w"), Value::Int64(2));
    assert_eq!(one(&mut session, "SELECT f() FROM DUAL"), Value::Int64(10));
    assert_eq!(
        one(&mut session, "SELECT v FROM t WHERE id = 2"),
        Value::Int64(2)
    );
}



