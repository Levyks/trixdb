//! Oracle statements reached through `Session::execute`: temporary-table
//! privacy, synonym resolution, dictionary comments, identity and virtual
//! columns, MERGE, INSERT ALL and PL/SQL block atomicity.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::{DbError, Value};
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, Session, SessionConfig};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for `{sql}`");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn returning_rows(
    session: &mut Session,
    sql: &str,
    binds: &[Value],
) -> (Vec<String>, Vec<Vec<Value>>) {
    let Outcome::Rows(cursor) = session
        .execute(sql, binds)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected RETURNING rows for `{sql}`");
    };
    let schema = cursor
        .schema()
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let rows = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect();
    (schema, rows)
}

fn count(session: &mut Session, table: &str) -> Value {
    rows(session, &format!("SELECT COUNT(*) FROM {table}"))[0][0].clone()
}

fn oracle_code(session: &mut Session, sql: &str) -> i32 {
    match session.execute(sql, &[]) {
        Err(error) => trixdb_sql::oracle::code(&error) as i32,
        other => panic!("{sql}: expected an ORA error, got {other:?}"),
    }
}

fn text(value: &str) -> Value {
    Value::Varchar(value.into())
}

#[test]
fn temporary_rows_are_private_and_follow_on_commit() {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::oracle());
    let mut b = engine.session(SessionConfig::oracle());
    run(
        &mut a,
        "CREATE GLOBAL TEMPORARY TABLE kept (id NUMBER PRIMARY KEY) ON COMMIT PRESERVE ROWS",
    );
    run(&mut a, "CREATE GLOBAL TEMPORARY TABLE gone (id NUMBER)");
    for session in [&mut a, &mut b] {
        // The same key in two sessions never conflicts.
        run(session, "INSERT INTO kept VALUES (1)");
        run(session, "INSERT INTO gone VALUES (1)");
        session.commit().unwrap();
        assert_eq!(count(session, "kept"), Value::Int64(1));
        assert_eq!(count(session, "gone"), Value::Int64(0));
        session.commit().unwrap();
    }
    assert!(a.execute("INSERT INTO kept VALUES (1)", &[]).is_err());
    a.rollback().unwrap();
    run(&mut a, "DELETE FROM kept");
    a.rollback().unwrap();
    assert_eq!(count(&mut a, "kept"), Value::Int64(1));
    run(&mut a, "DELETE FROM kept");
    a.commit().unwrap();
    assert_eq!(count(&mut a, "kept"), Value::Int64(0));
    assert_eq!(count(&mut b, "kept"), Value::Int64(1));
}

#[test]
fn synonyms_resolve_and_appear_in_the_dictionary() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(
        &mut s,
        "CREATE TABLE base (id NUMBER PRIMARY KEY, v NUMBER)",
    );
    run(&mut s, "CREATE SEQUENCE seq");
    run(&mut s, "CREATE SYNONYM alias_t FOR base");
    run(&mut s, "CREATE SYNONYM alias_s FOR seq");
    run(&mut s, "INSERT INTO alias_t VALUES (alias_s.NEXTVAL, 10)");
    run(
        &mut s,
        "UPDATE alias_t SET v = alias_t.v + 1 WHERE alias_t.id = 1",
    );
    assert_eq!(
        rows(&mut s, "SELECT alias_t.v FROM alias_t WHERE alias_t.id = 1"),
        [[Value::Int64(11)]]
    );
    run(&mut s, "DELETE FROM alias_t");
    assert_eq!(count(&mut s, "base"), Value::Int64(0));
    assert_eq!(
        rows(
            &mut s,
            "SELECT synonym_name, table_name FROM user_synonyms ORDER BY 1"
        ),
        [
            [text("ALIAS_S"), text("SEQ")],
            [text("ALIAS_T"), text("BASE")]
        ]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT COUNT(*) FROM user_objects WHERE object_type = 'SYNONYM'"
        ),
        [[Value::Int64(2)]]
    );
}

#[test]
fn comments_appear_in_the_dictionary() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE doc (id NUMBER, v NUMBER)");
    run(&mut s, "COMMENT ON TABLE doc IS 'documents'");
    run(&mut s, "COMMENT ON COLUMN doc.v IS 'value'");
    assert_eq!(
        rows(
            &mut s,
            "SELECT comments FROM user_tab_comments WHERE table_name = 'DOC'"
        ),
        [[text("documents")]]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT column_name, comments FROM user_col_comments WHERE table_name = 'DOC' ORDER BY 1"
        ),
        [[text("ID"), Value::Null], [text("V"), text("value")]]
    );
}

#[test]
fn identity_and_virtual_columns_refuse_supplied_values() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER GENERATED ALWAYS AS IDENTITY, a NUMBER, \
         twice NUMBER GENERATED ALWAYS AS (a * 2) VIRTUAL)",
    );
    run(&mut s, "INSERT INTO t (a) VALUES (5)");
    assert_eq!(rows(&mut s, "SELECT twice FROM t"), [[Value::Int64(10)]]);
    run(&mut s, "UPDATE t SET a = 6");
    assert_eq!(rows(&mut s, "SELECT twice FROM t"), [[Value::Int64(12)]]);
    assert_eq!(
        oracle_code(&mut s, "INSERT INTO t (id, a) VALUES (9, 1)"),
        32795
    );
    assert_eq!(
        oracle_code(&mut s, "INSERT INTO t (a, twice) VALUES (1, 1)"),
        54013
    );
    assert_eq!(oracle_code(&mut s, "UPDATE t SET twice = 1"), 54017);
    assert_eq!(oracle_code(&mut s, "UPDATE t SET id = 1"), 32796);
}

