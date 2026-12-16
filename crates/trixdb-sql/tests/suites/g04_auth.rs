//! G04: Trusted vs authenticated access, principal leases, bind validation,
//! and atomic idempotent bootstrap admin.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Barrier};

use crate::support::rows;
use trixdb_core::{DbError, Value};
use trixdb_sql::auth::{
    AuthenticatedIdentity, DevCredentials, ListenerAuth, validate_listener_bind,
};
use trixdb_sql::security::Access;
use trixdb_sql::{Engine, Session, SessionConfig};
use trixdb_storage::{FaultMode, FaultPoint, RedbKv, Storage};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let result = rows(
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}")),
    );
    match &result[0][0] {
        Value::Int64(n) => *n,
        other => panic!("{sql}: {other:?}"),
    }
}

/// An engine with the owner session and `ALICE` who may only log in.
fn with_alice() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    run(&mut admin, "CREATE USER alice IDENTIFIED BY \"secret1\"");
    run(&mut admin, "GRANT CREATE SESSION TO alice");
    (engine, admin)
}

fn is_dba(engine: &Engine, user: &str) -> bool {
    Access::of(&engine.catalog().pin(), user).is_some_and(|access| access.is_dba())
}

#[test]
fn authenticated_lease_enforces_identity_engine_and_recreation() {
    let engine_a = Engine::in_memory().unwrap();
    let engine_b = Engine::in_memory().unwrap();
    let mut admin = engine_a.session(SessionConfig::oracle());

    admin
        .execute("CREATE USER alice IDENTIFIED BY \"secret1\"", &[])
        .unwrap();
    admin.execute("GRANT CREATE SESSION TO alice", &[]).unwrap();
    admin.execute("CREATE ROLE staff", &[]).unwrap();

    // Wrong password rejected
    assert!(engine_a.authenticate("ALICE", "wrong").is_err());
    // Missing user rejected
    assert!(matches!(
        engine_a.authenticate("NOBODY", "secret1"),
        Err(DbError::UnknownPrincipal(_))
    ));
    // Role cannot authenticate as user
    assert!(matches!(
        engine_a.authenticate("STAFF", "secret1"),
        Err(DbError::UnknownPrincipal(_))
    ));

    // Valid authentication produces a lease bound to engine_a and ALICE's id
    let lease = engine_a.authenticate("ALICE", "secret1").unwrap();
    assert_eq!(lease.user(), "ALICE");

    // Wrong engine rejects the lease
    assert!(
        engine_b
            .open_authenticated(lease.clone(), SessionConfig::oracle())
            .is_err()
    );

    // Valid engine opens restricted session
    let mut alice = engine_a
        .open_authenticated(lease.clone(), SessionConfig::oracle())
        .unwrap();
    assert_eq!(alice.user(), "ALICE");
    assert!(alice.query("SELECT 1 FROM DUAL", &[]).is_ok());

    // Drop and recreate ALICE under same name: old lease must be rejected
    // because stable principal ID changed!
    admin.execute("DROP USER alice", &[]).unwrap();
    admin
        .execute("CREATE USER alice IDENTIFIED BY \"secret2\"", &[])
        .unwrap();
    admin.execute("GRANT CREATE SESSION TO alice", &[]).unwrap();
    assert!(matches!(
        engine_a.open_authenticated(lease, SessionConfig::oracle()),
        Err(DbError::UnknownPrincipal(_))
    ));
}

