//! G04: Trusted vs authenticated access, principal leases, bind validation,
//! and atomic idempotent bootstrap admin.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Barrier};

use crate::support::rows;
use trixdb_core::{DbError, Value};
use trixdb_sql::auth::{AuthenticatedIdentity, DevCredentials, ListenerAuth, validate_listener_bind};
use trixdb_sql::security::Access;
use trixdb_sql::{Engine, Session, SessionConfig};
use trixdb_storage::{FaultMode, FaultPoint, RedbKv, Storage};

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let result = rows(session.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")));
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
    assert!(engine_b
        .open_authenticated(lease.clone(), SessionConfig::oracle())
        .is_err());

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
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1521),
        &auth
    )
    .is_ok());
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 3306),
        &auth
    )
    .is_ok());
    // Wildcard IPv4/IPv6 and external IP refused
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1521),
        &auth
    )
    .is_err());
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 3306),
        &auth
    )
    .is_err());
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 3306),
        &auth
    )
    .is_err());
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
        assert!(validate_listener_bind(addr, &ListenerAuth::CatalogOnly).is_ok(), "{addr}");
    }
    // CatalogOnly allows any bind address
    assert!(validate_listener_bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 3306),
        &ListenerAuth::CatalogOnly
    )
    .is_ok());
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
    for sql in ["SELECT 1 FROM dual", "CREATE TABLE t (id INTEGER)", "COMMIT"] {
        assert!(
            matches!(open.execute(sql, &[]), Err(DbError::InsufficientPrivileges(_))),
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
        assert!(engine.open_session(identity, SessionConfig::oracle()).is_err());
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
        Err(DbError::InsufficientPrivileges(_))
    ));
    // ... even back to the same text, because every derivation is salted.
    let lease = engine.authenticate("ALICE", "secret2").unwrap();
    run(&mut admin, "ALTER USER alice IDENTIFIED BY \"secret2\"");
    assert!(engine
        .open_authenticated(lease, SessionConfig::oracle())
        .is_err());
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
        Err(DbError::InsufficientPrivileges(_))
    ));
    let ticket = engine.login_ticket("ALICE").unwrap().unwrap();
    assert!(ticket.verify_password("wrong").is_err());
    assert_eq!(ticket.verify_password("secret1").unwrap().user(), "ALICE");
    let shown = format!("{ticket:?} {:?}", ticket.oracle_verifier());
    assert!(!shown.contains("secret1") && !shown.contains("salt"), "{shown}");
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
    let mut bob = engine.open_authenticated(lease, SessionConfig::oracle()).unwrap();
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
    let mut zed = engine.open_session(dev("zed"), SessionConfig::oracle()).unwrap();
    assert_eq!(zed.user(), "ZED");
    run(&mut zed, "CREATE TABLE mine (id INTEGER)");
    // Names that are principals - users, roles, predefined roles - are refused,
    // including a name that became a user after the development login.
    for name in ["alice", "STAFF", "dba"] {
        assert!(
            matches!(
                engine.open_session(dev(name), SessionConfig::oracle()),
                Err(DbError::InsufficientPrivileges(_))
            ),
            "{name}"
        );
    }
    run(&mut admin, "CREATE USER yan IDENTIFIED BY \"pw\"");
    assert!(engine.open_session(dev("YAN"), SessionConfig::oracle()).is_err());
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
        assert!(matches!(
            engine.ensure_bootstrap_admin(name, "pw"),
            Err(DbError::NameConflict(_))
        ), "{name}");
    }
    assert!(engine.catalog().pin().principal("OPS").is_some_and(|p| p.kind
        == trixdb_sql::security::PrincipalKind::Role));
    // The administrator really administers.
    let lease = engine.authenticate("BOSS", "rotated").unwrap();
    let mut boss = engine.open_authenticated(lease, SessionConfig::oracle()).unwrap();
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
                    engine.ensure_bootstrap_admin("boss", &format!("pw{n}")).unwrap();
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

#[test]
fn bootstrap_commit_failure_leaves_no_user_and_a_retry_succeeds() {
    // The installation is one catalog batch, so a failed commit leaves no
    // user at all - not a user without its DBA grant, which the earlier
    // two-commit installation left behind. Retry on the same engine and on a
    // reopened file.
    for reopen in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let kv = Arc::new(RedbKv::open(dir.path()).unwrap());
        let mut engine = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
        kv.arm_fault(FaultPoint::BeforeSingleFileCommit, FaultMode::Error);
        let error = engine.ensure_bootstrap_admin("boss", "pw").unwrap_err();
        assert!(matches!(error, DbError::Storage(_)), "{error:?}");
        assert!(engine.catalog().pin().principal("BOSS").is_none());
        if reopen {
            drop(engine);
            drop(kv);
            engine = Engine::open(dir.path()).unwrap();
        }
        let catalog = engine.catalog().pin();
        assert!(catalog.principal("BOSS").is_none());
        assert!(catalog.namespace_user_id("BOSS").is_none());
        assert!(engine.verifiers("BOSS").unwrap().is_none());
        assert!(catalog.grants().next().is_none());
        drop(catalog);
        engine.ensure_bootstrap_admin("boss", "pw").unwrap();
        assert!(is_dba(&engine, "BOSS"));
        assert!(engine.verify_password("BOSS", "pw").unwrap());
        // The whole installation is durable across another reopen.
        drop(engine);
        let engine = Engine::open(dir.path()).unwrap();
        assert!(is_dba(&engine, "BOSS"));
    }
}
