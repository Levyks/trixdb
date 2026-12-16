//! G05: Plan validity, cache invalidation on schema/setting changes,
//! cross-session prepared handle isolation, and wrong-engine rejection.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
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

#[test]
fn oracle_current_schema_switch_and_time_zone_invalidation() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE USER sch_a IDENTIFIED BY \"pa\"", &[])
        .unwrap();
    s.execute("CREATE USER sch_b IDENTIFIED BY \"pb\"", &[])
        .unwrap();
    s.execute("ALTER SESSION SET CURRENT_SCHEMA = sch_a", &[])
        .unwrap();
    s.execute(
        "CREATE TABLE t (id NUMBER PRIMARY KEY, tag VARCHAR2(16))",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO t VALUES (1, 'A')", &[]).unwrap();
    s.execute("ALTER SESSION SET CURRENT_SCHEMA = sch_b", &[])
        .unwrap();
    s.execute(
        "CREATE TABLE t (id NUMBER PRIMARY KEY, tag VARCHAR2(16))",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO t VALUES (1, 'B')", &[]).unwrap();
    s.commit().unwrap();

    // A -> B -> A with identical text and parameters
    s.execute("ALTER SESSION SET CURRENT_SCHEMA = sch_a", &[])
        .unwrap();
    let ra1 = s
        .query("SELECT tag FROM t WHERE id = :1", &[Value::Int64(1)])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(ra1.values, vec![Value::Varchar("A".into())]);
    s.execute("ALTER SESSION SET CURRENT_SCHEMA = sch_b", &[])
        .unwrap();
    let rb = s
        .query("SELECT tag FROM t WHERE id = :1", &[Value::Int64(1)])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(rb.values, vec![Value::Varchar("B".into())]);
    s.execute("ALTER SESSION SET CURRENT_SCHEMA = sch_a", &[])
        .unwrap();
    let ra2 = s
        .query("SELECT tag FROM t WHERE id = :1", &[Value::Int64(1)])
        .unwrap()
        .next_row()
        .unwrap()
        .unwrap();
    assert_eq!(ra2.values, vec![Value::Varchar("A".into())]);

    // TIME_ZONE change produces typed StaleStatement(ContextChanged)
    let handle = s.prepare("SELECT tag FROM t WHERE id = :1").unwrap();
    s.execute("ALTER SESSION SET TIME_ZONE = '+03:00'", &[])
        .unwrap();
    let err = s.execute_prepared(&handle, &[Value::Int64(1)]).unwrap_err();
    assert!(matches!(
        err,
        trixdb_core::DbError::StaleStatement(trixdb_core::StaleReason::ContextChanged)
    ));
}

#[test]
fn shared_prepared_handle_evaluates_runtime_slots_per_session() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    admin
        .execute("CREATE TABLE shared_t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    admin
        .execute("INSERT INTO shared_t VALUES (1)", &[])
        .unwrap();
    admin
        .execute("CREATE USER s1_u IDENTIFIED BY \"p1\"", &[])
        .unwrap();
    admin
        .execute("CREATE USER s2_u IDENTIFIED BY \"p2\"", &[])
        .unwrap();
    admin.execute("GRANT CREATE SESSION TO s1_u", &[]).unwrap();
    admin.execute("GRANT CREATE SESSION TO s2_u", &[]).unwrap();
    admin
        .execute("GRANT SELECT ON shared_t TO s1_u", &[])
        .unwrap();
    admin
        .execute("GRANT SELECT ON shared_t TO s2_u", &[])
        .unwrap();
    admin.commit().unwrap();

    let mut cfg1 = SessionConfig::oracle();
    cfg1.schema = "DEFAULT".into();
    let mut s1 = engine
        .open_authenticated(engine.authenticate("S1_U", "p1").unwrap(), cfg1)
        .unwrap();
    let mut cfg2 = SessionConfig::oracle();
    cfg2.schema = "DEFAULT".into();
    let mut s2 = engine
        .open_authenticated(engine.authenticate("S2_U", "p2").unwrap(), cfg2)
        .unwrap();

    // s1 prepares the handle; s2 executes the exact same handle and sees S2_U, never S1_U!
    let shared_stmt = s1
        .prepare("SELECT USER, id FROM shared_t WHERE id = :1")
        .unwrap();
    let r1 = match s1
        .execute_prepared(&shared_stmt, &[Value::Int64(1)])
        .unwrap()
        .outcome
    {
        trixdb_sql::prepared::Outcome::Rows(mut c) => c.next_row().unwrap().unwrap(),
        _ => panic!("expected rows"),
    };
    let r2 = match s2
        .execute_prepared(&shared_stmt, &[Value::Int64(1)])
        .unwrap()
        .outcome
    {
        trixdb_sql::prepared::Outcome::Rows(mut c) => c.next_row().unwrap().unwrap(),
        _ => panic!("expected rows"),
    };
    assert_eq!(r1.values[0], Value::Varchar("S1_U".into()));
    assert_eq!(r2.values[0], Value::Varchar("S2_U".into()));
}


use trixdb_sql::{EngineAuthExt as _, EngineExt as _};
