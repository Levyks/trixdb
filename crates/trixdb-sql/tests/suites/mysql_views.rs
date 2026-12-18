//! MySQL view options and updatable-view writes.

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, SessionConfig};

fn mysql() -> SessionConfig {
    SessionConfig::mysql()
}

fn run(session: &mut trixdb_sql::Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn fail(session: &mut trixdb_sql::Session, sql: &str) -> trixdb_core::DbError {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: succeeded"),
        Err(error) => error,
    }
}

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn int(value: i64) -> Value {
    Value::Int64(value)
}

fn text(value: &str) -> Value {
    Value::Varchar(value.to_string())
}

#[test]
fn view_options_parse_and_shows_stored_metadata() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig {
        schema: "corpus".into(),
        user: "root".into(),
        ..mysql()
    });
    run(
        &mut session,
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(50))",
    );
    run(
        &mut session,
        "CREATE ALGORITHM=MERGE VIEW vm AS SELECT id, name FROM teams WHERE id < 3",
    );
    run(
        &mut session,
        "CREATE DEFINER=CURRENT_USER SQL SECURITY DEFINER VIEW vd AS SELECT id FROM teams",
    );
    run(
        &mut session,
        "CREATE DEFINER=CURRENT_USER() SQL SECURITY DEFINER VIEW vd2 AS SELECT id FROM teams",
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM vd2"),
        vec![vec![int(0)]]
    );
    run(
        &mut session,
        "CREATE SQL SECURITY INVOKER VIEW vi AS SELECT id FROM teams",
    );
    run(
        &mut session,
        "CREATE VIEW vc AS SELECT id FROM teams WHERE id > 0 WITH LOCAL CHECK OPTION",
    );
    let shown = rows(&mut session, "SHOW CREATE VIEW vm");
    let ddl = match shown[0][1].clone() {
        Value::Varchar(text) => text,
        other => panic!("unexpected DDL value {other:?}"),
    };
    assert!(ddl.contains("ALGORITHM=MERGE"), "{ddl}");
    assert!(ddl.contains("DEFINER=`root`@`%`"), "{ddl}");
    assert!(ddl.contains("SQL SECURITY DEFINER"), "{ddl}");
    let shown = rows(&mut session, "SHOW CREATE VIEW vi");
    let Value::Varchar(ddl) = shown[0][1].clone() else {
        panic!("expected text");
    };
    assert!(ddl.contains("SQL SECURITY INVOKER"), "{ddl}");
    let shown = rows(&mut session, "SHOW CREATE VIEW vc");
    let Value::Varchar(ddl) = shown[0][1].clone() else {
        panic!("expected text");
    };
    assert!(ddl.contains("WITH LOCAL CHECK OPTION"), "{ddl}");
    let meta = rows(
        &mut session,
        "SELECT CHECK_OPTION FROM information_schema.views WHERE table_name = 'vc'",
    );
    assert_eq!(meta, vec![vec![text("LOCAL")]]);
}

