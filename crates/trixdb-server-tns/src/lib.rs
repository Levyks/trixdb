//! Oracle-compatible TNS/TTI network adapter for TrixDB.
//!
//! This crate is deliberately thin: protocol framing, authentication and the
//! client-specific wire dialects live in `tnswire`; SQL execution lives in
//! `trixdb-sql`. The adapter converts canonical values and sessions across
//! that boundary.

#[allow(unused_imports)]
mod backend;
mod convert;
mod guard;
mod session;
mod workers;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub use backend::{TrixdbBackend, TrixdbBackendFactory, TrixdbLimits};
use tnswire::credentials::{
    AuthProof, AuthSecret, CredentialSource, Credentials, PasswordVerification, PasswordVerifier,
    ResolvedAuth,
};
pub use tnswire::error::Error as TnsError;
use tnswire::error::Result;
pub use tnswire::runtime::{AsyncRuntime, AsyncTcpListener};
#[cfg(feature = "runtime-smol")]
pub use tnswire::runtime::{SmolRuntime, SmolTcpListener};
#[cfg(feature = "runtime-tokio")]
pub use tnswire::runtime::{TokioRuntime, TokioTcpListener};
use tnswire::server::{OracleVersion, Server, ServerConfig};
use trixdb_sql::Engine;

/// Options for an embedded TNS listener.
///
/// The listener is plaintext: it does not terminate TLS and answers Oracle
/// Native Network Encryption / checksum negotiation with the null adapters.
/// A client that demands encryption or checksumming (`REQUIRED`) is refused
/// with ORA-12660 and a `tcps` client with a TLS alert. Run it on loopback or
/// behind a tunnel.
#[derive(Clone)]
pub struct TnsOptions {
    /// Listener authentication policy. Defaults to
    /// [`ListenerAuth::CatalogOnly`](trixdb_sql::ListenerAuth): only
    /// catalog users with a stored verifier and `CREATE SESSION` log in.
    /// `DevelopmentLoopback` is an explicit opt-in and is refused unless the
    /// socket is actually bound to a loopback address.
    pub auth: trixdb_sql::ListenerAuth,
    /// Oracle release persona presented to clients.
    pub oracle_version: OracleVersion,
    /// Idle frame-read timeout for clients.
    pub idle_timeout: Option<Duration>,
    /// Deadline for one socket write making progress, so a client that stops
    /// reading releases its session and cursor snapshots. `None` disables.
    pub write_timeout: Option<Duration>,
    /// Maximum concurrent wire sessions.
    pub max_sessions: Option<usize>,
    /// Maximum open cursors per TNS wire session (G20.A).
    pub max_cursors_per_session: usize,
    /// Maximum cached statements per TNS wire session (G20.A).
    pub max_cached_statements: usize,
    /// Byte budget of the statement cache per TNS wire session (G05.C).
    pub max_statement_bytes: usize,
    /// Maximum pending output bytes buffered per TNS wire session (G20.B).
    pub max_pending_output_bytes: usize,
    /// Maximum rows returned by one backend fetch batch (G20.A/B).
    pub max_fetch_rows: usize,
    /// Hard cap for one oversized encoded result row (G20.B).
    pub max_single_row_bytes: usize,
    /// Maximum concurrent blocking engine workers across the listener (G20.A).
    pub max_workers: Option<usize>,
    /// Absolute deadline from accept to completed login (G20.A).
    pub handshake_timeout: Duration,
    /// Presentational database unique name sent during Oracle authentication.
    pub db_unique_name: String,
    /// Presentational service name sent during Oracle authentication.
    pub service_name: String,
    /// Enforce a listener-level read-only boundary, rejecting DML, DDL, and
    /// account DDL with `ORA-01031`.
    pub read_only: bool,
    /// Serve Oracle without TrixDB's extensions (`UUID` columns, `UUID_V7()`).
    pub strict_vendor: bool,
    /// Describe zone-less timestamps as Oracle DATE on this listener. DATE
    /// retains whole seconds and omits fractional seconds. Time-zone types
    /// retain their native representation.
    pub timestamps_as_date: bool,
    /// The Oracle release whose language sessions speak; 23 by default.
    pub release: trixdb_core::Release,
    /// Optional Docker-style bootstrap admin `(user, password)`. Created with
    /// `DBA` privileges only if `user` does not yet exist in the catalog;
    /// existing users and rotated passwords are never overwritten.
    pub bootstrap_admin: Option<(String, String)>,
}

