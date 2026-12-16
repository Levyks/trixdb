use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use tnswire::backend::{DescribeCaps, LoginContext, OracleBackendFactory};
use tnswire::error::Result;
use tnswire::runtime::AsyncRuntime;
use trixdb_core::cancel::{CancelFlag, CancelHandle};
use trixdb_core::DbError;
use trixdb_engine::{BatchFailure, Engine, MutationResult, Prepared, Session, SessionConfig};

use crate::workers::Workers;

/// Resource ceilings applied by the TNS backend (G20.A/B).
#[derive(Debug, Clone, Copy)]
pub struct TrixdbLimits {
    /// Maximum cached prepared statements per connection. Overflow evicts the
    /// oldest entry; zero disables caching.
    pub max_cached_statements: usize,
    /// Maximum rows fetched per backend batch.
    pub max_fetch_rows: usize,
    /// Soft byte budget per fetched batch.
    pub max_batch_bytes: usize,
    /// Hard cap for one oversized encoded result row.
    pub max_single_row_bytes: usize,
    /// Concurrent blocking engine workers across the listener. Keep it at or
    /// above the session cap: a statement holds its slot while it waits on row
    /// locks.
    pub max_workers: Option<usize>,
}

impl Default for TrixdbLimits {
    fn default() -> Self {
        Self {
            max_cached_statements: 256,
            max_fetch_rows: 1024,
            max_batch_bytes: 4 * 1024 * 1024,
            max_single_row_bytes: 8 * 1024 * 1024,
            max_workers: Some(256),
        }
    }
}

/// Per-connection cancellation claims. A claim is a fresh generation; dropping
/// an unfinished claim cancels only that generation, and starting a new claim
/// cancels any older active one. Streaming fetches attach their own cursor
/// generation so cancellation never reaches a later statement (G20.B/C).
pub(crate) struct CancelClaims {
    next_generation: AtomicU64,
    active: StdMutex<Option<ActiveClaim>>,
}

struct ActiveClaim {
    generation: u64,
    handle: Option<CancelHandle>,
    cursor: Option<Arc<CancelFlag>>,
    cancelled: Arc<AtomicBool>,
}

/// Cancellation view shared with one blocking worker. Cancelling a stale token
/// only reaches its own generation, never a later claim (G20.B).
#[derive(Clone)]
pub(crate) struct ClaimToken {
    claims: Arc<CancelClaims>,
    generation: u64,
    cancelled: Arc<AtomicBool>,
}

impl ClaimToken {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.claims.cancel_generation(self.generation);
    }
}

pub(crate) struct Claim {
    claims: Arc<CancelClaims>,
    generation: u64,
    cancelled: Arc<AtomicBool>,
    done: bool,
}