#[test]
fn listener_bind_validation_and_secret_redaction() {
    let dev = DevCredentials::new("super-secret-pw").unwrap();
    let dbg = format!("{dev:?}");
    assert!(!dbg.contains("super-secret-pw"));

    let auth = ListenerAuth::DevelopmentLoopback(dev);
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1521),
            &auth
        )
        .is_ok()
    );
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 3306),
            &auth
        )
        .is_ok()
    );
    // Wildcard IPv4/IPv6 and external IP refused
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1521),
            &auth
        )
        .is_err()
    );
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 3306),
            &auth
        )
        .is_err()
    );
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 3306),
            &auth
        )
        .is_err()
    );
    // IPv4-mapped IPv6 (including mapped loopback and mapped wildcard) is
    // refused; the rest of 127.0.0.0/8 is loopback.
    for (addr, ok) in [
        ("[::ffff:127.0.0.1]:1521", false),
        ("[::ffff:0.0.0.0]:1521", false),
        ("[::ffff:10.0.0.5]:1521", false),
        ("127.0.0.2:1521", true),
        ("127.255.255.254:1521", true),
    ] {
        let addr: SocketAddr = addr.parse().unwrap();
        assert_eq!(validate_listener_bind(addr, &auth).is_ok(), ok, "{addr}");
        assert!(
            validate_listener_bind(addr, &ListenerAuth::CatalogOnly).is_ok(),
            "{addr}"
        );
    }
    // CatalogOnly allows any bind address
    assert!(
        validate_listener_bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 3306),
            &ListenerAuth::CatalogOnly
        )
        .is_ok()
    );
}

#[test]
fn bootstrap_admin_is_idempotent_and_preserves_existing_principals() {
    let engine = Engine::in_memory().unwrap();
    engine.ensure_bootstrap_admin("sysadmin", "pw1").unwrap();
    assert!(engine.verify_password("SYSADMIN", "pw1").unwrap());

    // Second call with different password does NOT overwrite existing password
    engine.ensure_bootstrap_admin("sysadmin", "pw2").unwrap();
    assert!(engine.verify_password("SYSADMIN", "pw1").unwrap());
    assert!(!engine.verify_password("SYSADMIN", "pw2").unwrap());

    // Same-name role returns NameConflict
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE ROLE ops", &[]).unwrap();
    assert!(matches!(
        engine.ensure_bootstrap_admin("ops", "pw3"),
        Err(DbError::NameConflict(_))
    ));
}

#[test]
fn same_name_recreation_is_another_principal_at_open_and_for_open_sessions() {
    let (engine, mut admin) = with_alice();
    let lease = engine.authenticate("ALICE", "secret1").unwrap();
    let mut open = engine
        .open_authenticated(lease.clone(), SessionConfig::oracle())
        .unwrap();
    assert_eq!(count(&mut open, "SELECT 1 FROM dual"), 1);

    // Same name, same password, same rights: still another principal.
    run(&mut admin, "DROP USER alice");
    run(&mut admin, "CREATE USER alice IDENTIFIED BY \"secret1\"");
    run(&mut admin, "GRANT CREATE SESSION TO alice");
    assert!(matches!(
        engine.open_authenticated(lease, SessionConfig::oracle()),
        Err(DbError::UnknownPrincipal(_))
    ));
    // The open session does not inherit the new principal's rights: every
    // later statement of every kind is refused.
    for sql in [
        "SELECT 1 FROM dual",
        "CREATE TABLE t (id INTEGER)",
        "COMMIT",
    ] {
        assert!(
            matches!(
                open.execute(sql, &[]),
                Err(DbError::Identity(
                    trixdb_core::IdentityFault::PrincipalGone { .. }
                ))
            ),
            "{sql}"
        );
    }
    assert!(open.prepare("SELECT 1 FROM dual").is_err());
    // The new principal's own login is unaffected.
    let fresh = engine.authenticate("ALICE", "secret1").unwrap();
    let mut fresh = engine
        .open_authenticated(fresh, SessionConfig::oracle())
        .unwrap();
    assert_eq!(count(&mut fresh, "SELECT 1 FROM dual"), 1);

    // A plain drop (no recreation) never degrades into an owner session.
    let lease = engine.authenticate("ALICE", "secret1").unwrap();
    run(&mut admin, "DROP USER alice");
    for identity in [
        AuthenticatedIdentity::Catalog(lease),
        AuthenticatedIdentity::Catalog(engine_b_lease()),
    ] {
        assert!(
            engine
                .open_session(identity, SessionConfig::oracle())
                .is_err()
        );
    }
    assert!(fresh.execute("SELECT 1 FROM dual", &[]).is_err());
}

