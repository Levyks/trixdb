//! G04: Trusted vs authenticated access, principal leases, bind validation,
//! and atomic idempotent bootstrap admin.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use trixdb_core::DbError;
use trixdb_sql::auth::{DevCredentials, ListenerAuth, validate_listener_bind};
use trixdb_sql::{Engine, SessionConfig};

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
