//! Single-file redb layout: one file for all logical partitions.
//!
//! The file has one table with checked big-endian namespaces: a reserved
//! metadata range (`0x00`) for the format marker, layout id, partition
//! lifecycle and (in the diagnostic grouped prototype) the multi-group commit
//! journal, and a data range (`0x01`) followed by the logical partition id and
//! the caller key. A batch commits in one redb transaction. The losing grouped
//! 4/16/64 variants are compiled only with the non-default `grouped-layouts`
//! feature; there a batch spanning groups writes a durable journal record in
//! group zero, applies each group transaction idempotently, then clears the
//! journal, and reopen completes any interrupted replay before serving
//! snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
#[cfg(feature = "fault-injection")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use redb::{Database, ReadOnlyTable, ReadTransaction, ReadableDatabase as _, ReadableTable as _};
use serde::{Deserialize, Serialize};
use trixdb_core::{DbError, PartitionId};

use super::key_codec::META_PARTITION;
#[cfg(feature = "fault-injection")]
use super::kv::FaultMode;
use super::kv::{
    FaultPoint, KV_TABLE, KvPair, KvSnapshot, KvVisitor, OrderedKv, PartitionWrites,
    RedbDurability, StorageLayout, StoreOptions, Visit, Visitor, WriteOp,
};
use super::redb_file::{
    RangeSizes, create_new_redb_file, open_validated_redb, read_existing_kv_values,
    read_kv_value_if_present,
};

const META_PREFIX: u8 = 0x00;
/// First byte of the first partition's data keys. Each byte the partition id
/// needs adds one to it.
const DATA_PREFIX: u8 = 0x01;
const META_MARKER_TAG: u8 = 0x01;
const META_LAYOUT_TAG: u8 = 0x02;
const META_LIFECYCLE_TAG: u8 = 0x03;
const META_WAL_TAG: u8 = 0x04;
const GROUP_MARKER_KEY: [u8; 2] = [META_PREFIX, META_MARKER_TAG];
const GROUP_LAYOUT_KEY: [u8; 2] = [META_PREFIX, META_LAYOUT_TAG];
const GROUP_WAL_KEY: [u8; 2] = [META_PREFIX, META_WAL_TAG];
const GROUP_MARKER_VALUE: &[u8] = b"TRIXDB-LAYOUT\x03";
const COMMIT_RECORD_VERSION: u8 = 1;

const LIFECYCLE_PENDING: u8 = b'P';
const LIFECYCLE_LIVE: u8 = b'L';
const LIFECYCLE_DROPPED: u8 = b'D';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    Pending,
    Live,
    Dropped,
}

impl Lifecycle {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MultiGroupCommitRecord {
    version: u8,
    writes: Vec<PartitionWrites>,
}

fn storage_error(error: impl std::fmt::Display) -> DbError {
    DbError::Storage(error.to_string())
}

fn layout_divider(layout: StorageLayout) -> Result<Option<u64>, DbError> {
    match layout {
        StorageLayout::SingleFile => Ok(None),
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped4 => Ok(Some(4)),
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped16 => Ok(Some(16)),
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped64 => Ok(Some(64)),
        StorageLayout::FilePerPartition => Err(DbError::Storage(
            "file-per-partition is implemented by RedbKv, not the single-file layout".into(),
        )),
    }
}

fn group_of(divider: Option<u64>, partition: PartitionId) -> u64 {
    divider.map_or(0, |size| partition / size)
}

/// What the data keys of `partition` start with: how many bytes the id has,
/// then those bytes. Partition zero, most of any database, takes one byte.
fn data_prefix(partition: PartitionId) -> DataPrefix {
    let len = 8 - partition.leading_zeros() as usize / 8;
    let mut bytes = [0u8; 9];
    bytes[0] = DATA_PREFIX + len as u8;
    bytes[1..=len].copy_from_slice(&partition.to_be_bytes()[8 - len..]);
    DataPrefix {
        bytes,
        len: len + 1,
    }
}

struct DataPrefix {
    bytes: [u8; 9],
    len: usize,
}

impl DataPrefix {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn data_key(partition: PartitionId, key: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(9 + key.len());
    encoded.extend_from_slice(data_prefix(partition).as_slice());
    encoded.extend_from_slice(key);
    encoded
}

fn partition_end(partition: PartitionId) -> Vec<u8> {
    if partition == u64::MAX {
        vec![DATA_PREFIX + 9]
    } else {
        data_prefix(partition + 1).as_slice().to_vec()
    }
}

fn lifecycle_key(partition: PartitionId) -> Vec<u8> {
    let mut key = Vec::with_capacity(10);
    key.push(META_PREFIX);
    key.push(META_LIFECYCLE_TAG);
    key.extend_from_slice(&partition.to_be_bytes());
    key
}

fn catalog_partition_id(key: &[u8]) -> Option<PartitionId> {
    if key.len() != 13 || key.first().copied() != Some(META_PARTITION) {
        return None;
    }
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&key[5..13]);
    Some(PartitionId::from_be_bytes(raw))
}

fn group_file_name(layout: StorageLayout, group: u64) -> String {
    match layout {
        StorageLayout::SingleFile => "single.redb".to_string(),
        _ => format!("group-{group:016x}.redb"),
    }
}

/// One physical redb file of the single-file or grouped layout.
struct GroupDb {
    path: PathBuf,
    db: Mutex<Option<Database>>,
    sizes: RangeSizes,
}

fn validate_group_marker(
    db: &dyn redb::ReadableDatabase,
    path: &Path,
    layout: StorageLayout,
) -> Result<(), DbError> {
    let marker = read_kv_value_if_present(db, &GROUP_MARKER_KEY)?;
    let Some(bytes) = marker else {
        return Err(DbError::Storage(format!(
            "store {} carries no layout format marker; refusing to initialize a pre-existing unmarked file",
            path.display()
        )));
    };
    if bytes != GROUP_MARKER_VALUE {
        return Err(DbError::Storage(format!(
            "unsupported layout marker {bytes:?} in {}",
            path.display()
        )));
    }
    let stored_layout = read_kv_value_if_present(db, &GROUP_LAYOUT_KEY)?;
    match stored_layout.as_deref() {
        Some([id]) if StorageLayout::from_id(*id) == Some(layout) => Ok(()),
        Some([id]) => {
            if let Some(recorded) = StorageLayout::from_id(*id) {
                Err(DbError::Storage(format!(
                    "store {} has layout id {}, expected {} ({layout:?})",
                    path.display(),
                    recorded.id(),
                    layout.id()
                )))
            } else {
                Err(DbError::Storage(format!(
                    "store {} records unknown layout id {id}, expected {} ({layout:?})",
                    path.display(),
                    layout.id()
                )))
            }
        }
        Some(bytes) => Err(DbError::Storage(format!(
            "malformed layout id {bytes:?} in {}",
            path.display()
        ))),
        None => Err(DbError::Storage(format!(
            "store {} carries no layout id",
            path.display()
        ))),
    }
}

/// Read the marker and layout id of one single/grouped store file without
/// mutating it (recovery-required files are inspected on a private copy).
pub(crate) fn read_layout_file_marker(path: &Path) -> Result<StorageLayout, DbError> {
    let [marker, stored_layout] = read_existing_kv_values(
        path,
        "layout store file",
        [&GROUP_MARKER_KEY, &GROUP_LAYOUT_KEY],
    )?;
    let Some(marker) = marker else {
        return Err(DbError::Storage(format!(
            "store {} carries no layout format marker; refusing to initialize a pre-existing unmarked file",
            path.display()
        )));
    };
    if marker != GROUP_MARKER_VALUE {
        return Err(DbError::Storage(format!(
            "unsupported layout marker {marker:?} in {}",
            path.display()
        )));
    }
    match stored_layout.as_deref() {
        Some([id]) => StorageLayout::from_id(*id).ok_or_else(|| {
            DbError::Storage(format!(
                "store {} records unsupported storage layout id {id}",
                path.display()
            ))
        }),
        Some(bytes) => Err(DbError::Storage(format!(
            "malformed layout id {bytes:?} in {}",
            path.display()
        ))),
        None => Err(DbError::Storage(format!(
            "store {} carries no layout id",
            path.display()
        ))),
    }
}

impl GroupDb {
    /// Open an existing group file, validating the redb header and TrixDB
    /// marker/layout id via read-only transactions before any recovery or
    /// table creation can write to the file.
    fn open_existing(
        path: PathBuf,
        layout: StorageLayout,
        cache: usize,
    ) -> Result<Arc<Self>, DbError> {
        let (db, ()) = open_validated_redb(&path, "layout group file", cache, |db| {
            validate_group_marker(db, &path, layout)
        })?;
        Ok(Arc::new(Self {
            path,
            db: Mutex::new(Some(db)),
            sizes: RangeSizes::default(),
        }))
    }

