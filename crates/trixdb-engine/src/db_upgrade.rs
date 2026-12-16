//! Copy upgrade and non-mutating inspection of whole database directories.
//!
//! A source database is never opened for writing here. Both inspection and
//! upgrade pin one offline snapshot of the directory, including the partition
//! directory, in a freshly created staging directory. The upgrade copy is
//! rebuilt and verified in a second exclusive staging directory, reopened and
//! verified again, and only then published by an atomic rename.

use std::collections::BTreeMap;
#[cfg(feature = "redb")]
use std::fs::{self, File};
#[cfg(feature = "redb")]
use std::io::{Read, Write};
#[cfg(feature = "redb")]
use std::path::{Path, PathBuf};
#[cfg(feature = "redb")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "redb")]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(feature = "redb")]
use trixdb_catalog::Catalog;
use trixdb_catalog::{CatalogInspection, CatalogState, TableDef, UpgradeWriter};
use trixdb_core::{DbError, PartitionId};
use trixdb_rowstore::{
    all_unique_index_guard_range, constraint_guard_keys, encode_guard_owner,
    primary_key_guard_range, row_and_index_keys,
};
#[cfg(feature = "redb")]
use trixdb_storage::{LayoutMigrationReport, StorageLayout};
use trixdb_storage::{Storage, Transaction, Visit, is_storage_private_key, key_codec};

#[cfg(feature = "redb")]
static NEXT_STAGING: AtomicU64 = AtomicU64::new(1);

/// Upgrade `source` into the empty `dest`, leaving `source` unmodified.
pub fn upgrade_database_catalog(
    source: &Storage,
    dest: &Storage,
) -> Result<CatalogInspection, DbError> {
    let partitions = source.live_partition_ids()?;
    let dropped = source.dropped_partition_ids()?;
    let verify_partitions = partitions.clone();
    let verify_dropped = dropped.clone();
    trixdb_catalog::upgrade_catalog_copy(
        source,
        dest,
        |catalog, source_txn, writer, partitions| {
            rebuild_derived_keys(catalog, source_txn, writer, partitions)
        },
        |catalog, source_txn, dest| {
            verify_copy_with_state(
                catalog,
                source_txn,
                dest,
                &verify_partitions,
                &verify_dropped,
            )
        },
    )
}

fn failed(table: &TableDef, detail: &str) -> DbError {
    DbError::Storage(format!(
        "catalog upgrade failed: table {}: {detail}; the source was not modified",
        table.qualified_name()
    ))
}

struct DerivedRow {
    row_key: Vec<u8>,
    index_keys: Vec<(Vec<u8>, u32)>,
    guards: Vec<Vec<u8>>,
    owner: Vec<u8>,
}

fn derive_row(
    table: &TableDef,
    partition: PartitionId,
    values: &[trixdb_core::Value],
) -> Result<DerivedRow, DbError> {
    if values.len() != table.columns.len() {
        return Err(failed(table, "a row does not match the column count"));
    }
    for (column, value) in table.columns.iter().zip(values) {
        if value.is_null() {
            if !column.nullable {
                return Err(failed(
                    table,
                    &format!("column {} is NULL but NOT NULL", column.name),
                ));
            }
            continue;
        }
        let enforced = column
            .domain
            .enforce(&column.name, value.clone())
            .map_err(|error| failed(table, &format!("column {}: {error}", column.name)))?;
        if enforced != *value {
            return Err(failed(
                table,
                &format!(
                    "column {} stores a value outside its declared domain",
                    column.name
                ),
            ));
        }
    }
    let (row_key, index_keys) = row_and_index_keys(table, values)
        .map_err(|error| failed(table, &format!("row key: {error}")))?;
    let guards = constraint_guard_keys(table, values)
        .map_err(|error| failed(table, &format!("constraint guard: {error}")))?;
    let owner = encode_guard_owner(partition, 0, &row_key[5..]);
    let indexes = table
        .physical_indexes()
        .map(|index| index.id)
        .zip(index_keys.into_iter().map(|(key, _)| key))
        .map(|(id, key)| (key, id))
        .collect();
    Ok(DerivedRow {
        row_key,
        index_keys: indexes,
        guards,
        owner,
    })
}

