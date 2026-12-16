//! Users, roles, grants, session context and `ALTER SESSION`.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::support;

use support::rows;
use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, Session, SessionConfig};

fn config(schema: &str) -> SessionConfig {
    SessionConfig {
        schema: schema.into(),
        ..SessionConfig::oracle()
    }
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn fail(session: &mut Session, sql: &str) -> DbError {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: succeeded"),
        Err(error) => error,
    }
}

fn values(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    rows(
        session
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}")),
    )
}

fn text(value: &str) -> Value {
    Value::Varchar(value.into())
}

/// SCOTT owns a table, a view and a sequence; BOB can only log in.
fn database() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(config("SCOTT"));
    for sql in [
        "CREATE TABLE emp (id INTEGER PRIMARY KEY, sal INTEGER)",
        "CREATE VIEW ids AS SELECT id FROM emp",
        "CREATE SEQUENCE seq",
        "INSERT INTO emp VALUES (1, 100)",
        "COMMIT",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
    ] {
        run(&mut admin, sql);
    }
    (engine, admin)
}

#[test]
fn objects_without_a_grant_do_not_exist_and_revoke_applies_at_once() {
    let (engine, mut admin) = database();
    let mut bob = engine.login(config("BOB")).unwrap();
    for sql in [
        "SELECT * FROM scott.emp",
        "SELECT * FROM scott.ids",
        "SELECT (SELECT sal FROM scott.emp) FROM dual",
        "WITH x AS (SELECT * FROM scott.emp) SELECT * FROM x",
        "UPDATE scott.emp SET sal = 0",
        "SELECT scott.seq.NEXTVAL FROM dual",
    ] {
        assert!(
            matches!(fail(&mut bob, sql), DbError::TableNotFound(_)),
            "{sql}"
        );
    }
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    assert_eq!(values(&mut bob, "SELECT sal FROM scott.emp").len(), 1);
    // Visible now, so the refusal names the missing privilege.
    for sql in [
        "UPDATE scott.emp SET sal = 0",
        "DELETE FROM scott.emp",
        "INSERT INTO scott.emp VALUES (2, 2)",
        "DROP TABLE scott.emp",
        "TRUNCATE TABLE scott.emp",
    ] {
        assert!(
            matches!(fail(&mut bob, sql), DbError::InsufficientPrivileges(_)),
            "{sql}"
        );
    }
    // A revoke reaches a session with an open transaction.
    run(&mut admin, "REVOKE SELECT ON emp FROM bob");
    assert!(matches!(
        fail(&mut bob, "SELECT sal FROM scott.emp"),
        DbError::TableNotFound(_)
    ));
    assert!(matches!(
        fail(&mut admin, "REVOKE SELECT ON emp FROM bob"),
        DbError::NotGranted(_)
    ));
}

#[test]
fn prepared_and_batched_statements_are_checked_on_every_execution() {
    let (engine, mut admin) = database();
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    let select = bob.prepare("SELECT sal FROM scott.emp").unwrap();
    let insert = bob
        .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
        .unwrap();
    bob.execute_prepared(&select, &[]).unwrap();
    bob.execute_many(&insert, &[vec![Value::Int64(2), Value::Int64(1)]])
        .unwrap();
    bob.commit().unwrap();
    run(&mut admin, "REVOKE ALL ON emp FROM bob");
    assert!(bob.execute_prepared(&select, &[]).is_err());
    assert!(bob.prepare("SELECT sal FROM scott.emp").is_err());
    let refused = bob
        .execute_many(&insert, &[vec![Value::Int64(3), Value::Int64(1)]])
        .unwrap_err();
    assert!(matches!(refused.error, DbError::TableNotFound(_)));
    assert_eq!(values(&mut admin, "SELECT id FROM emp").len(), 2);
}

