//! Ordered key-value storage abstraction with in-memory and redb backends.

#[cfg(feature = "redb")]
use std::borrow::Cow;
use std::collections::BTreeMap;
#[cfg(feature = "redb")]
use std::collections::BTreeSet;
#[cfg(feature = "redb")]
use std::collections::btree_map::Entry;
#[cfg(feature = "redb")]
use std::path::{Path, PathBuf};
#[cfg(feature = "redb")]
use std::sync::Mutex;
#[cfg(feature = "redb")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

#[cfg(feature = "redb")]
use redb::{Database, TableDefinition};
use serde::{Deserialize, Serialize};
#[cfg(feature = "redb")]
use trixdb_core::stage::{self, Stage};
use trixdb_core::{DbError, PartitionId};

#[cfg(feature = "redb")]
use crate::key_codec::{META_2PC_WAL, META_PARTITION, meta_2pc_key};

pub type KvPair = (Vec<u8>, Vec<u8>);

/// One partition's portion of an atomic commit batch.
pub type PartitionWrites = (PartitionId, Vec<(Vec<u8>, WriteOp)>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteOp {
    Put(Vec<u8>),
    Delete,
}

/// Continuation control for borrowed scan visitors (P3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visit {
    Continue,
    Stop,
}

/// Borrowed scan visitor: receives key/value slices valid only for the
/// callback duration. Implementations must not await, run SQL recursively,
/// send network data or retain the slices after returning.
pub type Visitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<Visit, DbError> + 'a;

pub(crate) type KvVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<(), DbError> + 'a;

pub trait KvSnapshot: Send + Sync {
    fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError>;

    /// Count visible keys in the half-open range on this snapshot.
    fn count_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        let mut count = 0u64;
        self.visit(partition, start, end, &mut |_, _| {
            count += 1;
            if count.is_multiple_of(256) {
                cancel.check()?;
            }
            Ok(Visit::Continue)
        })?;
        cancel.check()?;
        Ok(count)
    }

    /// About how many keys `[start, end)` holds, without walking them. `None`
    /// when the store cannot tell.
    fn estimate_range(
        &self,
        _partition: PartitionId,
        _start: &[u8],
        _end: &[u8],
    ) -> Result<Option<u64>, DbError> {
        Ok(None)
    }

    /// Zero-copy point lookup invoking `f` with the raw value slice if present.
    /// Returns `Ok(true)` if the key existed and `f` ran, `Ok(false)` otherwise.
    fn get_with(
        &self,
        partition: PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        match self.get(partition, key)? {
            Some(bytes) => {
                f(&bytes)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Walk the ordered range invoking the visitor on each pair without
    /// materializing the range. The default implementation drives the eager
    /// iterator for transition only; backends override with native borrowed
    /// walking that honors `Visit::Stop` immediately.
    fn visit(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut Visitor<'_>,
    ) -> Result<(), DbError> {
        for pair in self.scan(partition, start, end)? {
            let (key, value) = pair?;
            if visitor(&key, &value)? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    /// Reverse counterpart of [`KvSnapshot::visit`]: walks `[start, end)` in
    /// descending key order. Backends override with native reverse cursors;
    /// the default collects the forward iterator - correct but not lazy, so
    /// it must never be the steady-state path of a real backend.
    fn visit_reverse(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut Visitor<'_>,
    ) -> Result<(), DbError> {
        let mut pairs = Vec::new();
        for pair in self.scan(partition, start, end)? {
            pairs.push(pair?);
        }
        for (key, value) in pairs.into_iter().rev() {
            if visitor(&key, &value)? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    /// Returns keys in `[start, end)` in ascending byte order. Implementations
    /// may collect eagerly; the iterator still preserves snapshot isolation
    /// because all reads are resolved before it is returned.
    fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair, DbError>> + Send>, DbError>;

    /// Visit every committed key in `partition`, in ascending order.
    /// The default refuses rather than silently scanning an empty range.
    fn for_each(&self, partition: PartitionId, visitor: &mut KvVisitor<'_>) -> Result<(), DbError> {
        let _ = (partition, visitor);
        Err(DbError::Unsupported(
            "this snapshot has no full-partition walk".into(),
        ))
    }
}

/// Physical statistics for the backend's shared KV trees, not SQL indexes.
#[derive(Debug, Default, Clone, Copy)]
pub struct PhysicalUsage {
    pub file_bytes: u64,
    pub leaf_pages: u64,
    pub branch_pages: u64,
    pub stored_bytes: u64,
    pub metadata_bytes: u64,
    pub fragmented_bytes: u64,
}

impl PhysicalUsage {
    pub(crate) fn add(&mut self, other: Self) {
        self.file_bytes += other.file_bytes;
        self.leaf_pages += other.leaf_pages;
        self.branch_pages += other.branch_pages;
        self.stored_bytes += other.stored_bytes;
        self.metadata_bytes += other.metadata_bytes;
        self.fragmented_bytes += other.fragmented_bytes;
    }
}

pub trait OrderedKv: Send + Sync + 'static {
    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError>;

    /// Expensive, opt-in physical statistics. Backends without physical pages
    /// return None. These are shared-tree figures, not SQL object sizes.
    fn physical_usage(&self) -> Result<Option<PhysicalUsage>, DbError> {
        Ok(None)
    }

    /// Apply a batch as one logical atomic commit. Called only by the single
    /// commit coordinator. Implementations that commit partition files
    /// separately use the `0x14` partition-zero WAL range to roll incomplete
    /// multi-file batches forward during startup recovery.
    fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError>;

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError>;
    fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError>;

    /// Flush any backend-level volatile committed state. Backends without a
    /// volatile durability mode use the default no-op.
    fn sync(&self) -> Result<(), DbError> {
        Ok(())
    }

    /// Close backend file handles/resources without destroying committed data.
    /// Backends with no external resources use the default no-op.
    fn close(&self) -> Result<(), DbError> {
        Ok(())
    }

    /// Whether an ordinary successful commit of this backend is crash-durable.
    /// In-memory storage and relaxed redb modes report false. The default is
    /// durable so a custom backend does not invent volatility.
    fn ordinary_commit_durable(&self) -> bool {
        true
    }

    /// Physical partitions that currently hold committed data, including
    /// partition zero. Dropped partitions are omitted.
    fn live_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        Ok(vec![0])
    }

    /// Partitions carrying a committed drop tombstone. They are not live and
    /// cannot be recreated, so a layout export must preserve them.
    fn dropped_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        Ok(Vec::new())
    }

    /// Capture a frozen committed in-memory image for database fixtures.
    /// Only `InMemoryKv` supports this today; persistent and custom backends
    /// inherit the default unsupported error rather than silently copying a
    /// mutable database.
    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        Err(DbError::Unsupported(
            "memory templates require InMemoryKv".into(),
        ))
    }
}

/// One in-memory partition: a persistent copy-on-write B+ tree (M1).
/// Snapshots and forks share historical roots as one `Arc` clone; mutation
/// copies only the root-to-leaf path instead of the whole partition map.
type MemoryPartitions = BTreeMap<PartitionId, crate::memory_tree::Tree>;

/// Frozen committed in-memory database image. Cloning is cheap: the partition
/// directory and every partition map inside it are immutable shared `Arc`s, so
/// an image never observes later writes and never shares a lock, writer,
/// coordinator or session with databases forked from it.
///
/// The image is opaque on purpose. The only supported use is opening an
/// independent child storage through [`MemoryImage::open_storage`], which
/// copies the directory shallowly; copy-on-write then isolates each child the
/// first time it writes a shared partition.
#[derive(Clone)]
pub struct MemoryImage {
    partitions: Arc<MemoryPartitions>,
}

impl MemoryImage {
    pub(crate) fn capture(partitions: &MemoryPartitions) -> Self {
        Self {
            partitions: Arc::new(partitions.clone()),
        }
    }

    /// Build a fresh in-memory KV whose initial contents are this image. The
    /// child gets its own directory lock; existing partition maps stay shared
    /// and immutable until copy-on-write.
    pub(crate) fn open_kv(&self) -> InMemoryKv {
        InMemoryKv::from_partitions((*self.partitions).clone())
    }
}

// ---------------------------------------------------------------------------
// InMemoryKv
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct InMemoryKv {
    partitions: Arc<RwLock<MemoryPartitions>>,
}

impl Default for InMemoryKv {
    fn default() -> Self {
        // Partition zero is the catalog/default unpartitioned store and always
        // exists, matching the persistent redb layout.
        let mut partitions = BTreeMap::new();
        partitions.insert(0, crate::memory_tree::Tree::new());
        Self {
            partitions: Arc::new(RwLock::new(partitions)),
        }
    }
}

impl InMemoryKv {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cheap copy-on-write fork for tests. Existing partitions are shared as
    /// immutable Arc snapshots; future writes clone before mutation.
    pub fn fork(&self) -> Self {
        let guard = self.partitions.read().unwrap_or_else(|e| e.into_inner());
        Self::from_partitions(guard.clone())
    }

    fn from_partitions(partitions: MemoryPartitions) -> Self {
        Self {
            partitions: Arc::new(RwLock::new(partitions)),
        }
    }
}

struct InMemorySnapshot {
    partitions: MemoryPartitions,
}

impl KvSnapshot for InMemorySnapshot {
    fn estimate_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Option<u64>, DbError> {
        // Subtree counts make the exact number as cheap as an estimate.
        self.count_range(
            partition,
            start,
            end,
            &trixdb_core::cancel::Cancel::default(),
        )
        .map(Some)
    }

    fn count_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        let count = match self.partitions.get(&partition) {
            Some(tree) => tree.count_range(start, end, cancel)?,
            None => 0,
        };
        cancel.check()?;
        Ok(count)
    }

    fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        Ok(self
            .partitions
            .get(&partition)
            .and_then(|tree| tree.get(key).map(|value| value.to_vec())))
    }

    fn get_with(
        &self,
        partition: PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        let Some(tree) = self.partitions.get(&partition) else {
            return Ok(false);
        };
        let Some(value) = tree.get(key) else {
            return Ok(false);
        };
        f(value)?;
        Ok(true)
    }

    fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair, DbError>> + Send>, DbError> {
        if start >= end {
            return Ok(Box::new(Vec::new().into_iter()));
        }
        let Some(tree) = self.partitions.get(&partition) else {
            return Ok(Box::new(Vec::new().into_iter()));
        };
        // The tree iterator owns cloned Arc handles for its descent path, so
        // it streams directly without materializing the range and stays a
        // stable view independent of later writes.
        let rows: Vec<KvPair> = tree
            .scan(start, end)
            .map(|entry| (entry.key().to_vec(), entry.value().to_vec()))
            .collect();
        Ok(Box::new(rows.into_iter().map(Ok)))
    }

    fn visit(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut Visitor<'_>,
    ) -> Result<(), DbError> {
        if start >= end {
            return Ok(());
        }
        let Some(tree) = self.partitions.get(&partition) else {
            return Ok(());
        };
        // Native borrowed walk: nothing allocated, and Stop terminates the
        // descent without touching the remainder of the range.
        tree.visit_range(start, end, &mut |key, value| {
            Ok(visitor(key, value)? == Visit::Continue)
        })
    }

    fn visit_reverse(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut Visitor<'_>,
    ) -> Result<(), DbError> {
        if start >= end {
            return Ok(());
        }
        let Some(tree) = self.partitions.get(&partition) else {
            return Ok(());
        };
        for entry in tree.scan_reverse(start, end) {
            if visitor(entry.key(), entry.value())? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    fn for_each(&self, partition: PartitionId, visitor: &mut KvVisitor<'_>) -> Result<(), DbError> {
        let Some(tree) = self.partitions.get(&partition) else {
            return Ok(());
        };
        tree.for_each(visitor)
    }
}

impl OrderedKv for InMemoryKv {
    fn ordinary_commit_durable(&self) -> bool {
        false
    }

    fn live_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        let guard = self.partitions.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.keys().copied().collect())
    }

    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        let guard = self.partitions.read().unwrap_or_else(|e| e.into_inner());
        Ok(Arc::new(InMemorySnapshot {
            partitions: guard.clone(),
        }))
    }

    fn apply_batch(
        &self,
        writes: &[(PartitionId, Vec<(Vec<u8>, WriteOp)>)],
    ) -> Result<(), DbError> {
        let mut guard = self.partitions.write().unwrap_or_else(|e| e.into_inner());
        for (partition, _) in writes {
            if !guard.contains_key(partition) {
                return Err(DbError::Partition(format!(
                    "partition {partition} does not exist or has been dropped"
                )));
            }
        }
        for (partition, ops) in writes {
            let Some(tree) = guard.get_mut(partition) else {
                continue;
            };
            tree.apply(ops);
        }
        Ok(())
    }

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
        let mut guard = self.partitions.write().unwrap_or_else(|e| e.into_inner());
        guard.entry(partition).or_default();
        Ok(())
    }

    fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
        let mut guard = self.partitions.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(&partition);
        Ok(())
    }

    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        // Capture under the same read lock as snapshots so the directory is
        // one consistent publication instant. Individual partition maps are
        // immutable once shared; a concurrent commit either completed its
        // publication before the capture or is entirely absent from it.
        let guard = self.partitions.read().unwrap_or_else(|e| e.into_inner());
        Ok(MemoryImage::capture(&guard))
    }
}

