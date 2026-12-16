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

pub use trixdb_ir::SpillPolicy;

const OWNER_MARKER_NAME: &str = ".trixdb-spill-owner";
const OWNER_MARKER_VERSION: &str = "v1";

/// Restrict a freshly created spill directory/file to its owner. Unix uses
/// 0700/0600 creation modes; Windows sets a protected owner/system/admin DACL.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)?;
    windows_private::restrict_dir(path)
}

#[cfg(not(any(unix, windows)))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    windows_private::restrict_file(path)?;
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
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
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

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

    pub(super) fn restrict(path: &Path) -> io::Result<()> {
        if path.is_dir() {
            restrict_dir(path)
        } else {
            restrict_file(path)
        }
    }

    pub(super) fn process_is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            false
        } else {
            unsafe {
                CloseHandle(handle);
            }
            true
        }
    }
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    windows_private::process_is_alive(pid)
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let result = unsafe { kill(pid as i32, 0) };
    result == 0
}

#[cfg(not(any(unix, windows)))]
fn process_is_alive(pid: u32) -> bool {
    pid == std::process::id()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl DirIdentity {
    fn of(path: &Path) -> Result<Self, DbError> {
        let metadata = std::fs::symlink_metadata(path).map_err(spill_io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(DbError::ResourceExceeded(format!(
                "spill path {} is not a private directory",
                path.display()
            )));
        }
        Ok(Self::from_metadata(&metadata))
    }

    #[cfg(unix)]
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }

    #[cfg(not(unix))]
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            created: metadata.created().ok(),
        }
    }

    fn matches(&self, path: &Path) -> bool {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
                *self == Self::from_metadata(&metadata)
            }
            _ => false,
        }
    }
}

fn spill_io(error: std::io::Error) -> DbError {
    DbError::ResourceExceeded(format!("spill I/O failed: {error}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    volume_serial: u32,
    #[cfg(windows)]
    file_index: u64,
    #[cfg(not(any(unix, windows)))]
    created: Option<std::time::SystemTime>,
}

impl FileIdentity {
    fn from_file(file: &File) -> Result<Self, DbError> {
        let metadata = file.metadata().map_err(spill_io)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DbError::Storage(
                "spill path is not a regular file".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
            })
        }
        #[cfg(windows)]
        {
            let info = handle_file_information(file)?;
            Ok(Self {
                volume_serial: info.volume_serial_number,
                file_index: (u64::from(info.file_index_high) << 32)
                    | u64::from(info.file_index_low),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self {
                created: metadata.created().ok(),
            })
        }
    }

    fn from_path(path: &Path) -> Result<Self, DbError> {
        let metadata = std::fs::symlink_metadata(path).map_err(spill_io)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DbError::Storage(
                "spill path is not a regular file".into(),
            ));
        }
        #[cfg(windows)]
        {
            let file = File::open(path).map_err(spill_io)?;
            Self::from_file(&file)
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self {
                created: metadata.created().ok(),
            })
        }
    }
}

#[cfg(windows)]
#[repr(C)]
struct WindowsFileTime {
    low: u32,
    high: u32,
}

#[cfg(windows)]
#[repr(C)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: WindowsFileTime,
    last_access_time: WindowsFileTime,
    last_write_time: WindowsFileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[cfg(windows)]
unsafe extern "system" {
    fn GetFileInformationByHandle(
        file: *mut std::ffi::c_void,
        information: *mut ByHandleFileInformation,
    ) -> i32;
}

#[cfg(windows)]
fn handle_file_information(file: &File) -> Result<ByHandleFileInformation, DbError> {
    use std::os::windows::io::AsRawHandle as _;
    let mut information = std::mem::MaybeUninit::<ByHandleFileInformation>::uninit();
    let ok = unsafe {
        GetFileInformationByHandle(
            file.as_raw_handle().cast(),
            information.as_mut_ptr(),
        )
    };
    if ok == 0 {
        return Err(spill_io(std::io::Error::last_os_error()));
    }
    Ok(unsafe { information.assume_init() })
}

fn file_identity(file: &File) -> Result<FileIdentity, DbError> {
    FileIdentity::from_file(file)
}

struct OwnedRoot {
    path: PathBuf,
    identity: DirIdentity,
    marker: String,
}

impl OwnedRoot {
    fn marker_path(path: &Path) -> PathBuf {
        path.join(OWNER_MARKER_NAME)
    }

