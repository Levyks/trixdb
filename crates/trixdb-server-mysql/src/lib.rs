//! MySQL-compatible wire adapter for TrixDB.
//!
//! The protocol framing is `opensrv-mysql`'s; SQL execution is
//! `trixdb-sql`'s, run in the MySQL dialect. This crate converts values and
//! sessions across that boundary and authenticates against the verifiers
//! stored with each user.

#[allow(unused_imports)]
mod convert;
mod inbound;
mod session;
mod wire;

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};
use trixdb_sql::Engine;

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
    /// [`ListenerAuth::CatalogOnly`](trixdb_sql::ListenerAuth): only
    /// catalog users with a stored verifier and `CREATE SESSION` log in.
    /// `DevelopmentLoopback` is an explicit opt-in and is refused unless the
    /// socket is actually bound to a loopback address.
    pub auth: trixdb_sql::ListenerAuth,
    /// The version string clients see in the handshake.
    pub server_version: String,
    /// Run scheduled events while the listener serves. A read-only listener
    /// never does.
    pub event_scheduler: bool,
    /// Reject statements that change data or schema with error 1290.
    pub read_only: bool,
    /// Serve MySQL without TrixDB's extensions (`UUID` columns, `UUID_V7()`).
    pub strict_vendor: bool,
    /// Maximum concurrent connections (bounded by default — G20.A).
    pub max_sessions: Option<usize>,
    /// Maximum open prepared statements per connection (G20.A).
    pub max_statements_per_conn: usize,
    /// Byte budget of those statements per connection; a `PREPARE` past it is
    /// refused (G05.C).
    pub max_statement_bytes: usize,
    /// Soft byte budget per streamed result batch (G20.B).
    pub max_batch_bytes: usize,
    /// Row budget per streamed result batch (G20.A/B).
    pub fetch_rows: usize,
    /// Hard cap for one oversized result row (G20.B). A row above this fails
    /// the stream instead of being pulled into memory without bound.
    pub max_single_row_bytes: usize,
    /// Maximum encoded result row / packet payload (G20.B). MySQL packets are
    /// split at this protocol ceiling; a single value above it is rejected.
    pub max_packet_bytes: usize,
    /// Ceiling on one client command and on long data awaiting its execute
    /// (G20.A). Passing it closes the connection.
    pub max_inbound_bytes: usize,
    /// Maximum concurrent blocking engine workers across this listener (G20.A).
    /// Keep it at or above `max_sessions`: a statement holds its permit while
    /// it runs and a result holds one until it is delivered.
    pub max_workers: Option<usize>,
    /// Absolute deadline from accept to completed login, however slowly the
    /// client keeps the socket busy (G20.A).
    pub handshake_timeout: Duration,
    /// Inactivity deadline for reading the next client packet. `None` disables.
    pub read_timeout: Option<Duration>,
    /// Deadline for one write making progress on the socket. `None` disables.
    pub write_timeout: Option<Duration>,
}

