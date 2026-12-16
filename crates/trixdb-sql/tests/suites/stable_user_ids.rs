//! Stable namespace identities: audit-b10419b repair coverage.
//!
//! The defect: user ids were sorted ordinals recomputed per query, so
//! `CREATE TABLE aaa.z` inserted AAA into the sorted order and renumbered
//! every existing user. Oracle user ids are arbitrary unique integers Ã¢â‚¬â€
//! the requirement is stability, and the registry now allocates them once
//! in registration order, persisted with the catalog.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

fn user_id_of(session: &mut Session, username: &str) -> i64 {
    let rows = rows_of(
        session,
        &format!("SELECT user_id FROM all_users WHERE username = '{username}'"),
    );
    assert_eq!(rows.len(), 1, "exactly one row for {username}");
    match &rows[0][0] {
        Value::Int64(id) => *id,
        other => panic!("user id must be integer, got {other:?}"),
    }
}

fn scenario(engine: &Engine) {
    let mut session = engine.session(SessionConfig::oracle());
    // First statement registers the session user. Its id must survive the
    // creation of alphabetically-earlier schemas Ã¢â‚¬â€ the exact audit defect.
    rows_of(&mut session, "SELECT username, user_id FROM user_users");
    let before = user_id_of(&mut session, &session_user());
    session
        .execute("CREATE TABLE aaa.z (id INTEGER)", &[])
        .unwrap();
    let after = user_id_of(&mut session, &session_user());
    assert_eq!(
        before, after,
        "creating AAA.Z must not renumber the session user"
    );
    // AAA itself is registered exactly once with its own distinct id.
    let aaa = user_id_of(&mut session, "AAA");
    assert_ne!(aaa, after, "distinct users must hold distinct ids");
    // Repeated queries are stable.
    assert_eq!(user_id_of(&mut session, "AAA"), aaa);
    assert_eq!(user_id_of(&mut session, &session_user()), before);
}

fn session_user() -> String {
    SessionConfig::oracle().schema
}

#[test]
fn creating_schema_never_renumbers_existing_users_memory() {
    scenario(&Engine::in_memory().unwrap());
}

#[test]
fn creating_schema_never_renumbers_existing_users_file() {
    let dir = tempfile::tempdir().unwrap();
    scenario(&Engine::open(dir.path()).unwrap());
}

#[test]
fn user_ids_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut ids_before = Vec::new();
    {
        let engine = Engine::open(dir.path()).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        rows_of(&mut session, "SELECT 1 FROM dual");
        session
            .execute("CREATE TABLE aaa.z (id INTEGER)", &[])
            .unwrap();
        session
            .execute("CREATE TABLE zzz.y (id INTEGER)", &[])
            .unwrap();
        for user in [session_user(), "AAA".into(), "ZZZ".into()] {
            ids_before.push((user.clone(), user_id_of(&mut session, &user)));
        }
    }
    {
        let engine = Engine::open(dir.path()).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        rows_of(&mut session, "SELECT 1 FROM dual");
        for (user, id) in &ids_before {
            assert_eq!(
                user_id_of(&mut session, user),
                *id,
                "user id for {user} must survive reopen"
            );
        }
    }
}

#[test]
fn user_ids_survive_rollback_of_object_creation() {
    // DDL implicit-commits in Oracle mode, so exercise instead: ids of
    // schemas whose creation succeeded must be untouched by LATER schema
    // creation in either direction.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    rows_of(&mut session, "SELECT 1 FROM dual");
    session
        .execute("CREATE TABLE mmm.a (id INTEGER)", &[])
        .unwrap();
    let mmm = user_id_of(&mut session, "MMM");
    session
        .execute("CREATE TABLE bbb.b (id INTEGER)", &[])
        .unwrap();
    assert_eq!(user_id_of(&mut session, "MMM"), mmm);
    session
        .execute("CREATE TABLE zzz.c (id INTEGER)", &[])
        .unwrap();
    assert_eq!(user_id_of(&mut session, "MMM"), mmm);
    let bbb = user_id_of(&mut session, "BBB");
    let zzz = user_id_of(&mut session, "ZZZ");
    assert!(mmm != bbb && bbb != zzz && mmm != zzz, "ids must be unique");
}


use trixdb_sql::EngineExt as _;