    /// Create a brand-new group file exclusively and initialize its marker
    /// and layout id together with the empty table.
    fn create_new(
        path: PathBuf,
        layout: StorageLayout,
        cache: usize,
    ) -> Result<Arc<Self>, DbError> {
        let db = create_new_redb_file(&path, "layout group file", cache)?;
        {
            let mut write = db.begin_write().map_err(storage_error)?;
            write
                .set_durability(redb::Durability::Immediate)
                .map_err(storage_error)?;
            {
                let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
                table
                    .insert(&GROUP_MARKER_KEY[..], GROUP_MARKER_VALUE)
                    .map_err(storage_error)?;
                table
                    .insert(&GROUP_LAYOUT_KEY[..], &StorageLayout::as_bytes(layout)[..])
                    .map_err(storage_error)?;
            }
            write.commit().map_err(storage_error)?;
        }
        Ok(Arc::new(Self {
            path,
            db: Mutex::new(Some(db)),
            sizes: RangeSizes::default(),
        }))
    }

    fn begin_read(&self) -> Result<ReadTransaction, DbError> {
        let guard = self.db.lock().unwrap_or_else(|error| error.into_inner());
        let db = guard
            .as_ref()
            .ok_or_else(|| DbError::Storage("layout store is closed".into()))?;
        db.begin_read().map_err(storage_error)
    }

    fn begin_write(&self) -> Result<redb::WriteTransaction, DbError> {
        let guard = self.db.lock().unwrap_or_else(|error| error.into_inner());
        let db = guard
            .as_ref()
            .ok_or_else(|| DbError::Storage("layout store is closed".into()))?;
        db.begin_write().map_err(storage_error)
    }

    fn flush(&self, durability: RedbDurability) -> Result<(), DbError> {
        let mut write = self.begin_write()?;
        write
            .set_durability(durability.redb())
            .map_err(storage_error)?;
        {
            let _table = write.open_table(KV_TABLE).map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)
    }