    fn verify(&self) -> Result<(), DbError> {
        if !self.identity.matches(&self.path) {
            return Err(DbError::ResourceExceeded(format!(
                "spill directory {} was replaced or linked; refusing to use it",
                self.path.display()
            )));
        }
        let marker_path = Self::marker_path(&self.path);
        let metadata = std::fs::symlink_metadata(&marker_path).map_err(|_| {
            DbError::ResourceExceeded(format!(
                "spill directory {} lost its ownership marker",
                self.path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DbError::ResourceExceeded(format!(
                "spill ownership marker {} is not a regular file",
                marker_path.display()
            )));
        }
        let content = std::fs::read_to_string(&marker_path).map_err(spill_io)?;
        if content != self.marker {
            return Err(DbError::ResourceExceeded(format!(
                "spill ownership marker {} does not match this scope",
                marker_path.display()
            )));
        }
        Ok(())
    }
}

fn marker_text(pid: u32, id: u64, token: &str) -> String {
    format!("trixdb-spill-owner\n{OWNER_MARKER_VERSION}\n{pid}\n{id}\n{token}\n")
}

fn parse_scope_dir_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("trixdb-spill-")?;
    let (pid, id) = rest.split_once('-')?;
    if pid.is_empty() || id.is_empty() {
        return None;
    }
    if !pid.bytes().all(|byte| byte.is_ascii_digit())
        || !id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((pid.parse().ok()?, id.parse().ok()?))
}

fn is_run_file_name(name: &str) -> bool {
    name.strip_prefix("run-")
        .and_then(|rest| rest.strip_suffix(".spill"))
        .is_some_and(|digits| digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Clean only stale spill directories created by this implementation whose
/// owner process is gone and whose marker matches the directory name. Foreign
/// or live directories, symlinks and unknown entries are never touched.
fn cleanup_stale_spill_dirs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((pid, id)) = parse_scope_dir_name(name) else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        if process_is_alive(pid) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let marker_path = path.join(OWNER_MARKER_NAME);
        let Ok(marker_meta) = std::fs::symlink_metadata(&marker_path) else {
            continue;
        };
        if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&marker_path) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() != 5
            || lines[0] != "trixdb-spill-owner"
            || lines[1] != OWNER_MARKER_VERSION
            || lines[2] != pid.to_string()
            || lines[3] != id.to_string()
            || lines[4].is_empty()
        {
            continue;
        }
        let Ok(children) = std::fs::read_dir(&path) else {
            continue;
        };
        let mut owned_children = Vec::new();
        let mut foreign = false;
        for child in children.flatten() {
            let child_name = child.file_name();
            let Some(child_name) = child_name.to_str() else {
                foreign = true;
                break;
            };
            let child_path = child.path();
            let Ok(child_meta) = std::fs::symlink_metadata(&child_path) else {
                foreign = true;
                break;
            };
            if child_name == OWNER_MARKER_NAME || is_run_file_name(child_name) {
                // A symlink planted at an owned run-file name is unlinked
                // itself (remove_file never follows it); the target is safe.
                if child_meta.file_type().is_symlink() || child_meta.is_file() {
                    owned_children.push(child_path);
                    continue;
                }
                foreign = true;
                break;
            }
            foreign = true;
            break;
        }
        if foreign {
            continue;
        }
        let mut removed_all = true;
        for child in owned_children {
            if std::fs::remove_file(&child).is_err() {
                removed_all = false;
                break;
            }
        }
        if removed_all {
            let _ = std::fs::remove_dir(&path);
        }
    }
}

/// Shared query/statement spill ownership and quotas.
pub struct SpillScope {
    policy: SpillPolicy,
    root: Mutex<Option<OwnedRoot>>,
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

    fn owned_root_path(&self) -> Result<PathBuf, DbError> {
        let guard = self.root.lock().unwrap_or_else(|error| error.into_inner());
        let Some(root) = guard.as_ref() else {
            return Err(DbError::ResourceExceeded(
                "spill scope has no private directory".into(),
            ));
        };
        root.verify()?;
        Ok(root.path.clone())
    }