#[test]
fn roles_public_and_system_privileges_apply() {
    let (engine, mut admin) = database();
    let mut bob = engine.login(config("BOB")).unwrap();
    assert!(matches!(
        fail(&mut bob, "CREATE TABLE mine (id INTEGER)"),
        DbError::InsufficientPrivileges(_)
    ));
    run(&mut admin, "CREATE ROLE reader");
    run(&mut admin, "CREATE ROLE staff");
    run(&mut admin, "GRANT SELECT ON emp TO reader");
    run(&mut admin, "GRANT reader TO staff");
    run(&mut admin, "GRANT staff, RESOURCE TO bob");
    assert_eq!(values(&mut bob, "SELECT id FROM scott.emp").len(), 1);
    run(&mut bob, "CREATE TABLE mine (id INTEGER)");
    run(&mut bob, "INSERT INTO mine VALUES (1)");
    run(&mut bob, "DROP TABLE mine");
    run(&mut admin, "DROP ROLE reader");
    assert!(matches!(
        fail(&mut bob, "SELECT id FROM scott.emp"),
        DbError::TableNotFound(_)
    ));
    run(&mut admin, "GRANT SELECT ON emp TO PUBLIC");
    assert_eq!(values(&mut bob, "SELECT id FROM scott.emp").len(), 1);
    run(&mut admin, "REVOKE SELECT ON emp FROM PUBLIC");
    run(&mut admin, "GRANT SELECT ANY TABLE TO bob");
    assert_eq!(values(&mut bob, "SELECT id FROM scott.emp").len(), 1);
}

#[test]
fn grant_option_delegates_and_revoke_cascades() {
    let (engine, mut admin) = database();
    for sql in [
        "CREATE USER carol",
        "GRANT CONNECT TO carol",
        "GRANT SELECT ON emp TO bob WITH GRANT OPTION",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    let mut carol = engine.login(config("CAROL")).unwrap();
    run(&mut bob, "GRANT SELECT ON scott.emp TO carol");
    assert_eq!(values(&mut carol, "SELECT id FROM scott.emp").len(), 1);
    assert!(matches!(
        fail(&mut carol, "GRANT SELECT ON scott.emp TO PUBLIC"),
        DbError::InsufficientPrivileges(_)
    ));
    run(&mut admin, "REVOKE SELECT ON emp FROM bob");
    assert!(carol.execute("SELECT id FROM scott.emp", &[]).is_err());
}

#[test]
fn a_view_lends_its_owners_rights_only_while_the_owner_may_pass_them_on() {
    let (engine, mut admin) = database();
    for sql in [
        "CREATE USER carol",
        "GRANT CONNECT TO carol",
        "GRANT CREATE VIEW TO bob",
        "GRANT SELECT ON emp TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    let mut carol = engine.login(config("CAROL")).unwrap();
    run(&mut bob, "CREATE VIEW mirror AS SELECT id FROM scott.emp");
    run(&mut bob, "GRANT SELECT ON mirror TO carol");
    assert!(matches!(
        fail(&mut carol, "SELECT id FROM bob.mirror"),
        DbError::InsufficientPrivileges(_)
    ));
    run(&mut admin, "GRANT SELECT ON emp TO bob WITH GRANT OPTION");
    assert_eq!(values(&mut carol, "SELECT id FROM bob.mirror").len(), 1);
    // The administrator's view needs only a grant on the view.
    run(&mut admin, "GRANT SELECT ON ids TO carol");
    assert_eq!(values(&mut carol, "SELECT id FROM scott.ids").len(), 1);
}

#[test]
fn user_ids_are_stable_and_dropping_a_user_removes_its_objects_and_grants() {
    let (engine, mut admin) = database();
    let id = |engine: &Engine, name: &str| engine.catalog().pin().namespace_user_id(name);
    let (scott, bob_id) = (id(&engine, "SCOTT"), id(&engine, "BOB"));
    run(&mut admin, "CREATE USER aaa");
    assert_eq!(id(&engine, "SCOTT"), scott);
    assert_eq!(id(&engine, "BOB"), bob_id);
    assert!(matches!(
        fail(&mut admin, "CREATE USER bob"),
        DbError::NameConflict(_)
    ));
    assert!(matches!(
        fail(&mut admin, "CREATE ROLE scott"),
        DbError::NameConflict(_)
    ));
    run(&mut admin, "GRANT RESOURCE TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    run(&mut bob, "CREATE TABLE mine (id INTEGER)");
    bob.commit().unwrap();
    assert!(matches!(
        fail(&mut admin, "DROP USER bob"),
        DbError::Oracle { code: 1922, .. }
    ));
    run(&mut admin, "DROP USER bob CASCADE");
    assert!(engine.catalog().pin().table("BOB", "MINE").is_none());
    assert!(matches!(
        fail(&mut bob, "SELECT 1 FROM dual"),
        DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { .. })
    ));
    // A new user of the same name inherits nothing.
    run(&mut admin, "CREATE USER bob");
    assert!(matches!(
        engine.login(config("BOB")),
        Err(DbError::CreateSessionDenied(_))
    ));
    assert_ne!(id(&engine, "BOB"), bob_id);
}

#[test]
fn accounts_and_grants_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts.db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session(config("SCOTT"));
        for sql in [
            "CREATE TABLE emp (id INTEGER PRIMARY KEY)",
            "CREATE USER bob",
            "CREATE ROLE reader",
            "GRANT SELECT ON emp TO reader",
            "GRANT reader, CONNECT TO bob",
        ] {
            run(&mut admin, sql);
        }
    }
    let engine = Engine::open(&path).unwrap();
    let mut bob = engine.login(config("BOB")).unwrap();
    assert!(values(&mut bob, "SELECT id FROM scott.emp").is_empty());
}

