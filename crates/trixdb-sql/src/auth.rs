//! Authentication boundaries, principal leases, and listener credential policy (G04).
//!
//! Separates trusted embedded owner access from authenticated network/catalog
//! sessions. A [`PrincipalLease`] is an opaque proof bound to one engine
//! instance, a stable principal id, and a credential version.

use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use trixdb_core::DbError;

use crate::password::PasswordVerifiers;

static NEXT_ENGINE_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a process-unique engine instance identifier.
pub fn next_engine_id() -> u64 {
    NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed)
}

/// How a session obtained its identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessMode {
    /// Trusted in-process embedded owner (no authentication required).
    EmbeddedOwner,
    /// Authenticated catalog user holding a verified lease.
    Authenticated(PrincipalLease),
}

/// Opaque proof of successful authentication, bound to one engine instance,
/// one stable principal id and one credential version.
///
/// A lease is built only by verifying a password or a protocol response
/// against a [`LoginTicket`]; there is no way to make one from a name. The
/// session it opens is refused when the engine, the principal or the stored
/// verifier record no longer is the one the lease was issued for.
#[derive(Clone, PartialEq, Eq)]
pub struct PrincipalLease {
    pub(crate) engine_id: u64,
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) credential_version: [u8; 32],
}

impl PrincipalLease {
    /// Stable catalog principal identifier.
    #[inline]
    pub fn principal_id(&self) -> u64 {
        self.id
    }

    /// Canonical username at the time of authentication.
    #[inline]
    pub fn user(&self) -> &str {
        &self.name
    }
}

impl fmt::Debug for PrincipalLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrincipalLease")
            .field("engine_id", &self.engine_id)
            .field("id", &self.id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The Oracle O5LOGON verifier of a login ticket, for a wire implementation
/// that runs the challenge/response itself.
#[derive(Clone, PartialEq, Eq)]
pub struct OracleVerifier {
    pub salt_11g: [u8; 16],
    pub hash_11g: [u8; 24],
    pub salt_12c: [u8; 16],
    pub rounds_12c: u32,
    pub key_12c: [u8; 64],
}

impl fmt::Debug for OracleVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OracleVerifier(..)")
    }
}

/// One consistent read of a user's identity and stored verifiers, taken from
/// a single storage and catalog snapshot by [`crate::Engine::login_ticket`].
/// A protocol exchange is verified against the ticket and, only when it
/// succeeds, yields the [`PrincipalLease`] that opens the session.
#[derive(Clone)]
pub struct LoginTicket {
    pub(crate) engine_id: u64,
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) credential_version: [u8; 32],
    pub(crate) verifiers: PasswordVerifiers,
}

impl LoginTicket {
    fn lease(&self) -> PrincipalLease {
        PrincipalLease {
            engine_id: self.engine_id,
            id: self.id,
            name: self.name.clone(),
            credential_version: self.credential_version,
        }
    }

    /// The canonical user name the ticket was read for.
    #[inline]
    pub fn user(&self) -> &str {
        &self.name
    }

    /// Check a plaintext password.
    pub fn verify_password(&self, password: &str) -> Result<PrincipalLease, DbError> {
        if self.verifiers.matches(password) {
            Ok(self.lease())
        } else {
            Err(DbError::InsufficientPrivileges(format!(
                "invalid credentials for user {}",
                self.name
            )))
        }
    }

    /// Check a MySQL `mysql_native_password` scramble answering `salt`.
    pub fn verify_mysql_native(
        &self,
        salt: &[u8],
        scramble: &[u8],
    ) -> Result<PrincipalLease, DbError> {
        if self.verifiers.matches_mysql_native(salt, scramble) {
            Ok(self.lease())
        } else {
            Err(DbError::InsufficientPrivileges(format!(
                "invalid credentials for user {}",
                self.name
            )))
        }
    }

    /// The verifier an Oracle wire implementation proves the client's
    /// O5LOGON response against.
    pub fn oracle_verifier(&self) -> OracleVerifier {
        OracleVerifier {
            salt_11g: self.verifiers.salt_11g,
            hash_11g: self.verifiers.hash_11g,
            salt_12c: self.verifiers.salt_12c,
            rounds_12c: self.verifiers.rounds_12c,
            key_12c: self.verifiers.key_12c(),
        }
    }