    fn close(&self) {
        self.db
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

type SnapshotTableCell = OnceLock<Result<ReadOnlyTable<&'static [u8], &'static [u8]>, String>>;

struct FileSnapshot {
    txn: ReadTransaction,
    table: SnapshotTableCell,
    db: Arc<GroupDb>,
}

impl FileSnapshot {
    fn new(db: Arc<GroupDb>, txn: ReadTransaction) -> Self {
        Self {
            txn,
            table: OnceLock::new(),
            db,
        }
    }

    fn table(&self) -> Result<&ReadOnlyTable<&'static [u8], &'static [u8]>, DbError> {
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

// Counts belong to a membership epoch, shared by snapshots until a key is
// inserted or removed. Bounds and entries are capped, and old snapshots keep
// their own epoch when later commits change membership.
const COUNT_CACHE_ENTRIES: usize = 32;
const COUNT_CACHE_BOUND_BYTES: usize = 1024;
const COUNT_CHANGE_KEYS: usize = 128;
const COUNT_CHANGE_BYTES: usize = 16 * 1024;

#[derive(Clone)]
struct CountEntry {
    partition: PartitionId,
    start: Box<[u8]>,
    end: Box<[u8]>,
    count: u64,
}

#[derive(Default)]
struct CountEpoch {
    entries: Mutex<Vec<CountEntry>>,
}

impl CountEpoch {
    fn eligible(start: &[u8], end: &[u8]) -> bool {
        start.len().saturating_add(end.len()) <= COUNT_CACHE_BOUND_BYTES
    }

    fn get(&self, partition: PartitionId, start: &[u8], end: &[u8]) -> Option<u64> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .iter()
            .find(|entry| {
                entry.partition == partition
                    && entry.start.as_ref() == start
                    && entry.end.as_ref() == end
            })
            .map(|entry| entry.count)
    }

    fn insert(&self, partition: PartitionId, start: &[u8], end: &[u8], count: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.iter().any(|entry| {
            entry.partition == partition
                && entry.start.as_ref() == start
                && entry.end.as_ref() == end
        }) {
            return;
        }
        if entries.len() == COUNT_CACHE_ENTRIES {
            entries.remove(0);
        }
        entries.push(CountEntry {
            partition,
            start: start.into(),
            end: end.into(),
            count,
        });
    }

    fn rollover(&self, changes: &CountChanges, dropped: &BTreeSet<PartitionId>) -> Self {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entries = if changes.overflow {
            Vec::new()
        } else {
            entries
                .iter()
                .filter(|entry| {
                    !dropped.contains(&entry.partition)
                        && !changes.keys.iter().any(|(partition, key)| {
                            *partition == entry.partition
                                && entry.start.as_ref() <= key.as_slice()
                                && key.as_slice() < entry.end.as_ref()
                        })
                })
                .cloned()
                .collect()
        };
        Self {
            entries: Mutex::new(entries),
        }
    }
}

// Only membership changes matter. On a large batch, discard all cached
// ranges instead of retaining an unbounded list of keys.
#[derive(Default)]
struct CountChanges {
    keys: Vec<(PartitionId, Vec<u8>)>,
    bytes: usize,
    overflow: bool,
}

impl CountChanges {
    fn record(&mut self, partition: PartitionId, key: &[u8]) {
        if self.overflow {
            return;
        }
        if self.keys.len() == COUNT_CHANGE_KEYS
            || self.bytes.saturating_add(key.len()) > COUNT_CHANGE_BYTES
        {
            self.overflow = true;
            self.keys.clear();
            return;
        }
        self.bytes += key.len();
        self.keys.push((partition, key.to_vec()));
    }

    fn changed(&self) -> bool {
        self.overflow || !self.keys.is_empty()
    }
}

struct GroupedSnapshot {
    divider: Option<u64>,
    groups: BTreeMap<u64, FileSnapshot>,
    counts: Arc<CountEpoch>,
}

impl GroupedSnapshot {
    fn file(&self, partition: PartitionId) -> Option<&FileSnapshot> {
        self.groups.get(&group_of(self.divider, partition))
    }
}

impl KvSnapshot for GroupedSnapshot {
    fn estimate_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Option<u64>, DbError> {
        let Some(file) = self.file(partition) else {
            return Ok(Some(0));
        };
        let (start, end) = (data_key(partition, start), data_key(partition, end));
        file.db
            .sizes
            .estimate(file.table()?, &start, &end)
            .map(Some)
    }

    fn count_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        if start >= end {
            cancel.check()?;
            return Ok(0);
        }
        cancel.check()?;
        let cacheable = CountEpoch::eligible(start, end);
        if cacheable && let Some(count) = self.counts.get(partition, start, end) {
            return Ok(count);
        }
        let Some(file) = self.file(partition) else {
            return Ok(0);
        };
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = file.table()?;
        let mut count = 0u64;
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
        {
            item.map_err(storage_error)?;
            count += 1;
            if count.is_multiple_of(256) {
                cancel.check()?;
            }
        }
        cancel.check()?;
        if cacheable {
            self.counts.insert(partition, start, end, count);
        }
        Ok(count)
    }

    fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let Some(file) = self.file(partition) else {
            return Ok(None);
        };
        let encoded = data_key(partition, key);
        Ok(file
            .table()?
            .get(encoded.as_slice())
            .map_err(storage_error)?
            .map(|value| value.value().to_vec()))
    }

    fn get_with(
        &self,
        partition: PartitionId,
        key: &[u8],
        visitor: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        let Some(file) = self.file(partition) else {
            return Ok(false);
        };
        let encoded = data_key(partition, key);
        let Some(value) = file
            .table()?
            .get(encoded.as_slice())
            .map_err(storage_error)?
        else {
            return Ok(false);
        };
        visitor(value.value())?;
        Ok(true)
    }

    fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair, DbError>> + Send>, DbError> {
        if start > end {
            return Ok(Box::new(Vec::new().into_iter()));
        }
        let Some(file) = self.file(partition) else {
            return Ok(Box::new(Vec::new().into_iter()));
        };
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = file.table()?;
        let mut rows = Vec::new();
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(prefix.as_slice()).unwrap_or(raw).to_vec();
            rows.push((user_key, value.value().to_vec()));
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
        if start > end {
            return Ok(());
        }
        let Some(file) = self.file(partition) else {
            return Ok(());
        };
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = file.table()?;
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(prefix.as_slice()).unwrap_or(raw);
            if visitor(user_key, value.value())? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    fn visit_reverse(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut Visitor<'_>,
    ) -> Result<(), DbError> {
        if start > end {
            return Ok(());
        }
        let Some(file) = self.file(partition) else {
            return Ok(());
        };
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = file.table()?;
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
            .rev()
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(prefix.as_slice()).unwrap_or(raw);
            if visitor(user_key, value.value())? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    fn for_each(&self, partition: PartitionId, visitor: &mut KvVisitor<'_>) -> Result<(), DbError> {
        let Some(file) = self.file(partition) else {
            return Ok(());
        };
        let prefix = data_prefix(partition);
        let start = prefix.as_slice();
        let end = partition_end(partition);
        let table = file.table()?;
        for item in table.range(start..end.as_slice()).map_err(storage_error)? {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(prefix.as_slice()).unwrap_or(raw);
            visitor(user_key, value.value())?;
        }
        Ok(())
    }
}

#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy)]
struct GroupedArmedFault {
    point: FaultPoint,
    mode: FaultMode,
}

/// Single-file redb backend: the default persistent layout. The grouped
/// diagnostic variants map partitions `p` to group `p / N` when the
/// non-default `grouped-layouts` feature is enabled.
pub struct SingleFileRedbKv {
    root: PathBuf,
    layout: StorageLayout,
    divider: Option<u64>,
    groups: RwLock<BTreeMap<u64, Arc<GroupDb>>>,
    lifecycle: RwLock<BTreeMap<PartitionId, Lifecycle>>,
    consistency: RwLock<()>,
    counts: RwLock<Arc<CountEpoch>>,
    in_doubt: AtomicBool,
    options: StoreOptions,
    #[cfg(feature = "fault-injection")]
    fault: RwLock<Option<GroupedArmedFault>>,
    #[cfg(feature = "fault-injection")]
    next_batch_id: AtomicU64,
}

/// Diagnostic grouped layout prototype. Only exported with the non-default
/// `grouped-layouts` feature.
#[cfg(feature = "grouped-layouts")]
pub type GroupedRedbKv = SingleFileRedbKv;

impl SingleFileRedbKv {
    /// Open an existing store or create a new one in the single-file layout.
    /// An existing store is always opened read-only-validated; a pre-existing
    /// unmarked or ambiguous file is refused, never initialized.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_with_options(root, StoreOptions::default())
    }

    pub fn open_with_options(
        root: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::open_dispatch(
            root.as_ref().to_path_buf(),
            StorageLayout::SingleFile,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    /// Create a brand-new single-file store exclusively. Refuses any
    /// pre-existing entry in `root`; never initializes or adopts an existing
    /// file.
    pub fn create(root: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::create_with_options(root, StoreOptions::default())
    }

    pub fn create_with_options(
        root: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::create_new_impl(
            root.as_ref().to_path_buf(),
            StorageLayout::SingleFile,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    /// Open an existing single-file store. Refuses absent, empty, unmarked,
    /// corrupt or differently-labelled stores without creating or writing any
    /// file.
    pub fn open_existing(root: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_existing_with_options(root, StoreOptions::default())
    }

    pub fn open_existing_with_options(
        root: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::open_existing_impl(
            root.as_ref().to_path_buf(),
            StorageLayout::SingleFile,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    /// Open a diagnostic grouped layout (`Grouped4`, `Grouped16` or
    /// `Grouped64`). Requires the non-default `grouped-layouts` feature.
    #[cfg(feature = "grouped-layouts")]
    pub fn open_grouped(root: impl AsRef<Path>, layout: StorageLayout) -> Result<Self, DbError> {
        Self::open_layout_with_options(root, layout, StoreOptions::default())
    }

    #[cfg(feature = "grouped-layouts")]
    pub fn create_grouped(root: impl AsRef<Path>, layout: StorageLayout) -> Result<Self, DbError> {
        Self::create_grouped_with_options(root, layout, StoreOptions::default())
    }

    #[cfg(feature = "grouped-layouts")]
    pub fn create_grouped_with_options(
        root: impl AsRef<Path>,
        layout: StorageLayout,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::create_new_impl(
            root.as_ref().to_path_buf(),
            layout,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    #[cfg(feature = "grouped-layouts")]
    pub fn open_grouped_existing(
        root: impl AsRef<Path>,
        layout: StorageLayout,
    ) -> Result<Self, DbError> {
        Self::open_grouped_existing_with_options(root, layout, StoreOptions::default())
    }

    #[cfg(feature = "grouped-layouts")]
    pub fn open_grouped_existing_with_options(
        root: impl AsRef<Path>,
        layout: StorageLayout,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::open_existing_impl(
            root.as_ref().to_path_buf(),
            layout,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    #[cfg(feature = "grouped-layouts")]
    pub fn open_layout_with_options(
        root: impl AsRef<Path>,
        layout: StorageLayout,
        options: StoreOptions,
    ) -> Result<Self, DbError> {
        Self::open_dispatch(
            root.as_ref().to_path_buf(),
            layout,
            options,
            #[cfg(feature = "fault-injection")]
            None,
        )
    }

    #[cfg(all(feature = "fault-injection", feature = "grouped-layouts"))]
    pub fn open_with_fault_armed(
        root: impl AsRef<Path>,
        layout: StorageLayout,
        point: FaultPoint,
        mode: FaultMode,
    ) -> Result<Self, DbError> {
        Self::open_dispatch(
            root.as_ref().to_path_buf(),
            layout,
            StoreOptions::default(),
            Some(GroupedArmedFault { point, mode }),
        )
    }

    fn open_dispatch(
        root: PathBuf,
        layout: StorageLayout,
        options: StoreOptions,
        #[cfg(feature = "fault-injection")] armed: Option<GroupedArmedFault>,
    ) -> Result<Self, DbError> {
        match detect_root_shape(&root, layout)? {
            RootShape::Absent | RootShape::Empty => Self::create_new_impl(
                root,
                layout,
                options,
                #[cfg(feature = "fault-injection")]
                armed,
            ),
            RootShape::Existing(groups) => open_existing_groups(
                root,
                layout,
                options,
                groups,
                #[cfg(feature = "fault-injection")]
                armed,
            ),
        }
    }

    fn create_new_impl(
        root: PathBuf,
        layout: StorageLayout,
        options: StoreOptions,
        #[cfg(feature = "fault-injection")] armed: Option<GroupedArmedFault>,
    ) -> Result<Self, DbError> {
        let divider = layout_divider(layout)?;
        match detect_root_shape(&root, layout)? {
            RootShape::Absent => {
                if let Some(parent) = root.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent).map_err(storage_error)?;
                }
                match create_store_dir(&root) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if !matches!(detect_root_shape(&root, layout)?, RootShape::Empty) {
                            return Err(DbError::Storage(format!(
                                "store root {} changed while creating; refusing to initialize it",
                                root.display()
                            )));
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            RootShape::Empty => {}
            RootShape::Existing(_) => {
                return Err(DbError::Storage(format!(
                    "store {} already exists; refusing to initialize over existing entries",
                    root.display()
                )));
            }
        }
        let path = root.join(group_file_name(layout, 0));
        let group = GroupDb::create_new(path, layout, options.page_cache_bytes)?;
        let mut groups = BTreeMap::new();
        groups.insert(0, group);
        let kv = Self {
            root,
            layout,
            divider,
            groups: RwLock::new(groups),
            lifecycle: RwLock::new(BTreeMap::new()),
            consistency: RwLock::new(()),
            counts: RwLock::new(Arc::new(CountEpoch::default())),
            in_doubt: AtomicBool::new(false),
            options,
            #[cfg(feature = "fault-injection")]
            fault: RwLock::new(armed),
            #[cfg(feature = "fault-injection")]
            next_batch_id: AtomicU64::new(1),
        };
        kv.load_lifecycle()?;
        Ok(kv)
    }

    fn open_existing_impl(
        root: PathBuf,
        layout: StorageLayout,
        options: StoreOptions,
        #[cfg(feature = "fault-injection")] armed: Option<GroupedArmedFault>,
    ) -> Result<Self, DbError> {
        let groups = match detect_root_shape(&root, layout)? {
            RootShape::Existing(groups) => groups,
            RootShape::Absent | RootShape::Empty => {
                return Err(DbError::Storage(format!(
                    "no existing store at {}; refusing to initialize during open-existing",
                    root.display()
                )));
            }
        };
        open_existing_groups(
            root,
            layout,
            options,
            groups,
            #[cfg(feature = "fault-injection")]
            armed,
        )
    }

    #[cfg(feature = "fault-injection")]
    pub fn arm_fault(&self, point: FaultPoint, mode: FaultMode) {
        *self
            .fault
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(GroupedArmedFault { point, mode });
    }

    #[cfg(feature = "fault-injection")]
    pub fn disarm_fault(&self) {
        *self
            .fault
            .write()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    #[cfg(feature = "fault-injection")]
    fn fault_fires(&self, point: FaultPoint) -> bool {
        let mut guard = self
            .fault
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let Some(armed) = guard.as_mut().filter(|armed| armed.point == point) else {
            return false;
        };
        match armed.mode {
            FaultMode::Error => {
                *guard = None;
                true
            }
            FaultMode::ExitProcess => {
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

    pub fn layout(&self) -> StorageLayout {
        self.layout
    }

    pub fn path(&self) -> PathBuf {
        self.root.join(group_file_name(self.layout, 0))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn group_path(&self, group: u64) -> PathBuf {
        self.root.join(group_file_name(self.layout, group))
    }

    fn group(&self, group: u64) -> Result<Arc<GroupDb>, DbError> {
        self.groups
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&group)
            .cloned()
            .ok_or_else(|| {
                DbError::Storage(format!(
                    "layout group {group} is missing in {}",
                    self.root.display()
                ))
            })
    }

    fn group_or_create(&self, group: u64) -> Result<Arc<GroupDb>, DbError> {
        if let Ok(existing) = self.group(group) {
            return Ok(existing);
        }
        let path = self.group_path(group);
        let created = GroupDb::create_new(path, self.layout, self.options.page_cache_bytes)?;
        let mut groups = self
            .groups
            .write()
            .unwrap_or_else(|error| error.into_inner());
        Ok(groups.entry(group).or_insert(created).clone())
    }

    fn ensure_not_in_doubt(&self) -> Result<(), DbError> {
        if self.in_doubt.load(Ordering::Acquire) {
            return Err(DbError::RecoveryRequired(
                "a multi-group commit is in doubt after an I/O error".into(),
            ));
        }
        Ok(())
    }

    fn load_lifecycle(&self) -> Result<(), DbError> {
        let groups: Vec<(u64, Arc<GroupDb>)> = self
            .groups
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|(group, db)| (*group, Arc::clone(db)))
            .collect();
        let mut states = BTreeMap::new();
        let start = [META_PREFIX, META_LIFECYCLE_TAG];
        let end = [META_PREFIX, META_LIFECYCLE_TAG + 1];
        for (group, db) in groups {
            let read = db.begin_read()?;
            let table = read.open_table(KV_TABLE).map_err(storage_error)?;
            for item in table.range(&start[..]..&end[..]).map_err(storage_error)? {
                let (key, value) = item.map_err(storage_error)?;
                let key = key.value();
                if key.len() != 10 || key[0] != META_PREFIX || key[1] != META_LIFECYCLE_TAG {
                    return Err(DbError::Storage(format!(
                        "malformed lifecycle key {key:?} in {}",
                        db.path.display()
                    )));
                }
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&key[2..10]);
                let partition = PartitionId::from_be_bytes(raw);
                if group_of(self.divider, partition) != group {
                    return Err(DbError::Storage(format!(
                        "partition {partition} lifecycle is stored in wrong group {group} in {}",
                        db.path.display()
                    )));
                }
                let state = value
                    .value()
                    .first()
                    .copied()
                    .and_then(Lifecycle::from_byte);
                let Some(state) = state else {
                    return Err(DbError::Storage(format!(
                        "malformed lifecycle state for partition {partition} in {}",
                        db.path.display()
                    )));
                };
                if states.insert(partition, state).is_some() {
                    return Err(DbError::Storage(format!(
                        "duplicate lifecycle record for partition {partition} in {}",
                        db.path.display()
                    )));
                }
            }
        }
        *self
            .lifecycle
            .write()
            .unwrap_or_else(|error| error.into_inner()) = states;
        Ok(())
    }

    fn recover_pending_journal(&self) -> Result<(), DbError> {
        let meta = self.group(0)?;
        let pending = {
            let read = meta.begin_read()?;
            let table = read.open_table(KV_TABLE).map_err(storage_error)?;
            table
                .get(&GROUP_WAL_KEY[..])
                .map_err(storage_error)?
                .map(|value| value.value().to_vec())
        };
        let Some(bytes) = pending else {
            return Ok(());
        };
        let record: MultiGroupCommitRecord = postcard::from_bytes(&bytes).map_err(|error| {
            DbError::Storage(format!(
                "malformed multi-group commit journal in {}: {error}",
                meta.path.display()
            ))
        })?;
        if record.version != COMMIT_RECORD_VERSION {
            return Err(DbError::Storage(format!(
                "unsupported multi-group commit journal version {} in {}",
                record.version,
                meta.path.display()
            )));
        }
        self.replay_writes(&record.writes, RedbDurability::Immediate)?;
        self.clear_journal()?;
        Ok(())
    }

    fn lifecycle_transitions(
        &self,
        writes: &[PartitionWrites],
    ) -> (BTreeSet<PartitionId>, BTreeSet<PartitionId>) {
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
        let states = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let publish_live = publish_candidates
            .into_iter()
            .filter(|partition| {
                states.get(partition) != Some(&Lifecycle::Live)
                    && (written_partitions.contains(partition) || states.contains_key(partition))
            })
            .collect();
        (publish_live, mark_dropped)
    }

    fn write_journal(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
        let record = MultiGroupCommitRecord {
            version: COMMIT_RECORD_VERSION,
            writes: writes.to_vec(),
        };
        let bytes = postcard::to_allocvec(&record)
            .map_err(|error| DbError::Storage(format!("encode commit journal: {error}")))?;
        let meta = self.group(0)?;
        let mut write = meta.begin_write()?;
        write
            .set_durability(redb::Durability::Immediate)
            .map_err(storage_error)?;
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            table
                .insert(&GROUP_WAL_KEY[..], bytes.as_slice())
                .map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)
    }

    fn clear_journal(&self) -> Result<(), DbError> {
        let meta = self.group(0)?;
        let mut write = meta.begin_write()?;
        write
            .set_durability(redb::Durability::Immediate)
            .map_err(storage_error)?;
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            table.remove(&GROUP_WAL_KEY[..]).map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)
    }

    // Called while holding the backend consistency write lock. A snapshot
    // may fill an old epoch concurrently, but can never fill the new one.
    fn count_tracking_needed(&self) -> bool {
        let counts = self.counts.read().unwrap_or_else(|e| e.into_inner());
        Arc::strong_count(&counts) > 1
            || !counts
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    fn publish_count_changes(&self, changes: &CountChanges, dropped: &BTreeSet<PartitionId>) {
        if !changes.changed() && dropped.is_empty() {
            return;
        }
        let mut counts = self.counts.write().unwrap_or_else(|e| e.into_inner());
        *counts = Arc::new(counts.rollover(changes, dropped));
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_group(
        &self,
        group: u64,
        db: &GroupDb,
        writes: &[PartitionWrites],
        publish_live: &BTreeSet<PartitionId>,
        mark_dropped: &BTreeSet<PartitionId>,
        durability: redb::Durability,
        mut changes: Option<&mut CountChanges>,
    ) -> Result<(), DbError> {
        let mut write = db.begin_write()?;
        write.set_durability(durability).map_err(storage_error)?;
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            for (partition, ops) in writes {
                if group_of(self.divider, *partition) != group {
                    continue;
                }
                for (key, op) in ops {
                    let encoded = data_key(*partition, key);
                    match op {
                        WriteOp::Put(value) => {
                            let existed = table
                                .insert(encoded.as_slice(), value.as_slice())
                                .map_err(storage_error)?
                                .is_some();
                            if !existed && let Some(changes) = changes.as_deref_mut() {
                                changes.record(*partition, key);
                            }
                        }
                        WriteOp::Delete => {
                            let existed = table
                                .remove(encoded.as_slice())
                                .map_err(storage_error)?
                                .is_some();
                            if existed && let Some(changes) = changes.as_deref_mut() {
                                changes.record(*partition, key);
                            }
                        }
                    }
                }
            }
            for partition in publish_live {
                if group_of(self.divider, *partition) != group {
                    continue;
                }
                let key = lifecycle_key(*partition);
                table
                    .insert(key.as_slice(), &[Lifecycle::Live.byte()][..])
                    .map_err(storage_error)?;
            }
            for partition in mark_dropped {
                if group_of(self.divider, *partition) != group {
                    continue;
                }
                let key = lifecycle_key(*partition);
                table
                    .insert(key.as_slice(), &[Lifecycle::Dropped.byte()][..])
                    .map_err(storage_error)?;
                let start = data_prefix(*partition);
                let end = partition_end(*partition);
                table
                    .retain_in(start.as_slice()..end.as_slice(), |_, _| false)
                    .map_err(storage_error)?;
            }
        }
        write.commit().map_err(storage_error)
    }

    fn replay_writes(
        &self,
        writes: &[PartitionWrites],
        durability: RedbDurability,
    ) -> Result<(), DbError> {
        let (publish_live, mark_dropped) = self.lifecycle_transitions(writes);
        let groups = touched_groups(self.divider, writes, &publish_live, &mark_dropped);
        for (index, group) in groups.into_iter().enumerate() {
            let db = self.group(group)?;
            self.apply_group(
                group,
                &db,
                writes,
                &publish_live,
                &mark_dropped,
                durability.redb(),
                None,
            )?;
            if index == 0 && self.fault_fires(FaultPoint::ExitDuringReplay) {
                unreachable!("ExitProcess fault mode never returns");
            }
        }
        self.apply_lifecycle_memory(&publish_live, &mark_dropped);
        Ok(())
    }

    fn apply_lifecycle_memory(
        &self,
        publish_live: &BTreeSet<PartitionId>,
        mark_dropped: &BTreeSet<PartitionId>,
    ) {
        let mut states = self
            .lifecycle
            .write()
            .unwrap_or_else(|error| error.into_inner());
        for partition in publish_live {
            states.insert(*partition, Lifecycle::Live);
        }
        for partition in mark_dropped {
            states.insert(*partition, Lifecycle::Dropped);
        }
    }
}

/// Read the persisted layout id from a grouped-layout root without guessing.
/// Every root entry must be a checked grouped file and group zero must carry
/// the exact grouped format marker and a supported grouped layout id.
#[cfg(feature = "grouped-layouts")]
pub(crate) fn detect_grouped_layout(root: &Path) -> Result<StorageLayout, DbError> {
    let mut saw_zero = false;
    let mut saw_any = false;
    for entry in std::fs::read_dir(root).map_err(storage_error)? {
        let entry = entry.map_err(storage_error)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(DbError::Storage(format!(
                "persistent store {} contains a non-UTF-8 entry",
                root.display()
            )));
        };
        let Some(hex) = name
            .strip_prefix("group-")
            .and_then(|rest| rest.strip_suffix(".redb"))
        else {
            return Err(DbError::Storage(format!(
                "persistent store {} contains unexpected entry {name:?} for grouped layout",
                root.display()
            )));
        };
        if hex.len() != 16 {
            return Err(DbError::Storage(format!(
                "persistent store {} contains malformed grouped file name {name:?}",
                root.display()
            )));
        }
        let group = u64::from_str_radix(hex, 16).map_err(|_| {
            DbError::Storage(format!(
                "persistent store {} contains malformed grouped file name {name:?}",
                root.display()
            ))
        })?;
        if group == 0 {
            saw_zero = true;
        }
        saw_any = true;
    }
    if !saw_any || !saw_zero {
        return Err(DbError::Storage(format!(
            "persistent store {} is missing group 0 file for grouped layout",
            root.display()
        )));
    }
    let group_zero = root.join("group-0000000000000000.redb");
    let read = |key: &[u8]| {
        read_existing_kv_values(&group_zero, "grouped layout group file", [key])
            .map(|[value]| value)
    };
    let marker = read(&GROUP_MARKER_KEY)?;
    let Some(marker) = marker else {
        return Err(DbError::Storage(format!(
            "store {} carries no grouped layout format marker",
            group_zero.display()
        )));
    };
    if marker != GROUP_MARKER_VALUE {
        return Err(DbError::Storage(format!(
            "unsupported layout marker {marker:?} in {}",
            group_zero.display()
        )));
    }
    let stored_layout = read(&GROUP_LAYOUT_KEY)?;
    match stored_layout.as_deref() {
        Some([id]) => match StorageLayout::from_id(*id) {
            Some(layout)
                if matches!(
                    layout,
                    StorageLayout::Grouped4 | StorageLayout::Grouped16 | StorageLayout::Grouped64
                ) =>
            {
                Ok(layout)
            }
            Some(layout) => Err(DbError::Storage(format!(
                "store {} records nongrouped layout {layout:?} in grouped file",
                group_zero.display()
            ))),
            None => Err(DbError::Storage(format!(
                "unsupported grouped layout id {id} in {}",
                group_zero.display()
            ))),
        },
        Some(bytes) => Err(DbError::Storage(format!(
            "malformed layout id {bytes:?} in {}",
            group_zero.display()
        ))),
        None => Err(DbError::Storage(format!(
            "store {} carries no layout id",
            group_zero.display()
        ))),
    }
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

enum RootShape {
    Absent,
    Empty,
    Existing(Vec<(u64, PathBuf)>),
}

fn require_layout_file(path: &Path, root: &Path) -> Result<(), DbError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        DbError::Storage(format!(
            "cannot inspect store file {}: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DbError::Storage(format!(
            "store root {} contains a non-regular or linked entry {}",
            root.display(),
            path.display()
        )));
    }
    Ok(())
}

/// Detect the store root exactly once without writing anything. Distinguishes
/// absent, empty and existing store shapes, and refuses mixed/foreign entries.
fn detect_root_shape(root: &Path, layout: StorageLayout) -> Result<RootShape, DbError> {
    match std::fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RootShape::Absent);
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
    let mut children: Vec<_> = std::fs::read_dir(root)
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    if children.is_empty() {
        return Ok(RootShape::Empty);
    }
    children.sort_by_key(|entry| entry.file_name());
    let mut found = Vec::new();
    for entry in children {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(DbError::Storage(format!(
                "store root {} contains a non-UTF-8 entry; refusing to guess layout",
                root.display()
            )));
        };
        if name == "meta.redb" || name == "chunks" {
            return Err(DbError::Storage(format!(
                "store root {} contains file-per-partition storage but layout {layout:?} was requested; refusing to guess or convert",
                root.display()
            )));
        }
        match layout {
            StorageLayout::SingleFile => {
                if name != "single.redb" {
                    return Err(DbError::Storage(format!(
                        "store root {} contains unexpected entry {name:?} for single-file layout",
                        root.display()
                    )));
                }
                let path = entry.path();
                require_layout_file(&path, root)?;
                found.push((0, path));
            }
            _ => {
                if name == "single.redb" {
                    return Err(DbError::Storage(format!(
                        "store root {} contains single.redb but layout {layout:?} was requested",
                        root.display()
                    )));
                }
                let Some(hex) = name
                    .strip_prefix("group-")
                    .and_then(|rest| rest.strip_suffix(".redb"))
                    .filter(|hex| hex.len() == 16)
                else {
                    return Err(DbError::Storage(format!(
                        "store root {} contains malformed or foreign entry {name:?} for layout {layout:?}",
                        root.display()
                    )));
                };
                let group = u64::from_str_radix(hex, 16).map_err(|_| {
                    DbError::Storage(format!(
                        "store root {} contains malformed grouped file name {name:?}",
                        root.display()
                    ))
                })?;
                let max_group = layout_divider(layout)?.map_or(u64::MAX, |divider| {
                    u64::MAX.checked_div(divider).unwrap_or(u64::MAX)
                });
                if group > max_group {
                    return Err(DbError::Storage(format!(
                        "store root {} contains out-of-range grouped file {name:?} for {layout:?}",
                        root.display()
                    )));
                }
                let path = entry.path();
                require_layout_file(&path, root)?;
                found.push((group, path));
            }
        }
    }
    if layout != StorageLayout::SingleFile && !found.iter().any(|(group, _)| *group == 0) {
        return Err(DbError::Storage(format!(
            "persistent store {} is missing group 0 file for {layout:?}",
            root.display()
        )));
    }
    if found.is_empty() {
        return Ok(RootShape::Empty);
    }
    found.sort_by_key(|(group, _)| *group);
    Ok(RootShape::Existing(found))
}

fn open_existing_groups(
    root: PathBuf,
    layout: StorageLayout,
    options: StoreOptions,
    existing: Vec<(u64, PathBuf)>,
    #[cfg(feature = "fault-injection")] armed: Option<GroupedArmedFault>,
) -> Result<SingleFileRedbKv, DbError> {
    let divider = layout_divider(layout)?;
    let mut groups = BTreeMap::new();
    for (group, path) in existing {
        let db = GroupDb::open_existing(path, layout, options.page_cache_bytes)?;
        if groups.insert(group, db).is_some() {
            return Err(DbError::Storage(format!(
                "duplicate layout group {group} in {}",
                root.display()
            )));
        }
    }
    if !groups.contains_key(&0) {
        return Err(DbError::Storage(format!(
            "persistent store {} is missing group 0 file for layout id {}",
            root.display(),
            layout.id()
        )));
    }
    let kv = SingleFileRedbKv {
        root,
        layout,
        divider,
        groups: RwLock::new(groups),
        lifecycle: RwLock::new(BTreeMap::new()),
        consistency: RwLock::new(()),
        counts: RwLock::new(Arc::new(CountEpoch::default())),
        in_doubt: AtomicBool::new(false),
        options,
        #[cfg(feature = "fault-injection")]
        fault: RwLock::new(armed),
        #[cfg(feature = "fault-injection")]
        next_batch_id: AtomicU64::new(1),
    };
    kv.load_lifecycle()?;
    kv.recover_pending_journal()?;
    Ok(kv)
}

fn touched_groups(
    divider: Option<u64>,
    writes: &[PartitionWrites],
    publish_live: &BTreeSet<PartitionId>,
    mark_dropped: &BTreeSet<PartitionId>,
) -> BTreeSet<u64> {
    let mut groups = BTreeSet::new();
    for (partition, ops) in writes {
        if !ops.is_empty() {
            groups.insert(group_of(divider, *partition));
        }
    }
    for partition in publish_live.iter().chain(mark_dropped) {
        groups.insert(group_of(divider, *partition));
    }
    groups
}

impl OrderedKv for SingleFileRedbKv {
    fn physical_usage(&self) -> Result<Option<crate::kv::PhysicalUsage>, DbError> {
        let groups = self
            .groups
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut usage = crate::kv::PhysicalUsage::default();
        for group in groups {
            let guard = group.db.lock().unwrap_or_else(|e| e.into_inner());
            let db = guard
                .as_ref()
                .ok_or_else(|| DbError::Storage("layout store is closed".into()))?;
            usage.add(crate::redb_file::physical_usage(db, &group.path)?);
        }
        Ok(Some(usage))
    }

    fn ordinary_commit_durable(&self) -> bool {
        self.options.durability.ordinary_commit_is_durable()
    }

    fn live_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        let states = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let mut ids: Vec<PartitionId> = states
            .iter()
            .filter(|(_, state)| **state == Lifecycle::Live)
            .map(|(id, _)| *id)
            .collect();
        if !ids.contains(&0) {
            ids.push(0);
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn dropped_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        let states = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let mut ids: Vec<PartitionId> = states
            .iter()
            .filter(|(_, state)| **state == Lifecycle::Dropped)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    fn sync(&self) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        self.ensure_not_in_doubt()?;
        let groups: Vec<Arc<GroupDb>> = self
            .groups
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        for db in groups {
            db.flush(RedbDurability::Immediate)?;
        }
        Ok(())
    }

    fn close(&self) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let groups: Vec<Arc<GroupDb>> = self
            .groups
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        let mut result = Ok(());
        if self.options.durability == RedbDurability::None {
            for db in &groups {
                if let Err(error) = db.flush(RedbDurability::Immediate) {
                    result = Err(error);
                    break;
                }
            }
        }
        for db in groups {
            db.close();
        }
        result
    }

    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        let _consistency = self
            .consistency
            .read()
            .unwrap_or_else(|error| error.into_inner());
        self.ensure_not_in_doubt()?;
        let groups = self
            .groups
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let mut snapshots = BTreeMap::new();
        for (group, db) in groups {
            let txn = db.begin_read()?;
            snapshots.insert(group, FileSnapshot::new(db, txn));
        }
        let counts = Arc::clone(&self.counts.read().unwrap_or_else(|e| e.into_inner()));
        Ok(Arc::new(GroupedSnapshot {
            divider: self.divider,
            groups: snapshots,
            counts,
        }))
    }

    fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        self.ensure_not_in_doubt()?;
        {
            let states = self
                .lifecycle
                .read()
                .unwrap_or_else(|error| error.into_inner());
            for (partition, ops) in writes {
                if *partition == 0 || ops.is_empty() {
                    continue;
                }
                match states.get(partition) {
                    Some(Lifecycle::Dropped) => {
                        return Err(DbError::Partition(format!(
                            "partition {partition} has been dropped"
                        )));
                    }
                    Some(Lifecycle::Pending | Lifecycle::Live) => {}
                    None => {
                        return Err(DbError::Partition(format!(
                            "partition {partition} does not exist or has been dropped"
                        )));
                    }
                }
            }
        }
        let (publish_live, mark_dropped) = self.lifecycle_transitions(writes);
        let mut count_changes = self.count_tracking_needed().then(CountChanges::default);
        let groups = touched_groups(self.divider, writes, &publish_live, &mark_dropped);
        if groups.is_empty() {
            return Ok(());
        }
        if groups.len() == 1 {
            let group = *groups.iter().next().expect("checked nonempty");
            let db = self.group_or_create(group)?;
            if self.fault_fires(FaultPoint::BeforeSingleFileCommit) {
                return Err(DbError::Storage(
                    "injected fault before single-group commit".into(),
                ));
            }
            if let Err(error) = self.apply_group(
                group,
                &db,
                writes,
                &publish_live,
                &mark_dropped,
                self.options.durability.redb(),
                count_changes.as_mut(),
            ) {
                self.in_doubt.store(true, Ordering::Release);
                return Err(DbError::CommitOutcomeUnknown {
                    batch_id: None,
                    detail: format!("single-group commit outcome uncertain: {error}"),
                });
            }
            if self.fault_fires(FaultPoint::SingleFileCommitAcknowledgement) {
                self.in_doubt.store(true, Ordering::Release);
                return Err(DbError::CommitOutcomeUnknown {
                    batch_id: None,
                    detail: "injected lost acknowledgement of a durable single-group commit".into(),
                });
            }
            self.apply_lifecycle_memory(&publish_live, &mark_dropped);
            if let Some(changes) = &count_changes {
                self.publish_count_changes(changes, &mark_dropped);
            } else if !mark_dropped.is_empty() {
                self.publish_count_changes(&CountChanges::default(), &mark_dropped);
            }
            return Ok(());
        }
        #[cfg(feature = "fault-injection")]
        let batch_id = self.next_batch_id.fetch_add(1, Ordering::AcqRel);
        #[cfg(not(feature = "fault-injection"))]
        let batch_id = 0u64;
        if self.fault_fires(FaultPoint::BeforeWalWrite) {
            return Err(DbError::Storage(
                "injected fault before layout journal write".into(),
            ));
        }
        if let Err(error) = self.write_journal(writes) {
            self.in_doubt.store(true, Ordering::Release);
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: Some(batch_id),
                detail: format!("layout journal record outcome uncertain: {error}"),
            });
        }
        if self.fault_fires(FaultPoint::WalCommit) {
            self.in_doubt.store(true, Ordering::Release);
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: Some(batch_id),
                detail: "injected lost acknowledgement of durable layout journal commit".into(),
            });
        }
        if self.fault_fires(FaultPoint::ExitAfterWalDurable) {
            unreachable!("ExitProcess fault mode never returns");
        }
        for (index, group) in groups.iter().enumerate() {
            let point = if index == 0 {
                FaultPoint::FirstDataCommit
            } else {
                FaultPoint::SecondDataCommit
            };
            if self.fault_fires(point) {
                self.in_doubt.store(true, Ordering::Release);
                return Err(DbError::CommitOutcomeUnknown {
                    batch_id: Some(batch_id),
                    detail: "injected layout group commit failure after durable journal".into(),
                });
            }
            let db = match self.group_or_create(*group) {
                Ok(db) => db,
                Err(error) => {
                    self.in_doubt.store(true, Ordering::Release);
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: Some(batch_id),
                        detail: format!(
                            "layout group commit failed after durable journal: {error}"
                        ),
                    });
                }
            };
            // The journal is cleared only after every touched group is
            // durable; relaxed durability cannot be allowed to drop a group
            // commit whose journal has already been removed.
            if let Err(error) = self.apply_group(
                *group,
                &db,
                writes,
                &publish_live,
                &mark_dropped,
                redb::Durability::Immediate,
                count_changes.as_mut(),
            ) {
                self.in_doubt.store(true, Ordering::Release);
                return Err(DbError::CommitOutcomeUnknown {
                    batch_id: Some(batch_id),
                    detail: format!(
                        "layout group commit failed after durable journal; recovery will roll forward: {error}"
                    ),
                });
            }
            if index == 0 && self.fault_fires(FaultPoint::ExitAfterFirstDataCommit) {
                unreachable!("ExitProcess fault mode never returns");
            }
        }
        if self.fault_fires(FaultPoint::FinalMetadataCommit) {
            self.in_doubt.store(true, Ordering::Release);
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: Some(batch_id),
                detail: "injected layout final metadata commit failure".into(),
            });
        }
        if let Err(error) = self.clear_journal() {
            self.in_doubt.store(true, Ordering::Release);
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: Some(batch_id),
                detail: format!(
                    "layout journal clear failed after group commits; recovery will finish: {error}"
                ),
            });
        }
        if self.fault_fires(FaultPoint::ExitAfterFinalMetadata) {
            unreachable!("ExitProcess fault mode never returns");
        }
        self.apply_lifecycle_memory(&publish_live, &mark_dropped);
        if let Some(changes) = &count_changes {
            self.publish_count_changes(changes, &mark_dropped);
        } else if !mark_dropped.is_empty() {
            self.publish_count_changes(&CountChanges::default(), &mark_dropped);
        }
        Ok(())
    }

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        self.ensure_not_in_doubt()?;
        if partition == 0 {
            return Ok(());
        }
        let state = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&partition)
            .copied();
        match state {
            Some(Lifecycle::Dropped) => {
                return Err(DbError::Partition(format!(
                    "partition {partition} has been dropped"
                )));
            }
            Some(Lifecycle::Live | Lifecycle::Pending) => return Ok(()),
            None => {}
        }
        let group = group_of(self.divider, partition);
        let db = self.group_or_create(group)?;
        let mut write = db.begin_write()?;
        write
            .set_durability(self.options.durability.redb())
            .map_err(storage_error)?;
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            let key = lifecycle_key(partition);
            table
                .insert(key.as_slice(), &[Lifecycle::Pending.byte()][..])
                .map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)?;
        self.lifecycle
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(partition, Lifecycle::Pending);
        Ok(())
    }

    fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
        if partition == 0 {
            return Err(DbError::Partition(
                "the metadata partition cannot be dropped".into(),
            ));
        }
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        self.ensure_not_in_doubt()?;
        let known = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&partition);
        if !known {
            return Ok(());
        }
        self.publish_count_changes(&CountChanges::default(), &BTreeSet::from([partition]));
        let group = group_of(self.divider, partition);
        let db = self.group(group)?;
        let mut write = db.begin_write()?;
        write
            .set_durability(redb::Durability::Immediate)
            .map_err(storage_error)?;
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            let key = lifecycle_key(partition);
            table
                .insert(key.as_slice(), &[Lifecycle::Dropped.byte()][..])
                .map_err(storage_error)?;
            let start = data_prefix(partition);
            let end = partition_end(partition);
            table
                .retain_in(start.as_slice()..end.as_slice(), |_, _| false)
                .map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)?;
        self.lifecycle
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(partition, Lifecycle::Dropped);
        Ok(())
    }
}