#[test]
fn session_context_follows_alter_session_and_reset() {
    let (engine, mut admin) = database();
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    let context = "SELECT USER, SYS_CONTEXT('USERENV','SESSION_USER'), \
                   SYS_CONTEXT('USERENV','CURRENT_SCHEMA') FROM dual";
    assert_eq!(
        values(&mut bob, context),
        vec![vec![text("BOB"), text("BOB"), text("BOB")]]
    );
    assert!(bob.execute("SELECT id FROM emp", &[]).is_err());
    run(&mut bob, "ALTER SESSION SET CURRENT_SCHEMA = scott");
    assert_eq!(
        values(&mut bob, context),
        vec![vec![text("BOB"), text("BOB"), text("SCOTT")]]
    );
    assert_eq!(values(&mut bob, "SELECT id FROM emp").len(), 1);
    // The current schema changes name resolution, not rights.
    assert!(bob.execute("SELECT id FROM ids", &[]).is_err());

    run(&mut bob, "ALTER SESSION SET NLS_DATE_FORMAT = 'DD/MM/YYYY'");
    run(&mut bob, "ALTER SESSION SET TIME_ZONE = '-03:30'");
    assert_eq!(
        values(&mut bob, "SELECT SESSIONTIMEZONE FROM dual"),
        vec![vec![text("-03:30")]]
    );
    assert_eq!(
        values(&mut bob, "SELECT TO_DATE('31/01/2026') FROM dual"),
        values(
            &mut bob,
            "SELECT TO_DATE('2026-01-31', 'YYYY-MM-DD') FROM dual"
        )
    );
    assert!(matches!(
        values(&mut bob, "SELECT CURRENT_TIMESTAMP FROM dual")[0][0],
        Value::TimestampTz {
            offset_minutes: -210,
            ..
        }
    ));
    assert!(matches!(
        fail(&mut bob, "ALTER SESSION SET CURRENT_SCHEMA = nobody"),
        DbError::UnknownSchema(_)
    ));

    bob.reset().unwrap();
    assert_eq!(
        values(&mut bob, context),
        vec![vec![text("BOB"), text("BOB"), text("BOB")]]
    );
    assert_eq!(
        values(&mut bob, "SELECT SESSIONTIMEZONE FROM dual"),
        vec![vec![text("+00:00")]]
    );
    assert_eq!(bob.config().date_format, None);
}

#[test]
fn creating_a_user_does_not_abort_another_transaction() {
    let (engine, mut admin) = database();
    let mut writer = engine.session(config("SCOTT"));
    run(&mut writer, "UPDATE emp SET sal = 5 WHERE id = 1");
    run(&mut admin, "CREATE USER dave");
    run(&mut admin, "GRANT SELECT ON emp TO dave");
    writer.commit().unwrap();
}

#[test]
fn zoned_clock_readings_work_with_zone_less_columns() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config("SCOTT"));
    for sql in [
        "CREATE TABLE log (id INTEGER PRIMARY KEY, at TIMESTAMP DEFAULT SYSTIMESTAMP, d DATE)",
        "CREATE INDEX log_at ON log (at)",
        "INSERT INTO log (id, d) VALUES (1, CURRENT_TIMESTAMP)",
        "INSERT INTO log VALUES (2, SYSTIMESTAMP, SYSDATE)",
    ] {
        run(&mut session, sql);
    }
    assert_eq!(
        values(
            &mut session,
            "SELECT id FROM log WHERE at <= SYSTIMESTAMP AND d <= CURRENT_TIMESTAMP ORDER BY id"
        )
        .len(),
        2
    );
}