    /// The lease for a client whose O5LOGON response was verified against
    /// [`LoginTicket::oracle_verifier`] of this very ticket. The challenge
    /// mathematics lives in the wire crate, so the engine cannot repeat it:
    /// call this only after that verification succeeded.
    pub fn into_lease_after_oracle_verification(self) -> PrincipalLease {
        self.lease()
    }
}

impl fmt::Debug for LoginTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginTicket")
            .field("engine_id", &self.engine_id)
            .field("id", &self.id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Development-only loopback credentials. Secrets never appear in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct DevCredentials {
    fallback_password: String,
}

impl DevCredentials {
    pub fn new(password: impl Into<String>) -> Result<Self, DbError> {
        let password = password.into();
        if password.is_empty() {
            return Err(DbError::Syntax(
                "development fallback password cannot be empty".into(),
            ));
        }
        Ok(Self {
            fallback_password: password,
        })
    }

    /// Constant-time comparison against the configured development password.
    pub fn matches(&self, candidate: &str) -> bool {
        let a = self.fallback_password.as_bytes();
        let b = candidate.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        a.iter()
            .zip(b.iter())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
    }

    /// Check a MySQL `mysql_native_password` scramble answering `salt`.
    pub fn verify_mysql_native(&self, salt: &[u8], scramble: &[u8]) -> bool {
        let stored = crate::password::native_password_stored(self.fallback_password.as_bytes());
        crate::password::native_password_matches(&stored, salt, scramble)
    }

    /// Expose the password only to protocol challenge-response verifiers
    /// that cannot be moved behind the authentication boundary.
    pub fn secret_str(&self) -> &str {
        &self.fallback_password
    }
}

impl fmt::Debug for DevCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DevCredentials(..)")
    }
}

/// Verified identity carried from a protocol handshake into session creation.
///
/// [`crate::Engine::open_session`] opens exactly the kind of session the
/// variant names and never converts one into the other: a development
/// identity is refused once its name is a catalog principal, and a catalog
/// identity is refused once its principal, verifier or rights changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthenticatedIdentity {
    /// Catalog user verified against stored verifiers.
    Catalog(PrincipalLease),
    /// Loopback-only development user verified against `DevCredentials`.
    DevelopmentLoopback { user: String },
}

/// Listener authentication policy, shared by the Oracle and MySQL listeners.
///
/// Both transports are plaintext (no TLS, no native encryption or
/// checksumming): a listener is meant for loopback or a tunnel that the
/// operator provides. Catalog authentication is the only default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ListenerAuth {
    /// Authenticate strictly against catalog users with stored verifiers.
    /// Unknown names, roles and users without a verifier are refused.
    #[default]
    CatalogOnly,
    /// Names that are not catalog principals log in with one shared
    /// development password and act as an unrestricted development identity
    /// (not limited to their own schema; not a security boundary). Catalog users still authenticate against their verifiers.
    /// Only permitted on loopback sockets, see [`validate_listener_bind`].
    DevelopmentLoopback(DevCredentials),
}

impl ListenerAuth {
    /// Development mode with the shared `password`. An empty password is an
    /// error: it is never downgraded to catalog-only.
    pub fn development_loopback(password: impl Into<String>) -> Result<Self, DbError> {
        DevCredentials::new(password).map(Self::DevelopmentLoopback)
    }
}

/// Validate the address a listener is actually bound to against `auth`. Every
/// listener (Oracle or MySQL, Tokio or smol, bound from a string or handed a
/// pre-bound socket) calls this with `local_addr()` of the bound socket before
/// it accepts a connection.
///
/// `DevelopmentLoopback` requires a literal loopback address: `127.0.0.0/8` or
/// `::1`. Wildcards (`0.0.0.0`, `::`, `::ffff:0.0.0.0`), external addresses
/// and every IPv4-mapped IPv6 address (including `::ffff:127.0.0.1`, which a
/// dual-stack socket would reach from outside) are refused.
pub fn validate_listener_bind(addr: SocketAddr, auth: &ListenerAuth) -> Result<(), DbError> {
    if matches!(auth, ListenerAuth::DevelopmentLoopback(_)) && !is_literal_loopback(addr.ip()) {
        return Err(DbError::InsufficientPrivileges(format!(
            "development loopback authentication refused on non-loopback address {addr}"
        )));
    }
    Ok(())
}

/// `127.0.0.0/8` or exactly `::1`; never a wildcard or an IPv4-mapped form.
pub fn is_literal_loopback(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => v6 == std::net::Ipv6Addr::LOCALHOST,
    }
}