impl Default for TnsOptions {
    fn default() -> Self {
        Self {
            auth: trixdb_sql::ListenerAuth::CatalogOnly,
            oracle_version: OracleVersion::V19c,
            idle_timeout: Some(Duration::from_secs(15 * 60)),
            write_timeout: Some(Duration::from_secs(30)),
            max_sessions: Some(256),
            max_cursors_per_session: 64,
            max_cached_statements: 256,
            max_statement_bytes: 16 * 1024 * 1024,
            max_pending_output_bytes: 4 * 1024 * 1024,
            max_fetch_rows: 1024,
            max_single_row_bytes: 8 * 1024 * 1024,
            max_workers: Some(256),
            handshake_timeout: Duration::from_secs(30),
            db_unique_name: "TRIXDB".into(),
            service_name: "TRIXDB".into(),
            read_only: false,
            strict_vendor: false,
            timestamps_as_date: false,
            release: trixdb_core::Release::default(),
            bootstrap_admin: None,
        }
    }
}

impl std::fmt::Debug for TnsOptions {
    /// Never prints the development password or the bootstrap password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TnsOptions")
            .field("auth", &self.auth)
            .field("idle_timeout", &self.idle_timeout)
            .field("write_timeout", &self.write_timeout)
            .field("max_sessions", &self.max_sessions)
            .field("max_cursors_per_session", &self.max_cursors_per_session)
            .field("max_cached_statements", &self.max_cached_statements)
            .field("max_statement_bytes", &self.max_statement_bytes)
            .field("max_pending_output_bytes", &self.max_pending_output_bytes)
            .field("max_fetch_rows", &self.max_fetch_rows)
            .field("max_single_row_bytes", &self.max_single_row_bytes)
            .field("max_workers", &self.max_workers)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("read_only", &self.read_only)
            .field("strict_vendor", &self.strict_vendor)
            .field("timestamps_as_date", &self.timestamps_as_date)
            .field("release", &self.release)
            .field(
                "bootstrap_admin",
                &self.bootstrap_admin.as_ref().map(|(user, _)| user),
            )
            .finish_non_exhaustive()
    }
}

impl TnsOptions {
    /// Opt into loopback-only development authentication with the shared
    /// `password`. An empty password is an error, never a silent fallback to
    /// catalog-only.
    pub fn development_loopback(
        password: impl Into<String>,
    ) -> std::result::Result<Self, trixdb_core::DbError> {
        Ok(Self {
            auth: trixdb_sql::ListenerAuth::development_loopback(password)?,
            ..Self::default()
        })
    }
}

/// Create a bootstrap `DBA` user with `password` if `user` does not yet exist
/// in the catalog. Existing users (including rotated passwords) are untouched.
pub fn ensure_bootstrap_admin(
    engine: &Engine,
    user: &str,
    password: &str,
) -> std::result::Result<(), trixdb_core::DbError> {
    engine.ensure_bootstrap_admin(user, password)
}

/// What the credential source proved for one login attempt. It travels with
/// the secret through the wire handshake (`tnswire::AuthProof`) to the
/// backend factory, which opens the session for exactly this identity
/// instead of looking the user name up again.
#[derive(Debug, Clone)]
pub enum TnsLoginProof {
    /// The engine verified the client's password against the stored verifiers
    /// of a ticket read when the handshake began, and issued this lease.
    Catalog(trixdb_sql::PrincipalLease),
    /// The login is verified against the development credential. The name
    /// was not a catalog principal then; opening refuses it if it is one by
    /// then.
    Development { user: String },
}

impl TnsLoginProof {
    /// Evidence of a development-credential login of `user`.
    pub fn development(user: impl Into<String>) -> Self {
        Self::Development { user: user.into() }
    }
}

/// Runs the recovered plaintext password through the engine's check of the
/// ticket the wire's secret was taken from.
struct TicketVerification(trixdb_sql::LoginTicket);

impl PasswordVerification for TicketVerification {
    fn verify(&self, password: &[u8]) -> Option<AuthProof> {
        let password = std::str::from_utf8(password).ok()?;
        let lease = self.0.verify_password(password).ok()?;
        Some(AuthProof::new(TnsLoginProof::Catalog(lease)))
    }
}

struct TrixdbCredentialSource {
    engine: Engine,
    fallback: Credentials,
}