// ---------------------------------------------------------------------------
// RedbKv
// ---------------------------------------------------------------------------

#[cfg(feature = "redb")]
pub const KV_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kv");

// Storage-private lifecycle metadata lives after the catalog/2PC key kinds
// (0x10..=0x14) owned by key_codec. The SQL catalog owns 0x15/0x16/0x18, so
// storage uses the deliberately reserved 0x17 lane. These keys are never SQL
// row keys; they record whether a part_N.redb file is merely an uncommitted
// creation, a committed live partition, or a committed drop tombstone.

#[cfg(feature = "redb")]
const WAL_FORMAT_V1: u8 = 1;

/// Durable roll-forward record for one atomic multi-file commit batch. Once
/// this record commits in partition zero, the batch is logically committed;
/// recovery replays the idempotent key operations and then applies the
/// partition-zero operations and WAL deletion in one final redb transaction.
#[cfg(feature = "redb")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MultiPartCommitRecord {
    version: u8,
    writes: Vec<PartitionWrites>,
}

#[cfg(feature = "redb")]
fn commit_wal_range() -> ([u8; 1], [u8; 1]) {
    ([META_2PC_WAL], [META_2PC_WAL + 1])
}

const STORAGE_PARTITION_LIFECYCLE: u8 = 0x17;

/// First supported format marker: a fixed key in partition zero carrying the
/// exact bytes `TRIXDB`. It is written once when a genuinely new store is
/// initialized and validated before any replay, catalog decoding or orphan
/// cleanup on reopen. A missing marker on a populated store, unknown version
/// or malformed bytes are explicit errors — never a reason to delete or
/// convert anything.
pub const FORMAT_MARKER_KEY: [u8; 1] = [0x1a];
/// Current marker value: legacy prefix plus the persisted layout id.
pub const FORMAT_MARKER_VALUE: &[u8] = b"TRIXDB";
#[cfg(feature = "redb")]
pub(crate) const LEGACY_FORMAT_MARKER_VALUE: &[u8] = b"TRIXDB";

/// Persistent storage layout identifier. The layout decides how physical
/// redb files are mapped to logical partitions; an unknown id is rejected on
/// open rather than guessed. Grouped 4/16/64 entries are diagnostic-only
/// prototypes compiled with the non-default `grouped-layouts` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageLayout {
    FilePerPartition,
    SingleFile,
    #[cfg(feature = "grouped-layouts")]
    Grouped4,
    #[cfg(feature = "grouped-layouts")]
    Grouped16,
    #[cfg(feature = "grouped-layouts")]
    Grouped64,
}

/// Default layout for newly created persistent stores. Single-file was the
/// measured simplest qualifying candidate (one file, fast reopen and bounded
/// batches at 1/10/100/1,000 partitions) and passed the fault/crash matrix.
/// Existing stores keep their recorded layout when opened without an explicit
/// selection.
pub const DEFAULT_PERSISTENT_LAYOUT: StorageLayout = StorageLayout::SingleFile;

impl StorageLayout {
    pub const ALL: &'static [Self] = &[
        Self::FilePerPartition,
        Self::SingleFile,
        #[cfg(feature = "grouped-layouts")]
        Self::Grouped4,
        #[cfg(feature = "grouped-layouts")]
        Self::Grouped16,
        #[cfg(feature = "grouped-layouts")]
        Self::Grouped64,
    ];

    pub const fn id(self) -> u8 {
        match self {
            Self::FilePerPartition => 1,
            Self::SingleFile => 2,
            #[cfg(feature = "grouped-layouts")]
            Self::Grouped4 => 3,
            #[cfg(feature = "grouped-layouts")]
            Self::Grouped16 => 4,
            #[cfg(feature = "grouped-layouts")]
            Self::Grouped64 => 5,
        }
    }

    pub fn from_id(id: u8) -> Option<Self> {
        Self::ALL.iter().copied().find(|layout| layout.id() == id)
    }

    pub fn as_bytes(self) -> [u8; 1] {
        [self.id()]
    }
}

/// Whether `key` belongs to a backend's own bookkeeping (format marker or
/// partition lifecycle record) rather than to database content. A logical copy
/// between stores must neither carry these nor count them.
pub fn is_storage_private_key(partition: PartitionId, key: &[u8]) -> bool {
    partition == 0
        && (key == &FORMAT_MARKER_KEY[..]
            || (key.len() == 9 && key[0] == STORAGE_PARTITION_LIFECYCLE))
}
/// Durability requested for ordinary redb commits.
///
/// `Immediate` is the default and preserves the database contract that a
/// successful commit is durable when it returns. `None` is a volatile mode: ordinary
/// single-file commits become visible in process without any durability
/// guarantee and can vanish after a crash or unclean shutdown. `sync` and clean
/// close perform one immediate empty redb commit per open file, which also
/// persists preceding volatile redb commits. Multi-partition atomic batches,
/// recovery records, partition lifecycle transitions that cross files, and
/// startup/open metadata writes always use immediate durability because
/// weakening their ordering would endanger atomicity rather than merely
/// durability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedbDurability {
    #[default]
    Immediate,
    None,
}

/// Page cache of one open file when none is configured. It fills only as pages
/// are read, so a smaller file takes no more than its own size.
pub const DEFAULT_PAGE_CACHE_BYTES: usize = 256 << 20;

/// How a persistent store is opened. None of it is recorded in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreOptions {
    /// Durability of ordinary commits.
    pub durability: RedbDurability,
    /// Bytes of pages that each open file keeps in memory, over what the
    /// operating system caches of it. A layout of several files has as many
    /// caches.
    pub page_cache_bytes: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            durability: RedbDurability::default(),
            page_cache_bytes: DEFAULT_PAGE_CACHE_BYTES,
        }
    }
}

impl From<RedbDurability> for StoreOptions {
    fn from(durability: RedbDurability) -> Self {
        Self {
            durability,
            ..Self::default()
        }
    }
}

impl RedbDurability {
    /// `Immediate` is the only mode whose ordinary commits are crash-durable
    /// by contract.
    pub fn ordinary_commit_is_durable(self) -> bool {
        matches!(self, Self::Immediate)
    }
}

#[cfg(feature = "redb")]
mod redb_backend {
    use super::*;
    use crate::redb_file::{
        RangeSizes, create_new_redb_file, open_validated_redb, read_kv_value_if_present,
    };
    use redb::{ReadableDatabase as _, ReadableTable as _};

    const LIFECYCLE_PENDING: u8 = b'P';
    const LIFECYCLE_LIVE: u8 = b'L';
    const LIFECYCLE_DROPPED: u8 = b'D';

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PartitionLifecycle {
        Pending,
        Live,
        Dropped,
    }

    #[derive(Default)]
    struct LifecycleTransitions {
        publish_live: BTreeSet<PartitionId>,
        mark_dropped: BTreeSet<PartitionId>,
    }

    impl PartitionLifecycle {
        fn byte(self) -> u8 {
            match self {
                Self::Pending => LIFECYCLE_PENDING,
                Self::Live => LIFECYCLE_LIVE,
                Self::Dropped => LIFECYCLE_DROPPED,
            }
        }

        fn from_byte(byte: u8) -> Option<Self> {
            match byte {
                LIFECYCLE_PENDING => Some(Self::Pending),
                LIFECYCLE_LIVE => Some(Self::Live),
                LIFECYCLE_DROPPED => Some(Self::Dropped),
                _ => None,
            }
        }
    }