#[allow(clippy::type_complexity)]
fn scan_rows(
    txn: &Transaction,
    table: &TableDef,
    partition: PartitionId,
    visitor: &mut dyn FnMut(&[u8], &[u8]) -> Result<Visit, DbError>,
) -> Result<(), DbError> {
    let (start, end) = key_codec::table_range(table.id);
    txn.scan_visit(partition, &start, &end, visitor)
}

/// Re-derive row keys, index entries and uniqueness guards from validated row
/// payloads while writing them through the bounded-batch destination writer.
fn rebuild_derived_keys(
    catalog: &CatalogState,
    source: &Transaction,
    writer: &mut UpgradeWriter<'_>,
    partitions: &[PartitionId],
) -> Result<(), DbError> {
    for table in catalog.tables() {
        for &partition in partitions {
            let mut row_count = 0u64;
            let mut index_counts: BTreeMap<u32, u64> = table
                .physical_indexes()
                .map(|index| (index.id, 0))
                .collect();
            scan_rows(source, table, partition, &mut |_key, payload| {
                let values = key_codec::decode_row(payload)
                    .map_err(|error| failed(table, &format!("row payload: {error}")))?;
                let derived = derive_row(table, partition, &values)?;
                // The writer starts empty for row data; a key already
                // present is a canonical collision between two rows.
                if writer.contains_key(partition, &derived.row_key)? {
                    return Err(failed(table, "two rows collide on the primary key"));
                }
                for guard in &derived.guards {
                    if writer.get(0, guard)?.is_some() {
                        return Err(failed(table, "two rows collide on a unique key"));
                    }
                }
                for (index_key, index_id) in &derived.index_keys {
                    if !source.contains_key(partition, index_key)? {
                        return Err(failed(
                            table,
                            "an index entry is missing for a row; the source index is inconsistent",
                        ));
                    }
                    if writer.contains_key(partition, index_key)? {
                        return Err(failed(table, "two rows collide on an index key"));
                    }
                    *index_counts.entry(*index_id).or_insert(0) += 1;
                }
                writer.put(partition, derived.row_key, payload.to_vec())?;
                for guard in derived.guards {
                    writer.put(0, guard, derived.owner.clone())?;
                }
                for (index_key, _) in derived.index_keys {
                    writer.put(partition, index_key, Vec::new())?;
                }
                row_count += 1;
                Ok(Visit::Continue)
            })?;

            for index in table.physical_indexes() {
                let (start, end) = key_codec::index_range(table.id, index.id);
                let mut stored = 0u64;
                source.scan_visit(partition, &start, &end, &mut |_key, _value| {
                    stored += 1;
                    Ok(Visit::Continue)
                })?;
                let derived = index_counts.get(&index.id).copied().unwrap_or(0);
                if stored != derived {
                    return Err(failed(
                        table,
                        "index entries do not match the rows; the source index is inconsistent",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn verify_table_partition(
    table: &TableDef,
    partition: PartitionId,
    source: &Transaction,
    dest: &Transaction,
    index_counts: &mut BTreeMap<u32, u64>,
) -> Result<(u64, u64), DbError> {
    let mut source_rows = 0u64;
    let mut expected_guards = 0u64;
    scan_rows(source, table, partition, &mut |_key, payload| {
        let values = key_codec::decode_row(payload)
            .map_err(|error| failed(table, &format!("source row payload: {error}")))?;
        let derived = derive_row(table, partition, &values)?;
        let stored = dest
            .get(partition, &derived.row_key)?
            .ok_or_else(|| failed(table, "a row is missing from the copy"))?;
        let copy_values = key_codec::decode_row(&stored)
            .map_err(|error| failed(table, &format!("copy row payload: {error}")))?;
        if copy_values != values {
            return Err(failed(table, "a logical row differs in the copy"));
        }
        for guard in &derived.guards {
            match dest.get(0, guard)? {
                Some(owner) if owner == derived.owner => {}
                Some(_) => {
                    return Err(failed(
                        table,
                        "a constraint guard owner differs in the copy",
                    ));
                }
                None => return Err(failed(table, "a constraint guard is missing from the copy")),
            }
            expected_guards += 1;
        }
        for (index_key, index_id) in &derived.index_keys {
            if !dest.contains_key(partition, index_key)? {
                return Err(failed(table, "an index entry is missing from the copy"));
            }
            *index_counts.entry(*index_id).or_insert(0) += 1;
        }
        source_rows += 1;
        Ok(Visit::Continue)
    })?;

    let mut dest_rows = 0u64;
    scan_rows(dest, table, partition, &mut |_key, _value| {
        dest_rows += 1;
        Ok(Visit::Continue)
    })?;
    if dest_rows != source_rows {
        return Err(failed(
            table,
            "the copy holds a different number of rows than the source",
        ));
    }
    for index in table.physical_indexes() {
        let (start, end) = key_codec::index_range(table.id, index.id);
        let mut stored = 0u64;
        dest.scan_visit(partition, &start, &end, &mut |_key, _value| {
            stored += 1;
            Ok(Visit::Continue)
        })?;
        let expected = index_counts.get(&index.id).copied().unwrap_or(0);
        if stored != expected {
            return Err(failed(
                table,
                "the copy holds a different number of index entries than the rows derive",
            ));
        }
    }
    Ok((source_rows, expected_guards))
}

fn verify_copy_with_state(
    catalog: &CatalogState,
    source: &Transaction,
    dest: &Storage,
    partitions: &[PartitionId],
    dropped: &[PartitionId],
) -> Result<(), DbError> {
    let dest_live = dest.live_partition_ids()?;
    let dest_dropped = dest.dropped_partition_ids()?;
    if dest_live != partitions || dest_dropped != dropped {
        return Err(DbError::Storage(
            "catalog upgrade changed the live or dropped partition set".into(),
        ));
    }
    let dest_txn = dest.begin()?;
    for table in catalog.tables() {
        let mut index_counts: BTreeMap<u32, u64> = table
            .physical_indexes()
            .map(|index| (index.id, 0))
            .collect();
        let mut expected_guards = 0u64;
        for &partition in partitions {
            let (_, guards) =
                verify_table_partition(table, partition, source, &dest_txn, &mut index_counts)?;
            expected_guards += guards;
        }
        let mut stored_guards = 0u64;
        for (start, end) in [
            primary_key_guard_range(table.id),
            all_unique_index_guard_range(table.id),
        ] {
            dest_txn.scan_visit(0, &start, &end, &mut |_key, _value| {
                stored_guards += 1;
                Ok(Visit::Continue)
            })?;
        }
        if stored_guards != expected_guards {
            return Err(failed(
                table,
                "the copy holds a different number of constraint guards than the rows derive",
            ));
        }
    }
    verify_non_derived_keys(catalog, source, &dest_txn, partitions)?;
    Ok(())
}

fn key_is_derived_or_upgrade_owned(
    catalog: &CatalogState,
    partition: PartitionId,
    key: &[u8],
) -> bool {
    if partition == 0 && is_storage_private_key(partition, key) {
        return true;
    }
    if partition == 0
        && (key == [trixdb_catalog::tag_registry::META_CATALOG_HEADER].as_slice()
            || key == [trixdb_catalog::tag_registry::META_UPGRADE_PENDING].as_slice())
    {
        return true;
    }
    if partition == 0
        && matches!(
            key.first().copied(),
            Some(
                trixdb_catalog::tag_registry::KEY_TABLE_CATALOG
                    | trixdb_catalog::tag_registry::META_VIEW_CATALOG
                    | trixdb_catalog::tag_registry::META_SEQUENCE_CATALOG
            )
        )
    {
        return true;
    }
    for table in catalog.tables() {
        let (row_start, row_end) = key_codec::table_range(table.id);
        if key >= row_start.as_slice() && key < row_end.as_slice() {
            return true;
        }
        for index in table.physical_indexes() {
            let (start, end) = key_codec::index_range(table.id, index.id);
            if key >= start.as_slice() && key < end.as_slice() {
                return true;
            }
        }
        for (start, end) in [
            primary_key_guard_range(table.id),
            all_unique_index_guard_range(table.id),
        ] {
            if partition == 0 && key >= start.as_slice() && key < end.as_slice() {
                return true;
            }
        }
    }
    false
}

fn verify_non_derived_keys(
    catalog: &CatalogState,
    source: &Transaction,
    dest: &Transaction,
    partitions: &[PartitionId],
) -> Result<(), DbError> {
    for &partition in partitions {
        let mut source_count = 0u64;
        source.for_each_key(partition, &mut |key, value| {
            if key_is_derived_or_upgrade_owned(catalog, partition, key) {
                return Ok(());
            }
            source_count += 1;
            let Some(copied) = dest.get(partition, key)? else {
                return Err(DbError::Storage(format!(
                    "catalog upgrade lost logical key in partition {partition}"
                )));
            };
            if copied != value {
                return Err(DbError::Storage(format!(
                    "catalog upgrade changed a logical value in partition {partition}"
                )));
            }
            Ok(())
        })?;
        let mut dest_count = 0u64;
        dest.for_each_key(partition, &mut |key, _| {
            if key_is_derived_or_upgrade_owned(catalog, partition, key) {
                return Ok(());
            }
            dest_count += 1;
            if source.get(partition, key)?.is_none() {
                return Err(DbError::Storage(format!(
                    "catalog upgrade created a destination-only logical key in partition {partition}"
                )));
            }
            Ok(())
        })?;
        if dest_count != source_count {
            return Err(DbError::Storage(format!(
                "catalog upgrade logical key count differs in partition {partition}: source {source_count}, copy {dest_count}"
            )));
        }
    }
    Ok(())
}

/// Re-verify an already closed and reopened destination against its source.
#[cfg(feature = "redb")]
fn verify_reopened_copy(source: &Storage, dest: &Storage) -> Result<(), DbError> {
    let partitions = source.live_partition_ids()?;
    let dropped = source.dropped_partition_ids()?;
    let source_txn = source.begin()?;
    let state = Catalog::read_state(&source_txn)?;
    verify_copy_with_state(&state, &source_txn, dest, &partitions, &dropped)?;
    if dest.live_partition_ids()? != partitions || dest.dropped_partition_ids()? != dropped {
        return Err(DbError::Storage(
            "catalog upgrade changed partition lifecycle state".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Non-mutating directory handling
// ---------------------------------------------------------------------------

#[cfg(feature = "redb")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentDigest {
    len: u64,
    hash_a: u64,
    hash_b: u64,
}

#[cfg(feature = "redb")]
impl ContentDigest {
    fn new() -> Self {
        Self {
            len: 0,
            hash_a: 0xcbf2_9ce4_8422_2325,
            hash_b: 0x8422_2325_cbf2_9ce4,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.len = self.len.wrapping_add(bytes.len() as u64);
        for &byte in bytes {
            self.hash_a ^= u64::from(byte);
            self.hash_a = self.hash_a.wrapping_mul(0x0000_0100_0000_01b3);
            self.hash_b = self
                .hash_b
                .rotate_left(5)
                .wrapping_add(u64::from(byte))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
}

#[cfg(feature = "redb")]
fn digest_file(path: &Path) -> Result<ContentDigest, DbError> {
    let mut file = File::open(path)?;
    let mut digest = ContentDigest::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest)
}

#[cfg(feature = "redb")]
#[derive(Debug, PartialEq, Eq)]
struct EntryMeta {
    rel: PathBuf,
    is_dir: bool,
    len: u64,
    digest: Option<ContentDigest>,
}

#[cfg(feature = "redb")]
fn push_directory_entry(root: &Path, path: &Path, out: &mut Vec<EntryMeta>) -> Result<(), DbError> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| DbError::Storage("database entry escaped its root".into()))?
        .to_path_buf();
    out.push(EntryMeta {
        rel,
        is_dir: true,
        len: 0,
        digest: None,
    });
    Ok(())
}

#[cfg(feature = "redb")]
fn collect_entries(root: &Path, dir: &Path, out: &mut Vec<EntryMeta>) -> Result<(), DbError> {
    let mut children: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let path = child.path();
        let metadata = fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(DbError::Storage(format!(
                "database directory contains a symbolic link: {}",
                path.display()
            )));
        }
        if !file_type.is_dir() && !file_type.is_file() {
            return Err(DbError::Storage(format!(
                "database directory contains an unsupported file type: {}",
                path.display()
            )));
        }
        if file_type.is_dir() {
            push_directory_entry(root, &path, out)?;
            collect_entries(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| DbError::Storage("database entry escaped its root".into()))?
                .to_path_buf();
            let digest = digest_file(&path)?;
            out.push(EntryMeta {
                rel,
                is_dir: false,
                len: metadata.len(),
                digest: Some(digest),
            });
        }
    }
    Ok(())
}

#[cfg(feature = "redb")]
fn source_entries(source: &Path) -> Result<Vec<EntryMeta>, DbError> {
    let metadata = fs::symlink_metadata(source)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(DbError::Storage(format!(
            "database source {} is not a directory",
            source.display()
        )));
    }
    #[cfg(feature = "redb")]
    if trixdb_storage::detect_persistent_layout(source)?.is_none() {
        return Err(DbError::Storage(format!(
            "no database at {}",
            source.display()
        )));
    }
    #[cfg(not(feature = "redb"))]
    if !source.join("meta.redb").is_file() {
        return Err(DbError::Storage(format!(
            "no database at {}",
            source.display()
        )));
    }
    let mut entries = Vec::new();
    collect_entries(source, source, &mut entries)?;
    entries.sort_by(|left, right| left.rel.cmp(&right.rel));
    Ok(entries)
}

#[cfg(feature = "redb")]
fn unique_staging_dir(prefix: &str, parent: &Path) -> Result<PathBuf, DbError> {
    for _ in 0..64 {
        let id = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| DbError::Storage("system clock is before the Unix epoch".into()))?
            .as_nanos();
        let path = parent.join(format!("{prefix}-{}-{}-{id}", std::process::id(), nanos));
        match create_private_staging_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(DbError::Storage(
        "could not allocate a fresh staging directory".into(),
    ))
}

#[cfg(feature = "redb")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct DirIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

#[cfg(feature = "redb")]
impl DirIdentity {
    fn of(path: &Path) -> Result<Self, DbError> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(DbError::Storage(format!(
                "owned staging path {} was replaced or is not a directory",
                path.display()
            )));
        }
        Ok(Self::from_metadata(&metadata))
    }

    #[cfg(unix)]
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }

    #[cfg(not(unix))]
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            created: metadata.created().ok(),
        }
    }

    fn matches(&self, path: &Path) -> bool {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
                *self == Self::from_metadata(&metadata)
            }
            _ => false,
        }
    }
}

