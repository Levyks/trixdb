//! One MySQL connection: authentication, then statements run on a session of
//! the shared engine.
//!
//! Each connection owns its session, prepared-statement registry and
//! cancellation generation. Synchronous engine calls run on blocking workers
//! behind a listener-wide concurrency limiter; the session mutex is never held
//! across a socket await (G20.A). Result streaming uses an explicit credit
//! protocol: at most one queued and one writing batch, plus one separately
//! capped oversized row (G20.B).

#![allow(clippy::result_large_err)]
#[allow(unused_imports)]
use std::collections::HashMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::protocol::{CapabilityFlags, Column, ErrorKind, OkResponse, StatusFlags};
use futures_util::io::AsyncWrite;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use trixdb_core::cancel::{Cancel, CancelSignal};
use trixdb_core::stage::{self, Stage};
use trixdb_core::{DbError, Fault, FaultContext, Phase};
use trixdb_engine::cursor::FetchLimits;
use trixdb_engine::mysql_values::Diagnostics;
use trixdb_engine::result::{CallResult, Execution, MutationResult, Outcome, SessionStatus};
use trixdb_sql::{Engine, Prepared, Session, SessionConfig};

use crate::convert::{Cell, ResultMode, RowEncoder, param_value, wire_error, wire_fault};
use crate::wire::{InitWriter, QueryResultWriter, StatementMetaWriter};

/// The cells of some rows and the bytes they point into.
type CellBatch = (Vec<Cell>, Vec<u8>);

const MYSQL_NATIVE_PASSWORD: &str = "mysql_native_password";
/// Maximum pending result batches per connection: one queued and one being
/// written to the socket (G20.B).
const STREAM_MAX_PENDING_BATCHES: usize = 2;
/// The bounded channel holds one queued batch; the second credit is the batch
/// currently being written by the connection task.
const STREAM_CHANNEL_CAPACITY: usize = 1;

/// Engine state for one MySQL client connection.
pub struct TrixdbShim {
    engine: Engine,
    options: Arc<crate::MysqlOptions>,
    accounting: Arc<crate::WorkerAccounting>,
    limiter: Option<Arc<Semaphore>>,
    connection_id: u32,
    salt: [u8; 20],
    authenticated: Mutex<Option<trixdb_sql::AuthenticatedIdentity>>,
    session: Option<Arc<Mutex<Session>>>,
    claims: Arc<CancelClaims>,
    /// Statement text kept beside each handle so a catalog change can
    /// prepare it again.
    prepared: HashMap<u32, (Arc<str>, Prepared)>,
    /// What `prepared` retains, held under `max_statement_bytes` (G05.C).
    /// Handles are held by the client, so a statement over the ceiling is
    /// refused, not evicted.
    prepared_bytes: usize,
    next_statement: u32,
    /// Ends the listener's handshake deadline.
    established: Arc<AtomicBool>,
    /// `CLIENT_FOUND_ROWS`: report matched rather than changed rows.
    found_rows: bool,
    /// What the client named in its handshake.
    collation: Option<trixdb_core::CollationId>,
    /// Status after the last statement, for the replies that run none.
    last_status: SessionStatus,
}

impl Drop for TrixdbShim {
    fn drop(&mut self) {
        // Disconnect, timeout or task abort: cancel the claimed generation.
        // A stale claim cannot touch a future statement (see `claim_generation`).
        self.claims.cancel_active();
    }
}

/// Cancellation claim bookkeeping per connection (G20.B/C).
#[derive(Default)]
pub(crate) struct CancelClaims {
    next_generation: AtomicU64,
    active: Mutex<Option<ActiveClaim>>,
    /// Set once the client's read side closed; later claims start cancelled.
    disconnected: AtomicBool,
}

struct ActiveClaim {
    generation: u64,
    signal: CancelSignal,
}

/// Cancellation view shared with one blocking worker or streaming task. A
/// stale token cancels only its own claimed generation, never a newer claim.
#[derive(Clone)]
struct ClaimToken {
    claims: Arc<CancelClaims>,
    generation: u64,
    request: Cancel,
    signal: CancelSignal,
}

impl ClaimToken {
    fn is_cancelled(&self) -> bool {
        self.request.is_cancelled()
    }

    fn cancel(&self) {
        self.signal.cancel();
        self.claims.cancel_generation(self.generation);
    }
}

/// Guard for one admitted statement or stream. Dropping it before `finish`
/// cancels that generation; dropping it always releases only its own claim.
struct Claim {
    claims: Arc<CancelClaims>,
    generation: u64,
    request: Cancel,
    signal: CancelSignal,
    done: bool,
}

impl Claim {
    fn token(&self) -> ClaimToken {
        ClaimToken {
            claims: Arc::clone(&self.claims),
            generation: self.generation,
            request: self.request.clone(),
            signal: self.signal.clone(),
        }
    }

    fn cancel(&self) {
        self.signal.cancel();
        self.claims.cancel_generation(self.generation);
    }