/// A lease of a different engine instance that has a user of the same name.
fn engine_b_lease() -> trixdb_sql::auth::PrincipalLease {
    let (other, _admin) = with_alice();
    other.authenticate("ALICE", "secret1").unwrap()
}

#[test]
fn rotation_between_verification_and_open_is_refused_but_unrelated_ddl_is_not() {
    let (engine, mut admin) = with_alice();
    let mut open = engine
        .open_authenticated(
            engine.authenticate("ALICE", "secret1").unwrap(),
            SessionConfig::oracle(),
        )
        .unwrap();

    // Unrelated catalog changes between verification and open do not matter.
    let lease = engine.authenticate("ALICE", "secret1").unwrap();
    run(&mut admin, "CREATE TABLE unrelated (id INTEGER)");
    run(&mut admin, "CREATE USER carol IDENTIFIED BY \"pw\"");
    run(&mut admin, "GRANT CREATE SESSION TO carol");
    run(&mut admin, "ALTER USER carol IDENTIFIED BY \"pw2\"");
    let mut opened = engine
        .open_authenticated(lease, SessionConfig::oracle())
        .unwrap();
    assert_eq!(count(&mut opened, "SELECT 1 FROM dual"), 1);

    // A rotation of ALICE's own password in that window is refused ...
    let lease = engine.authenticate("ALICE", "secret1").unwrap();
    run(&mut admin, "ALTER USER alice IDENTIFIED BY \"secret2\"");
    assert!(matches!(
        engine.open_authenticated(lease, SessionConfig::oracle()),
        Err(DbError::Identity(
            trixdb_core::IdentityFault::CredentialsChanged { .. }
        ))
    ));
    // ... even back to the same text, because every derivation is salted.
    let lease = engine.authenticate("ALICE", "secret2").unwrap();
    run(&mut admin, "ALTER USER alice IDENTIFIED BY \"secret2\"");
    assert!(
        engine
            .open_authenticated(lease, SessionConfig::oracle())
            .is_err()
    );
    // Rotation affects new opens only: sessions already open continue.
    assert_eq!(count(&mut open, "SELECT 1 FROM dual"), 1);
    assert!(engine.authenticate("ALICE", "secret1").is_err());
    let fresh = engine.authenticate("ALICE", "secret2").unwrap();
    engine
        .open_authenticated(fresh, SessionConfig::oracle())
        .unwrap();
    // Losing CREATE SESSION is refused at open, and applies to nothing else.
    let lease = engine.authenticate("ALICE", "secret2").unwrap();
    run(&mut admin, "REVOKE CREATE SESSION FROM alice");
    assert!(matches!(
        engine.open_authenticated(lease, SessionConfig::oracle()),
        Err(DbError::CreateSessionDenied(_))
    ));
}

#[test]
fn login_tickets_are_for_users_with_a_verifier_and_verify_before_leasing() {
    let (engine, mut admin) = with_alice();
    run(&mut admin, "CREATE ROLE staff");
    run(&mut admin, "CREATE USER nopw");
    assert!(engine.login_ticket("NOBODY").unwrap().is_none());
    assert!(matches!(
        engine.login_ticket("STAFF"),
        Err(DbError::UnknownPrincipal(_))
    ));
    assert!(matches!(
        engine.login_ticket("NOPW"),
        Err(DbError::Identity(
            trixdb_core::IdentityFault::NoVerifier { .. }
        ))
    ));
    let ticket = engine.login_ticket("ALICE").unwrap().unwrap();
    assert!(ticket.verify_password("wrong").is_err());
    assert_eq!(ticket.verify_password("secret1").unwrap().user(), "ALICE");
    let shown = format!("{ticket:?} {:?}", ticket.oracle_verifier());
    assert!(
        !shown.contains("secret1") && !shown.contains("salt"),
        "{shown}"
    );
}