#[cfg(feature = "redb")]
struct OwnedDir {
    path: PathBuf,
    identity: DirIdentity,
    remove_on_drop: bool,
}

#[cfg(feature = "redb")]
impl OwnedDir {
    fn create(path: PathBuf) -> Result<Self, DbError> {
        let identity = DirIdentity::of(&path)?;
        Ok(Self {
            path,
            identity,
            remove_on_drop: true,
        })
    }

    fn verify_owned(&self) -> Result<(), DbError> {
        if !self.identity.matches(&self.path) {
            return Err(DbError::Storage(format!(
                "owned staging directory {} was replaced; refusing to clean up a foreign path",
                self.path.display()
            )));
        }
        Ok(())
    }

    fn keep(mut self) {
        self.remove_on_drop = false;
    }
}

#[cfg(feature = "redb")]
impl Drop for OwnedDir {
    fn drop(&mut self) {
        if self.remove_on_drop && self.identity.matches(&self.path) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(all(feature = "redb", unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(all(feature = "redb", not(unix)))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(all(feature = "redb", unix))]
fn create_private_staging_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(all(feature = "redb", not(unix)))]
fn create_private_staging_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)
}

#[cfg(all(feature = "redb", unix))]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(all(feature = "redb", not(unix)))]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(feature = "redb")]
fn copy_file_bounded(source: &Path, target: &Path) -> Result<ContentDigest, DbError> {
    if let Some(parent) = target.parent() {
        create_private_dir(parent)?;
    }
    let mut input = File::open(source)?;
    let mut output = create_private_file(target)?;
    let mut digest = ContentDigest::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    output.flush()?;
    Ok(digest)
}