    fn finish(&mut self) {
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

impl CancelClaims {
    fn begin(self: &Arc<Self>) -> Claim {
        let generation = self
            .next_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let mut active = lock(&self.active);
        // Read under the lock `disconnect` takes, so no claim slips between.
        let (request, signal) = Cancel::new();
        if self.disconnected.load(Ordering::Acquire) {
            signal.cancel();
        }
        if let Some(old) = active.take() {
            old.signal.cancel();
        }
        *active = Some(ActiveClaim {
            generation,
            signal: signal.clone(),
        });
        Claim {
            claims: Arc::clone(self),
            generation,
            request,
            signal,
            done: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    /// The client is gone: cancel what is running and anything claimed later.
    pub(crate) fn disconnect(&self) {
        self.disconnected.store(true, Ordering::Release);
        self.cancel_active();
    }

    fn cancel_generation(&self, generation: u64) {
        let active = lock(&self.active);
        if let Some(claim) = active.as_ref()
            && claim.generation == generation
        {
            claim.signal.cancel();
        }
    }

    fn cancel_active(&self) {
        let active = lock(&self.active);
        if let Some(claim) = active.as_ref() {
            claim.signal.cancel();
        }
    }

    fn release(&self, generation: u64) {
        let mut active = lock(&self.active);
        if active
            .as_ref()
            .is_some_and(|claim| claim.generation == generation)
        {
            *active = None;
        }
    }
}

/// Explicit credit gate for the streaming worker. `available` starts at
/// `STREAM_MAX_PENDING_BATCHES`; the consumer releases a credit only after the
/// complete batch has been written (`end_row` completed), so the worker never
/// has more than one queued and one writing batch in flight.
struct CreditGate {
    state: Mutex<CreditState>,
    ready: Condvar,
}

struct CreditState {
    available: usize,
    max: usize,
    closed: bool,
}

impl CreditGate {
    fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(CreditState {
                available: max,
                max,
                closed: false,
            }),
            ready: Condvar::new(),
        })
    }

    fn take(&self, token: &ClaimToken) -> bool {
        let mut state = lock(&self.state);
        loop {
            if token.is_cancelled() || state.closed {
                return false;
            }
            if state.available > 0 {
                state.available -= 1;
                return true;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn release(&self) {
        let mut state = lock(&self.state);
        if !state.closed && state.available < state.max {
            state.available += 1;
        }
        self.ready.notify_one();
    }

    fn close(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        self.ready.notify_all();
    }

    #[cfg(test)]
    fn available(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.available, state.max)
    }
}

struct CreditConsumer(Arc<CreditGate>);

impl CreditConsumer {
    fn release(&self) {
        self.0.release();
    }
}

impl Drop for CreditConsumer {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Explicit streaming events: a closed channel without [`StreamEvent::Eof`]
/// indicates a worker panic or abnormal termination and NEVER terminates the
/// wire result as a successful EOF (G20.B).
enum StreamEvent {
    /// The cells of whole rows, row after row, each row one cell per column,
    /// and the bytes their spans point into.
    Batch {
        cells: Vec<crate::convert::Cell>,
        arena: Vec<u8>,
    },
    Eof,
    Failed(DbError),
}

/// RAII guard decrementing `active_workers` even on panic. The permission is
/// held for the whole blocking execution so listener worker concurrency is
/// bounded and shutdown settlement sees queued tasks as well as running ones.
struct ActiveWorkerGuard {
    accounting: Arc<crate::WorkerAccounting>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl ActiveWorkerGuard {
    /// Count a worker as soon as it is queued, before it waits for a permit.
    fn pending(accounting: &Arc<crate::WorkerAccounting>) -> Self {
        accounting.active_workers.fetch_add(1, Ordering::AcqRel);
        Self {
            accounting: Arc::clone(accounting),
            _permit: None,
        }
    }

    fn attach(&mut self, permit: Option<OwnedSemaphorePermit>) {
        self._permit = permit;
    }
}

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.accounting
            .active_workers
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// What running one statement produced, ready to be written.
enum Reply {
    Point {
        columns: Vec<Column>,
        batch: Result<Option<CellBatch>, DbError>,
        claim: Claim,
        status: SessionStatus,
        diagnostics: Arc<Diagnostics>,
    },
    Rows {
        columns: Vec<Column>,
        rx: mpsc::Receiver<StreamEvent>,
        claim: Claim,
        credits: CreditConsumer,
        /// Sent with the result terminator.
        status: SessionStatus,
        diagnostics: Arc<Diagnostics>,
    },
    Ok(OkResponse),
    /// The result sets of a call, then how it ended.
    Many {
        sets: Vec<ResultSet>,
        end: Result<OkResponse, Fault>,
        status: SessionStatus,
    },
}

struct ResultSet {
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
}

struct Executed {
    point: Option<PointBatch>,
    outcome: Outcome,
    status: SessionStatus,
    /// The character set results are sent in.
    results: Option<trixdb_core::CharsetId>,
    /// Conditions are still added while the rows are read.
    diagnostics: Arc<Diagnostics>,
    /// The failure of a call that had sent result sets before it.
    failure: Option<Fault>,
    /// The client gave its connection up with the transaction.
    release: bool,
}

struct PointBatch {
    columns: Vec<Column>,
    batch: Result<Option<CellBatch>, DbError>,
}

#[derive(Clone, Copy)]
struct RowLimits {
    fetch_rows: usize,
    max_batch_bytes: usize,
    max_single_row_bytes: usize,
    max_packet_bytes: usize,
}

impl RowLimits {
    fn new(options: &crate::MysqlOptions) -> Self {
        Self {
            fetch_rows: options.fetch_rows,
            max_batch_bytes: options.max_batch_bytes,
            max_single_row_bytes: options.max_single_row_bytes,
            max_packet_bytes: options.max_packet_bytes,
        }
    }

    fn fetch(self) -> FetchLimits {
        let rows = std::num::NonZeroUsize::new(self.fetch_rows.max(1)).expect("nonzero fetch rows");
        let mut limits = FetchLimits::new(rows, self.max_batch_bytes.max(1024));
        limits.hard_value_cap_bytes = self
            .max_single_row_bytes
            .clamp(1, self.max_packet_bytes.max(1));
        limits
    }
}

/// Drain an already materialized point result on the execution worker. Errors
/// are retained until after the result metadata has been sent.
fn prefetch_point(mut executed: Executed, bounds: RowLimits, mode: ResultMode) -> Executed {
    let Outcome::Rows(cursor) = &mut executed.outcome else {
        return executed;
    };
    if !cursor.is_point() {
        return executed;
    }
    let Ok(encoder) = RowEncoder::new(cursor.schema()) else {
        return executed; // The normal path reports descriptor errors.
    };
    let encoder = encoder.with_results(executed.results);
    let columns = encoder.columns().to_vec();
    let mut cells = Vec::new();
    let mut arena = Vec::new();
    let packet_limit = bounds.max_packet_bytes.max(1);
    let batch = cursor
        .fetch_bounded_with(bounds.fetch(), |values| {
            encoder.encode_row_ref(values, &mut arena, &mut cells)?;
            let bytes = encoder.wire_row_bytes(&cells, &arena, mode);
            if bytes > packet_limit {
                return Err(DbError::ResourceExceeded(format!(
                    "result row of {bytes} bytes exceeds MySQL packet limit {packet_limit}"
                )));
            }
            Ok(())
        })
        .map(|fetched| (fetched.rows != 0).then_some((cells, arena)));
    executed.point = Some(PointBatch { columns, batch });
    executed
}

/// Keep the result sets a call sent before it failed: the client has to see
/// them before the error.
fn executed(session: &mut Session, ran: Result<Execution, DbError>) -> Result<Executed, DbError> {
    let language = session.config();
    let results = language.variables.settings().results;
    let diagnostics = Arc::clone(&language.diagnostics);
    match ran {
        Ok(execution) => Ok(Executed {
            point: None,
            outcome: execution.outcome,
            status: execution.status,
            results,
            diagnostics,
            failure: None,
            release: session.release_requested(),
        }),
        Err(error) => {
            let sent = session.take_partial_results();
            if sent.is_empty() {
                return Err(error);
            }
            let context = session.last_fault_context();
            Ok(Executed {
                point: None,
                outcome: Outcome::Call(CallResult {
                    results: sent,
                    affected: 0,
                    binds: Vec::new(),
                }),
                status: session.session_status(),
                results,
                diagnostics,
                failure: Some(Fault::new(error, context)),
                release: false,
            })
        }
    }
}

/// Encode the collected result sets of a call.
fn encode_sets(
    call: CallResult,
    mode: ResultMode,
    max_packet: usize,
    results: Option<trixdb_core::CharsetId>,
) -> Result<Vec<ResultSet>, DbError> {
    let mut sets = Vec::with_capacity(call.results.len());
    for cursor in call.results {
        let encoder = RowEncoder::new(cursor.schema())?.with_results(results);
        let mut rows = Vec::new();
        for mut row in cursor.into_rows()? {
            let cells = encoder.encode_row(&mut row.values)?;
            let bytes = encoder.wire_row_bytes(&cells, &[], mode);
            if bytes > max_packet {
                return Err(DbError::ResourceExceeded(format!(
                    "result row of {bytes} bytes exceeds MySQL packet limit {max_packet}"
                )));
            }
            rows.push(cells);
        }
        sets.push(ResultSet {
            columns: encoder.columns().to_vec(),
            rows,
        });
    }
    Ok(sets)
}

impl TrixdbShim {
    pub(crate) fn new(
        engine: Engine,
        options: Arc<crate::MysqlOptions>,
        accounting: Arc<crate::WorkerAccounting>,
        limiter: Option<Arc<Semaphore>>,
        connection_id: u32,
    ) -> Self {
        let mut salt = [0u8; 20];
        rand::fill(&mut salt);
        // The protocol cannot carry a NUL (or `$`) in the scramble.
        for byte in &mut salt {
            *byte = 33 + *byte % 94;
            if *byte == b'$' {
                *byte = b'%';
            }
        }
        Self {
            engine,
            options,
            accounting,
            limiter,
            connection_id,
            salt,
            authenticated: Mutex::new(None),
            session: None,
            claims: Arc::new(CancelClaims::default()),
            prepared: HashMap::new(),
            prepared_bytes: 0,
            next_statement: 0,
            established: Arc::default(),
            found_rows: false,
            collation: None,
            last_status: SessionStatus {
                in_transaction: false,
                autocommit: true,
                warning_count: 0,
            },
        }
    }

    pub(crate) fn claims(&self) -> Arc<CancelClaims> {
        Arc::clone(&self.claims)
    }

    pub(crate) fn established(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.established)
    }

    /// The session of this connection, opened on first use from the verified
    /// identity proof captured during the handshake (G04).
    fn session(&mut self) -> Result<Arc<Mutex<Session>>, DbError> {
        if let Some(session) = &self.session {
            return Ok(Arc::clone(session));
        }
        let identity = lock(&self.authenticated).clone().ok_or(DbError::Identity(
            trixdb_core::IdentityFault::Unauthenticated,
        ))?;
        // The initial database is applied by `on_init` through `USE`, which
        // validates it; a refused name never becomes the session's schema.
        let config = SessionConfig {
            strict_vendor: self.options.strict_vendor,
            ..SessionConfig::mysql()
        };
        // The identity the handshake verified, never a second lookup of the
        // user name: a catalog identity keeps its principal, a development
        // identity is refused once its name is a principal.
        let mut session = self.engine.open_session(identity, config)?;
        session.set_read_only(self.options.read_only);
        session.set_connection(u64::from(self.connection_id), self.collation);
        let session = Arc::new(Mutex::new(session));
        self.session = Some(Arc::clone(&session));
        Ok(session)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn statement_cost(text: &str, prepared: &Prepared) -> usize {
    text.len().saturating_add(prepared.retained_bytes())
}

fn status_flags(status: SessionStatus) -> StatusFlags {
    let mut flags = StatusFlags::empty();
    if status.in_transaction {
        flags |= StatusFlags::SERVER_STATUS_IN_TRANS;
    }
    if status.autocommit {
        flags |= StatusFlags::SERVER_STATUS_AUTOCOMMIT;
    }
    flags
}

/// Rows reported in the OK packet: changed rows, or matched rows for a client
/// that negotiated CLIENT_FOUND_ROWS. A statement that counts neither reports
/// its affected rows.
fn mutation_affected(mutation: &MutationResult, found_rows: bool) -> u64 {
    let counted = if found_rows {
        mutation.matched.or(mutation.changed)
    } else {
        mutation.changed.or(mutation.matched)
    };
    counted.unwrap_or(mutation.affected)
}

fn warning_count(status: SessionStatus) -> u16 {
    status.warning_count.min(u16::MAX as u32) as u16
}

/// Build the OK packet from the execution's own status: transaction flag and
/// autocommit are reported independently, warnings come from the session status,
/// and a generated id is the mutation's generated id (G20.C).
fn ok_response(
    status: SessionStatus,
    mutation: Option<&MutationResult>,
    found_rows: bool,
) -> OkResponse {
    let affected_rows = mutation.map_or(0, |m| mutation_affected(m, found_rows));
    let last_insert_id = mutation
        .and_then(|m| m.generated_id.or(m.supplied_id))
        .unwrap_or(0);
    let mut info = String::new();
    if let Some(mutation) = mutation {
        if let Some(matched) = mutation.matched {
            info.push_str(&format!("Rows matched: {matched}  "));
        }
        if let Some(changed) = mutation.changed {
            info.push_str(&format!("Changed: {changed}  "));
        }
    }
    if status.warning_count > 0 {
        info.push_str(&format!("Warnings: {}", status.warning_count));
    }
    OkResponse {
        affected_rows,
        last_insert_id,
        status_flags: status_flags(status),
        warnings: warning_count(status),
        info: info.trim_end().to_string(),
    }
}

async fn acquire_permit(
    limiter: &Option<Arc<Semaphore>>,
) -> Result<Option<OwnedSemaphorePermit>, Fault> {
    match limiter {
        Some(semaphore) => Arc::clone(semaphore)
            .acquire_owned()
            .await
            .map(Some)
            .map_err(|_| unlocated(DbError::Internal("mysql worker limiter closed".into()))),
        None => Ok(None),
    }
}

/// Whether `sql` is COMMIT, ROLLBACK or an autocommit change.
fn settles_transaction(sql: &str) -> bool {
    let mut words = trixdb_core::sqltext::skip_leading_comments(sql)
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty());
    match words.next() {
        Some(word) if word.eq_ignore_ascii_case("COMMIT") => true,
        Some(word) if word.eq_ignore_ascii_case("ROLLBACK") => true,
        Some(word) if word.eq_ignore_ascii_case("SET") => {
            let rest: Vec<_> = words.take(3).collect();
            // `SET [SESSION | @@[session.]] autocommit = ...` alone: a later
            // assignment in the same statement may not skip the bound.
            !sql.contains(',')
                && rest
                    .iter()
                    .any(|word| word.eq_ignore_ascii_case("AUTOCOMMIT"))
        }
        _ => false,
    }
}

/// Execute a prepared handle, preparing its text again once when only the
/// catalog moved since it was compiled, as MySQL does. The stale check runs
/// before any effect. A changed session context is still reported: preparing
/// again could resolve names in another database.
fn execute_current(
    session: &mut Session,
    sql: &str,
    prepared: &Prepared,
    binds: &[trixdb_core::Value],
) -> Result<(trixdb_engine::result::Execution, Option<Prepared>), DbError> {
    match session.execute_prepared(prepared, binds) {
        Err(DbError::StaleStatement(trixdb_core::StaleReason::CatalogChanged { .. })) => {
            let refreshed = session.prepare(sql)?;
            let execution = session.execute_prepared(&refreshed, binds)?;
            Ok((execution, Some(refreshed)))
        }
        other => other.map(|execution| (execution, None)),
    }
}

/// Run one synchronous engine closure on a blocking worker with a bounded
/// concurrency permit and settlement guard. The session mutex is locked only
/// inside the worker and dropped before the returned value crosses back.
async fn run_worker<T: Send + 'static>(
    limiter: &Option<Arc<Semaphore>>,
    accounting: &Arc<crate::WorkerAccounting>,
    token: &ClaimToken,
    session: Arc<Mutex<Session>>,
    work: impl FnOnce(&mut Session) -> Result<T, DbError> + Send + 'static,
) -> Result<T, Fault> {
    let mut guard = ActiveWorkerGuard::pending(accounting);
    if token.is_cancelled() {
        return Err(unlocated(DbError::Cancelled));
    }
    let permit = acquire_permit(limiter).await?;
    guard.attach(permit);
    if token.is_cancelled() {
        return Err(unlocated(DbError::Cancelled));
    }
    let token = token.clone();
    tokio::task::spawn_blocking(move || {
        let _active = guard;
        let mut session = lock(&session);
        // Checked with the lock held: waiting for it can outlast a disconnect.
        if token.is_cancelled() {
            return Err(unlocated(DbError::Cancelled));
        }
        session
            .run_cancellable(&token.request, work)
            .map_err(|error| Fault::new(error, session.last_fault_context()))
    })
    .await
    .map_err(|e| unlocated(DbError::Internal(format!("worker join: {e}"))))?
}

fn unlocated(error: DbError) -> Fault {
    Fault::new(error, FaultContext::in_phase(Phase::Execute))
}

/// Convert an execution outcome into an OK reply or a credit-bounded stream.
/// Rows are encoded by the compiled [`RowEncoder`]; the blocking worker holds
/// the only cursor and sends owned batches, never borrowed storage pages.
#[allow(clippy::too_many_arguments)]
async fn stream_outcome(
    executed: Executed,
    fetch_rows: usize,
    max_batch_bytes: usize,
    max_single_row_bytes: usize,
    max_packet_bytes: usize,
    mode: ResultMode,
    accounting: Arc<crate::WorkerAccounting>,
    limiter: Option<Arc<Semaphore>>,
    token: ClaimToken,
    mut claim: Claim,
    found_rows: bool,
) -> Result<Reply, Fault> {
    let Executed {
        point,
        outcome,
        status,
        results,
        diagnostics,
        failure,
        release: _,
    } = executed;
    if let Some(PointBatch { columns, batch }) = point {
        if let Outcome::Rows(cursor) = outcome {
            let _ = cursor.close();
        }
        if token.is_cancelled() {
            claim.finish();
            return Err(unlocated(DbError::Cancelled));
        }
        return Ok(Reply::Point {
            columns,
            batch,
            claim,
            status,
            diagnostics,
        });
    }
    match outcome {
        Outcome::Rows(mut cursor) => {
            let schema = cursor.schema().to_vec();
            let encoder = match RowEncoder::new(&schema) {
                Ok(encoder) => encoder.with_results(results),
                Err(error) => {
                    claim.finish();
                    let _ = cursor.close();
                    return Err(Fault::new(error, FaultContext::in_phase(Phase::Fetch)));
                }
            };
            let columns = encoder.columns().to_vec();
            let mut guard = ActiveWorkerGuard::pending(&accounting);
            if token.is_cancelled() {
                claim.finish();
                let _ = cursor.close();
                return Err(unlocated(DbError::Cancelled));
            }
            let permit = match acquire_permit(&limiter).await {
                Ok(permit) => permit,
                Err(fault) => {
                    claim.finish();
                    let _ = cursor.close();
                    return Err(fault);
                }
            };
            guard.attach(permit);
            if token.is_cancelled() {
                claim.finish();
                let _ = cursor.close();
                return Err(unlocated(DbError::Cancelled));
            }
            let credits = CreditGate::new(STREAM_MAX_PENDING_BATCHES);
            let consumer = CreditConsumer(Arc::clone(&credits));
            let (tx, rx) = mpsc::channel::<StreamEvent>(STREAM_CHANNEL_CAPACITY);
            let limits = RowLimits {
                fetch_rows,
                max_batch_bytes,
                max_single_row_bytes,
                max_packet_bytes,
            }
            .fetch();
            // The wire writer splits large logical packets and emits the
            // required empty terminator for exact multiples.
            let max_packet_bytes = max_packet_bytes.max(1);
            let worker_token = token;
            tokio::task::spawn_blocking(move || {
                let _active = guard;
                let worker_token_for_panic = worker_token.clone();
                let run = catch_unwind(AssertUnwindSafe(|| {
                    loop {
                        if !credits.take(&worker_token) {
                            worker_token.cancel();
                            let _ = cursor.close();
                            return;
                        }
                        // Rows are encoded as the cursor yields them, read in
                        // place from its row buffer (which keeps its text for
                        // the next row), into one cell vector and byte arena
                        // per batch.
                        let mut encoded = Vec::new();
                        let mut arena = Vec::new();
                        let fetched = cursor.fetch_bounded_with(limits, |values| {
                            let _encoding = stage::enter(Stage::ClientEncoding);
                            let start = encoded.len();
                            encoder.encode_row_ref(values, &mut arena, &mut encoded)?;
                            let bytes = encoder.wire_row_bytes(&encoded[start..], &arena, mode);
                            if bytes > max_packet_bytes {
                                return Err(DbError::ResourceExceeded(format!(
                                    "result row of {bytes} bytes exceeds MySQL packet limit {max_packet_bytes}"
                                )));
                            }
                            Ok(())
                        });
                        match fetched {
                            Ok(fetched) => {
                                let eof = fetched.eof;
                                if fetched.rows == 0 {
                                    // Nothing was queued for the consumer to
                                    // acknowledge.
                                    credits.release();
                                } else {
                                    if tx
                                        .blocking_send(StreamEvent::Batch {
                                            cells: encoded,
                                            arena,
                                        })
                                        .is_err()
                                    {
                                        accounting.cancelled.fetch_add(1, Ordering::AcqRel);
                                        worker_token.cancel();
                                        let _ = cursor.close();
                                        return;
                                    }
                                }
                                if eof {
                                    let _ = tx.blocking_send(StreamEvent::Eof);
                                    let _ = cursor.close();
                                    return;
                                }
                            }
                            Err(error) => {
                                let _ = tx.blocking_send(StreamEvent::Failed(error));
                                let _ = cursor.close();
                                return;
                            }
                        }
                    }
                }));
                if run.is_err() {
                    worker_token_for_panic.cancel();
                    let _ = tx.blocking_send(StreamEvent::Failed(DbError::Internal(
                        "mysql streaming worker panicked".into(),
                    )));
                }
            });
            Ok(Reply::Rows {
                columns,
                rx,
                claim,
                credits: consumer,
                status,
                diagnostics,
            })
        }
        Outcome::Mutation(mutation) => {
            let ok = ok_response(status, Some(&mutation), found_rows);
            claim.finish();
            Ok(Reply::Ok(ok))
        }
        Outcome::Call(call) => {
            let affected = call.affected;
            let sets = encode_sets(call, mode, max_packet_bytes, results);
            claim.finish();
            Ok(Reply::Many {
                sets: sets
                    .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Fetch)))?,
                end: match failure {
                    Some(fault) => Err(fault),
                    None => Ok(OkResponse {
                        affected_rows: affected,
                        ..ok_response(status, None, found_rows)
                    }),
                },
                status,
            })
        }
        Outcome::Command | Outcome::Plsql(_) => {
            let ok = ok_response(status, None, found_rows);
            claim.finish();
            Ok(Reply::Ok(ok))
        }
    }
}

async fn send<W: AsyncWrite + Send + Unpin>(
    results: QueryResultWriter<'_, W>,
    reply: Result<Reply, Fault>,
) -> io::Result<()> {
    match reply {
        Ok(Reply::Ok(ok)) => results.completed(ok).await,
        Ok(Reply::Many { sets, end, status }) => {
            let mut results = results;
            for set in &sets {
                let mut writer = results
                    .start_with_status(&set.columns, status_flags(status), warning_count(status))
                    .await?;
                for row in &set.rows {
                    for cell in row {
                        writer.write_col(cell)?;
                    }
                    writer.end_row().await?;
                }
                results = writer
                    .finish_one_with(status_flags(status), warning_count(status))
                    .await?;
            }
            match end {
                Ok(ok) => results.completed(ok).await,
                Err(fault) => {
                    let (kind, text) = wire_fault(&fault);
                    results.error(kind, &text).await
                }
            }
        }
        Ok(Reply::Point {
            columns,
            batch,
            mut claim,
            status,
            diagnostics,
        }) => {
            let mut writer = match results
                .start_with_status(&columns, status_flags(status), warning_count(status))
                .await
            {
                Ok(writer) => writer,
                Err(error) => {
                    claim.cancel();
                    return Err(error);
                }
            };
            match batch {
                Ok(Some((cells, arena))) => {
                    for cell in &cells {
                        if let Err(error) = writer.write_col(crate::convert::WireCell {
                            cell,
                            arena: &arena,
                        }) {
                            claim.cancel();
                            return Err(error);
                        }
                    }
                    if let Err(error) = writer.end_row().await {
                        claim.cancel();
                        return Err(error);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    claim.finish();
                    let (kind, text) = wire_error(&error, trixdb_core::Phase::Fetch);
                    return writer.finish_error(kind, &text).await;
                }
            }
            claim.finish();
            writer
                .finish_with(
                    status_flags(status),
                    u16::try_from(diagnostics.total()).unwrap_or(u16::MAX),
                )
                .await
        }
        Ok(Reply::Rows {
            columns,
            mut rx,
            mut claim,
            credits,
            status,
            diagnostics,
        }) => {
            let mut writer = match results
                .start_with_status(&columns, status_flags(status), warning_count(status))
                .await
            {
                Ok(writer) => writer,
                Err(error) => {
                    claim.cancel();
                    return Err(error);
                }
            };
            let mut saw_eof = false;
            while let Some(event) = rx.recv().await {
                match event {
                    StreamEvent::Batch { cells, arena } => {
                        let _sink = stage::enter(Stage::Sink);
                        let width = columns.len().max(1);
                        for (index, cell) in cells.iter().enumerate() {
                            let cell = crate::convert::WireCell {
                                cell,
                                arena: &arena,
                            };
                            if let Err(error) = writer.write_col(cell) {
                                claim.cancel();
                                return Err(error);
                            }
                            if (index + 1) % width == 0
                                && let Err(io_err) = writer.end_row().await
                            {
                                claim.cancel();
                                return Err(io_err);
                            }
                        }
                        // The complete batch is on the socket: replenish one credit.
                        credits.release();
                    }
                    StreamEvent::Eof => {
                        saw_eof = true;
                        claim.finish();
                        break;
                    }
                    StreamEvent::Failed(error) => {
                        claim.finish();
                        let (kind, text) = wire_error(&error, trixdb_core::Phase::Fetch);
                        return writer.finish_error(kind, &text).await;
                    }
                }
            }
            if !saw_eof {
                // Sender closed without explicit Eof (worker crashed or aborted):
                // NEVER finish cleanly on a truncated result set (G20.B).
                claim.cancel();
                return writer
                    .finish_error(
                        ErrorKind::ER_UNKNOWN_ERROR,
                        b"query stream terminated before EOF",
                    )
                    .await;
            }
            writer
                .finish_with(
                    status_flags(status),
                    u16::try_from(diagnostics.total()).unwrap_or(u16::MAX),
                )
                .await
        }
        Err(fault) => {
            let (kind, text) = wire_fault(&fault);
            results.error(kind, &text).await
        }
    }
}

impl TrixdbShim {
    async fn authenticate(
        &self,
        auth_plugin: &str,
        username: &[u8],
        salt: &[u8],
        auth_data: &[u8],
    ) -> bool {
        if auth_plugin != MYSQL_NATIVE_PASSWORD {
            return false;
        }
        let Ok(user) = std::str::from_utf8(username) else {
            return false;
        };
        let key = trixdb_sql::fold_unquoted(user, trixdb_core::Dialect::Oracle);
        // One consistent read of the principal and its verifiers; only a
        // successful verification against it yields the identity.
        let identity = match self.engine.login_ticket(&key) {
            // A proven password without `CREATE SESSION` is still refused
            // here, not at the first command.
            Ok(Some(ticket)) => ticket
                .verify_mysql_native(salt, auth_data)
                .and_then(|lease| self.engine.check_lease(&lease).map(|()| lease))
                .ok()
                .map(trixdb_sql::AuthenticatedIdentity::Catalog),
            Ok(None) => match &self.options.auth {
                trixdb_sql::ListenerAuth::CatalogOnly => None,
                trixdb_sql::ListenerAuth::DevelopmentLoopback(dev) => {
                    dev.verify_mysql_native(salt, auth_data).then_some(
                        trixdb_sql::AuthenticatedIdentity::DevelopmentLoopback { user: key },
                    )
                }
            },
            Err(error) => {
                tracing::warn!(user = %key, %error, "failed to read login ticket");
                None
            }
        };
        let accepted = identity.is_some();
        *lock(&self.authenticated) = identity;
        self.established.store(accepted, Ordering::Release);
        accepted
    }

    fn on_handshake(&mut self, capabilities: CapabilityFlags, collation: u16) {
        self.collation = trixdb_core::CollationId::from_id(collation);
        self.found_rows = capabilities.contains(CapabilityFlags::CLIENT_FOUND_ROWS);
    }

    async fn on_prepare<'a, W: AsyncWrite + Send + Unpin>(
        &'a mut self,
        query: &'a str,
        info: StatementMetaWriter<'a, W>,
    ) -> io::Result<()> {
        if self.prepared.len() >= self.options.max_statements_per_conn {
            return info
                .error(
                    ErrorKind::ER_MAX_PREPARED_STMT_COUNT_REACHED,
                    b"Can't create more than max_prepared_stmt_count statements",
                )
                .await;
        }
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => {
                let (kind, text) = wire_error(&error, trixdb_core::Phase::Prepare);
                return info.error(kind, &text).await;
            }
        };
        let mut claim = self.claims.begin();
        let token = claim.token();
        let limiter = self.limiter.clone();
        let accounting = Arc::clone(&self.accounting);
        // The original text is needed for a stale-handle reprepare. Share it
        // across executions instead of allocating a copy for every command.
        let text: Arc<str> = Arc::from(query);
        let sql = Arc::clone(&text);
        let prepared = run_worker(&limiter, &accounting, &token, session, move |s| {
            s.prepare(&sql)
        })
        .await;
        claim.finish();
        match prepared {
            Ok(prepared) => {
                let description = prepared.describe();
                let schema: Vec<trixdb_core::ColumnMeta> =
                    description.columns.iter().map(|c| c.meta.clone()).collect();
                let encoded = match RowEncoder::new(&schema) {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        let (kind, text) = wire_error(&error, trixdb_core::Phase::Prepare);
                        return info.error(kind, &text).await;
                    }
                };
                let columns: Vec<Column> = encoded.columns().to_vec();
                let params: Vec<Column> =
                    description
                        .parameters
                        .iter()
                        .map(|p| match &p.data_type {
                            Some(data_type) => crate::convert::column(
                                &trixdb_core::ColumnMeta::new("?", data_type.clone(), true),
                            ),
                            None => crate::convert::column(&trixdb_core::ColumnMeta::new(
                                "?",
                                trixdb_core::DataType::Varchar { max_len: None },
                                true,
                            )),
                        })
                        .collect();
                let cost = statement_cost(&text, &prepared);
                if self.prepared_bytes.saturating_add(cost) > self.options.max_statement_bytes {
                    return info
                        .error(
                            ErrorKind::ER_OUT_OF_RESOURCES,
                            b"Prepared statements of this connection exceed their memory budget",
                        )
                        .await;
                }
                self.next_statement = self.next_statement.wrapping_add(1).max(1);
                let id = self.next_statement;
                self.prepared_bytes += cost;
                if let Some((text, previous)) = self.prepared.insert(id, (text, prepared)) {
                    self.prepared_bytes -= statement_cost(&text, &previous);
                }
                info.reply(id, &params, &columns).await
            }
            Err(fault) => {
                let (kind, text) = wire_fault(&fault);
                info.error(kind, &text).await
            }
        }
    }

    async fn on_execute<'a, W: AsyncWrite + Send + Unpin>(
        &'a mut self,
        id: u32,
        binds: Result<Vec<trixdb_core::Value>, DbError>,
        results: QueryResultWriter<'a, W>,
    ) -> io::Result<()> {
        let Some((sql, prepared)) = self.prepared.get(&id).cloned() else {
            return results
                .error(
                    ErrorKind::ER_UNKNOWN_STMT_HANDLER,
                    b"Unknown prepared statement handler",
                )
                .await;
        };
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => return send(results, Err(unlocated(error))).await,
        };
        let mut claim = self.claims.begin();
        let token = claim.token();
        let limiter = self.limiter.clone();
        let accounting = Arc::clone(&self.accounting);
        let reply = match binds {
            Err(error) => {
                claim.finish();
                Err(unlocated(error))
            }
            Ok(binds) => {
                let bounds = RowLimits::new(&self.options);
                let executed = run_worker(&limiter, &accounting, &token, session, move |s| {
                    let (execution, refreshed) = execute_current(s, &sql, &prepared, &binds)?;
                    Ok((
                        prefetch_point(executed(s, Ok(execution))?, bounds, ResultMode::Binary),
                        refreshed,
                    ))
                })
                .await;
                match executed {
                    Ok((executed, refreshed)) => {
                        if let Some(refreshed) = refreshed
                            && let Some(entry) = self.prepared.get_mut(&id)
                        {
                            let old_cost = statement_cost(&entry.0, &entry.1);
                            let new_cost = statement_cost(&entry.0, &refreshed);
                            let next_bytes = self
                                .prepared_bytes
                                .saturating_sub(old_cost)
                                .saturating_add(new_cost);
                            if next_bytes <= self.options.max_statement_bytes {
                                self.prepared_bytes = next_bytes;
                                entry.1 = refreshed;
                            }
                        }
                        self.last_status = executed.status;
                        let fetch_rows = self.options.fetch_rows;
                        let max_batch_bytes = self.options.max_batch_bytes;
                        let max_single_row_bytes = self.options.max_single_row_bytes;
                        let max_packet_bytes = self.options.max_packet_bytes;
                        stream_outcome(
                            executed,
                            fetch_rows,
                            max_batch_bytes,
                            max_single_row_bytes,
                            max_packet_bytes,
                            ResultMode::Binary,
                            accounting,
                            limiter,
                            token,
                            claim,
                            self.found_rows,
                        )
                        .await
                    }
                    Err(fault) => {
                        claim.finish();
                        Err(fault)
                    }
                }
            }
        };
        send(results, reply).await
    }

    fn on_close(&mut self, stmt: u32) {
        if let Some((text, prepared)) = self.prepared.remove(&stmt) {
            self.prepared_bytes = self
                .prepared_bytes
                .saturating_sub(statement_cost(&text, &prepared));
        }
    }

    async fn on_query<'a, W: AsyncWrite + Send + Unpin>(
        &'a mut self,
        query: &'a str,
        results: QueryResultWriter<'a, W>,
    ) -> io::Result<()> {
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => return send(results, Err(unlocated(error))).await,
        };
        let mut claim = self.claims.begin();
        let token = claim.token();
        // A statement that ends the transaction releases the row locks other
        // workers may be waiting on, so it never waits for a worker permit.
        let limiter = if settles_transaction(query) {
            None
        } else {
            self.limiter.clone()
        };
        let accounting = Arc::clone(&self.accounting);
        let sql = query.to_string();
        let bounds = RowLimits::new(&self.options);
        let executed = run_worker(&limiter, &accounting, &token, session, move |s| {
            let ran = s.execute(&sql, &[]);
            executed(s, ran).map(|result| prefetch_point(result, bounds, ResultMode::Text))
        })
        .await;
        let release = executed.as_ref().is_ok_and(|executed| executed.release);
        let reply = match executed {
            Ok(executed) => {
                self.last_status = executed.status;
                let fetch_rows = self.options.fetch_rows;
                let max_batch_bytes = self.options.max_batch_bytes;
                let max_single_row_bytes = self.options.max_single_row_bytes;
                let max_packet_bytes = self.options.max_packet_bytes;
                stream_outcome(
                    executed,
                    fetch_rows,
                    max_batch_bytes,
                    max_single_row_bytes,
                    max_packet_bytes,
                    ResultMode::Text,
                    accounting,
                    limiter,
                    token,
                    claim,
                    self.found_rows,
                )
                .await
            }
            Err(fault) => {
                claim.finish();
                Err(fault)
            }
        };
        send(results, reply).await?;
        if release {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the client released its connection",
            ));
        }
        Ok(())
    }

    async fn on_init<'a, W: AsyncWrite + Send + Unpin>(
        &'a mut self,
        database: &'a str,
        writer: InitWriter<'a, W>,
    ) -> io::Result<()> {
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => {
                let (kind, text) = wire_error(&error, trixdb_core::Phase::Execute);
                return writer.error(kind, &text).await;
            }
        };
        let mut claim = self.claims.begin();
        let token = claim.token();
        let limiter = self.limiter.clone();
        let accounting = Arc::clone(&self.accounting);
        let sql = format!("USE `{}`", database.replace('`', "``"));
        let switched = run_worker(&limiter, &accounting, &token, session, move |s| {
            s.execute(&sql, &[]).map(|execution| execution.status)
        })
        .await;
        claim.finish();
        match switched {
            Ok(status) => {
                self.last_status = status;
                writer
                    .ok_with(ok_response(status, None, self.found_rows))
                    .await
            }
            Err(fault) => {
                let (kind, text) = wire_fault(&fault);
                writer.error(kind, &text).await
            }
        }
    }

    /// Return the connection to a new session's state, except for its number,
    /// user and current database. Like MySQL, that is the server's character
    /// set and not the one the client named in its handshake.
    async fn on_reset<W: AsyncWrite + Send + Unpin>(
        &mut self,
        writer: InitWriter<'_, W>,
    ) -> io::Result<()> {
        self.prepared.clear();
        self.prepared_bytes = 0;
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => {
                let (kind, text) = wire_error(&error, trixdb_core::Phase::Execute);
                return writer.error(kind, &text).await;
            }
        };
        let mut claim = self.claims.begin();
        let token = claim.token();
        let limiter = self.limiter.clone();
        let accounting = Arc::clone(&self.accounting);
        let reset = run_worker(&limiter, &accounting, &token, session, move |s| {
            s.reset_connection()?;
            Ok(s.session_status())
        })
        .await;
        claim.finish();
        match reset {
            Ok(status) => {
                self.last_status = status;
                writer
                    .ok_with(ok_response(status, None, self.found_rows))
                    .await
            }
            Err(fault) => {
                let (kind, text) = wire_fault(&fault);
                writer.error(kind, &text).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The handshake (`authenticate`) and the lazy open (`session`) are the
    //! two real steps of a login; the races between them run through both.

    use sha1::{Digest, Sha1};
    use trixdb_sql::EngineExt as _;
    use trixdb_sql::{DevCredentials, ListenerAuth};

    use super::*;

    /// The client's `mysql_native_password` answer to `salt`.
    fn scramble(password: &str, salt: &[u8]) -> Vec<u8> {
        let stage1 = Sha1::digest(password.as_bytes());
        let mask = Sha1::new()
            .chain_update(salt)
            .chain_update(Sha1::digest(stage1))
            .finalize();
        stage1.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect()
    }

    fn shim(engine: &Engine, auth: ListenerAuth) -> TrixdbShim {
        let options = crate::MysqlOptions {
            auth,
            ..crate::MysqlOptions::default()
        };
        TrixdbShim::new(
            engine.clone(),
            Arc::new(options),
            Arc::new(crate::WorkerAccounting::default()),
            None,
            1,
        )
    }

    fn dev() -> ListenerAuth {
        ListenerAuth::DevelopmentLoopback(DevCredentials::new("dev-pw").unwrap())
    }

    fn login(shim: &TrixdbShim, user: &str, password: &str) -> bool {
        let salt = shim.salt;
        let answer = scramble(password, &salt);
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(TrixdbShim::authenticate(
                shim,
                MYSQL_NATIVE_PASSWORD,
                user.as_bytes(),
                &salt,
                &answer,
            ))
    }

    fn admin(engine: &Engine, sql: &str) {
        engine
            .session(SessionConfig::oracle())
            .execute(sql, &[])
            .unwrap();
    }

    fn engine_with_alice() -> Engine {
        let engine = Engine::in_memory().unwrap();
        admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
        admin(&engine, "GRANT CREATE SESSION TO alice");
        engine
    }

    fn runs(shim: &mut TrixdbShim, sql: &str) -> bool {
        let session = shim.session().unwrap();
        lock(&session).execute(sql, &[]).is_ok()
    }

    #[test]
    fn point_prefetch_preserves_empty_results_limits_and_stream_fallback() {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::mysql());
        session
            .execute(
                "CREATE TABLE p (id INT PRIMARY KEY, body VARCHAR(2000))",
                &[],
            )
            .unwrap();
        session
            .execute("INSERT INTO p VALUES (1, 'hello'), (2, 'world')", &[])
            .unwrap();
        let options = crate::MysqlOptions::default();
        let bounds = RowLimits::new(&options);
        let result = session.execute("SELECT id, body FROM p WHERE id = 1", &[]);
        let result = executed(&mut session, result).unwrap();
        let result = prefetch_point(result, bounds, ResultMode::Text);
        let point = result.point.expect("key lookup must use a point cursor");
        assert_eq!(point.columns.len(), 2);
        assert_eq!(point.batch.unwrap().unwrap().0.len(), 2);

        let result = session.execute("SELECT id, body FROM p WHERE id = 9", &[]);
        let result = executed(&mut session, result).unwrap();
        let point = prefetch_point(result, bounds, ResultMode::Binary)
            .point
            .unwrap();
        assert_eq!(point.columns.len(), 2);
        assert!(point.batch.unwrap().is_none());

        let result = session.execute("SELECT id, body FROM p WHERE id = 1", &[]);
        let result = executed(&mut session, result).unwrap();
        let limited = RowLimits {
            max_single_row_bytes: 1,
            ..bounds
        };
        let point = prefetch_point(result, limited, ResultMode::Binary)
            .point
            .unwrap();
        assert!(matches!(point.batch, Err(DbError::ResourceExceeded(_))));

        let result = session.execute("SELECT id, body FROM p ORDER BY id", &[]);
        let result = executed(&mut session, result).unwrap();
        assert!(
            prefetch_point(result, bounds, ResultMode::Text)
                .point
                .is_none()
        );
    }

    #[test]
    fn only_settlement_statements_skip_the_worker_bound() {
        for sql in [
            "COMMIT",
            " /* c */ rollback",
            "SET autocommit=1",
            "set @@session.autocommit = 0",
        ] {
            assert!(settles_transaction(sql), "{sql}");
        }
        for sql in [
            "SELECT 'commit'",
            "UPDATE t SET autocommit = 1",
            "SET @a = 1, autocommit = 1",
        ] {
            assert!(!settles_transaction(sql), "{sql}");
        }
    }

    #[test]
    fn a_claim_after_disconnect_starts_cancelled() {
        let claims = Arc::new(CancelClaims::default());
        let running = claims.begin();
        claims.disconnect();
        assert!(running.token().is_cancelled());
        assert!(claims.begin().token().is_cancelled());
    }

    #[test]
    fn credentials_are_checked_against_the_user_that_exists() {
        let engine = engine_with_alice();
        let catalog_only = shim(&engine, ListenerAuth::CatalogOnly);
        assert!(login(&catalog_only, "alice", "secret1"));
        assert!(!login(&catalog_only, "alice", "wrong"));
        assert!(
            !login(&catalog_only, "zed", "dev-pw"),
            "no development credential"
        );
        // The development password never opens a catalog user.
        let with_dev = shim(&engine, dev());
        assert!(!login(&with_dev, "alice", "dev-pw"));
        assert!(login(&with_dev, "zed", "dev-pw"));
        // A failed attempt leaves no identity behind.
        assert!(lock(&with_dev.authenticated).is_some());
        assert!(!login(&with_dev, "zed", "other"));
        assert!(lock(&with_dev.authenticated).is_none());
    }

    #[test]
    fn catalog_identity_reaches_the_open_and_never_falls_back_to_an_owner_session() {
        let engine = engine_with_alice();
        let mut now = shim(&engine, ListenerAuth::CatalogOnly);
        assert!(login(&now, "alice", "secret1"));
        assert_eq!(lock(&now.session().unwrap()).user(), "ALICE");
        assert!(
            !runs(&mut now, "CREATE TABLE t (id INT)"),
            "restricted to ALICE's rights"
        );

        for auth in [ListenerAuth::CatalogOnly, dev()] {
            // Dropped between handshake and first use: refused, in particular
            // not an owner session for a name that looks unregistered now.
            let mut dropped = shim(&engine, auth.clone());
            assert!(login(&dropped, "alice", "secret1"));
            admin(&engine, "DROP USER alice");
            assert!(dropped.session().is_err());
            // Created again: another principal, refused.
            admin(&engine, "CREATE USER alice IDENTIFIED BY secret1");
            admin(&engine, "GRANT CREATE SESSION TO alice");
            assert!(dropped.session().is_err());
            // Rotated in the window: refused.
            let mut rotated = shim(&engine, auth);
            assert!(login(&rotated, "alice", "secret1"));
            admin(&engine, "ALTER USER alice IDENTIFIED BY secret1");
            assert!(rotated.session().is_err());
        }
    }

    #[test]
    fn a_user_without_create_session_is_refused_at_the_handshake() {
        let engine = engine_with_alice();
        admin(&engine, "CREATE USER nobody IDENTIFIED BY secret1");
        let now = shim(&engine, ListenerAuth::CatalogOnly);
        assert!(!login(&now, "nobody", "secret1"));
        assert!(lock(&now.authenticated).is_none());
    }

    #[test]
    fn development_identity_never_turns_into_a_catalog_session() {
        let engine = engine_with_alice();
        let mut zed = shim(&engine, dev());
        assert!(login(&zed, "zed", "dev-pw"));
        assert!(
            runs(&mut zed, "CREATE TABLE mine (id INT)"),
            "unrestricted development owner"
        );

        let mut yan = shim(&engine, dev());
        assert!(login(&yan, "yan", "dev-pw"));
        admin(&engine, "CREATE USER yan IDENTIFIED BY pw");
        admin(&engine, "GRANT CREATE SESSION TO yan");
        assert!(yan.session().is_err());

        let mut staff = shim(&engine, dev());
        assert!(login(&staff, "staff", "dev-pw"));
        admin(&engine, "CREATE ROLE staff");
        assert!(staff.session().is_err());
    }

    #[test]
    fn claims_cancel_only_the_claimed_generation() {
        let claims = Arc::new(CancelClaims::default());
        let first = claims.begin();
        let token = first.token();
        assert!(!token.is_cancelled());
        claims.cancel_active();
        assert!(token.is_cancelled());
        let mut second = claims.begin();
        assert!(
            !second.token().is_cancelled(),
            "a new claim must not inherit old cancellation"
        );
        first.cancel();
        assert!(
            !second.token().is_cancelled(),
            "stale drop must not cancel a newer claim"
        );
        second.finish();
    }

    #[test]
    fn ok_response_reports_status_and_counters_independently() {
        let status = SessionStatus {
            in_transaction: true,
            autocommit: false,
            warning_count: 4,
        };
        let mutation = MutationResult {
            affected: 9,
            matched: Some(7),
            changed: Some(5),
            generated_id: Some(42),
            supplied_id: Some(7),
        };
        let ok = ok_response(status, Some(&mutation), false);
        assert_eq!(
            ok.status_flags & StatusFlags::SERVER_STATUS_IN_TRANS,
            StatusFlags::SERVER_STATUS_IN_TRANS
        );
        assert_eq!(
            ok.status_flags & StatusFlags::SERVER_STATUS_AUTOCOMMIT,
            StatusFlags::empty()
        );
        assert_eq!(ok.affected_rows, 5);
        assert_eq!(ok.last_insert_id, 42);
        assert_eq!(ok.warnings, 4);
        assert!(ok.info.contains("Rows matched: 7"));
        assert!(ok.info.contains("Changed: 5"));
        assert_eq!(ok_response(status, Some(&mutation), true).affected_rows, 7);
        let independent = ok_response(
            SessionStatus {
                in_transaction: false,
                autocommit: true,
                warning_count: 0,
            },
            None,
            false,
        );
        assert_eq!(
            independent.status_flags & StatusFlags::SERVER_STATUS_IN_TRANS,
            StatusFlags::empty()
        );
        assert_eq!(
            independent.status_flags & StatusFlags::SERVER_STATUS_AUTOCOMMIT,
            StatusFlags::SERVER_STATUS_AUTOCOMMIT
        );
    }

    #[test]
    fn credit_gate_has_one_queued_and_one_writing_permit() {
        let gate = CreditGate::new(STREAM_MAX_PENDING_BATCHES);
        assert_eq!(gate.available(), (2, 2));
        let claim = Arc::new(CancelClaims::default()).begin();
        let token = claim.token();
        assert!(gate.take(&token));
        assert!(gate.take(&token));
        assert_eq!(gate.available(), (0, 2));
        gate.release();
        assert_eq!(gate.available(), (1, 2));
        gate.close();
        assert!(!gate.take(&token));
    }
}
impl TrixdbShim {
    pub(crate) async fn serve<R, W>(&mut self, mut reader: R, writer: W) -> io::Result<()>
    where
        R: futures_util::io::AsyncRead + Unpin,
        W: AsyncWrite + Send + Unpin,
    {
        use mysqlwire::{
            command::{Command, LongDataBudget, Statement},
            handshake,
        };
        let mut wire = crate::wire::Wire::new(writer);
        let mut packet = Vec::new();
        let mut greeting = Vec::new();
        let caps = handshake::capability::PROTOCOL_41
            | handshake::capability::SECURE_CONNECTION
            | handshake::capability::PLUGIN_AUTH
            | handshake::capability::LENENC_AUTH
            | handshake::capability::CONNECT_WITH_DB
            | handshake::capability::FOUND_ROWS;
        handshake::greeting(
            &mut greeting,
            &self.options.server_version,
            self.connection_id,
            &self.salt,
            caps,
            45,
            2,
        );
        wire.send(&greeting).await?;
        wire.flush().await?;
        let seq = mysqlwire::transport::read_message(
            &mut reader,
            &mut packet,
            1,
            self.options.max_inbound_bytes,
        )
        .await?;
        wire.sequence(seq);
        let response = handshake::response(&packet).map_err(|_| io::ErrorKind::InvalidData)?;
        self.on_handshake(
            CapabilityFlags::from_bits_truncate(response.capabilities),
            u16::from(response.collation),
        );
        let mut switched = Vec::new();
        let auth = if response
            .plugin
            .is_some_and(|p| p != MYSQL_NATIVE_PASSWORD.as_bytes())
        {
            let mut request = Vec::new();
            request.push(0xfe);
            request.extend_from_slice(MYSQL_NATIVE_PASSWORD.as_bytes());
            request.push(0);
            request.extend_from_slice(&self.salt);
            request.push(0);
            wire.send(&request).await?;
            wire.flush().await?;
            let next = mysqlwire::transport::read_message(
                &mut reader,
                &mut switched,
                seq,
                self.options.max_inbound_bytes,
            )
            .await?;
            wire.sequence(next);
            switched.as_slice()
        } else {
            response.auth
        };
        if !self
            .authenticate(MYSQL_NATIVE_PASSWORD, response.user, &self.salt, auth)
            .await
        {
            wire.error(
                ErrorKind::ER_ACCESS_DENIED_NO_PASSWORD_ERROR.into(),
                b"Access denied",
            )
            .await?;
            wire.flush().await?;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Some(db) = response.database.filter(|db| !db.is_empty()) {
            let db = std::str::from_utf8(db).map_err(|_| io::ErrorKind::InvalidData)?;
            self.on_init(db, wire.init()).await?;
        } else {
            wire.init()
                .ok_with(ok_response(self.last_status, None, self.found_rows))
                .await?;
        }
        wire.flush().await?;
        let mut statements: HashMap<u32, Statement> = HashMap::new();
        let mut budget = LongDataBudget::default();
        loop {
            let seq = match mysqlwire::transport::read_message(
                &mut reader,
                &mut packet,
                0,
                self.options.max_inbound_bytes,
            )
            .await
            {
                Ok(seq) => seq,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(e) => return Err(e),
            };
            wire.sequence(seq);
            let cmd =
                mysqlwire::command::command(&packet).map_err(|_| io::ErrorKind::InvalidData)?;
            match cmd {
                Command::Quit => return Ok(()),
                Command::Query(sql) => {
                    let sql = std::str::from_utf8(sql).map_err(|_| io::ErrorKind::InvalidData)?;
                    self.on_query(sql, wire.query(false)).await?;
                }
                Command::InitDb(db) => {
                    let db = std::str::from_utf8(db).map_err(|_| io::ErrorKind::InvalidData)?;
                    self.on_init(db, wire.init()).await?;
                }
                Command::Ping => {
                    wire.init()
                        .ok_with(ok_response(self.last_status, None, self.found_rows))
                        .await?
                }
                Command::Prepare(sql) => {
                    let sql = std::str::from_utf8(sql).map_err(|_| io::ErrorKind::InvalidData)?;
                    let previous = self.next_statement;
                    self.on_prepare(sql, wire.statement()).await?;
                    if self.next_statement != previous {
                        let count = self
                            .prepared
                            .get(&self.next_statement)
                            .expect("newly prepared statement")
                            .1
                            .describe()
                            .parameters
                            .len();
                        statements.insert(
                            self.next_statement,
                            Statement {
                                parameter_count: count,
                                ..Statement::default()
                            },
                        );
                    }
                }
                Command::Execute {
                    id,
                    flags,
                    parameters,
                } => {
                    let count = statements.get(&id).map(|s| s.parameter_count);
                    let Some(count) = count else {
                        wire.error(
                            ErrorKind::ER_UNKNOWN_STMT_HANDLER.into(),
                            b"Unknown prepared statement handler",
                        )
                        .await?;
                        wire.flush().await?;
                        continue;
                    };
                    let mut values = Vec::new();
                    let state = statements.entry(id).or_default();
                    let binds = if flags != 0 {
                        Err(DbError::TypeMismatch("unsupported statement cursor".into()))
                    } else {
                        mysqlwire::params::parameters(
                            parameters,
                            count,
                            &mut state.types,
                            &state.long,
                            &mut values,
                        )
                        .map_err(|_| {
                            DbError::TypeMismatch(
                                "malformed prepared statement parameter payload".into(),
                            )
                        })
                        .and_then(|()| {
                            values
                                .iter()
                                .zip(&state.types)
                                .map(|(v, t)| param_value(*v, t.code))
                                .collect()
                        })
                    };
                    // Values borrow long data until conversion has finished.
                    values.clear();
                    budget.clear(state);
                    self.on_execute(id, binds, wire.query(true)).await?;
                }
                Command::LongData {
                    id,
                    parameter,
                    data,
                } => {
                    if let Some(state) = statements.get_mut(&id) {
                        let count = state.parameter_count;
                        budget
                            .append(
                                state,
                                count,
                                parameter,
                                data,
                                self.options.max_inbound_bytes,
                            )
                            .map_err(|_| io::ErrorKind::InvalidData)?;
                    }
                    continue;
                }
                Command::Close(id) => {
                    if let Some(mut state) = statements.remove(&id) {
                        budget.clear(&mut state);
                    }
                    self.on_close(id);
                    continue;
                }
                Command::Reset(id) => {
                    if let Some(state) = statements.get_mut(&id) {
                        budget.clear(state);
                        wire.init()
                            .ok_with(ok_response(self.last_status, None, self.found_rows))
                            .await?;
                    } else {
                        wire.error(
                            ErrorKind::ER_UNKNOWN_STMT_HANDLER.into(),
                            b"Unknown prepared statement handler",
                        )
                        .await?;
                    }
                }
                Command::ResetConnection => {
                    for (_, mut state) in statements.drain() {
                        budget.clear(&mut state);
                    }
                    self.on_reset(wire.init()).await?;
                }
                Command::Unsupported(_) => {
                    wire.error(ErrorKind::ER_UNKNOWN_COM_ERROR.into(), b"Unknown command")
                        .await?;
                }
            }
            wire.flush().await?;
        }
    }
}

#[cfg(test)]
mod smol_transport_test {
    use super::*;
    use mysql_async::prelude::*;
    use trixdb_sql::EngineExt;

