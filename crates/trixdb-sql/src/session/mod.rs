//! Public embedded engine, session, transaction, and result API.

mod account;
mod admission;
pub(crate) mod bind_types;
mod block;
pub mod execute;
mod mysql_stmt;
pub mod prepared;
mod temp;
pub mod txn;

#[cfg(feature = "test-support")]
pub use admission::AdmissionRecorder;
pub use admission::{AdmissionEvent, BatchPath};
use admission::{Authorized, Permit};
pub(crate) use execute::statement_kind_name;
pub(crate) use prepared::TextCache;
use txn::CommitSettlement;

use std::sync::{Arc, Mutex as StdMutex};

use trixdb_core::DbError;
use trixdb_storage::{Storage, Transaction, key_codec};

use crate::catalog::{Catalog, delete_partition_bucket_guard, scan_partitions};
use crate::config::{EngineOptions, LanguageState, SessionConfig};
use trixdb_rowstore::partition_runtime::{expired_partitions, retention_cutoff};

pub(crate) type EngineInnerToken = EngineInner;

pub(crate) struct EngineInner {
    pub(super) engine_id: u64,
    pub(super) storage: Storage,
    pub(super) catalog: Arc<Catalog>,
    /// Frontend compiler injected by the composition root. The engine never
    /// owns parser or dialect semantics; it compiles source through this port.
    pub(super) compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    pub(super) retention_lock: Arc<StdMutex<()>>,
    /// Schema admission gate. Destructive DDL takes it exclusive for the
    /// whole statement â€” pre-snapshot, backfill and commit â€” so no row write
    /// can commit between the backfill snapshot and publication. DML commits
    /// take it shared across generation recheck and commit publication, so a
    /// DDL cannot slip a destructive change between validation and apply.
    /// The coordinator never touches this gate.
    pub(super) schema_admission: Arc<SchemaAdmissionGate>,
    /// Monotonic destructive schema generation. In-memory by design:
    /// staleness is an intra-instance interleaving property, and no
    /// transaction can span a reopen. Bumped only while exclusive admission
    /// is held, never decremented or reused.
    pub(super) schema_generation: Arc<std::sync::atomic::AtomicU64>,
    janitor: StdMutex<Option<JanitorHandle>>,
    /// Explicit lifecycle state (G18.A/B): shutdown stops new sessions and
    /// maintenance; storage itself stays alive while any Engine clone
    /// (including a live Session) remains.
    lifecycle: EngineLifecycle,
    pub(super) unique_build_budget: usize,
    pub(super) sweep_barrier: std::sync::Arc<SweepBarrierSlot>,
}

struct EngineLifecycle {
    closed: std::sync::atomic::AtomicBool,
    active_sessions: std::sync::atomic::AtomicUsize,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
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
pub(super) struct SchemaAdmissionGate {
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

pub(super) struct ReadAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for ReadAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.readers -= 1;
        if state.readers == 0 {
            self.0.cvar.notify_all();
        }
    }
}

pub(super) struct WriteAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for WriteAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writer = false;
        self.0.cvar.notify_all();
    }
}

impl EngineInner {
    /// Stop and join the background maintenance janitor once. Idempotent and
    /// safe to call from close/shutdown and from final drop.
    fn stop_janitor(&self) {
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
    }
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        self.stop_janitor();
        // Close redb partition handles deterministically when the final Engine
        // clone is dropped. This is especially important on Windows, where a
        // lingering file lock prevents immediate reopening of the database.
        let _ = self.storage.close();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.engine
            .inner
            .lifecycle
            .active_sessions
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<EngineInner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("engine_id", &self.inner.engine_id)
            .finish_non_exhaustive()
    }
}

fn default_compiler() -> Arc<dyn trixdb_compiler_port::Compiler> {
    Arc::new(crate::compiler::SqlCompiler)
}

impl Engine {
    pub fn in_memory() -> Result<Self, DbError> {
        Self::in_memory_with_compiler(default_compiler())
    }

    pub fn in_memory_with_compiler(
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(Storage::in_memory()?, EngineOptions::default(), compiler)
    }

    pub fn in_memory_with_options(options: EngineOptions) -> Result<Self, DbError> {
        Self::in_memory_with_options_and_compiler(options, default_compiler())
    }

    pub fn in_memory_with_options_and_compiler(
        options: EngineOptions,
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(Storage::in_memory()?, options, compiler)
    }

