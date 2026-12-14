//! Public embedded engine, session, transaction, and result API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use sqlparser::ast::Statement;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{Catalog, delete_partition_bucket_guard, scan_partitions};
use crate::config::{EngineOptions, SessionConfig};
use crate::ddl::{
    create_index, create_sequence, create_table, create_view, drop_object, drop_table_partitions,
    truncate_table_partitions,
};
use crate::dml::{delete, insert, update};
use crate::executor::collect;
use crate::parser::{ParsedStatement, parse_statement, split_statements};
use crate::partition::{expired_partitions, retention_cutoff};
use crate::planner::{
    QueryColumnUsage, ReadContext, analyze_query_column_usage, plan_query,
    plan_query_with_column_usage,
};
use crate::simple_plan::{SimpleSelectPlan, compile_simple_select, execute_simple_select};

/// Completed non-streaming statement output: either materialized rows
/// (the simple fast path and sequence-deferred projections) or a mutation
/// count. Crate-private â€” the public surface is `prepared::Outcome`.
pub(crate) enum DoneOutput {
    Rows {
        schema: Vec<ColumnMeta>,
        rows: Vec<Row>,
    },
    Affected(u64),
}

pub(crate) enum StatementOutput {
    Done(DoneOutput),
    Stream {
        cancel: Option<crate::prepared::CursorCancelGuard>,
        exec: Box<dyn crate::executor::Executor>,
        schema: Vec<trixdb_core::ColumnMeta>,
    },
}

/// Cloneable embedded database engine. Clones share the same storage,
/// committed catalog cache, and commit coordinator.
/// Crate-internal identity token for prepared-handle engine validation
/// (P2): handles compare `Arc` allocation identity, so a forked template
/// child or unrelated engine can never satisfy the check.
pub(crate) type EngineInnerToken = EngineInner;

pub(crate) struct EngineInner {
    storage: Storage,
    catalog: Arc<Catalog>,
    retention_lock: Arc<StdMutex<()>>,
    /// Schema admission gate. Destructive DDL takes it exclusive for the
    /// whole statement â€” pre-snapshot, backfill and commit â€” so no row write
    /// can commit between the backfill snapshot and publication. DML commits
    /// take it shared across generation recheck and commit publication, so a
    /// DDL cannot slip a destructive change between validation and apply.
    /// The coordinator never touches this gate.
    schema_admission: Arc<SchemaAdmissionGate>,
    /// Monotonic destructive schema generation. In-memory by design:
    /// staleness is an intra-instance interleaving property, and no
    /// transaction can span a reopen. Bumped only while exclusive admission
    /// is held, never decremented or reused.
    schema_generation: Arc<std::sync::atomic::AtomicU64>,
    janitor: StdMutex<Option<JanitorHandle>>,
    unique_build_budget: usize,
    sweep_barrier: std::sync::Arc<SweepBarrierSlot>,
}

struct JanitorHandle {
    stop: Arc<(StdMutex<bool>, std::sync::Condvar)>,
    join: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct GateState {
    readers: usize,
    writer: bool,
    waiting_writers: usize,
}

/// Fair, `Send + 'static` reader/writer admission gate using pure `std::sync`.
struct SchemaAdmissionGate {
    state: StdMutex<GateState>,
    cvar: std::sync::Condvar,
}

impl SchemaAdmissionGate {
    fn new() -> Self {
        Self {
            state: StdMutex::new(GateState::default()),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn read_owned(self: &Arc<Self>) -> ReadAdmissionGuard {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.writer || state.waiting_writers > 0 {
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.readers += 1;
        ReadAdmissionGuard(Arc::clone(self))
    }

    fn write_owned(self: &Arc<Self>) -> WriteAdmissionGuard {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiting_writers += 1;
        while state.writer || state.readers > 0 {
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.waiting_writers -= 1;
        state.writer = true;
        WriteAdmissionGuard(Arc::clone(self))
    }
}

struct ReadAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for ReadAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.readers -= 1;
        if state.readers == 0 {
            self.0.cvar.notify_all();
        }
    }
}

struct WriteAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for WriteAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writer = false;
        self.0.cvar.notify_all();
    }
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        if let Some(handle) = self
            .janitor
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let (lock, cvar) = &*handle.stop;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
            let _ = handle.join.join();
        }
        // Close redb partition handles deterministically when the final Engine
        // clone is dropped. This is especially important on Windows, where a
        // lingering file lock prevents immediate reopening of the database.
        let _ = self.storage.close();
    }
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<EngineInner>,
}

impl Engine {
    pub fn in_memory() -> Result<Self, DbError> {
        Self::new(Storage::in_memory()?)
    }

    pub fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Self::new_with_options(Storage::in_memory()?, options)
    }

    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        Self::new(Storage::redb(path)?)
    }

    pub fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Self::new_with_options(
            Storage::redb_with_durability(path, options.redb_durability)?,
            options,
        )
    }

    pub fn new(storage: Storage) -> Result<Self, DbError> {
        Self::new_with_options(storage, EngineOptions::default())
    }

    pub fn new_with_options(storage: Storage, options: EngineOptions) -> Result<Self, DbError> {
        let catalog = Catalog::load(&storage)?;
        Ok(Self::with_catalog(storage, options, catalog))
    }

    /// Capture the committed catalog pin and the storage memory image as one
    /// consistent cut (M2.3): both are captured inside the C3 publication
    /// gate, so a concurrent commit is either wholly before or wholly after
    /// the pair. Only valid for in-memory backends â€” the storage image
    /// capture is the backend's own check.
    pub fn memory_template_cut(
        &self,
    ) -> Result<
        (
            trixdb_storage::MemoryImage,
            Arc<crate::catalog::CatalogState>,
        ),
        DbError,
    > {
        let catalog = self.inner.catalog.clone();
        let kv = self.inner.storage.kv();
        let (_, (image, pin)) = self.inner.storage.begin_with(|| {
            let image = kv.memory_image();
            let pin = catalog.pin();
            (image, pin)
        })?;
        Ok((image?, pin))
    }

    /// Build an engine around caller-provided storage with a prebuilt
    /// catalog, skipping the storage decode walk (M2.3). The catalog must
    /// be initialized from the template's pinned state; storage contents and
    /// catalog definitions are the same committed cut by construction.
    pub fn from_template_child(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<crate::catalog::CatalogState>,
    ) -> Result<Self, DbError> {
        let catalog = Catalog::from_pinned_state(catalog_state);
        Ok(Self::with_catalog(storage, options, catalog))
    }

    fn with_catalog(storage: Storage, options: EngineOptions, catalog: Catalog) -> Self {
        let inner = Arc::new(EngineInner {
            storage,
            catalog: Arc::new(catalog),
            retention_lock: Arc::new(StdMutex::new(())),
            schema_admission: Arc::new(SchemaAdmissionGate::new()),
            schema_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            janitor: StdMutex::new(None),
            unique_build_budget: options.unique_build_budget,
            sweep_barrier: std::sync::Arc::new(StdMutex::new(None)),
        });
        if let Some(period) = options.retention_janitor_interval {
            let storage = inner.storage.clone();
            let catalog = inner.catalog.clone();
            let retention_lock = inner.retention_lock.clone();
            let schema_admission = inner.schema_admission.clone();
            let schema_generation = inner.schema_generation.clone();
            let sweep_barrier = inner.sweep_barrier.clone();
            let stop = Arc::new((StdMutex::new(false), std::sync::Condvar::new()));
            let stop_worker = Arc::clone(&stop);
            if let Ok(join) = std::thread::Builder::new()
                .name("trixdb-janitor".into())
                .spawn(move || {
                    let (lock, cvar) = &*stop_worker;
                    loop {
                        let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if *stopped {
                            break;
                        }
                        let (guard, _) = cvar
                            .wait_timeout(stopped, period)
                            .unwrap_or_else(|e| e.into_inner());
                        stopped = guard;
                        if *stopped {
                            break;
                        }
                        drop(stopped);
                        if let Err(error) = run_retention_pass(
                            &storage,
                            catalog.as_ref(),
                            retention_lock.as_ref(),
                            &schema_admission,
                            &schema_generation,
                            crate::datetime::now_micros(),
                        ) {
                            tracing::warn!(%error, "background retention pass failed");
                        }
                        if let Err(error) = sweep_guard_debt(
                            &storage,
                            catalog.as_ref(),
                            SWEEP_BATCH_LIMIT,
                            &sweep_barrier,
                        ) {
                            tracing::warn!(%error, "background guard-debt sweep failed");
                        }
                    }
                })
            {
                *inner
                    .janitor
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) =
                    Some(JanitorHandle { stop, join });
            }
        }
        Self { inner }
    }

    pub fn session(&self, config: SessionConfig) -> Session {
        Session {
            engine: self.clone(),
            config,
            txn: None,
            pending_statement_frame: None,
            poisoned: false,
            txn_scope: TxnScope::Idle,
            invalidated: false,
            namespace_ensured: false,
            pinned_catalog: None,
            cancel_handle: crate::cancel::CancelHandle::default(),
            sequence_currval: crate::seqproj::SequenceCurrval::new(),
            ddl_private_txn: false,
            pending_commit: None,
            batch_scope: None,
            txn_generation: 0,
            text_cache: TextCache::new(),
            instrumentation: std::sync::Arc::new(crate::controls::PlanInstrumentation::new()),
        }
    }

    /// Run interval-partition retention once. Returns the number of dropped
    /// partitions. Physical removal is deliberately performed only after the
    /// catalog-removal commit succeeds; redb unlinks files when the last old
    /// snapshot handle is dropped.
    pub fn run_retention_now(&self) -> Result<u64, DbError> {
        self.run_retention_at(crate::datetime::now_micros())
    }

    /// Run one retention pass with an explicit clock reading, in microseconds
    /// UTC. Tests use this to control the cutoff deterministically; production
    /// entry points pass the current time.
    pub fn run_retention_at(&self, now_utc_micros: i64) -> Result<u64, DbError> {
        run_retention_pass(
            &self.inner.storage,
            self.inner.catalog.as_ref(),
            self.inner.retention_lock.as_ref(),
            &self.inner.schema_admission,
            &self.inner.schema_generation,
            now_utc_micros,
        )
    }

    /// Install a one-shot pre-commit barrier for this engine's guard
    /// sweeper (test-support only). The barrier fires at most once, inside
    /// this engine's next sweep batch commit, and never inside another
    /// engine's sweep.
    #[cfg(feature = "test-support")]
    pub fn install_sweep_pre_commit_barrier(&self, barrier: impl Fn() + Send + 'static) {
        *self
            .inner
            .sweep_barrier
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Box::new(barrier));
    }

    /// Clear any installed sweep barrier on this engine (test-support only).
    #[cfg(feature = "test-support")]
    pub fn clear_sweep_pre_commit_barrier(&self) {
        *self
            .inner
            .sweep_barrier
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// Run one incremental guard-debt sweep with the production batch limit
    /// (C4.2). Returns inspection and reclamation counts; rows decoded is
    /// always zero because sweeping never enumerates row payloads.
    pub fn sweep_guards_now(&self) -> Result<SweepReport, DbError> {
        sweep_guard_debt(
            &self.inner.storage,
            &self.inner.catalog,
            SWEEP_BATCH_LIMIT,
            &self.inner.sweep_barrier,
        )
    }

    pub fn storage(&self) -> &Storage {
        &self.inner.storage
    }

    pub fn catalog(&self) -> &Catalog {
        &self.inner.catalog
    }

    /// Flush backend-level volatile committed state. With the default
    /// immediate durability mode this is a no-op; with redb volatile commits it
    /// performs a durable empty redb commit per open partition file.
    pub fn sync(&self) -> Result<(), DbError> {
        self.inner.storage.sync()
    }
}

/// Outcome of one guard-debt sweep invocation (C4.2). `rows_decoded` is
/// always zero by construction: the sweeper never enumerates row payloads â€”
/// it validates owner identity keys only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub inspected: usize,
    pub reclaimed: usize,
    /// Key + value bytes inspected while sweeping.
    pub bytes_inspected: usize,
    pub rows_decoded: usize,
}

/// Maximum guard keys inspected per sweeper transaction (C4.2).
const SWEEP_BATCH_LIMIT: usize = 1024;

/// One-shot pre-commit sweep barrier slot, scoped to one engine.
type SweepBarrierSlot = StdMutex<Option<Box<dyn Fn() + Send>>>;