#[test]
fn passwords_are_verified_without_being_stored() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("passwords.db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut owner = engine.session(config("SCOTT"));
        run(&mut owner, "CREATE USER bob IDENTIFIED BY Sekrit_Phrase");
        run(
            &mut owner,
            "CREATE USER carol IDENTIFIED BY \"with space!\"",
        );
        run(&mut owner, "CREATE USER nobody");
        run(&mut owner, "CREATE ROLE readers");
    }
    let mut pending = vec![directory.path().to_path_buf()];
    let mut files = 0;
    while let Some(entry) = pending.pop() {
        if entry.is_dir() {
            pending.extend(std::fs::read_dir(entry).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        files += 1;
        let bytes = std::fs::read(entry).unwrap();
        for secret in ["Sekrit_Phrase", "with space!"] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
    }
    assert!(files > 0);
    let engine = Engine::open(&path).unwrap();
    let check = |user: &str, password: &str| engine.verify_password(user, password).unwrap();
    assert!(check("BOB", "Sekrit_Phrase"));
    // Passwords keep their case; names fold.
    assert!(!check("BOB", "sekrit_phrase"));
    assert!(check("CAROL", "with space!"));
    for user in ["NOBODY", "READERS", "SCOTT", "GHOST"] {
        assert!(!check(user, ""));
        assert!(engine.verifiers(user).unwrap().is_none());
    }
    assert!(engine.authenticate("GHOST", "").is_err());

    let mut owner = engine.session(config("SCOTT"));
    run(&mut owner, "ALTER USER bob IDENTIFIED BY second");
    assert!(check("BOB", "second"));
    assert!(!check("BOB", "Sekrit_Phrase"));
    run(&mut owner, "GRANT CREATE SESSION TO bob");
    let mut bob = support::login_as(&engine, "BOB", "second", config("BOB")).unwrap();
    run(&mut bob, "ALTER USER bob IDENTIFIED BY third");
    assert!(check("BOB", "third"));
    assert!(matches!(
        bob.execute("ALTER USER carol IDENTIFIED BY mine", &[]),
        Err(DbError::InsufficientPrivileges(_))
    ));
    run(&mut owner, "DROP USER bob CASCADE");
    assert!(!check("BOB", "third"));
    assert!(support::login_as(&engine, "BOB", "third", config("BOB")).is_err());
}

#[test]
fn missing_create_session_maps_to_ora_01045() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(config("SCOTT"));
    run(&mut owner, "CREATE USER locked_user IDENTIFIED BY secret");
    let Err(err) = support::login_as(&engine, "LOCKED_USER", "secret", config("LOCKED_USER"))
    else {
        panic!("expected CreateSessionDenied");
    };
    assert!(
        matches!(err, DbError::CreateSessionDenied(_)),
        "expected CreateSessionDenied, got {err:?}"
    );
    assert_eq!(trixdb_sql::oracle::code(&err), 1045);
    assert_eq!(trixdb_sql::mysql::code(&err), 1045);
}

#[test]
fn a_login_session_follows_its_principal_not_its_name() {
    let (engine, mut admin) = database();
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    assert_eq!(values(&mut bob, "SELECT sal FROM scott.emp").len(), 1);
    // Changing the current schema never changes the user.
    run(&mut bob, "ALTER SESSION SET CURRENT_SCHEMA = scott");
    assert_eq!(bob.user(), "BOB");
    assert_eq!(values(&mut bob, "SELECT sal FROM emp").len(), 1);

    // Another BOB with every right the first had is still another principal.
    for sql in [
        "DROP USER bob",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
        "GRANT SELECT ON emp TO bob",
    ] {
        run(&mut admin, sql);
    }
    assert!(matches!(
        fail(&mut bob, "SELECT sal FROM emp"),
        DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { .. })
    ));
    assert!(matches!(
        fail(&mut bob, "ALTER SESSION SET CURRENT_SCHEMA = bob"),
        DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { .. })
    ));
    let mut again = engine.login(config("BOB")).unwrap();
    assert_eq!(values(&mut again, "SELECT sal FROM scott.emp").len(), 1);
}


use trixdb_sql::{EngineAuthExt as _, EngineExt as _};