    fn partition_lifecycle_key(partition: PartitionId) -> Vec<u8> {
        let mut key = Vec::with_capacity(9);
        key.push(STORAGE_PARTITION_LIFECYCLE);
        key.extend_from_slice(&partition.to_be_bytes());
        key
    }

    fn catalog_partition_id(key: &[u8]) -> Option<PartitionId> {
        // META_PARTITION keys are [0x12][table_id: u32][partition_id: u64].
        if key.len() != 13 || key.first().copied() != Some(META_PARTITION) {
            return None;
        }
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&key[5..13]);
        Some(PartitionId::from_be_bytes(raw))
    }

    pub struct PartitionHandle {
        pub id: PartitionId,
        pub path: PathBuf,
        db: Mutex<Option<Database>>,
        sizes: RangeSizes,
        pub unlink_on_drop: AtomicBool,
    }

    impl PartitionHandle {
        fn open_existing(id: PartitionId, path: PathBuf, cache: usize) -> Result<Self, DbError> {
            let (db, ()) = open_validated_redb(&path, "partition file", cache, |_| Ok(()))?;
            Ok(Self {
                id,
                path,
                db: Mutex::new(Some(db)),
                sizes: RangeSizes::default(),
                unlink_on_drop: AtomicBool::new(false),
            })
        }

        fn create_new(id: PartitionId, path: PathBuf, cache: usize) -> Result<Self, DbError> {
            let db = create_new_redb_file(&path, "partition file", cache)?;
            // Initialize the singleton KV table in the brand-new file only.
            // Existing files are never opened with this path.
            let initialized = (|| -> Result<(), DbError> {
                let mut write = db.begin_write().map_err(storage_error)?;
                write
                    .set_durability(redb::Durability::Immediate)
                    .map_err(storage_error)?;
                {
                    let _table = write.open_table(KV_TABLE).map_err(storage_error)?;
                }
                write.commit().map_err(storage_error)
            })();
            if let Err(error) = initialized {
                drop(db);
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
            Ok(Self {
                id,
                path,
                db: Mutex::new(Some(db)),
                sizes: RangeSizes::default(),
                unlink_on_drop: AtomicBool::new(false),
            })
        }

        fn begin_read(&self) -> Result<redb::ReadTransaction, DbError> {
            let guard = self.db.lock().unwrap_or_else(|e| e.into_inner());
            let Some(db) = guard.as_ref() else {
                return Err(DbError::Storage(format!(
                    "partition {} is already closed",
                    self.id
                )));
            };
            db.begin_read().map_err(storage_error)
        }

        fn begin_write(&self) -> Result<redb::WriteTransaction, DbError> {
            let guard = self.db.lock().unwrap_or_else(|e| e.into_inner());
            let Some(db) = guard.as_ref() else {
                return Err(DbError::Storage(format!(
                    "partition {} is already closed",
                    self.id
                )));
            };
            db.begin_write().map_err(storage_error)
        }

        fn close_database(&self) {
            if let Ok(mut guard) = self.db.lock() {
                guard.take();
            }
        }

        /// Close this handle's redb object and unlink when the partition was
        /// dropped. If an old snapshot's redb transaction still has OS resources,
        /// unlink can fail on Windows; a later `Drop` retries it.
        fn close_and_unlink_if_needed(&self) {
            if self.unlink_on_drop.load(Ordering::Acquire) {
                self.close_database();
                let _ = std::fs::remove_file(&self.path);
            } else {
                self.close_database();
            }
        }
    }

    impl Drop for PartitionHandle {
        fn drop(&mut self) {
            // Snapshots hold an Arc<PartitionHandle>, so deletion is deferred
            // until the last reader disappears. That deferred unlink is deliberate
            // and Windows-safe: no attempt is made while another reference can
            // still use the handle through this object.
            self.close_and_unlink_if_needed();
        }
    }

    impl RedbDurability {
        pub(crate) fn redb(self) -> redb::Durability {
            match self {
                Self::Immediate => redb::Durability::Immediate,
                Self::None => redb::Durability::None,
            }
        }
    }

    /// Commit-pipeline stop points where recovery-relevant failures are
    /// injected by the test harness. The points mirror the recovery matrix in
    /// the roadmap: every error after a durable WAL intent is an unknown
    /// outcome, every error before it is an ordinary failure.
    #[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FaultPoint {
        /// Fail before the WAL record write begins: ordinary failure, nothing
        /// can be durable, backend stays usable.
        BeforeWalWrite,
        /// Fail a single-file commit (one data partition, or catalog metadata
        /// only) before its redb transaction begins: ordinary failure, nothing
        /// durable, backend stays usable.
        BeforeSingleFileCommit,
        /// Lose the acknowledgement of a single-file commit that did commit: the
        /// data is durable but the caller sees `CommitOutcomeUnknown` and the
        /// backend refuses new work until reopened.
        SingleFileCommitAcknowledgement,
        /// Fail the WAL record commit itself: outcome uncertain.
        WalCommit,
        /// Fail the first data-file commit after a durable WAL intent.
        FirstDataCommit,
        /// Fail the second data-file commit (first already applied).
        SecondDataCommit,
        /// Fail the final metadata commit after all data files applied.
        FinalMetadataCommit,
        /// Exit the process immediately after the WAL record is durable.
        ExitAfterWalDurable,
        /// Exit the process after the first data file commit.
        ExitAfterFirstDataCommit,
        /// Exit the process after the final metadata commit, before the caller
        /// is acknowledged.
        ExitAfterFinalMetadata,
        /// Exit the process while startup recovery replays the second data file.
        ExitDuringReplay,
    }

    /// How an armed fault fires.
    #[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FaultMode {
        /// Return a synthetic I/O error at the point.
        Error,
        /// Terminate the process (used only by the child-process crash harness).
        ExitProcess,
    }

    #[cfg(feature = "fault-injection")]
    #[derive(Debug, Clone, Copy)]
    struct ArmedFault {
        point: FaultPoint,
        mode: FaultMode,
        /// How many times the point is passed without firing first.
        skip: u32,
    }

    pub struct RedbKv {
        root: PathBuf,
        partitions: RwLock<BTreeMap<PartitionId, Arc<PartitionHandle>>>,
        /// Durable lifecycle state mirrored in memory. Only `Live` partitions are
        /// opened at database startup; pending creation files and dropped/unknown
        /// files are orphan cleanup candidates rather than live data.
        lifecycle: RwLock<BTreeMap<PartitionId, PartitionLifecycle>>,
        /// Serializes snapshot creation against application of a whole batch and
        /// against partition namespace transitions. Without this, a snapshot could
        /// begin one partition's read transaction before a batch and another
        /// partition's transaction between that batch's two redb commits.
        consistency: RwLock<()>,
        /// Set if an error occurs after the roll-forward WAL became durable but
        /// before the batch completion record committed. The backend then refuses
        /// new work because only startup recovery can determine and complete the
        /// in-doubt atomic batch safely.
        wal_in_doubt: AtomicBool,
        next_wal_id: AtomicU64,
        options: StoreOptions,
        layout: StorageLayout,
        /// Test-only fault arming. `None` in every production build.
        #[cfg(feature = "fault-injection")]
        fault: RwLock<Option<ArmedFault>>,
        #[cfg(feature = "fault-injection")]
        physical_commits: AtomicU64,
        /// Test-only barrier tripped inside `snapshot` just before the
        /// consistency lock is taken, used to schedule the reader/writer race
        /// deterministically. One-shot: removed when the first waiter arrives.
        #[cfg(feature = "fault-injection")]
        snapshot_pre_lock_barrier: RwLock<Option<Arc<std::sync::Barrier>>>,
    }

    #[cfg(unix)]
    fn create_store_dir(path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }

    #[cfg(not(unix))]
    fn create_store_dir(path: &Path) -> std::io::Result<()> {
        std::fs::create_dir(path)
    }

    enum FppRootShape {
        Absent,
        Empty,
        Existing,
    }

    fn require_regular_store_entry(path: &Path, root: &Path, label: &str) -> Result<(), DbError> {
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DbError::Storage(format!(
                "store root {} contains a non-regular or linked {label}: {}",
                root.display(),
                path.display()
            )));
        }
        Ok(())
    }

    fn detect_fpp_root(root: &Path) -> Result<FppRootShape, DbError> {
        match std::fs::symlink_metadata(root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(FppRootShape::Absent);
            }
            Err(error) => return Err(error.into()),
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(DbError::Storage(format!(
                        "store root {} is a symbolic link; refusing to open it",
                        root.display()
                    )));
                }
                if !metadata.is_dir() {
                    return Err(DbError::Storage(format!(
                        "store root {} is not a directory",
                        root.display()
                    )));
                }
            }
        }
        let mut entries: Vec<_> = std::fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
        if entries.is_empty() {
            return Ok(FppRootShape::Empty);
        }
        entries.sort_by_key(|entry| entry.file_name());
        let mut saw_meta = false;
        let mut saw_chunks = false;
        for entry in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(DbError::Storage(format!(
                    "store root {} contains a non-UTF-8 entry; refusing to guess layout",
                    root.display()
                )));
            };
            match name {
                "meta.redb" => {
                    require_regular_store_entry(&entry.path(), root, "metadata file")?;
                    saw_meta = true;
                }
                "chunks" => {
                    let metadata = std::fs::symlink_metadata(entry.path())?;
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        return Err(DbError::Storage(format!(
                            "store root {} has a non-directory or linked chunks entry",
                            root.display()
                        )));
                    }
                    saw_chunks = true;
                    let mut chunk_entries: Vec<_> =
                        std::fs::read_dir(entry.path())?.collect::<Result<Vec<_>, _>>()?;
                    chunk_entries.sort_by_key(|chunk| chunk.file_name());
                    for chunk in chunk_entries {
                        let chunk_name = chunk.file_name();
                        let Some(chunk_name) = chunk_name.to_str() else {
                            return Err(DbError::Storage(format!(
                                "store root {} contains a non-UTF-8 chunks entry",
                                root.display()
                            )));
                        };
                        let valid = chunk_name
                            .strip_prefix("part_")
                            .and_then(|rest| rest.strip_suffix(".redb"))
                            .is_some_and(|id| id.parse::<PartitionId>().is_ok());
                        if !valid {
                            return Err(DbError::Storage(format!(
                                "store root {} contains unexpected chunks entry {chunk_name:?}",
                                root.display()
                            )));
                        }
                        require_regular_store_entry(&chunk.path(), root, "partition data file")?;
                    }
                }
                other => {
                    return Err(DbError::Storage(format!(
                        "store root {} contains unexpected entry {other:?} for file-per-partition layout; refusing to guess or convert",
                        root.display()
                    )));
                }
            }
        }
        if !saw_meta {
            return Err(DbError::Storage(format!(
                "store at {} contains no meta.redb; refusing to initialize over a damaged or partial store",
                root.display()
            )));
        }
        let _ = saw_chunks;
        Ok(FppRootShape::Existing)
    }

    fn parse_marker_layout(marker: Option<Vec<u8>>, root: &Path) -> Result<StorageLayout, DbError> {
        let Some(bytes) = marker else {
            return Err(DbError::Storage(format!(
                "store at {} carries no format marker; refusing to initialize or interpret a pre-existing unmarked file",
                root.display()
            )));
        };
        if bytes == LEGACY_FORMAT_MARKER_VALUE {
            return Ok(StorageLayout::FilePerPartition);
        }
        if let Some(suffix) = bytes.strip_prefix(LEGACY_FORMAT_MARKER_VALUE) {
            return match suffix {
                [id] => StorageLayout::from_id(*id).ok_or_else(|| {
                    DbError::Storage(format!(
                        "unsupported storage layout id {id} in {}",
                        root.display()
                    ))
                }),
                malformed => Err(DbError::Storage(format!(
                    "malformed storage layout id {malformed:?} in {}",
                    root.display()
                ))),
            };
        }
        Err(DbError::Storage(format!(
            "unsupported store format marker {bytes:?} in {}; this build supports only the first supported format",
            root.display()
        )))
    }

    impl RedbKv {
        /// Alias for [`RedbKv::open`].
        pub fn new(root: impl AsRef<Path>) -> Result<Self, DbError> {
            Self::open(root)
        }

        pub fn open(root: impl AsRef<Path>) -> Result<Self, DbError> {
            Self::open_with_options(root, StoreOptions::default())
        }

        /// Create a brand-new file-per-partition store exclusively. Refuses
        /// any pre-existing root entries.
        pub fn create(root: impl AsRef<Path>) -> Result<Self, DbError> {
            Self::create_new_impl(
                root.as_ref().to_path_buf(),
                StoreOptions::default(),
                #[cfg(feature = "fault-injection")]
                None,
            )
        }

        pub fn create_with_options(
            root: impl AsRef<Path>,
            options: StoreOptions,
        ) -> Result<Self, DbError> {
            Self::create_new_impl(
                root.as_ref().to_path_buf(),
                options,
                #[cfg(feature = "fault-injection")]
                None,
            )
        }

        /// Open an existing file-per-partition store without creating or
        /// initializing anything on failure.
        pub fn open_existing(root: impl AsRef<Path>) -> Result<Self, DbError> {
            Self::open_existing_impl(
                root.as_ref().to_path_buf(),
                StoreOptions::default(),
                #[cfg(feature = "fault-injection")]
                None,
            )
        }

        pub fn open_existing_with_options(
            root: impl AsRef<Path>,
            options: StoreOptions,
        ) -> Result<Self, DbError> {
            Self::open_existing_impl(
                root.as_ref().to_path_buf(),
                options,
                #[cfg(feature = "fault-injection")]
                None,
            )
        }

        /// Open persistent storage with an explicit ordinary-commit durability
        /// mode. See [`RedbDurability`] for the exact crash-safety tradeoff.
        pub fn open_with_options(
            root: impl AsRef<Path>,
            options: StoreOptions,
        ) -> Result<Self, DbError> {
            Self::open_impl(
                root.as_ref().to_path_buf(),
                options,
                #[cfg(feature = "fault-injection")]
                None,
            )
        }

        /// Test-only constructor: open with a fault already armed, so startup
        /// recovery itself can be crashed or failed at a chosen point.
        #[cfg(feature = "fault-injection")]
        pub fn open_with_fault_armed(
            root: impl AsRef<Path>,
            point: FaultPoint,
            mode: FaultMode,
        ) -> Result<Self, DbError> {
            Self::open_impl(
                root.as_ref().to_path_buf(),
                StoreOptions::default(),
                Some(ArmedFault {
                    point,
                    mode,
                    skip: 0,
                }),
            )
        }

        fn open_impl(
            root: PathBuf,
            options: StoreOptions,
            #[cfg(feature = "fault-injection")] armed: Option<ArmedFault>,
        ) -> Result<Self, DbError> {
            match detect_fpp_root(&root)? {
                FppRootShape::Absent | FppRootShape::Empty => Self::create_new_impl(
                    root,
                    options,
                    #[cfg(feature = "fault-injection")]
                    armed,
                ),
                FppRootShape::Existing => Self::open_existing_impl(
                    root,
                    options,
                    #[cfg(feature = "fault-injection")]
                    armed,
                ),
            }
        }

        fn new_kv(
            root: PathBuf,
            options: StoreOptions,
            partitions: BTreeMap<PartitionId, Arc<PartitionHandle>>,
            #[cfg(feature = "fault-injection")] armed: Option<ArmedFault>,
        ) -> Self {
            Self {
                root,
                partitions: RwLock::new(partitions),
                lifecycle: RwLock::new(BTreeMap::new()),
                consistency: RwLock::new(()),
                wal_in_doubt: AtomicBool::new(false),
                next_wal_id: AtomicU64::new(1),
                options,
                layout: StorageLayout::FilePerPartition,
                #[cfg(feature = "fault-injection")]
                fault: RwLock::new(armed),
                #[cfg(feature = "fault-injection")]
                physical_commits: AtomicU64::new(0),
                #[cfg(feature = "fault-injection")]
                snapshot_pre_lock_barrier: RwLock::new(None),
            }
        }

        fn create_new_impl(
            root: PathBuf,
            options: StoreOptions,
            #[cfg(feature = "fault-injection")] armed: Option<ArmedFault>,
        ) -> Result<Self, DbError> {
            match detect_fpp_root(&root)? {
                FppRootShape::Absent => {
                    if let Some(parent) = root.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    match std::fs::create_dir(&root) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            if !matches!(detect_fpp_root(&root)?, FppRootShape::Empty) {
                                return Err(DbError::Storage(format!(
                                    "store root {} changed while creating; refusing to initialize it",
                                    root.display()
                                )));
                            }
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                FppRootShape::Empty => {}
                FppRootShape::Existing => {
                    return Err(DbError::Storage(format!(
                        "store {} already exists; refusing to initialize over existing entries",
                        root.display()
                    )));
                }
            }
            create_store_dir(&root.join("chunks")).map_err(storage_error)?;
            let meta_path = root.join("meta.redb");
            let db = create_new_redb_file(
                &meta_path,
                "metadata partition file",
                options.page_cache_bytes,
            )?;
            let initialized = (|| -> Result<(), DbError> {
                let mut write = db.begin_write().map_err(storage_error)?;
                write
                    .set_durability(redb::Durability::Immediate)
                    .map_err(storage_error)?;
                {
                    let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
                    table
                        .insert(&FORMAT_MARKER_KEY[..], FORMAT_MARKER_VALUE)
                        .map_err(storage_error)?;
                }
                write.commit().map_err(storage_error)
            })();
            if let Err(error) = initialized {
                drop(db);
                let _ = std::fs::remove_file(&meta_path);
                return Err(error);
            }
            let mut partitions = BTreeMap::new();
            partitions.insert(
                0,
                Arc::new(PartitionHandle {
                    id: 0,
                    path: meta_path,
                    db: Mutex::new(Some(db)),
                    sizes: RangeSizes::default(),
                    unlink_on_drop: AtomicBool::new(false),
                }),
            );
            let kv = Self::new_kv(
                root,
                options,
                partitions,
                #[cfg(feature = "fault-injection")]
                armed,
            );
            kv.load_partition_lifecycle()?;
            Ok(kv)
        }

        fn open_existing_impl(
            root: PathBuf,
            options: StoreOptions,
            #[cfg(feature = "fault-injection")] armed: Option<ArmedFault>,
        ) -> Result<Self, DbError> {
            let meta_path = root.join("meta.redb");
            let (meta_db, recorded_layout) = open_validated_redb(
                &meta_path,
                "metadata partition file",
                options.page_cache_bytes,
                |db| {
                    let marker = read_kv_value_if_present(db, &FORMAT_MARKER_KEY)?;
                    parse_marker_layout(marker, &root)
                },
            )?;
            if recorded_layout != StorageLayout::FilePerPartition {
                drop(meta_db);
                return Err(DbError::Storage(format!(
                    "store {} records layout id {} ({recorded_layout:?}) in a file-per-partition shape; refusing to guess or convert",
                    root.display(),
                    recorded_layout.id()
                )));
            }
            let chunks = root.join("chunks");
            match std::fs::symlink_metadata(&chunks) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        drop(meta_db);
                        return Err(DbError::Storage(format!(
                            "store {} has a linked or non-directory chunks entry",
                            root.display()
                        )));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    create_store_dir(&chunks).map_err(storage_error)?;
                }
                Err(error) => {
                    drop(meta_db);
                    return Err(error.into());
                }
            }
            let meta_path_for_handle = meta_path.clone();
            let mut partitions = BTreeMap::new();
            partitions.insert(
                0,
                Arc::new(PartitionHandle {
                    id: 0,
                    path: meta_path_for_handle,
                    db: Mutex::new(Some(meta_db)),
                    sizes: RangeSizes::default(),
                    unlink_on_drop: AtomicBool::new(false),
                }),
            );
            let kv = Self::new_kv(
                root,
                options,
                partitions,
                #[cfg(feature = "fault-injection")]
                armed,
            );
            // Marker/layout validation happened above on a validated read path
            // before any recovery replay, lifecycle cleanup or file creation.
            kv.recover_commit_wal()?;
            kv.load_partition_lifecycle()?;
            kv.cleanup_orphaned_partition_files()?;
            Ok(kv)
        }

        /// The persistent layout recorded by this store.
        pub fn layout(&self) -> StorageLayout {
            self.layout
        }

        /// Load storage-private lifecycle state and open only committed live
        /// partitions. Catalog META_PARTITION rows are additional evidence of a
        /// committed live partition; pending files left by rolled-back lazy
        /// creation are deliberately not opened merely because the file exists.
        fn load_partition_lifecycle(&self) -> Result<(), DbError> {
            let meta = self.handle(0)?;
            let read = meta.begin_read()?;
            let table = read.open_table(KV_TABLE).map_err(storage_error)?;
            let mut states = BTreeMap::new();

            let lifecycle_start = [STORAGE_PARTITION_LIFECYCLE];
            let lifecycle_end = [STORAGE_PARTITION_LIFECYCLE + 1];
            let rows = table
                .range(&lifecycle_start[..]..&lifecycle_end[..])
                .map_err(storage_error)?;
            for item in rows {
                let (key, value) = item.map_err(storage_error)?;
                let key = key.value();
                if key.len() != 9 {
                    continue;
                }
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&key[1..9]);
                let partition = PartitionId::from_be_bytes(raw);
                let Some(value) = value.value().first().copied() else {
                    continue;
                };
                match PartitionLifecycle::from_byte(value) {
                    Some(state) => {
                        states.insert(partition, state);
                    }
                    None => {
                        tracing::warn!(
                            partition,
                            value,
                            "ignoring unknown partition lifecycle state"
                        );
                    }
                }
            }

            // Committed catalog partition metadata also proves that a partition is
            // live. This both covers empty partitions and provides a migration path
            // for metadata written before storage-private lifecycle keys existed.
            let catalog_start = [META_PARTITION];
            let catalog_end = [META_PARTITION + 1];
            let rows = table
                .range(&catalog_start[..]..&catalog_end[..])
                .map_err(storage_error)?;
            for item in rows {
                let (key, _) = item.map_err(storage_error)?;
                let Some(partition) = catalog_partition_id(key.value()) else {
                    continue;
                };
                if partition != 0 && states.get(&partition) != Some(&PartitionLifecycle::Dropped) {
                    states.insert(partition, PartitionLifecycle::Live);
                }
            }

            for (partition, state) in &states {
                if *state == PartitionLifecycle::Live && *partition != 0 {
                    self.open_partition(*partition, false)?;
                }
            }
            *self.lifecycle.write().unwrap_or_else(|e| e.into_inner()) = states;
            Ok(())
        }

        /// Remove files that are not committed-live according to partition zero.
        /// Startup is the one point where this is always Windows-safe for files
        /// this process has not opened yet; if an external reader prevents
        /// removal, the file is still ignored rather than resurrected.
        fn cleanup_orphaned_partition_files(&self) -> Result<(), DbError> {
            let chunks = self.root.join("chunks");
            for entry in std::fs::read_dir(chunks)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let Some(id_text) = name
                    .strip_prefix("part_")
                    .and_then(|stem| stem.strip_suffix(".redb"))
                else {
                    continue;
                };
                let Ok(partition) = id_text.parse::<PartitionId>() else {
                    continue;
                };
                let state = self
                    .lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&partition)
                    .copied();
                if state == Some(PartitionLifecycle::Live) {
                    continue;
                }
                if let Err(error) = std::fs::remove_file(entry.path())
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(
                        partition,
                        %error,
                        "could not remove orphaned redb partition file"
                    );
                }
            }
            Ok(())
        }

        fn partition_path(&self, partition: PartitionId) -> PathBuf {
            if partition == 0 {
                self.root.join("meta.redb")
            } else {
                self.root
                    .join("chunks")
                    .join(format!("part_{partition}.redb"))
            }
        }

        fn open_partition(
            &self,
            partition: PartitionId,
            create_if_missing: bool,
        ) -> Result<Arc<PartitionHandle>, DbError> {
            // Keep check-and-insert in one write-lock critical section. Holding
            // the lock across the tiny redb open avoids two concurrent creators
            // both trying to open the same file, which redb rejects with
            // "Database already open".
            let mut guard = self.partitions.write().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get(&partition) {
                return Ok(existing.clone());
            }
            let path = self.partition_path(partition);
            let handle = if path.exists() {
                // Existing partition files are validated and opened without
                // any write transaction; table creation is never a side effect
                // of opening an existing file.
                Arc::new(PartitionHandle::open_existing(
                    partition,
                    path,
                    self.options.page_cache_bytes,
                )?)
            } else if create_if_missing {
                Arc::new(PartitionHandle::create_new(
                    partition,
                    path,
                    self.options.page_cache_bytes,
                )?)
            } else {
                return Err(DbError::Storage(format!(
                    "committed-live partition {partition} file {} is missing",
                    path.display()
                )));
            };
            Ok(guard.entry(partition).or_insert(handle).clone())
        }

        fn handle(&self, partition: PartitionId) -> Result<Arc<PartitionHandle>, DbError> {
            self.partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&partition)
                .cloned()
                .ok_or_else(|| DbError::Partition(format!("partition {partition} does not exist")))
        }

        /// Arm a one-shot fault at a commit stop point. Test-only: compiled only
        /// with the `fault-injection` feature, per-instance (never global state),
        /// and disarmed automatically when it fires.
        #[cfg(feature = "fault-injection")]
        pub fn arm_fault(&self, point: FaultPoint, mode: FaultMode) {
            self.arm_fault_after(point, mode, 0);
        }

        /// Like [`RedbKv::arm_fault`], but the point is passed `skip` times
        /// before the fault fires, so the (`skip` + 1)th commit is the one that
        /// fails.
        #[cfg(feature = "fault-injection")]
        pub fn arm_fault_after(&self, point: FaultPoint, mode: FaultMode, skip: u32) {
            *self.fault.write().unwrap_or_else(|e| e.into_inner()) =
                Some(ArmedFault { point, mode, skip });
        }

        /// Non-empty batches this instance has applied (or attempted to) since it
        /// was opened: one per coordinator commit that reached the physical
        /// layer. Per-instance, unlike the process-wide `commit_metrics`, so a
        /// test can assert an exact count while other tests run.
        #[cfg(feature = "fault-injection")]
        pub fn physical_commits(&self) -> u64 {
            self.physical_commits.load(Ordering::Acquire)
        }

        #[cfg(feature = "fault-injection")]
        pub fn disarm_fault(&self) {
            *self.fault.write().unwrap_or_else(|e| e.into_inner()) = None;
        }

        /// Arm a one-shot barrier inside `snapshot` just before the consistency
        /// lock. Test-only, per-instance.
        #[cfg(feature = "fault-injection")]
        pub fn arm_snapshot_pre_lock_barrier(&self, barrier: Arc<std::sync::Barrier>) {
            *self
                .snapshot_pre_lock_barrier
                .write()
                .unwrap_or_else(|e| e.into_inner()) = Some(barrier);
        }

        /// Fire the armed fault if it matches this point. Returns true when the
        /// caller must synthesize an error; exits the process in ExitProcess mode.
        #[cfg(feature = "fault-injection")]
        fn fault_fires(&self, point: FaultPoint) -> bool {
            let mut guard = self.fault.write().unwrap_or_else(|e| e.into_inner());
            let Some(armed) = guard.as_mut().filter(|f| f.point == point) else {
                return false;
            };
            if armed.skip > 0 {
                armed.skip -= 1;
                return false;
            }
            match armed.mode {
                FaultMode::Error => {
                    *guard = None;
                    true
                }
                FaultMode::ExitProcess => {
                    // Child-process crash harness only: flush stdout so the
                    // parent's pipe sees the marker, then die without cleanup.
                    use std::io::Write as _;
                    let _ = std::io::stdout().flush();
                    std::process::exit(2);
                }
            }
        }

        #[cfg(not(feature = "fault-injection"))]
        #[inline(always)]
        fn fault_fires(&self, _point: FaultPoint) -> bool {
            false
        }

        fn ensure_not_in_doubt(&self) -> Result<(), DbError> {
            if self.wal_in_doubt.load(Ordering::Acquire) {
                Err(DbError::RecoveryRequired(
                    "a multi-partition commit is in doubt after an I/O error".into(),
                ))
            } else {
                Ok(())
            }
        }

        fn mark_wal_in_doubt(&self) {
            self.wal_in_doubt.store(true, Ordering::Release);
        }

        fn commit_ops(
            handle: &PartitionHandle,
            ops: &[(Vec<u8>, WriteOp)],
            extra_deletes: &[Vec<u8>],
        ) -> Result<(), DbError> {
            Self::commit_ops_with_durability(
                handle,
                ops,
                extra_deletes,
                redb::Durability::Immediate,
            )
        }

        fn commit_ops_with_durability(
            handle: &PartitionHandle,
            ops: &[(Vec<u8>, WriteOp)],
            extra_deletes: &[Vec<u8>],
            durability: redb::Durability,
        ) -> Result<(), DbError> {
            let mut write = handle.begin_write()?;
            write.set_durability(durability).map_err(storage_error)?;
            {
                let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
                for (key, op) in ops {
                    match op {
                        WriteOp::Put(value) => {
                            table
                                .insert(key.as_slice(), value.as_slice())
                                .map_err(storage_error)?;
                        }
                        WriteOp::Delete => {
                            table.remove(key.as_slice()).map_err(storage_error)?;
                        }
                    }
                }
                for key in extra_deletes {
                    table.remove(key.as_slice()).map_err(storage_error)?;
                }
            }
            {
                let _sync = stage::enter(Stage::Sync);
                write.commit().map_err(storage_error)?;
            }
            Ok(())
        }

        /// One operation list per partition. The coordinator already sends each
        /// partition once, so its keys and values are borrowed, never copied.
        fn normalized_writes(writes: &[PartitionWrites]) -> BorrowedWrites<'_> {
            let mut normalized = BorrowedWrites::new();
            for (partition, ops) in writes {
                match normalized.entry(*partition) {
                    Entry::Vacant(entry) => {
                        entry.insert(Cow::Borrowed(ops.as_slice()));
                    }
                    Entry::Occupied(mut entry) => {
                        entry.get_mut().to_mut().extend(ops.iter().cloned())
                    }
                }
            }
            normalized.retain(|_, ops| !ops.is_empty());
            normalized
        }

        fn final_metadata_ops(
            metadata_ops: &[(Vec<u8>, WriteOp)],
            transitions: &LifecycleTransitions,
        ) -> Vec<(Vec<u8>, WriteOp)> {
            let mut ops = metadata_ops.to_vec();
            for published in &transitions.publish_live {
                ops.push((
                    partition_lifecycle_key(*published),
                    WriteOp::Put(vec![PartitionLifecycle::Live.byte()]),
                ));
            }
            // Drop markers are written after live markers so a corrupt batch
            // containing both transitions for one id fails closed.
            for dropped in &transitions.mark_dropped {
                ops.push((
                    partition_lifecycle_key(*dropped),
                    WriteOp::Put(vec![PartitionLifecycle::Dropped.byte()]),
                ));
            }
            ops
        }

        fn write_commit_wal_record(
            &self,
            txn_id: u64,
            record: &MultiPartCommitRecord,
        ) -> Result<Vec<u8>, DbError> {
            let encoded = postcard::to_allocvec(record).map_err(|error| {
                DbError::Storage(format!("could not encode commit WAL record: {error}"))
            })?;
            let key = meta_2pc_key(txn_id);
            let meta = self.handle(0)?;
            Self::commit_ops(&meta, &[(key.clone(), WriteOp::Put(encoded))], &[])?;
            Ok(key)
        }

        /// Roll forward all durable multi-partition commit records. This runs
        /// before lifecycle loading and orphan cleanup during `open`, so files
        /// referenced by committed-but-incomplete batches are authoritative even
        /// if their live markers were never reached before the crash.
        fn recover_commit_wal(&self) -> Result<(), DbError> {
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            let meta = self.handle(0)?;
            let read = meta.begin_read()?;
            let (wal_start, wal_end) = commit_wal_range();
            let mut records = Vec::new();
            {
                let table = read.open_table(KV_TABLE).map_err(storage_error)?;
                let rows = table
                    .range(&wal_start[..]..&wal_end[..])
                    .map_err(storage_error)?;
                for item in rows {
                    let (key, value) = item.map_err(storage_error)?;
                    records.push((key.value().to_vec(), value.value().to_vec()));
                }
            }
            drop(read);
            if records.is_empty() {
                return Ok(());
            }

            for (wal_key, encoded) in records {
                let record: MultiPartCommitRecord =
                    postcard::from_bytes(&encoded).map_err(|error| {
                        DbError::Storage(format!(
                            "corrupt multi-partition commit WAL record {wal_key:02x?}: {error}"
                        ))
                    })?;
                if record.version != WAL_FORMAT_V1 {
                    return Err(DbError::Storage(format!(
                        "unsupported multi-partition commit WAL version {}",
                        record.version
                    )));
                }

                // Data partitions are replayed before metadata, mirroring the
                // original protocol. Puts and deletes are exact final-state key
                // operations, so replay after a partial data commit is idempotent.
                let mut replayed_data = 0usize;
                for (partition, ops) in &record.writes {
                    if *partition == 0 || ops.is_empty() {
                        continue;
                    }
                    replayed_data += 1;
                    if replayed_data == 2 && self.fault_fires(FaultPoint::ExitDuringReplay) {
                        unreachable!("ExitProcess fault mode never returns");
                    }
                    let handle = match self.handle(*partition) {
                        Ok(handle) => handle,
                        Err(_) => self.open_partition(*partition, true)?,
                    };
                    Self::commit_ops(&handle, ops, &[])?;
                }

                let metadata_ops = record
                    .writes
                    .iter()
                    .filter(|(partition, _)| *partition == 0)
                    .flat_map(|(_, ops)| ops.iter().cloned())
                    .collect::<Vec<_>>();
                Self::commit_ops(&meta, &metadata_ops, &[wal_key])?;
            }
            Ok(())
        }

        #[cfg(test)]
        fn scan_commit_wal_keys(&self) -> Result<Vec<Vec<u8>>, DbError> {
            let meta = self.handle(0)?;
            let read = meta.begin_read()?;
            let table = read.open_table(KV_TABLE).map_err(storage_error)?;
            let (wal_start, wal_end) = commit_wal_range();
            let rows = table
                .range(&wal_start[..]..&wal_end[..])
                .map_err(storage_error)?;
            let mut keys = Vec::new();
            for item in rows {
                let (key, _) = item.map_err(storage_error)?;
                keys.push(key.value().to_vec());
            }
            Ok(keys)
        }

        fn persist_lifecycle(
            &self,
            partition: PartitionId,
            state: PartitionLifecycle,
        ) -> Result<(), DbError> {
            let meta = self.handle(0)?;
            let write = meta.begin_write()?;
            {
                let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
                insert_lifecycle_marker(&mut table, partition, state)?;
            }
            write.commit().map_err(storage_error)?;
            self.lifecycle
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(partition, state);
            Ok(())
        }

        /// Partitions whose committed write/catalog registration must be published
        /// live, plus catalog registrations whose committed deletion must tombstone
        /// the partition. Both transitions are written in the partition-zero
        /// transaction for this batch, so a crash cannot leave catalog metadata and
        /// storage lifecycle visibility pointing in opposite directions.
        fn lifecycle_transitions(&self, writes: &[PartitionWrites]) -> LifecycleTransitions {
            let mut publish_candidates = BTreeSet::new();
            let mut written_partitions = BTreeSet::new();
            let mut mark_dropped = BTreeSet::new();
            for (partition, ops) in writes {
                if *partition != 0 && !ops.is_empty() {
                    publish_candidates.insert(*partition);
                    written_partitions.insert(*partition);
                }
                if *partition == 0 {
                    for (key, op) in ops {
                        let Some(partition) = catalog_partition_id(key) else {
                            continue;
                        };
                        if partition == 0 {
                            continue;
                        }
                        match op {
                            WriteOp::Put(_) => {
                                publish_candidates.insert(partition);
                            }
                            WriteOp::Delete => {
                                mark_dropped.insert(partition);
                            }
                        }
                    }
                }
            }

            let states = self.lifecycle.read().unwrap_or_else(|e| e.into_inner());
            let handles = self.partitions.read().unwrap_or_else(|e| e.into_inner());
            let publish_live = publish_candidates
                .into_iter()
                .filter(|partition| {
                    states.get(partition) != Some(&PartitionLifecycle::Live)
                        && (written_partitions.contains(partition)
                            || handles.contains_key(partition))
                })
                .collect();
            LifecycleTransitions {
                publish_live,
                mark_dropped,
            }
        }

        fn note_partitions_live(&self, partitions: &BTreeSet<PartitionId>) {
            let mut states = self.lifecycle.write().unwrap_or_else(|e| e.into_inner());
            for partition in partitions {
                states.insert(*partition, PartitionLifecycle::Live);
            }
        }

        fn note_partitions_dropped(&self, partitions: &BTreeSet<PartitionId>) {
            let mut states = self.lifecycle.write().unwrap_or_else(|e| e.into_inner());
            for partition in partitions {
                states.insert(*partition, PartitionLifecycle::Dropped);
            }
        }
    }

    /// Per-partition operation lists borrowed from a commit batch.
    type BorrowedWrites<'a> = BTreeMap<PartitionId, Cow<'a, [(Vec<u8>, WriteOp)]>>;

    type SnapshotTableCell =
        std::sync::OnceLock<Result<redb::ReadOnlyTable<&'static [u8], &'static [u8]>, String>>;

    struct RedbSnapshotPartition {
        // Field order matters for drop order: the read transaction is released
        // before the partition handle that may unlink a dropped file.
        txn: redb::ReadTransaction,
        /// Snapshot-local table handle opened lazily on first access and retained
        /// for the snapshot's life (E7c): redb's `open_table` re-resolves the
        /// table root on every call, which dominated short point reads. The table
        /// is pinned against THIS snapshot's read transaction — visibility never
        /// changes — and initialization is fallible exactly where the first
        /// access previously failed. Errors are permanent per snapshot (the table
        /// set of a read transaction cannot change), so caching them is sound.
        table: SnapshotTableCell,
        handle: Arc<PartitionHandle>,
    }

    impl RedbSnapshotPartition {
        fn table(&self) -> Result<&redb::ReadOnlyTable<&'static [u8], &'static [u8]>, DbError> {
            let result = self.table.get_or_init(|| {
                self.txn
                    .open_table(KV_TABLE)
                    .map_err(|error| error.to_string())
            });
            match result {
                Ok(table) => Ok(table),
                Err(message) => Err(DbError::Storage(message.clone())),
            }
        }
    }

    struct RedbSnapshot {
        partitions: BTreeMap<PartitionId, RedbSnapshotPartition>,
    }

    impl KvSnapshot for RedbSnapshot {
        fn estimate_range(
            &self,
            partition: PartitionId,
            start: &[u8],
            end: &[u8],
        ) -> Result<Option<u64>, DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(Some(0));
            };
            partition
                .handle
                .sizes
                .estimate(partition.table()?, start, end)
                .map(Some)
        }

        fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(None);
            };
            let table = partition.table()?;
            table
                .get(key)
                .map_err(storage_error)?
                .map(|guard| guard.value().to_vec())
                .map_or(Ok(None), |v| Ok(Some(v)))
        }

        fn get_with(
            &self,
            partition: PartitionId,
            key: &[u8],
            f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
        ) -> Result<bool, DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(false);
            };
            let table = partition.table()?;
            let Some(guard) = table.get(key).map_err(storage_error)? else {
                return Ok(false);
            };
            f(guard.value())?;
            Ok(true)
        }

        fn scan(
            &self,
            partition: PartitionId,
            start: &[u8],
            end: &[u8],
        ) -> Result<Box<dyn Iterator<Item = Result<KvPair, DbError>> + Send>, DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(Box::new(Vec::new().into_iter()));
            };
            let table = partition.table()?;
            let iter = table.range(start..end).map_err(storage_error)?;
            let mut rows = Vec::new();
            for item in iter {
                let (key, value) = item.map_err(storage_error)?;
                rows.push((key.value().to_vec(), value.value().to_vec()));
            }
            Ok(Box::new(rows.into_iter().map(Ok)))
        }

        fn visit(
            &self,
            partition: PartitionId,
            start: &[u8],
            end: &[u8],
            visitor: &mut Visitor<'_>,
        ) -> Result<(), DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(());
            };
            use crate::profile::{Phase, timed};
            let table = timed(Phase::TableHandle, || partition.table())?;
            // Native borrowed walk straight off the redb range cursor: rows are
            // never collected, and Stop drops the cursor at once.
            let range =
                timed(Phase::RangeSetup, || table.range(start..end)).map_err(storage_error)?;
            timed(Phase::Visit, || {
                for item in range {
                    let (key, value) = item.map_err(storage_error)?;
                    let step = timed(Phase::Visitor, || visitor(key.value(), value.value()))?;
                    if step == Visit::Stop {
                        break;
                    }
                }
                Ok(())
            })
        }

        fn visit_reverse(
            &self,
            partition: PartitionId,
            start: &[u8],
            end: &[u8],
            visitor: &mut Visitor<'_>,
        ) -> Result<(), DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(());
            };
            let table = partition.table()?;
            for item in table.range(start..end).map_err(storage_error)?.rev() {
                let (key, value) = item.map_err(storage_error)?;
                if visitor(key.value(), value.value())? == Visit::Stop {
                    break;
                }
            }
            Ok(())
        }

        fn for_each(
            &self,
            partition: PartitionId,
            visitor: &mut KvVisitor<'_>,
        ) -> Result<(), DbError> {
            let Some(partition) = self.partitions.get(&partition) else {
                return Ok(());
            };
            let table = partition.table()?;
            for item in table.range(..).map_err(storage_error)? {
                let (key, value) = item.map_err(storage_error)?;
                visitor(key.value(), value.value())?;
            }
            Ok(())
        }
    }

    impl OrderedKv for RedbKv {
        fn physical_usage(&self) -> Result<Option<PhysicalUsage>, DbError> {
            let partitions = self
                .partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect::<Vec<_>>();
            let mut usage = PhysicalUsage::default();
            for partition in partitions {
                let guard = partition.db.lock().unwrap_or_else(|e| e.into_inner());
                let db = guard
                    .as_ref()
                    .ok_or_else(|| DbError::Storage("partition store is closed".into()))?;
                usage.add(crate::redb_file::physical_usage(db, &partition.path)?);
            }
            Ok(Some(usage))
        }

        fn ordinary_commit_durable(&self) -> bool {
            self.options.durability.ordinary_commit_is_durable()
        }

        fn live_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
            let states = self.lifecycle.read().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<PartitionId> = states
                .iter()
                .filter(|(_, state)| **state == PartitionLifecycle::Live)
                .map(|(id, _)| *id)
                .collect();
            if !ids.contains(&0) {
                ids.push(0);
            }
            ids.sort_unstable();
            Ok(ids)
        }

        fn dropped_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
            let states = self.lifecycle.read().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<PartitionId> = states
                .iter()
                .filter(|(_, state)| **state == PartitionLifecycle::Dropped)
                .map(|(id, _)| *id)
                .collect();
            ids.sort_unstable();
            Ok(ids)
        }

        fn sync(&self) -> Result<(), DbError> {
            self.ensure_not_in_doubt()?;
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            self.ensure_not_in_doubt()?;
            let handles: Vec<Arc<PartitionHandle>> = self
                .partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            for handle in handles {
                // An empty immediate redb commit republishes the current root with
                // durable ordering. redb guarantees that this also persists earlier
                // non-durable commits in the same file.
                Self::commit_ops(&handle, &[], &[])?;
            }
            Ok(())
        }

        fn close(&self) -> Result<(), DbError> {
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            let handles: Vec<Arc<PartitionHandle>> = {
                let mut guard = self.partitions.write().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard).into_values().collect()
            };
            if self.options.durability == RedbDurability::None {
                for handle in &handles {
                    Self::commit_ops(handle, &[], &[])?;
                }
            }
            for handle in &handles {
                // Close even when an old snapshot pins the Arc. redb transactions
                // may retain internal resources briefly, but dropping this handle's
                // Database object is synchronous and immediate reopen is no longer
                // dependent on the commit coordinator still owning RedbKv.
                handle.close_and_unlink_if_needed();
            }
            drop(handles);
            Ok(())
        }

        fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
            // Fast reject before locking; the decisive check is inside the guard
            // so a commit failure cannot race the lock acquisition.
            self.ensure_not_in_doubt()?;
            #[cfg(feature = "fault-injection")]
            {
                let barrier = self
                    .snapshot_pre_lock_barrier
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(barrier) = barrier {
                    barrier.wait();
                }
            }
            let _consistency = self.consistency.read().unwrap_or_else(|e| e.into_inner());
            self.ensure_not_in_doubt()?;
            let handles: Vec<Arc<PartitionHandle>> = self
                .partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            let mut partitions = BTreeMap::new();
            for handle in handles {
                let txn = handle.begin_read()?;
                partitions.insert(
                    handle.id,
                    RedbSnapshotPartition {
                        txn,
                        table: std::sync::OnceLock::new(),
                        handle,
                    },
                );
            }
            Ok(Arc::new(RedbSnapshot { partitions }))
        }

        fn apply_batch(
            &self,
            writes: &[(PartitionId, Vec<(Vec<u8>, WriteOp)>)],
        ) -> Result<(), DbError> {
            self.ensure_not_in_doubt()?;
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            self.ensure_not_in_doubt()?;
            let normalized = Self::normalized_writes(writes);
            if normalized.is_empty() {
                return Ok(());
            }
            #[cfg(feature = "fault-injection")]
            self.physical_commits.fetch_add(1, Ordering::AcqRel);
            let transitions = self.lifecycle_transitions(writes);
            let metadata_input = normalized.get(&0).map_or(&[][..], |ops| ops.as_ref());
            let metadata_ops = Self::final_metadata_ops(metadata_input, &transitions);
            let data_writes = normalized
                .iter()
                .filter(|(partition, _)| **partition != 0)
                .map(|(partition, ops)| (*partition, ops.as_ref()))
                .collect::<Vec<_>>();

            // Resolve all partition handles before the first commit so a missing
            // partition cannot itself cause a partially applied batch.
            let mut handles = BTreeMap::new();
            for (partition, _) in &data_writes {
                let handle = self.handle(*partition)?;
                handles.insert(*partition, handle);
            }
            let meta = self.handle(0)?;

            let touched_files = data_writes.len() + usize::from(!metadata_ops.is_empty());
            if touched_files <= 1 {
                // A single redb transaction is already atomic. This fast path
                // covers ordinary unpartitioned/metadata-only commits and writes
                // to one already-live data partition.
                if self.fault_fires(FaultPoint::BeforeSingleFileCommit) {
                    return Err(DbError::Storage(
                        "injected fault before single-file commit".into(),
                    ));
                }
                if let Some((partition, ops)) = data_writes.first() {
                    let handle = handles
                        .get(partition)
                        .expect("all batch partitions were resolved before writing");
                    if let Err(error) = Self::commit_ops_with_durability(
                        handle,
                        ops,
                        &[],
                        self.options.durability.redb(),
                    ) {
                        // The redb commit may or may not be durable; redb keeps
                        // the file consistent either way, but this process can no
                        // longer tell which state it is in.
                        self.mark_wal_in_doubt();
                        return Err(DbError::CommitOutcomeUnknown {
                            batch_id: None,
                            detail: format!("single-file commit outcome uncertain: {error}"),
                        });
                    }
                } else if let Err(error) = Self::commit_ops_with_durability(
                    &meta,
                    &metadata_ops,
                    &[],
                    self.options.durability.redb(),
                ) {
                    self.mark_wal_in_doubt();
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: None,
                        detail: format!("single-file metadata commit outcome uncertain: {error}"),
                    });
                }
                if self.fault_fires(FaultPoint::SingleFileCommitAcknowledgement) {
                    self.mark_wal_in_doubt();
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: None,
                        detail: "injected lost acknowledgement of a durable single-file commit"
                            .into(),
                    });
                }
            } else {
                // Multi-file batch: make the roll-forward record durable before
                // any data commit. After that point the batch is logically
                // committed; startup recovery replays exact final-state key
                // operations idempotently if the process dies before completion.
                let mut wal_writes: Vec<PartitionWrites> = data_writes
                    .iter()
                    .map(|(partition, ops)| (*partition, ops.to_vec()))
                    .collect();
                wal_writes.push((0, metadata_ops.clone()));
                wal_writes.sort_by_key(|(partition, _)| *partition);
                let record = MultiPartCommitRecord {
                    version: WAL_FORMAT_V1,
                    writes: wal_writes,
                };
                let txn_id = self.next_wal_id.fetch_add(1, Ordering::AcqRel);
                if self.fault_fires(FaultPoint::BeforeWalWrite) {
                    // Injected pre-commit failure: nothing durable, ordinary
                    // error, backend stays usable.
                    return Err(DbError::Storage("injected fault before WAL write".into()));
                }
                let wal_key = match self.write_commit_wal_record(txn_id, &record) {
                    Ok(key) => key,
                    Err(error) => {
                        // The WAL write is itself a redb commit: it may be durable
                        // even though an error came back. If it is durable,
                        // startup recovery will roll the batch forward, so no
                        // rollback can be promised and no new work is safe in this
                        // process.
                        self.mark_wal_in_doubt();
                        return Err(DbError::CommitOutcomeUnknown {
                            batch_id: Some(txn_id),
                            detail: format!("commit WAL record outcome uncertain: {error}"),
                        });
                    }
                };

                // Test harness: the WAL write succeeded, but the caller cannot
                // distinguish a durable commit whose acknowledgement was lost —
                // the outcome is genuinely unknown, and reopening rolls forward.
                if self.fault_fires(FaultPoint::WalCommit) {
                    self.mark_wal_in_doubt();
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: Some(txn_id),
                        detail: "injected lost acknowledgement of durable WAL commit".into(),
                    });
                }
                if self.fault_fires(FaultPoint::ExitAfterWalDurable) {
                    unreachable!("ExitProcess fault mode never returns");
                }

                for (data_index, (partition, ops)) in data_writes.iter().enumerate() {
                    let handle = handles
                        .get(partition)
                        .expect("all batch partitions were resolved before writing");
                    let data_point = match data_index {
                        0 => FaultPoint::FirstDataCommit,
                        _ => FaultPoint::SecondDataCommit,
                    };
                    if self.fault_fires(data_point) {
                        self.mark_wal_in_doubt();
                        return Err(DbError::CommitOutcomeUnknown {
                            batch_id: Some(txn_id),
                            detail: format!(
                                "injected data-file commit failure after durable WAL intent: {error}",
                                error = "synthetic I/O error"
                            ),
                        });
                    }
                    if let Err(error) = Self::commit_ops(handle, ops, &[]) {
                        // The roll-forward intent is durable; recovery completes
                        // the batch. The outcome is unknown to this caller and no
                        // rollback is possible.
                        self.mark_wal_in_doubt();
                        return Err(DbError::CommitOutcomeUnknown {
                            batch_id: Some(txn_id),
                            detail: format!(
                                "data file commit failed after durable WAL intent; recovery will roll forward: {error}"
                            ),
                        });
                    }
                    if data_index == 0 && self.fault_fires(FaultPoint::ExitAfterFirstDataCommit) {
                        unreachable!("ExitProcess fault mode never returns");
                    }
                }
                if self.fault_fires(FaultPoint::FinalMetadataCommit) {
                    self.mark_wal_in_doubt();
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: Some(txn_id),
                        detail: "injected final metadata commit failure".into(),
                    });
                }
                if let Err(error) = Self::commit_ops(&meta, &metadata_ops, &[wal_key]) {
                    self.mark_wal_in_doubt();
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: Some(txn_id),
                        detail: format!(
                            "final metadata commit failed after durable WAL intent; recovery will roll forward: {error}"
                        ),
                    });
                }
                if self.fault_fires(FaultPoint::ExitAfterFinalMetadata) {
                    unreachable!("ExitProcess fault mode never returns");
                }
            }

            if !transitions.publish_live.is_empty() {
                self.note_partitions_live(&transitions.publish_live);
            }
            if !transitions.mark_dropped.is_empty() {
                self.note_partitions_dropped(&transitions.mark_dropped);
            }
            Ok(())
        }

        fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
            self.ensure_not_in_doubt()?;
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            self.ensure_not_in_doubt()?;
            if partition == 0 {
                self.open_partition(0, true)?;
                return Ok(());
            }
            let state = self
                .lifecycle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&partition)
                .copied();
            if state == Some(PartitionLifecycle::Dropped) {
                return Err(DbError::Partition(format!(
                    "partition {partition} has been dropped"
                )));
            }
            if self
                .partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&partition)
            {
                return Ok(());
            }

            if state == Some(PartitionLifecycle::Live) {
                return Err(DbError::Storage(format!(
                    "live partition {partition} is missing from the open partition map"
                )));
            }
            let path = self.partition_path(partition);
            if path.exists() {
                // A non-live file is quarantined, never trusted. Startup normally
                // unlinks it, but deletion can be deferred on Windows; if the id
                // is later reused, reuse must either remove that orphan first or
                // fail rather than adopting stale bytes.
                std::fs::remove_file(&path).map_err(|error| {
                    DbError::Storage(format!(
                        "could not remove orphaned partition file {} before reuse: {error}",
                        path.display()
                    ))
                })?;
            }
            self.open_partition(partition, true)?;
            if state.is_none() {
                // Pending is process-local only. There is no need to dirty
                // partition zero outside the commit coordinator: an unknown file
                // and a pending file are both ignored on reopen. The partition
                // becomes durable live only when a commit batch publishes it in
                // partition 0.
                self.lifecycle
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(partition, PartitionLifecycle::Pending);
            }
            Ok(())
        }

        fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
            self.ensure_not_in_doubt()?;
            if partition == 0 {
                return Err(DbError::Partition(
                    "the metadata partition cannot be dropped".into(),
                ));
            }
            let _consistency = self.consistency.write().unwrap_or_else(|e| e.into_inner());
            self.ensure_not_in_doubt()?;
            let known = self
                .partitions
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&partition)
                || self
                    .lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&partition)
                || self.partition_path(partition).exists();
            if !known {
                return Ok(());
            }

            // Persist the drop tombstone before removing the in-memory handle. A
            // stale file left by a deferred/failed unlink can therefore never be
            // resurrected into the live partition map by a later reopen.
            self.persist_lifecycle(partition, PartitionLifecycle::Dropped)?;
            let handle = self
                .partitions
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&partition);
            if let Some(handle) = handle {
                handle.unlink_on_drop.store(true, Ordering::Release);
                // If no snapshot holds the handle this is the last strong Arc and
                // Drop unlinks now; otherwise unlink happens when readers finish.
                drop(handle);
            } else {
                let _ = std::fs::remove_file(self.partition_path(partition));
            }
            Ok(())
        }
    }

    impl Drop for RedbKv {
        fn drop(&mut self) {
            let _ = self.close();
        }
    }

    fn insert_lifecycle_marker(
        table: &mut redb::Table<'_, &[u8], &[u8]>,
        partition: PartitionId,
        state: PartitionLifecycle,
    ) -> Result<(), DbError> {
        let key = partition_lifecycle_key(partition);
        let value = [state.byte()];
        table
            .insert(key.as_slice(), &value[..])
            .map_err(storage_error)?;
        Ok(())
    }

    fn storage_error(error: impl std::fmt::Display) -> DbError {
        DbError::Storage(error.to_string())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn snapshot_value(kv: &RedbKv, partition: PartitionId, key: &[u8]) -> Option<Vec<u8>> {
            kv.snapshot().unwrap().get(partition, key).unwrap()
        }

        #[test]
        fn redb_multi_partition_batch_uses_and_clears_rollforward_wal() {
            let root = tempfile::tempdir().unwrap();
            let kv = RedbKv::open(root.path()).unwrap();
            kv.ensure_partition(1).unwrap();
            kv.ensure_partition(2).unwrap();
            kv.apply_batch(&[
                (1, vec![(b"a".to_vec(), WriteOp::Put(b"one".to_vec()))]),
                (2, vec![(b"b".to_vec(), WriteOp::Put(b"two".to_vec()))]),
            ])
            .unwrap();

            assert!(
                kv.scan_commit_wal_keys().unwrap().is_empty(),
                "completed multi-partition batch must delete its WAL record"
            );
            assert_eq!(snapshot_value(&kv, 1, b"a"), Some(b"one".to_vec()));
            assert_eq!(snapshot_value(&kv, 2, b"b"), Some(b"two".to_vec()));
            assert_eq!(
                kv.lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&1),
                Some(&PartitionLifecycle::Live)
            );
            assert_eq!(
                kv.lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&2),
                Some(&PartitionLifecycle::Live)
            );
        }

        #[test]
        fn redb_startup_rolls_forward_partial_multi_partition_commit_before_cleanup() {
            let root = tempfile::tempdir().unwrap();
            let partition_one_ops = vec![(b"a".to_vec(), WriteOp::Put(b"one".to_vec()))];
            let partition_two_ops = vec![(b"b".to_vec(), WriteOp::Put(b"two".to_vec()))];
            let metadata_ops = vec![
                (
                    partition_lifecycle_key(1),
                    WriteOp::Put(vec![PartitionLifecycle::Live.byte()]),
                ),
                (
                    partition_lifecycle_key(2),
                    WriteOp::Put(vec![PartitionLifecycle::Live.byte()]),
                ),
                (b"meta-test".to_vec(), WriteOp::Put(b"visible".to_vec())),
            ];
            let record = MultiPartCommitRecord {
                version: WAL_FORMAT_V1,
                writes: vec![
                    (1, partition_one_ops.clone()),
                    (2, partition_two_ops.clone()),
                    (0, metadata_ops),
                ],
            };

            {
                let kv = RedbKv::open(root.path()).unwrap();
                kv.ensure_partition(1).unwrap();
                kv.ensure_partition(2).unwrap();
                kv.write_commit_wal_record(7, &record).unwrap();
                // Simulate a crash after the first data partition commit but
                // before partition two and the final metadata/WAL-deletion commit.
                let handle = kv.handle(1).unwrap();
                RedbKv::commit_ops(&handle, &partition_one_ops, &[]).unwrap();
            }

            let kv = RedbKv::open(root.path()).unwrap();
            assert!(
                kv.scan_commit_wal_keys().unwrap().is_empty(),
                "recovery must remove the completed WAL record"
            );
            assert_eq!(snapshot_value(&kv, 1, b"a"), Some(b"one".to_vec()));
            assert_eq!(snapshot_value(&kv, 2, b"b"), Some(b"two".to_vec()));
            assert_eq!(
                snapshot_value(&kv, 0, b"meta-test"),
                Some(b"visible".to_vec())
            );
            assert_eq!(
                kv.lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&1),
                Some(&PartitionLifecycle::Live)
            );
            assert_eq!(
                kv.lifecycle
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&2),
                Some(&PartitionLifecycle::Live)
            );
            assert!(root.path().join("chunks/part_1.redb").exists());
            assert!(root.path().join("chunks/part_2.redb").exists());

            // A second reopen proves the replayed partitions were classified as
            // committed-live rather than cleaned as pending orphan files.
            drop(kv);
            let reopened = RedbKv::open(root.path()).unwrap();
            assert_eq!(snapshot_value(&reopened, 1, b"a"), Some(b"one".to_vec()));
            assert_eq!(snapshot_value(&reopened, 2, b"b"), Some(b"two".to_vec()));
        }
    }
}