    fn ensure_root(&self) -> Result<PathBuf, DbError> {
        let mut guard = self.root.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(root) = guard.as_ref() {
            root.verify()?;
            return Ok(root.path.clone());
        }
        let base = &self.policy.directory;
        if !base.exists() {
            std::fs::create_dir_all(base).map_err(|error| {
                DbError::ResourceExceeded(format!(
                    "spill directory {} is unavailable: {error}",
                    base.display()
                ))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700));
            }
            #[cfg(windows)]
            {
                let _ = windows_private::restrict(base);
            }
        }
        let metadata = std::fs::symlink_metadata(base).map_err(|error| {
            DbError::ResourceExceeded(format!(
                "spill directory {} is unavailable: {error}",
                base.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(DbError::ResourceExceeded(format!(
                "spill directory {} is unavailable: not a directory or is linked",
                base.display()
            )));
        }
        cleanup_stale_spill_dirs(base);
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let candidate = base.join(format!("trixdb-spill-{pid}-{id}"));
            match create_private_dir(&candidate) {
                Ok(()) => {
                    let token = format!(
                        "{}-{}-{}",
                        pid,
                        id,
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|duration| duration.as_nanos())
                            .unwrap_or(0)
                    );
                    let marker = marker_text(pid, id, &token);
                    let marker_path = OwnedRoot::marker_path(&candidate);
                    let written = create_private_file(&marker_path).and_then(|mut file| {
                        file.write_all(marker.as_bytes())?;
                        file.flush()
                    });
                    if let Err(error) = written {
                        let _ = std::fs::remove_file(&marker_path);
                        let _ = std::fs::remove_dir(&candidate);
                        return Err(DbError::ResourceExceeded(format!(
                            "spill ownership marker cannot be created: {error}"
                        )));
                    }
                    let identity = DirIdentity::of(&candidate)?;
                    let root = OwnedRoot {
                        path: candidate.clone(),
                        identity,
                        marker,
                    };
                    root.verify()?;
                    *guard = Some(root);
                    return Ok(candidate);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(DbError::ResourceExceeded(format!(
                        "spill directory {} cannot be created: {error}",
                        base.display()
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
        match create_private_file(&path) {
            Ok(file) => {
                let identity = file_identity(&file)?;
                Ok((
                    SpillFile {
                        path,
                        scope: Arc::clone(self),
                        bytes: 0,
                        identity,
                    },
                    file,
                ))
            }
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
        let Some(root) = guard.take() else {
            return;
        };
        if root.verify().is_err() {
            // The path was replaced or linked: never follow or clean it.
            return;
        }
        let Ok(entries) = std::fs::read_dir(&root.path) else {
            return;
        };
        let mut owned = Vec::new();
        let mut foreign = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                foreign = true;
                break;
            };
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                foreign = true;
                break;
            };
            if name == OWNER_MARKER_NAME || is_run_file_name(name) {
                if metadata.file_type().is_symlink() || metadata.is_file() {
                    owned.push(path);
                    continue;
                }
                foreign = true;
                break;
            }
            foreign = true;
            break;
        }
        if foreign {
            return;
        }
        for path in owned {
            let _ = std::fs::remove_file(path);
        }
        if root.identity.matches(&root.path) {
            let _ = std::fs::remove_dir(&root.path);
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
    identity: FileIdentity,
}

impl SpillFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    fn verify_still_owned(&self) -> Result<(), DbError> {
        let owned_path = self.scope.owned_root_path()?;
        if self.path.parent() != Some(owned_path.as_path()) {
            return Err(DbError::ResourceExceeded(
                "spill file is outside its owning private directory".into(),
            ));
        }
        let metadata = std::fs::symlink_metadata(&self.path).map_err(|_| {
            DbError::ResourceExceeded(format!(
                "spill file {} was removed or replaced",
                self.path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DbError::ResourceExceeded(format!(
                "spill file {} was replaced by a link or non-file",
                self.path.display()
            )));
        }
        if FileIdentity::from_path(&self.path)? != self.identity {
            return Err(DbError::ResourceExceeded(format!(
                "spill file {} was replaced by a different file",
                self.path.display()
            )));
        }
        Ok(())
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
        if self.verify_still_owned().is_ok() {
            let _ = std::fs::remove_file(&self.path);
        } else if self.scope.owned_root_path().is_ok()
            && std::fs::symlink_metadata(&self.path)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            // The parent directory is still ours; unlink only the planted
            // symlink, never its target.
            let _ = std::fs::remove_file(&self.path);
        }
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
    failed: bool,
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
            failed: false,
        })
    }

    pub fn bytes(&self) -> u64 {
        self.owned.as_ref().map_or(0, |owned| owned.bytes)
    }

    pub fn write_row(&mut self, row: &Row) -> Result<(), DbError> {
        if self.failed {
            return Err(DbError::ResourceExceeded(
                "spill writer failed on an earlier write".into(),
            ));
        }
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
            self.failed = true;
            return Err(DbError::ResourceExceeded(format!(
                "spill write failed: {error}"
            )));
        }
        self.owned.as_mut().expect("spill writer owns file").bytes += record_bytes;
        Ok(())
    }

    /// Flush and close the file, returning its owned handle for reading.
    pub fn finish(mut self) -> Result<SpillFile, DbError> {
        if self.failed {
            return Err(DbError::ResourceExceeded(
                "spill writer failed on an earlier write".into(),
            ));
        }
        if let Some(mut writer) = self.writer.take() {
            let flushed = writer.flush();
            drop(writer);
            if let Err(error) = flushed {
                self.failed = true;
                return Err(DbError::ResourceExceeded(format!(
                    "spill flush failed: {error}"
                )));
            }
        }
        let owned = self.owned.take().expect("spill writer owns file");
        owned.verify_still_owned()?;
        Ok(owned)
    }
}

/// Sequential reader that verifies framing, checksum, row width and exact
/// file length. Borrows its file handle from an owner.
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
    fn validate_owned_parent(path: &Path) -> Result<(), DbError> {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(DbError::ResourceExceeded(
                "spill path has no valid file name".into(),
            ));
        };
        if !is_run_file_name(name) {
            return Err(DbError::ResourceExceeded(format!(
                "spill path {name:?} is not an owned run file"
            )));
        }
        let Some(parent) = path.parent() else {
            return Err(DbError::ResourceExceeded(
                "spill path has no owning directory".into(),
            ));
        };
        let Some((pid, id)) = parent
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(parse_scope_dir_name)
        else {
            return Err(DbError::ResourceExceeded(
                "spill file is outside an owned private directory".into(),
            ));
        };
        let metadata = std::fs::symlink_metadata(parent).map_err(spill_io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(DbError::ResourceExceeded(format!(
                "spill parent {} is not a private directory",
                parent.display()
            )));
        }
        let marker_path = OwnedRoot::marker_path(parent);
        let marker_meta = std::fs::symlink_metadata(&marker_path).map_err(|_| {
            DbError::ResourceExceeded(format!(
                "spill directory {} has no ownership marker",
                parent.display()
            ))
        })?;
        if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
            return Err(DbError::ResourceExceeded(
                "spill ownership marker is not a regular file".into(),
            ));
        }
        let content = std::fs::read_to_string(&marker_path).map_err(spill_io)?;
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() != 5
            || lines[0] != "trixdb-spill-owner"
            || lines[1] != OWNER_MARKER_VERSION
            || lines[2] != pid.to_string()
            || lines[3] != id.to_string()
            || lines[4].is_empty()
        {
            return Err(DbError::ResourceExceeded(
                "spill ownership marker does not match its directory".into(),
            ));
        }
        Ok(())
    }