#[test]
fn live_grants_apply_to_a_historical_snapshot() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE TABLE emp (id INTEGER PRIMARY KEY)",
        "INSERT INTO emp VALUES (1)",
        "COMMIT",
        "CREATE USER bob IDENTIFIED BY \"pw\"",
        "GRANT CREATE SESSION TO bob",
        "GRANT SELECT ON emp TO bob",
    ] {
        run(&mut admin, sql);
    }
    let lease = engine.authenticate("BOB", "pw").unwrap();
    let mut bob = engine
        .open_authenticated(lease, SessionConfig::oracle())
        .unwrap();
    run(&mut bob, "SET TRANSACTION READ ONLY");
    assert_eq!(count(&mut bob, "SELECT COUNT(*) FROM scott.emp"), 1);
    run(&mut admin, "INSERT INTO emp VALUES (2)");
    run(&mut admin, "COMMIT");
    // The grant held when the snapshot began does not count once revoked ...
    run(&mut admin, "REVOKE SELECT ON emp FROM bob");
    assert!(matches!(
        bob.execute("SELECT COUNT(*) FROM scott.emp", &[]),
        Err(DbError::TableNotFound(_))
    ));
    // ... and a grant made afterwards applies to the objects and rows of the
    // snapshot, which does not see the second row.
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    assert_eq!(count(&mut bob, "SELECT COUNT(*) FROM scott.emp"), 1);
}

#[test]
fn development_identity_never_becomes_a_catalog_session() {
    let (engine, mut admin) = with_alice();
    run(&mut admin, "CREATE ROLE staff");
    let dev = |user: &str| AuthenticatedIdentity::DevelopmentLoopback { user: user.into() };
    // An unregistered development name is an owner of its own schema.
    let mut zed = engine
        .open_session(dev("zed"), SessionConfig::oracle())
        .unwrap();
    assert_eq!(zed.user(), "ZED");
    run(&mut zed, "CREATE TABLE mine (id INTEGER)");
    // Names that are principals - users, roles, predefined roles - are refused,
    // including a name that became a user after the development login.
    for name in ["alice", "STAFF", "dba"] {
        assert!(
            matches!(
                engine.open_session(dev(name), SessionConfig::oracle()),
                Err(DbError::Identity(
                    trixdb_core::IdentityFault::DevelopmentRefused(_)
                ))
            ),
            "{name}"
        );
    }
    run(&mut admin, "CREATE USER yan IDENTIFIED BY \"pw\"");
    assert!(
        engine
            .open_session(dev("YAN"), SessionConfig::oracle())
            .is_err()
    );
}

#[test]
fn bootstrap_keeps_existing_identities_and_never_elevates() {
    let (engine, mut admin) = with_alice();
    run(&mut admin, "CREATE ROLE ops");
    // A pre-existing non-admin stays a non-admin with its own password.
    engine.ensure_bootstrap_admin("alice", "other").unwrap();
    assert!(!is_dba(&engine, "ALICE"));
    assert!(engine.verify_password("ALICE", "secret1").unwrap());
    assert!(!engine.verify_password("ALICE", "other").unwrap());
    // A rotated administrator keeps the rotated password.
    engine.ensure_bootstrap_admin("boss", "pw1").unwrap();
    assert!(is_dba(&engine, "BOSS"));
    run(&mut admin, "ALTER USER boss IDENTIFIED BY \"rotated\"");
    engine.ensure_bootstrap_admin("BOSS", "pw1").unwrap();
    assert!(engine.verify_password("BOSS", "rotated").unwrap());
    assert!(!engine.verify_password("BOSS", "pw1").unwrap());
    // Roles and predefined role names are conflicts and stay roles.
    for name in ["ops", "dba", "PUBLIC"] {
        assert!(
            matches!(
                engine.ensure_bootstrap_admin(name, "pw"),
                Err(DbError::NameConflict(_))
            ),
            "{name}"
        );
    }
    assert!(
        engine
            .catalog()
            .pin()
            .principal("OPS")
            .is_some_and(|p| p.kind == trixdb_sql::security::PrincipalKind::Role)
    );
    // The administrator really administers.
    let lease = engine.authenticate("BOSS", "rotated").unwrap();
    let mut boss = engine
        .open_authenticated(lease, SessionConfig::oracle())
        .unwrap();
    run(&mut boss, "CREATE USER made_by_boss IDENTIFIED BY \"pw\"");
}