/// Incrementally reclaim retired-owner uniqueness guard debt (C4.2). Scans
/// the partition-zero guard namespace in key order with a resumable cursor,
/// revalidating every candidate inside the sweeper transaction's own
/// snapshot: a guard is debt only when its owner row is unreachable because
/// the table is gone, the owner partition is retired in the committed
/// catalog, or the row is physically absent. Live replacements are never
/// deleted â€” a replacement committing after the sweeper's snapshot conflicts
/// the delete through ordinary physical-key OCC validation, aborting the
/// batch into a fresh retry. Idempotent across reopen and safe to run
/// concurrently with writers.
fn sweep_guard_debt(
    storage: &Storage,
    catalog: &Catalog,
    batch_limit: usize,
    barrier_slot: &SweepBarrierSlot,
) -> Result<SweepReport, DbError> {
    let mut report = SweepReport::default();
    let scan_end = vec![key_codec::META_TABLE_CATALOG];
    // Cursor resume position: the last processed key with one zero byte
    // appended is the smallest key strictly after it.
    let mut cursor = vec![0u8];
    loop {
        let state = catalog.pin();
        let mut txn = storage.begin()?;
        let scanned = txn.scan(0, &cursor, &scan_end)?;
        if scanned.is_empty() {
            txn.rollback();
            break;
        }
        let mut last_key = cursor.clone();
        let mut batch = 0usize;
        let mut debt: Vec<Vec<u8>> = Vec::new();
        for (key, value) in scanned {
            last_key = key.clone();
            // Guard keys are <table be32><kind><values> with kind 0x03/0x04;
            // anything else in this range is not sweepable state.
            if key.len() < 6 || !matches!(key[4], 0x03 | 0x04) {
                batch += 1;
                if batch >= batch_limit {
                    break;
                }
                continue;
            }
            batch += 1;
            report.inspected += 1;
            report.bytes_inspected += key.len() + value.len();
            let table_id = u32::from_be_bytes([key[0], key[1], key[2], key[3]]);
            let (owner_partition, _generation, pk_suffix) =
                crate::keyutil::decode_guard_owner(&value)?;
            let table = state.tables().find(|table| table.id == table_id).cloned();
            let is_debt = match table {
                None => true,
                Some(table) => {
                    let retired_partition = table.partition.is_some()
                        && !state
                            .partitions(table_id)
                            .iter()
                            .any(|part| part.id == owner_partition);
                    if retired_partition {
                        true
                    } else {
                        let owner_row_key =
                            crate::keyutil::row_key_for_pk_suffix(table_id, pk_suffix);
                        txn.get(owner_partition, &owner_row_key)?.is_none()
                    }
                }
            };
            if is_debt {
                debt.push(key.clone());
            }
            if batch >= batch_limit {
                break;
            }
        }
        let exhausted = batch < batch_limit;
        for key in &debt {
            txn.delete(0, key.clone());
        }
        {
            let barrier = barrier_slot
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(barrier) = barrier {
                barrier();
            }
        }
        match txn.commit() {
            Ok(_) => {
                report.reclaimed += debt.len();
            }
            Err(DbError::SerializationConflict) => {
                // A concurrent writer touched a key in this batch â€” possibly
                // replacing a guard we meant to delete. Revalidate from the
                // same cursor in a fresh snapshot; live replacements survive.
                std::thread::yield_now();
                continue;
            }
            Err(error) => return Err(error),
        }
        if exhausted {
            break;
        }
        cursor = last_key;
        cursor.push(0);
    }
    Ok(report)
}

fn run_retention_pass(
    storage: &Storage,
    catalog: &Catalog,
    retention_lock: &StdMutex<()>,
    schema_admission: &Arc<SchemaAdmissionGate>,
    schema_generation_arc: &Arc<std::sync::atomic::AtomicU64>,
    now: i64,
) -> Result<u64, DbError> {
    let _guard = retention_lock.lock().unwrap_or_else(|e| e.into_inner());
    let _schema_write = schema_admission.write_owned();
    let mut dropped = 0u64;
    for table in catalog.tables() {
        let Some(spec) = &table.partition else {
            continue;
        };
        let Some((unit, count)) = spec.retention else {
            continue;
        };
        let cutoff = retention_cutoff(now, unit, count)?;
        let mut txn = storage.begin()?;
        let parts = scan_partitions(&txn, table.id)?;
        let expired = expired_partitions(&parts, cutoff);
        if expired.is_empty() {
            txn.rollback();
            continue;
        }
        for partition in &expired {
            // C4: no row enumeration. Row and index entries die wholesale
            // with the physical partition, and the uniqueness guards their
            // rows owned become retired-owner debt the moment membership
            // publishes: guard validation resolves liveness in the reader's
            // catalog cut, so a guard whose owner partition is no longer a
            // live member is reclaimable without touching physical bytes.
            // The incremental sweeper reclaims the debt keys afterwards.
            crate::catalog::delete_partition_metadata(&mut txn, table.id, partition.id);
            delete_partition_bucket_guard(&mut txn, table.id, partition);
        }
        // Retention publishes its catalog diff atomically with the commit
        // and bumps the destructive generation in the same cut (C3), exactly
        // like DDL: a transaction beginning after this commit can never mix
        // pre-drop definitions with post-drop rows.
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        let completion = diff.map(|diff| {
            let catalog = catalog.clone();
            let schema_generation = schema_generation_arc.clone();
            Box::new(move || {
                catalog.publish_diff(diff);
                schema_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }) as trixdb_storage::CommitCompletion
        });
        txn.commit_with(completion)?;
        for partition in expired {
            if partition.id != 0 {
                storage.mark_partition_dropped(partition.id)?;
                dropped += 1;
            }
        }
    }
    Ok(dropped)
}

/// Transaction scope of a session (D3.6). This is the explicit state machine
/// the spec requires: autocommit behavior is derived, never a loose flag
/// consulted at random points.
///
/// ```text
/// effective autocommit = configured_autocommit && scope != Explicit
/// START TRANSACTION (MySQL) -> finish active transaction first, enter Explicit
/// COMMIT or ROLLBACK        -> finish, return Idle, configured flag preserved
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxnScope {
    /// No transaction is active. The next ordinary statement starts one
    /// lazily, and with effective autocommit every statement finishes its
    /// own transaction â€” including SELECT, whose cursor pins its own cut.
    Idle,
    /// An ordinary implicit transaction is active (Oracle-style multi-
    /// statement transactions and MySQL with autocommit=0).
    Implicit,
    /// MySQL START TRANSACTION scope: autocommit is suspended until the
    /// transaction ends by COMMIT or ROLLBACK.
    Explicit,
}

/// The engine's single transaction isolation model (C4.3).
///
/// `Snapshot` means every transaction reads one consistent catalog-and-data
/// cut captured atomically at begin: reads are repeatable within the
/// transaction, writers always read their own writes through the transaction
/// overlay, and two transactions writing the same physical key conflict â€”
/// the later commit aborts with `DbError::SerializationConflict` and must be
/// retried by the caller.
///
/// Snapshot isolation admits write skew: two concurrent transactions may
/// each read overlapping state, write disjoint keys, and both commit even
/// when their combined writes violate an invariant that spans the keys they
/// read. Uniqueness constraints are protected against this by owner-bearing
/// guard keys that force equal logical values onto one shared physical
/// conflict slot, but application-level invariants across rows are not.
///
/// Oracle `READ COMMITTED` semantics â€” a new snapshot per statement â€” are
/// deliberately not offered: implementing them requires preserving the own
/// overlay across snapshot refreshes, per-key validation from each original
/// write, DML rechecks and cursor snapshot lifetimes. `SET TRANSACTION`
/// requests for anything other than the default read-write access mode are
/// rejected rather than acknowledged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationLevel {
    Snapshot,
}

/// One bounded per-session text cache (P2): parse output, column usage and
/// the compiled simple plan for one SQL text live in one entry, so a text
/// statement pays at most one lookup per stage and eviction is least-
/// recently-used rather than clear-all. Both the entry-count limit (128)
/// and the estimated-byte limit (2 MiB) are enforced; oversized keys are
/// skipped rather than cached. Entries carry a monotone tick for LRU order;
/// hits update the tick in O(1) and only eviction scans.
struct TextCacheEntry {
    parsed: Arc<ParsedStatement>,
    /// The validated single-statement text of the cached form, shared
    /// allocation-free on hits so hot text execution never copies the SQL.
    text: Arc<str>,
    usage: Option<Arc<QueryColumnUsage>>,
    simple_plan: Option<(u64, Arc<SimpleSelectPlan>)>,
    tick: u64,
    estimated_bytes: usize,
}

#[derive(Default)]
struct TextCache {
    entries: HashMap<String, TextCacheEntry>,
    total_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    invalidations: u64,
    compilations: u64,
}

impl TextCache {
    const MAX_ENTRIES: usize = 128;
    const MAX_BYTES: usize = 2 * 1024 * 1024;

    fn new() -> Self {
        Self::default()
    }

    fn estimate(sql: &str) -> usize {
        // Text plus a flat estimate for the parse tree and compiled
        // artifacts associated with it.
        sql.len() + 512
    }

