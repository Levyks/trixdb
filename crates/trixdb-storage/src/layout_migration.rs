//! Safe offline export and migration between persistent storage layouts.
//!
//! The source directory is never opened for writing. It is pinned and copied
//! into an isolated quarantine directory, validated by its explicit format
//! marker and layout id, and copied in bounded atomic batches into a freshly
//! created staging directory beside the destination. The staged store is
//! closed, reopened, checked against the source for exact logical keys, values,
//! live partitions and drop tombstones, and only then renamed into place.
//! Nonempty, aliased, ambiguous or leftover staging targets are refused.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use trixdb_core::{DbError, PartitionId};

use super::key_codec::META_2PC_WAL;
#[cfg(feature = "fault-injection")]
use super::kv::FaultMode;
use super::kv::{
    FORMAT_MARKER_KEY, KvSnapshot, LEGACY_FORMAT_MARKER_VALUE, OrderedKv, RedbDurability, RedbKv,
    StorageLayout, WriteOp, is_storage_private_key,
};
use super::redb_file::read_existing_kv_values_offline;
#[cfg(feature = "grouped-layouts")]
use super::single_file::GroupedRedbKv;
use super::single_file::SingleFileRedbKv;

/// Maximum number of logical keys copied in one atomic destination batch.
pub const LAYOUT_MIGRATION_MAX_BATCH_KEYS: usize = 512;
/// Maximum approximate key plus value bytes copied in one atomic destination
/// batch. A single larger key/value pair is still copied alone in one batch.
pub const LAYOUT_MIGRATION_MAX_BATCH_BYTES: usize = 256 * 1024;

static NEXT_STAGING: AtomicU64 = AtomicU64::new(1);

/// Summary of one completed persistent-layout export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutMigrationReport {
    pub source_layout: StorageLayout,
    pub target_layout: StorageLayout,
    pub live_partitions: Vec<PartitionId>,
    pub dropped_partitions: Vec<PartitionId>,
    pub keys_copied: u64,
    /// Approximate logical key plus value bytes verified in the copy.
    pub value_bytes: u64,
    /// Atomic destination batches applied while staging.
    pub batches: u64,
    /// True when the destination was published (renamed into place) and
    /// verified, but the parent-directory durability sync failed afterwards.
    /// Reopen and verify the destination before switching writers; keep the
    /// source until that check succeeds.
    pub durability_uncertain: bool,
}

/// Test-only fault points for the layout migration matrix. Compiled and
/// exported only with the `fault-injection` feature.
#[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationFaultPoint {
    /// Fire after the first nonempty destination batch commits.
    AfterFirstBatch,
    /// Corrupt one staged logical value before close and reopen verification.
    CorruptStagedCopy,
}

#[cfg(feature = "fault-injection")]
type PendingFault = Option<(MigrationFaultPoint, FaultMode)>;
#[cfg(not(feature = "fault-injection"))]
type PendingFault = ();

#[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultAction {
    Error,
    ExitProcess,
}

fn take_fault(fault: &mut PendingFault, point: MigrationFaultPoint) -> Option<FaultAction> {
    #[cfg(feature = "fault-injection")]
    {
        if let Some((armed, mode)) = *fault
            && armed == point
        {
            *fault = None;
            return Some(match mode {
                FaultMode::Error => FaultAction::Error,
                FaultMode::ExitProcess => FaultAction::ExitProcess,
            });
        }
        None
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        let _ = (fault, point);
        None
    }
}

fn fire_fault(action: FaultAction, message: &str) -> Result<(), DbError> {
    match action {
        FaultAction::Error => Err(DbError::Storage(message.into())),
        FaultAction::ExitProcess => {
            let _ = std::io::stdout().flush();
            std::process::exit(2);
        }
    }
}

fn storage_error(error: impl std::fmt::Display) -> DbError {
    DbError::Storage(error.to_string())
}

/// Inspect an existing persistent store root without creating or mutating
/// anything and return its recorded layout. A missing or empty root yields
/// `None`; mixed, unknown or malformed entries are refused rather than guessed.
pub fn detect_persistent_layout(root: impl AsRef<Path>) -> Result<Option<StorageLayout>, DbError> {
    detect_persistent_layout_impl(root.as_ref(), MarkerCheck::Offline)
}

/// How the marker of a store is checked while its layout is detected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkerCheck {
    /// Here, through a private copy of the file.
    Offline,
    /// By the open that follows, before it can write to the file. Reading a
    /// marker opens and syncs the whole file, so opening does it once.
    ByOpen,
}

/// Layout detection of the open path itself, by the shape of the store alone.
fn detect_persistent_layout_for_open(root: &Path) -> Result<Option<StorageLayout>, DbError> {
    detect_persistent_layout_impl(root, MarkerCheck::ByOpen)
}

fn detect_persistent_layout_impl(
    root: &Path,
    check: MarkerCheck,
) -> Result<Option<StorageLayout>, DbError> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(DbError::Storage(format!(
                    "persistent store path {} is a symbolic link; refusing to guess layout",
                    root.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(DbError::Storage(format!(
                    "persistent store path {} is not a directory",
                    root.display()
                )));
            }
        }
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(DbError::Storage(format!(
                "persistent store {} contains a non-UTF-8 entry; refusing to guess layout",
                root.display()
            )));
        };
        names.push(name.to_string());
    }
    if names.is_empty() {
        return Ok(None);
    }
    let has_file_per_partition = names
        .iter()
        .any(|name| name == "meta.redb" || name == "chunks");
    let has_single_file = names.iter().any(|name| name == "single.redb");
    let has_grouped = names.iter().any(|name| name.starts_with("group-"));
    if has_file_per_partition {
        validate_store_shape(root, StorageLayout::FilePerPartition)?;
        if check == MarkerCheck::ByOpen {
            return Ok(Some(StorageLayout::FilePerPartition));
        }
        let recorded = read_fpp_marker_layout(root)?;
        if recorded != StorageLayout::FilePerPartition {
            return Err(DbError::Storage(format!(
                "persistent store {} records layout id {} ({recorded:?}) in a file-per-partition shape; refusing to open or convert implicitly",
                root.display(),
                recorded.id()
            )));
        }
        return Ok(Some(StorageLayout::FilePerPartition));
    }
    if has_single_file {
        validate_store_shape(root, StorageLayout::SingleFile)?;
        if check == MarkerCheck::ByOpen {
            return Ok(Some(StorageLayout::SingleFile));
        }
        let recorded = super::single_file::read_layout_file_marker(&root.join("single.redb"))?;
        if recorded != StorageLayout::SingleFile {
            return Err(DbError::Storage(format!(
                "persistent store {} records layout id {} ({recorded:?}) in a single-file shape; refusing to open or convert implicitly",
                root.display(),
                recorded.id()
            )));
        }
        return Ok(Some(StorageLayout::SingleFile));
    }
    if has_grouped {
        #[cfg(feature = "grouped-layouts")]
        {
            let layout =
                super::single_file::detect_grouped_layout(root, check == MarkerCheck::Offline)?;
            validate_store_shape(root, layout)?;
            return Ok(Some(layout));
        }
        #[cfg(not(feature = "grouped-layouts"))]
        {
            return Err(DbError::Storage(format!(
                "persistent store {} uses the diagnostic grouped layout prototype, which is not compiled into this build; enable the grouped-layouts feature to open or migrate it",
                root.display()
            )));
        }
    }
    Err(DbError::Storage(format!(
        "persistent store {} contains unrecognized or ambiguous entries {names:?}; refusing to guess layout",
        root.display()
    )))
}

