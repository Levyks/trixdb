//! Opt-in private spill files: checked row records, byte/file quotas and
//! ownership-based cleanup.
//!
//! A [`SpillScope`] owns one private directory under the configured spill
//! root and shares that query's quotas across operators. Every [`SpillFile`]
//! removes itself on drop (and releases its quota), while the scope removes the
//! private directory when the last operator holding it is dropped. I/O,
//! permission, quota and unavailable-directory failures surface as
//! `DbError::ResourceExceeded`; corrupted or truncated records surface as
//! `DbError::Storage`.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use trixdb_core::{DbError, Row};

/// How one spill-enabled statement uses private files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillPolicy {
    /// Root directory under which each statement creates a private directory.
    pub directory: PathBuf,
    /// Maximum bytes in one run file, including record framing.
    pub max_file_bytes: u64,
    /// Maximum bytes across all live spill files of one statement.
    pub max_total_bytes: u64,
    /// Maximum live spill files of one statement.
    pub max_files: usize,
    /// Maximum runs merged at once (bounded fan-in).
    pub merge_fan_in: usize,
}

impl SpillPolicy {
    /// Defaults: 64 MiB per run, 1 GiB per statement, 256 live files and
    /// fan-in 16, rooted at `directory`.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            max_file_bytes: 64 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
            max_files: 256,
            merge_fan_in: 16,
        }
    }

    /// Reject policies that cannot make progress.
    pub fn validate(&self) -> Result<(), String> {
        if self.directory.as_os_str().is_empty() {
            return Err("spill directory must not be empty".into());
        }
        if self.max_file_bytes == 0 {
            return Err("spill max_file_bytes must be nonzero".into());
        }
        if self.max_total_bytes == 0 {
            return Err("spill max_total_bytes must be nonzero".into());
        }
        if self.max_files == 0 {
            return Err("spill max_files must be nonzero".into());
        }
        if self.merge_fan_in < 2 {
            return Err("spill merge_fan_in must be at least 2".into());
        }
        Ok(())
    }
}

/// Shared query/statement spill ownership and quotas.
pub struct SpillScope {
    policy: SpillPolicy,
    root: Mutex<Option<PathBuf>>,
    next_id: AtomicU64,
    files: AtomicUsize,
    bytes: AtomicU64,
}

impl SpillScope {
    pub fn new(policy: SpillPolicy) -> Self {
        Self {
            policy,
            root: Mutex::new(None),
            next_id: AtomicU64::new(0),
            files: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
        }
    }

    pub fn policy(&self) -> &SpillPolicy {
        &self.policy
    }