#[test]
fn concurrent_bootstrap_initializers_both_succeed_and_exactly_one_creates() {
    for _ in 0..4 {
        let engine = Engine::in_memory().unwrap();
        let barrier = Arc::new(Barrier::new(8));
        std::thread::scope(|scope| {
            for n in 0..8 {
                let (engine, barrier) = (engine.clone(), barrier.clone());
                scope.spawn(move || {
                    barrier.wait();
                    engine
                        .ensure_bootstrap_admin("boss", &format!("pw{n}"))
                        .unwrap();
                });
            }
        });
        let catalog = engine.catalog().pin();
        let id = catalog.principal("BOSS").unwrap().id;
        // One user, one DBA grant, one password that verifies.
        assert_eq!(catalog.grants().filter(|(g, _)| g.grantee == id).count(), 1);
        assert!(is_dba(&engine, "BOSS"));
        let winners = (0..8)
            .filter(|n| engine.verify_password("BOSS", &format!("pw{n}")).unwrap())
            .count();
        assert_eq!(winners, 1);
    }
}

/// Whole or nothing: no principal, namespace, verifier or grant at all, or a
/// complete DBA with its password. Never a user without its grant.
fn assert_whole_or_absent(engine: &Engine, label: &str) -> bool {
    let catalog = engine.catalog().pin();
    let Some(principal) = catalog.principal("BOSS") else {
        assert!(
            catalog.namespace_user_id("BOSS").is_none(),
            "{label}: namespace"
        );
        assert!(
            engine.verifiers("BOSS").unwrap().is_none(),
            "{label}: verifier"
        );
        assert!(catalog.grants().next().is_none(), "{label}: grant");
        return false;
    };
    assert_eq!(
        catalog
            .grants()
            .filter(|(g, _)| g.grantee == principal.id)
            .count(),
        1,
        "{label}"
    );
    assert!(is_dba(engine, "BOSS"), "{label}: DBA");
    assert!(
        engine.verify_password("BOSS", "pw").unwrap(),
        "{label}: password"
    );
    true
}

#[test]
fn bootstrap_is_one_physical_commit() {
    let dir = tempfile::tempdir().unwrap();
    let kv = Arc::new(RedbKv::open(dir.path()).unwrap());
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let before = kv.physical_commits();
    engine.ensure_bootstrap_admin("boss", "pw").unwrap();
    // The old installation was CREATE USER and GRANT DBA: two commits.
    assert_eq!(kv.physical_commits() - before, 1);
    // An existing user writes nothing at all.
    engine.ensure_bootstrap_admin("boss", "other").unwrap();
    assert_eq!(kv.physical_commits() - before, 1);
}

#[test]
fn bootstrap_failure_at_any_commit_leaves_the_administrator_whole_or_absent() {
    // Fail the first and the second physical commit of the installation
    // (the second exists only if the installation were split in two), with an
    // ordinary failure and with a lost acknowledgement of a durable commit.
    for point in [
        FaultPoint::BeforeSingleFileCommit,
        FaultPoint::SingleFileCommitAcknowledgement,
    ] {
        for failing_commit in [1u32, 2] {
            let label = format!("{point:?} commit {failing_commit}");
            let dir = tempfile::tempdir().unwrap();
            let outcome = {
                let kv = Arc::new(RedbKv::open(dir.path()).unwrap());
                let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
                kv.arm_fault_after(point, FaultMode::Error, failing_commit - 1);
                engine.ensure_bootstrap_admin("boss", "pw")
            };
            // The one commit is the first; a second never happens.
            match (&outcome, failing_commit) {
                (Err(DbError::Storage(_)), 1) => {
                    assert_eq!(point, FaultPoint::BeforeSingleFileCommit)
                }
                (Err(DbError::CommitOutcomeUnknown { .. }), 1) => {
                    assert_eq!(point, FaultPoint::SingleFileCommitAcknowledgement)
                }
                (Ok(()), 2) => {}
                other => panic!("{label}: {other:?}"),
            }
            let engine = Engine::open(dir.path()).unwrap();
            let present = assert_whole_or_absent(&engine, &label);
            // A lost acknowledgement of a durable commit recovers whole; a
            // refused commit leaves nothing.
            assert_eq!(
                present,
                outcome.is_ok() || point == FaultPoint::SingleFileCommitAcknowledgement,
                "{label}"
            );
            // Retrying finds or completes the administrator, on the same file.
            engine.ensure_bootstrap_admin("boss", "pw").unwrap();
            assert!(assert_whole_or_absent(&engine, &label), "{label}");
            drop(engine);
            let engine = Engine::open(dir.path()).unwrap();
            assert!(assert_whole_or_absent(&engine, &label), "{label}: durable");
        }
    }
}

