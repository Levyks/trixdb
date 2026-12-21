#[allow(unused_imports)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use tnswire::backend::{DescribeCaps, LoginContext, OracleBackendFactory};
use tnswire::error::Result;
use tnswire::runtime::AsyncRuntime;
use trixdb_core::DbError;
use trixdb_core::cancel::{Cancel, CancelFlag, CancelSignal};
use trixdb_engine::cursor::BatchFailure;
use trixdb_engine::result::MutationResult;
use trixdb_sql::{Engine, Prepared, Session, SessionConfig};

use crate::workers::Workers;

/// Resource ceilings applied by the TNS backend (G20.A/B).
#[derive(Debug, Clone, Copy)]
pub struct TrixdbLimits {
    /// Maximum cached prepared statements per connection. Overflow evicts the
    /// oldest entry; zero disables caching.
    pub max_cached_statements: usize,
    /// Byte budget of that cache; a statement costing more is run uncached.
    pub max_statement_bytes: usize,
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
            max_statement_bytes: 16 * 1024 * 1024,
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
    /// The released claim's signal, whose flag the next claim reuses when
    /// nothing else still holds it.
    idle: StdMutex<Option<CancelSignal>>,
}

struct ActiveClaim {
    generation: u64,
    signal: CancelSignal,
    cursor: Option<Arc<CancelFlag>>,
}

/// Cancellation view shared with one blocking worker. Cancelling a stale token
/// only reaches its own generation, never a later claim (G20.B).
#[derive(Clone)]
pub(crate) struct ClaimToken {
    claims: Arc<CancelClaims>,
    generation: u64,
    request: Cancel,
    signal: CancelSignal,
}

impl ClaimToken {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.request.is_cancelled()
    }

    /// The token the engine polls while it runs this request.
    pub(crate) fn request(&self) -> &Cancel {
        &self.request
    }

    pub(crate) fn cancel(&self) {
        self.signal.cancel();
        self.claims.cancel_generation(self.generation);
    }
}

pub(crate) struct Claim {
    claims: Arc<CancelClaims>,
    generation: u64,
    request: Cancel,
    signal: CancelSignal,
    done: bool,
}

impl Claim {
    pub(crate) fn token(&self) -> ClaimToken {
        ClaimToken {
            claims: Arc::clone(&self.claims),
            generation: self.generation,
            request: self.request.clone(),
            signal: self.signal.clone(),
        }
    }

    pub(crate) fn cancel(&self) {
        self.signal.cancel();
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
            idle: StdMutex::new(None),
        }
    }
}

impl CancelClaims {
    pub(crate) fn begin(self: &Arc<Self>, cursor: Option<Arc<CancelFlag>>) -> Claim {
        let generation = self
            .next_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let idle = self
            .idle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let (request, signal) = idle
            .and_then(CancelSignal::reuse)
            .unwrap_or_else(Cancel::new);
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = active.take() {
            old.signal.cancel();
            if let Some(cursor) = old.cursor {
                cursor.cancel();
            }
        }
        *active = Some(ActiveClaim {
            generation,
            signal: signal.clone(),
            cursor,
        });
        Claim {
            claims: Arc::clone(self),
            generation,
            request,
            signal,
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
            claim.signal.cancel();
            if let Some(cursor) = &claim.cursor {
                cursor.cancel();
            }
        }
    }

    pub(crate) fn cancel_active(&self) -> bool {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(claim) = active.as_ref() {
            claim.signal.cancel();
            if let Some(cursor) = &claim.cursor {
                cursor.cancel();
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
            && let Some(released) = active.take()
        {
            drop(active);
            *self
                .idle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(released.signal);
        }
    }
}

/// Bounded per-connection prepared statement cache (G20.A, G05.C). FIFO
/// eviction with a hit refresh; the cache never outlives the connection or
/// exceeds its entry or byte cap.
/// What this connection learned about each SQL text it ran: the text the
/// engine runs (binds renumbered) and its routing summary, keyed by the
/// client's text and bind count, most recently used first. Both depend on the
/// text alone, so a request repeated by the client is not parsed to route it.
/// What the adapter derives from one client statement text and bind count:
/// the text the engine runs, its routing analysis and the bind shape. Kept
/// per connection, so a statement the client re-executes is analysed once.
pub(crate) struct RoutedStatement {
    /// The text the engine runs, placeholders renumbered `:1..`.
    pub(crate) sql: String,
    pub(crate) analysis: trixdb_engine::compiler_port::ScriptAnalysis,
    /// Distinct bind slots of the client text.
    pub(crate) slots: usize,
    /// Named binds with the label the client wrote, for column headings.
    pub(crate) bind_labels: Vec<(usize, String)>,
    /// OUT binds of `RETURNING ... INTO`.
    pub(crate) out_binds: Option<usize>,
    /// `RETURNING` without `INTO`, which Oracle clients cannot receive.
    pub(crate) returning_without_into: bool,
    /// Analysed through its literal shape: the text itself is not kept.
    pub(crate) shaped: bool,
    /// The description of the rows it last returned: re-executions return
    /// the same columns, checked before reuse.
    pub(crate) described: StdMutex<Option<Arc<crate::session::Described>>>,
}

pub(crate) struct AnalysisCache {
    max: usize,
    entries: Vec<(String, usize, Arc<RoutedStatement>)>,
}

impl AnalysisCache {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            entries: Vec::new(),
        }
    }