/// Read the legacy-or-current format marker from a file-per-partition
/// `meta.redb` without mutating the store.
fn read_fpp_marker_layout(root: &Path) -> Result<StorageLayout, DbError> {
    let path = root.join("meta.redb");
    let [marker] = read_existing_kv_values_offline(
        &path,
        "file-per-partition metadata file",
        [&FORMAT_MARKER_KEY],
    )?;
    let Some(bytes) = marker else {
        return Err(DbError::Storage(format!(
            "persistent store {} carries no format marker; refusing to initialize a pre-existing unmarked file",
            root.display()
        )));
    };
    if bytes.as_slice() == LEGACY_FORMAT_MARKER_VALUE {
        return Ok(StorageLayout::FilePerPartition);
    }
    let Some(suffix) = bytes.strip_prefix(LEGACY_FORMAT_MARKER_VALUE) else {
        return Err(DbError::Storage(format!(
            "unsupported store format marker {bytes:?} in {}",
            path.display()
        )));
    };
    match suffix {
        [id] => StorageLayout::from_id(*id).ok_or_else(|| {
            DbError::Storage(format!(
                "unsupported storage layout id {id} in {}",
                path.display()
            ))
        }),
        malformed => Err(DbError::Storage(format!(
            "malformed storage layout id {malformed:?} in {}",
            path.display()
        ))),
    }
}