#[test]
fn updatable_view_insert_update_delete_reach_the_base_table() {
    let mut session = Engine::in_memory().unwrap().session(mysql());
    run(
        &mut session,
        "CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(50), extra INT DEFAULT 7)",
    );
    run(&mut session, "CREATE VIEW v AS SELECT id, name FROM t");
    run(&mut session, "INSERT INTO v VALUES (1, 'one')");
    assert_eq!(
        rows(&mut session, "SELECT id, name, extra FROM t"),
        vec![vec![int(1), text("one"), int(7)]]
    );
    run(&mut session, "UPDATE v SET name = 'updated' WHERE id = 1");
    assert_eq!(
        rows(&mut session, "SELECT name FROM v"),
        vec![vec![text("updated")]]
    );
    run(&mut session, "DELETE FROM v WHERE id = 1");
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM t"),
        vec![vec![int(0)]]
    );

    // Renamed and reordered columns map through the view's projection.
    run(
        &mut session,
        "CREATE VIEW named (label, ident) AS SELECT name, id FROM t WHERE id > 0",
    );
    run(&mut session, "INSERT INTO named VALUES ('first', 5)");
    assert_eq!(
        rows(&mut session, "SELECT id, name FROM t"),
        vec![vec![int(5), text("first")]]
    );
    run(
        &mut session,
        "UPDATE named SET label = 'second' WHERE ident = 5",
    );
    assert_eq!(
        rows(&mut session, "SELECT name FROM t"),
        vec![vec![text("second")]]
    );

    // A wildcard view expands to direct base columns, while an expression
    // column is readable and updatable only through its base column.
    run(&mut session, "CREATE VIEW star AS SELECT * FROM t");
    run(&mut session, "INSERT INTO star VALUES (8, 'star', 9)");
    assert_eq!(
        rows(&mut session, "SELECT extra FROM t WHERE id = 8"),
        vec![vec![int(9)]]
    );
    run(
        &mut session,
        "CREATE VIEW with_expr AS SELECT id, name, id * 2 AS doubled FROM t",
    );
    run(
        &mut session,
        "UPDATE with_expr SET name = 'expr' WHERE doubled = 16",
    );
    assert_eq!(
        rows(&mut session, "SELECT name FROM t WHERE id = 8"),
        vec![vec![text("expr")]]
    );
    let error = fail(
        &mut session,
        "UPDATE with_expr SET doubled = 1 WHERE id = 8",
    );
    assert_eq!(trixdb_sql::mysql::code(&error), 1288, "{error:?}");
}

#[test]
fn check_option_rejects_out_of_view_rows_with_1369() {
    let mut session = Engine::in_memory().unwrap().session(mysql());
    run(
        &mut session,
        "CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(50))",
    );
    run(
        &mut session,
        "CREATE VIEW vc AS SELECT id, name FROM t WHERE id > 0 WITH CASCADED CHECK OPTION",
    );
    let error = fail(&mut session, "INSERT INTO vc VALUES (-1, 'Bad')");
    assert_eq!(trixdb_sql::mysql::code(&error), 1369, "{error:?}");
    assert!(
        error.to_string().contains("CHECK OPTION failed"),
        "{error:?}"
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM t"),
        vec![vec![int(0)]]
    );
    run(&mut session, "INSERT INTO vc VALUES (1, 'Good')");
    let error = fail(&mut session, "UPDATE vc SET id = -1 WHERE id = 1");
    assert_eq!(trixdb_sql::mysql::code(&error), 1369, "{error:?}");
    assert_eq!(rows(&mut session, "SELECT id FROM t"), vec![vec![int(1)]]);
}

#[test]
fn nested_check_option_local_and_cascaded_follow_standard_rules() {
    let mut session = Engine::in_memory().unwrap().session(mysql());
    run(&mut session, "CREATE TABLE t (a INT)");
    run(
        &mut session,
        "CREATE VIEW v1 AS SELECT a FROM t WHERE a < 2 WITH CHECK OPTION",
    );
    run(
        &mut session,
        "CREATE VIEW v2 AS SELECT a FROM v1 WHERE a > 0 WITH LOCAL CHECK OPTION",
    );
    run(
        &mut session,
        "CREATE VIEW v3 AS SELECT a FROM v1 WHERE a > 0 WITH CASCADED CHECK OPTION",
    );
    assert_eq!(
        trixdb_sql::mysql::code(&fail(&mut session, "INSERT INTO v2 VALUES (2)")),
        1369
    );
    assert_eq!(
        trixdb_sql::mysql::code(&fail(&mut session, "INSERT INTO v3 VALUES (2)")),
        1369
    );
    assert_eq!(
        trixdb_sql::mysql::code(&fail(&mut session, "INSERT INTO v2 VALUES (-1)")),
        1369
    );

    run(
        &mut session,
        "CREATE VIEW v0 AS SELECT a FROM t WHERE a < 10",
    );
    run(
        &mut session,
        "CREATE VIEW vl AS SELECT a FROM v0 WHERE a > 0 WITH LOCAL CHECK OPTION",
    );
    run(
        &mut session,
        "CREATE VIEW vcs AS SELECT a FROM v0 WHERE a > 0 WITH CASCADED CHECK OPTION",
    );
    run(&mut session, "INSERT INTO vl VALUES (5)");
    run(&mut session, "INSERT INTO vl VALUES (11)");
    assert_eq!(
        trixdb_sql::mysql::code(&fail(&mut session, "INSERT INTO vcs VALUES (11)")),
        1369
    );
}