impl CredentialSource for TrixdbCredentialSource {
    /// Secrets are resolved only through [`CredentialSource::resolve`], which
    /// attaches the identity they belong to; a bare password has none.
    fn password_for(&self, _user: &str) -> Option<String> {
        None
    }

    fn secret_for(&self, user: &str) -> Option<AuthSecret> {
        self.resolve(user).map(|resolved| resolved.secret)
    }

    fn resolve(&self, user: &str) -> Option<ResolvedAuth> {
        let normalized = trixdb_sql::fold_unquoted(user.trim(), trixdb_core::Dialect::Oracle);
        match self.engine.login_ticket(&normalized) {
            Ok(Some(ticket)) => {
                let v = ticket.oracle_verifier();
                Some(ResolvedAuth {
                    secret: AuthSecret::Verifier(PasswordVerifier {
                        salt_11g: v.salt_11g,
                        hash_11g: v.hash_11g,
                        salt_12c: v.salt_12c,
                        rounds_12c: v.rounds_12c,
                        key_12c: v.key_12c,
                    }),
                    proof: None,
                    verification: Some(Arc::new(TicketVerification(ticket))),
                })
            }
            Ok(None) => self.fallback.secret_for(user).map(|secret| ResolvedAuth {
                secret,
                proof: Some(AuthProof::new(TnsLoginProof::development(normalized))),
                verification: None,
            }),
            Err(err) => {
                tracing::warn!(user = %normalized, %err, "failed to load login ticket");
                None
            }
        }
    }

    fn is_development_fallback(&self) -> bool {
        self.fallback.is_development_fallback()
    }
}

/// Accountable shutdown report for the TNS listener (G20.C). The wire
/// supervisor fields keep the tnswire contract (`timed_out` is a session
/// count); `outstanding_workers` is the observed blocking-worker remainder and
/// `timed_out > 0 || outstanding_workers > 0` means settlement timed out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TnsShutdownReport {
    pub accepted: u64,
    pub drained: u64,
    pub cancelled: u64,
    pub timed_out: u64,
    pub task_errors: u64,
    /// Blocking engine workers still running when settlement stopped waiting.
    pub outstanding_workers: usize,
    pub errors: u64,
}

impl TnsShutdownReport {
    /// True only when every session task and every blocking worker settled.
    pub fn settled(&self) -> bool {
        self.timed_out == 0 && self.outstanding_workers == 0
    }
}

impl std::fmt::Display for TnsShutdownReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "accepted={} drained={} cancelled={} timed_out={} task_errors={} outstanding_workers={}",
            self.accepted,
            self.drained,
            self.cancelled,
            self.timed_out,
            self.task_errors,
            self.outstanding_workers
        )
    }
}

/// Handle for a background TNS listener sharing an embedded engine.
///
/// Dropping the handle without [`TnsHandle::shutdown`] requests immediate
/// zero-grace server cancellation and logs any blocking workers still alive;
/// a blocking worker cannot be awaited from `Drop`, so only `shutdown(grace)`
/// returns an accountable settlement report.
type SleepFn = Box<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct TnsHandle {
    server: Option<tnswire::server::ServerHandle>,
    active_workers: Arc<std::sync::atomic::AtomicUsize>,
    sleep: SleepFn,
}

impl Drop for TnsHandle {
    fn drop(&mut self) {
        if self.server.is_some()
            && self
                .active_workers
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
        {
            tracing::warn!(
                outstanding_workers = self
                    .active_workers
                    .load(std::sync::atomic::Ordering::Acquire),
                "TNS listener dropped without shutdown while engine workers were running"
            );
        }
    }
}

impl TnsHandle {
    /// Number of blocking engine workers currently running on this listener (G20.C).
    pub fn outstanding_workers(&self) -> usize {
        self.active_workers
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.server
            .as_ref()
            .expect("TnsHandle server present until shutdown")
            .local_addr()
    }

