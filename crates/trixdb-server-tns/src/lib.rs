//! Oracle-compatible TNS/TTI network adapter for TrixDB.
//!
//! This crate is deliberately thin: protocol framing, authentication and the
//! client-specific wire dialects live in `tnswire`; SQL execution lives in
//! `trixdb-sql`. The adapter converts canonical values and sessions across
//! that boundary.

mod backend;
mod convert;
mod session;
pub mod stream;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub use backend::{TrixdbBackend, TrixdbBackendFactory};
pub use tnswire::credentials::Credentials;
use tnswire::credentials::{AuthSecret, CredentialSource, PasswordVerifier};
pub use tnswire::error::Error as TnsError;
use tnswire::error::Result;
pub use tnswire::runtime::{AsyncRuntime, AsyncTcpListener};
#[cfg(feature = "runtime-smol")]
pub use tnswire::runtime::SmolRuntime;
#[cfg(feature = "runtime-tokio")]
pub use tnswire::runtime::TokioRuntime;
use tnswire::server::{OracleVersion, Server, ServerConfig};
use trixdb_sql::Engine;

/// Options for an embedded TNS listener.
#[derive(Clone)]
pub struct TnsOptions {
    /// Listener authentication policy (G04). Defaults to `CatalogOnly`;
    /// `DevelopmentLoopback` is only permitted on loopback sockets.
    pub auth: trixdb_sql::auth::ListenerAuth,
    /// Credential store used by Oracle challenge/response authentication for
    /// non-catalog fallback schemas when `DevelopmentLoopback` is active.
    pub credentials: Credentials,
    /// Oracle release persona presented to clients.
    pub oracle_version: OracleVersion,
    /// Idle frame-read timeout for clients.
    pub idle_timeout: Option<Duration>,
    /// Maximum concurrent wire sessions.
    pub max_sessions: Option<usize>,
    /// Presentational database unique name sent during Oracle authentication.
    pub db_unique_name: String,
    /// Presentational service name sent during Oracle authentication.
    pub service_name: String,
    /// Enforce a listener-level read-only boundary, rejecting DML, DDL, and
    /// account DDL with `ORA-01031`.
    pub read_only: bool,
    /// Optional Docker-style bootstrap admin `(user, password)`. Created with
    /// `DBA` privileges only if `user` does not yet exist in the catalog;
    /// existing users and rotated passwords are never overwritten.
    pub bootstrap_admin: Option<(String, String)>,
}

impl Default for TnsOptions {
    fn default() -> Self {
        Self {
            auth: trixdb_sql::auth::ListenerAuth::CatalogOnly,
            credentials: Credentials::empty(),
            oracle_version: OracleVersion::V19c,
            idle_timeout: Some(Duration::from_secs(15 * 60)),
            max_sessions: None,
            db_unique_name: "TRIXDB".into(),
            service_name: "TRIXDB".into(),
            read_only: false,
            bootstrap_admin: None,
        }
    }
}

impl TnsOptions {
    /// Opt into loopback-only development fallback credentials.
    pub fn development_loopback(password: impl Into<String>) -> Self {
        let password = password.into();
        let auth = trixdb_sql::auth::DevCredentials::new(password.clone())
            .map(trixdb_sql::auth::ListenerAuth::DevelopmentLoopback)
            .unwrap_or(trixdb_sql::auth::ListenerAuth::CatalogOnly);
        Self {
            auth,
            credentials: Credentials::with_fallback(&password),
            ..Self::default()
        }
    }
}

/// Create a bootstrap `DBA` user with `password` if `user` does not yet exist
/// in the catalog. Existing users (including rotated passwords) are untouched.
pub fn ensure_bootstrap_admin(
    engine: &Engine,
    user: &str,
    password: &str,
) -> std::result::Result<(), trixdb_core::DbError> {
    let trimmed = user.trim();
    if trimmed.is_empty() {
        return Err(trixdb_core::DbError::Syntax(
            "bootstrap admin username cannot be empty".into(),
        ));
    }
    if password.is_empty() {
        return Err(trixdb_core::DbError::Syntax(
            "bootstrap admin password cannot be empty".into(),
        ));
    }
    let normalized = trixdb_sql::ident::fold_unquoted(trimmed, trixdb_sql::Dialect::Oracle);
    if let Some(existing) = engine.catalog().pin().principal(&normalized) {
        return match existing.kind {
            trixdb_sql::security::PrincipalKind::User => Ok(()),
            trixdb_sql::security::PrincipalKind::Role => {
                Err(trixdb_core::DbError::NameConflict(normalized))
            }
        };
    }
    let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
    let quoted_user = format!("\"{}\"", normalized.replace('"', "\"\""));
    let quoted_password = format!("\"{}\"", password.replace('"', "\"\""));
    session.execute(
        &format!("CREATE USER {quoted_user} IDENTIFIED BY {quoted_password}"),
        &[],
    )?;
    session.execute(&format!("GRANT DBA TO {quoted_user}"), &[])?;
    Ok(())
}

struct TrixdbCredentialSource {
    engine: Engine,
    fallback: Credentials,
}