#[test]
fn bootstrap_retry_on_the_same_engine_after_a_refused_commit() {
    let dir = tempfile::tempdir().unwrap();
    let kv = Arc::new(RedbKv::open(dir.path()).unwrap());
    let engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    kv.arm_fault(FaultPoint::BeforeSingleFileCommit, FaultMode::Error);
    assert!(matches!(
        engine.ensure_bootstrap_admin("boss", "pw"),
        Err(DbError::Storage(_))
    ));
    assert!(!assert_whole_or_absent(&engine, "after refusal"));
    engine.ensure_bootstrap_admin("boss", "pw").unwrap();
    assert!(assert_whole_or_absent(&engine, "retry"));
}

// ---- a dead identity: one rule for transactions and statements ----------

/// SCOTT owns `emp(1, 10)`; ALICE may use it. ALICE (in `config`'s dialect)
/// has updated row 1 and inserted row 2 in an open transaction, holding the
/// row lock; then her account is dropped.
fn dead_alice(config: SessionConfig) -> (Engine, Session, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::oracle()
    });
    for sql in [
        "CREATE TABLE emp (id INTEGER PRIMARY KEY, v INTEGER)",
        "INSERT INTO emp VALUES (1, 10)",
        "COMMIT",
        "CREATE USER alice IDENTIFIED BY \"pw\"",
        "GRANT CREATE SESSION, CREATE TABLE TO alice",
        "GRANT SELECT, INSERT, UPDATE ON emp TO alice",
    ] {
        run(&mut admin, sql);
    }
    let mut alice = crate::support::login_as(&engine, "ALICE", "pw", config).unwrap();
    run_ok(&mut alice, "UPDATE scott.emp SET v = 99 WHERE id = 1");
    run_ok(&mut alice, "INSERT INTO scott.emp VALUES (2, 20)");
    run(&mut admin, "DROP USER alice");
    (engine, admin, alice)
}