/// Copy the complete source directory into a fresh isolated staging directory
/// after pinning its file list, metadata and content digests. The source is
/// only ever read. A same-size replacement or metadata change during the copy
/// changes a digest and is refused.
#[cfg(feature = "redb")]
fn snapshot_source(source: &Path, label: &str) -> Result<(OwnedDir, PathBuf), DbError> {
    snapshot_source_with_hook(source, label, || {})
}

#[cfg(feature = "redb")]
fn snapshot_source_with_hook<F>(
    source: &Path,
    label: &str,
    mut after_copy: F,
) -> Result<(OwnedDir, PathBuf), DbError>
where
    F: FnMut(),
{
    let entries = source_entries(source)?;
    let staging_root = unique_staging_dir(label, &std::env::temp_dir())?;
    let guard = OwnedDir::create(staging_root)?;
    for entry in &entries {
        let to = guard.path.join(&entry.rel);
        if entry.is_dir {
            create_private_dir(&to)?;
        } else {
            let copied = copy_file_bounded(&source.join(&entry.rel), &to)?;
            if Some(copied) != entry.digest {
                return Err(DbError::Storage(format!(
                    "database source {} changed while it was being snapshotted (entry {} copied digest {:?}, pinned {:?}); stop writers and retry",
                    source.display(),
                    entry.rel.display(),
                    copied,
                    entry.digest
                )));
            }
        }
    }
    after_copy();
    let after = source_entries(source)?;
    if after != entries {
        let changed = entries
            .iter()
            .zip(after.iter())
            .find(|(before, after)| before != after)
            .map(|(before, after)| {
                (
                    before.rel.display().to_string(),
                    before.digest,
                    after.digest,
                )
            })
            .or_else(|| {
                if entries.len() != after.len() {
                    Some(("<entry count>".into(), None, None))
                } else {
                    None
                }
            });
        return Err(DbError::Storage(format!(
            "database source {} changed while it was being snapshotted ({changed:?}); stop writers and retry",
            source.display()
        )));
    }
    let snapshot = guard.path.clone();
    Ok((guard, snapshot))
}

