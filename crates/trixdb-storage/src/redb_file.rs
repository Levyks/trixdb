//! Read-only validation and create-new/open-existing separation for redb files.
//!
//! redb's `Database::create` will initialize an empty or missing file, and
//! `Database::open` repairs a crashed file in place. Storage must validate the
//! physical redb header and the TrixDB format marker *before* entering a
//! mutating recovery path, and must never initialize a pre-existing unmarked
//! file. This module owns that boundary for every persistent layout.

#![cfg(feature = "redb")]

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use redb::backends::FileBackend;
use redb::{
    Database, ReadOnlyDatabase, ReadOnlyTable, ReadableDatabase, ReadableTable as _,
    ReadableTableMetadata as _, TableError,
};
use trixdb_core::DbError;

use crate::kv::{KV_TABLE, PhysicalUsage};

/// Inspect the shared redb KV tree through a read transaction. Tree page
/// counts exclude free pages and redb's other internal trees.
pub(crate) fn physical_usage(db: &Database, path: &Path) -> Result<PhysicalUsage, DbError> {
    let error = |e: &dyn std::fmt::Display| DbError::Storage(e.to_string());
    let read = db.begin_read().map_err(|e| error(&e))?;
    let table = read.open_table(KV_TABLE).map_err(|e| error(&e))?;
    let stats = table.stats().map_err(|e| error(&e))?;
    Ok(PhysicalUsage {
        file_bytes: std::fs::metadata(path).map_err(|e| error(&e))?.len(),
        leaf_pages: stats.leaf_pages(),
        branch_pages: stats.branch_pages(),
        stored_bytes: stats.stored_bytes(),
        metadata_bytes: stats.metadata_bytes(),
        fragmented_bytes: stats.fragmented_bytes(),
    })
}

/// Entries counted before a range is taken to be large.
const COUNTED: u64 = 64 * 1024;
/// Ranges remembered per file, in most uses one for each table.
const REMEMBERED: usize = 1024;

type Range = (Box<[u8]>, Box<[u8]>);

/// About how many entries lie in the ranges the planner asks about, which are
/// whole tables.
///
/// redb knows how many entries a file holds, but not a part of it. So a range
/// is counted, up to a limit, and the count kept until the file has gained or
/// lost enough entries to change it by an eighth. A range past the limit is
/// estimated from where its ends lie in the tree.
#[derive(Default)]
pub(crate) struct RangeSizes(Mutex<HashMap<Range, RangeSize>>);

/// Stands in for `ReadOnlyTable::estimate_range`, which the vendored redb adds
/// and which takes precedence where it exists. The published crate has nothing
/// like it, so with that a range is given the size of the file, which it cannot
/// exceed.
#[allow(dead_code, reason = "used only with the published redb")]
trait EstimateRange {
    fn estimate_range(&self, start: &[u8], end: &[u8]) -> Result<u64, redb::StorageError>;
}

impl EstimateRange for ReadOnlyTable<&'static [u8], &'static [u8]> {
    fn estimate_range(&self, _: &[u8], _: &[u8]) -> Result<u64, redb::StorageError> {
        self.len()
    }
}

#[derive(Clone, Copy)]
struct RangeSize {
    counted: u64,
    /// Entries in the file when the range was counted.
    file: u64,
}

