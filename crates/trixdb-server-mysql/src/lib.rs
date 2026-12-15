//! MySQL-compatible wire adapter for TrixDB.
//!
//! The protocol framing is `opensrv-mysql`'s; SQL execution is
//! `trixdb-sql`'s, run in the MySQL dialect. This crate converts values and
//! sessions across that boundary and authenticates against the verifiers
//! stored with each user.

mod convert;
mod session;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};
use trixdb_sql::Engine;

pub use session::TrixdbShim;

/// Options for an embedded MySQL listener.
///
/// The listener is plaintext: SSL is not advertised, so a client that insists
/// on TLS cannot complete the handshake. Run it on loopback or behind a
/// tunnel.
#[derive(Clone)]
pub struct MysqlOptions {
    /// Listener authentication policy. Defaults to
    /// [`ListenerAuth::CatalogOnly`](trixdb_sql::auth::ListenerAuth): only
    /// catalog users with a stored verifier and `CREATE SESSION` log in.
    /// `DevelopmentLoopback` is an explicit opt-in and is refused unless the
    /// socket is actually bound to a loopback address.
    pub auth: trixdb_sql::auth::ListenerAuth,
    /// The version string clients see in the handshake.
    pub server_version: String,
    /// Reject statements that change data or schema with error 1290.
    pub read_only: bool,
    /// Maximum concurrent connections.
    pub max_sessions: Option<usize>,
}

impl Default for MysqlOptions {
    fn default() -> Self {
        Self {
            auth: trixdb_sql::auth::ListenerAuth::CatalogOnly,
            server_version: "8.4.0-trixdb".into(),
            read_only: false,
            max_sessions: None,
        }
    }
}

impl std::fmt::Debug for MysqlOptions {
    /// Never prints the development password (`ListenerAuth` redacts it).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlOptions")
            .field("auth", &self.auth)
            .field("server_version", &self.server_version)
            .field("read_only", &self.read_only)
            .field("max_sessions", &self.max_sessions)
            .finish()
    }
}

impl MysqlOptions {
    /// Opt into loopback-only development authentication with the shared
    /// `password`. An empty password is an error, never a silent fallback to
    /// catalog-only.
    pub fn development_loopback(
        password: impl Into<String>,
    ) -> Result<Self, trixdb_core::DbError> {
        Ok(Self {
            auth: trixdb_sql::auth::ListenerAuth::development_loopback(password)?,
            ..Self::default()
        })
    }
}

/// Handle for a background MySQL listener sharing an embedded engine.
pub struct MysqlHandle {
    addr: SocketAddr,
    stop: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl MysqlHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting and drop the live connections.
    pub async fn stop(self) {
        self.stop.notify_waiters();
        self.stop.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.task).await;
    }
}

/// Start a MySQL listener on `listen_addr` over an already shared [`Engine`].
/// Use `127.0.0.1:0` in tests and read [`MysqlHandle::local_addr`].
pub async fn serve(
    engine: Engine,
    listen_addr: &str,
    options: MysqlOptions,
) -> std::io::Result<MysqlHandle> {
    let listener = TcpListener::bind(listen_addr).await?;
    serve_with_listener(engine, listener, options).await
}

/// Start a MySQL listener on a pre-bound standard-library socket (converted
/// to Tokio). The bound address is validated against `options.auth` before
/// any connection is accepted.
pub async fn serve_with_std_listener(
    engine: Engine,
    listener: std::net::TcpListener,
    options: MysqlOptions,
) -> std::io::Result<MysqlHandle> {
    listener.set_nonblocking(true)?;
    serve_with_listener(engine, TcpListener::from_std(listener)?, options).await
}

/// Start a MySQL listener on a pre-bound socket.
pub async fn serve_with_listener(
    engine: Engine,
    listener: TcpListener,
    options: MysqlOptions,
) -> std::io::Result<MysqlHandle> {
    let addr = listener.local_addr()?;
    trixdb_sql::auth::validate_listener_bind(addr, &options.auth)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    let stop = Arc::new(Notify::new());
    let limit = options.max_sessions.map(|n| Arc::new(Semaphore::new(n)));
    let options = Arc::new(options);
    let accept_stop = Arc::clone(&stop);
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        let mut next_id: u32 = 0;
        loop {
            tokio::select! {
                _ = accept_stop.notified() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let permit = match &limit {
                        Some(limit) => match Arc::clone(limit).try_acquire_owned() {
                            Ok(permit) => Some(permit),
                            // Over the limit: closing the socket makes the
                            // client see a refused connection.
                            Err(_) => continue,
                        },
                        None => None,
                    };
                    next_id = next_id.wrapping_add(1);
                    let shim = TrixdbShim::new(engine.clone(), Arc::clone(&options), next_id);
                    let _ = stream.set_nodelay(true);
                    connections.spawn(async move {
                        let (reader, writer) = stream.into_split();
                        let result = opensrv_mysql::AsyncMysqlIntermediary::run_with_options(
                            shim,
                            reader,
                            writer,
                            &opensrv_mysql::IntermediaryOptions {
                                process_use_statement_on_query: true,
                                reject_connection_on_dbname_absence: false,
                            },
                        )
                        .await;
                        if let Err(error) = result {
                            tracing::debug!(%error, "mysql connection ended");
                        }
                        drop(permit);
                    });
                }
            }
        }
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    });
    Ok(MysqlHandle { addr, stop, task })
}
