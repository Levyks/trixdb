//! Authentication boundaries, principal leases, and listener credential policy (G04).
//!
//! Separates trusted embedded owner access from authenticated network/catalog
//! sessions. A [`PrincipalLease`] is an opaque proof bound to one engine
//! instance, a stable principal id, and a credential epoch.

use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use trixdb_core::DbError;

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

/// Opaque proof of successful authentication, bound to an engine instance,
/// stable principal identifier, and credential epoch.
#[derive(Clone, PartialEq, Eq)]
pub struct PrincipalLease {
    pub(crate) engine_id: u64,
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) credential_epoch: u64,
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

    /// Credential epoch observed when the lease was issued.
    #[inline]
    pub fn credential_epoch(&self) -> u64 {
        self.credential_epoch
    }
}

impl fmt::Debug for PrincipalLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrincipalLease")
            .field("engine_id", &self.engine_id)
            .field("id", &self.id)
            .field("name", &self.name)
            .field("credential_epoch", &self.credential_epoch)
            .finish()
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

    /// Expose the password only to protocol challenge-response verifiers.
    pub fn secret_str(&self) -> &str {
        &self.fallback_password
    }
}

impl fmt::Debug for DevCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DevCredentials(..)")
    }
}

/// Verified identity carried from a protocol handshake into session creation (G04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthenticatedIdentity {
    /// Catalog user verified against stored verifiers.
    Catalog(PrincipalLease),
    /// Loopback-only development user verified against `DevCredentials`.
    DevelopmentLoopback { user: String },
}

/// Listener authentication policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ListenerAuth {
    /// Authenticate strictly against catalog users with stored verifiers.
    #[default]
    CatalogOnly,
    /// Allow fallback credentials ONLY on loopback sockets (`127.0.0.1` / `::1`).
    DevelopmentLoopback(DevCredentials),
}

/// Validate that `addr` is permitted under `auth`.
///
/// `DevelopmentLoopback` refuses wildcard (`0.0.0.0`, `::`) and any
/// non-loopback address.
pub fn validate_listener_bind(addr: SocketAddr, auth: &ListenerAuth) -> Result<(), DbError> {
    if matches!(auth, ListenerAuth::DevelopmentLoopback(_)) {
        let ip = addr.ip();
        if ip.is_unspecified() || !ip.is_loopback() {
            return Err(DbError::InsufficientPrivileges(format!(
                "development loopback authentication refused on non-loopback address {addr}"
            )));
        }
    }
    Ok(())
}