impl RangeSizes {
    pub(crate) fn estimate(
        &self,
        table: &ReadOnlyTable<&'static [u8], &'static [u8]>,
        start: &[u8],
        end: &[u8],
    ) -> Result<u64, DbError> {
        if start >= end {
            return Ok(0);
        }
        let file = table.len().map_err(storage_error)?;
        let range = (Box::from(start), Box::from(end));
        let known = self.lock().get(&range).copied();
        let size = match known {
            Some(size) if size.file.abs_diff(file) <= size.counted / 8 => size,
            _ => {
                let mut counted = 0;
                for entry in table.range(start..end).map_err(storage_error)? {
                    entry.map_err(storage_error)?;
                    counted += 1;
                    if counted > COUNTED {
                        break;
                    }
                }
                let size = RangeSize { counted, file };
                let mut sizes = self.lock();
                if sizes.len() >= REMEMBERED {
                    sizes.clear();
                }
                sizes.insert(range, size);
                size
            }
        };
        if size.counted <= COUNTED {
            return Ok(size.counted);
        }
        let estimate = table.estimate_range(start, end).map_err(storage_error)?;
        Ok(estimate.clamp(COUNTED, file))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Range, RangeSize>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// `DatabaseHeader` size in redb 5.x (super header + two commit slots).
const REDB_HEADER_SIZE: usize = 320;
const REDB_MAGIC: [u8; 9] = [b'r', b'e', b'd', b'b', 0x1A, 0x0A, 0xA9, 0x0D, 0x0A];
const GOD_BYTE_OFFSET: usize = 9;
const RECOVERY_REQUIRED: u8 = 2;
const PRIMARY_BIT: u8 = 1;
const PAGE_SIZE_OFFSET: usize = 12;
const REGION_HEADER_PAGES_OFFSET: usize = 16;
const REGION_MAX_DATA_PAGES_OFFSET: usize = 20;
const FULL_REGIONS_OFFSET: usize = 24;
const TRAILING_PAGES_OFFSET: usize = 28;
const SLOT0_OFFSET: usize = 64;
const SLOT_SIZE: usize = 128;
const FILE_FORMAT_V3: u8 = 3;

static NEXT_VALIDATION_COPY: AtomicU64 = AtomicU64::new(1);

fn storage_error(error: impl std::fmt::Display) -> DbError {
    DbError::Storage(error.to_string())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedbFileState {
    Clean,
    NeedsRecovery,
}

/// Validate that `path` is an existing regular redb file without writing to it.
///
/// Rejects links, empty/truncated files, foreign files and corrupt headers
/// before redb is allowed to open the file. A file whose header requests redb
/// recovery is classified as `NeedsRecovery`; callers validate its TrixDB
/// marker on a private copy before opening the original for repair.
pub(crate) fn validate_existing_redb_file(
    path: &Path,
    label: &str,
) -> Result<RedbFileState, DbError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        DbError::Storage(format!(
            "{label} {} is missing or unreadable: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DbError::Storage(format!(
            "{label} {} is not a regular file",
            path.display()
        )));
    }
    let len = metadata.len();
    if len < REDB_HEADER_SIZE as u64 {
        return Err(DbError::Storage(format!(
            "{label} {} is empty or truncated ({len} bytes); refusing to initialize or read it",
            path.display()
        )));
    }
    let mut file = File::open(path).map_err(|error| {
        DbError::Storage(format!("cannot read {label} {}: {error}", path.display()))
    })?;
    let mut header = [0u8; REDB_HEADER_SIZE];
    file.read_exact(&mut header).map_err(|error| {
        DbError::Storage(format!(
            "cannot read {label} header {}: {error}",
            path.display()
        ))
    })?;
    if header[..REDB_MAGIC.len()] != REDB_MAGIC {
        return Err(DbError::Storage(format!(
            "{label} {} is not a TrixDB/redb database (foreign or corrupt header)",
            path.display()
        )));
    }
    let page_size = u64::from(u32_at(&header, PAGE_SIZE_OFFSET));
    let header_pages = u64::from(u32_at(&header, REGION_HEADER_PAGES_OFFSET));
    let max_data_pages = u64::from(u32_at(&header, REGION_MAX_DATA_PAGES_OFFSET));
    let full_regions = u64::from(u32_at(&header, FULL_REGIONS_OFFSET));
    let trailing_pages = u64::from(u32_at(&header, TRAILING_PAGES_OFFSET));
    // Files redb makes now have no header in their regions.
    if page_size < 512 || !page_size.is_power_of_two() || max_data_pages == 0 {
        return Err(DbError::Storage(format!(
            "{label} {} has an invalid redb header geometry",
            path.display()
        )));
    }
    let region_len = header_pages
        .checked_add(max_data_pages)
        .and_then(|pages| pages.checked_mul(page_size))
        .ok_or_else(|| DbError::Storage(format!("{label} header geometry overflow")))?;
    let mut expected = page_size;
    expected = full_regions
        .checked_mul(region_len)
        .and_then(|bytes| expected.checked_add(bytes))
        .ok_or_else(|| DbError::Storage(format!("{label} header layout overflow")))?;
    if trailing_pages > 0 {
        let trailing_region = header_pages
            .checked_add(trailing_pages)
            .and_then(|pages| pages.checked_mul(page_size))
            .ok_or_else(|| DbError::Storage(format!("{label} header trailing overflow")))?;
        expected = expected
            .checked_add(trailing_region)
            .ok_or_else(|| DbError::Storage(format!("{label} header layout overflow")))?;
    }
    if full_regions == 0 && trailing_pages == 0 {
        return Err(DbError::Storage(format!(
            "{label} {} has an invalid empty redb layout",
            path.display()
        )));
    }
    let god = header[GOD_BYTE_OFFSET];
    let recovery_required = god & RECOVERY_REQUIRED != 0;
    let primary = if god & PRIMARY_BIT != 0 { 1 } else { 0 };
    let primary_offset = SLOT0_OFFSET + primary * SLOT_SIZE;
    let version = header[primary_offset];
    if version != FILE_FORMAT_V3 {
        return Err(DbError::Storage(format!(
            "{label} {} uses unsupported redb file format version {version}",
            path.display()
        )));
    }
    if !recovery_required && len != expected {
        return Err(DbError::Storage(format!(
            "{label} {} is truncated or has an unexpected length ({len} bytes, header declares {expected}); refusing to repair or write it",
            path.display()
        )));
    }
    if recovery_required {
        if len < page_size {
            return Err(DbError::Storage(format!(
                "{label} {} is truncated below one page ({len} bytes); refusing to repair or write it",
                path.display()
            )));
        }
        Ok(RedbFileState::NeedsRecovery)
    } else {
        Ok(RedbFileState::Clean)
    }
}