#[cfg(feature = "redb")]
fn canonicalize_path(path: &Path) -> Result<PathBuf, DbError> {
    fs::canonicalize(path).map_err(|error| {
        DbError::Storage(format!(
            "cannot resolve database path {}: {error}",
            path.display()
        ))
    })
}

#[cfg(feature = "redb")]
fn canonicalize_future_path(path: &Path) -> Result<PathBuf, DbError> {
    match fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let Some(name) = path.file_name() else {
                return Err(DbError::Storage("upgrade destination has no name".into()));
            };
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let parent = canonicalize_path(parent)?;
            Ok(parent.join(name))
        }
        Err(error) => Err(error.into()),
    }
}

/// Validate a directory destination and report whether an empty directory
/// already occupies it. Aliases of the source, symlinks, non-directories and
/// non-empty directories are rejected.
#[cfg(feature = "redb")]
fn validate_destination(source: &Path, dest: &Path) -> Result<bool, DbError> {
    let source_canon = canonicalize_path(source)?;
    match fs::symlink_metadata(dest) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(DbError::Storage(format!(
                    "upgrade destination {} is a symbolic link",
                    dest.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(DbError::Storage(format!(
                    "upgrade destination {} is not a directory",
                    dest.display()
                )));
            }
            if fs::read_dir(dest)?.next().is_some() {
                return Err(DbError::Storage(format!(
                    "upgrade destination {} is not empty",
                    dest.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let dest_canon = canonicalize_future_path(dest)?;
    if dest_canon == source_canon
        || dest_canon.starts_with(&source_canon)
        || source_canon.starts_with(&dest_canon)
    {
        return Err(DbError::Storage(format!(
            "upgrade destination {} aliases or contains the source",
            dest.display()
        )));
    }
    if let Some(name) = dest.file_name() {
        let mut partial_name = name.to_os_string();
        partial_name.push(".upgrade-partial");
        let partial = dest.with_file_name(partial_name);
        let partial_canon = canonicalize_future_path(&partial)?;
        if partial_canon == source_canon
            || partial_canon == dest_canon
            || partial_canon.starts_with(&source_canon)
        {
            return Err(DbError::Storage(format!(
                "upgrade staging path {} aliases the source",
                partial.display()
            )));
        }
    }
    Ok(dest.exists())
}

#[cfg(feature = "redb")]
fn open_snapshot_with_layout(path: &Path, layout: StorageLayout) -> Result<Storage, DbError> {
    Ok(Storage::open_persistent(
        path,
        Some(layout),
        trixdb_storage::RedbDurability::Immediate,
    )?
    .0)
}

#[cfg(feature = "redb")]
fn open_snapshot(path: &Path) -> Result<Storage, DbError> {
    let Some(layout) = trixdb_storage::detect_persistent_layout(path)? else {
        return Err(DbError::Storage(format!(
            "no database at {}",
            path.display()
        )));
    };
    open_snapshot_with_layout(path, layout)
}

/// Inspect the catalog at `path` without mutating the source directory.
///
/// The source is snapshotted into an isolated staging directory; redb recovery
/// and any format bookkeeping run only on that private copy.
#[cfg(feature = "redb")]
pub fn inspect_database_directory(path: &Path) -> Result<CatalogInspection, DbError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DbError::Storage(format!(
            "cannot inspect database source {}: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DbError::Storage(format!(
            "database source {} is a symbolic link or not a directory",
            path.display()
        )));
    }
    let source = canonicalize_path(path)?;
    let (_snapshot_guard, snapshot) = snapshot_source(&source, "trixdb-inspect")?;
    let storage = open_snapshot(&snapshot)?;
    let report = trixdb_catalog::inspect_catalog(&storage);
    let closed = storage.close();
    closed?;
    report
}

/// Upgrade the database directory `source` into the new directory `dest`.
///
/// The source is snapshotted into an isolated staging directory and never
/// opened for writing. The copy is built in an exclusively created staging
/// directory beside `dest` and renamed into place only after it has been
/// verified, closed, reopened, verified again and loaded, so `dest` is never
/// partial. A leftover from an interrupted upgrade is reported, not reused.
#[cfg(feature = "redb")]
pub fn upgrade_database_directory(
    source: &Path,
    dest: &Path,
) -> Result<CatalogInspection, DbError> {
    let Some(name) = dest.file_name() else {
        return Err(DbError::Storage("upgrade destination has no name".into()));
    };
    let metadata = fs::symlink_metadata(source).map_err(|error| {
        DbError::Storage(format!(
            "cannot inspect database source {}: {error}",
            source.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DbError::Storage(format!(
            "database source {} is a symbolic link or not a directory",
            source.display()
        )));
    }
    let source = canonicalize_path(source)?;
    let dest_existed_empty = validate_destination(&source, dest)?;
    let mut partial_name = name.to_os_string();
    partial_name.push(".upgrade-partial");
    let partial = dest.with_file_name(partial_name);
    // Exclusive creation is the ownership claim: an existing path is never
    // cleaned or reused.
    match create_private_staging_dir(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(DbError::Storage(format!(
                "an incomplete upgrade copy exists at {}; remove it and retry",
                partial.display()
            )));
        }
        Err(error) => return Err(error.into()),
    }
    let partial_guard = OwnedDir::create(partial.clone())?;

    let (_snapshot_guard, snapshot) = snapshot_source(&source, "trixdb-upgrade-snapshot")?;
    let source_layout = trixdb_storage::detect_persistent_layout(&snapshot)?
        .ok_or_else(|| DbError::Storage(format!("no database at {}", source.display())))?;
    let from = open_snapshot_with_layout(&snapshot, source_layout)?;
    let built = build_copy(&from, &partial, source_layout);
    let closed = from.close();
    let report = built.and_then(|report| closed.map(|()| report))?;
    partial_guard.verify_owned()?;

    if dest_existed_empty {
        // Publish over an empty directory only after proving it is still
        // empty and is still a real directory.
        let metadata = fs::symlink_metadata(dest)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(DbError::Storage(format!(
                "upgrade destination {} changed during the upgrade",
                dest.display()
            )));
        }
        if fs::read_dir(dest)?.next().is_some() {
            return Err(DbError::Storage(format!(
                "upgrade destination {} became non-empty during the upgrade",
                dest.display()
            )));
        }
        fs::remove_dir(dest)?;
    }
    fs::rename(&partial, dest)?;
    partial_guard.keep();
    Ok(report)
}

/// Migrate a persistent database directory from its recorded layout into a
/// fresh `dest` in `target_layout`, preserving `source` byte-for-byte.
///
/// The layout copy runs in quarantine/staging and verifies every logical key,
/// value, live partition and drop tombstone, then the engine loads the catalog
/// **inside staging** before the verified store is published once. A catalog
/// failure leaves `dest` absent or untouched; no store is ever published
/// unverified and no destination path is recursively removed after publication.
/// To cut over, close writers, run this function, verify the returned report
/// and open `dest`; to roll back, reopen `source` in its persisted layout.
#[cfg(feature = "redb")]
pub fn migrate_database_layout(
    source: &Path,
    dest: &Path,
    target_layout: StorageLayout,
) -> Result<LayoutMigrationReport, DbError> {
    let Some(source_layout) = trixdb_storage::detect_persistent_layout(source)? else {
        return Err(DbError::Storage(format!(
            "no database at {}",
            source.display()
        )));
    };
    trixdb_storage::migrate_layout_verified(source, dest, source_layout, target_layout, |staged| {
        let (storage, actual) = Storage::open_persistent(
            staged,
            Some(target_layout),
            trixdb_storage::RedbDurability::Immediate,
        )?;
        if actual != target_layout {
            let _ = storage.close();
            return Err(DbError::Storage(format!(
                "staged store reports layout {actual:?}, expected {target_layout:?}"
            )));
        }
        let loaded = Catalog::load(&storage).map(drop);
        let closed = storage.close();
        loaded.and(closed)
    })
}

#[cfg(feature = "redb")]
fn build_copy(
    source: &Storage,
    partial: &Path,
    target_layout: StorageLayout,
) -> Result<CatalogInspection, DbError> {
    let target = open_snapshot_with_layout(partial, target_layout)?;
    let report = upgrade_database_catalog(source, &target);
    let before_state = if report.is_ok() {
        let txn = target.begin()?;
        Some(Catalog::read_state(&txn)?)
    } else {
        None
    };
    let close_target = target.close();
    let report = report?;
    close_target?;
    let before_state = before_state.expect("successful upgrade read its catalog state");
    // The files, not the handles just used, are what gets published.
    let reopened = open_snapshot_with_layout(partial, target_layout)?;
    let loaded = Catalog::load(&reopened).map(drop);
    let verified = loaded
        .and_then(|()| {
            let txn = reopened.begin()?;
            let after = Catalog::read_state(&txn)?;
            if let Some(kind) = before_state.contents_difference(&after) {
                return Err(DbError::Storage(format!(
                    "catalog upgrade changed {kind} across close/reopen"
                )));
            }
            Ok(())
        })
        .and_then(|()| verify_reopened_copy(source, &reopened));
    let closed = reopened.close();
    verified?;
    closed?;
    Ok(report)
}

#[cfg(all(test, feature = "redb"))]
mod snapshot_tests {
    use super::*;
    use std::fs::FileTimes;
    use std::time::SystemTime;
    use trixdb_storage::{RedbDurability, Storage, StorageLayout};

    fn seed_store(root: &Path) {
        let (storage, _) = Storage::open_persistent(
            root,
            Some(StorageLayout::FilePerPartition),
            RedbDurability::Immediate,
        )
        .unwrap();
        storage.ensure_partition(1).unwrap();
        let mut txn = storage.begin().unwrap();
        txn.put(1, b"row-key".to_vec(), b"payload".to_vec());
        txn.put(0, b"meta-key".to_vec(), b"metadata".to_vec());
        txn.commit().unwrap();
        storage.close().unwrap();
    }

    fn replace_same_size_preserving_mtime(path: &Path) {
        let metadata = std::fs::metadata(path).unwrap();
        let modified: SystemTime = metadata.modified().unwrap();
        let mut bytes = std::fs::read(path).unwrap();
        let original_len = bytes.len();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x5a;
        assert_eq!(bytes.len(), original_len);
        std::fs::write(path, &bytes).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(modified))
            .unwrap();
    }

    #[test]
    fn same_size_replacement_preserving_mtime_is_refused() {
        for relative in ["chunks/part_1.redb", "meta.redb"] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            seed_store(&source);
            let target = source.join(relative);
            let mut replaced = false;
            let error = snapshot_source_with_hook(&source, "trixdb-test-snapshot", || {
                replace_same_size_preserving_mtime(&target);
                replaced = true;
            })
            .err()
            .expect("changed source must be refused");
            assert!(replaced);
            assert!(
                error
                    .to_string()
                    .contains("changed while it was being snapshotted"),
                "{relative}: {error}"
            );
        }
    }

    #[test]
    fn added_or_removed_partition_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        seed_store(&source);
        let extra = source.join("chunks").join("part_99.redb");
        let error = snapshot_source_with_hook(&source, "trixdb-test-snapshot", || {
            std::fs::write(&extra, b"journal").unwrap();
        })
        .err()
        .expect("added partition file must be refused");
        assert!(
            error
                .to_string()
                .contains("changed while it was being snapshotted"),
            "{error}"
        );
    }
}