    fn touch(&mut self, key: &str) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.tick = tick;
        }
    }

    fn parsed(&mut self, sql: &str) -> Option<Arc<ParsedStatement>> {
        self.probe(sql).map(|(parsed, _)| parsed)
    }

    /// One hash lookup per probe: parse output and validated statement text
    /// ride the same entry, recency updates through the same mutable visit.
    fn probe(&mut self, sql: &str) -> Option<(Arc<ParsedStatement>, Arc<str>)> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(sql) {
            self.hits += 1;
            entry.tick = tick;
            return Some((Arc::clone(&entry.parsed), Arc::clone(&entry.text)));
        }
        self.misses += 1;
        None
    }

    fn insert(&mut self, sql: &str, text: Arc<str>, parsed: &Arc<ParsedStatement>) {
        let estimated = Self::estimate(sql);
        if estimated > Self::MAX_BYTES {
            return; // oversized keys are never cached
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(existing) = self.entries.get_mut(sql) {
            existing.parsed = Arc::clone(parsed);
            existing.text = text;
            existing.tick = tick;
            return;
        }
        self.total_bytes += estimated;
        self.entries.insert(
            sql.to_string(),
            TextCacheEntry {
                parsed: Arc::clone(parsed),
                text,
                usage: None,
                simple_plan: None,
                tick,
                estimated_bytes: estimated,
            },
        );
        self.evict_within_limits();
    }

    fn evict_within_limits(&mut self) {
        while self.entries.len() > Self::MAX_ENTRIES || self.total_bytes > Self::MAX_BYTES {
            // Evict the least recently used entry.
            let Some((victim, bytes)) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(key, entry)| (key.clone(), entry.estimated_bytes))
            else {
                break;
            };
            self.entries.remove(&victim);
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    fn usage(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        config: &SessionConfig,
    ) -> Arc<QueryColumnUsage> {
        if let Some(entry) = self.entries.get(sql)
            && let Some(usage) = &entry.usage
        {
            let usage = Arc::clone(usage);
            self.touch(sql);
            return usage;
        }
        let usage = Arc::new(analyze_query_column_usage(query, config.dialect));
        self.compilations += 1;
        if let Some(entry) = self.entries.get_mut(sql) {
            entry.usage = Some(Arc::clone(&usage));
        }
        usage
    }

    fn simple_plan(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &crate::params::BindLayout,
        config: &SessionConfig,
        generation: u64,
        catalog: &crate::catalog::Catalog,
    ) -> Option<Arc<SimpleSelectPlan>> {
        let cached = self
            .entries
            .get(sql)
            .and_then(|entry| entry.simple_plan.clone());
        if let Some((plan_generation, plan)) = cached {
            if plan_generation == generation {
                self.touch(sql);
                return Some(plan);
            }
            self.invalidations += 1;
            if let Some(entry) = self.entries.get_mut(sql) {
                entry.simple_plan = None;
            }
        }
        let plan = compile_simple_select(query, &catalog.pin(), config, layout).map(Arc::new)?;
        self.compilations += 1;
        if let Some(entry) = self.entries.get_mut(sql) {
            entry.simple_plan = Some((generation, Arc::clone(&plan)));
        }
        Some(plan)
    }
}


/// Statement-path section timing (E9 diagnostics): thread-local nanosecond
/// counters over the fixed per-statement sections, following the same
/// always-on cheap-counters idiom as the storage commit metrics. Read with
/// [`stmt_section_times`] around measured sections; resets with
/// [`reset_stmt_section_times`]. Overhead is one TLS read plus one addition
/// per section per statement â€” nanoseconds next to the work measured.
#[cfg(feature = "test-support")]
pub struct StmtSectionTimes {
    pub entry_nanos: u64,
    pub plan_nanos: u64,
    pub exec_nanos: u64,
    pub close_nanos: u64,
    pub statements: u64,
}

thread_local! {
    static ST_ENTRY: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_PLAN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_EXEC: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_CLOSE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ST_EXTRA: std::cell::Cell<[u64; 16]> = const { std::cell::Cell::new([0; 16]) };
}

/// Fine-grained section counters for decomposing executor interiors (P8.1).
/// Slots are assigned per measurement campaign in the probing binary; the
/// production build compiles every use away with the test-support gate.
#[cfg(feature = "test-support")]
pub(crate) fn st_add_extra(idx: usize, nanos: u64) {
    ST_EXTRA.with(|c| {
        let mut v = c.get();
        v[idx] += nanos;
        c.set(v);
    });
}

#[cfg(not(feature = "test-support"))]
pub(crate) fn st_add_extra(_idx: usize, _nanos: u64) {}

/// Read the fine-section accumulators on this thread.
#[cfg(feature = "test-support")]
pub fn stmt_extra_times() -> [u64; 16] {
    ST_EXTRA.with(|c| c.get())
}

#[cfg(not(feature = "test-support"))]
pub fn stmt_extra_times() -> [u64; 16] {
    [0; 16]
}

/// Section clock shared with executor modules â€” same zero-cost gate.
#[cfg(feature = "test-support")]
pub(crate) fn st_clock_pub() -> Option<std::time::Instant> {
    Some(std::time::Instant::now())
}

#[cfg(not(feature = "test-support"))]
pub(crate) fn st_clock_pub() -> Option<std::time::Instant> {
    None
}

#[cfg(feature = "test-support")]
pub(crate) fn st_elapsed_pub(clock: Option<std::time::Instant>) -> u64 {
    clock.map(|c| c.elapsed().as_nanos() as u64).unwrap_or(0)
}

#[cfg(not(feature = "test-support"))]
pub(crate) fn st_elapsed_pub(_clock: Option<std::time::Instant>) -> u64 {
    0
}

#[cfg(feature = "test-support")]
fn st_add(counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, nanos: u64) {
    counter.with(|c| c.set(c.get() + nanos));
}

#[cfg(not(feature = "test-support"))]
fn st_add(_counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, _nanos: u64) {}

/// Start-of-section clock. Compiles to a zero-cost placeholder without the
/// test-support feature so the production statement path pays nothing.
#[cfg(feature = "test-support")]
fn st_clock() -> Option<std::time::Instant> {
    Some(std::time::Instant::now())
}

#[cfg(not(feature = "test-support"))]
fn st_clock() -> Option<std::time::Instant> {
    None
}

#[cfg(feature = "test-support")]
fn st_elapsed(clock: Option<std::time::Instant>) -> u64 {
    clock.map(|c| c.elapsed().as_nanos() as u64).unwrap_or(0)
}

#[cfg(not(feature = "test-support"))]
fn st_elapsed(_clock: Option<std::time::Instant>) -> u64 {
    0
}

/// Reset the statement-section counters on this thread.
#[cfg(feature = "test-support")]
pub fn reset_stmt_section_times() {
    for key in [&ST_ENTRY, &ST_PLAN, &ST_EXEC, &ST_CLOSE, &ST_COUNT] {
        key.with(|c| c.set(0));
    }
    ST_EXTRA.with(|c| c.set([0; 16]));
}

/// Read the accumulated statement-section counters on this thread.
#[cfg(feature = "test-support")]
pub fn stmt_section_times() -> StmtSectionTimes {
    StmtSectionTimes {
        entry_nanos: ST_ENTRY.with(|c| c.get()),
        plan_nanos: ST_PLAN.with(|c| c.get()),
        exec_nanos: ST_EXEC.with(|c| c.get()),
        close_nanos: ST_CLOSE.with(|c| c.get()),
        statements: ST_COUNT.with(|c| c.get()),
    }
}

pub struct Session {
    engine: Engine,
    config: SessionConfig,
    txn_scope: TxnScope,
    txn: Option<Transaction>,
    /// Proof token of a statement frame left behind when an execute future is
    /// dropped mid-statement. Repaired synchronously at the entry of the next
    /// session operation so partial writes can never become usable.
    pending_statement_frame: Option<trixdb_storage::StatementFrameToken>,
    /// Set when statement atomicity could not be proved. A poisoned session
    /// only accepts full rollback; everything else fails.
    poisoned: bool,
    /// Set when a commit outcome is unknown (C1 fencing): the writes may or
    /// may not be durable, so no statement state can be trusted. An
    /// invalidated session rejects everything â€” there is no automatic retry,
    /// because retrying could double-apply the uncertain writes.
    invalidated: bool,
    sequence_currval: crate::seqproj::SequenceCurrval,
    /// The current transaction is a private DDL transaction started after
    /// the Oracle implicit precommit (E1). This marker never grants any
    /// exemption â€” it exists purely so a dropped DDL execute is rolled back
    /// whole at the next operation instead of leaking half-staged catalog
    /// writes into an ordinary user commit.
    ddl_private_txn: bool,
    /// Outcome receiver of an accepted commit whose driving future was
    /// dropped mid-flight (E2). Installed before the first post-acceptance
    /// await, so cancellation can never lose the answer: the next session
    /// operation settles it â€” committed and rejected are both consistent
    /// resolutions â€” or invalidates when the outcome is undecidable.
    pending_commit: Option<trixdb_storage::CommitWaiter>,
    /// Outer undo scope of an in-flight `execute_many` batch (E2). While
    /// present, autocommit is suppressed for inner statements through an
    /// explicit execution mode â€” never through configuration mutation â€” and
    /// the token lets the synchronous repair path undo the whole batch (inner
    /// frame first, then this outer frame) when the driving future is
    /// dropped. Earlier explicit-transaction work sits below the frame and
    /// is never touched by batch undo.
    batch_scope: Option<trixdb_storage::StatementFrameToken>,
    /// Whether this session's schema has been registered in the stable
    /// namespace registry. Registration is a one-time mini-transaction per
    /// schema per database; the flag merely avoids re-checking on every
    /// statement of this session.
    namespace_ensured: bool,
    /// Immutable catalog cut pinned when the current transaction began (C3).
    /// Captured inside the same publication critical section as the storage
    /// snapshot, so object definitions and row visibility can never skew.
    /// Planning, access paths, virtual tables and transaction reads use this
    /// pin â€” never the live catalog â€” for the life of the transaction.
    pinned_catalog: Option<Arc<crate::catalog::CatalogState>>,
    /// Session-stable cancellation slot: the wire layer holds a clone and
    /// cancels whatever statement generation is in flight right now.
    cancel_handle: crate::cancel::CancelHandle,
    /// Destructive schema generation captured when the current transaction
    /// began. A commit that finds the generation advanced must be rejected:
    /// the transaction's reads and writes were planned against object
    /// definitions â€” especially index coverage â€” that no longer describe the
    /// committed schema.
    txn_generation: u64,
    text_cache: TextCache,
    instrumentation: std::sync::Arc<crate::controls::PlanInstrumentation>,
}

struct PreparedQuery<'a> {
    column_usage: Option<&'a QueryColumnUsage>,
    simple_plan: Option<Arc<SimpleSelectPlan>>,
    instr: &'a std::sync::Arc<crate::controls::PlanInstrumentation>,
}

/// Immutable execution environment for one statement (C3): engine handle,
/// session configuration and the transaction-pinned catalog cut.
struct StatementEnv<'a> {
    engine: &'a Engine,
    config: &'a SessionConfig,
    catalog: &'a crate::catalog::CatalogState,
    /// The pinned catalog cut as an Arc: scalar-subquery evaluation operators
    /// are 'static and capture this for runtime re-planning.
    catalog_pin: &'a std::sync::Arc<crate::catalog::CatalogState>,
    /// Cooperative cancellation token of the executing statement, threaded
    /// into scan and blocking operators.
    cancel: crate::cancel::Cancel,
}

/// Clears the session's cancellation slot when the statement boundary exits
/// by any path, so a later break can never cancel a finished generation.
struct CancelSlotGuard(Option<crate::cancel::CancelHandle>);
impl CancelSlotGuard {
    /// Transfer cancellation ownership out of the statement boundary: used
    /// when a streaming cursor escapes execute â€” the cursor's own guard
    /// clears the slot (generation-matched) when IT drops instead.
    fn disarm(mut self) {
        self.0 = None;
    }
}
impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.clear();
        }
    }
}

impl Session {
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Cancellation handle for the in-flight statement. Cloning shares the
    /// same generation slot; cancelling between statements is a no-op, and a
    /// signal never reaches into a future statement.
    pub fn cancellation(&self) -> crate::cancel::CancelHandle {
        self.cancel_handle.clone()
    }

    /// Replace this session's execution-path controls. Test-support only:
    /// controls force alternative execution paths whose results must be
    /// identical; they are diagnostics, not tuning knobs.
    #[cfg(feature = "test-support")]
    pub fn set_plan_controls(&mut self, controls: crate::controls::PlanControls) {
        let Some(instr) = std::sync::Arc::get_mut(&mut self.instrumentation) else {
            panic!(
                "cannot replace plan controls while a streaming cursor shares the instrumentation; drop the cursor first"
            );
        };
        instr.controls = controls;
    }

    /// Current execution-path controls.
    #[cfg(feature = "test-support")]
    pub fn plan_controls(&self) -> crate::controls::PlanControls {
        self.instrumentation.controls
    }

    /// Counters of execution paths actually taken since the last reset.
    #[cfg(feature = "test-support")]
    pub fn plan_stats(&self) -> crate::controls::PlanStatsSnapshot {
        self.instrumentation.stats.snapshot()
    }

    /// Zero this session's execution counters.
    #[cfg(feature = "test-support")]
    pub fn reset_plan_stats(&mut self) {
        self.instrumentation.stats.reset();
    }

    fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<Arc<ParsedStatement>, DbError> {
        if self.instrumentation.controls.disable_cache {
            return Ok(Arc::new(parse_statement(sql, self.config.dialect)?));
        }
        if let Some(parsed) = self.text_cache.parsed(key) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            return Ok(parsed);
        }
        let parsed = Arc::new(parse_statement(sql, self.config.dialect)?);
        self.text_cache.insert(key, Arc::from(sql), &parsed);
        Ok(parsed)
    }

    fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage> {
        if self.instrumentation.controls.disable_cache {
            return Arc::new(analyze_query_column_usage(query, self.config.dialect));
        }
        self.text_cache.usage(sql, query, &self.config)
    }

    fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &crate::params::BindLayout,
    ) -> Option<Arc<SimpleSelectPlan>> {
        if self.instrumentation.controls.disable_cache || self.instrumentation.controls.generic_only
        {
            return None;
        }
        let generation = self.engine.inner.catalog.generation();
        let instr = &self.instrumentation;
        self.text_cache
            .simple_plan(
                sql,
                query,
                layout,
                &self.config,
                generation,
                &self.engine.inner.catalog,
            )
            .inspect(|_| {
                instr.stats.count(&instr.stats.simple_plan_cache_hits, 1);
            })
    }

    /// Fold additively created interval partitions into the transaction pin
    /// (C3) â€” see CatalogState::merge_additive_partitions.
    fn merge_additive_partitions(&mut self) {
        let Some(pinned) = self.pinned_catalog.clone() else {
            return;
        };
        let live = self.engine.inner.catalog.pin();
        if let Some(merged) = pinned.merge_additive_partitions(&live) {
            self.pinned_catalog = Some(Arc::new(merged));
        }
    }

    fn ensure_txn(&mut self) -> Result<(), DbError> {
        if self.txn.is_none() {
            // Storage snapshot, catalog pin and destructive schema generation
            // are one publication-gate cut (E1): the generation bump is part
            // of the commit completion inside the write section, so reading
            // it inside the same capture means this transaction's snapshot,
            // object definitions and staleness label can never come from
            // different logical moments. A transaction either precedes a DDL
            // publication entirely â€” and is rejected as stale at commit â€” or
            // follows it entirely, writing correct index entries.
            let catalog = self.engine.inner.catalog.clone();
            let generation = self.engine.inner.schema_generation.clone();
            let (txn, (pinned, captured_generation)) =
                self.engine.inner.storage.begin_with(move || {
                    (
                        catalog.pin(),
                        generation.load(std::sync::atomic::Ordering::Acquire),
                    )
                })?;
            self.txn = Some(txn);
            self.pinned_catalog = Some(pinned);
            self.txn_generation = captured_generation;
        }
        Ok(())
    }

    /// Execute one statement through the single execution pipeline (E4):
    /// text shares the prepared outcome shape exactly. Row production is a
    /// cursor â€” streaming for generic planned queries, materialized for the
    /// simple fast path and sequence-deferred projections â€” and mutations
    /// report typed counts. Session status rides alongside the outcome.
    pub fn execute(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        // Anonymous PL/SQL blocks route to the procedural executor before any
        // SQL parsing â€” DECLARE/BEGIN never reach sqlparser. Oracle dialect
        // only; the detection is lexical (first significant word).
        if matches!(self.config.dialect, crate::Dialect::Oracle) && crate::plsql::is_plsql_block(sql) {
            return self.execute_block(sql, binds);
        }
        let (text, parsed) = self.prepare_execution(sql, binds)?;
        let result = self
            .execute_parsed_core_with(&text, parsed.clone(), binds, None, None)?;
        let status = crate::prepared::SessionStatus {
            in_transaction: self.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: 0,
        };
        let outcome = match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::streaming(
                schema, exec, cancel,
            )),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::from_parts(schema, rows))
            }
            StatementOutput::Done(DoneOutput::Affected(affected)) => {
                match parsed.statement {
                    Statement::Insert(_) | Statement::Update(_) | Statement::Delete(_) => {
                        crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                            affected,
                            matched: None,
                            changed: None,
                            generated_id: None,
                            outputs: Vec::new(),
                        })
                    }
                    _ => crate::prepared::Outcome::Command,
                }
            }
        };
        Ok(crate::prepared::Execution { outcome, status })
    }

    /// Execute one row-producing statement and return its cursor directly
    /// (E4): the convenience surface for the dominant embedded case. Kinds
    /// are validated against the parsed statement BEFORE any execution â€”
    /// a mutation or command passed here fails without touching data,
    /// consuming sequences or opening transaction state beyond the parse
    /// preamble. The cursor is lazy exactly as `execute` cursors are.
    pub fn query(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        let (text, parsed) = self.prepare_execution(sql, binds)?;
        if !matches!(parsed.statement, Statement::Query(_)) {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing SELECT; {} statements must use execute()",
                statement_kind_name(&parsed.statement),
            )));
        }
        let result = self
            .execute_parsed_core_with(&text, parsed, binds, None, None)?;
        match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => Ok(crate::prepared::QueryCursor::streaming(schema, exec, cancel)),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                Ok(crate::prepared::QueryCursor::from_parts(schema, rows))
            }
            StatementOutput::Done(DoneOutput::Affected(_)) => Err(DbError::Internal(
                "SELECT execution produced a mutation completion".into(),
            )),
        }
    }

    /// The shared preamble of text execution: single-statement validation,
    /// pending-statement repair, parse caching and bind validation.
    /// Returns the single statement text and its cached parse.
    /// Execute an anonymous PL/SQL block (P7a): sequential procedural
    /// execution over a variable scope. Assignments evaluate their source
    /// against the scope and the client binds; `OPEN <rc> FOR <query>` runs
    /// the query through the ordinary execution path after host-reference
    /// substitution and captures its streaming cursor in the variable;
    /// assignments to `:N` targets collect out binds for the wire layer.
    fn execute_block(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        use crate::plsql::{PlsqlOutBind, PlsqlStatement, PlsqlTarget, VarValue, eval_block_source};
        use std::collections::HashMap;

        let block = crate::plsql::parse_block(sql)?;
        let mut vars: HashMap<String, VarValue> = HashMap::new();
        for decl in &block.declarations {
            let value = match &decl.default {
                Some(source) => eval_block_source(source, binds, &mut vars, false)?,
                None => VarValue::Null,
            };
            vars.insert(decl.name.clone(), value);
        }

        let mut out_binds: Vec<PlsqlOutBind> = Vec::new();
        for statement in &block.statements {
            match statement {
                PlsqlStatement::Null => {}
                PlsqlStatement::ProcedureCall { name } => {
                    // Whitelisted honest no-ops. DBMS_STATS.GATHER_TABLE_STATS
                    // is the ojdbc11+ getIndexInfo statistics precursor; the
                    // engine does not maintain cost statistics (the ANALYZE
                    // statement is a documented noop-accept for the same
                    // reason), so the honest execution of the gather is a
                    // noop rather than fabricated rows in the statistics
                    // columns. Every other procedure errors unsupported â€”
                    // silently succeeding for unknown procedures would be
                    // dishonest.
                    if !name.eq_ignore_ascii_case("DBMS_STATS.GATHER_TABLE_STATS") {
                        return Err(DbError::Unsupported(format!(
                            "PL/SQL procedure `{name}` is not implemented"
                        )));
                    }
                }
                PlsqlStatement::Assign { target, source } => match target {
                    PlsqlTarget::Var(name) => {
                        if !vars.contains_key(name) {
                            return Err(DbError::PlsqlCompile(format!(
                                "identifier `{name}` must be declared"
                            )));
                        }
                        let value = eval_block_source(source, binds, &mut vars, false)?;
                        if matches!(value, VarValue::Cursor(_)) {
                            return Err(DbError::Unsupported(
                                "cursor-to-variable assignment inside blocks is not implemented".into(),
                            ));
                        }
                        vars.insert(name.clone(), value);
                    }
                    PlsqlTarget::Bind(label) => {
                        // Cursor sources move out of the scope â€” Oracle's
                        // out-bind capture semantics; the variable is no
                        // longer open inside the block afterwards.
                        let value = eval_block_source(source, binds, &mut vars, true)?;
                        out_binds.push(PlsqlOutBind {
                            label: label.clone(),
                            value,
                        });
                    }
                },
                PlsqlStatement::OpenFor { var, select_sql } => {
                    let declared = vars.get(var).map(|_| true).unwrap_or(false);
                    if !declared {
                        return Err(DbError::Syntax(format!(
                            "PL/SQL cursor variable `{var}` is not declared"
                        )));
                    }
                    let mut query_ast = crate::plsql::parse_open_query(select_sql)?;
                    let scalars: HashMap<String, Value> = vars
                        .iter()
                        .filter_map(|(name, value)| match value {
                            VarValue::Scalar(v) => Some((name.clone(), v.clone())),
                            _ => None,
                        })
                        .collect();
                    crate::plsql::substitute_host_references(&mut query_ast, &scalars, binds)?;
                    let rendered = query_ast.to_string();
                    let execution = self.execute(&rendered, &[])?;
                    let cursor = match execution.outcome {
                        crate::prepared::Outcome::Rows(cursor) => cursor,
                        _ => {
                            return Err(DbError::Internal(
                                "OPEN FOR query did not produce a row cursor".into(),
                            ));
                        }
                    };
                    vars.insert(var.clone(), VarValue::Cursor(cursor));
                }
            }
        }

        let status = crate::prepared::SessionStatus {
            in_transaction: self.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: 0,
        };
        Ok(crate::prepared::Execution {
            outcome: crate::prepared::Outcome::Plsql(out_binds),
            status,
        })
    }

    fn prepare_execution(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Arc<str>, Arc<ParsedStatement>), DbError> {
        // Probe the exact original text before allocating anything (P2/E9a):
        // a hit means this identical text already passed single-statement
        // validation and parsing, so the hot path performs one hash lookup
        // and no string copies. Repair and bind validation below run
        // regardless of hits.
        if !self.instrumentation.controls.disable_cache
            && let Some((parsed, text)) = self.text_cache.probe(sql)
        {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            if binds.len() < parsed.bind_layout.arity {
                return Err(DbError::TypeMismatch(format!(
                    "statement requires {} bind values, but only {} were supplied",
                    parsed.bind_layout.arity,
                    binds.len()
                )));
            }
            if binds
                .iter()
                .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
            {
                return Err(DbError::TypeMismatch(
                    "non-finite FLOAT bind values are not supported".to_string(),
                ));
            }
            self.repair_pending_statement()?;
            return Ok((text, parsed));
        }
        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        self.repair_pending_statement()?;
        // Parse once before sequence substitution so syntax errors do not
        // consume sequence values. CREATE TABLE is the important exception:
        // column defaults are stored as expression text and must remain
        // symbolic (`seq.NEXTVAL`) rather than being baked into a literal at
        // DDL time. Defaults are evaluated per inserted row by DML.
        //
        // Parsing deliberately happens BEFORE any transaction work (D3.6):
        // transaction-control statements are session operations dispatched
        // without opening a storage snapshot first.
        let initially_parsed = self.parse_statement_cached(sql, &statements[0])?;
        // Verify exact bind arity before any engine side effect â€” including
        // sequence number consumption and the implicit DDL commit. The
        // embedded boundary is exact (E4): wire-protocol extras are
        // normalized away in the TNS adapter, never tolerated here. The
        // initial parse's layout is authoritative because the sequence
        // rewrite only substitutes literals and cannot add occurrences.
        if binds.len() != initially_parsed.bind_layout.arity {
            return Err(DbError::TypeMismatch(format!(
                "statement requires exactly {} bind values, but {} were supplied",
                initially_parsed.bind_layout.arity,
                binds.len()
            )));
        }
        // Non-finite floats cannot participate in any comparison domain and
        // are rejected at the bind boundary rather than leaking into storage,
        // keys or expression evaluation.
        if binds
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        // Sequence pseudocolumn references no longer rewrite the SQL text:
        // they bind as typed references and allocate per row at the async
        // statement boundary (Q2.2).
        let parsed = initially_parsed;

        Ok((Arc::from(statements[0].as_str()), parsed))
    }

    /// The execution core shared by text execution and prepared handles
    /// (P2): everything after parsing and bind validation â€” transaction
    /// control dispatch, DDL admission, planning, execution, statement
    /// frames and autocommit. `sql` keys the per-session plan caches.
    /// The core with optional precompiled query artifacts from a prepared
    /// handle. When present they replace the text-keyed cache lookups; the
    /// caller has already validated generation equivalence.
    fn execute_parsed_core_with(
        &mut self,
        sql: &str,
        parsed: Arc<ParsedStatement>,
        binds: &[Value],
        precompiled_usage: Option<Arc<QueryColumnUsage>>,
        precompiled_plan: Option<Arc<SimpleSelectPlan>>,
    ) -> Result<StatementOutput, DbError> {
        // One cancellation generation per statement. The signal half lives in
        // the session slot for the wire layer; the token half threads into
        // every executor this statement builds. The slot clears when the
        // boundary exits by any path, so a break can never cancel the wrong
        // generation.
        let st_entry_start = st_clock();
        let (cancel, signal) = crate::cancel::Cancel::new();
        self.cancel_handle.install(signal);
        let slot_guard = CancelSlotGuard(Some(self.cancel_handle.clone()));
        // Stable namespace identity: the session schema is registered once
        // per database through a metadata mini-transaction â€” invisible to
        // user transactions exactly like counter allocation â€” so dictionary
        // user ids never renumber when unrelated schemas appear.
        if !self.namespace_ensured {
            crate::catalog::ensure_namespace_registered(
                self.engine.storage(),
                self.engine.catalog(),
                &self.config.schema,
            )?;
            self.namespace_ensured = true;
        }
        // SQL transaction-control statements are session operations rather
        // than ordinary savepoint-wrapped work (D3.6). They dispatch before
        // ensure_txn: control flow must never open a storage snapshot just
        // to close or observe one, and an unsupported clause fails without
        // changing any active state.
        match &parsed.statement {
            Statement::Commit { .. } => {
                self.commit()?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Rollback { savepoint, .. } => {
                if let Some(name) = savepoint {
                    self.rollback_to_savepoint(&name.value)?;
                } else {
                    self.rollback()?;
                }
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Savepoint { name } => {
                self.savepoint(&name.value)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::ReleaseSavepoint { name } => {
                let txn = self.txn.as_mut().ok_or_else(|| {
                    DbError::Constraint(format!("savepoint {} does not exist", name.value))
                })?;
                txn.release_savepoint(&name.value)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::StartTransaction { modes, .. } => {
                self.start_transaction(modes)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Set(sqlparser::ast::Set::SetTransaction { modes, .. }) => {
                // The engine has exactly one transaction behavior, so the
                // only acceptable SET TRANSACTION is one that describes it:
                // no characteristics, or the default READ WRITE access mode.
                // Everything else is an explicit error and changes nothing.
                let supported = modes.iter().all(|mode| {
                    matches!(
                        mode,
                        sqlparser::ast::TransactionMode::AccessMode(
                            sqlparser::ast::TransactionAccessMode::ReadWrite
                        )
                    )
                });
                if !supported {
                    return Err(DbError::Unsupported(
                        "SET TRANSACTION characteristics are not supported; the engine provides one read-write snapshot transaction model".into(),
                    ));
                }
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Set(sqlparser::ast::Set::SingleAssignment {
                variable, values, ..
            }) if variable
                .0
                .last()
                .and_then(|part| part.as_ident())
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
            {
                self.set_autocommit(values)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            _ => {}
        }

        // Ordinary statements open the storage snapshot lazily here. A fresh
        // snapshot in Idle scope is an implicit transaction (D3.6).
        let scope_was_idle = self.txn.is_none();
        self.ensure_txn()?;
        if scope_was_idle && self.txn_scope == TxnScope::Idle {
            self.txn_scope = TxnScope::Implicit;
        }

        // Oracle DDL performs an implicit commit before and after the DDL
        // statement. Start the DDL in a fresh transaction so a later rollback
        // cannot remove the object just created.
        let is_ddl = matches!(
            parsed.statement,
            Statement::CreateTable(_)
                | Statement::CreateView(_)
                | Statement::CreateIndex(_)
                | Statement::CreateSequence { .. }
                | Statement::Drop { .. }
                | Statement::AlterTable(_)
                | Statement::Truncate(_)
        );
        if is_ddl {
            // Oracle implicit pre-commit of preceding user work. This is a
            // normal DML commit: shared admission and staleness validation
            // apply to it.
            self.commit()?;
        }
        // Destructive DDL holds exclusive schema admission across the fresh
        // snapshot, the whole build/backfill and the publishing commit. No
        // row write can commit in that window, so the backfill snapshot is
        // complete at publication time; no second DDL can interleave either.
        let schema_admission = self.engine.inner.schema_admission.clone();
        let mut schema_write = if is_ddl {
            Some(schema_admission.write_owned())
        } else {
            None
        };
        if is_ddl {
            self.ensure_txn()?;
            // The transaction opened here is private to this DDL statement:
            // the implicit precommit already finished all user work, so the
            // buffer can only ever hold this statement's own writes.
            self.ddl_private_txn = true;
        }

        let query_usage = match &parsed.statement {
            Statement::Query(query) => {
                Some(precompiled_usage.unwrap_or_else(|| self.query_usage_cached(sql, query)))
            }
            _ => None,
        };
        let simple_plan = match &parsed.statement {
            Statement::Query(query) => precompiled_plan
                .or_else(|| self.simple_plan_cached(sql, query, &parsed.bind_layout)),
            _ => None,
        };

        let frame_token = self
            .txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        // Record the in-flight frame so a dropped execute future is repaired
        // at the entry of the next session operation: partial writes of a
        // cancelled statement must never become usable.
        self.pending_statement_frame = Some(frame_token);
        // A transaction older than the current destructive schema generation
        // can never commit, but its reads must still be correct: index entries
        // written by the DDL are invisible in its snapshot, so probing those
        // indexes would silently miss rows. Force base-table scans â€” which
        // read only snapshot-visible base rows â€” for the rest of the
        // transaction. The commit-time validation rejects it regardless.
        let stale_txn = self.txn_generation
            != self
                .engine
                .inner
                .schema_generation
                .load(std::sync::atomic::Ordering::Acquire);
        let saved_controls = self.instrumentation.controls;
        if stale_txn && let Some(instr) = std::sync::Arc::get_mut(&mut self.instrumentation) {
            instr.controls.force_base_scan = true;
        }
        let pinned = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let st_entry_end = st_clock();
        if let (Some(end), Some(start)) = (st_entry_end, st_entry_start) {
            st_add(&ST_ENTRY, end.duration_since(start).as_nanos() as u64);
        }
        st_add(&ST_COUNT, 1);
        let result = {
            let txn = self.txn.as_mut().expect("transaction ensured");
            let sequence_currval = &mut self.sequence_currval;
            Self::execute_statement(
                &StatementEnv {
                    engine: &self.engine,
                    config: &self.config,
                    catalog: &pinned,
                    catalog_pin: &pinned,
                    cancel: cancel.clone(),
                },
                txn,
                sequence_currval,
                &parsed,
                binds,
                PreparedQuery {
                    column_usage: query_usage.as_deref(),
                    simple_plan,
                    instr: &self.instrumentation,
                },
            )
        };
        let st_exec_end = st_clock();
        st_add(&ST_EXEC, st_elapsed(st_entry_end));
        if result.is_ok() {
            // A successful statement may have lazily created interval
            // partitions in committed mini-transactions; fold those additive
            // additions into this transaction's pin before the next read.
            self.merge_additive_partitions();
        }
        if self.instrumentation.controls.force_base_scan != saved_controls.force_base_scan
            && let Some(instr) = std::sync::Arc::get_mut(&mut self.instrumentation)
        {
            instr.controls = saved_controls;
        }
        self.pending_statement_frame = None;
        let autocommit_active = self.effective_autocommit();
        let txn = self.txn.as_mut().expect("transaction ensured");
        match result {
            Ok((mut result, physical_partitions)) => {
                if let Err(error) = txn.commit_statement_frame(frame_token) {
                    self.poisoned = true;
                    return Err(error);
                }
                if is_ddl {
                    // The private DDL transaction commits through the owned
                    // exclusive admission â€” never the ordinary path â€” and the
                    // guard rides the completion hook into the publication
                    // cut (E1). After this point the session is idle: the
                    // precommit and this commit finished everything.
                    let ddl_txn = self.txn.take().expect("DDL transaction ensured");
                    self.ddl_private_txn = false;
                    self.pinned_catalog = None;
                    self.txn_scope = TxnScope::Idle;
                    let admission = schema_write.take().expect("DDL admission held");
                    let ddl_commit = self.commit_ddl_private(ddl_txn, admission);
                    if let Err(error) = &ddl_commit {
                        if matches!(
                            error,
                            DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                        ) {
                            self.invalidated = true;
                        }
                        return Err(ddl_commit.expect_err("error branch"));
                    }
                    // Physical unlinking is deliberately post-commit. If the
                    // catalog-removal commit fails, these files still belong to
                    // the surviving catalog object and must not be touched.
                    for partition in physical_partitions {
                        if let Err(error) =
                            self.engine.inner.storage.mark_partition_dropped(partition)
                        {
                            tracing::warn!(
                                partition,
                                %error,
                                "committed DROP could not unlink a physical partition"
                            );
                        }
                    }
                } else if self.effective_autocommit() {
                    self.commit()?;
                }
                // A streaming cursor inherits the statement's cancellation
                // generation (P3.1.3): the session slot keeps the signal
                // installed so a client break mid-stream reaches the cursor's
                // executors; ownership of clearing the slot transfers to the
                // cursor guard, which clears generation-matched on drop.
                if let StatementOutput::Stream { cancel: slot, .. } = &mut result
                    && let Some(flag) = cancel.flag_arc()
                {
                    *slot = Some(crate::prepared::CursorCancelGuard::new(
                        self.cancel_handle.clone(),
                        flag,
                    ));
                    slot_guard.disarm();
                }
                st_add(&ST_CLOSE, st_elapsed(st_exec_end));
                Ok(result)
            }
            Err(error) => {
                if is_ddl {
                    // Failed DDL discards its whole private transaction in
                    // every autocommit mode (E1): frame, pin, scope and
                    // generation state all die here, and no boolean or
                    // half-staged catalog write can leak into a later commit.
                    // The completed precommit is deliberately untouched.
                    self.discard_ddl_private_txn();
                    return Err(error);
                }
                if autocommit_active {
                    // A failed autocommit statement rolls its whole transaction
                    // back (D3.6): the transaction only ever contained this
                    // statement, and discarding everything is the strongest
                    // atomicity guarantee available â€” even an undo failure is
                    // irrelevant because nothing in the buffer can survive.
                    self.rollback()?;
                    return Err(error);
                }
                match txn.rollback_statement_frame(frame_token) {
                    Ok(()) => Err(error),
                    Err(undo_error) => {
                        // Statement atomicity cannot be proved; the session must
                        // not continue applying writes on top of unknown state.
                        self.poisoned = true;
                        Err(undo_error)
                    }
                }
            }
        }
    }

    /// Compile a statement into a reusable prepared handle (P2). Preparation
    /// parses and validates once against the current catalog without reading
    /// user rows, evaluating defaults or sequences, writing anything or
    /// creating partitions: query output metadata comes from binding the
    /// plan and reading the executor schema without pulling a single row.
    /// DDL, transaction control and unsupported shapes are direct-only.
    pub fn prepare(&mut self, sql: &str) -> Result<crate::prepared::Prepared, DbError> {
        use crate::prepared::{
            ContextFingerprint, ParameterMeta, Prepared, ResultColumn, StatementKind,
        };

        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        let parsed = self.parse_statement_cached(&statements[0], &statements[0])?;
        let parameters = (0..parsed.bind_layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: None,
            })
            .collect();
        let pin = self.engine.inner.catalog.pin();
        let generation = pin.generation();
        let (kind, columns) = match &parsed.statement {
            Statement::Query(query) => {
                // Bind the physical plan once against a throwaway snapshot
                // purely for result metadata. The executor is dropped without
                // pulling a row, so no user data is read, nothing is written
                // and no partition is created.
                let mut probe = self.engine.inner.storage.begin()?;
                let nulls: Vec<Value> = vec![Value::Null; parsed.bind_layout.arity];
                let probe_frozen =
                    std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let ctx = ReadContext {
                    txn: &mut probe,
                    frozen: &probe_frozen,
                    catalog: &pin,
                    config: &self.config,
                    binds: &nulls,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    // Describe probes never pull a row; cancellation is
                    // irrelevant and the token is inert.
                    cancel: crate::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: None,
                    catalog_pin: None,
                };
                let planned = plan_query(query, &ctx)?;
                let schema = match &planned.deferred {
                    Some(deferred) => deferred.schema.clone(),
                    None => planned.exec.schema().to_vec(),
                };
                drop(planned);
                drop(probe);
                (
                    StatementKind::Query,
                    schema
                        .into_iter()
                        .map(|meta| ResultColumn { meta })
                        .collect::<Vec<_>>(),
                )
            }
            Statement::Insert(insert) => {
                let kind = if insert.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Update(update) => {
                let kind = if update.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Delete(delete) => {
                let kind = if delete.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "{} statements are direct-only and cannot be prepared; execute them as text",
                    statement_kind_name(other)
                )));
            }
        };
        let fingerprint = ContextFingerprint {
            dialect: self.config.dialect,
            schema: self.config.schema.clone(),
            empty_string_as_null: self.config.empty_string_as_null,
        };
        // Compile the reusable artifacts once here: the handle validation
        // (pinned generation equality) implies the simple plan's generation
        // check, so prepared re-execution skips every text-keyed lookup.
        let (simple_plan, column_usage) = match &parsed.statement {
            Statement::Query(query) => {
                let usage = Arc::new(analyze_query_column_usage(query, self.config.dialect));
                let plan = compile_simple_select(query, &pin, &self.config, &parsed.bind_layout)
                    .map(Arc::new);
                (plan, Some(usage))
            }
            _ => (None, None),
        };
        Ok(Prepared::new(crate::prepared::CompiledParts {
            sql: statements[0].clone(),
            parsed,
            simple_plan,
            column_usage,
            engine: Arc::clone(&self.engine.inner),
            generation,
            fingerprint,
            description: crate::prepared::Description {
                parameters,
                columns,
                kind,
            },
        }))
    }

    /// Execute a prepared handle with argument values (P2). Engine identity,
    /// context fingerprint and schema generation are validated before any
    /// data access; a stale handle fails before any side effect and must be
    /// re-prepared and re-described.
    pub fn execute_prepared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.repair_pending_statement()?;
        self.execute_prepared_inner(stmt, args)
    }

    /// The repair-free interior of execute_prepared. `execute_many` drives
    /// its rows through this path: repair exists for futures DROPPED between
    /// operations, and a live batch driving its own statements is precisely
    /// not that â€” re-entering repair here would destroy the batch's own
    /// undo scope while the batch is still running (E2).
    fn execute_prepared_inner(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        let compiled = &stmt.inner;
        if !Arc::ptr_eq(&compiled.engine, &self.engine.inner) {
            return Err(DbError::Internal(
                "prepared statement belongs to a different engine; forked template children and other databases must prepare their own handles".into(),
            ));
        }
        if compiled.fingerprint.dialect != self.config.dialect
            || compiled.fingerprint.schema != self.config.schema
            || compiled.fingerprint.empty_string_as_null != self.config.empty_string_as_null
        {
            return Err(DbError::Unsupported(
                "prepared statement was compiled under a different session context (dialect, schema or empty-string policy); re-prepare it".into(),
            ));
        }
        let pinned_generation = self
            .pinned_catalog
            .as_ref()
            .map(|pin| pin.generation())
            .unwrap_or_else(|| self.engine.inner.catalog.generation());
        if compiled.generation != pinned_generation {
            return Err(DbError::Internal(format!(
                "stale prepared statement: compiled at catalog generation {} but the transaction pins {}; re-prepare and re-describe",
                compiled.generation, pinned_generation
            )));
        }
        let layout = &compiled.parsed.bind_layout;
        if args.len() != layout.arity {
            return Err(DbError::TypeMismatch(format!(
                "statement requires exactly {} bind values, but {} were supplied",
                layout.arity,
                args.len()
            )));
        }
        if args
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        let result = self
            .execute_parsed_core_with(
                &compiled.sql,
                Arc::clone(&compiled.parsed),
                args,
                compiled.column_usage.clone(),
                compiled.simple_plan.clone(),
            )?;
        let status = crate::prepared::SessionStatus {
            in_transaction: self.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: 0,
        };
        let outcome = match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::streaming(
                schema, exec, cancel,
            )),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::from_parts(schema, rows))
            }
            StatementOutput::Done(DoneOutput::Affected(affected)) => match stmt.describe().kind {
                crate::prepared::StatementKind::Mutation
                | crate::prepared::StatementKind::MutationReturning => {
                    crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                        affected,
                        matched: None,
                        changed: None,
                        generated_id: None,
                        outputs: Vec::new(),
                    })
                }
                _ => crate::prepared::Outcome::Command,
            },
        };
        Ok(crate::prepared::Execution { outcome, status })
    }

    /// Execute one mutation shape for many argument rows atomically (P2):
    /// one statement undo scope across the batch, one commit on complete
    /// success in autocommit mode, no partial application. On the first
    /// failure the original error is returned with the zero-based row index
    /// and every batch effect is undone; independent sequence allocations
    /// persist, matching ordinary statement atomicity.
    pub fn execute_many(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: &[Vec<Value>],
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure> {
        use crate::prepared::StatementKind;
        if !matches!(stmt.describe().kind, StatementKind::Mutation) {
            return Err(crate::prepared::BatchFailure {
                row: 0,
                error: DbError::Unsupported(
                    "execute_many supports one mutation without RETURNING".into(),
                ),
            });
        }
        if rows.is_empty() {
            return Ok(crate::prepared::MutationResult {
                affected: 0,
                matched: None,
                changed: None,
                generated_id: None,
                outputs: Vec::new(),
            });
        }
        // Validate shape up front: every row must satisfy the arity contract
        // before any row executes.
        let arity = stmt.inner.parsed.bind_layout.arity;
        for (index, args) in rows.iter().enumerate() {
            if args.len() != arity {
                return Err(crate::prepared::BatchFailure {
                    row: index,
                    error: DbError::TypeMismatch(format!(
                        "statement requires exactly {} bind values, but row {} supplies {}",
                        arity,
                        index,
                        args.len()
                    )),
                });
            }
        }
        self.repair_pending_statement()
            .map_err(|error| crate::prepared::BatchFailure { row: 0, error })?;
        // Batch undo scope: one statement frame spanning all rows. Autocommit
        // is suppressed for the inner statements so nothing commits
        // mid-batch; the batch commits once at the end when autocommit is
        // effective.
        let autocommit = self.effective_autocommit();
        self.ensure_txn()
            .map_err(|error| crate::prepared::BatchFailure { row: 0, error })?;
        if self.txn_scope == TxnScope::Idle {
            self.txn_scope = TxnScope::Implicit;
        }
        let batch_frame = self
            .txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        self.pending_statement_frame = None;
        self.batch_scope = Some(batch_frame);
        let mut affected_total = 0u64;
        let mut failure: Option<crate::prepared::BatchFailure> = None;
        // E9d fast path: a single-row VALUES insert drives the whole batch
        // through one compiled program â€” table resolution, target columns and
        // default expressions compile once, and rows share one statement
        // scope instead of a full prepared dispatch per row. Eligibility is
        // exact; every other shape falls back to per-row dispatch.
        let insert_ast = match &stmt.inner.parsed.statement {
            Statement::Insert(insert) if batch_insert_eligible(insert) => Some(insert.clone()),
            _ => None,
        };
        if let Some(insert) = insert_ast {
            let layout = stmt.inner.parsed.bind_layout.clone();
            let batch_result = self.drive_insert_batch(stmt, &insert, rows, &layout);
            match batch_result {
                Ok(affected) => affected_total = affected,
                Err(batch_failure) => failure = Some(batch_failure),
            }
        } else {
            for (index, args) in rows.iter().enumerate() {
                // Executor fairness across long batches (G): each row is one
                // statement generation, so cancellation is observed inside
                // the row in flight when the break lands â€” but the loop
                // itself must yield or the wire task never gets to read the
                // break packet off the socket in the first place.
                if index % 256 == 0 && index != 0 {
                    std::thread::yield_now();
                }
                match self.execute_prepared_inner(stmt, args) {
                    Ok(execution) => {
                        if let crate::prepared::Outcome::Mutation(mutation) = execution.outcome {
                            affected_total = affected_total.saturating_add(mutation.affected);
                        }
                    }
                    Err(error) => {
                        failure = Some(crate::prepared::BatchFailure { row: index, error });
                        break;
                    }
                }
            }
        }
        self.batch_scope = None;
        let txn = self.txn.as_mut().expect("transaction ensured");
        match failure {
            Some(failure) => {
                if let Err(undo_error) = txn.rollback_statement_frame(batch_frame) {
                    self.poisoned = true;
                    return Err(crate::prepared::BatchFailure {
                        row: failure.row,
                        error: undo_error,
                    });
                }
                // Rolling back the batch frame leaves the transaction empty;
                // an implicit autocommit transaction has no reason to exist.
                if autocommit {
                    let _ = self.rollback();
                }
                Err(failure)
            }
            None => {
                if let Err(error) = txn.commit_statement_frame(batch_frame) {
                    self.poisoned = true;
                    return Err(crate::prepared::BatchFailure { row: 0, error });
                }
                if autocommit && let Err(error) = self.commit() {
                    return Err(crate::prepared::BatchFailure { row: 0, error });
                }
                Ok(crate::prepared::MutationResult {
                    affected: affected_total,
                    matched: None,
                    changed: None,
                    generated_id: None,
                    outputs: Vec::new(),
                })
            }
        }
    }

    /// E9d batch driver: compile the insert program once, allocate hidden
    /// rowids in one block, then bind, evaluate and write each input row
    /// inside the caller's batch statement frame. The first failing row
    /// stops the batch with its exact index; undo of every earlier row is
    /// the caller's batch-frame rollback, matching per-row dispatch exactly.
    fn drive_insert_batch(
        &mut self,
        stmt: &crate::prepared::Prepared,
        insert: &sqlparser::ast::Insert,
        rows: &[Vec<Value>],
        layout: &crate::params::BindLayout,
    ) -> Result<u64, crate::prepared::BatchFailure> {
        // The per-row dispatch validation gates, hoisted: they are
        // per-statement constants, so one check covers the whole batch.
        let validation = (|| {
            let compiled = &stmt.inner;
            if !std::sync::Arc::ptr_eq(&compiled.engine, &self.engine.inner) {
                return Err(DbError::Internal(
                    "prepared statement belongs to a different engine; forked template children and other databases must prepare their own handles".into(),
                ));
            }
            if compiled.fingerprint.dialect != self.config.dialect
                || compiled.fingerprint.schema != self.config.schema
                || compiled.fingerprint.empty_string_as_null != self.config.empty_string_as_null
            {
                return Err(DbError::Unsupported(
                    "prepared statement was compiled under a different session context (dialect, schema or empty-string policy); re-prepare it".into(),
                ));
            }
            Ok(())
        })();
        if let Err(error) = validation {
            return Err(crate::prepared::BatchFailure { row: 0, error });
        }
        let pinned = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        if stmt.inner.generation != pinned.generation() {
            return Err(crate::prepared::BatchFailure {
                row: 0,
                error: DbError::Internal(format!(
                    "stale prepared statement: compiled at catalog generation {} but the transaction pins {}; re-prepare and re-describe",
                    stmt.inner.generation,
                    pinned.generation()
                )),
            });
        }
        let program = crate::dml::InsertProgram::compile(&pinned, &self.config, insert).map_err(
            |error| crate::prepared::BatchFailure { row: 0, error },
        )?;
        // Hidden rowids allocate in one block for the whole batch, exactly as
        // a multi-row VALUES statement allocates once per statement.
        let first_rowid = if program.needs_rowid && !rows.is_empty() {
            Some(
                crate::catalog::allocate_table_rowids(
                    &self.engine.inner.storage,
                    program.table.id,
                    u64::try_from(rows.len()).map_err(|_| crate::prepared::BatchFailure {
                        row: 0,
                        error: DbError::Internal("insert row count overflow".into()),
                    })?,
                )
                .map_err(|error| crate::prepared::BatchFailure { row: 0, error })?,
            )
        } else {
            None
        };
        let (cancel, signal) = crate::cancel::Cancel::new();
        self.cancel_handle.install(signal);
        let _slot_guard = CancelSlotGuard(Some(self.cancel_handle.clone()));
        let has_sequence = insert_values_has_sequence(insert);
        let mut affected = 0u64;
        for (index, args) in rows.iter().enumerate() {
            // Cancellation + executor fairness at the batch level (G): the
            // batch is one cancellation scope â€” a client break mid-batch
            // aborts the batch, and long batches yield so the wire task
            // racing the break can observe it at all. The token was always
            // installed for this purpose; wiring it is the fix.
            if index % 256 == 0 {
                cancel
                    .check()
                    .map_err(|error| crate::prepared::BatchFailure { row: index, error })?;
                if index != 0 {
                    std::thread::yield_now();
                }
            }
            let row_result = self
                .drive_insert_batch_row(
                    insert,
                    &program,
                    &pinned,
                    args,
                    layout,
                    first_rowid,
                    index,
                    has_sequence,
                );
            match row_result {
                Ok(()) => affected += 1,
                Err(error) => {
                    return Err(crate::prepared::BatchFailure { row: index, error });
                }
            }
            // Interval partitions created lazily by this row fold into the
            // transaction pin before the next row resolves its target.
            self.merge_additive_partitions();
        }
        Ok(affected)
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_insert_batch_row(
        &mut self,
        insert: &sqlparser::ast::Insert,
        program: &crate::dml::InsertProgram,
        pinned: &std::sync::Arc<crate::catalog::CatalogState>,
        args: &[Value],
        layout: &crate::params::BindLayout,
        first_rowid: Option<i64>,
        index: usize,
        has_sequence: bool,
    ) -> Result<(), DbError> {
        use crate::dml::InputCell;
        let Some(source) = &insert.source else {
            return Err(DbError::Syntax("INSERT requires a source query".into()));
        };
        let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
            return Err(DbError::Unsupported(
                "batch fast path requires INSERT VALUES".into(),
            ));
        };
        let ast_row = &values.rows[0];
        if ast_row.content.len() != program.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT row has {} values but target expects {}",
                ast_row.content.len(),
                program.target_columns.len()
            )));
        }
        // The bind-boundary validations of the ordinary dispatch apply per
        // row: non-finite floats can never enter storage, keys or
        // comparisons.
        if args
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        // Bind this row's values into the shared AST shape, then evaluate at
        // the row boundary. Sequence identities resolve once per row here â€”
        // binding rebuilds the tree per row â€” and allocation still happens
        // exactly once per row in first-use order (Q2.2).
        let mut binder = crate::expr::Binder::new(args, &self.config, layout);
        binder.allow_sequence_refs = true;
        let empty_scope = crate::expr::Scope::default();
        let mut cells: Vec<Option<crate::expr::BoundExpr>> = Vec::with_capacity(ast_row.content.len());
        for expr in &ast_row.content {
            if let sqlparser::ast::Expr::Identifier(ident) = expr
                && ident.quote_style.is_none()
                && ident.value.eq_ignore_ascii_case("DEFAULT")
            {
                cells.push(None);
                continue;
            }
            cells.push(Some(binder.bind(expr, &empty_scope)?));
        }
        let bound: Vec<crate::expr::BoundExpr> =
            cells.iter().filter_map(|cell| cell.clone()).collect();
        let bound = if has_sequence {
            crate::seqproj::resolve_dml_sequence_refs(bound, pinned)?
        } else {
            bound
        };
        let materialized = crate::seqproj::allocate_for_row_exprs(
            &self.engine.inner.storage,
            pinned,
            &bound,
            &mut self.sequence_currval,
        )?;
        let mut expr_iter = materialized.iter();
        let empty_row = Row::new(Vec::new());
        let mut input = Vec::with_capacity(ast_row.content.len());
        for cell in &cells {
            match cell {
                None => input.push(InputCell::DefaultKeyword),
                Some(_) => {
                    let expr = expr_iter.next().expect("one materialized per expr");
                    input.push(InputCell::Supplied(expr.eval(&empty_row, None)?));
                }
            }
        }
        let rowid = first_rowid.map(|first| {
            first
                .checked_add(i64::try_from(index).expect("batch row index fits i64"))
                .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))
        }).transpose()?;
        let row = program
            .prepare_row(
                &self.engine.inner.storage,
                pinned,
                &input,
                rowid,
                &mut self.sequence_currval,
            )?;
        let txn = self.txn.as_mut().expect("batch transaction ensured");
        let partition = crate::rowstore::find_or_create_partition(
            txn,
            &self.engine.inner.storage,
            pinned,
            self.engine.inner.catalog.as_ref(),
            &program.table,
            &row,
        )?;
        crate::rowstore::write_row_and_indexes_visible(
            txn,
            pinned,
            &program.table,
            partition.id,
            &row,
        )?;
        Ok(())
    }

    /// Repair a statement frame left behind by a cancelled execution and
    /// enforce the poisoned-session contract. Runs synchronously at the entry
    /// of every session operation so no partial write can be observed or
    /// committed, regardless of how the previous future was dropped.
    fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        if self.invalidated {
            return Err(DbError::Internal(
                "session is invalidated because a commit outcome is unknown; close it instead of retrying".into(),
            ));
        }
        if self.poisoned {
            return Err(DbError::Internal(
                "session is poisoned because statement atomicity could not be proved;                  roll back the transaction before continuing"
                    .into(),
            ));
        }
        // A commit accepted before its driving future dropped has its
        // outcome receiver installed here (E2). Settle it before anything
        // else: a committed or rejected outcome is a consistent resolution
        // either way â€” the transaction was consumed at commit entry â€” while
        // an undecidable outcome invalidates the session instead of letting
        // anyone guess. When the outcome is still in flight, settle by
        // waiting: the coordinator resolves every accepted commit exactly
        // once, so this cannot hang outside coordinator shutdown, which
        // itself surfaces as an unknown outcome.
        if self.pending_commit.is_some() {
            let settled = match self.pending_commit.as_mut() {
                Some(waiter) => match waiter.try_settle() {
                    Some(outcome) => Some(outcome),
                    None => Some(waiter.wait()),
                },
                None => None,
            };
            self.pending_commit = None;
            if let Some(Err(error)) = settled
                && matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                )
            {
                self.invalidated = true;
                return Err(DbError::Internal(
                    "session is invalidated because a commit outcome is unknown; close it instead of retrying".into(),
                ));
            }
        }
        // A dropped DDL execute leaves its private transaction behind; the
        // admission guard dropped with the future, so the staged catalog
        // writes can never legitimately publish. Discard the transaction
        // wholesale before any operation â€” including COMMIT â€” can consume it.
        // The completed Oracle precommit is deliberately untouched.
        if self.ddl_private_txn {
            self.discard_ddl_private_txn();
        }
        if let Some(token) = self.pending_statement_frame.take()
            && let Some(txn) = self.txn.as_mut()
            && let Err(error) = txn.rollback_statement_frame(token)
        {
            self.poisoned = true;
            return Err(error);
        }
        // A dropped execute_many leaves its outer batch scope behind
        // together with the autocommit suppression mode. The inner frame â€”
        // if any â€” is already undone above; the batch frame sits below it in
        // the savepoint stack and undoes every row effect of the batch while
        // preserving work the user committed to the transaction before the
        // batch started. Both undos run here, synchronously, before any
        // subsequent operation â€” including COMMIT and SAVEPOINT â€” can
        // observe or finalize partial batch writes (C).
        if let Some(batch_frame) = self.batch_scope.take()
            && let Some(txn) = self.txn.as_mut()
            && let Err(error) = txn.rollback_statement_frame(batch_frame)
        {
            self.poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    fn execute_statement(
        env: &StatementEnv<'_>,
        txn: &mut Transaction,
        sequence_currval: &mut crate::seqproj::SequenceCurrval,
        parsed: &ParsedStatement,
        binds: &[Value],
        prepared_query: PreparedQuery<'_>,
    ) -> Result<(StatementOutput, Vec<u64>), DbError> {
        let engine = env.engine;
        let config = env.config;
        let catalog_state = env.catalog;
        // Statement-level read consistency (P3.1.3): scan operators read one
        // frozen position captured at statement start; the capture is lazy per
        // branch so the simple OLTP fast path (which scans directly) does not
        // pay for it. Writes the statement itself performs never feed back
        // into its scans.
        match &parsed.statement {
            // MySQL SHOW meta-grammar (architecture invariant 3, dialect
            // frontend): executes over canonical catalog state through the
            // MySQL system provider module. Oracle sessions never reach
            // this â€” sqlparser's Oracle dialect does not even produce these
            // statement shapes, and the gate is explicit regardless.
            Statement::ShowTables { .. } | Statement::ShowColumns { .. } | Statement::ShowCreate { .. }
                if matches!(config.dialect, crate::Dialect::MySql) =>
            {
                let (schema, rows) = crate::sysrel::mysql::execute_show(
                    &parsed.statement,
                    catalog_state,
                    &config.schema,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Rows { schema, rows }),
                    Vec::new(),
                ))
            }
            Statement::Query(query) => {
                let instr = prepared_query.instr;
                if let Some(plan) = prepared_query.simple_plan
                    && plan.catalog_generation == catalog_state.generation()
                    && plan.uniquely_bounded
                {
                    instr.stats.count(&instr.stats.simple_selects, 1);
                    let (schema, rows) = execute_simple_select(
                        &plan,
                        txn,
                        catalog_state,
                        config,
                        binds,
                        Some(instr),
                        &env.cancel,
                    )?;
                    return Ok((
                        StatementOutput::Done(DoneOutput::Rows { schema, rows }),
                        Vec::new(),
                    ));
                }
                instr.stats.count(&instr.stats.generic_selects, 1);
                let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
                let ctx = ReadContext {
                    txn,
                    frozen: &frozen,
                    catalog: catalog_state,
                    config,
                    binds,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: Some(std::sync::Arc::clone(instr)),
                    cancel: env.cancel.clone(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: Some(env.engine.inner.storage.clone()),
                    catalog_pin: Some(env.catalog_pin.clone()),
                };
                let planned = if let Some(usage) = prepared_query.column_usage {
                    plan_query_with_column_usage(query, &ctx, usage)?
                } else {
                    plan_query(query, &ctx)?
                };
                let crate::planner::PlannedQuery { exec, deferred } = planned;
                if let Some(deferred) = deferred {
                    // Sequence-projection queries allocate values across the
                    // whole input before projecting; they stay materialized.
                    let (_, input_rows) = collect(exec)?;
                    let rows = crate::seqproj::evaluate_deferred_projection(
                        &engine.inner.storage,
                        catalog_state,
                        &deferred,
                        input_rows,
                        sequence_currval,
                    )?;
                    return Ok((
                        StatementOutput::Done(DoneOutput::Rows {
                            schema: deferred.schema.clone(),
                            rows,
                        }),
                        Vec::new(),
                    ));
                }
                // Plain planned queries stream (P3.1.3): the operator tree
                // owns its frozen read position and escapes into the cursor.
                let schema = exec.schema().to_vec();
                Ok((
                    StatementOutput::Stream {
                        exec,
                        schema,
                        cancel: None,
                    },
                    Vec::new(),
                ))
            }
            Statement::Explain {
                analyze,
                verbose: _,
                query_plan: _,
                estimate,
                statement,
                format,
                options,
                ..
            } => {
                if *analyze || *estimate || format.is_some() || options.is_some() {
                    return Err(DbError::Unsupported(
                        "EXPLAIN ANALYZE/ESTIMATE and output formats are not supported".into(),
                    ));
                }
                let Statement::Query(query) = statement.as_ref() else {
                    return Err(DbError::Unsupported(
                        "EXPLAIN currently supports SELECT queries".into(),
                    ));
                };
                let trace = std::sync::Mutex::new(Vec::new());
                {
                    let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
                    let ctx = ReadContext {
                        txn,
                        frozen: &frozen,
                        catalog: catalog_state,
                        config,
                        binds,
                        layout: &parsed.bind_layout,
                        partition_trace: Some(&trace),
                        explain_only: true,
                        view_path: &[],
                        instr: Some(std::sync::Arc::clone(prepared_query.instr)),
                        cancel: env.cancel.clone(),
                        subquery_outer: None,
                        outer_used_out: None,
                        storage: Some(env.engine.inner.storage.clone()),
                        catalog_pin: Some(env.catalog_pin.clone()),
                    };
                    // Build and validate the ordinary physical plan, including
                    // access-path selection and pruning, but do not pull rows.
                    drop(plan_query(query, &ctx)?);
                }
                let trace = trace
                    .into_inner()
                    .unwrap_or_else(|error| error.into_inner());
                let mut lines = vec!["TRIXDB QUERY PLAN".to_string()];
                if trace.is_empty() {
                    lines.push("NO PHYSICAL TABLE SCAN".to_string());
                }
                for scan in trace {
                    let names = if scan.selected_partition_names.is_empty() {
                        "<none>".to_string()
                    } else {
                        scan.selected_partition_names.join(",")
                    };
                    lines.push(format!(
                        "PARTITION SCAN table={}.{} selected_partitions={} total_partitions={} partitions={}",
                        scan.schema,
                        scan.table,
                        scan.selected_partitions,
                        scan.total_partitions,
                        names
                    ));
                }
                let rows = lines
                    .into_iter()
                    .map(|line| Row::new(vec![Value::Varchar(line)]))
                    .collect();
                Ok((
                    StatementOutput::Done(DoneOutput::Rows {
                        schema: vec![ColumnMeta::new(
                            "PLAN_OUTPUT",
                            DataType::Varchar {
                                max_len: Some(4000),
                            },
                            false,
                        )],
                        rows,
                    }),
                    Vec::new(),
                ))
            }
            Statement::Insert(statement) => {
                let affected = insert(
                    txn,
                    &crate::dml::WriteEnv {
                        storage: &engine.inner.storage,
                        catalog: catalog_state,
                        live_catalog: engine.inner.catalog.as_ref(),
                        cancel: env.cancel.clone(),
                    },
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                    sequence_currval,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Update(statement) => {
                let affected = update(
                    txn,
                    &crate::dml::WriteEnv {
                        storage: &engine.inner.storage,
                        catalog: catalog_state,
                        live_catalog: engine.inner.catalog.as_ref(),
                        cancel: env.cancel.clone(),
                    },
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                    sequence_currval,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Delete(statement) => {
                let affected = delete(
                    txn,
                    catalog_state,
                    config,
                    crate::params::BindInputs::new(binds, &parsed.bind_layout),
                    statement,
                    &env.cancel,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::CreateTable(create) => {
                create_table(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    create,
                    parsed.partition_clause.as_ref(),
                )?;
                // The cache is rebuilt from committed catalog state after the
                // implicit DDL commit. Installing objects here would expose
                // them before commit and risk phantoms if commit failed.
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateView(create) => {
                create_view(txn, &engine.inner.storage, catalog_state, config, create)?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateIndex(create) => {
                create_index(
                    txn,
                    catalog_state,
                    config,
                    create,
                    engine.inner.unique_build_budget,
                    &env.cancel,
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateSequence {
                temporary,
                if_not_exists,
                name,
                data_type,
                sequence_options,
                owned_by,
            } => {
                create_sequence(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    *temporary,
                    *if_not_exists,
                    name,
                    data_type.as_ref(),
                    sequence_options,
                    owned_by.as_ref(),
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::Drop {
                object_type,
                if_exists,
                names,
                ..
            } => {
                let dropped =
                    drop_object(txn, catalog_state, config, object_type, *if_exists, names)?;
                let physical_partitions = dropped
                    .iter()
                    .flat_map(|object| object.physical_partitions.iter().copied())
                    .collect();
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(0)),
                    physical_partitions,
                ))
            }
            Statement::AlterTable(alter) => {
                if alter.operations.len() != 1 {
                    return Err(DbError::Unsupported(
                        "ALTER TABLE supports one partition operation at a time".into(),
                    ));
                }
                match &alter.operations[0] {
                    sqlparser::ast::AlterTableOperation::DropPartitions {
                        partitions,
                        if_exists,
                    } => {
                        let physical_partitions = drop_table_partitions(
                            txn,
                            catalog_state,
                            config,
                            &alter.name,
                            partitions,
                            *if_exists,
                        )?;
                        Ok((
                            StatementOutput::Done(DoneOutput::Affected(0)),
                            physical_partitions,
                        ))
                    }
                    other => Err(DbError::Unsupported(format!(
                        "unsupported ALTER TABLE operation `{other}`"
                    ))),
                }
            }
            Statement::Truncate(truncate) => {
                if truncate.table_names.len() != 1
                    || truncate.table_names[0].only
                    || truncate.table_names[0].has_asterisk
                {
                    return Err(DbError::Unsupported(
                        "TRUNCATE supports exactly one plain table name".into(),
                    ));
                }
                let affected = truncate_table_partitions(
                    txn,
                    catalog_state,
                    config,
                    &truncate.table_names[0].name,
                    truncate.partitions.as_deref(),
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Analyze(analyze) => {
                // ANALYZE gathers optimizer statistics. Statistics are cost
                // inputs only â€” they never change query results â€” and this
                // engine's planner does not consume them, so the statement
                // is a semantic no-op here rather than invented data. The
                // named table must still resolve, exactly like Oracle's
                // ORA-00942 for a missing object; dictionary statistics
                // columns honestly remain NULL.
                let Some(table_name) = &analyze.table_name else {
                    return Err(DbError::Unsupported(
                        "ANALYZE without a table target is not supported".into(),
                    ));
                };
                let parts = &table_name.0;
                let (schema, name) = match parts.as_slice() {
                    [one] => {
                        let ident = one.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        (
                            config.schema.clone(),
                            crate::ident::normalize_ident(ident, config.dialect),
                        )
                    }
                    [schema_part, name_part] => {
                        let schema_ident = schema_part.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        let name_ident = name_part.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        (
                            crate::ident::normalize_ident(schema_ident, config.dialect),
                            crate::ident::normalize_ident(name_ident, config.dialect),
                        )
                    }
                    _ => {
                        return Err(DbError::Unsupported(
                            "too many qualification parts in ANALYZE table name".into(),
                        ));
                    }
                };
                if catalog_state.table(&schema, &name).is_none() {
                    return Err(DbError::TableNotFound(format!("{schema}.{name}")));
                }
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(0)),
                    Vec::new(),
                ))
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported SQL statement `{other}`"
            ))),
        }
    }

    /// MySQL START TRANSACTION (D3.6): finish the active transaction first,
    /// then enter Explicit scope where autocommit is suspended. The storage
    /// snapshot itself still opens lazily at the first ordinary statement.
    /// Oracle has no such statement; transaction characteristics outside
    /// the one supported model are explicit errors that change nothing.
    fn start_transaction(
        &mut self,
        modes: &[sqlparser::ast::TransactionMode],
    ) -> Result<(), DbError> {
        if matches!(self.config.dialect, crate::Dialect::Oracle) {
            return Err(DbError::Unsupported(
                "START TRANSACTION is MySQL syntax; Oracle transactions begin implicitly".into(),
            ));
        }
        let supported = modes.iter().all(|mode| {
            matches!(
                mode,
                sqlparser::ast::TransactionMode::AccessMode(
                    sqlparser::ast::TransactionAccessMode::ReadWrite
                )
            )
        });
        if !supported {
            return Err(DbError::Unsupported(
                "transaction characteristics are not supported; the engine provides one read-write snapshot transaction model".into(),
            ));
        }
        self.repair_pending_statement()?;
        // MySQL semantics: START TRANSACTION implicitly commits any active
        // transaction. The commit finishing the transaction returns the
        // scope to Idle; the explicit scope begins only if that succeeds.
        self.commit()?;
        self.txn_scope = TxnScope::Explicit;
        Ok(())
    }

    /// MySQL `SET autocommit = 0|1` (D3.6). Switching to 1 commits the
    /// active transaction first and flips the configured flag only when the
    /// commit succeeds; switching to 0 changes the session setting without
    /// opening an eager transaction.
    fn set_autocommit(&mut self, values: &[sqlparser::ast::Expr]) -> Result<(), DbError> {
        if matches!(self.config.dialect, crate::Dialect::Oracle) {
            return Err(DbError::Unsupported(
                "SET autocommit is MySQL syntax".into(),
            ));
        }
        let enabled = match values {
            [sqlparser::ast::Expr::Value(v)] => match &v.value {
                sqlparser::ast::Value::Number(n, _) if n == "1" => true,
                sqlparser::ast::Value::Number(n, _) if n == "0" => false,
                sqlparser::ast::Value::Boolean(b) => *b,
                _ => return Err(DbError::Unsupported("autocommit accepts only 0/1".into())),
            },
            _ => {
                return Err(DbError::Unsupported(
                    "autocommit accepts a single 0/1 value".into(),
                ));
            }
        };
        self.repair_pending_statement()?;
        if enabled {
            // Commit first; the flag flips only if the commit succeeds.
            self.commit()?;
            self.config.autocommit = true;
        } else {
            self.config.autocommit = false;
        }
        Ok(())
    }

    /// Effective autocommit (D3.6): the configured flag suspended by an
    /// explicit START TRANSACTION scope.
    fn effective_autocommit(&self) -> bool {
        // The batch scope is an execution mode, not configuration: inner
        // statements of execute_many must never commit mid-batch (C). The
        // mode is repaired away with the batch frame itself if the driving
        // future is dropped, so no operation can observe stale suppression.
        self.config.autocommit && self.txn_scope != TxnScope::Explicit && self.batch_scope.is_none()
    }

    /// The isolation level every transaction on this session runs under
    /// (C4.3). Always `IsolationLevel::Snapshot` â€” see the type
    /// documentation for the exact guarantees and the write-skew caveat.
    pub fn isolation_level(&self) -> IsolationLevel {
        IsolationLevel::Snapshot
    }

    pub fn commit(&mut self) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        let Some(txn) = self.txn.take() else {
            // COMMIT with no active transaction still ends any explicit
            // scope: the transaction is over either way (D3.6).
            self.txn_scope = TxnScope::Idle;
            self.pinned_catalog = None;
            return Ok(());
        };
        self.pinned_catalog = None;
        // The transaction is finished by this commit in every outcome:
        // success publishes, failure either discards (ordinary error) or
        // invalidates the session (unknown outcome â€” no retry is safe).
        self.txn_scope = TxnScope::Idle;
        let commit_result = self.commit_txn_inner(txn);
        if let Err(error) = &commit_result
            && matches!(
                error,
                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
            )
        {
            self.invalidated = true;
        }
        commit_result
    }

    /// Discard a live private DDL transaction wholesale. Used both by the
    /// DDL failure path and by the drop fence at the next operation entry:
    /// the transaction only ever contains one incomplete statement's writes.
    fn discard_ddl_private_txn(&mut self) {
        self.ddl_private_txn = false;
        self.pending_statement_frame = None;
        self.batch_scope = None;
        self.pinned_catalog = None;
        self.txn_scope = TxnScope::Idle;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
    }

    /// Commit a private DDL transaction with its owned exclusive schema
    /// admission (E1). The guard is the only proof of exclusion â€” there is
    /// no session boolean â€” and it moves into the completion hook, so even
    /// if the caller's future is dropped after enqueue the exclusion covers
    /// validation through publication exactly. The catalog diff decodes
    /// fallibly before submission, and the generation bump rides the same
    /// publication cut as the diff.
    fn commit_ddl_private(
        &mut self,
        txn: trixdb_storage::Transaction,
        admission: WriteAdmissionGuard,
    ) -> Result<(), DbError> {
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        let catalog = self.engine.inner.catalog.as_ref().clone();
        let schema_generation = self.engine.inner.schema_generation.clone();
        let completion: trixdb_storage::CommitCompletion = Box::new(move || {
            if let Some(diff) = diff {
                catalog.publish_diff(diff);
            }
            schema_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            // The admission guard drops here â€” inside the publication cut â€”
            // so exclusion covers the entire publish, never just the call.
            drop(admission);
        });
        let waiter = txn.submit_commit(Some(completion))?;
        // Same ownership transfer as the ordinary path: the outcome survives
        // a dropped DDL future in the session, never in the wind (E2).
        self.pending_commit = Some(waiter);
        let result = self
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.pending_commit = None;
        result?;
        Ok(())
    }

    fn commit_txn_inner(&mut self, txn: trixdb_storage::Transaction) -> Result<(), DbError> {
        let has_work =
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty();
        if !has_work {
            // Read-only transactions carry nothing a schema change could
            // invalidate; their commit is a no-op at the coordinator.
            txn.commit()?;
            return Ok(());
        }
        // Shared admission across recheck and publication: DDL cannot slip a
        // destructive schema change between the validation and the apply.
        // The guard moves into the completion hook so cancellation of the
        // caller's future can never shorten the exclusion window (E1
        // ownership rule) â€” it is held by the coordinator until the commit
        // publishes or terminally fails.
        let read_admission = self
            .engine
            .inner
            .schema_admission
            .read_owned();
        let current = self
            .engine
            .inner
            .schema_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if current != self.txn_generation {
            // Stale writer: reads and writes were shaped by object definitions
            // a destructive DDL replaced. Discard the buffer; a fresh
            // transaction replays against the live schema.
            txn.rollback();
            return Err(DbError::SerializationConflict);
        }
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        if diff.is_some() {
            // Ordinary commits never carry catalog writes: DDL publishes only
            // through the owned-guard path. Reaching this arm means the write
            // buffer escaped the DDL flow â€” refuse rather than publish
            // without exclusion.
            txn.rollback();
            return Err(DbError::Internal(
                "catalog writes reached the ordinary commit path; transaction discarded".into(),
            ));
        }
        let completion: trixdb_storage::CommitCompletion = Box::new(move || {
            // No catalog state to publish for an ordinary write commit; the
            // hook exists to carry the admission guard into the publication
            // cut so exclusion holds validation-through-publication even if
            // the caller's future is dropped after enqueue.
            drop(read_admission);
        });
        let waiter = txn.submit_commit(Some(completion))?;
        // Installed before the first post-acceptance await: dropping this
        // future now can never lose the outcome â€” repair settles it (E2).
        self.pending_commit = Some(waiter);
        let result = self
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.pending_commit = None;
        result?;
        Ok(())
    }

    pub fn rollback(&mut self) -> Result<(), DbError> {
        if self.invalidated {
            return Err(DbError::Internal(
                "session is invalidated because a commit outcome is unknown; close it instead of retrying".into(),
            ));
        }
        self.pending_statement_frame = None;
        self.poisoned = false;
        self.txn_scope = TxnScope::Idle;
        self.pinned_catalog = None;
        self.ddl_private_txn = false;
        self.batch_scope = None;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
        // No catalog reload here (C3): rollback discards only uncommitted
        // write-buffer contents, which were never published, so committed
        // catalog state cannot have changed. Committed DDL and lazy
        // partition creation publish through their own reload paths, and
        // read consistency inside a transaction comes from the pin.
        Ok(())
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn
            .as_mut()
            .expect("transaction ensured")
            .savepoint(name);
        Ok(())
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn
            .as_mut()
            .expect("transaction ensured")
            .rollback_to_savepoint(name)?;
        // Savepoint rollback can undo DDL writes in the transaction buffer.
        // Rebuilding the committed cache and then re-adding cache-only objects
        // is intentionally conservative; statement-level use never performs DDL.
        Ok(())
    }
}

/// Human-readable statement family for precise direct-only prepare errors.
fn statement_kind_name(statement: &Statement) -> &'static str {
    match statement {
        Statement::CreateTable(_) => "CREATE TABLE",
        Statement::CreateView(_) => "CREATE VIEW",
        Statement::CreateIndex(_) => "CREATE INDEX",
        Statement::CreateSequence { .. } => "CREATE SEQUENCE",
        Statement::Drop { .. } => "DROP",
        Statement::AlterTable(_) => "ALTER TABLE",
        Statement::Truncate(_) => "TRUNCATE",
        Statement::Commit { .. } | Statement::Rollback { .. } => "transaction control",
        Statement::Savepoint { .. } | Statement::ReleaseSavepoint { .. } => "savepoint control",
        Statement::StartTransaction { .. } | Statement::Set(_) => "transaction control",
        Statement::Explain { .. } => "EXPLAIN",
        _ => "this",
    }
}

/// E9d eligibility: exactly one VALUES row, no ordering/limit/fetch â€” the
/// shape `execute_many` rows bind into. Everything else uses per-row
/// dispatch.
fn batch_insert_eligible(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    if source.order_by.is_some() || source.limit_clause.is_some() || source.fetch.is_some() {
        return false;
    }
    matches!(
        source.body.as_ref(),
        sqlparser::ast::SetExpr::Values(values) if values.rows.len() == 1
    )
}

/// Conservative AST scan: does any VALUES expression mention a sequence
/// pseudocolumn? Batches without one skip per-row resolution entirely.
/// Anything that could hide a nested reference counts as sequence-bearing;
/// resolution on reference-free trees is a pass-through, so conservative
/// `true` is always correct.
fn insert_values_has_sequence(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return false;
    };
    fn might_be_sequence(expr: &sqlparser::ast::Expr) -> bool {
        match expr {
            sqlparser::ast::Expr::Value(_) => false,
            sqlparser::ast::Expr::Identifier(ident) => {
                ident.value.eq_ignore_ascii_case("NEXTVAL")
                    || ident.value.eq_ignore_ascii_case("CURRVAL")
            }
            _ => true,
        }
    }
    values
        .rows
        .iter()
        .any(|row| row.content.iter().any(might_be_sequence))
}

