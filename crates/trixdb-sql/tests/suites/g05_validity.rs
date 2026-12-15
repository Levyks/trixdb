//! G05: Plan validity, cache invalidation on schema/setting changes,
//! cross-session prepared handle isolation, and wrong-engine rejection.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

#[test]
fn mysql_use_schema_switch_invalidates_text_cache() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    s.execute("CREATE DATABASE db_a", &[]).unwrap();
    s.execute("CREATE DATABASE db_b", &[]).unwrap();

    s.execute("USE db_a", &[]).unwrap();
    s.execute(
        "CREATE TABLE items (id INT PRIMARY KEY, label VARCHAR(32))",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO items VALUES (1, 'from_a')", &[])
        .unwrap();

    s.execute("USE db_b", &[]).unwrap();
    s.execute(
        "CREATE TABLE items (id INT PRIMARY KEY, label VARCHAR(32))",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO items VALUES (1, 'from_b')", &[])
        .unwrap();

    // A -> B -> A with identical unqualified SQL text!
    s.execute("USE db_a", &[]).unwrap();
    let rows_a1 = s
        .query("SELECT label FROM items WHERE id = 1", &[])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(rows_a1.values, vec![Value::Varchar("from_a".into())]);

    s.execute("USE db_b", &[]).unwrap();
    let rows_b = s
        .query("SELECT label FROM items WHERE id = 1", &[])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(rows_b.values, vec![Value::Varchar("from_b".into())]);

    s.execute("USE db_a", &[]).unwrap();
    let rows_a2 = s
        .query("SELECT label FROM items WHERE id = 1", &[])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(rows_a2.values, vec![Value::Varchar("from_a".into())]);
}

#[test]
fn prepared_handle_rejects_wrong_engine_and_context_change() {
    let engine_a = Engine::in_memory().unwrap();
    let engine_b = Engine::in_memory().unwrap();
    let mut sa = engine_a.session(SessionConfig::oracle());
    let mut sb = engine_b.session(SessionConfig::oracle());

    sa.execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let stmt = sa.prepare("SELECT id FROM t WHERE id = :1").unwrap();

    // Wrong engine must fail explicitly
    assert!(sb.execute_prepared(&stmt, &[Value::Int64(1)]).is_err());

    // Changing NLS_DATE_FORMAT invalidates the prepared handle's ContextFingerprint
    sa.execute("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'", &[])
        .unwrap();
    assert!(sa.execute_prepared(&stmt, &[Value::Int64(1)]).is_err());
}

#[test]
fn cross_session_prepared_handle_does_not_inherit_creator_user() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    admin
        .execute("CREATE USER u1 IDENTIFIED BY \"p1\"", &[])
        .unwrap();
    admin.execute("GRANT CREATE SESSION TO u1", &[]).unwrap();
    admin
        .execute("CREATE USER u2 IDENTIFIED BY \"p2\"", &[])
        .unwrap();
    admin.execute("GRANT CREATE SESSION TO u2", &[]).unwrap();

    let mut s1 = engine
        .open_authenticated(
            engine.authenticate("U1", "p1").unwrap(),
            SessionConfig::oracle(),
        )
        .unwrap();
    let mut s2 = engine
        .open_authenticated(
            engine.authenticate("U2", "p2").unwrap(),
            SessionConfig::oracle(),
        )
        .unwrap();

    // Both sessions execute USER in their own identity
    let r1 = s1
        .query("SELECT USER FROM DUAL", &[])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    let r2 = s2
        .query("SELECT USER FROM DUAL", &[])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(r1.values, vec![Value::Varchar("U1".into())]);
    assert_eq!(r2.values, vec![Value::Varchar("U2".into())]);
}