fn open_existing_layout_raw(
    root: &Path,
    layout: StorageLayout,
    durability: RedbDurability,
) -> Result<Arc<dyn OrderedKv>, DbError> {
    match layout {
        StorageLayout::FilePerPartition => {
            let kv = RedbKv::open_existing_with_durability(root, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
        StorageLayout::SingleFile => {
            let kv = SingleFileRedbKv::open_existing_with_durability(root, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped4 | StorageLayout::Grouped16 | StorageLayout::Grouped64 => {
            let kv =
                GroupedRedbKv::open_grouped_existing_with_durability(root, layout, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
    }
}

fn create_layout_raw(
    root: &Path,
    layout: StorageLayout,
    durability: RedbDurability,
) -> Result<Arc<dyn OrderedKv>, DbError> {
    match layout {
        StorageLayout::FilePerPartition => {
            let kv = RedbKv::create_with_durability(root, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
        StorageLayout::SingleFile => {
            let kv = SingleFileRedbKv::create_with_durability(root, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped4 | StorageLayout::Grouped16 | StorageLayout::Grouped64 => {
            let kv = GroupedRedbKv::create_grouped_with_durability(root, layout, durability)?;
            check_layout(kv.layout(), layout, root)?;
            Ok(Arc::new(kv))
        }
    }
}

/// Open a persistent store with an explicitly selected layout and durability.
/// An existing store must match the requested layout; a missing or empty target
/// is created in that layout. Mismatches and ambiguous roots are refused.
pub fn open_persistent_layout_with_durability(
    root: impl AsRef<Path>,
    layout: StorageLayout,
    durability: RedbDurability,
) -> Result<Arc<dyn OrderedKv>, DbError> {
    let root = root.as_ref();
    match detect_persistent_layout_for_open(root)? {
        Some(existing) => {
            if existing != layout {
                return Err(DbError::Storage(format!(
                    "persistent store {} uses layout {existing:?} (id {}), but layout {layout:?} (id {}) was requested; open the recorded layout or migrate explicitly into a new directory",
                    root.display(),
                    existing.id(),
                    layout.id()
                )));
            }
            open_existing_layout_raw(root, existing, durability)
        }
        None => create_layout_raw(root, layout, durability),
    }
}

/// Open an existing persistent store with its validated layout, or create a
/// new store in `default_layout` when `root` is missing or an empty directory.
pub fn open_persistent_with_default(
    root: impl AsRef<Path>,
    default_layout: StorageLayout,
    durability: RedbDurability,
) -> Result<(Arc<dyn OrderedKv>, StorageLayout), DbError> {
    let root = root.as_ref();
    match detect_persistent_layout_for_open(root)? {
        Some(layout) => Ok((open_existing_layout_raw(root, layout, durability)?, layout)),
        None => Ok((
            create_layout_raw(root, default_layout, durability)?,
            default_layout,
        )),
    }
}

/// Open a persistent store with an explicitly selected layout. The persisted
/// marker and layout id must match the requested layout; a mismatch is
/// refused rather than guessed.
pub fn open_persistent_layout(
    root: impl AsRef<Path>,
    layout: StorageLayout,
) -> Result<Arc<dyn OrderedKv>, DbError> {
    open_persistent_layout_with_durability(root, layout, RedbDurability::Immediate)
}

fn check_layout(
    actual: StorageLayout,
    expected: StorageLayout,
    root: &Path,
) -> Result<(), DbError> {
    if actual != expected {
        return Err(DbError::Storage(format!(
            "store {} records layout id {} ({actual:?}) but layout id {} ({expected:?}) was requested; open the recorded layout or migrate explicitly into a new directory",
            root.display(),
            actual.id(),
            expected.id()
        )));
    }
    Ok(())
}

/// Export a persistent store from `source` in `source_layout` into a new
/// store at `dest` in `target_layout`.
///
/// The source is quarantined as a private copy and never modified. Staging is
/// a fresh sibling directory; an existing nonempty destination, an alias of
/// the source, or a leftover staging directory is refused. Publication is a
/// rename only after close, reopen and logical verification succeed.
pub fn migrate_layout(
    source: &Path,
    dest: &Path,
    source_layout: StorageLayout,
    target_layout: StorageLayout,
) -> Result<LayoutMigrationReport, DbError> {
    migrate_layout_verified(source, dest, source_layout, target_layout, |_| Ok(()))
}

/// Storage-only layout export with an engine verification callback that runs
/// inside the private staging directory after close/reopen/logical checks and
/// **before** publication. A callback failure leaves the final destination
/// absent or unchanged and cleans only the still-owned staging area.
pub fn migrate_layout_verified<F>(
    source: &Path,
    dest: &Path,
    source_layout: StorageLayout,
    target_layout: StorageLayout,
    verify_staged: F,
) -> Result<LayoutMigrationReport, DbError>
where
    F: FnOnce(&Path) -> Result<(), DbError>,
{
    migrate_layout_impl(
        source,
        dest,
        source_layout,
        target_layout,
        verify_staged,
        #[cfg(feature = "fault-injection")]
        None,
    )
}

/// Test-only variant of [`migrate_layout`] with one armed migration fault.
#[cfg(feature = "fault-injection")]
pub fn migrate_layout_with_fault(
    source: &Path,
    dest: &Path,
    source_layout: StorageLayout,
    target_layout: StorageLayout,
    point: MigrationFaultPoint,
    mode: FaultMode,
) -> Result<LayoutMigrationReport, DbError> {
    migrate_layout_impl(
        source,
        dest,
        source_layout,
        target_layout,
        |_| Ok(()),
        Some((point, mode)),
    )
}

fn migrate_layout_impl<F>(
    source: &Path,
    dest: &Path,
    source_layout: StorageLayout,
    target_layout: StorageLayout,
    verify_staged: F,
    #[cfg(feature = "fault-injection")] armed: Option<(MigrationFaultPoint, FaultMode)>,
) -> Result<LayoutMigrationReport, DbError>
where
    F: FnOnce(&Path) -> Result<(), DbError>,
{
    if source_layout == target_layout {
        return Err(DbError::Storage(format!(
            "source and target layout are both {source_layout:?}; refusing a no-op layout migration"
        )));
    }
    let source_meta = fs::symlink_metadata(source).map_err(|error| {
        DbError::Storage(format!(
            "cannot inspect layout migration source {}: {error}",
            source.display()
        ))
    })?;
    if source_meta.file_type().is_symlink() || !source_meta.is_dir() {
        return Err(DbError::Storage(format!(
            "layout migration source {} is a symbolic link or not a directory",
            source.display()
        )));
    }
    let source_canon = canonicalize_path(source)?;
    let dest_state = validate_destination(&source_canon, dest)?;
    validate_store_shape(&source_canon, source_layout)?;

    let (snapshot_guard, snapshot_root) =
        snapshot_source(&source_canon, "trixdb-layout-migration")?;
    validate_store_shape(&snapshot_root, source_layout)?;
    let source_kv = open_persistent_layout(&snapshot_root, source_layout)?;
    let source_snapshot = source_kv.snapshot()?;
    let (source_live, source_dropped) = normalize_partitions(
        source_kv.live_partition_ids()?,
        source_kv.dropped_partition_ids()?,
    )?;

    let Some(name) = dest.file_name() else {
        return Err(DbError::Storage(
            "layout migration destination has no name".into(),
        ));
    };
    let mut partial_name = name.to_os_string();
    partial_name.push(".layout-migration-partial");
    let partial = dest.with_file_name(partial_name);
    match create_private_staging_dir(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(DbError::Storage(format!(
                "an incomplete layout migration exists at {}; remove it and retry",
                partial.display()
            )));
        }
        Err(error) => return Err(error.into()),
    }
    let partial_guard = match OwnedDir::create(partial.clone()) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = fs::remove_dir(&partial);
            return Err(error);
        }
    };

    #[cfg(feature = "fault-injection")]
    let mut fault: PendingFault = armed;
    #[cfg(not(feature = "fault-injection"))]
    let mut fault: PendingFault = ();

    let result: Result<LayoutMigrationReport, DbError> = (|| {
        partial_guard.verify_owned()?;
        let built = build_staged_copy(
            source_snapshot.as_ref(),
            &source_live,
            &source_dropped,
            source_layout,
            target_layout,
            &partial,
            &partial_guard,
            &mut fault,
        );
        drop(source_snapshot);
        let closed = source_kv.close();
        let report = match built {
            Ok(report) => {
                closed?;
                report
            }
            Err(error) => {
                let _ = closed;
                return Err(error);
            }
        };
        partial_guard.verify_owned()?;
        verify_staged(&partial).map_err(|error| {
            DbError::Storage(format!(
                "layout migration verification failed before publication; source preserved and destination was not published: {error}"
            ))
        })?;
        partial_guard.verify_owned()?;
        let publish = publish_destination(dest, &dest_state, &partial, &partial_guard)?;
        Ok(LayoutMigrationReport {
            durability_uncertain: publish.durability_uncertain,
            ..report
        })
    })();

    match result {
        Ok(report) => {
            partial_guard.keep();
            drop(snapshot_guard);
            Ok(report)
        }
        Err(error) => {
            let cleanup = partial_guard.cleanup();
            drop(snapshot_guard);
            match cleanup {
                Ok(()) => Err(error),
                Err(cleanup_error) => Err(DbError::Storage(format!(
                    "{error}; additionally, staging cleanup failed and private staging evidence was left at {}: {cleanup_error}",
                    partial.display()
                ))),
            }
        }
    }
}

fn normalize_partitions(
    mut live: Vec<PartitionId>,
    mut dropped: Vec<PartitionId>,
) -> Result<(Vec<PartitionId>, Vec<PartitionId>), DbError> {
    live.sort_unstable();
    live.dedup();
    dropped.sort_unstable();
    dropped.dedup();
    if !live.contains(&0) {
        live.push(0);
        live.sort_unstable();
    }
    for partition in &dropped {
        if live.binary_search(partition).is_ok() {
            return Err(DbError::Storage(format!(
                "source store reports partition {partition} as both live and dropped"
            )));
        }
    }
    Ok((live, dropped))
}

struct MigrationCounts {
    keys: u64,
    bytes: u64,
    batches: u64,
}

#[allow(clippy::too_many_arguments)]
fn build_staged_copy(
    source_snapshot: &dyn KvSnapshot,
    source_live: &[PartitionId],
    source_dropped: &[PartitionId],
    source_layout: StorageLayout,
    target_layout: StorageLayout,
    staging: &Path,
    staging_guard: &OwnedDir,
    fault: &mut PendingFault,
) -> Result<LayoutMigrationReport, DbError> {
    staging_guard.verify_owned()?;
    let target = open_persistent_layout(staging, target_layout)?;
    let staged = (|| -> Result<MigrationCounts, DbError> {
        let mut counts =
            copy_logical_contents(source_snapshot, source_live, target.as_ref(), fault)?;
        counts.batches +=
            publish_missing_live_partitions(source_snapshot, source_live, target.as_ref())?;
        preserve_dropped_partitions(target.as_ref(), source_dropped)?;
        if let Some(action) = take_fault(fault, MigrationFaultPoint::CorruptStagedCopy) {
            match action {
                FaultAction::Error => {
                    corrupt_staged_copy(source_snapshot, source_live, target.as_ref())?;
                }
                FaultAction::ExitProcess => {
                    fire_fault(action, "injected exit before staged layout verification")?;
                }
            }
        }
        Ok(counts)
    })();
    let closed = target.close();
    let counts = match staged {
        Ok(counts) => {
            closed?;
            counts
        }
        Err(error) => {
            let _ = closed;
            return Err(error);
        }
    };
    drop(target);
    staging_guard.verify_owned()?;

    // Reopen the files just closed and verify the complete logical contents,
    // lifecycle tombstones and persisted layout marker before publication.
    let reopened = open_persistent_layout(staging, target_layout)?;
    let verification = (|| -> Result<(), DbError> {
        let dest_snapshot = reopened.snapshot()?;
        let dest_live = reopened.live_partition_ids()?;
        let dest_dropped = reopened.dropped_partition_ids()?;
        let (verified_keys, verified_bytes) = verify_logical_copy(
            source_snapshot,
            source_live,
            source_dropped,
            dest_snapshot.as_ref(),
            &dest_live,
            &dest_dropped,
        )?;
        if verified_keys != counts.keys || verified_bytes != counts.bytes {
            return Err(DbError::Storage(format!(
                "layout migration verification failed: copied {} keys/{} bytes but reopened copy holds {} keys/{} bytes",
                counts.keys, counts.bytes, verified_keys, verified_bytes
            )));
        }
        Ok(())
    })();
    let reopened_closed = reopened.close();
    match verification {
        Ok(()) => reopened_closed?,
        Err(error) => {
            let _ = reopened_closed;
            return Err(error);
        }
    }
    drop(reopened);

    Ok(LayoutMigrationReport {
        source_layout,
        target_layout,
        live_partitions: source_live.to_vec(),
        dropped_partitions: source_dropped.to_vec(),
        keys_copied: counts.keys,
        value_bytes: counts.bytes,
        batches: counts.batches,
        durability_uncertain: false,
    })
}

fn copy_logical_contents(
    source_snapshot: &dyn KvSnapshot,
    source_live: &[PartitionId],
    target: &dyn OrderedKv,
    fault: &mut PendingFault,
) -> Result<MigrationCounts, DbError> {
    for &partition in source_live {
        if partition != 0 {
            target.ensure_partition(partition)?;
        }
    }
    let mut counts = MigrationCounts {
        keys: 0,
        bytes: 0,
        batches: 0,
    };
    for &partition in source_live {
        copy_partition(source_snapshot, target, partition, &mut counts, fault)?;
    }
    Ok(counts)
}

fn copy_partition(
    source_snapshot: &dyn KvSnapshot,
    target: &dyn OrderedKv,
    partition: PartitionId,
    counts: &mut MigrationCounts,
    fault: &mut PendingFault,
) -> Result<(), DbError> {
    let mut ops: Vec<(Vec<u8>, WriteOp)> = Vec::new();
    let mut batch_bytes = 0usize;
    source_snapshot.for_each(partition, &mut |key, value| {
        if partition == 0 && is_storage_private_key(partition, key) {
            return Ok(());
        }
        if partition == 0 && key.first().copied() == Some(META_2PC_WAL) {
            return Err(DbError::Storage(
                "layout migration source carries an unresolved commit WAL record".into(),
            ));
        }
        let entry_bytes = key.len().saturating_add(value.len());
        if !ops.is_empty()
            && (ops.len() >= LAYOUT_MIGRATION_MAX_BATCH_KEYS
                || batch_bytes.saturating_add(entry_bytes) > LAYOUT_MIGRATION_MAX_BATCH_BYTES)
        {
            flush_copy_batch(target, partition, &mut ops, batch_bytes, counts, fault)?;
            batch_bytes = 0;
        }
        ops.push((key.to_vec(), WriteOp::Put(value.to_vec())));
        batch_bytes = batch_bytes.saturating_add(entry_bytes);
        if ops.len() >= LAYOUT_MIGRATION_MAX_BATCH_KEYS
            || batch_bytes >= LAYOUT_MIGRATION_MAX_BATCH_BYTES
        {
            flush_copy_batch(target, partition, &mut ops, batch_bytes, counts, fault)?;
            batch_bytes = 0;
        }
        Ok(())
    })?;
    if !ops.is_empty() {
        flush_copy_batch(target, partition, &mut ops, batch_bytes, counts, fault)?;
    }
    Ok(())
}

fn flush_copy_batch(
    target: &dyn OrderedKv,
    partition: PartitionId,
    ops: &mut Vec<(Vec<u8>, WriteOp)>,
    batch_bytes: usize,
    counts: &mut MigrationCounts,
    fault: &mut PendingFault,
) -> Result<(), DbError> {
    if ops.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(ops);
    let keys = batch.len() as u64;
    target.apply_batch(&[(partition, batch)])?;
    counts.keys += keys;
    counts.bytes += batch_bytes as u64;
    counts.batches += 1;
    if let Some(action) = take_fault(fault, MigrationFaultPoint::AfterFirstBatch) {
        fire_fault(action, "injected fault after first layout migration batch")?;
    }
    Ok(())
}

fn publish_missing_live_partitions(
    source_snapshot: &dyn KvSnapshot,
    source_live: &[PartitionId],
    target: &dyn OrderedKv,
) -> Result<u64, DbError> {
    let expected: BTreeSet<PartitionId> = source_live.iter().copied().collect();
    let observed: BTreeSet<PartitionId> = target.live_partition_ids()?.into_iter().collect();
    if let Some(unexpected) = observed
        .iter()
        .find(|partition| !expected.contains(partition))
    {
        return Err(DbError::Storage(format!(
            "layout migration staged unexpected live partition {unexpected}"
        )));
    }
    let mut extra_batches = 0u64;
    for &partition in source_live {
        if partition == 0 || observed.contains(&partition) {
            continue;
        }
        target.ensure_partition(partition)?;
        let mut sentinel = b"trixdb-layout-migration-live".to_vec();
        let base_len = sentinel.len();
        let mut counter = 0u64;
        while source_snapshot.get(partition, &sentinel)?.is_some() {
            sentinel.truncate(base_len);
            sentinel.extend_from_slice(&counter.to_be_bytes());
            counter += 1;
        }
        target.apply_batch(&[(partition, vec![(sentinel.clone(), WriteOp::Put(vec![1]))])])?;
        extra_batches += 1;
        target.apply_batch(&[(partition, vec![(sentinel, WriteOp::Delete)])])?;
        extra_batches += 1;
    }
    Ok(extra_batches)
}

fn preserve_dropped_partitions(
    target: &dyn OrderedKv,
    source_dropped: &[PartitionId],
) -> Result<(), DbError> {
    let target_live: BTreeSet<PartitionId> = target.live_partition_ids()?.into_iter().collect();
    for &partition in source_dropped {
        if partition == 0 {
            return Err(DbError::Storage(
                "source store reports metadata partition zero as dropped".into(),
            ));
        }
        if target_live.contains(&partition) {
            return Err(DbError::Storage(format!(
                "layout migration cannot drop live destination partition {partition}"
            )));
        }
        target.ensure_partition(partition)?;
        target.mark_partition_dropped(partition)?;
    }
    Ok(())
}

fn corrupt_staged_copy(
    source_snapshot: &dyn KvSnapshot,
    source_live: &[PartitionId],
    target: &dyn OrderedKv,
) -> Result<(), DbError> {
    let mut first: Option<(PartitionId, Vec<u8>, Vec<u8>)> = None;
    for &partition in source_live {
        if first.is_some() {
            break;
        }
        source_snapshot.for_each(partition, &mut |key, value| {
            if first.is_some() {
                return Ok(());
            }
            if partition == 0 && is_storage_private_key(partition, key) {
                return Ok(());
            }
            if partition == 0 && key.first().copied() == Some(META_2PC_WAL) {
                return Ok(());
            }
            first = Some((partition, key.to_vec(), value.to_vec()));
            Ok(())
        })?;
    }
    let Some((partition, key, mut value)) = first else {
        return Err(DbError::Storage(
            "cannot inject a staged value corruption into an empty source".into(),
        ));
    };
    value.push(0xff);
    target.apply_batch(&[(partition, vec![(key, WriteOp::Put(value))])])
}

fn verify_logical_copy(
    source_snapshot: &dyn KvSnapshot,
    source_live: &[PartitionId],
    source_dropped: &[PartitionId],
    dest_snapshot: &dyn KvSnapshot,
    dest_live: &[PartitionId],
    dest_dropped: &[PartitionId],
) -> Result<(u64, u64), DbError> {
    if source_live != dest_live {
        return Err(DbError::Storage(format!(
            "layout migration verification failed: live partitions differ: source {source_live:?}, copy {dest_live:?}"
        )));
    }
    if source_dropped != dest_dropped {
        return Err(DbError::Storage(format!(
            "layout migration verification failed: dropped partitions differ: source {source_dropped:?}, copy {dest_dropped:?}"
        )));
    }
    let mut total_keys = 0u64;
    let mut total_bytes = 0u64;
    for &partition in source_live {
        let mut source_keys = 0u64;
        let mut source_bytes = 0u64;
        let mut previous: Option<Vec<u8>> = None;
        source_snapshot.for_each(partition, &mut |key, value| {
            if partition == 0 && is_storage_private_key(partition, key) {
                return Ok(());
            }
            if partition == 0 && key.first().copied() == Some(META_2PC_WAL) {
                return Err(DbError::Storage(
                    "layout migration verification found an unresolved commit WAL record".into(),
                ));
            }
            if let Some(previous) = &previous
                && key <= previous.as_slice()
            {
                return Err(DbError::Storage(format!(
                    "layout migration verification failed: source partition {partition} keys are not strictly ordered"
                )));
            }
            previous = Some(key.to_vec());
            let Some(copied) = dest_snapshot.get(partition, key)? else {
                return Err(DbError::Storage(format!(
                    "layout migration verification failed: partition {partition} key is missing from the copy"
                )));
            };
            if copied != value {
                return Err(DbError::Storage(format!(
                    "layout migration verification failed: partition {partition} value differs in the copy"
                )));
            }
            source_keys += 1;
            source_bytes += key.len() as u64 + value.len() as u64;
            Ok(())
        })?;

        let mut dest_keys = 0u64;
        let mut dest_bytes = 0u64;
        let mut previous: Option<Vec<u8>> = None;
        dest_snapshot.for_each(partition, &mut |key, value| {
            if partition == 0 && is_storage_private_key(partition, key) {
                return Ok(());
            }
            if partition == 0 && key.first().copied() == Some(META_2PC_WAL) {
                return Err(DbError::Storage(
                    "layout migration verification failed: copy partition zero carries a commit WAL record"
                        .into(),
                ));
            }
            if let Some(previous) = &previous
                && key <= previous.as_slice()
            {
                return Err(DbError::Storage(format!(
                    "layout migration verification failed: copy partition {partition} keys are not strictly ordered"
                )));
            }
            previous = Some(key.to_vec());
            dest_keys += 1;
            dest_bytes += key.len() as u64 + value.len() as u64;
            Ok(())
        })?;
        if dest_keys != source_keys || dest_bytes != source_bytes {
            return Err(DbError::Storage(format!(
                "layout migration verification failed: partition {partition} holds {dest_keys} keys/{dest_bytes} bytes in the copy, source has {source_keys} keys/{source_bytes} bytes"
            )));
        }
        total_keys += source_keys;
        total_bytes += source_bytes;
    }
    for &partition in dest_dropped {
        for (snapshot, label) in [(source_snapshot, "source"), (dest_snapshot, "copy")] {
            let mut count = 0u64;
            snapshot.for_each(partition, &mut |_, _| {
                count += 1;
                Ok(())
            })?;
            if count != 0 {
                return Err(DbError::Storage(format!(
                    "layout migration verification failed: dropped partition {partition} holds {count} keys in the {label}"
                )));
            }
        }
    }
    Ok((total_keys, total_bytes))
}

// ---------------------------------------------------------------------------
// Read-only source snapshot and safe destination publication
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentDigest {
    len: u64,
    hash_a: u64,
    hash_b: u64,
}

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

#[derive(Debug, PartialEq, Eq)]
struct EntryMeta {
    rel: PathBuf,
    is_dir: bool,
    len: u64,
    digest: Option<ContentDigest>,
}

fn collect_entries(root: &Path, dir: &Path, out: &mut Vec<EntryMeta>) -> Result<(), DbError> {
    let mut children: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let path = child.path();
        let metadata = fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(DbError::Storage(format!(
                "layout migration store contains a symbolic link: {}",
                path.display()
            )));
        }
        if !file_type.is_dir() && !file_type.is_file() {
            return Err(DbError::Storage(format!(
                "layout migration store contains an unsupported file type: {}",
                path.display()
            )));
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| DbError::Storage("layout migration entry escaped its root".into()))?
            .to_path_buf();
        if file_type.is_dir() {
            out.push(EntryMeta {
                rel: rel.clone(),
                is_dir: true,
                len: 0,
                digest: None,
            });
            collect_entries(root, &path, out)?;
        } else {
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

fn source_entries(source: &Path) -> Result<Vec<EntryMeta>, DbError> {
    let metadata = fs::symlink_metadata(source)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(DbError::Storage(format!(
            "layout migration source {} is not a directory",
            source.display()
        )));
    }
    let mut entries = Vec::new();
    collect_entries(source, source, &mut entries)?;
    entries.sort_by(|left, right| left.rel.cmp(&right.rel));
    Ok(entries)
}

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
        "could not allocate a fresh layout migration staging directory".into(),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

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

struct OwnedDir {
    path: PathBuf,
    identity: DirIdentity,
    remove_on_drop: bool,
}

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
                "owned staging directory {} was replaced; refusing to publish or clean up a foreign path",
                self.path.display()
            )));
        }
        Ok(())
    }

    /// Explicitly clean only the still-owned private staging area, returning
    /// errors instead of silently deleting anything else.
    fn cleanup(mut self) -> Result<(), DbError> {
        self.remove_on_drop = false;
        self.verify_owned()?;
        remove_owned_store_tree(&self.path)?;
        if self.identity.matches(&self.path) {
            fs::remove_dir(&self.path)?;
        }
        Ok(())
    }

    fn keep(mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for OwnedDir {
    fn drop(&mut self) {
        if self.remove_on_drop && self.identity.matches(&self.path) {
            let _ = remove_owned_store_tree(&self.path);
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn is_layout_store_entry_name(name: &str) -> bool {
    if name == "single.redb" || name == "meta.redb" || name == "chunks" {
        return true;
    }
    if let Some(hex) = name
        .strip_prefix("group-")
        .and_then(|rest| rest.strip_suffix(".redb"))
    {
        return hex.len() == 16 && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    false
}

fn is_layout_partition_name(name: &str) -> bool {
    name.strip_prefix("part_")
        .and_then(|rest| rest.strip_suffix(".redb"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Remove only store files/directories that our own staging copy creates.
/// Unknown entries are left untouched and reported as a cleanup error so no
/// third-party path can ever be removed by name.
fn remove_owned_store_tree(dir: &Path) -> Result<(), DbError> {
    let mut unknown = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            unknown.push(entry.path());
            continue;
        };
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            unknown.push(path);
            continue;
        }
        if name == "chunks" && metadata.is_dir() {
            for child in fs::read_dir(&path)? {
                let child = child?;
                let child_name = child.file_name();
                let Some(child_name) = child_name.to_str() else {
                    unknown.push(child.path());
                    continue;
                };
                let child_path = child.path();
                let child_meta = fs::symlink_metadata(&child_path)?;
                if child_meta.file_type().is_symlink()
                    || !child_meta.is_file()
                    || !is_layout_partition_name(child_name)
                {
                    unknown.push(child_path);
                    continue;
                }
                fs::remove_file(&child_path)?;
            }
            if fs::read_dir(&path)?.next().is_some() {
                unknown.push(path);
            } else {
                fs::remove_dir(&path)?;
            }
            continue;
        }
        if metadata.is_file() && is_layout_store_entry_name(name) {
            fs::remove_file(&path)?;
        } else {
            unknown.push(path);
        }
    }
    if let Some(path) = unknown.first() {
        return Err(DbError::Storage(format!(
            "staging area contains a foreign or unexpected entry {}; refusing to remove it",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    windows_private::restrict_dir(path)
}

#[cfg(not(any(unix, windows)))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn create_private_staging_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_staging_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)?;
    windows_private::restrict_dir(path)
}

#[cfg(not(any(unix, windows)))]
fn create_private_staging_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    windows_private::restrict_file(path)?;
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(windows)]
mod windows_private {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            revision: u32,
            sd: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(
            filename: *const u16,
            security_information: u32,
            security_descriptor: *const c_void,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;

    fn apply(path: &Path, sddl_text: &str) -> io::Result<()> {
        let sddl: Vec<u16> = sddl_text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        let mut size = 0u32;
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                &mut size,
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let applied =
            unsafe { SetFileSecurityW(wide.as_ptr(), DACL_SECURITY_INFORMATION, descriptor) };
        unsafe {
            LocalFree(descriptor);
        }
        if applied == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn restrict_dir(path: &Path) -> io::Result<()> {
        apply(path, "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
    }

    pub(super) fn restrict_file(path: &Path) -> io::Result<()> {
        apply(path, "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)")
    }
}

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

/// Copy the complete source directory into a fresh isolated quarantine
/// directory after pinning its file list, metadata and content digests. The
/// source is only ever read; same-size replacements or metadata changes during
/// the copy are detected by digest/directory comparison and refused.
fn snapshot_source(source: &Path, label: &str) -> Result<(OwnedDir, PathBuf), DbError> {
    snapshot_source_with_hook(source, label, || {})
}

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
                    "layout migration source {} changed while it was being snapshotted (entry {}); stop writers and retry",
                    source.display(),
                    entry.rel.display()
                )));
            }
        }
    }
    after_copy();
    let after = source_entries(source)?;
    if after != entries {
        return Err(DbError::Storage(format!(
            "layout migration source {} changed while it was being snapshotted; stop writers and retry",
            source.display()
        )));
    }
    let snapshot = guard.path.clone();
    Ok((guard, snapshot))
}

fn canonicalize_path(path: &Path) -> Result<PathBuf, DbError> {
    fs::canonicalize(path).map_err(|error| {
        DbError::Storage(format!(
            "cannot resolve layout migration path {}: {error}",
            path.display()
        ))
    })
}

fn canonicalize_future_path(path: &Path) -> Result<PathBuf, DbError> {
    match fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let Some(name) = path.file_name() else {
                return Err(DbError::Storage(
                    "layout migration destination has no name".into(),
                ));
            };
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let parent = canonicalize_path(parent)?;
            Ok(parent.join(name))
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone)]
struct DestinationState {
    existed_empty: bool,
    identity: Option<DirIdentity>,
}

/// Validate a destination directory and report whether an empty directory
/// already occupies it. Aliases of the source, symlinks, non-directories and
/// nonempty directories are rejected.
fn validate_destination(source: &Path, dest: &Path) -> Result<DestinationState, DbError> {
    let source_canon = canonicalize_path(source)?;
    let identity = match fs::symlink_metadata(dest) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} is a symbolic link",
                    dest.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} is not a directory",
                    dest.display()
                )));
            }
            if fs::read_dir(dest)?.next().is_some() {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} is not empty; refusing to overwrite",
                    dest.display()
                )));
            }
            Some(DirIdentity::of(dest)?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let dest_canon = canonicalize_future_path(dest)?;
    if dest_canon == source_canon
        || dest_canon.starts_with(&source_canon)
        || source_canon.starts_with(&dest_canon)
    {
        return Err(DbError::Storage(format!(
            "layout migration destination {} aliases or contains the source {}",
            dest.display(),
            source.display()
        )));
    }
    if let Some(name) = dest.file_name() {
        let mut partial_name = name.to_os_string();
        partial_name.push(".layout-migration-partial");
        let partial = dest.with_file_name(partial_name);
        let partial_canon = canonicalize_future_path(&partial)?;
        if partial_canon == source_canon
            || partial_canon == dest_canon
            || partial_canon.starts_with(&source_canon)
        {
            return Err(DbError::Storage(format!(
                "layout migration staging path {} aliases the source or destination",
                partial.display()
            )));
        }
    }
    Ok(DestinationState {
        existed_empty: identity.is_some(),
        identity,
    })
}

