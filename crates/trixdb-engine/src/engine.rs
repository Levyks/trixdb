//! Engine instance ownership: storage, catalog, compiler port, lifecycle,
//! schema admission, maintenance janitor and guard-debt/retention passes.

use std::sync::{Arc, Mutex as StdMutex};

use trixdb_catalog::Catalog;
use trixdb_core::DbError;
use trixdb_storage::{Storage, key_codec};

use crate::catalog::{CatalogDiff, CatalogState, delete_partition_bucket_guard, scan_partitions};
use crate::compiler_port::{Compiler, ScriptAnalysis, Source};
use crate::config::EngineOptions;
use crate::keyutil;
use trixdb_rowstore::partition_runtime::{expired_partitions, retention_cutoff};

pub type EngineInnerToken = EngineInner;

/// Logical bytes in visible SQL row or secondary-index entries. These do not
/// include redb page overhead, fragmentation, or free space.
#[derive(Debug, Clone)]
pub struct ObjectUsage {
    pub schema: String,
    pub table: String,
    pub index: Option<String>,
    pub entries: u64,
    pub key_bytes: u64,
    pub value_bytes: u64,
}

/// An opt-in full walk of one committed snapshot. Physical tree statistics,
/// when available, are collected separately and may reflect a later cut.
#[derive(Debug)]
pub struct StorageUsage {
    pub snapshot_sequence: u64,
    pub objects: Vec<ObjectUsage>,
    pub physical: Option<trixdb_storage::PhysicalUsage>,
}

pub struct EngineInner {
    pub(crate) named_locks: Arc<crate::named_locks::Registry>,
    pub engine_id: u64,
    pub storage: Storage,
    pub catalog: Arc<Catalog>,
    /// Frontend compiler injected by the composition root. The engine never
    /// owns parser or dialect semantics; it compiles source through this port.
    pub compiler: Arc<dyn Compiler>,
    pub retention_lock: Arc<StdMutex<()>>,
    /// Schema admission gate: destructive DDL takes it exclusive for the whole
    /// statement; DML commits take it shared across validation and publication.
    pub schema_admission: Arc<SchemaAdmissionGate>,
    /// Monotonic destructive schema generation.
    pub schema_generation: Arc<std::sync::atomic::AtomicU64>,
    /// What `SET GLOBAL` changed, which later MySQL sessions start with.
    pub globals: Arc<crate::variables::Globals>,
    pub connections: std::sync::atomic::AtomicU64,
    janitor: StdMutex<Option<JanitorHandle>>,
    lifecycle: EngineLifecycle,
    pub unique_build_budget: usize,
    pub sweep_barrier: Arc<SweepBarrierSlot>,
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
pub struct SchemaAdmissionGate {
    state: StdMutex<GateState>,
    cvar: std::sync::Condvar,
}

impl Default for SchemaAdmissionGate {
    fn default() -> Self {
        Self::new()
    }
}

impl SchemaAdmissionGate {
    pub fn new() -> Self {
        Self {
            state: StdMutex::new(GateState::default()),
            cvar: std::sync::Condvar::new(),
        }
    }

    pub fn read_owned(self: &Arc<Self>) -> ReadAdmissionGuard {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.writer || state.waiting_writers > 0 {
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.readers += 1;
        ReadAdmissionGuard(Arc::clone(self))
    }

    pub fn write_owned(self: &Arc<Self>) -> WriteAdmissionGuard {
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

pub struct ReadAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for ReadAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.readers -= 1;
        if state.readers == 0 {
            self.0.cvar.notify_all();
        }
    }
}

pub struct WriteAdmissionGuard(Arc<SchemaAdmissionGate>);
impl Drop for WriteAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writer = false;
        self.0.cvar.notify_all();
    }
}

impl EngineInner {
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
        let _ = self.storage.close();
    }
}

#[derive(Clone)]
pub struct Engine {
    pub inner: Arc<EngineInner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("engine_id", &self.inner.engine_id)
            .finish_non_exhaustive()
    }
}