#[cfg(all(feature = "redb", feature = "fault-injection"))]
pub use redb_backend::FaultMode;
#[cfg(feature = "redb")]
pub use redb_backend::{FaultPoint, PartitionHandle, RedbKv};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_snapshot_is_isolated_and_forked() {
        let kv = InMemoryKv::default();
        kv.apply_batch(&[(0, vec![(b"a".to_vec(), WriteOp::Put(b"one".to_vec()))])])
            .unwrap();
        let snap = kv.snapshot().unwrap();
        let fork = kv.fork();
        kv.apply_batch(&[(0, vec![(b"a".to_vec(), WriteOp::Put(b"two".to_vec()))])])
            .unwrap();
        assert_eq!(snap.get(0, b"a").unwrap(), Some(b"one".to_vec()));
        assert_eq!(
            fork.snapshot().unwrap().get(0, b"a").unwrap(),
            Some(b"one".to_vec())
        );
        assert_eq!(
            kv.snapshot().unwrap().get(0, b"a").unwrap(),
            Some(b"two".to_vec())
        );
    }

    #[test]
    fn memory_scan_range_is_ordered() {
        let kv = InMemoryKv::default();
        kv.apply_batch(&[(
            0,
            vec![
                (b"a".to_vec(), WriteOp::Put(vec![1])),
                (b"c".to_vec(), WriteOp::Put(vec![3])),
                (b"b".to_vec(), WriteOp::Put(vec![2])),
            ],
        )])
        .unwrap();
        let rows: Vec<_> = kv
            .snapshot()
            .unwrap()
            .scan(0, b"a", b"c")
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![(b"a".to_vec(), vec![1]), (b"b".to_vec(), vec![2])]
        );
    }
}