    fn from_handle(
        handle: File,
        metadata: &std::fs::Metadata,
        expected_bytes: u64,
        width: usize,
    ) -> Result<Self, DbError> {
        let actual = metadata.len();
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

    pub(crate) fn open(file: &SpillFile, width: usize) -> Result<Self, DbError> {
        file.verify_still_owned()?;
        let handle = File::open(&file.path)
            .map_err(|error| DbError::ResourceExceeded(format!("spill read failed: {error}")))?;
        let metadata = handle.metadata().map_err(|error| {
            DbError::ResourceExceeded(format!("spill metadata failed: {error}"))
        })?;
        if FileIdentity::from_file(&handle)? != file.identity {
            return Err(DbError::ResourceExceeded(
                "spill file changed identity between verification and open".into(),
            ));
        }
        Self::from_handle(handle, &metadata, file.bytes, width)
    }

    pub(crate) fn open_path(
        path: &std::path::Path,
        expected_bytes: u64,
        width: usize,
    ) -> Result<Self, DbError> {
        Self::validate_owned_parent(path)?;
        let before = std::fs::symlink_metadata(path).map_err(|error| {
            DbError::ResourceExceeded(format!("spill metadata failed: {error}"))
        })?;
        if before.file_type().is_symlink() || !before.is_file() {
            return Err(DbError::ResourceExceeded(format!(
                "spill file {} is not a regular file",
                path.display()
            )));
        }
        let expected_identity = FileIdentity::from_path(path)?;
        if before.len() != expected_bytes {
            return Err(corrupt(format!(
                "file length {} does not match recorded {expected_bytes} bytes",
                before.len()
            )));
        }
        let handle = File::open(path)
            .map_err(|error| DbError::ResourceExceeded(format!("spill read failed: {error}")))?;
        let metadata = handle.metadata().map_err(|error| {
            DbError::ResourceExceeded(format!("spill metadata failed: {error}"))
        })?;
        if FileIdentity::from_file(&handle)? != expected_identity {
            return Err(DbError::ResourceExceeded(
                "spill file was replaced while opening it".into(),
            ));
        }
        Self::from_handle(handle, &metadata, expected_bytes, width)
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

    #[test]
    fn spill_directory_and_files_are_private_under_permissive_parent() {
        let parent = std::env::temp_dir().join(format!(
            "trixdb-spill-permissive-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&parent);
        std::fs::create_dir_all(&parent).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        }
        let root = parent.join("spill-root");
        let scope = Arc::new(SpillScope::new(SpillPolicy::new(&root)));
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer.write_row(&Row::new(vec![Value::Int64(1)])).unwrap();
        let file = writer.finish().unwrap();
        let dir = file.path().parent().unwrap().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777;
            let root_mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "spill directory must be private");
            assert_eq!(file_mode, 0o600, "spill file must be private");
            assert_eq!(root_mode, 0o700, "created spill root must be private");
        }
        #[cfg(windows)]
        {
            // The protected DACL must reject the built-in Everyone/Users
            // groups. icacls output is localized, so check SID forms too.
            if let Ok(output) = std::process::Command::new("icacls").arg(&dir).output() {
                let text = String::from_utf8_lossy(&output.stdout).to_ascii_uppercase();
                if output.status.success() {
                    assert!(
                        !text.contains("S-1-1-0") && !text.contains("EVERYONE"),
                        "spill directory ACL leaks Everyone: {text}"
                    );
                    assert!(
                        !text.contains("S-1-5-32-545") && !text.contains("BUILTIN\\USERS"),
                        "spill directory ACL leaks Users: {text}"
                    );
                }
            }
        }
        drop(file);
        drop(scope);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn linked_or_replaced_spill_paths_are_rejected_without_touching_third_parties() {
        let (root, policy) = test_policy();
        let scope = Arc::new(SpillScope::new(policy));
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer
            .write_row(&Row::new(vec![Value::Varchar("secret".into())]))
            .unwrap();
        let file = writer.finish().unwrap();
        let path = file.path().to_path_buf();
        let victim = root.join("victim.txt");
        std::fs::write(&victim, b"do not read or remove").unwrap();
        let moved_file = root.join("moved.spill");
        std::fs::rename(&path, &moved_file).unwrap();
        std::fs::hard_link(&victim, &path).unwrap();
        // Reading through the substituted link must fail.
        let error = SpillReader::open(file, 1)
            .err()
            .expect("substituted hard link must be rejected");
        assert!(matches!(error, DbError::ResourceExceeded(_)), "{error:?}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"do not read or remove");

        // Directory replacement: a third-party directory at the same path is
        // neither cleaned nor followed by file/scope cleanup.
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer.write_row(&Row::new(vec![Value::Int64(2)])).unwrap();
        let second = writer.finish().unwrap();
        let second_path = second.path().to_path_buf();
        let second_dir = second_path.parent().unwrap().to_path_buf();
        let moved_dir = root.join("moved-spill-dir");
        std::fs::rename(&second_dir, &moved_dir).unwrap();
        std::fs::create_dir(&second_dir).unwrap();
        let third_party = second_dir.join("third-party.txt");
        std::fs::write(&third_party, b"keep").unwrap();
        drop(second);
        drop(scope);
        assert_eq!(
            std::fs::read(&third_party).unwrap(),
            b"keep",
            "replaced spill directory must not be cleaned"
        );
        // The moved original directory is still ours; remove it in the test.
        let _ = std::fs::remove_dir_all(&moved_dir);
        let _ = std::fs::remove_file(&moved_file);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symlink_substitution_never_reads_or_removes_the_target() {
        let (root, policy) = test_policy();
        let scope = Arc::new(SpillScope::new(policy));
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer
            .write_row(&Row::new(vec![Value::Varchar("secret".into())]))
            .unwrap();
        let file = writer.finish().unwrap();
        let path = file.path().to_path_buf();
        let victim = root.join("victim-link-target.txt");
        std::fs::write(&victim, b"target contents").unwrap();
        std::fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&victim, &path).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&victim, &path).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        if !linked {
            let _ = std::fs::remove_file(&path);
            drop(file);
            drop(scope);
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let error = SpillReader::open(file, 1)
            .err()
            .expect("symlink substitution must be rejected");
        assert!(matches!(error, DbError::ResourceExceeded(_)), "{error:?}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"target contents");
        // Scope cleanup unlinks any planted symlink itself, never the target.
        drop(scope);
        assert_eq!(std::fs::read(&victim).unwrap(), b"target contents");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_cleanup_removes_only_dead_owned_directories() {
        let (root, policy) = test_policy();
        std::fs::create_dir_all(&root).unwrap();
        let dead_pid: u32 = 0x7fff_fff0;
        let stale = root.join(format!("trixdb-spill-{dead_pid}-7"));
        std::fs::create_dir(&stale).unwrap();
        let marker = marker_text(dead_pid, 7, "token-dead");
        std::fs::write(stale.join(OWNER_MARKER_NAME), marker).unwrap();
        std::fs::write(stale.join("run-00000001.spill"), b"stale bytes").unwrap();

        // A similarly named directory without a valid marker is foreign and
        // must survive cleanup.
        let foreign = root.join(format!("trixdb-spill-{dead_pid}-8"));
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("keep.txt"), b"foreign").unwrap();
        // A live scope's directory in the same process must survive.
        let live_scope = Arc::new(SpillScope::new(policy.clone()));
        let mut live_writer = SpillWriter::create(&live_scope).unwrap();
        live_writer
            .write_row(&Row::new(vec![Value::Int64(9)]))
            .unwrap();
        let live_file = live_writer.finish().unwrap();
        let live_dir = live_file.path().parent().unwrap().to_path_buf();
        assert!(live_dir.exists());

        // Creating a new scope triggers stale cleanup.
        let scope = Arc::new(SpillScope::new(policy));
        let mut writer = SpillWriter::create(&scope).unwrap();
        writer.write_row(&Row::new(vec![Value::Int64(1)])).unwrap();
        let file = writer.finish().unwrap();
        assert!(
            !stale.exists(),
            "dead owned spill directory must be cleaned"
        );
        assert_eq!(
            std::fs::read(foreign.join("keep.txt")).unwrap(),
            b"foreign",
            "foreign directory must not be cleaned"
        );
        assert!(
            live_dir.exists(),
            "live owned directory must not be cleaned"
        );
        drop(file);
        drop(scope);
        drop(live_file);
        drop(live_scope);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unavailable_root_and_quota_failures_leave_foreign_entries_untouched() {
        let parent = std::env::temp_dir().join(format!(
            "trixdb-spill-unavailable-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&parent);
        std::fs::create_dir_all(&parent).unwrap();
        let blocked = parent.join("not-a-directory");
        std::fs::write(&blocked, b"keep-this-file").unwrap();
        let scope = Arc::new(SpillScope::new(SpillPolicy::new(&blocked)));
        let error = SpillWriter::create(&scope)
            .err()
            .expect("file as spill root must fail");
        assert!(matches!(error, DbError::ResourceExceeded(_)), "{error:?}");
        assert_eq!(std::fs::read(&blocked).unwrap(), b"keep-this-file");

        let root = parent.join("spill");
        let mut policy = SpillPolicy::new(&root);
        policy.max_file_bytes = 64;
        policy.max_total_bytes = 64;
        let scope = Arc::new(SpillScope::new(policy));
        let mut writer = SpillWriter::create(&scope).unwrap();
        let error = match writer.write_row(&Row::new(vec![Value::Varchar("x".repeat(128))])) {
            Ok(()) => panic!("quota must reject oversized row"),
            Err(error) => error,
        };
        assert!(matches!(error, DbError::ResourceExceeded(_)), "{error:?}");
        // The failed file is still owned and is cleaned on drop.
        let owned = writer.owned.take().unwrap();
        let path = owned.path().to_path_buf();
        assert!(path.exists());
        drop(owned);
        assert!(!path.exists(), "failed spill file must be removed");
        drop(writer);
        drop(scope);
        let _ = std::fs::remove_dir_all(&parent);
    }
}