struct ValidationCopy {
    path: PathBuf,
}

impl Drop for ValidationCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn copy_for_validation(source: &Path, label: &str) -> Result<ValidationCopy, DbError> {
    let id = NEXT_VALIDATION_COPY.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir();
    let path = dir.join(format!(
        "trixdb-redb-validate-{}-{id}.tmp",
        std::process::id()
    ));
    let mut input = File::open(source).map_err(storage_error)?;
    let mut output = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        }
        #[cfg(not(unix))]
        {
            OpenOptions::new().write(true).create_new(true).open(&path)
        }
    }
    .map_err(|error| {
        DbError::Storage(format!(
            "cannot create private validation copy for {label} {}: {error}",
            source.display()
        ))
    })?;
    let copy = ValidationCopy { path };
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer).map_err(storage_error)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read]).map_err(storage_error)?;
    }
    output.flush().map_err(storage_error)?;
    drop(output);
    Ok(copy)
}

/// Open an existing redb file after validating its header and `validate`
/// (the TrixDB format marker/layout) **before** redb recovery can mutate the
/// original path. Opening and closing a `Database` writes to its file, so a
/// clean file is validated through a read-only handle.
///
/// A file that needs redb recovery is validated on a private copy first; if
/// the marker/layout is invalid the original bytes are left untouched.
pub(crate) fn open_validated_redb<T>(
    path: &Path,
    label: &str,
    validate: impl Fn(&dyn ReadableDatabase) -> Result<T, DbError>,
) -> Result<(Database, T), DbError> {
    let value = with_unmodified(path, label, validate)?;
    let db = builder().open(path).map_err(storage_error)?;
    Ok((db, value))
}

/// Read an existing redb file without writing to it: a clean one through a
/// read-only handle, and one that needs recovery through a private copy.
fn with_unmodified<T>(
    path: &Path,
    label: &str,
    read: impl FnOnce(&dyn ReadableDatabase) -> Result<T, DbError>,
) -> Result<T, DbError> {
    match validate_existing_redb_file(path, label)? {
        RedbFileState::Clean => read(&ReadOnlyDatabase::open(path).map_err(storage_error)?),
        RedbFileState::NeedsRecovery => {
            // Dropped after the database, so that its file can be removed.
            let copy = copy_for_validation(path, label)?;
            let db = Database::open(&copy.path).map_err(storage_error)?;
            read(&db)
        }
    }
}

/// Bytes of pages one open file keeps in memory. The operating system caches
/// the file as well, so a larger bound buys little and its pages stay for as
/// long as the database is open.
const PAGE_CACHE_BYTES: usize = 64 << 20;

fn builder() -> redb::Builder {
    let mut builder = Database::builder();
    builder.set_cache_size(PAGE_CACHE_BYTES);
    builder
}

/// Create a brand-new redb file exclusively (`create_new`), never touching or
/// adopting a pre-existing path.
pub(crate) fn create_new_redb_file(path: &Path, label: &str) -> Result<Database, DbError> {
    let file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
        }
        #[cfg(not(unix))]
        {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)
        }
    }
    .map_err(|error| {
        DbError::Storage(format!(
            "cannot create new {label} {}: {error}",
            path.display()
        ))
    })?;
    match builder().create_with_backend(FileBackend::new(file)) {
        Ok(db) => Ok(db),
        Err(error) => {
            // The path was exclusively created by us above; remove the empty
            // placeholder so a failed creation does not leave a corrupt file.
            let _ = std::fs::remove_file(path);
            Err(DbError::Storage(format!(
                "cannot initialize new {label} {}: {error}",
                path.display()
            )))
        }
    }
}

/// Read `key` from the `kv` table without creating the table. Returns `None`
/// when the table or key does not exist.
pub(crate) fn read_kv_value_if_present(
    db: &dyn ReadableDatabase,
    key: &[u8],
) -> Result<Option<Vec<u8>>, DbError> {
    let read = db.begin_read().map_err(storage_error)?;
    match read.open_table(KV_TABLE) {
        Ok(table) => Ok(table
            .get(key)
            .map_err(storage_error)?
            .map(|value| value.value().to_vec())),
        Err(TableError::TableDoesNotExist(_)) => Ok(None),
        Err(error) => Err(DbError::Storage(error.to_string())),
    }
}

/// Read a few keys of an existing redb file without writing to it, so that a
/// write-protected file can still be inspected.
pub(crate) fn read_existing_kv_values<const N: usize>(
    path: &Path,
    label: &str,
    keys: [&[u8]; N],
) -> Result<[Option<Vec<u8>>; N], DbError> {
    with_unmodified(path, label, |db| {
        let mut values = [const { None }; N];
        for (value, key) in values.iter_mut().zip(keys) {
            *value = read_kv_value_if_present(db, key)?;
        }
        Ok(values)
    })
}