impl Drop for SingleFileRedbKv {
    fn drop(&mut self) {
        let _ = OrderedKv::close(self);
    }
}

#[cfg(all(test, feature = "grouped-layouts"))]
mod tests {
    use super::*;

    fn meta_partition_key(table: u32, partition: u64) -> Vec<u8> {
        let mut out = vec![META_PARTITION];
        out.extend_from_slice(&table.to_be_bytes());
        out.extend_from_slice(&partition.to_be_bytes());
        out
    }

    #[test]
    fn interrupted_multi_group_journal_is_replayed_idempotently_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        for partition in [1u64, 5u64] {
            kv.ensure_partition(partition).unwrap();
        }
        kv.apply_batch(&[
            (0, vec![(meta_partition_key(9, 1), WriteOp::Put(vec![1]))]),
            (1, vec![(b"a".to_vec(), WriteOp::Put(b"one".to_vec()))]),
            (5, vec![(b"a".to_vec(), WriteOp::Put(b"five".to_vec()))]),
        ])
        .unwrap();
        let pending = vec![
            (0, vec![(meta_partition_key(9, 5), WriteOp::Put(vec![1]))]),
            (
                1,
                vec![
                    (b"a".to_vec(), WriteOp::Put(b"ONE".to_vec())),
                    (b"b".to_vec(), WriteOp::Put(b"two".to_vec())),
                ],
            ),
            (
                5,
                vec![
                    (b"a".to_vec(), WriteOp::Put(b"FIVE".to_vec())),
                    (b"z".to_vec(), WriteOp::Put(b"last".to_vec())),
                ],
            ),
        ];
        let (publish_live, mark_dropped) = kv.lifecycle_transitions(&pending);
        kv.write_journal(&pending).unwrap();
        // Crash after applying only group zero: group one still has old rows
        // and the journal remains pending.
        kv.apply_group(
            0,
            &kv.group(0).unwrap(),
            &pending,
            &publish_live,
            &mark_dropped,
            redb::Durability::Immediate,
            None,
        )
        .unwrap();
        drop(kv);