    fn ensure_root(&self) -> Result<PathBuf, DbError> {
        let mut guard = self.root.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(path) = guard.as_ref() {
            return Ok(path.clone());
        }
        std::fs::create_dir_all(&self.policy.directory).map_err(|error| {
            DbError::ResourceExceeded(format!(
                "spill directory {} is unavailable: {error}",
                self.policy.directory.display()
            ))
        })?;
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let candidate = self
                .policy
                .directory
                .join(format!("trixdb-spill-{}-{id}", std::process::id()));
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    *guard = Some(candidate.clone());
                    return Ok(candidate);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(DbError::ResourceExceeded(format!(
                        "spill directory {} cannot be created: {error}",
                        self.policy.directory.display()
                    )));
                }
            }
        }
    }

    fn create_file(self: &Arc<Self>) -> Result<(SpillFile, File), DbError> {
        let directory = self.ensure_root()?;
        let previous = self.files.fetch_add(1, Ordering::AcqRel);
        if previous >= self.policy.max_files {
            self.files.fetch_sub(1, Ordering::AcqRel);
            return Err(DbError::ResourceExceeded(format!(
                "spill file quota of {} files exceeded",
                self.policy.max_files
            )));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!("run-{id:08}.spill"));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => Ok((
                SpillFile {
                    path,
                    scope: Arc::clone(self),
                    bytes: 0,
                },
                file,
            )),
            Err(error) => {
                self.files.fetch_sub(1, Ordering::AcqRel);
                Err(DbError::ResourceExceeded(format!(
                    "spill file cannot be created: {error}"
                )))
            }
        }
    }

    fn reserve_bytes(&self, amount: u64) -> Result<(), DbError> {
        let mut current = self.bytes.load(Ordering::Acquire);
        loop {
            let next = current
                .checked_add(amount)
                .ok_or_else(|| DbError::ResourceExceeded("spill byte quota overflow".into()))?;
            if next > self.policy.max_total_bytes {
                return Err(DbError::ResourceExceeded(format!(
                    "spill byte quota of {} bytes exceeded",
                    self.policy.max_total_bytes
                )));
            }
            match self.bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(observed) => current = observed,
            }
        }
    }

    fn release_bytes(&self, amount: u64) {
        let _ = self
            .bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(amount))
            });
    }

    fn release_file(&self, bytes: u64) {
        self.release_bytes(bytes);
        self.files.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for SpillScope {
    fn drop(&mut self) {
        let mut guard = self.root.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(path) = guard.take() {
            // Best effort: the private directory is ours and disappears with
            // the scope even if an earlier cleanup failed.
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// One live private spill file. Dropping it removes the file and releases its
/// quota. Writers/readers hold the owning `File`/`BufReader` and close it
/// before this value is dropped.
pub struct SpillFile {
    path: PathBuf,
    scope: Arc<SpillScope>,
    bytes: u64,
}

impl SpillFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl std::fmt::Debug for SpillFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpillFile")
            .field("path", &self.path)
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        self.scope.release_file(self.bytes);
    }
}

const RECORD_HEADER: u64 = 4 + 8;

fn row_checksum(bytes: &[u8]) -> u64 {
    // FNV-1a 64: fast, deterministic integrity check for local spill records.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn encode_row(row: &Row) -> Result<Vec<u8>, DbError> {
    postcard::to_allocvec(row)
        .map_err(|error| DbError::ResourceExceeded(format!("spill row encode failed: {error}")))
}

/// Encoded record size (framing plus postcard row payload).
pub(crate) fn encoded_record_size(row: &Row) -> Result<u64, DbError> {
    let payload = encode_row(row)?;
    let length = u32::try_from(payload.len()).map_err(|_| {
        DbError::ResourceExceeded("spill record exceeds the 4 GiB framing limit".into())
    })?;
    Ok(RECORD_HEADER + u64::from(length))
}

fn corrupt(reason: impl Into<String>) -> DbError {
    DbError::Storage(format!("spill run corrupt: {}", reason.into()))
}

/// Sequential writer for one checked run file.
pub struct SpillWriter {
    writer: Option<BufWriter<File>>,
    owned: Option<SpillFile>,
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        // Close the OS handle before `owned` is dropped: Windows refuses to
        // delete an open file, and ownership cleanup must not depend on OS.
        self.writer.take();
    }
}

impl SpillWriter {
    pub fn create(scope: &Arc<SpillScope>) -> Result<Self, DbError> {
        let (owned, file) = scope.create_file()?;
        Ok(Self {
            writer: Some(BufWriter::new(file)),
            owned: Some(owned),
        })
    }

    pub fn bytes(&self) -> u64 {
        self.owned.as_ref().map_or(0, |owned| owned.bytes)
    }

    pub fn write_row(&mut self, row: &Row) -> Result<(), DbError> {
        let payload = encode_row(row)?;
        let length = u32::try_from(payload.len()).map_err(|_| {
            DbError::ResourceExceeded("spill record exceeds the 4 GiB framing limit".into())
        })?;
        let record_bytes = RECORD_HEADER + u64::from(length);
        let owned = self.owned.as_ref().expect("spill writer still owns file");
        let policy = owned.scope.policy();
        if owned.bytes.saturating_add(record_bytes) > policy.max_file_bytes {
            return Err(DbError::ResourceExceeded(format!(
                "spill file quota of {} bytes exceeded",
                policy.max_file_bytes
            )));
        }
        owned.scope.reserve_bytes(record_bytes)?;
        let checksum = row_checksum(&payload);
        let result = self
            .writer
            .as_mut()
            .expect("spill writer open")
            .write_all(&length.to_le_bytes())
            .and_then(|()| {
                self.writer
                    .as_mut()
                    .expect("spill writer open")
                    .write_all(&checksum.to_le_bytes())
            })
            .and_then(|()| {
                self.writer
                    .as_mut()
                    .expect("spill writer open")
                    .write_all(&payload)
            });
        if let Err(error) = result {
            owned.scope.release_bytes(record_bytes);
            return Err(DbError::ResourceExceeded(format!(
                "spill write failed: {error}"
            )));
        }
        self.owned.as_mut().expect("spill writer owns file").bytes += record_bytes;
        Ok(())
    }

    /// Flush and close the file, returning its owned handle for reading.
    pub fn finish(mut self) -> Result<SpillFile, DbError> {
        if let Some(mut writer) = self.writer.take() {
            let flushed = writer.flush();
            drop(writer);
            if let Err(error) = flushed {
                return Err(DbError::ResourceExceeded(format!(
                    "spill flush failed: {error}"
                )));
            }
        }
        Ok(self.owned.take().expect("spill writer owns file"))
    }
}

/// Sequential reader that verifies framing, checksum, row width and exact
/// file length. Borrows its file handle from an owner; use [`SpillFileReader`]
/// for repeated scans of another owner's files.
pub struct SpillReader {
    reader: Option<SpillFileReader>,
    _owned: SpillFile,
}

impl Drop for SpillReader {
    fn drop(&mut self) {
        self.reader.take();
    }
}

impl SpillReader {
    pub fn open(file: SpillFile, width: usize) -> Result<Self, DbError> {
        let reader = SpillFileReader::open(&file, width)?;
        Ok(Self {
            reader: Some(reader),
            _owned: file,
        })
    }

    pub fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        self.reader.as_mut().expect("spill reader open").next_row()
    }
}