impl Claim {
    pub(crate) fn token(&self) -> ClaimToken {
        ClaimToken {
            claims: Arc::clone(&self.claims),
            generation: self.generation,
            cancelled: Arc::clone(&self.cancelled),
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.claims.cancel_generation(self.generation);
    }

    pub(crate) fn finish(&mut self) {
        if !self.done {
            self.done = true;
            self.claims.release(self.generation);
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.done {
            self.cancel();
            self.claims.release(self.generation);
        }
    }
}

impl Default for CancelClaims {
    fn default() -> Self {
        Self {
            next_generation: AtomicU64::new(0),
            active: StdMutex::new(None),
        }
    }
}

impl CancelClaims {
    pub(crate) fn begin(
        self: &Arc<Self>,
        handle: Option<CancelHandle>,
        cursor: Option<Arc<CancelFlag>>,
    ) -> Claim {
        let generation = self
            .next_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = active.take() {
            old.cancelled.store(true, Ordering::Release);
            if let Some(cursor) = old.cursor {
                cursor.cancel();
            } else if let Some(handle) = old.handle {
                handle.cancel();
            }
        }
        *active = Some(ActiveClaim {
            generation,
            handle: handle.clone(),
            cursor: cursor.clone(),
            cancelled: Arc::clone(&cancelled),
        });
        Claim {
            claims: Arc::clone(self),
            generation,
            cancelled,
            done: false,
        }
    }

    fn cancel_generation(&self, generation: u64) {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(claim) = active.as_ref()
            && claim.generation == generation
        {
            claim.cancelled.store(true, Ordering::Release);
            if let Some(cursor) = &claim.cursor {
                cursor.cancel();
            } else if let Some(handle) = &claim.handle {
                handle.cancel();
            }
        }
    }

    pub(crate) fn cancel_active(&self) -> bool {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(claim) = active.as_ref() {
            claim.cancelled.store(true, Ordering::Release);
            if let Some(cursor) = &claim.cursor {
                cursor.cancel();
            } else if let Some(handle) = &claim.handle {
                handle.cancel();
            }
            true
        } else {
            false
        }
    }

    fn release(&self, generation: u64) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active
            .as_ref()
            .is_some_and(|claim| claim.generation == generation)
        {
            *active = None;
        }
    }
}

/// Bounded per-connection prepared statement cache (G20.A). FIFO eviction with
/// a hit refresh; the cache never outlives the connection or exceeds its cap.
pub(crate) struct StatementCache {
    max: usize,
    entries: Vec<(String, Prepared)>,
}

impl StatementCache {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            entries: Vec::new(),
        }
    }

    pub(crate) fn prepare(
        &mut self,
        session: &mut Session,
        sql: &str,
    ) -> std::result::Result<Prepared, DbError> {
        if self.max == 0 {
            return session.prepare(sql);
        }
        if let Some(position) = self.entries.iter().position(|(key, _)| key == sql) {
            let entry = self.entries.remove(position);
            let prepared = entry.1.clone();
            self.entries.push(entry);
            return Ok(prepared);
        }
        let prepared = session.prepare(sql)?;
        if self.entries.len() >= self.max {
            self.entries.remove(0);
        }
        self.entries.push((sql.to_string(), prepared.clone()));
        Ok(prepared)
    }

    pub(crate) fn invalidate(&mut self, sql: &str) {
        self.entries.retain(|(key, _)| key != sql);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

pub(crate) fn lock_cache<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run array DML through the bounded prepared cache, re-preparing once when the
/// cached handle went stale. Validation precedes any row, so the retry repeats
/// no side effect.
pub(crate) fn execute_batch_cached(
    session: &mut Session,
    cache: &StdMutex<StatementCache>,
    sql: &str,
    rows: &[Vec<trixdb_core::Value>],
) -> std::result::Result<std::result::Result<MutationResult, BatchFailure>, DbError> {
    let prepared = lock_cache(cache).prepare(session, sql)?;
    match session.execute_many(&prepared, rows) {
        Err(failure) if matches!(failure.error, DbError::StaleStatement(_)) => {
            lock_cache(cache).invalidate(sql);
            let prepared = lock_cache(cache).prepare(session, sql)?;
            Ok(session.execute_many(&prepared, rows))
        }
        other => Ok(other),
    }
}

/// Factory bridging one authenticated wire connection to one embedded SQL session.
#[derive(Clone)]
pub struct TrixdbBackendFactory<R: AsyncRuntime> {
    engine: Engine,
    runtime: R,
    read_only: bool,
    auth: trixdb_engine::ListenerAuth,
    limits: TrixdbLimits,
    workers: Workers,
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    pub fn with_runtime(engine: Engine, runtime: R) -> Self {
        Self {
            engine,
            runtime,
            read_only: false,
            auth: trixdb_engine::ListenerAuth::CatalogOnly,
            limits: TrixdbLimits::default(),
            workers: Workers::new(TrixdbLimits::default().max_workers),
        }
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn auth(mut self, auth: trixdb_engine::ListenerAuth) -> Self {
        self.auth = auth;
        self
    }

    pub fn limits(mut self, limits: TrixdbLimits) -> Self {
        self.limits = limits;
        self.workers.set_limit(limits.max_workers);
        self
    }

    pub fn active_workers(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        self.workers.active()
    }
}

#[cfg(feature = "runtime-tokio")]
impl TrixdbBackendFactory<tnswire::runtime::TokioRuntime> {
    pub fn new(engine: Engine) -> Self {
        Self::with_runtime(engine, tnswire::runtime::TokioRuntime)
    }
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    /// Open one backend session as the concrete typed `BackendSession`.
    pub async fn open_typed(&self, login: LoginContext) -> Result<Arc<TrixdbBackend<R>>> {
        let mut config = SessionConfig::oracle();
        // Oracle's USER and default SCHEMA are the same namespace. Fold
        // unquoted names to uppercase.
        let username = trixdb_sql::ident::fold_unquoted(
            login.username.trim(),
            trixdb_core::Dialect::Oracle,
        );
        config.schema = username.clone();
        config.user = username.clone();
        let caps = DescribeCaps::for_client(
            login.profile.wants_response_completion(),
            login.profile.newer_describe_framing(),
            login.profile.oci_dialect(),
            login.profile.na_without_version_list(),
        );
        // The session is opened for the identity the handshake verified, never
        // for whatever the name means in the catalog by now.
        let identity = match login
            .proof
            .as_ref()
            .and_then(|proof| proof.downcast_ref::<crate::TnsLoginProof>())
        {
            Some(crate::TnsLoginProof::Catalog(lease)) if lease.user() == username => {
                trixdb_sql::auth::AuthenticatedIdentity::Catalog(lease.clone())
            }
            Some(crate::TnsLoginProof::Development { user })
                if *user == username
                    && matches!(
                        self.auth,
                        trixdb_sql::auth::ListenerAuth::DevelopmentLoopback(_)
                    ) =>
            {
                trixdb_sql::auth::AuthenticatedIdentity::DevelopmentLoopback {
                    user: user.clone(),
                }
            }
            _ => {
                return Err(crate::convert::db_error(
                    trixdb_core::DbError::Identity(trixdb_core::IdentityFault::Unauthenticated),
                ));
            }
        };
        let mut session = self
            .engine
            .open_session(identity, config)
            .map_err(crate::convert::db_error)?;
        session.set_read_only(self.read_only);
        let cancellation = session.cancellation();
        Ok(Arc::new(TrixdbBackend {
            session: Arc::new(StdMutex::new(session)),
            cancellation,
            runtime: self.runtime.clone(),
            read_only: self.read_only,
            limits: self.limits,
            caps,
            statements: Arc::new(StdMutex::new(StatementCache::new(
                self.limits.max_cached_statements,
            ))),
            claims: Arc::new(CancelClaims::default()),
            workers: self.workers.clone(),
        }))
    }
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> OracleBackendFactory for TrixdbBackendFactory<R> {
    /// The native typed session — the loop drives this surface directly,
    /// with no transitional bridging, no rescanning and no textual
    /// re-normalization.
    async fn open_typed_session(
        &self,
        login: LoginContext,
    ) -> Result<Arc<dyn tnswire::contract::BackendSession>> {
        Ok(self.open_typed(login).await?)
    }
}

/// Typed backend session over an embedded [`Session`].
pub struct TrixdbBackend<R: AsyncRuntime> {
    pub(crate) session: Arc<StdMutex<Session>>,
    /// Generation-scoped cancellation handle captured before the session
    /// enters its mutex — backend cancellation never needs the session lock
    /// that `execute` holds for the whole statement (W1.2).
    cancellation: CancelHandle,
    pub(crate) runtime: R,
    pub(crate) read_only: bool,
    pub(crate) limits: TrixdbLimits,
    pub(crate) caps: DescribeCaps,
    pub(crate) statements: Arc<StdMutex<StatementCache>>,
    pub(crate) claims: Arc<CancelClaims>,
    pub(crate) workers: Workers,
}

impl<R: AsyncRuntime> Drop for TrixdbBackend<R> {
    fn drop(&mut self) {
        // Connection drop/abort cancels the claimed generation and any exact
        // streaming cursor generation without waiting for the session lock.
        self.claims.cancel_active();
    }
}

impl<R: AsyncRuntime> TrixdbBackend<R> {
    /// The generation-scoped cancellation handle (W1.2).
    pub(crate) fn cancel_handle(&self) -> CancelHandle {
        self.cancellation.clone()
    }
}

pub(crate) fn alter_session_setting(oracle_sql: &str) -> Option<String> {
    let normalized = trixdb_core::sqltext::skip_leading_comments(oracle_sql.trim_end().trim_end_matches(';'));
    let upper = normalized.to_ascii_uppercase();
    let mut words = upper.split_whitespace();
    if words.next() != Some("ALTER")
        || words.next() != Some("SESSION")
        || words.next() != Some("SET")
    {
        return None;
    }
    words
        .next()
        .map(|word| word.split('=').next().unwrap_or(word).to_string())
}

#[cfg(test)]
mod tests {
    use super::{alter_session_setting, CancelClaims, StatementCache};
    use std::sync::Arc;

    #[test]
    fn alter_session_current_schema_is_detected_with_or_without_spacing() {
        assert_eq!(
            alter_session_setting("ALTER SESSION SET CURRENT_SCHEMA = other"),
            Some("CURRENT_SCHEMA".to_string())
        );
        assert_eq!(
            alter_session_setting("alter session set current_schema=other;"),
            Some("CURRENT_SCHEMA".to_string())
        );
        assert_eq!(
            alter_session_setting("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'"),
            Some("NLS_DATE_FORMAT".to_string())
        );
    }

    #[test]
    fn claims_cancel_only_the_claimed_generation() {
        let claims = Arc::new(CancelClaims::default());
        let first = claims.begin(None, None);
        let token = first.token();
        claims.cancel_active();
        assert!(token.is_cancelled());
        let mut second = claims.begin(None, None);
        assert!(!second.token().is_cancelled());
        first.cancel();
        assert!(!second.token().is_cancelled());
        second.finish();
        let _ = StatementCache::new(2).len();
    }
}
