//! Competing single-file redb layout prototype (storage-layout experiment).
//!
//! All logical partitions live in one `single.redb` table under checked
//! big-endian namespaces: a reserved metadata range (`0x00`) and a data range
//! (`0x01`) followed by the logical partition id and the caller key. The layout
//! persists its layout id and format marker in the reserved range. One redb
//! transaction applies every partition write and lifecycle transition, giving
//! atomic multi-partition batches without the multi-file roll-forward WAL.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use redb::{Database, ReadOnlyTable, ReadTransaction};
use trixdb_core::{DbError, PartitionId};

use super::key_codec::META_PARTITION;
use super::kv::{
    KV_TABLE, KvPair, KvSnapshot, KvVisitor, OrderedKv, PartitionWrites, RedbDurability,
    StorageLayout, Visit, Visitor, WriteOp,
};

const META_PREFIX: u8 = 0x00;
const DATA_PREFIX: u8 = 0x01;
const META_MARKER_TAG: u8 = 0x01;
const META_LAYOUT_TAG: u8 = 0x02;
const META_LIFECYCLE_TAG: u8 = 0x03;
const SINGLE_FILE_MARKER_KEY: [u8; 2] = [META_PREFIX, META_MARKER_TAG];
const SINGLE_FILE_LAYOUT_KEY: [u8; 2] = [META_PREFIX, META_LAYOUT_TAG];
const SINGLE_FILE_MARKER_VALUE: &[u8] = b"TRIXDB-SINGLE\x01";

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

fn storage_error(error: impl std::fmt::Display) -> DbError {
    DbError::Storage(error.to_string())
}

fn data_prefix(partition: PartitionId) -> [u8; 9] {
    let mut prefix = [0u8; 9];
    prefix[0] = DATA_PREFIX;
    prefix[1..9].copy_from_slice(&partition.to_be_bytes());
    prefix
}

fn data_key(partition: PartitionId, key: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(9 + key.len());
    encoded.extend_from_slice(&data_prefix(partition));
    encoded.extend_from_slice(key);
    encoded
}