/// Non-owning checked reader for a [`SpillFile`] kept alive by its owner.
pub(crate) struct SpillFileReader {
    reader: BufReader<File>,
    width: usize,
    expected_bytes: u64,
    consumed: u64,
    done: bool,
}

impl SpillFileReader {
    pub(crate) fn open(file: &SpillFile, width: usize) -> Result<Self, DbError> {
        Self::open_path(file.path(), file.bytes(), width)
    }

    pub(crate) fn open_path(
        path: &std::path::Path,
        expected_bytes: u64,
        width: usize,
    ) -> Result<Self, DbError> {
        let handle = File::open(path)
            .map_err(|error| DbError::ResourceExceeded(format!("spill read failed: {error}")))?;
        let actual = handle
            .metadata()
            .map_err(|error| DbError::ResourceExceeded(format!("spill metadata failed: {error}")))?
            .len();
        if actual != expected_bytes {
            return Err(corrupt(format!(
                "file length {actual} does not match recorded {expected_bytes} bytes"
            )));
        }
        Ok(Self {
            reader: BufReader::new(handle),
            width,
            expected_bytes,
            consumed: 0,
            done: false,
        })
    }

    pub(crate) fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if self.done {
            return Ok(None);
        }
        let mut header = [0u8; 12];
        match self.reader.read(&mut header[..1]) {
            Ok(0) => {
                if self.consumed != self.expected_bytes {
                    return Err(corrupt(format!(
                        "truncated file: consumed {} of {} bytes",
                        self.consumed, self.expected_bytes
                    )));
                }
                self.done = true;
                return Ok(None);
            }
            Ok(1) => {}
            Ok(_) => return Err(corrupt("invalid record prefix")),
            Err(error) => {
                return Err(DbError::ResourceExceeded(format!(
                    "spill read failed: {error}"
                )));
            }
        }
        self.reader
            .read_exact(&mut header[1..4])
            .map_err(|error| corrupt(format!("truncated record length: {error}")))?;
        self.reader
            .read_exact(&mut header[4..12])
            .map_err(|error| corrupt(format!("truncated record checksum: {error}")))?;
        let length = u32::from_le_bytes(header[0..4].try_into().expect("four bytes")) as usize;
        let expected = u64::from(u32::from_le_bytes(
            header[0..4].try_into().expect("four bytes"),
        )) + RECORD_HEADER;
        if self.consumed.saturating_add(expected) > self.expected_bytes {
            return Err(corrupt("record length exceeds file size"));
        }
        let checksum = u64::from_le_bytes(header[4..12].try_into().expect("eight bytes"));
        let mut payload = vec![0u8; length];
        self.reader
            .read_exact(&mut payload)
            .map_err(|error| corrupt(format!("truncated record payload: {error}")))?;
        if row_checksum(&payload) != checksum {
            return Err(corrupt("record checksum mismatch"));
        }
        let row: Row = postcard::from_bytes(&payload)
            .map_err(|error| corrupt(format!("record payload decode failed: {error}")))?;
        if row.values.len() != self.width {
            return Err(corrupt(format!(
                "record has {} columns, expected {}",
                row.values.len(),
                self.width
            )));
        }
        self.consumed += expected;
        Ok(Some(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use trixdb_core::Value;

    static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

    fn test_policy() -> (PathBuf, SpillPolicy) {
        let id = NEXT_TEST.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("trixdb-spill-test-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let policy = SpillPolicy::new(&root);
        (root, policy)
    }

    #[test]
    fn checked_records_round_trip_and_corruption_is_rejected() {
        let (root, mut policy) = test_policy();
        policy.max_file_bytes = 1024;
        policy.max_total_bytes = 4096;
        policy.max_files = 4;
        let scope = Arc::new(SpillScope::new(policy));
        let rows = vec![
            Row::new(vec![Value::Int64(1), Value::Varchar("one".into())]),
            Row::new(vec![Value::Int64(2), Value::Null]),
        ];
        let mut writer = SpillWriter::create(&scope).unwrap();
        for row in &rows {
            writer.write_row(row).unwrap();
        }
        let file = writer.finish().unwrap();
        let mut reader = SpillReader::open(file, 2).unwrap();
        assert_eq!(reader.next_row().unwrap().as_ref(), Some(&rows[0]));
        assert_eq!(reader.next_row().unwrap().as_ref(), Some(&rows[1]));
        assert!(reader.next_row().unwrap().is_none());
        drop(reader);

        // A flipped payload byte fails the checksum as a corrupt run. The
        // reader's owned file was dropped, so write a fresh one and corrupt it
        // while the handle is still owned.
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer.write_row(&rows[0]).unwrap();
        let file = writer.finish().unwrap();
        let broken = file.path().to_path_buf();
        let mut bytes = std::fs::read(&broken).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x55;
        std::fs::write(&broken, &bytes).unwrap();
        let mut reader = SpillReader::open(file, 2).unwrap();
        let error = reader.next_row().unwrap_err();
        assert!(matches!(error, DbError::Storage(_)), "got {error:?}");
        drop(reader);

        // Truncation is rejected by length validation.
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer.write_row(&rows[0]).unwrap();
        let file = writer.finish().unwrap();
        let broken = file.path().to_path_buf();
        let bytes = std::fs::read(&broken).unwrap();
        std::fs::write(&broken, &bytes[..bytes.len() - 1]).unwrap();
        let error = SpillReader::open(file, 2)
            .err()
            .expect("truncated run must be rejected");
        assert!(matches!(error, DbError::Storage(_)), "got {error:?}");
        drop(scope);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn byte_and_file_quotas_fail_predictably_and_clean_up() {
        let (root, mut policy) = test_policy();
        policy.max_file_bytes = 128;
        policy.max_total_bytes = 64;
        policy.max_files = 1;
        let scope = Arc::new(SpillScope::new(policy));
        let row = Row::new(vec![Value::Varchar("x".repeat(64))]);
        let mut writer = SpillWriter::create(&scope).unwrap();
        let error = writer.write_row(&row).unwrap_err();
        assert!(
            matches!(error, DbError::ResourceExceeded(_)),
            "got {error:?}"
        );
        drop(writer);
        drop(scope);
        // Exercise the live-file quota separately; the shared test root owns
        // the private subdirectory, which the scope removes on drop.
        let scope = Arc::new(SpillScope::new({
            let mut policy = SpillPolicy::new(&root);
            policy.max_file_bytes = 1024;
            policy.max_total_bytes = 4096;
            policy.max_files = 1;
            policy
        }));
        let mut first = SpillWriter::create(&scope).unwrap();
        first.write_row(&Row::new(vec![Value::Int64(1)])).unwrap();
        let error = SpillWriter::create(&scope)
            .err()
            .expect("file quota must reject a second live file");
        assert!(
            matches!(error, DbError::ResourceExceeded(_)),
            "got {error:?}"
        );
        drop(first);
        drop(scope);
        let _ = std::fs::remove_dir_all(&root);
    }
}