    pub(crate) fn get(&mut self, sql: &str, values: usize) -> Option<Arc<RoutedStatement>> {
        let found = self
            .entries
            .iter()
            .position(|(text, count, _)| *count == values && text == sql)?;
        let entry = self.entries.remove(found);
        let analysis = Arc::clone(&entry.2);
        self.entries.insert(0, entry);
        Some(analysis)
    }

    pub(crate) fn keep(&mut self, sql: &str, values: usize, analysis: Arc<RoutedStatement>) {
        if self.max == 0 {
            return;
        }
        self.entries.insert(0, (sql.to_string(), values, analysis));
        self.entries.truncate(self.max);
    }
}

pub(crate) struct StatementCache {
    max: usize,
    max_bytes: usize,
    bytes: usize,
    entries: Vec<(String, Prepared, usize)>,
}

impl StatementCache {
    pub(crate) fn new(max: usize, max_bytes: usize) -> Self {
        Self {
            max,
            max_bytes,
            bytes: 0,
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
        if let Some(position) = self.entries.iter().position(|(key, _, _)| key == sql) {
            let entry = self.entries.remove(position);
            let prepared = entry.1.clone();
            self.entries.push(entry);
            return Ok(prepared);
        }
        let prepared = session.prepare(sql)?;
        let cost = sql.len().saturating_add(prepared.retained_bytes());
        if cost > self.max_bytes {
            return Ok(prepared);
        }
        while self.entries.len() >= self.max || self.bytes.saturating_add(cost) > self.max_bytes {
            if self.entries.is_empty() {
                break;
            }
            let evicted = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(evicted.2);
        }
        self.bytes += cost;
        self.entries.push((sql.to_string(), prepared.clone(), cost));
        Ok(prepared)
    }

    pub(crate) fn invalidate(&mut self, sql: &str) {
        let bytes = &mut self.bytes;
        self.entries.retain(|(key, _, cost)| {
            let keep = key != sql;
            if !keep {
                *bytes = bytes.saturating_sub(*cost);
            }
            keep
        });
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

pub(crate) fn lock_cache<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    strict_vendor: bool,
    timestamps_as_date: bool,
    release: trixdb_core::Release,
    auth: trixdb_sql::ListenerAuth,
    limits: TrixdbLimits,
    workers: Workers,
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    pub fn with_runtime(engine: Engine, runtime: R) -> Self {
        Self {
            engine,
            runtime,
            read_only: false,
            strict_vendor: false,
            timestamps_as_date: false,
            release: trixdb_core::Release::default(),
            auth: trixdb_sql::ListenerAuth::CatalogOnly,
            limits: TrixdbLimits::default(),
            workers: Workers::new(TrixdbLimits::default().max_workers),
        }
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn strict_vendor(mut self, strict_vendor: bool) -> Self {
        self.strict_vendor = strict_vendor;
        self
    }

    pub fn timestamps_as_date(mut self, timestamps_as_date: bool) -> Self {
        self.timestamps_as_date = timestamps_as_date;
        self
    }

    pub fn release(mut self, release: trixdb_core::Release) -> Self {
        self.release = release;
        self
    }

    pub fn auth(mut self, auth: trixdb_sql::ListenerAuth) -> Self {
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
        config.strict_vendor = self.strict_vendor;
        config.release = self.release;
        // Oracle's USER and default SCHEMA are the same namespace. Fold
        // unquoted names to uppercase.
        let username =
            trixdb_sql::fold_unquoted(login.username.trim(), trixdb_core::Dialect::Oracle);
        config.schema = username.clone();
        config.user = username.clone();
        let caps = DescribeCaps {
            datetime_as_date: self.timestamps_as_date,
            ..DescribeCaps::for_client(
                login.profile.wants_response_completion(),
                login.profile.newer_describe_framing(),
                login.profile.oci_dialect(),
                login.profile.na_without_version_list(),
            )
        };
        // The session is opened for the identity the handshake verified, never
        // for whatever the name means in the catalog by now.
        let identity = match login
            .proof
            .as_ref()
            .and_then(|proof| proof.downcast_ref::<crate::TnsLoginProof>())
        {
            Some(crate::TnsLoginProof::Catalog(lease)) if lease.user() == username => {
                trixdb_sql::AuthenticatedIdentity::Catalog(lease.clone())
            }
            Some(crate::TnsLoginProof::Development { user })
                if *user == username
                    && matches!(self.auth, trixdb_sql::ListenerAuth::DevelopmentLoopback(_)) =>
            {
                trixdb_sql::AuthenticatedIdentity::DevelopmentLoopback { user: user.clone() }
            }
            _ => {
                return Err(crate::convert::db_error(trixdb_core::DbError::Identity(
                    trixdb_core::IdentityFault::Unauthenticated,
                )));
            }
        };
        let mut session = self
            .engine
            .open_session(identity, config)
            .map_err(crate::convert::db_error)?;
        session.set_read_only(self.read_only);
        Ok(Arc::new(TrixdbBackend {
            engine: self.engine.clone(),
            session: Arc::new(StdMutex::new(session)),
            runtime: self.runtime.clone(),
            read_only: self.read_only,
            limits: self.limits,
            caps,
            statements: Arc::new(StdMutex::new(StatementCache::new(
                self.limits.max_cached_statements,
                self.limits.max_statement_bytes,
            ))),
            analyses: StdMutex::new(AnalysisCache::new(self.limits.max_cached_statements)),
            shapes: StdMutex::new(Vec::new()),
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
    pub(crate) engine: Engine,
    pub(crate) session: Arc<StdMutex<Session>>,
    pub(crate) runtime: R,
    pub(crate) read_only: bool,
    pub(crate) limits: TrixdbLimits,
    pub(crate) caps: DescribeCaps,
    pub(crate) statements: Arc<StdMutex<StatementCache>>,
    pub(crate) analyses: StdMutex<AnalysisCache>,
    /// Analyses of literal shapes (see `Engine::literal_shape`), most
    /// recently used first: statements that differ only in their literals
    /// are analysed once.
    pub(crate) shapes: StdMutex<Vec<(String, trixdb_engine::compiler_port::ScriptAnalysis)>>,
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

pub(crate) fn alter_session_setting(oracle_sql: &str) -> Option<String> {
    let normalized =
        trixdb_core::sqltext::skip_leading_comments(oracle_sql.trim_end().trim_end_matches(';'));
    let mut leading = normalized.split_whitespace();
    if !["ALTER", "SESSION", "SET"].iter().all(|keyword| {
        leading
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case(keyword))
    }) {
        return None;
    }
    leading
        .next()
        .map(|word| word.split('=').next().unwrap_or(word).to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::{CancelClaims, StatementCache, alter_session_setting};
    use std::sync::Arc;
    use trixdb_sql::EngineExt as _;
    #[allow(unused_imports)]
    #[test]
    fn statement_cache_is_bounded_by_bytes_as_well_as_entries() {
        let engine = trixdb_sql::Engine::in_memory().unwrap();
        let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
        let budget = 16 * 1024 * 1024;
        let mut cache = StatementCache::new(1024, budget);
        let padding = "x".repeat(200_000);
        for n in 0..16 {
            let sql = format!("SELECT {n}, '{padding}' FROM DUAL");
            cache.prepare(&mut session, &sql).unwrap();
        }
        assert!(cache.len() < 16);
        assert!(cache.bytes <= budget);
    }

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
        let first = claims.begin(None);
        let token = first.token();
        claims.cancel_active();
        assert!(token.is_cancelled());
        let mut second = claims.begin(None);
        assert!(!second.token().is_cancelled());
        first.cancel();
        assert!(!second.token().is_cancelled());
        second.finish();
        let _ = StatementCache::new(2, 4096).len();
    }

    #[test]
    fn the_statement_cache_is_bounded_by_bytes() {
        let engine = trixdb_sql::Engine::in_memory().unwrap();
        let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
        let one = session.prepare("SELECT 1 FROM dual").unwrap();
        let cost = "SELECT 1 FROM dual".len() + one.retained_bytes();

        let mut cache = StatementCache::new(16, cost);
        cache.prepare(&mut session, "SELECT 1 FROM dual").unwrap();
        cache.prepare(&mut session, "SELECT 2 FROM dual").unwrap();
        assert_eq!(cache.len(), 1, "the second entry evicted the first");
        let long = format!("SELECT '{}' FROM dual", "x".repeat(4096));
        cache.prepare(&mut session, &long).unwrap();
        assert_eq!(cache.len(), 1, "an oversized statement is not cached");
    }
}