impl Engine {
    pub fn in_memory_with_compiler(compiler: Arc<dyn Compiler>) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(
            Storage::in_memory()?,
            EngineOptions::default(),
            compiler,
        )
    }

    pub fn in_memory_with_options_and_compiler(
        options: EngineOptions,
        compiler: Arc<dyn Compiler>,
    ) -> Result<Self, DbError> {
        Self::new_with_options_and_compiler(Storage::in_memory()?, options, compiler)
    }

    #[cfg(feature = "redb")]
    pub fn open_with_options_and_compiler(
        path: impl AsRef<std::path::Path>,
        options: EngineOptions,
        compiler: Arc<dyn Compiler>,
    ) -> Result<Self, DbError> {
        let (storage, _) =
            Storage::open_persistent(path, options.storage_layout, options.redb_durability)?;
        Self::new_with_options_and_compiler(storage, options, compiler)
    }

    pub fn storage_layout(&self) -> Option<trixdb_storage::StorageLayout> {
        self.inner.storage.layout()
    }

    pub fn new_with_options_and_compiler(
        storage: Storage,
        options: EngineOptions,
        compiler: Arc<dyn Compiler>,
    ) -> Result<Self, DbError> {
        let mut catalog = Catalog::load(&storage)?;
        if crate::catalog::assign_missing_owners(&storage, &catalog.pin())? != 0 {
            catalog = Catalog::load(&storage)?;
        }
        Ok(Self::with_catalog(storage, options, catalog, compiler))
    }

    pub fn memory_template_cut(
        &self,
    ) -> Result<(trixdb_storage::MemoryImage, Arc<CatalogState>), DbError> {
        let catalog = self.inner.catalog.clone();
        let kv = self.inner.storage.kv();
        let (_, (image, pin)) = self.inner.storage.begin_with(|| {
            let image = kv.memory_image();
            let pin = Arc::new(catalog.pin().forked());
            (image, pin)
        })?;
        Ok((image?, pin))
    }

    pub fn from_template_child_with_compiler(
        storage: Storage,
        options: EngineOptions,
        catalog_state: Arc<CatalogState>,
        compiler: Arc<dyn Compiler>,
    ) -> Result<Self, DbError> {
        let catalog = Catalog::from_pinned_state(catalog_state);
        Ok(Self::with_catalog(storage, options, catalog, compiler))
    }

    fn with_catalog(
        storage: Storage,
        options: EngineOptions,
        catalog: Catalog,
        compiler: Arc<dyn Compiler>,
    ) -> Self {
        let inner = Arc::new(EngineInner {
            named_locks: Arc::default(),
            engine_id: crate::auth::next_engine_id(),
            storage,
            catalog: Arc::new(catalog),
            compiler,
            retention_lock: Arc::new(StdMutex::new(())),
            schema_admission: Arc::new(SchemaAdmissionGate::new()),
            schema_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            globals: Arc::default(),
            connections: std::sync::atomic::AtomicU64::new(1),
            janitor: StdMutex::new(None),
            lifecycle: EngineLifecycle {
                closed: std::sync::atomic::AtomicBool::new(false),
                active_sessions: std::sync::atomic::AtomicUsize::new(0),
            },
            unique_build_budget: options.unique_build_budget,
            sweep_barrier: Arc::new(StdMutex::new(None)),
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
                            .wait_timeout_while(stopped, period, |stopped| !*stopped)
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

    pub fn register_session(&self) {
        self.inner
            .lifecycle
            .active_sessions
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn release_session(&self) {
        self.inner
            .lifecycle
            .active_sessions
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn ensure_open(&self) -> Result<(), DbError> {
        if self.is_shutdown() {
            return Err(DbError::Unsupported(
                "database has been shut down; no new sessions can be opened".into(),
            ));
        }
        Ok(())
    }

    pub fn is_shutdown(&self) -> bool {
        self.inner
            .lifecycle
            .closed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn active_sessions(&self) -> usize {
        self.inner
            .lifecycle
            .active_sessions
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn close(&self) -> Result<(), DbError> {
        self.inner.stop_janitor();
        self.inner.storage.sync()
    }

    pub fn shutdown(&self) -> Result<(), DbError> {
        self.inner.stop_janitor();
        let result = self.inner.storage.sync();
        self.inner
            .lifecycle
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        result
    }

    pub fn run_retention_now(&self) -> Result<u64, DbError> {
        self.run_retention_at(trixdb_core::datetime::now_micros())
    }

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

    #[cfg(feature = "test-support")]
    pub fn install_sweep_pre_commit_barrier(&self, barrier: impl Fn() + Send + 'static) {
        *self
            .inner
            .sweep_barrier
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Box::new(barrier));
    }

    #[cfg(feature = "test-support")]
    pub fn clear_sweep_pre_commit_barrier(&self) {
        *self
            .inner
            .sweep_barrier
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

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

    /// Walk all committed keys to attribute logical bytes to SQL objects.
    /// This can be expensive and is never performed by ordinary queries.
    pub fn storage_usage(&self) -> Result<StorageUsage, DbError> {
        let (sequence, snapshot, (catalog, partitions)) = self
            .storage()
            .read_snapshot_with(|| (self.catalog().pin(), self.storage().live_partition_ids()))?;
        let mut objects = std::collections::BTreeMap::new();
        for table in catalog.tables() {
            objects.insert(
                (table.id, None),
                ObjectUsage {
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                    index: None,
                    entries: 0,
                    key_bytes: 0,
                    value_bytes: 0,
                },
            );
            for index in table.physical_indexes() {
                objects.insert(
                    (table.id, Some(index.id)),
                    ObjectUsage {
                        schema: table.schema.clone(),
                        table: table.name.clone(),
                        index: Some(index.name.clone()),
                        entries: 0,
                        key_bytes: 0,
                        value_bytes: 0,
                    },
                );
            }
        }
        for partition in partitions? {
            snapshot.for_each(partition, &mut |key, value| {
                if let Some(owner) = key_codec::key_owner(key)
                    && let Some(object) = objects.get_mut(&owner)
                {
                    object.entries += 1;
                    object.key_bytes += key.len() as u64;
                    object.value_bytes += value.len() as u64;
                }
                Ok(())
            })?;
        }
        Ok(StorageUsage {
            snapshot_sequence: sequence,
            objects: objects.into_values().collect(),
            physical: self.storage().physical_usage()?,
        })
    }

    pub fn catalog(&self) -> &Catalog {
        &self.inner.catalog
    }

    pub fn sync(&self) -> Result<(), DbError> {
        self.inner.storage.sync()
    }

    pub fn engine_id(&self) -> u64 {
        self.inner.engine_id
    }

    /// Parser-free analysis of one SQL source or script through the injected
    /// compiler port, for adapters that must route requests without owning a
    /// parser.
    /// The text of `source` with its literals as placeholders, when it is a
    /// simple statement whose literals can be binds: every spelling of its
    /// literals shares this shape, and so its analysis.
    pub fn literal_shape(&self, source: &str, dialect: trixdb_core::Dialect) -> Option<String> {
        self.inner
            .compiler
            .normalize(
                &Source {
                    text: source,
                    language: dialect.into(),
                },
                dialect == trixdb_core::Dialect::Oracle,
            )
            .map(|normalized| normalized.text)
    }

    pub fn analyze_source(
        &self,
        source: &str,
        dialect: trixdb_core::Dialect,
    ) -> Result<ScriptAnalysis, DbError> {
        self.inner
            .compiler
            .analyze_source(&Source {
                text: source,
                language: dialect.into(),
            })
            .map_err(|fault| fault.condition)
    }
}

/// Outcome of one guard-debt sweep invocation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub inspected: usize,
    pub reclaimed: usize,
    pub bytes_inspected: usize,
    pub rows_decoded: usize,
}

pub const SWEEP_BATCH_LIMIT: usize = 1024;

pub type SweepBarrierSlot = StdMutex<Option<Box<dyn Fn() + Send>>>;

pub fn sweep_guard_debt(
    storage: &Storage,
    catalog: &Catalog,
    batch_limit: usize,
    barrier_slot: &SweepBarrierSlot,
) -> Result<SweepReport, DbError> {
    let mut report = SweepReport::default();
    let scan_end = vec![key_codec::META_TABLE_CATALOG];
    let mut cursor = vec![0u8];
    loop {
        let state = catalog.pin();
        let mut txn = storage.begin()?;
        let (guards, resume) = guard_batch(&txn, &cursor, &scan_end, batch_limit)?;
        let mut debt: Vec<Vec<u8>> = Vec::new();
        for (key, value) in &guards {
            report.inspected += 1;
            report.bytes_inspected += key.len() + value.len();
            let table_id = u32::from_be_bytes([key[0], key[1], key[2], key[3]]);
            let (owner_partition, _generation, pk_suffix) = keyutil::decode_guard_owner(value)?;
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
                        let owner_row_key = keyutil::row_key_for_pk_suffix(table_id, pk_suffix);
                        txn.get(owner_partition, &owner_row_key)?.is_none()
                    }
                }
            };
            if is_debt {
                debt.push(key.clone());
            }
        }
        if guards.is_empty() && resume.is_none() {
            txn.rollback();
            break;
        }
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
                std::thread::yield_now();
                continue;
            }
            Err(error) => return Err(error),
        }
        match resume {
            Some(next) => cursor = next,
            None => break,
        }
    }
    Ok(report)
}