struct PublishOutcome {
    durability_uncertain: bool,
}

fn sync_staged_tree(dir: &Path) -> Result<(), DbError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(DbError::Storage(format!(
                "staged store contains a symbolic link: {}",
                path.display()
            )));
        }
        if metadata.is_dir() {
            sync_staged_tree(&path)?;
        } else if metadata.is_file() {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(storage_error)?;
            file.sync_all().map_err(storage_error)?;
        } else {
            return Err(DbError::Storage(format!(
                "staged store contains an unsupported entry: {}",
                path.display()
            )));
        }
    }
    #[cfg(unix)]
    {
        let file = File::open(dir).map_err(storage_error)?;
        file.sync_all().map_err(storage_error)?;
    }
    Ok(())
}

fn sync_parent_dir(path: &Path) -> Result<(), DbError> {
    #[cfg(unix)]
    {
        let file = File::open(path).map_err(storage_error)?;
        file.sync_all().map_err(storage_error)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn publish_destination(
    dest: &Path,
    state: &DestinationState,
    partial: &Path,
    guard: &OwnedDir,
) -> Result<PublishOutcome, DbError> {
    guard.verify_owned()?;
    sync_staged_tree(partial)?;
    guard.verify_owned()?;
    match fs::symlink_metadata(dest) {
        Ok(metadata) => {
            if !state.existed_empty {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} became occupied during migration; refusing to overwrite it",
                    dest.display()
                )));
            }
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} changed during migration",
                    dest.display()
                )));
            }
            if state.identity.as_ref() != Some(&DirIdentity::of(dest)?) {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} was replaced during migration; refusing to remove it",
                    dest.display()
                )));
            }
            if fs::read_dir(dest)?.next().is_some() {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} became non-empty during migration",
                    dest.display()
                )));
            }
            fs::remove_dir(dest)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if state.existed_empty {
                return Err(DbError::Storage(format!(
                    "layout migration destination {} disappeared during migration",
                    dest.display()
                )));
            }
        }
        Err(error) => return Err(error.into()),
    }
    fs::rename(partial, dest)?;
    let durability_uncertain = match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => sync_parent_dir(parent).is_err(),
        _ => false,
    };
    if durability_uncertain {
        tracing::warn!(
            destination = %dest.display(),
            "layout migration destination was published but the parent directory sync failed; durability is uncertain"
        );
    }
    Ok(PublishOutcome {
        durability_uncertain,
    })
}