fn partition_end(partition: PartitionId) -> Vec<u8> {
    if partition == u64::MAX {
        vec![DATA_PREFIX + 1]
    } else {
        data_prefix(partition + 1).to_vec()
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

/// Single-file redb backend used to compare its file-touch, recovery and
/// snapshot behavior against the file-per-partition `RedbKv` layout.
pub struct SingleFileRedbKv {
    root: PathBuf,
    path: PathBuf,
    db: Mutex<Option<Database>>,
    lifecycle: RwLock<BTreeMap<PartitionId, Lifecycle>>,
    consistency: RwLock<()>,
    durability: RedbDurability,
}

impl SingleFileRedbKv {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_with_durability(root, RedbDurability::Immediate)
    }

    pub fn open_with_durability(
        root: impl AsRef<Path>,
        durability: RedbDurability,
    ) -> Result<Self, DbError> {
        let root = root.as_ref().to_path_buf();
        std::fs::create_dir_all(&root).map_err(storage_error)?;
        let path = root.join("single.redb");
        let db = Database::create(&path).map_err(storage_error)?;
        {
            let write = db.begin_write().map_err(storage_error)?;
            {
                let _table = write.open_table(KV_TABLE).map_err(storage_error)?;
            }
            write.commit().map_err(storage_error)?;
        }
        let kv = Self {
            root,
            path,
            db: Mutex::new(Some(db)),
            lifecycle: RwLock::new(BTreeMap::new()),
            consistency: RwLock::new(()),
            durability,
        };
        kv.bootstrap_or_validate()?;
        kv.load_lifecycle()?;
        Ok(kv)
    }

    pub fn layout(&self) -> StorageLayout {
        StorageLayout::SingleFile
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn begin_read(&self) -> Result<ReadTransaction, DbError> {
        let guard = self.db.lock().unwrap_or_else(|error| error.into_inner());
        let db = guard
            .as_ref()
            .ok_or_else(|| DbError::Storage("single-file store is closed".into()))?;
        db.begin_read().map_err(storage_error)
    }

    fn begin_write(&self) -> Result<redb::WriteTransaction, DbError> {
        let guard = self.db.lock().unwrap_or_else(|error| error.into_inner());
        let db = guard
            .as_ref()
            .ok_or_else(|| DbError::Storage("single-file store is closed".into()))?;
        db.begin_write().map_err(storage_error)
    }

    fn bootstrap_or_validate(&self) -> Result<(), DbError> {
        let read = self.begin_read()?;
        {
            let table = read.open_table(KV_TABLE).map_err(storage_error)?;
            let marker = table
                .get(&SINGLE_FILE_MARKER_KEY[..])
                .map_err(storage_error)?
                .map(|value| value.value().to_vec());
            let layout = table
                .get(&SINGLE_FILE_LAYOUT_KEY[..])
                .map_err(storage_error)?
                .map(|value| value.value().to_vec());
            if let Some(bytes) = marker {
                if bytes != SINGLE_FILE_MARKER_VALUE {
                    return Err(DbError::Storage(format!(
                        "unsupported single-file format marker {bytes:?} in {}",
                        self.path.display()
                    )));
                }
                match layout.as_deref() {
                    Some([id])
                        if StorageLayout::from_id(*id) == Some(StorageLayout::SingleFile) =>
                    {
                        return Ok(());
                    }
                    Some(bytes) => {
                        return Err(DbError::Storage(format!(
                            "single-file store carries unsupported layout id {bytes:?} in {}",
                            self.path.display()
                        )));
                    }
                    None => {
                        return Err(DbError::Storage(format!(
                            "single-file store carries no layout id in {}",
                            self.path.display()
                        )));
                    }
                }
            }
            let populated = {
                let mut rows = table.range::<&[u8]>(..).map_err(storage_error)?;
                rows.next().is_some()
            };
            if populated {
                return Err(DbError::Storage(format!(
                    "single-file store at {} is populated but carries no format marker",
                    self.path.display()
                )));
            }
        }
        drop(read);
        let mut write = self.begin_write()?;
        write.set_durability(self.durability.redb());
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            table
                .insert(&SINGLE_FILE_MARKER_KEY[..], SINGLE_FILE_MARKER_VALUE)
                .map_err(storage_error)?;
            table
                .insert(
                    &SINGLE_FILE_LAYOUT_KEY[..],
                    &StorageLayout::SingleFile.as_bytes()[..],
                )
                .map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)
    }

    fn load_lifecycle(&self) -> Result<(), DbError> {
        let read = self.begin_read()?;
        let table = read.open_table(KV_TABLE).map_err(storage_error)?;
        let start = [META_PREFIX, META_LIFECYCLE_TAG];
        let end = [META_PREFIX, META_LIFECYCLE_TAG + 1];
        let mut states = BTreeMap::new();
        for item in table.range(&start[..]..&end[..]).map_err(storage_error)? {
            let (key, value) = item.map_err(storage_error)?;
            let key = key.value();
            if key.len() != 10 {
                continue;
            }
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&key[2..10]);
            let partition = PartitionId::from_be_bytes(raw);
            let Some(byte) = value.value().first().copied() else {
                continue;
            };
            if let Some(state) = Lifecycle::from_byte(byte) {
                states.insert(partition, state);
            }
        }
        *self
            .lifecycle
            .write()
            .unwrap_or_else(|error| error.into_inner()) = states;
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
}

type SnapshotTableCell = OnceLock<Result<ReadOnlyTable<&'static [u8], &'static [u8]>, String>>;

struct SingleFileSnapshot {
    txn: ReadTransaction,
    table: SnapshotTableCell,
}

impl SingleFileSnapshot {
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

impl KvSnapshot for SingleFileSnapshot {
    fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let encoded = data_key(partition, key);
        let table = self.table()?;
        Ok(table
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
        let encoded = data_key(partition, key);
        let table = self.table()?;
        let Some(value) = table.get(encoded.as_slice()).map_err(storage_error)? else {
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
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = self.table()?;
        let mut rows = Vec::new();
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(&prefix[..]).unwrap_or(raw).to_vec();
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
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = self.table()?;
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(&prefix[..]).unwrap_or(raw);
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
        let prefix = data_prefix(partition);
        let lower = data_key(partition, start);
        let upper = data_key(partition, end);
        let table = self.table()?;
        for item in table
            .range(lower.as_slice()..upper.as_slice())
            .map_err(storage_error)?
            .rev()
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(&prefix[..]).unwrap_or(raw);
            if visitor(user_key, value.value())? == Visit::Stop {
                break;
            }
        }
        Ok(())
    }

    fn for_each(&self, partition: PartitionId, visitor: &mut KvVisitor<'_>) -> Result<(), DbError> {
        let prefix = data_prefix(partition);
        let start = prefix.to_vec();
        let end = partition_end(partition);
        let table = self.table()?;
        for item in table
            .range(start.as_slice()..end.as_slice())
            .map_err(storage_error)?
        {
            let (key, value) = item.map_err(storage_error)?;
            let raw = key.value();
            let user_key = raw.strip_prefix(&prefix[..]).unwrap_or(raw);
            visitor(user_key, value.value())?;
        }
        Ok(())
    }
}

impl OrderedKv for SingleFileRedbKv {
    fn ordinary_commit_durable(&self) -> bool {
        self.durability.ordinary_commit_is_durable()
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

    fn sync(&self) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let mut write = self.begin_write()?;
        write.set_durability(redb::Durability::Immediate);
        {
            let _table = write.open_table(KV_TABLE).map_err(storage_error)?;
        }
        write.commit().map_err(storage_error)
    }

    fn close(&self) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if self.durability == RedbDurability::None {
            let mut write = self.begin_write()?;
            write.set_durability(redb::Durability::Immediate);
            {
                let _table = write.open_table(KV_TABLE).map_err(storage_error)?;
            }
            write.commit().map_err(storage_error)?;
        }
        self.db
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        Ok(())
    }

    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        let _consistency = self
            .consistency
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let txn = self.begin_read()?;
        Ok(Arc::new(SingleFileSnapshot {
            txn,
            table: OnceLock::new(),
        }))
    }

    fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
        {
            let states = self
                .lifecycle
                .read()
                .unwrap_or_else(|error| error.into_inner());
            for (partition, ops) in writes {
                if partition == &0 || ops.is_empty() {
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
        let mut write = self.begin_write()?;
        write.set_durability(self.durability.redb());
        {
            let mut table = write.open_table(KV_TABLE).map_err(storage_error)?;
            for (partition, ops) in writes {
                for (key, op) in ops {
                    let encoded = data_key(*partition, key);
                    match op {
                        WriteOp::Put(value) => {
                            table
                                .insert(encoded.as_slice(), value.as_slice())
                                .map_err(storage_error)?;
                        }
                        WriteOp::Delete => {
                            table.remove(encoded.as_slice()).map_err(storage_error)?;
                        }
                    }
                }
            }
            for partition in &publish_live {
                let key = lifecycle_key(*partition);
                table
                    .insert(key.as_slice(), &[Lifecycle::Live.byte()][..])
                    .map_err(storage_error)?;
            }
            for partition in &mark_dropped {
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
        write.commit().map_err(storage_error)?;
        {
            let mut states = self
                .lifecycle
                .write()
                .unwrap_or_else(|error| error.into_inner());
            for partition in publish_live {
                states.insert(partition, Lifecycle::Live);
            }
            for partition in mark_dropped {
                states.insert(partition, Lifecycle::Dropped);
            }
        }
        Ok(())
    }

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
        let _consistency = self
            .consistency
            .write()
            .unwrap_or_else(|error| error.into_inner());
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
        let mut write = self.begin_write()?;
        write.set_durability(self.durability.redb());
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
        let known = self
            .lifecycle
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&partition);
        if !known {
            return Ok(());
        }
        let mut write = self.begin_write()?;
        write.set_durability(redb::Durability::Immediate);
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