type KvPair = (Vec<u8>, Vec<u8>);

/// Up to `limit` uniqueness guards of partition zero in `[start, end)`, and
/// where the next batch starts when the limit cut this one short. Guards sit
/// in their own key ranges after each table's rows and indexes; the walk seeks
/// from one guard range to the next instead of reading the tables between.
fn guard_batch(
    txn: &trixdb_storage::Transaction,
    start: &[u8],
    end: &[u8],
    limit: usize,
) -> Result<(Vec<KvPair>, Option<Vec<u8>>), DbError> {
    let mut found = Vec::new();
    let mut from = start.to_vec();
    loop {
        let mut next: Option<Vec<u8>> = None;
        txn.scan_visit(0, &from, end, &mut |key, value| {
            if key.len() >= 6 && keyutil::is_guard_kind(key[4]) {
                found.push((key.to_vec(), value.to_vec()));
                if found.len() < limit {
                    return Ok(trixdb_storage::Visit::Continue);
                }
            }
            next = Some(guard_seek(key));
            Ok(trixdb_storage::Visit::Stop)
        })?;
        match next {
            None => return Ok((found, None)),
            Some(next) if found.len() >= limit => return Ok((found, Some(next))),
            Some(next) if next.as_slice() >= end => return Ok((found, None)),
            Some(next) => from = next,
        }
    }
}

/// The first key after `key` that can be a guard: the guard range of its
/// table when `key` lies before it, the next table when after it.
fn guard_seek(key: &[u8]) -> Vec<u8> {
    let successor = || {
        let mut next = key.to_vec();
        next.push(0);
        next
    };
    let Some((table, rest)) = key.split_first_chunk::<4>() else {
        return successor();
    };
    match rest.first() {
        Some(kind) if keyutil::is_guard_kind(*kind) => successor(),
        Some(kind) if *kind < keyutil::FIRST_GUARD_KIND => {
            let mut next = table.to_vec();
            next.push(keyutil::FIRST_GUARD_KIND);
            next
        }
        Some(_) => match u32::from_be_bytes(*table).checked_add(1) {
            Some(table) => table.to_be_bytes().to_vec(),
            None => vec![0xFF; 5],
        },
        None => successor(),
    }
}

pub fn run_retention_pass(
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
        let Some((unit, count)) = spec.retention() else {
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
            crate::catalog::delete_partition_metadata(&mut txn, table.id, partition.id);
            delete_partition_bucket_guard(&mut txn, table.id, partition);
        }
        let diff = CatalogDiff::from_write_buf(&txn.context().write_buf)?;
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