fn run_ok(session: &mut Session, sql: &str) {
    let _ = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The transaction is gone: the row lock is free and nothing was written.
fn assert_rolled_back(admin: &mut Session, label: &str) {
    let locked = admin.execute(
        "SELECT v FROM scott.emp WHERE id = 1 FOR UPDATE NOWAIT",
        &[],
    );
    assert!(
        locked.is_ok(),
        "{label}: lock still held: {:?}",
        locked.err()
    );
    let seen = rows(
        admin
            .execute("SELECT id, v FROM scott.emp ORDER BY id", &[])
            .unwrap(),
    );
    assert_eq!(
        seen,
        vec![vec![Value::Int64(1), Value::Int64(10)]],
        "{label}: data"
    );
    admin.execute("ROLLBACK", &[]).unwrap();
}

fn refused(result: Result<impl std::fmt::Debug, DbError>, label: &str) {
    assert!(
        matches!(
            result,
            Err(DbError::Identity(
                trixdb_core::IdentityFault::PrincipalGone { .. }
            ))
        ),
        "{label}: {result:?}"
    );
}

#[test]
fn a_dead_principal_can_only_roll_back_and_every_commit_route_rolls_back_and_refuses() {
    let exec = |sql: &'static str| move |s: &mut Session| s.execute(sql, &[]).map(|_| ());
    type Route = Box<dyn Fn(&mut Session) -> Result<(), DbError>>;
    let oracle: Vec<(&str, Route)> = vec![
        ("SQL COMMIT", Box::new(exec("COMMIT"))),
        ("Session::commit", Box::new(|s| s.commit())),
        (
            "DDL pre-commit",
            Box::new(exec("CREATE TABLE made (id INTEGER)")),
        ),
        ("SELECT", Box::new(exec("SELECT 1 FROM dual"))),
        (
            "ALTER SESSION",
            Box::new(exec("ALTER SESSION SET CURRENT_SCHEMA = scott")),
        ),
        ("SAVEPOINT", Box::new(exec("SAVEPOINT s1"))),
        ("block without SQL", Box::new(exec("BEGIN NULL; END;"))),
        ("DML", Box::new(exec("UPDATE scott.emp SET v = 1"))),
    ];
    for (label, route) in &oracle {
        let (_engine, mut admin, mut alice) = dead_alice(SessionConfig::oracle());
        refused(route(&mut alice), label);
        assert_rolled_back(&mut admin, label);
        // Everything stays refused afterwards; only ROLLBACK works.
        refused(alice.execute("SELECT 1 FROM dual", &[]), label);
        alice.execute("ROLLBACK", &[]).unwrap();
        alice.rollback().unwrap();
    }
    let mysql: Vec<(&str, Route)> = vec![
        (
            "MySQL START TRANSACTION",
            Box::new(exec("START TRANSACTION")),
        ),
        (
            "MySQL SET autocommit=1",
            Box::new(exec("SET autocommit = 1")),
        ),
        (
            "MySQL SET autocommit=0",
            Box::new(exec("SET autocommit = 0")),
        ),
        ("MySQL COMMIT", Box::new(exec("COMMIT"))),
        (
            "MySQL CREATE DATABASE",
            Box::new(exec("CREATE DATABASE other")),
        ),
        (
            "MySQL DROP DATABASE",
            Box::new(exec("DROP DATABASE IF EXISTS other")),
        ),
        ("MySQL USE", Box::new(exec("USE scott"))),
        ("MySQL SET @v", Box::new(exec("SET @v = 1"))),
        ("MySQL SHOW", Box::new(exec("SHOW DATABASES"))),
    ];
    for (label, route) in &mysql {
        let (_engine, mut admin, mut alice) = dead_alice(SessionConfig {
            autocommit: false,
            ..SessionConfig::mysql()
        });
        refused(route(&mut alice), label);
        assert_rolled_back(&mut admin, label);
        alice.execute("ROLLBACK", &[]).unwrap();
    }
}

#[test]
fn a_dead_principal_can_roll_back_and_open_cursors_keep_their_snapshot() {
    let (_engine, mut admin, mut alice) = dead_alice(SessionConfig::oracle());
    alice.execute("ROLLBACK", &[]).unwrap();
    assert_rolled_back(&mut admin, "ROLLBACK");

    // A cursor opened while the account lived still reads its frozen cut.
    let (engine, mut admin, mut alice) = {
        let (engine, mut admin, alice) = dead_alice(SessionConfig::oracle());
        run(&mut admin, "ROLLBACK");
        (engine, admin, alice)
    };
    let _ = (&engine, &mut admin);
    refused(
        alice.query("SELECT v FROM scott.emp", &[]),
        "query after drop",
    );
    let (_engine, mut admin, mut alice) = {
        let engine = Engine::in_memory().unwrap();
        let mut admin = engine.session(SessionConfig {
            schema: "SCOTT".into(),
            ..SessionConfig::oracle()
        });
        for sql in [
            "CREATE TABLE emp (id INTEGER PRIMARY KEY, v INTEGER)",
            "INSERT INTO emp VALUES (1, 10)",
            "COMMIT",
            "CREATE USER alice IDENTIFIED BY \"pw\"",
            "GRANT CREATE SESSION TO alice",
            "GRANT SELECT ON emp TO alice",
        ] {
            run(&mut admin, sql);
        }
        let alice =
            crate::support::login_as(&engine, "ALICE", "pw", SessionConfig::oracle()).unwrap();
        (engine, admin, alice)
    };
    let mut cursor = alice.query("SELECT v FROM scott.emp", &[]).unwrap();
    run(&mut admin, "DROP USER alice");
    assert_eq!(
        cursor.next_row().unwrap().unwrap().values,
        vec![Value::Int64(10)]
    );
}

#[test]
fn a_development_session_dies_when_its_name_becomes_an_account_and_reset_keeps_identities() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    let dev = |user: &str| AuthenticatedIdentity::DevelopmentLoopback { user: user.into() };
    let own = SessionConfig {
        schema: "ZED".into(),
        ..SessionConfig::oracle()
    };
    let mut zed = engine.open_session(dev("zed"), own).unwrap();
    run(&mut zed, "CREATE TABLE mine (id INTEGER)");
    run(&mut zed, "INSERT INTO mine VALUES (1)");
    run(&mut zed, "COMMIT");
    zed.reset().unwrap();
    assert_eq!(count(&mut zed, "SELECT COUNT(*) FROM mine"), 1);

    // The name becomes an account: the open development session loses its
    // owner rights over it. Its transaction rolls back at the first refusal.
    run(&mut zed, "INSERT INTO mine VALUES (2)");
    run(&mut admin, "CREATE USER zed IDENTIFIED BY \"pw\"");
    refused(zed.execute("INSERT INTO mine VALUES (3)", &[]), "DML");
    refused(zed.execute("SELECT 1 FROM dual", &[]), "SELECT");
    refused(zed.commit(), "commit");
    zed.reset().unwrap();
    refused(zed.execute("SELECT 1 FROM dual", &[]), "after reset");
    zed.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(count(&mut admin, "SELECT COUNT(*) FROM zed.mine"), 1);

    // A principal session keeps its identity across reset too.
    run(&mut admin, "GRANT CREATE SESSION TO zed");
    let lease = engine.authenticate("ZED", "pw").unwrap();
    let mut open = engine
        .open_authenticated(lease, SessionConfig::oracle())
        .unwrap();
    open.reset().unwrap();
    assert_eq!(count(&mut open, "SELECT 1 FROM dual"), 1);
    assert!(
        open.execute("CREATE TABLE t (id INTEGER)", &[]).is_err(),
        "still restricted"
    );
    run(&mut admin, "DROP USER zed CASCADE");
    open.reset().unwrap();
    refused(
        open.execute("SELECT 1 FROM dual", &[]),
        "dropped after reset",
    );
}