#[test]
fn definer_and_invoker_views_use_their_declared_rights() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig {
        schema: "APP".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE TABLE secret (id INTEGER PRIMARY KEY)",
        "INSERT INTO secret VALUES (1)",
        "COMMIT",
        "CREATE USER bob IDENTIFIED BY secret",
        "CREATE USER carol IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
        "GRANT CREATE SESSION TO carol",
        "GRANT CREATE VIEW TO bob",
        "GRANT SELECT ON secret TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = crate::support::login_as(
        &engine,
        "BOB",
        "secret",
        SessionConfig {
            schema: "BOB".into(),
            ..mysql()
        },
    )
    .unwrap();
    run(
        &mut bob,
        "CREATE DEFINER=CURRENT_USER SQL SECURITY DEFINER VIEW vd AS SELECT id FROM app.secret",
    );
    run(
        &mut bob,
        "CREATE SQL SECURITY INVOKER VIEW vi AS SELECT id FROM app.secret",
    );
    run(&mut admin, "GRANT SELECT ON bob.vd TO carol");
    run(&mut admin, "GRANT SELECT ON bob.vi TO carol");
    run(&mut bob, "COMMIT");

    let mut carol = crate::support::login_as(
        &engine,
        "CAROL",
        "secret",
        SessionConfig {
            schema: "CAROL".into(),
            ..mysql()
        },
    )
    .unwrap();
    assert_eq!(
        rows(&mut carol, "SELECT id FROM bob.vd"),
        vec![vec![int(1)]]
    );
    assert!(
        carol.execute("SELECT id FROM bob.vi", &[]).is_err(),
        "invoker view needs the caller's privilege on the base table"
    );
    run(&mut admin, "GRANT SELECT ON secret TO carol");
    assert_eq!(
        rows(&mut carol, "SELECT id FROM bob.vi"),
        vec![vec![int(1)]]
    );
    run(&mut admin, "REVOKE SELECT ON secret FROM bob");
    assert!(
        carol.execute("SELECT id FROM bob.vd", &[]).is_err(),
        "definer view stops when its owner loses the base privilege"
    );
    assert_eq!(
        rows(&mut carol, "SELECT id FROM bob.vi"),
        vec![vec![int(1)]]
    );
}

#[test]
fn non_updatable_view_forms_are_refused() {
    let mut session = Engine::in_memory().unwrap().session(mysql());
    run(&mut session, "CREATE TABLE t (a INT)");
    run(
        &mut session,
        "CREATE VIEW grouped AS SELECT COUNT(*) AS c FROM t GROUP BY a",
    );
    let error = fail(&mut session, "INSERT INTO grouped VALUES (1)");
    assert_eq!(trixdb_sql::mysql::code(&error), 1471, "{error:?}");
    let error = fail(&mut session, "DELETE FROM grouped");
    assert_eq!(trixdb_sql::mysql::code(&error), 1288, "{error:?}");
    run(
        &mut session,
        "CREATE ALGORITHM=TEMPTABLE VIEW materialized AS SELECT a FROM t",
    );
    let error = fail(&mut session, "DELETE FROM materialized");
    assert_eq!(trixdb_sql::mysql::code(&error), 1288, "{error:?}");
    let error = fail(&mut session, "INSERT INTO materialized VALUES (1)");
    assert_eq!(trixdb_sql::mysql::code(&error), 1471, "{error:?}");
}
