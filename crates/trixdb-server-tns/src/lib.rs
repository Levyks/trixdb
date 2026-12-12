//! Oracle-compatible TNS/TTI network adapter for TrixDB.
//!
//! This crate is deliberately thin: protocol framing, authentication and the
//! client-specific wire dialects live in `tnswire`; SQL execution lives in
//! `trixdb-sql`. The adapter converts canonical values and sessions across
//! that boundary.

mod backend;
mod convert;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub use backend::{TrixdbBackend, TrixdbBackendFactory};
use tnswire::credentials::Credentials;
pub use tnswire::error::Error as TnsError;
use tnswire::error::Result;
use tnswire::server::{OracleVersion, Server, ServerConfig};
use tokio::task::JoinHandle;
use trixdb_sql::Engine;

/// Options for an embedded TNS listener.
#[derive(Clone)]
pub struct TnsOptions {
    /// Credential store used by Oracle challenge/response authentication.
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
}

impl Default for TnsOptions {
    fn default() -> Self {
        Self {
            // Development-friendly default matching the facade's no-argument
            // serve_tns API. Applications exposing a non-loopback port should
            // provide their own Credentials through TnsOptions.
            credentials: Credentials::with_fallback("trixdb"),
            oracle_version: OracleVersion::V19c,
            idle_timeout: Some(Duration::from_secs(15 * 60)),
            max_sessions: None,
            db_unique_name: "TRIXDB".into(),
            service_name: "TRIXDB".into(),
        }
    }
}

/// Handle for a background TNS listener sharing an embedded engine.
pub struct TnsHandle {
    local_addr: SocketAddr,
    join: Option<JoinHandle<Result<()>>>,
}

impl TnsHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stop accepting and abort the server task. In-flight protocol tasks are
    /// owned by that task tree and drop their embedded sessions when aborted.
    pub async fn stop(mut self) {
        if let Some(join) = self.join.take() {
            join.abort();
            let _ = join.await;
        }
    }
}

impl Drop for TnsHandle {
    fn drop(&mut self) {
        if let Some(join) = &self.join {
            join.abort();
        }
    }
}

/// Start an Oracle-compatible TNS/TTI listener on an already shared [`Engine`].
///
/// The listener is a background Tokio task. Use `127.0.0.1:0` in tests to ask
/// the operating system for a free port, then read [`TnsHandle::local_addr`].
pub async fn serve(engine: Engine, listen_addr: &str, options: TnsOptions) -> Result<TnsHandle> {
    let listener = tokio::net::TcpListener::bind(listen_addr).await?;
    serve_with_listener(engine, listener, options).await
}

/// Start a TNS listener on a pre-bound socket.
pub async fn serve_with_listener(
    engine: Engine,
    listener: tokio::net::TcpListener,
    options: TnsOptions,
) -> Result<TnsHandle> {
    let local_addr = listener.local_addr()?;
    let config = ServerConfig {
        listen_addr: local_addr.to_string(),
        credentials: Arc::new(options.credentials),
        idle_timeout: options.idle_timeout,
        oracle_version: options.oracle_version,
        max_sessions: options.max_sessions,
        db_unique_name: options.db_unique_name,
        service_name: options.service_name,
        ..Default::default()
    };
    let factory = Arc::new(TrixdbBackendFactory::new(engine));
    let server = Server::new(config, factory);
    let join = tokio::spawn(server.run_with_listener(listener));
    Ok(TnsHandle {
        local_addr,
        join: Some(join),
    })
}