    /// Orderly shutdown: stop accepting, signal live wire sessions, wait up
    /// to `grace`, then abort the remainder and join every session task.
    /// Returns the supervisor's accounting plus the observed blocking-worker
    /// settlement. No caller may read this report as full settlement while
    /// `outstanding_workers > 0`.
    pub async fn shutdown(mut self, grace: Duration) -> Result<TnsShutdownReport> {
        // One absolute deadline covers the wire supervisor and blocking
        // worker settlement; the worker wait consumes only the remainder.
        let deadline = std::time::Instant::now() + grace;
        let server = self
            .server
            .take()
            .expect("TnsHandle server present until shutdown");
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let report = server.shutdown(remaining).await?;
        // Wire-session abort is not engine-worker settlement. Wait until the
        // blocking workers this listener started have dropped their guards,
        // using the listener runtime so both Tokio and smol settle asynchronously.
        while self
            .active_workers
            .load(std::sync::atomic::Ordering::Acquire)
            > 0
            && std::time::Instant::now() < deadline
        {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            (self.sleep)(Duration::from_millis(2).min(remaining)).await;
        }
        let outstanding_workers = self
            .active_workers
            .load(std::sync::atomic::Ordering::Acquire);
        if outstanding_workers > 0 {
            tracing::warn!(
                outstanding_workers,
                "TNS shutdown returned with engine workers still running"
            );
        }
        let settled_timeout = u64::from(outstanding_workers > 0);
        Ok(TnsShutdownReport {
            accepted: report.accepted,
            drained: report.drained,
            cancelled: report.cancelled,
            timed_out: report.timed_out + settled_timeout,
            task_errors: report.task_errors,
            outstanding_workers,
            errors: report.task_errors,
        })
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
    trixdb_sql::validate_listener_bind(local_addr, &options.auth)
        .map_err(crate::convert::db_error)?;
    // Guard the external wire decoder's preallocation counts at the transport
    // boundary before the peer bytes reach tnswire's request parsers.
    let listener = crate::guard::GuardedListener::new(listener);
    let runtime = crate::guard::GuardedRuntime::new(runtime);
    if let Some((admin_user, admin_password)) = &options.bootstrap_admin {
        ensure_bootstrap_admin(&engine, admin_user, admin_password)
            .map_err(crate::convert::db_error)?;
    }
    let fallback = match &options.auth {
        trixdb_sql::ListenerAuth::CatalogOnly => Credentials::default(),
        trixdb_sql::ListenerAuth::DevelopmentLoopback(dev) => {
            Credentials::with_fallback(dev.secret_str())
        }
    };
    let credentials: Arc<dyn CredentialSource> = Arc::new(TrixdbCredentialSource {
        engine: engine.clone(),
        fallback,
    });
    let config = ServerConfig {
        listen_addr: local_addr.to_string(),
        credentials,
        idle_timeout: options.idle_timeout,
        write_timeout: options.write_timeout,
        oracle_version: options.oracle_version,
        max_sessions: options.max_sessions,
        max_cursors_per_session: options.max_cursors_per_session,
        max_cached_statements: options.max_cached_statements,
        max_pending_output_bytes: options.max_pending_output_bytes,
        handshake_timeout: options.handshake_timeout,
        db_unique_name: options.db_unique_name,
        service_name: options.service_name,
        // Client delivery of a stage profile: the sibling writes the socket.
        write_observer: trixdb_core::stage::ENABLED.then(|| {
            Arc::new(|elapsed| {
                trixdb_core::stage::record(trixdb_core::stage::Stage::Sink, elapsed);
            }) as tnswire::tns::WriteObserver
        }),
        ..Default::default()
    };
    let limits = TrixdbLimits {
        max_cached_statements: options.max_cached_statements,
        max_statement_bytes: options.max_statement_bytes,
        max_fetch_rows: options.max_fetch_rows,
        max_batch_bytes: options.max_pending_output_bytes,
        max_single_row_bytes: options.max_single_row_bytes,
        max_workers: options.max_workers,
    };
    let factory = Arc::new(
        TrixdbBackendFactory::with_runtime(engine, runtime.clone())
            .read_only(options.read_only)
            .strict_vendor(options.strict_vendor)
            .timestamps_as_date(options.timestamps_as_date)
            .release(options.release)
            .auth(options.auth)
            .limits(limits),
    );
    let active_workers = factory.active_workers();
    let server = Server::new(config, factory);
    let settle_runtime = runtime.clone();
    let handle = server
        .start_with_listener_and_runtime(listener, runtime)
        .await?;
    Ok(TnsHandle {
        server: Some(handle),
        active_workers,
        sleep: Box::new(move |duration| Box::pin(settle_runtime.sleep(duration))),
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

/// Start a TNS listener on a pre-bound standard-library socket (converted to
/// Tokio). The bound address is validated against `options.auth` before any
/// connection is accepted.
#[cfg(feature = "runtime-tokio")]
pub async fn serve_with_std_listener(
    engine: Engine,
    listener: std::net::TcpListener,
    options: TnsOptions,
) -> Result<TnsHandle> {
    listener.set_nonblocking(true)?;
    serve_with_listener(
        engine,
        tokio::net::TcpListener::from_std(listener)?,
        options,
    )
    .await
}

#[cfg(all(test, feature = "runtime-tokio"))]
mod tests {
    //! The handshake (`CredentialSource::resolve`) and the backend open
    //! (`TrixdbBackendFactory::open_typed`) are the two real steps a login
    //! passes; the races between them are driven here through both.

    use std::net::SocketAddr;
    use trixdb_sql::EngineExt as _;

    use tnswire::backend::LoginContext;
    use tnswire::profile::WireProfile;
    use trixdb_sql::SessionConfig;
    use trixdb_sql::{DevCredentials, ListenerAuth};

    use super::*;

    fn dev() -> ListenerAuth {
        ListenerAuth::DevelopmentLoopback(DevCredentials::new("dev-pw").unwrap())
    }

    fn source(engine: &Engine, auth: &ListenerAuth) -> TrixdbCredentialSource {
        TrixdbCredentialSource {
            engine: engine.clone(),
            fallback: match auth {
                ListenerAuth::CatalogOnly => Credentials::default(),
                ListenerAuth::DevelopmentLoopback(dev) => {
                    Credentials::with_fallback(dev.secret_str())
                }
            },
        }
    }

    /// What the wire hands the factory once the client's proof verified.
    /// The wire recovers the plaintext password after its challenge/response
    /// and a verifying source turns it into the proof.
    fn handshake(
        engine: &Engine,
        auth: &ListenerAuth,
        user: &str,
        password: &str,
    ) -> (AuthSecret, LoginContext) {
        let mut resolved = source(engine, auth)
            .resolve(user)
            .expect("credential resolved");
        if let Some(verification) = resolved.verification.take() {
            resolved.proof = Some(
                verification
                    .verify(password.as_bytes())
                    .expect("the password verifies against the ticket"),
            );
        }
        let context = LoginContext {
            username: user.into(),
            password: String::new(),
            peer_addr: SocketAddr::from(([127, 0, 0, 1], 49_000)),
            oracle_version: OracleVersion::V19c,
            session_id: 1,
            profile: WireProfile::default(),
            proof: resolved.proof,
        };
        (resolved.secret, context)
    }

    fn engine_with_alice() -> Engine {
        let engine = Engine::in_memory().unwrap();
        let mut admin = engine.session(SessionConfig::oracle());
        for sql in [
            "CREATE USER alice IDENTIFIED BY secret1",
            "GRANT CREATE SESSION TO alice",
        ] {
            admin.execute(sql, &[]).unwrap();
        }
        engine
    }

    fn admin(engine: &Engine, sql: &str) {
        engine
            .session(SessionConfig::oracle())
            .execute(sql, &[])
            .unwrap();
    }

    fn open(
        engine: &Engine,
        auth: &ListenerAuth,
        login: LoginContext,
    ) -> std::result::Result<Arc<TrixdbBackend<TokioRuntime>>, TnsError> {
        let factory = TrixdbBackendFactory::new(engine.clone()).auth(auth.clone());
        futures_lite_block(async move { factory.open_typed(login).await })
    }

    fn futures_lite_block<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn refused(result: std::result::Result<Arc<TrixdbBackend<TokioRuntime>>, TnsError>) {
        assert!(
            matches!(result, Err(TnsError::Ora { .. })),
            "expected an ORA refusal"
        );
    }

    fn session_runs(backend: &TrixdbBackend<TokioRuntime>, sql: &str) -> bool {
        backend.session.lock().unwrap().execute(sql, &[]).is_ok()
    }

    #[test]
    fn the_secret_and_the_proof_come_from_one_read() {
        let engine = engine_with_alice();
        let (secret, context) = handshake(&engine, &dev(), "alice", "secret1");
        let AuthSecret::Verifier(verifier) = secret else {
            panic!("a catalog user is verified against its stored verifiers");
        };
        let proof = context
            .proof
            .as_ref()
            .unwrap()
            .downcast_ref::<TnsLoginProof>()
            .unwrap();
        let TnsLoginProof::Catalog(lease) = proof else {
            panic!("catalog proof");
        };
        assert_eq!(lease.user(), "ALICE");
        let ticket = engine.login_ticket("ALICE").unwrap().unwrap();
        assert_eq!(ticket.oracle_verifier().key_12c, verifier.key_12c);
        // The verification the wire runs rejects a wrong or non-text password
        // and answers with no proof.
        let resolved = source(&engine, &dev()).resolve("alice").unwrap();
        let verification = resolved.verification.unwrap();
        assert!(verification.verify(b"wrong").is_none());
        assert!(verification.verify(&[0xff, 0xfe]).is_none());
        assert!(verification.verify(b"secret1").is_some());
        assert!(!format!("{context:?}").contains("secret1"));
        // An unknown name has a secret only under the development listener.
        assert!(
            source(&engine, &ListenerAuth::CatalogOnly)
                .resolve("zed")
                .is_none()
        );
        let (secret, context) = handshake(&engine, &dev(), "zed", "dev-pw");
        assert!(matches!(secret, AuthSecret::Password(_)));
        assert!(matches!(
            context.proof.unwrap().downcast_ref::<TnsLoginProof>(),
            Some(TnsLoginProof::Development { user }) if user == "ZED"
        ));
    }

    #[test]
    fn catalog_identity_is_kept_and_never_falls_back_to_an_owner_session() {
        let engine = engine_with_alice();
        let auth = ListenerAuth::CatalogOnly;
        // Verified and still current: a restricted session of ALICE.
        let (_, context) = handshake(&engine, &auth, "alice", "secret1");
        let backend = open(&engine, &auth, context).unwrap();
        assert_eq!(backend.session.lock().unwrap().user(), "ALICE");
        assert!(!session_runs(&backend, "CREATE TABLE t (id INTEGER)"));

        // Dropped between handshake and open - also under a development
        // listener, where the name then looks unregistered - is refused.
        for auth in [ListenerAuth::CatalogOnly, dev()] {
            let (_, context) = handshake(&engine, &auth, "alice", "secret1");
            admin(&engine, "DROP USER alice");
            refused(open(&engine, &auth, context));
            // Dropped and created again: another principal, refused.
            admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
            admin(&engine, "GRANT CREATE SESSION TO alice");
            let (_, context) = handshake(&engine, &auth, "alice", "secret1");
            admin(&engine, "DROP USER alice");
            admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
            admin(&engine, "GRANT CREATE SESSION TO alice");
            refused(open(&engine, &auth, context));
            // Rotated in between: refused.
            let (_, context) = handshake(&engine, &auth, "alice", "secret1");
            admin(&engine, "ALTER USER alice IDENTIFIED BY secret2");
            refused(open(&engine, &auth, context));
            admin(&engine, "ALTER USER alice IDENTIFIED BY secret1");
        }
    }

    #[test]
    fn development_identity_never_turns_into_a_catalog_session() {
        let engine = engine_with_alice();
        let auth = dev();
        // An unregistered name keeps the unrestricted development session.
        let (_, context) = handshake(&engine, &auth, "zed", "dev-pw");
        let backend = open(&engine, &auth, context).unwrap();
        assert!(session_runs(&backend, "CREATE TABLE mine (id INTEGER)"));
        // The name becomes a catalog user (with CREATE SESSION) after the
        // development handshake: refused, not given that user's session.
        let (_, context) = handshake(&engine, &auth, "yan", "dev-pw");
        admin(&engine, "CREATE USER yan IDENTIFIED BY pw");
        admin(&engine, "GRANT CREATE SESSION TO yan");
        refused(open(&engine, &auth, context));
        // The same for a role.
        let (_, context) = handshake(&engine, &auth, "staff", "dev-pw");
        admin(&engine, "CREATE ROLE staff");
        refused(open(&engine, &auth, context));
    }

    #[test]
    fn a_login_without_matching_evidence_opens_nothing() {
        let engine = engine_with_alice();
        let (_, mut context) = handshake(&engine, &dev(), "zed", "dev-pw");
        // Evidence for another name, development evidence on a catalog-only
        // listener, and no evidence at all.
        let other = LoginContext {
            username: "alice".into(),
            ..context.clone()
        };
        refused(open(&engine, &dev(), other));
        refused(open(&engine, &ListenerAuth::CatalogOnly, context.clone()));
        context.proof = None;
        refused(open(&engine, &dev(), context));
    }
}