#[test]
fn uncertain_commit_fences_the_session_and_reopen_recovers_the_durable_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lost-ack");
    let engine;
    let mut session;
    {
        let kv = Arc::new(RedbKv::open(&path).unwrap());
        engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
        session = engine.session(SessionConfig::oracle());
        run(&mut session, "CREATE TABLE u (id INTEGER PRIMARY KEY)");
        run(&mut session, "INSERT INTO u VALUES (1)");
        kv.arm_fault(
            FaultPoint::SingleFileCommitAcknowledgement,
            FaultMode::Error,
        );
        let outcome = session.commit();
        assert!(
            matches!(outcome, Err(DbError::CommitOutcomeUnknown { .. })),
            "{outcome:?}"
        );
        assert!(
            matches!(
                session.transaction_status(),
                trixdb_core::TxnState::InDoubt { .. }
            ),
            "{:?}",
            session.transaction_status()
        );
        let later = session.execute("SELECT 1 FROM DUAL", &[]);
        assert!(
            matches!(later, Err(DbError::SessionInvalidated { .. })),
            "{later:?}"
        );
        assert!(
            session.reset().is_err(),
            "an invalidated session cannot be pooled"
        );
    }
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut reopened = engine.session(SessionConfig::oracle());
    let seen = rows(reopened.execute("SELECT id FROM u", &[]).unwrap());
    assert_eq!(
        seen,
        vec![vec![Value::Int64(1)]],
        "the durable commit whose acknowledgement was lost is recovered"
    );
}


use trixdb_sql::{EngineAuthExt as _, EngineExt as _};