        let reopened = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        assert_eq!(reopened.live_partition_ids().unwrap(), vec![0, 1, 5]);
        let snapshot = reopened.snapshot().unwrap();
        assert_eq!(snapshot.get(1, b"a").unwrap(), Some(b"ONE".to_vec()));
        assert_eq!(snapshot.get(1, b"b").unwrap(), Some(b"two".to_vec()));
        assert_eq!(snapshot.get(5, b"a").unwrap(), Some(b"FIVE".to_vec()));
        assert_eq!(snapshot.get(5, b"z").unwrap(), Some(b"last".to_vec()));
        // The journal was cleared; a second reopen is a normal recovery.
        drop(snapshot);
        reopened.close().unwrap();
        let again = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
        let snapshot = again.snapshot().unwrap();
        assert_eq!(snapshot.get(5, b"a").unwrap(), Some(b"FIVE".to_vec()));
        drop(snapshot);
        again.close().unwrap();
    }

    #[test]
    fn malformed_multi_group_journal_fails_closed_and_preserves_evidence() {
        let dir = tempfile::tempdir().unwrap();
        {
            let kv = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4).unwrap();
            kv.ensure_partition(1).unwrap();
            let meta = kv.group(0).unwrap();
            let mut write = meta.begin_write().unwrap();
            write.set_durability(redb::Durability::Immediate).unwrap();
            {
                let mut table = write.open_table(KV_TABLE).unwrap();
                table
                    .insert(&GROUP_WAL_KEY[..], &b"not-a-record"[..])
                    .unwrap();
            }
            write.commit().unwrap();
            kv.close().unwrap();
        }
        let error = GroupedRedbKv::open_grouped(dir.path(), StorageLayout::Grouped4)
            .err()
            .expect("malformed journal must fail open");
        assert!(
            error
                .to_string()
                .contains("malformed multi-group commit journal"),
            "unexpected error: {error}"
        );
        let db = Database::create(dir.path().join("group-0000000000000000.redb")).unwrap();
        let read = db.begin_read().unwrap();
        let table = read.open_table(KV_TABLE).unwrap();
        let stored = table
            .get(&GROUP_WAL_KEY[..])
            .unwrap()
            .map(|value| value.value().to_vec());
        assert_eq!(stored.as_deref(), Some(&b"not-a-record"[..]));
    }
}