impl Default for MysqlOptions {
    fn default() -> Self {
        Self {
            auth: trixdb_sql::ListenerAuth::CatalogOnly,
            server_version: "8.4.13".into(),
            event_scheduler: true,
            read_only: false,
            strict_vendor: false,
            max_sessions: Some(256),
            max_statements_per_conn: 1024,
            max_statement_bytes: 16 * 1024 * 1024,
            max_batch_bytes: 256 * 1024,
            fetch_rows: 256,
            max_single_row_bytes: 8 * 1024 * 1024,
            max_packet_bytes: opensrv_mysql::U24_MAX,
            max_inbound_bytes: 64 * 1024 * 1024,
            max_workers: Some(256),
            handshake_timeout: Duration::from_secs(30),
            read_timeout: Some(Duration::from_secs(15 * 60)),
            write_timeout: Some(Duration::from_secs(30)),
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
            .field("strict_vendor", &self.strict_vendor)
            .field("max_sessions", &self.max_sessions)
            .field("max_statements_per_conn", &self.max_statements_per_conn)
            .field("max_statement_bytes", &self.max_statement_bytes)
            .field("max_batch_bytes", &self.max_batch_bytes)
            .field("fetch_rows", &self.fetch_rows)
            .field("max_single_row_bytes", &self.max_single_row_bytes)
            .field("max_packet_bytes", &self.max_packet_bytes)
            .field("max_inbound_bytes", &self.max_inbound_bytes)
            .field("max_workers", &self.max_workers)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("read_timeout", &self.read_timeout)
            .field("write_timeout", &self.write_timeout)
            .finish()
    }
}

impl MysqlOptions {
    /// Opt into loopback-only development authentication with the shared
    /// `password`. An empty password is an error, never a silent fallback to
    /// catalog-only.
    pub fn development_loopback(password: impl Into<String>) -> Result<Self, trixdb_core::DbError> {
        Ok(Self {
            auth: trixdb_sql::ListenerAuth::development_loopback(password)?,
            ..Self::default()
        })
    }
}

/// Handle for a background MySQL listener sharing an embedded engine.
///
/// Dropping the handle without calling [`MysqlHandle::shutdown`] is an
/// immediate best-effort stop: admission closes, live connection tasks are
/// aborted, and their claimed generations are cancelled. Because drop cannot
/// wait, it returns no report and cannot claim worker settlement; call
/// `shutdown(grace)` for the accountable path.
pub struct MysqlHandle {
    addr: SocketAddr,
    stop: Arc<Notify>,
    force: Arc<Notify>,
    accounting: Arc<WorkerAccounting>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for MysqlHandle {
    fn drop(&mut self) {
        self.stop.notify_waiters();
        self.stop.notify_one();
        self.force.notify_waiters();
        self.force.notify_one();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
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
    pub async fn shutdown(mut self, grace: Duration) -> MysqlShutdownReport {
        // One absolute deadline covers transport drain, forced abort and
        // worker settlement; a second full grace must never extend it.
        let deadline = tokio::time::Instant::now() + grace;
        self.stop.notify_waiters();
        self.stop.notify_one();
        let mut task = self
            .task
            .take()
            .expect("mysql listener task present until shutdown");
        let timed_out = tokio::select! {
            biased;
            _ = &mut task => false,
            _ = tokio::time::sleep_until(deadline) => {
                self.force.notify_waiters();
                self.force.notify_one();
                let _ = task.await;
                true
            }
        };
        let settle_step = Duration::from_millis(2);
        while self.accounting.active_workers.load(Ordering::Acquire) > 0
            && tokio::time::Instant::now() < deadline
        {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(settle_step.min(remaining)).await;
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

/// Wraps the socket read half with an inactivity deadline, restarted by every
/// read that makes progress, and the inbound byte budget (G20.A).
struct ReadDeadline<S> {
    inner: S,
    timeout: DirectionTimeout,
    meter: inbound::InboundMeter,
    /// Set by the shim once the login verified.
    established: Arc<AtomicBool>,
    handshake: DirectionTimeout,
}

struct DirectionTimeout {
    duration: Option<Duration>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl DirectionTimeout {
    fn new(duration: Option<Duration>) -> Self {
        Self {
            duration,
            sleep: None,
        }
    }
    fn reset(&mut self) {
        self.sleep = None;
    }
    fn poll_deadline(&mut self, cx: &mut Context<'_>, what: &str) -> Poll<io::Result<()>> {
        let Some(duration) = self.duration else {
            return Poll::Pending;
        };
        if self.sleep.is_none() {
            self.sleep = Some(Box::pin(tokio::time::sleep(duration)));
        }
        match self.sleep.as_mut().expect("sleep set").as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("mysql {what} deadline exceeded after {duration:?}"),
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ReadDeadline<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.established.load(Ordering::Acquire)
            && let Poll::Ready(Err(error)) = self.handshake.poll_deadline(cx, "handshake")
        {
            return Poll::Ready(Err(error));
        }
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(result) => {
                self.timeout.reset();
                if result.is_ok() {
                    self.meter.observe(&buf.filled()[before..])?;
                }
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout.poll_deadline(cx, "read") {
                Poll::Ready(err) => Poll::Ready(err),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

/// Bytes of responses gathered before a socket write.
const WRITE_BUFFER_BYTES: usize = 64 * 1024;

/// Writes are only bounded while a write is pending; progress resets the
/// deadline so a large result can stream to a slow but live reader (G20.A/B).
struct WriteDeadline<S> {
    inner: S,
    timeout: DirectionTimeout,
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(result) => {
                self.timeout.reset();
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout.poll_deadline(cx, "write") {
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) | Poll::Pending => Poll::Pending,
            },
        }
    }

    // `opensrv-mysql` writes header and payload vectored; the default would
    // send the header alone.
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write_vectored(cx, bufs) {
            Poll::Ready(result) => {
                self.timeout.reset();
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout.poll_deadline(cx, "write") {
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) | Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(result) => {
                self.timeout.reset();
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout.poll_deadline(cx, "write") {
                Poll::Ready(err) => Poll::Ready(err),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_shutdown(cx) {
            Poll::Ready(result) => {
                self.timeout.reset();
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout.poll_deadline(cx, "write") {
                Poll::Ready(err) => Poll::Ready(err),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

/// Client bytes buffered ahead of the protocol reader. A client that pipelines
/// more than this is noticed leaving only once the reader catches up.
const SOCKET_RELAY_BYTES: usize = 64 * 1024;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Copy the socket to the protocol reader and cancel the connection's work when
/// the client closes its side or the socket fails.
async fn relay_socket<R: AsyncRead + Unpin>(
    mut socket: R,
    mut feed: tokio::io::DuplexStream,
    claims: Arc<session::CancelClaims>,
) {
    let mut buffer = [0u8; 8 * 1024];
    loop {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                // The protocol side is gone: nothing left to cancel.
                if feed.write_all(&buffer[..read]).await.is_err() {
                    return;
                }
            }
        }
    }
    claims.disconnect();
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
    trixdb_sql::validate_listener_bind(addr, &options.auth)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    let stop = Arc::new(Notify::new());
    let force = Arc::new(Notify::new());
    let accounting = Arc::new(WorkerAccounting::default());
    let limit = options.max_sessions.map(|n| Arc::new(Semaphore::new(n)));
    let worker_limit = options
        .max_workers
        .map(|n| Arc::new(Semaphore::new(n.max(1))));
    let read_timeout = options.read_timeout;
    let write_timeout = options.write_timeout;
    let handshake_timeout = options.handshake_timeout;
    let max_inbound_bytes = options.max_inbound_bytes.max(1024);
    let options = Arc::new(options);
    let scheduler = (options.event_scheduler && !options.read_only)
        .then(|| AbortOnDrop(tokio::spawn(run_events(engine.clone()))));
    let accept_stop = Arc::clone(&stop);
    let accept_force = Arc::clone(&force);
    let accept_accounting = Arc::clone(&accounting);
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        let mut next_id: u32 = 0;
        loop {
            tokio::select! {
                _ = accept_stop.notified() => break,
                // Reap finished connections so the set stays bounded by the
                // live ones.
                Some(joined) = connections.join_next(), if !connections.is_empty() => {
                    if joined.is_err() {
                        accept_accounting.errors.fetch_add(1, Ordering::AcqRel);
                    }
                }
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
                        worker_limit.clone(),
                        next_id,
                    );
                    let conn_acc = Arc::clone(&accept_accounting);
                    let established = shim.established();
                    let claims = shim.claims();
                    let _ = stream.set_nodelay(true);
                    connections.spawn(async move {
                        let (socket, writer) = stream.into_split();
                        // The socket is read by its own task, so a client that
                        // leaves while a statement computes is seen at once.
                        let (feed, reader) = tokio::io::duplex(SOCKET_RELAY_BYTES);
                        let _relay = AbortOnDrop(tokio::spawn(relay_socket(socket, feed, claims)));
                        let reader = ReadDeadline {
                            inner: reader,
                            timeout: DirectionTimeout::new(read_timeout),
                            meter: inbound::InboundMeter::new(max_inbound_bytes),
                            established,
                            handshake: DirectionTimeout::new(Some(handshake_timeout)),
                        };
                        // Buffered: a result's column definitions and rows
                        // leave in as few writes as fit the buffer. The command
                        // loop flushes after every response.
                        let writer = tokio::io::BufWriter::with_capacity(
                            WRITE_BUFFER_BYTES,
                            WriteDeadline {
                                inner: writer,
                                timeout: DirectionTimeout::new(write_timeout),
                            },
                        );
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
        // An event body that is running finishes on its worker thread.
        drop(scheduler);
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
        task: Some(task),
    })
}

/// How often the schedule is read again. Definitions change through other
/// sessions, so this bounds how late an event created meanwhile starts.
const EVENT_POLL: Duration = Duration::from_secs(1);

/// Drive the events of one database until the listener stops.
async fn run_events(engine: Engine) {
    loop {
        let now = trixdb_core::datetime::now_micros();
        let wait = match engine.next_event() {
            Some(at) if at <= now => {
                let worker = engine.clone();
                let runs = tokio::task::spawn_blocking(move || worker.run_due_events(now)).await;
                match runs {
                    Ok(Ok(runs)) => {
                        for run in runs {
                            if let Err(error) = run.result {
                                tracing::warn!(schema = run.schema, event = run.name, %error, "event failed");
                            }
                        }
                        Duration::ZERO
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "events could not run");
                        EVENT_POLL
                    }
                    Err(error) => {
                        tracing::warn!(%error, "an event panicked");
                        EVENT_POLL
                    }
                }
            }
            Some(at) => EVENT_POLL.min(Duration::from_micros(u64::try_from(at - now).unwrap_or(0))),
            None => EVENT_POLL,
        };
        if engine.is_shutdown() {
            return;
        }
        // Never spin, also when an event stays due because it cannot be claimed.
        tokio::time::sleep(wait.max(Duration::from_millis(1))).await;
    }
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    #[tokio::test]
    async fn end_of_client_input_is_relayed_and_cancels_the_connection() {
        let claims = Arc::new(session::CancelClaims::default());
        let (mut client, socket) = tokio::io::duplex(64);
        let (feed, mut reader) = tokio::io::duplex(64);
        let relay = tokio::spawn(relay_socket(socket, feed, Arc::clone(&claims)));
        client.write_all(b"ping").await.unwrap();
        drop(client);
        relay.await.unwrap();
        let mut seen = Vec::new();
        reader.read_to_end(&mut seen).await.unwrap();
        assert_eq!(seen, b"ping");
        assert!(claims.is_disconnected());
    }
}