#[test]
fn merge_and_insert_all_run_through_the_session() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE src (id NUMBER, v NUMBER)");
    run(&mut s, "CREATE TABLE dst (id NUMBER PRIMARY KEY, v NUMBER)");
    run(
        &mut s,
        "INSERT ALL INTO src VALUES (1, 10) INTO src VALUES (2, 20) SELECT * FROM dual",
    );
    run(&mut s, "INSERT INTO dst VALUES (1, 0)");
    let merge = "MERGE INTO dst d USING src s ON (d.id = s.id) \
                 WHEN MATCHED THEN UPDATE SET d.v = s.v \
                 WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)";
    let done = s.execute(merge, &[]).unwrap();
    assert!(matches!(done.outcome, Outcome::Mutation(m) if m.affected == 2));
    assert_eq!(
        rows(&mut s, "SELECT id, v FROM dst ORDER BY id"),
        [
            [Value::Int64(1), Value::Int64(10)],
            [Value::Int64(2), Value::Int64(20)]
        ]
    );
    assert_eq!(
        oracle_code(
            &mut s,
            "MERGE INTO dst d USING src s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.id = s.id"
        ),
        38104
    );
    run(&mut s, "INSERT INTO src VALUES (1, 11)");
    assert_eq!(oracle_code(&mut s, merge), 30926);
}

#[test]
fn dml_returning_headings_and_conditional_insert_all_use_frontend_lowering() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE ret (id NUMBER PRIMARY KEY, v NUMBER)");
    run(&mut s, "CREATE TABLE all_hi (id NUMBER, v NUMBER)");
    run(&mut s, "CREATE TABLE all_lo (id NUMBER, v NUMBER)");
    run(&mut s, "CREATE TABLE all_src (id NUMBER, v NUMBER)");

    // INSERT lower_returning + describe_returning_bound.
    let (schema, values) = returning_rows(
        &mut s,
        "INSERT INTO ret VALUES (1, 10) RETURNING id, v AS label",
        &[],
    );
    assert_eq!(schema, ["ID", "LABEL"]);
    assert_eq!(values, [[Value::Int64(1), Value::Int64(10)]]);

    // UPDATE returning_names survives execution/cached-program instantiation.
    let (schema, values) = returning_rows(
        &mut s,
        "UPDATE ret SET v = v + ? WHERE id = 1 RETURNING id, v AS next_v",
        &[Value::Int64(5)],
    );
    assert_eq!(schema, ["ID", "NEXT_V"]);
    assert_eq!(values, [[Value::Int64(1), Value::Int64(15)]]);
    let (schema, values) = returning_rows(
        &mut s,
        "UPDATE ret SET v = v + ? WHERE id = 1 RETURNING id, v AS next_v",
        &[Value::Int64(5)],
    );
    assert_eq!(schema, ["ID", "NEXT_V"]);
    assert_eq!(values, [[Value::Int64(1), Value::Int64(20)]]);

    // DELETE lower_returning + describe_returning_bound.
    let (schema, values) = returning_rows(
        &mut s,
        "DELETE FROM ret WHERE id = 1 RETURNING id, v AS old_v",
        &[],
    );
    assert_eq!(schema, ["ID", "OLD_V"]);
    assert_eq!(values, [[Value::Int64(1), Value::Int64(20)]]);

    // Conditional INSERT ALL lowers WHEN/ELSE targets into parser-free plans.
    run(&mut s, "INSERT INTO all_src VALUES (1, 10), (2, 20)");
    let done = s
        .execute(
            "INSERT ALL WHEN v >= 20 THEN INTO all_hi VALUES (id, v) \
             ELSE INTO all_lo VALUES (id, v) SELECT id, v FROM all_src",
            &[],
        )
        .unwrap();
    assert!(matches!(done.outcome, Outcome::Mutation(m) if m.affected == 2));
    assert_eq!(
        rows(&mut s, "SELECT id, v FROM all_hi ORDER BY id"),
        [[Value::Int64(2), Value::Int64(20)]]
    );
    assert_eq!(
        rows(&mut s, "SELECT id, v FROM all_lo ORDER BY id"),
        [[Value::Int64(1), Value::Int64(10)]]
    );
}

#[test]
fn a_failing_block_undoes_only_its_own_work() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE t (id NUMBER PRIMARY KEY)");
    run(&mut s, "INSERT INTO t VALUES (1)");
    assert!(
        s.execute(
            "BEGIN INSERT INTO t VALUES (2); INSERT INTO t VALUES (1); END;",
            &[]
        )
        .is_err()
    );
    assert_eq!(count(&mut s, "t"), Value::Int64(1));
    s.rollback().unwrap();
    assert_eq!(count(&mut s, "t"), Value::Int64(0));
}

#[test]
fn read_only_sessions_refuse_writes_inside_blocks() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    run(&mut s, "CREATE TABLE t (id NUMBER)");
    s.set_read_only(true);
    for sql in [
        "INSERT INTO t VALUES (1)",
        "BEGIN INSERT INTO t VALUES (1); END;",
        "CREATE SYNONYM x FOR t",
    ] {
        assert!(
            matches!(s.execute(sql, &[]), Err(DbError::InsufficientPrivileges(_))),
            "{sql}"
        );
    }
    assert_eq!(count(&mut s, "t"), Value::Int64(0));
}


use trixdb_sql::EngineExt as _;
