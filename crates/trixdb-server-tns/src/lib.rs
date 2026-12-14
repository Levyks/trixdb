//! Oracle-compatible TNS/TTI network adapter for TrixDB.
//!
//! This crate is deliberately thin: protocol framing, authentication and the
//! client-specific wire dialects live in `tnswire`; SQL execution lives in
//! `trixdb-sql`. The adapter converts canonical values and sessions across
//! that boundary.

mod backend;
mod convert;
mod session;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub use backend::{TrixdbBackend, TrixdbBackendFactory};
use tnswire::credentials::Credentials;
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
    let factory = Arc::new(TrixdbBackendFactory::with_runtime(engine, runtime.clone()));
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