    #[cfg(feature = "redb")]
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        let options = EngineOptions::default();
        Self::open_with_options(path, options)
    }

    #[cfg(feature = "redb")]
    pub fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
    ) -> Result<Self, DbError> {
        Self::open_with_options_and_compiler(path, options, default_compiler())
    }

    #[cfg(feature = "redb")]
    pub fn open_with_options_and_compiler(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        let (storage, _) =
            Storage::open_persistent(path, options.storage_layout, options.redb_durability)?;
        Self::new_with_options_and_compiler(storage, options, compiler)
    }

    /// Persistent storage layout selected for this engine, or `None` for
    /// memory/custom backends.
    pub fn storage_layout(&self) -> Option<trixdb_storage::StorageLayout> {
        self.inner.storage.layout()
    }

    pub fn new(storage: Storage) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(storage, EngineOptions::default(), default_compiler())
    }

    pub fn new_with_options(storage: Storage, options: EngineOptions) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(storage, options, default_compiler())
    }

    pub fn new_with_options_and_compiler(
        storage: Storage,
        options: EngineOptions,
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        let mut catalog = Catalog::load(&storage)?;
        if crate::catalog::assign_missing_owners(&storage, &catalog.pin())? != 0 {
            catalog = Catalog::load(&storage)?;
        }
        Ok(Self::with_catalog(storage, options, catalog, compiler))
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
            // Statistics and compiled caches are filled after publication;
            // the template takes its own so later parent activity cannot
            // reach it.
            let pin = Arc::new(catalog.pin().forked());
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
        Self::from_template_child_with_compiler(
            storage,
            options,
            catalog_state,
            default_compiler(),
        )
    }

    pub fn from_template_child_with_compiler(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<crate::catalog::CatalogState>,
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Result<Self, DbError> {
        let catalog = Catalog::from_pinned_state(catalog_state);
        Ok(Self::with_catalog(storage, options, catalog, compiler))
    }

    fn with_catalog(
        storage: Storage,
        options: EngineOptions,
        catalog: Catalog,
        compiler: Arc<dyn trixdb_compiler_port::Compiler>,
    ) -> Self {
        let inner = Arc::new(EngineInner {
            engine_id: crate::auth::next_engine_id(),
            storage,
            catalog: Arc::new(catalog),
            compiler,
            retention_lock: Arc::new(StdMutex::new(())),
            schema_admission: Arc::new(SchemaAdmissionGate::new()),
            schema_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            janitor: StdMutex::new(None),
            lifecycle: EngineLifecycle {
                closed: std::sync::atomic::AtomicBool::new(false),
                active_sessions: std::sync::atomic::AtomicUsize::new(0),
            },
            unique_build_budget: options.unique_build_budget,
            sweep_barrier: std::sync::Arc::new(StdMutex::new(None)),
        });
        #[cfg(not(target_arch = "wasm32"))]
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
                            trixdb_core::datetime::now_micros(),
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

    /// Open the embedded owner's session: it is not subject to privileges.
    /// See [`Engine::login`] for a created user.
    pub fn session(&self, mut config: SessionConfig) -> Session {
        if config.user.is_empty() {
            config.user = config.schema.clone();
        }
        let opened_dialect = config.dialect;
        let read_only = config.read_only;
        let closed = self
            .inner
            .lifecycle
            .closed
            .load(std::sync::atomic::Ordering::Acquire);
        self.inner
            .lifecycle
            .active_sessions
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let language = LanguageState::from_config(&config);
        let mut session = Session {
            engine: self.clone(),
            identity: SessionIdentity::Owner,
            config,
            language,
            txn: None,
            pending_statement_frame: None,
            poisoned: false,
            #[cfg(feature = "test-support")]
            batch_observer: None,
            #[cfg(feature = "test-support")]
            admission_recorder: None,
            txn_scope: if closed {
                trixdb_core::TxnState::Invalidated {
                    reason: "database has been shut down".into(),
                }
            } else {
                trixdb_core::TxnState::Idle
            },
            scope_seq: 0,
            last_fault_row: None,
            namespace_ensured: None,
            pinned_catalog: None,
            cancel_handle: trixdb_core::cancel::CancelHandle::default(),
            cursor_registry: crate::prepared::CursorRegistry::new(),
            sequence_currval: trixdb_executor::seqproj::SequenceCurrval::new(),
            ddl_private_txn: false,
            pending_commit: None,
            batch_scope: None,
            txn_generation: 0,
            text_cache: TextCache::new(),
            returning: None,
            function_output: Arc::default(),
            instrumentation: std::sync::Arc::new(crate::controls::PlanInstrumentation::new()),
            pending_stat_churn: std::collections::BTreeMap::new(),
            saved_stat_churn: None,
            stat_savepoints: Vec::new(),
            guard_scope: None,
            session_isolation: crate::dialect::semantics_for(opened_dialect).default_isolation,
            txn_isolation: None,
            temp_rows: Default::default(),
            dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer::new(),
            block_cancel: None,
            request_cancel: None,
            read_only,
            txn_read_only: false,
            definer_frames: Vec::new(),
        };
        session.refresh_user_id();
        session
    }

    /// Open a trusted session unless the engine has been shut down. Existing
    /// sessions and cursors opened before shutdown continue; new sessions are
    /// refused with a structured error.
    pub fn try_session(&self, config: SessionConfig) -> Result<Session, DbError> {
        self.ensure_open()?;
        Ok(self.session(config))
    }

    /// Refuse to open a session on a shut-down engine.
    pub(super) fn ensure_open(&self) -> Result<(), DbError> {
        if self.is_shutdown() {
            return Err(DbError::Unsupported(
                "database has been shut down; no new sessions can be opened".into(),
            ));
        }
        Ok(())
    }

    /// Whether explicit shutdown has stopped new sessions on this engine.
    pub fn is_shutdown(&self) -> bool {
        self.inner
            .lifecycle
            .closed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Number of live [`Session`] handles on this engine.
    pub fn active_sessions(&self) -> usize {
        self.inner
            .lifecycle
            .active_sessions
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Flush volatile committed state and stop background maintenance
    /// (G18.A). Idempotent; does not cancel sessions, close storage or close
    /// admission. Storage closes when the last handle/session drops.
    pub fn close(&self) -> Result<(), DbError> {
        self.inner.stop_janitor();
        self.inner.storage.sync()
    }

    /// Explicit shutdown (G18.A): stop background maintenance, flush volatile
    /// committed state, and refuse new sessions on this engine. Existing
    /// sessions and cursors keep their snapshots and can finish or roll back;
    /// the final handle drop closes the backend. Idempotent.
    pub fn shutdown(&self) -> Result<(), DbError> {
        self.inner.stop_janitor();
        let result = self.inner.storage.sync();
        self.inner
            .lifecycle
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        result
    }

    /// Run interval-partition retention once. Returns the number of dropped
    /// partitions. Physical removal is deliberately performed only after the
    /// catalog-removal commit succeeds; redb unlinks files when the last old
    /// snapshot handle is dropped.
    pub fn run_retention_now(&self) -> Result<u64, DbError> {
        self.run_retention_at(trixdb_core::datetime::now_micros())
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

/// How a transaction reads. The state machine itself is [`trixdb_core::TxnState`].
///
/// ```text
/// effective autocommit = configured_autocommit && scope != Explicit
/// START TRANSACTION (MySQL) -> finish active transaction first, enter Explicit
/// COMMIT or ROLLBACK        -> finish, return Idle, configured flag preserved
/// ```
///
/// `ReadCommitted`, the Oracle-dialect default, gives every statement a new
/// snapshot that includes the transaction's own writes; an open cursor keeps
/// the snapshot it was opened with. Writers lock what they write, wait for a
/// competing writer and run the statement again if it committed.
///
/// `Snapshot`, the MySQL-dialect default and what `SERIALIZABLE` and
/// `SET TRANSACTION READ ONLY` select, reads one catalog-and-data cut for the
/// whole transaction. Two transactions writing the same key conflict: the later
/// commit fails with `DbError::SerializationConflict`.
///
/// Snapshot isolation admits write skew: two concurrent transactions may
/// each read overlapping state, write disjoint keys, and both commit even
/// when their combined writes violate an invariant that spans the keys they
/// read. Uniqueness constraints are protected against this by owner-bearing
/// guard keys that force equal logical values onto one shared physical
/// conflict slot, but application-level invariants across rows are not.
pub use trixdb_core::IsolationLevel;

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
}

#[cfg(feature = "test-support")]
pub(super) fn st_add(counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, nanos: u64) {
    counter.with(|c| c.set(c.get() + nanos));
}

#[cfg(not(feature = "test-support"))]
pub(super) fn st_add(_counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>, _nanos: u64) {}

/// Start-of-section clock. Compiles to a zero-cost placeholder without the
/// test-support feature so the production statement path pays nothing.
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub(super) fn st_clock() -> Option<std::time::Instant> {
    Some(std::time::Instant::now())
}

#[cfg(not(all(feature = "test-support", not(target_arch = "wasm32"))))]
pub(super) fn st_clock() -> Option<std::time::Instant> {
    None
}

#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub(super) fn st_elapsed(clock: Option<std::time::Instant>) -> u64 {
    clock.map(|c| c.elapsed().as_nanos() as u64).unwrap_or(0)
}

#[cfg(not(all(feature = "test-support", not(target_arch = "wasm32"))))]
pub(super) fn st_elapsed(_clock: Option<std::time::Instant>) -> u64 {
    0
}

/// Reset the statement-section counters on this thread.
#[cfg(feature = "test-support")]
pub fn reset_stmt_section_times() {
    for key in [&ST_ENTRY, &ST_PLAN, &ST_EXEC, &ST_CLOSE, &ST_COUNT] {
        key.with(|c| c.set(0));
    }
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

/// The identity a session was opened for.
///
/// A `Principal` session is checked against that principal's live grants
/// before every statement and is refused outright once the principal is
/// dropped, also when another user has since taken the name. A `Development`
/// session is the unrestricted owner of its own schema, authenticated only by
/// a development credential: it is refused as soon as its name is a catalog
/// principal, so it can never act with (or over) an account created later.
/// `Owner` is the trusted embedded owner and is never refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionIdentity {
    Owner,
    Development,
    Principal(u64),
}

/// A stored unit running inside this session: the rights it runs with and the
/// current schema the session had before it started, restored when it ends.
#[derive(Debug)]
pub(super) struct DefinerFrame {
    pub(super) rights: crate::rights::EffectiveRights,
    /// The scope the session had before this frame entered.
    pub(super) outer: crate::rights::NameScope,
}

pub struct Session {
    pub(super) engine: Engine,
    /// Immutable opening options; `language` is the mutable runtime state.
    pub(super) config: SessionConfig,
    /// Single owner of mutable language, identity, display and last-result
    /// state (G12.A). Reset rebuilds it from `config`.
    pub(super) language: LanguageState,
    /// Whose session this is; see [`SessionIdentity`]. Reset keeps it.
    pub(super) identity: SessionIdentity,
    /// The rights of the stored units running inside this session's current
    /// statement, innermost last (definer rights; see `crate::rights`). Empty
    /// outside stored code. Never holds session restrictions: they are read
    /// from the session when the rights are used.
    pub(super) definer_frames: Vec<DefinerFrame>,
    /// Transaction scope. `InDoubt` and `Invalidated` refuse further work.
    /// Deleting `trixdb_core::TxnState` stops these transitions.
    pub(super) txn_scope: trixdb_core::TxnState,
    pub(super) scope_seq: u64,
    /// The scope an embedding guard owns (G18.C). While it is the active
    /// scope, nothing but the guard may commit or roll it back, whether the
    /// request arrives as SQL, from stored code or through this API.
    pub(super) guard_scope: Option<trixdb_core::ScopeId>,
    pub(super) txn: Option<Transaction>,
    /// Proof token of a statement frame left behind when an execute future is
    /// dropped mid-statement. Repaired synchronously at the entry of the next
    /// session operation so partial writes can never become usable.
    pub(super) pending_statement_frame: Option<trixdb_storage::StatementFrameToken>,
    /// Set when statement atomicity could not be proved. A poisoned session
    /// only accepts full rollback; everything else fails.
    pub(super) poisoned: bool,
    /// Test control (per instance): called once after the first row of a batch
    /// insert was written, so a test can synchronise with the batch instead
    /// of sleeping. Absent in production builds.
    #[cfg(feature = "test-support")]
    pub(super) batch_observer: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Test control (per instance): the admission event log. Absent in
    /// production builds.
    #[cfg(feature = "test-support")]
    pub(super) admission_recorder: Option<std::sync::Arc<AdmissionRecorder>>,
    /// Zero-based row at which the last statement failed, if its own
    /// multi-row loop knew it. Reset when the next statement starts.
    pub(super) last_fault_row: Option<u64>,
    pub(super) sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    /// The current transaction is a private DDL transaction started after
    /// the Oracle implicit precommit (E1). This marker never grants any
    /// exemption â€” it exists purely so a dropped DDL execute is rolled back
    /// whole at the next operation instead of leaking half-staged catalog
    /// writes into an ordinary user commit.
    pub(super) ddl_private_txn: bool,
    /// Outcome receiver of an accepted commit whose driving future was
    /// dropped mid-flight (E2). Installed before the first post-acceptance
    /// await, so cancellation can never lose the answer: the next session
    /// operation settles it â€” committed and rejected are both consistent
    /// resolutions â€” or invalidates when the outcome is undecidable.
    pub(super) pending_commit: Option<trixdb_storage::CommitWaiter>,
    /// Outer undo scope of an in-flight `execute_many` batch (E2). While
    /// present, autocommit is suppressed for inner statements through an
    /// explicit execution mode â€” never through configuration mutation â€” and
    /// the token lets the synchronous repair path undo the whole batch (inner
    /// frame first, then this outer frame) when the driving future is
    /// dropped. Earlier explicit-transaction work sits below the frame and
    /// is never touched by batch undo.
    pub(super) batch_scope: Option<trixdb_storage::StatementFrameToken>,
    /// Whether this session's schema has been registered in the stable
    /// namespace registry. Registration is a one-time mini-transaction per
    /// schema per database; the flag merely avoids re-checking on every
    /// statement of this session.
    /// The schema whose namespace this session registered in storage.
    pub(super) namespace_ensured: Option<String>,
    /// Immutable catalog cut pinned when the current transaction began (C3).
    /// Captured inside the same publication critical section as the storage
    /// snapshot, so object definitions and row visibility can never skew.
    /// Planning, access paths, virtual tables and transaction reads use this
    /// pin â€” never the live catalog â€” for the life of the transaction.
    pub(super) pinned_catalog: Option<Arc<crate::catalog::CatalogState>>,
    /// Session-stable cancellation slot: the wire layer holds a clone and
    /// cancels whatever statement generation is in flight right now.
    pub(super) cancel_handle: trixdb_core::cancel::CancelHandle,
    /// Live streaming cursors owning a read generation. Reset refuses while
    /// non-zero instead of transferring a cursor to the next borrower.
    pub(super) cursor_registry: std::sync::Arc<crate::prepared::CursorRegistry>,
    /// Destructive schema generation captured when the current transaction
    /// began. A commit that finds the generation advanced must be rejected:
    /// the transaction's reads and writes were planned against object
    /// definitions â€” especially index coverage â€” that no longer describe the
    /// committed schema.
    pub(super) txn_generation: u64,
    pub(super) text_cache: TextCache,
    /// Present while a PL/SQL `RETURNING ... INTO` statement runs: the rows it
    /// returns.
    pub(super) returning: Option<Vec<trixdb_core::Row>>,
    pub(super) function_output: Arc<crate::rights::FunctionOutput>,
    pub(super) instrumentation: std::sync::Arc<crate::controls::PlanInstrumentation>,
    /// Uncommitted per-table write counts in this transaction, flushed to the
    /// shared `StatisticsStore` only inside `CommitCompletion`.
    pub(super) pending_stat_churn: std::collections::BTreeMap<u32, u64>,
    /// Pre-statement / pre-batch snapshot of `pending_stat_churn` for frame undo.
    pub(super) saved_stat_churn: Option<std::collections::BTreeMap<u32, u64>>,
    /// Savepoint snapshots of `pending_stat_churn` for `ROLLBACK TO SAVEPOINT`.
    pub(super) stat_savepoints: Vec<(String, std::collections::BTreeMap<u32, u64>)>,
    /// Session-default isolation level set by `ALTER SESSION SET ISOLATION_LEVEL`.
    pub(super) session_isolation: IsolationLevel,
    /// Per-transaction isolation override set by `SET TRANSACTION ISOLATION LEVEL`.
    pub(super) txn_isolation: Option<IsolationLevel>,
    /// Rows this session holds in `ON COMMIT PRESERVE ROWS` temporary tables.
    pub(super) temp_rows: temp::TempRows,
    /// `DBMS_OUTPUT` lines, kept between blocks until the client reads them.
    pub(super) dbms_output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    /// Set while an anonymous block runs: the token all its statements share.
    /// Autocommit waits until the block ends.
    pub(super) block_cancel: Option<trixdb_core::cancel::Cancel>,
    /// The caller's token for the request being run, set only inside
    /// [`Session::run_cancellable`].
    pub(super) request_cancel: Option<trixdb_core::cancel::Cancel>,
    /// Refuse every statement that would change data or definitions.
    pub(super) read_only: bool,
    /// `SET TRANSACTION READ ONLY` for the current transaction.
    pub(super) txn_read_only: bool,
}

pub(super) struct CancelSlotGuard(Option<trixdb_core::cancel::CancelHandle>);
impl CancelSlotGuard {
    /// Transfer cancellation ownership out of the statement boundary: used
    /// when a streaming cursor escapes execute â€” the cursor's own guard
    /// clears the slot (generation-matched) when IT drops instead.
    pub(super) fn disarm(mut self) {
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
    /// Where the most recent statement failed, as far as its own multi-row
    /// loop knew: the phase and the zero-based row. Valid until the next
    /// statement starts; a servers reads it while it still holds the session
    /// and hands it to a renderer together with the error.
    /// Entry of every public statement-running call: whatever the call
    /// returns, it must not carry the previous failure's row.
    pub(super) fn begin_call(&mut self) {
        self.last_fault_row = None;
    }

    pub fn last_fault_context(&self) -> trixdb_core::FaultContext {
        let mut context = trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Execute);
        context.row = self.last_fault_row;
        context.origin = self.function_output.origin();
        context
    }

    /// Current mutable session language/state (single owner, G12.A).
    pub fn config(&self) -> &LanguageState {
        &self.language
    }

    /// Invalidate every per-session compiled artifact after a binding-affecting
    /// setting change (G05.B). Text, normalized and simple-plan entries share
    /// this one bounded cache, and prepared handles revalidate their own
    /// immutable validity proof against the execution's pinned cut.
    pub(crate) fn clear_plan_caches(&mut self) {
        self.text_cache = TextCache::new();
    }

    /// Refuse statements that change data or definitions, including those
    /// reached from inside PL/SQL blocks.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Run one client request under the caller's own token. Every statement
    /// `work` starts polls that token instead of a generation minted at the
    /// statement boundary, so a break signalled before the engine gets there
    /// is kept, and signalling it never reaches an older streaming cursor.
    /// Cursors opened by the request keep the token.
    pub fn run_cancellable<T>(
        &mut self,
        cancel: &trixdb_core::cancel::Cancel,
        work: impl FnOnce(&mut Session) -> T,
    ) -> T {
        struct Restore<'a> {
            session: &'a mut Session,
            outer: Option<trixdb_core::cancel::Cancel>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.session.request_cancel = self.outer.take();
            }
        }
        let outer = self.request_cancel.replace(cancel.clone());
        let scope = Restore {
            session: self,
            outer,
        };
        work(&mut *scope.session)
    }

    /// Open the cancellation generation of one statement and publish its
    /// signal in the session slot. Refused before any effect when the
    /// request was already cancelled.
    pub(super) fn open_statement_cancel(
        &mut self,
    ) -> Result<(trixdb_core::cancel::Cancel, CancelSlotGuard), DbError> {
        let request = self
            .request_cancel
            .as_ref()
            .and_then(|cancel| Some((cancel.clone(), cancel.signal()?)));
        let (cancel, signal) = match request {
            Some(pair) => {
                pair.0.check()?;
                pair
            }
            None => trixdb_core::cancel::Cancel::new(),
        };
        self.cancel_handle.install(signal);
        Ok((cancel, CancelSlotGuard(Some(self.cancel_handle.clone()))))
    }

    /// Cancellation handle for the in-flight statement. Cloning shares the
    /// same generation slot; cancelling between statements is a no-op, and a
    /// signal never reaches into a future statement.
    pub fn cancellation(&self) -> trixdb_core::cancel::CancelHandle {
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

    pub(super) fn effective_isolation(&self) -> IsolationLevel {
        self.txn_isolation.unwrap_or(self.session_isolation)
    }

    /// The isolation level the current (or next) transaction runs under.
    pub fn isolation_level(&self) -> IsolationLevel {
        self.effective_isolation()
    }

    /// Whether this session currently owns an active transaction (G12, G18).
    pub fn in_transaction(&self) -> bool {
        self.txn.is_some()
    }

    /// Typed transaction state (`Idle`, `Active{..}`, `Committing`,
    /// `InDoubt`, `Invalidated`) for callers that need more than a bool (G18.B).
    pub fn transaction_status(&self) -> trixdb_core::TxnState {
        self.txn_scope.clone()
    }

    /// Borrow the typed transaction state without cloning the savepoint names.
    pub fn transaction_state(&self) -> &trixdb_core::TxnState {
        &self.txn_scope
    }

    /// The active scope identity, if any. One session has at most one active
    /// transaction scope; guards and SQL settlement refer to this same state.
    pub fn active_scope_id(&self) -> Option<trixdb_core::ScopeId> {
        match self.txn_scope {
            trixdb_core::TxnState::Active { scope_id, .. } => Some(scope_id),
            _ => None,
        }
    }

    /// Begin one explicit transaction scope for an owning guard (G18.B/C).
    /// Returns the session's authoritative scope id. Refuses to begin while
    /// any transaction scope is already active, in doubt or invalidated; the
    /// caller's guard must commit or roll back this same scope.
    pub fn begin_explicit_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        if !self.txn_scope.is_idle() || self.txn.is_some() {
            return Err(DbError::Unsupported(
                "cannot begin a Transaction guard while a transaction is already active".into(),
            ));
        }
        self.enter_explicit_scope()?;
        self.active_scope_id()
            .ok_or_else(|| DbError::Internal("explicit scope did not become active".into()))
    }

    /// Begin the explicit scope a transaction guard owns (G18.C). Until
    /// [`Session::commit_guarded`] or [`Session::rollback_guarded`] settles
    /// it, every other way of ending it is refused.
    pub fn begin_guarded_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        let scope = self.begin_explicit_transaction()?;
        self.guard_scope = Some(scope);
        Ok(scope)
    }

    /// Commit the guarded scope `scope`. An error that left the transaction
    /// open keeps the scope guarded, so the guard can still roll it back.
    pub fn commit_guarded(
        &mut self,
        scope: trixdb_core::ScopeId,
    ) -> Result<CommitSettlement, DbError> {
        self.repair_pending_statement()?;
        if self.active_scope_id() != Some(scope) {
            return Err(DbError::Internal(
                "the guarded transaction scope is no longer active".into(),
            ));
        }
        self.guard_scope = None;
        let outcome = self.commit_outcome();
        if outcome.is_err() && self.in_transaction() {
            self.guard_scope = Some(scope);
        }
        outcome
    }

    /// Roll back the guarded scope `scope`. A rollback that cannot complete
    /// invalidates the session instead of leaving a half-undone transaction
    /// usable. A scope that already ended is left alone.
    pub fn rollback_guarded(&mut self, scope: trixdb_core::ScopeId) -> Result<(), DbError> {
        if self.guard_scope == Some(scope) {
            self.guard_scope = None;
        }
        if self.active_scope_id().is_some_and(|active| active != scope) {
            return Ok(());
        }
        let result = self.rollback();
        if let Err(error) = &result {
            self.invalidate(format!("guarded rollback failed: {error}"));
        }
        result
    }

    /// Fence the session after a cleanup that could not complete (G18.C).
    pub fn invalidate(&mut self, reason: impl Into<String>) {
        self.txn_scope.mark_invalidated(reason);
    }

    /// Whether the active scope belongs to a transaction guard.
    pub(super) fn guarded(&self) -> bool {
        self.guard_scope.is_some() && self.active_scope_id() == self.guard_scope
    }

    /// Refuse an attempt to end a guarded scope other than through its guard.
    pub(super) fn refuse_if_guarded(&self) -> Result<(), DbError> {
        if self.guarded() {
            return Err(DbError::Unsupported(
                "the transaction is owned by a Transaction guard; COMMIT, ROLLBACK and \
                 implicit-commit statements are refused until the guard settles it"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Configured autocommit setting, without transaction or batch scope (D3.6).
    pub fn autocommit(&self) -> bool {
        self.language.autocommit
    }

    /// Set whether statements commit implicitly when no explicit transaction guard is active (G18).
    pub fn set_autocommit(&mut self, enabled: bool) {
        self.language.autocommit = enabled;
    }
}