#[cfg(test)]
mod count_cache_tests {
    use super::*;
    use trixdb_core::cancel::Cancel;

    fn put(kv: &SingleFileRedbKv, partition: PartitionId, key: &[u8], value: &[u8]) {
        kv.apply_batch(&[(
            partition,
            vec![(key.to_vec(), WriteOp::Put(value.to_vec()))],
        )])
        .unwrap();
    }

    fn count(snapshot: &dyn KvSnapshot, partition: PartitionId, start: &[u8], end: &[u8]) -> u64 {
        let (cancel, _) = Cancel::new();
        snapshot
            .count_range(partition, start, end, &cancel)
            .unwrap()
    }

    #[test]
    fn count_epochs_preserve_only_unaffected_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::create(dir.path().join("db")).unwrap();
        put(&kv, 0, b"a1", b"one");
        put(&kv, 0, b"a2", b"two");
        let old = kv.snapshot().unwrap();
        assert_eq!(count(old.as_ref(), 0, b"a", b"b"), 2);
        assert_eq!(count(old.as_ref(), 0, b"a1", b"a2"), 1);

        // A payload replacement preserves membership and the shared epoch.
        let epoch = kv.counts.read().unwrap().clone();
        put(&kv, 0, b"a1", b"changed");
        assert!(Arc::ptr_eq(&epoch, &kv.counts.read().unwrap()));