// ---------------------------------------------------------------------------
// Source shape and marker validation
// ---------------------------------------------------------------------------

fn require_regular_file(path: &Path, label: &str) -> Result<(), DbError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DbError::Storage(format!(
            "layout migration {label} {} is missing or unreadable: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DbError::Storage(format!(
            "layout migration {label} {} is not a regular file",
            path.display()
        )));
    }
    Ok(())
}

fn require_directory(path: &Path, label: &str) -> Result<(), DbError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DbError::Storage(format!(
            "layout migration {label} {} is missing or unreadable: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DbError::Storage(format!(
            "layout migration {label} {} is not a directory",
            path.display()
        )));
    }
    Ok(())
}

/// Validate the physical directory shape of an explicit persistent layout
/// before any file is opened. Anything outside the declared layout is refused
/// as ambiguous rather than guessed.
fn validate_store_shape(root: &Path, layout: StorageLayout) -> Result<(), DbError> {
    let metadata = fs::symlink_metadata(root).map_err(storage_error)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DbError::Storage(format!(
            "layout migration store root {} is not a directory",
            root.display()
        )));
    }
    match layout {
        StorageLayout::FilePerPartition => {
            let mut saw_meta = false;
            let mut saw_chunks = false;
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    return Err(DbError::Storage(format!(
                        "layout migration source contains a non-UTF-8 entry in {}",
                        root.display()
                    )));
                };
                match name {
                    "meta.redb" => {
                        require_regular_file(&entry.path(), "file-per-partition meta file")?;
                        saw_meta = true;
                    }
                    "chunks" => {
                        require_directory(&entry.path(), "file-per-partition chunks directory")?;
                        saw_chunks = true;
                    }
                    other => {
                        return Err(DbError::Storage(format!(
                            "layout migration source {} contains unexpected entry {other:?} for file-per-partition layout",
                            root.display()
                        )));
                    }
                }
            }
            if !saw_meta {
                return Err(DbError::Storage(format!(
                    "layout migration source {} is missing meta.redb for file-per-partition layout",
                    root.display()
                )));
            }
            if !saw_chunks {
                return Err(DbError::Storage(format!(
                    "layout migration source {} is missing chunks directory for file-per-partition layout",
                    root.display()
                )));
            }
            for entry in fs::read_dir(root.join("chunks"))? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    return Err(DbError::Storage(format!(
                        "layout migration source chunks directory in {} contains a non-UTF-8 entry",
                        root.display()
                    )));
                };
                let valid = name
                    .strip_prefix("part_")
                    .and_then(|rest| rest.strip_suffix(".redb"))
                    .is_some_and(|id| id.parse::<PartitionId>().is_ok());
                if !valid {
                    return Err(DbError::Storage(format!(
                        "layout migration source chunks directory in {} contains unexpected entry {name:?}",
                        root.display()
                    )));
                }
                require_regular_file(&entry.path(), "file-per-partition data file")?;
            }
        }
        StorageLayout::SingleFile => {
            let mut saw_single = false;
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    return Err(DbError::Storage(format!(
                        "layout migration source contains a non-UTF-8 entry in {}",
                        root.display()
                    )));
                };
                if name != "single.redb" {
                    return Err(DbError::Storage(format!(
                        "layout migration source {} contains unexpected entry {name:?} for single-file layout",
                        root.display()
                    )));
                }
                require_regular_file(&entry.path(), "single-file store file")?;
                saw_single = true;
            }
            if !saw_single {
                return Err(DbError::Storage(format!(
                    "layout migration source {} is missing single.redb for single-file layout",
                    root.display()
                )));
            }
        }
        #[cfg(feature = "grouped-layouts")]
        StorageLayout::Grouped4 | StorageLayout::Grouped16 | StorageLayout::Grouped64 => {
            let divider = match layout {
                StorageLayout::Grouped4 => 4u64,
                StorageLayout::Grouped16 => 16u64,
                StorageLayout::Grouped64 => 64u64,
                _ => unreachable!("grouped layout arm"),
            };
            let max_group = u64::MAX / divider;
            let mut saw_zero = false;
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    return Err(DbError::Storage(format!(
                        "layout migration source contains a non-UTF-8 entry in {}",
                        root.display()
                    )));
                };
                let Some(hex) = name
                    .strip_prefix("group-")
                    .and_then(|rest| rest.strip_suffix(".redb"))
                    .filter(|hex| hex.len() == 16)
                else {
                    return Err(DbError::Storage(format!(
                        "layout migration source {} contains unexpected entry {name:?} for {layout:?}",
                        root.display()
                    )));
                };
                let group = u64::from_str_radix(hex, 16).map_err(|_| {
                    DbError::Storage(format!(
                        "layout migration source {} contains malformed grouped file name {name:?}",
                        root.display()
                    ))
                })?;
                if group > max_group {
                    return Err(DbError::Storage(format!(
                        "layout migration source {} contains out-of-range group file {name:?}",
                        root.display()
                    )));
                }
                require_regular_file(&entry.path(), "grouped layout store file")?;
                if group == 0 {
                    saw_zero = true;
                }
            }
            if !saw_zero {
                return Err(DbError::Storage(format!(
                    "layout migration source {} is missing group 0 file for {layout:?}",
                    root.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::time::SystemTime;

    #[test]
    fn snapshot_refuses_same_size_source_replacement_with_preserved_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let kv = RedbKv::open(&source).unwrap();
        kv.ensure_partition(1).unwrap();
        kv.apply_batch(&[(
            1,
            vec![(b"row".to_vec(), WriteOp::Put(b"payload".to_vec()))],
        )])
        .unwrap();
        kv.close().unwrap();
        let target = source.join("chunks").join("part_1.redb");
        let metadata = fs::metadata(&target).unwrap();
        let modified: SystemTime = metadata.modified().unwrap();
        let error = snapshot_source_with_hook(&source, "trixdb-test-layout-snapshot", || {
            let mut bytes = fs::read(&target).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 0x5a;
            fs::write(&target, &bytes).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&target).unwrap();
            file.set_times(FileTimes::new().set_modified(modified))
                .unwrap();
        })
        .err()
        .expect("same-size source replacement must be refused");
        assert!(
            error
                .to_string()
                .contains("changed while it was being snapshotted"),
            "{error}"
        );
    }

    #[test]
    fn verification_detects_same_count_corruption_and_membership_changes() {
        let source = super::super::kv::InMemoryKv::new();
        source.ensure_partition(1).unwrap();
        source
            .apply_batch(&[
                (0, vec![(b"meta-a".to_vec(), WriteOp::Put(b"M".to_vec()))]),
                (
                    1,
                    vec![
                        (b"row-a".to_vec(), WriteOp::Put(b"A".to_vec())),
                        (b"row-b".to_vec(), WriteOp::Put(b"B".to_vec())),
                    ],
                ),
            ])
            .unwrap();
        let source_snapshot = source.snapshot().unwrap();

        let dest = super::super::kv::InMemoryKv::new();
        dest.ensure_partition(1).unwrap();
        dest.apply_batch(&[
            (0, vec![(b"meta-a".to_vec(), WriteOp::Put(b"M".to_vec()))]),
            (
                1,
                vec![
                    (b"row-a".to_vec(), WriteOp::Put(b"A".to_vec())),
                    (b"row-b".to_vec(), WriteOp::Put(b"B".to_vec())),
                ],
            ),
        ])
        .unwrap();
        let live = vec![0, 1];
        assert_eq!(
            verify_logical_copy(
                source_snapshot.as_ref(),
                &live,
                &[],
                dest.snapshot().unwrap().as_ref(),
                &live,
                &[],
            )
            .unwrap(),
            (3, 19)
        );

        // Same key and value counts but one derived value differs.
        dest.apply_batch(&[(1, vec![(b"row-b".to_vec(), WriteOp::Put(b"C".to_vec()))])])
            .unwrap();
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &live,
            &[],
            dest.snapshot().unwrap().as_ref(),
            &live,
            &[],
        )
        .unwrap_err();
        assert!(error.to_string().contains("value differs"), "{error}");

        // Replace a key with a same-count unrelated key.
        dest.apply_batch(&[(
            1,
            vec![
                (b"row-b".to_vec(), WriteOp::Delete),
                (b"row-c".to_vec(), WriteOp::Put(b"B".to_vec())),
            ],
        )])
        .unwrap();
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &live,
            &[],
            dest.snapshot().unwrap().as_ref(),
            &live,
            &[],
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("missing from the copy"),
            "{error}"
        );

        // Extra destination keys fail the exact logical key/byte count.
        dest.apply_batch(&[(
            1,
            vec![
                (b"row-c".to_vec(), WriteOp::Delete),
                (b"row-b".to_vec(), WriteOp::Put(b"B".to_vec())),
                (b"row-extra".to_vec(), WriteOp::Put(b"X".to_vec())),
            ],
        )])
        .unwrap();
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &live,
            &[],
            dest.snapshot().unwrap().as_ref(),
            &live,
            &[],
        )
        .unwrap_err();
        assert!(error.to_string().contains("holds 3 keys"), "{error}");

        // Partition lifecycle mismatches fail before content checks.
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &[0, 1],
            &[],
            dest.snapshot().unwrap().as_ref(),
            &[0],
            &[],
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("live partitions differ"),
            "{error}"
        );

        // Partition lifecycle mismatches are detected.
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &[0, 1],
            &[],
            dest.snapshot().unwrap().as_ref(),
            &[0, 1],
            &[1],
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("dropped partitions differ"),
            "{error}"
        );
        let error = verify_logical_copy(
            source_snapshot.as_ref(),
            &[0, 1],
            &[1],
            dest.snapshot().unwrap().as_ref(),
            &[0, 1],
            &[1],
        )
        .unwrap_err();
        assert!(error.to_string().contains("holds 3 keys"), "{error}");
    }
}