    #[tokio::test(flavor = "multi_thread")]
    async fn real_client_over_smol_transport() {
        let engine = Engine::in_memory().unwrap();
        engine
            .session(SessionConfig::oracle())
            .execute("CREATE USER alice IDENTIFIED BY secret1", &[])
            .unwrap();
        engine
            .session(SessionConfig::oracle())
            .execute("GRANT CREATE SESSION TO alice", &[])
            .unwrap();
        let listener = smol::block_on(smol::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let runtime = tokio::runtime::Handle::current();
        let thread = std::thread::spawn(move || {
            // The SQL adapter owns Tokio blocking workers. Socket I/O and
            // protocol framing run on the independent smol executor.
            let _context = runtime.enter();
            smol::block_on(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, writer) = futures_util::io::AsyncReadExt::split(stream);
                let mut shim = TrixdbShim::new(
                    engine,
                    Arc::new(crate::MysqlOptions::default()),
                    Arc::new(crate::WorkerAccounting::default()),
                    None,
                    1,
                );
                shim.serve(reader, writer).await.unwrap();
            });
        });
        let options = mysql_async::OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("alice"))
            .pass(Some("secret1"));
        let mut client = mysql_async::Conn::new(options).await.unwrap();
        let text: Option<(i64,)> = client.query_first("SELECT 1").await.unwrap();
        let binary: Option<(i64,)> = client.exec_first("SELECT ?", (42i64,)).await.unwrap();
        assert_eq!(text, Some((1,)));
        assert_eq!(binary, Some((42,)));
        client.disconnect().await.unwrap();
        tokio::task::spawn_blocking(move || thread.join().unwrap())
            .await
            .unwrap();
    }
}