impl CredentialSource for TrixdbCredentialSource {
    fn password_for(&self, user: &str) -> Option<String> {
        let normalized =
            trixdb_sql::ident::fold_unquoted(user.trim(), trixdb_sql::Dialect::Oracle);
        if self.engine.catalog().pin().principal(&normalized).is_some() {
            return None;
        }
        self.fallback.password_for(user).map(str::to_owned)
    }

    fn secret_for(&self, user: &str) -> Option<AuthSecret> {
        let normalized =
            trixdb_sql::ident::fold_unquoted(user.trim(), trixdb_sql::Dialect::Oracle);
        if self.engine.catalog().pin().principal(&normalized).is_some() {
            return match self.engine.verifiers(&normalized) {
                Ok(Some(v)) => Some(AuthSecret::Verifier(PasswordVerifier {
                    salt_11g: v.salt_11g,
                    hash_11g: v.hash_11g,
                    salt_12c: v.salt_12c,
                    rounds_12c: v.rounds_12c,
                    key_12c: v.key_12c(),
                })),
                Ok(None) => None,
                Err(err) => {
                    tracing::warn!(user = %normalized, %err, "failed to load password verifiers");
                    None
                }
            };
        }
        self.fallback.secret_for(user)
    }

    fn is_development_fallback(&self) -> bool {
        self.fallback.is_development_fallback()
    }
}

/// Handle for a background TNS listener sharing an embedded engine.
pub struct TnsHandle {
    server: Option<tnswire::server::ServerHandle>,
}

impl TnsHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.server
            .as_ref()
            .expect("TnsHandle server present until shutdown")
            .local_addr()
    }

    /// Orderly shutdown: stop accepting, signal live wire sessions, wait up
    /// to `grace`, then abort the remainder and join every session task.
    /// Returns the supervisor's accounting report.
    pub async fn shutdown(mut self, grace: Duration) -> Result<tnswire::server::ShutdownReport> {
        let server = self
            .server
            .take()
            .expect("TnsHandle server present until shutdown");
        server.shutdown(grace).await
    }

    /// Immediate shutdown with zero grace. Replaces the historical `stop`,
    /// which aborted the accept task while leaving live sessions able to
    /// keep querying.
    pub async fn stop(self) {
        let _ = self.shutdown(Duration::ZERO).await;
    }
}

/// Start an Oracle-compatible TNS/TTI listener on an already shared [`Engine`]
/// using an explicit [`AsyncRuntime`].
pub async fn serve_with_runtime<R: AsyncRuntime>(
    engine: Engine,
    listen_addr: &str,
    options: TnsOptions,
    runtime: R,
) -> Result<TnsHandle> {
    let listener = runtime.bind(listen_addr).await?;
    serve_with_listener_and_runtime(engine, listener, options, runtime).await
}

/// Start a TNS listener on a pre-bound runtime listener using an explicit [`AsyncRuntime`].
pub async fn serve_with_listener_and_runtime<R: AsyncRuntime>(
    engine: Engine,
    listener: R::Listener,
    options: TnsOptions,
    runtime: R,
) -> Result<TnsHandle> {
    if let Some((admin_user, admin_password)) = &options.bootstrap_admin {
        ensure_bootstrap_admin(&engine, admin_user, admin_password)
            .map_err(crate::convert::db_error)?;
    }
    let local_addr = listener.local_addr()?;
    trixdb_sql::auth::validate_listener_bind(local_addr, &options.auth)
        .map_err(crate::convert::db_error)?;
    let credentials: Arc<dyn CredentialSource> = Arc::new(TrixdbCredentialSource {
        engine: engine.clone(),
        fallback: options.credentials,
    });
    let config = ServerConfig {
        listen_addr: local_addr.to_string(),
        credentials,
        idle_timeout: options.idle_timeout,
        oracle_version: options.oracle_version,
        max_sessions: options.max_sessions,
        db_unique_name: options.db_unique_name,
        service_name: options.service_name,
        ..Default::default()
    };
    let factory = Arc::new(
        TrixdbBackendFactory::with_runtime(engine, runtime.clone()).read_only(options.read_only),
    );
    let server = Server::new(config, factory);
    let handle = server.start_with_listener_and_runtime(listener, runtime).await?;
    Ok(TnsHandle {
        server: Some(handle),
    })
}

/// Start an Oracle-compatible TNS/TTI listener on an already shared [`Engine`]
/// using the default Tokio runtime.
///
/// Use `127.0.0.1:0` in tests to ask the operating system for a free port,
/// then read [`TnsHandle::local_addr`].
#[cfg(feature = "runtime-tokio")]
pub async fn serve(engine: Engine, listen_addr: &str, options: TnsOptions) -> Result<TnsHandle> {
    serve_with_runtime(engine, listen_addr, options, TokioRuntime).await
}

/// Start a TNS listener on a pre-bound Tokio socket.
#[cfg(feature = "runtime-tokio")]
pub async fn serve_with_listener(
    engine: Engine,
    listener: tokio::net::TcpListener,
    options: TnsOptions,
) -> Result<TnsHandle> {
    serve_with_listener_and_runtime(
        engine,
        tnswire::runtime::TokioTcpListener::new(listener),
        options,
        TokioRuntime,
    )
    .await
}
