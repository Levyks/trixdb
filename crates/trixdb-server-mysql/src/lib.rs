//! MySQL-compatible wire adapter for TrixDB.
//!
//! The protocol framing is `opensrv-mysql`'s; SQL execution is
//! `trixdb-sql`'s, run in the MySQL dialect. This crate converts values and
//! sessions across that boundary and authenticates against the verifiers
//! stored with each user.

mod convert;
mod session;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};
use trixdb_engine::Engine;

pub use session::TrixdbShim;

/// Accountable shutdown report for the MySQL listener (G20.C).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MysqlShutdownReport {
    pub accepted: u64,
    pub drained: u64,
    pub cancelled: u64,
    pub outstanding_workers: usize,
    pub timed_out: bool,
    pub errors: u64,
}

#[derive(Default)]
pub(crate) struct WorkerAccounting {
    pub accepted: AtomicU64,
    pub drained: AtomicU64,
    pub cancelled: AtomicU64,
    pub active_workers: AtomicUsize,
    pub errors: AtomicU64,
}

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
    /// Maximum concurrent connections (bounded by default — G20.A).
    pub max_sessions: Option<usize>,
    /// Maximum open prepared statements per connection (G20.A).
    pub max_statements_per_conn: usize,
    /// Soft byte budget per streamed result batch (G20.B).
    pub max_batch_bytes: usize,
}

impl Default for MysqlOptions {
    fn default() -> Self {
        Self {
            auth: trixdb_engine::ListenerAuth::CatalogOnly,
            server_version: "8.4.0-trixdb".into(),
            read_only: false,
            max_sessions: Some(256),
            max_statements_per_conn: 1024,
            max_batch_bytes: 256 * 1024,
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
            auth: trixdb_engine::ListenerAuth::development_loopback(password)?,
            ..Self::default()
        })
    }
}

/// Handle for a background MySQL listener sharing an embedded engine.
pub struct MysqlHandle {
    addr: SocketAddr,
    stop: Arc<Notify>,
    force: Arc<Notify>,
    accounting: Arc<WorkerAccounting>,
    task: tokio::task::JoinHandle<()>,
}

impl MysqlHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Number of blocking engine workers currently in flight (G20.C).
    pub fn outstanding_workers(&self) -> usize {
        self.accounting.active_workers.load(Ordering::Acquire)
    }

    /// Orderly shutdown: stop accepting, let in-flight connections finish
    /// during `grace`, then force-cancel only what is still running. After
    /// the connection tasks have left, wait until blocking engine workers
    /// drop their guards. The report's `outstanding_workers` is that observed
    /// remainder, not a snapshot taken at the signal (G20.C).
    pub async fn shutdown(self, grace: Duration) -> MysqlShutdownReport {
        self.stop.notify_waiters();
        self.stop.notify_one();
        let mut task = self.task;
        let timed_out = tokio::select! {
            biased;
            _ = &mut task => false,
            _ = tokio::time::sleep(grace) => {
                self.force.notify_waiters();
                self.force.notify_one();
                let _ = task.await;
                true
            }
        };
        let settle_step = Duration::from_millis(2);
        let settle_until = tokio::time::Instant::now() + grace;
        while self.accounting.active_workers.load(Ordering::Acquire) > 0
            && tokio::time::Instant::now() < settle_until
        {
            tokio::time::sleep(settle_step).await;
        }
        let outstanding_workers = self.accounting.active_workers.load(Ordering::Acquire);
        MysqlShutdownReport {
            accepted: self.accounting.accepted.load(Ordering::Acquire),
            drained: self.accounting.drained.load(Ordering::Acquire),
            cancelled: self.accounting.cancelled.load(Ordering::Acquire),
            outstanding_workers,
            timed_out: timed_out || outstanding_workers > 0,
            errors: self.accounting.errors.load(Ordering::Acquire),
        }
    }

    /// Stop accepting and wait up to 5 seconds for live connections to settle.
    pub async fn stop(self) {
        let _ = self.shutdown(Duration::from_secs(5)).await;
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
    trixdb_engine::validate_listener_bind(addr, &options.auth)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    let stop = Arc::new(Notify::new());
    let force = Arc::new(Notify::new());
    let accounting = Arc::new(WorkerAccounting::default());
    let limit = options.max_sessions.map(|n| Arc::new(Semaphore::new(n)));
    let options = Arc::new(options);
    let accept_stop = Arc::clone(&stop);
    let accept_force = Arc::clone(&force);
    let accept_accounting = Arc::clone(&accounting);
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
                    accept_accounting.accepted.fetch_add(1, Ordering::AcqRel);
                    let shim = TrixdbShim::new(
                        engine.clone(),
                        Arc::clone(&options),
                        Arc::clone(&accept_accounting),
                        next_id,
                    );
                    let conn_acc = Arc::clone(&accept_accounting);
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
                        match result {
                            Ok(()) => {
                                conn_acc.drained.fetch_add(1, Ordering::AcqRel);
                            }
                            Err(error) => {
                                conn_acc.errors.fetch_add(1, Ordering::AcqRel);
                                tracing::debug!(%error, "mysql connection ended");
                            }
                        }
                        drop(permit);
                    });
                }
            }
        }
        // Admission has stopped. In-flight connections finish on their own
        // unless shutdown's grace expires and signals `force`.
        tokio::select! {
            biased;
            _ = async {
                while connections.join_next().await.is_some() {}
            } => {}
            _ = accept_force.notified() => {
                let still_running = connections.len() as u64;
                if still_running > 0 {
                    accept_accounting.cancelled.fetch_add(still_running, Ordering::AcqRel);
                }
                connections.abort_all();
                while connections.join_next().await.is_some() {}
            }
        }
    });
    Ok(MysqlHandle {
        addr,
        stop,
        force,
        accounting,
        task,
    })
}