        // An unrelated insertion retains both cached ranges.
        put(&kv, 0, b"z", b"other");
        let next = kv.counts.read().unwrap().clone();
        assert!(!Arc::ptr_eq(&epoch, &next));
        assert_eq!(next.get(0, b"a", b"b"), Some(2));
        assert_eq!(next.get(0, b"a1", b"a2"), Some(1));

        // The upper bound is exclusive; only the wider range is invalidated.
        put(&kv, 0, b"a2x", b"three");
        let next = kv.counts.read().unwrap().clone();
        assert_eq!(next.get(0, b"a", b"b"), None);
        assert_eq!(next.get(0, b"a1", b"a2"), Some(1));
        assert_eq!(count(kv.snapshot().unwrap().as_ref(), 0, b"a", b"b"), 3);
        kv.apply_batch(&[(0, vec![(b"a1".to_vec(), WriteOp::Delete)])])
            .unwrap();
        assert_eq!(count(kv.snapshot().unwrap().as_ref(), 0, b"a", b"b"), 2);
        assert_eq!(count(old.as_ref(), 0, b"a", b"b"), 2);
        assert_eq!(count(old.as_ref(), 0, b"a1", b"a2"), 1);
    }

    #[test]
    fn late_old_snapshot_fill_cannot_poison_new_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::create(dir.path().join("db")).unwrap();
        put(&kv, 0, b"a1", b"one");
        let old = kv.snapshot().unwrap();
        let (ready, wait) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready.send(()).unwrap();
            resumed.recv().unwrap();
            count(old.as_ref(), 0, b"a", b"b")
        });
        wait.recv().unwrap();
        put(&kv, 0, b"a2", b"two");
        resume.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), 1);
        assert_eq!(kv.counts.read().unwrap().get(0, b"a", b"b"), None);
        assert_eq!(count(kv.snapshot().unwrap().as_ref(), 0, b"a", b"b"), 2);
    }

    #[test]
    fn range_estimates_are_close_to_the_counts() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::open(dir.path().join("db")).unwrap();
        let writes = (0u32..20_000)
            .map(|row| {
                let value = vec![7; 20 + row as usize % 60];
                (row.to_be_bytes().to_vec(), WriteOp::Put(value))
            })
            .collect();
        kv.apply_batch(&[(0, writes)]).unwrap();
        let snapshot = kv.snapshot().unwrap();
        for (from, to) in [
            (0u32, 20_000u32),
            (0, 5_000),
            (3_000, 3_400),
            (12_000, 19_999),
        ] {
            let estimate = snapshot
                .estimate_range(0, &from.to_be_bytes(), &to.to_be_bytes())
                .unwrap()
                .unwrap();
            let actual = u64::from(to - from);
            assert!(
                estimate * 2 >= actual && estimate <= actual * 2,
                "{from}..{to}: {estimate}"
            );
        }
        assert_eq!(snapshot.estimate_range(3, b"a", b"b").unwrap(), Some(0));
    }

    /// Tables too large to count: each is told from the others, and from the
    /// file they share.
    #[test]
    fn large_tables_in_one_file_are_estimated_apart() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::open(dir.path().join("db")).unwrap();
        let sizes = [(1u8, 80_000u32), (2, 100), (3, 300_000)];
        for (table, rows) in sizes {
            let writes = (0..rows)
                .map(|row| {
                    let mut key = vec![table];
                    key.extend_from_slice(&row.to_be_bytes());
                    (key, WriteOp::Put(vec![7; 30]))
                })
                .collect();
            kv.apply_batch(&[(0, writes)]).unwrap();
        }
        let snapshot = kv.snapshot().unwrap();
        for (table, rows) in sizes {
            let estimate = snapshot
                .estimate_range(0, &[table], &[table + 1])
                .unwrap()
                .unwrap();
            let rows = u64::from(rows);
            assert!(
                estimate * 2 >= rows && estimate <= rows * 2,
                "table {table} of {rows} rows: {estimate}"
            );
        }
    }

    #[test]
    fn count_cache_bounds_cancellation_and_overflow_are_conservative() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::create(dir.path().join("db")).unwrap();
        put(&kv, 0, b"a", b"one");
        let snapshot = kv.snapshot().unwrap();
        for i in 0..COUNT_CACHE_ENTRIES + 5 {
            let start = format!("a{i:03}");
            let end = format!("b{i:03}");
            count(snapshot.as_ref(), 0, start.as_bytes(), end.as_bytes());
        }
        let epoch = kv.counts.read().unwrap().clone();
        assert_eq!(epoch.entries.lock().unwrap().len(), COUNT_CACHE_ENTRIES);
        let long = vec![b'x'; COUNT_CACHE_BOUND_BYTES + 1];
        count(snapshot.as_ref(), 0, b"a", &long);
        assert_eq!(epoch.entries.lock().unwrap().len(), COUNT_CACHE_ENTRIES);
        let (cancel, signal) = Cancel::new();
        signal.cancel();
        assert!(matches!(
            snapshot.count_range(0, b"a", b"b", &cancel),
            Err(DbError::Cancelled)
        ));

        let mut changes = CountChanges::default();
        for _ in 0..=COUNT_CHANGE_KEYS {
            changes.record(0, b"x");
        }
        assert!(changes.overflow);
        assert!(
            epoch
                .rollover(&changes, &BTreeSet::new())
                .entries
                .lock()
                .unwrap()
                .is_empty()
        );
        let mut changes = CountChanges::default();
        changes.record(0, &vec![0; COUNT_CHANGE_BYTES + 1]);
        assert!(changes.overflow);
    }

    #[test]
    fn dropped_partition_preserves_old_snapshot_without_reusing_its_counts() {
        let dir = tempfile::tempdir().unwrap();
        let kv = SingleFileRedbKv::create(dir.path().join("db")).unwrap();
        kv.ensure_partition(1).unwrap();
        put(&kv, 1, b"a", b"one");
        let old = kv.snapshot().unwrap();
        assert_eq!(count(old.as_ref(), 1, b"a", b"b"), 1);
        kv.mark_partition_dropped(1).unwrap();
        assert_eq!(count(old.as_ref(), 1, b"a", b"b"), 1);
        assert_eq!(count(kv.snapshot().unwrap().as_ref(), 1, b"a", b"b"), 0);
        assert!(kv.ensure_partition(1).is_err());
        kv.ensure_partition(2).unwrap();
        put(&kv, 2, b"a", b"new");
        assert_eq!(count(kv.snapshot().unwrap().as_ref(), 2, b"a", b"b"), 1);
    }
}
