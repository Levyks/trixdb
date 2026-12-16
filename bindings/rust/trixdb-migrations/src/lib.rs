//! Deterministic fingerprinting and classpath resource packaging for TrixDB
//! SQL migration inputs.
//!
//! This crate deliberately does not depend on the TrixDB engine or on the
//! `tnswire` checkout. It does **not** define or emit a portable database
//! image format: the public engine image contract is owned by storage and is
//! not available yet. The crate packages migration and seed inputs with a
//! canonical manifest so builds and the JVM can reject stale, missing or
//! tampered resources before any engine image work is attempted.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod build_script;

pub const MANIFEST_SCHEMA: &str = "trixdb-migrations-manifest";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
pub const DEFAULT_RESOURCE_ROOT: &str = "trixdb/migrations";
pub const HASH_ALGORITHM: &str = "sha256";
pub const MAX_MANIFEST_BYTES: u64 = 1_048_576;

const MIGRATIONS_SEGMENT: &str = "migrations";
const SEEDS_SEGMENT: &str = "seeds";

const CONFIG_DOMAIN: &[u8] = b"trixdb.migrations.config.v1\0";
const FORMAT_DEPENDENCIES_DOMAIN: &[u8] = b"trixdb.migrations.format-dependencies.v1\0";
const DIALECT_DOMAIN: &[u8] = b"trixdb.migrations.dialect.v1\0";
const MIGRATIONS_DOMAIN: &[u8] = b"trixdb.migrations.migrations.v1\0";
const SEEDS_DOMAIN: &[u8] = b"trixdb.migrations.seeds.v1\0";
const FINGERPRINT_DOMAIN: &[u8] = b"trixdb.migrations.fingerprint.v1\0";

#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    InvalidInput(String),
    InvalidPath(String),
    InvalidManifest(String),
    DuplicateVersion {
        version: String,
        first: String,
        second: String,
    },
    DuplicateSeed {
        path: String,
    },
    StaleManifest {
        expected: String,
        actual: String,
        details: Vec<String>,
    },
    MissingResource(String),
    TamperedResource {
        path: String,
        expected_size: u64,
        actual_size: u64,
        expected_sha256: String,
        actual_sha256: String,
    },
    UnexpectedResource(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "I/O error for {}: {source}", path.display()),
            Error::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Error::InvalidPath(message) => write!(f, "invalid path: {message}"),
            Error::InvalidManifest(message) => write!(f, "invalid manifest: {message}"),
            Error::DuplicateVersion {
                version,
                first,
                second,
            } => write!(
                f,
                "duplicate migration version {version}: {first} and {second}"
            ),
            Error::DuplicateSeed { path } => write!(f, "duplicate seed resource path: {path}"),
            Error::StaleManifest {
                expected,
                actual,
                details,
            } => {
                write!(
                    f,
                    "stale or mismatched manifest: expected fingerprint {expected}, current inputs are {actual}"
                )?;
                if !details.is_empty() {
                    write!(f, " ({})", details.join("; "))?;
                }
                Ok(())
            }
            Error::MissingResource(path) => write!(f, "missing packaged resource: {path}"),
            Error::TamperedResource {
                path,
                expected_size,
                actual_size,
                expected_sha256,
                actual_sha256,
            } => write!(
                f,
                "tampered packaged resource {path}: expected size {expected_size} sha256 {expected_sha256}, found size {actual_size} sha256 {actual_sha256}"
            ),
            Error::UnexpectedResource(path) => write!(f, "unexpected packaged resource: {path}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    Mysql,
    Oracle,
}

impl Dialect {
    pub fn as_str(self) -> &'static str {
        match self {
            Dialect::Mysql => "mysql",
            Dialect::Oracle => "oracle",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mysql" => Ok(Dialect::Mysql),
            "oracle" => Ok(Dialect::Oracle),
            other => Err(Error::InvalidInput(format!(
                "unsupported dialect {other:?}; expected mysql or oracle"
            ))),
        }
    }
}

impl fmt::Display for Dialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormatDependency {
    pub id: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Digests {
    pub dialect: String,
    pub config: String,
    #[serde(rename = "formatDependencies")]
    pub format_dependencies: String,
    pub migrations: String,
    pub seeds: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: String,
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub dialect: Dialect,
    pub config: Vec<ConfigEntry>,
    #[serde(rename = "formatDependencies")]
    pub format_dependencies: Vec<FormatDependency>,
    pub migrations: Vec<FileEntry>,
    pub seeds: Vec<FileEntry>,
    pub digests: Digests,
    pub fingerprint: String,
}

impl Manifest {
    /// Canonical manifest bytes: fixed field order, two-space pretty JSON and a
    /// single trailing newline. Identical normalized inputs always produce
    /// identical bytes.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            Error::InvalidInput(format!("failed to serialize manifest: {error}"))
        })?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Recompute digests from the manifest's own fields and validate its
    /// canonical shape and every declared digest/fingerprint.
    pub fn validate(&self) -> Result<()> {
        if self.schema != MANIFEST_SCHEMA {
            return Err(Error::InvalidManifest(format!(
                "unexpected schema {:?}; expected {MANIFEST_SCHEMA:?}",
                self.schema
            )));
        }
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(Error::InvalidManifest(format!(
                "unsupported schemaVersion {}; expected {MANIFEST_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        validate_config_entries(&self.config)?;
        validate_format_dependencies(&self.format_dependencies)?;
        validate_file_entries(&self.migrations, MIGRATIONS_SEGMENT)?;
        validate_file_entries(&self.seeds, SEEDS_SEGMENT)?;
        let mut seen = BTreeSet::new();
        for entry in self.migrations.iter().chain(self.seeds.iter()) {
            if !seen.insert(entry.path.as_str()) {
                return Err(Error::InvalidManifest(format!(
                    "duplicate resource path {:?}",
                    entry.path
                )));
            }
        }

        let expected = compute_digests(
            self.dialect,
            &self.config,
            &self.format_dependencies,
            &self.migrations,
            &self.seeds,
        );
        if self.digests != expected {
            return Err(Error::InvalidManifest(
                "component digests do not match manifest contents".to_string(),
            ));
        }
        let fingerprint = compute_fingerprint(
            &self.schema,
            self.schema_version,
            self.dialect,
            &self.config,
            &self.format_dependencies,
            &self.migrations,
            &self.seeds,
        );
        if self.fingerprint != fingerprint {
            return Err(Error::InvalidManifest(format!(
                "fingerprint {} does not match manifest contents ({fingerprint})",
                self.fingerprint
            )));
        }
        Ok(())
    }
}

/// Inputs supplied to the fingerprint/package tool.
///
/// `config` and `format_dependencies` are resolved key/value maps, so callers
/// must resolve environment or property placeholders before constructing the
/// inputs. `watch_paths` are emitted as `cargo:rerun-if-changed` directives by
/// [`build_script`] but do not contribute bytes to the fingerprint.
#[derive(Debug, Clone)]
pub struct MigrationInputs {
    pub migrations_dir: PathBuf,
    pub dialect: Dialect,
    pub seed_dirs: Vec<PathBuf>,
    pub seed_files: Vec<PathBuf>,
    pub config: BTreeMap<String, String>,
    pub format_dependencies: BTreeMap<String, String>,
    pub watch_paths: Vec<PathBuf>,
}

impl MigrationInputs {
    pub fn new(migrations_dir: impl Into<PathBuf>, dialect: Dialect) -> Self {
        Self {
            migrations_dir: migrations_dir.into(),
            dialect,
            seed_dirs: Vec::new(),
            seed_files: Vec::new(),
            config: BTreeMap::new(),
            format_dependencies: BTreeMap::new(),
            watch_paths: Vec::new(),
        }
    }

    pub fn with_config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.insert(key.into(), value.into());
        self
    }

    pub fn with_format_dependency(
        mut self,
        id: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        self.format_dependencies.insert(id.into(), version.into());
        self
    }

    pub fn with_seed_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.seed_dirs.push(dir.into());
        self
    }

    pub fn with_seed_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.seed_files.push(file.into());
        self
    }

    pub fn with_watch_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.watch_paths.push(path.into());
        self
    }
}

/// Package the staged resource tree under `output_dir/<resource_root>/`.
///
/// Existing content at `<output_dir>/<resource_root>` is replaced only after
/// the complete new tree has been written to a sibling staging directory.
pub fn package(
    inputs: &MigrationInputs,
    output_dir: &Path,
    resource_root: &str,
) -> Result<Manifest> {
    let resource_root = normalize_resource_root(resource_root)?;
    let plan = build_plan(inputs)?;
    let manifest = manifest_from_plan(&plan)?;

    fs::create_dir_all(output_dir).map_err(io_error(output_dir))?;
    let target = output_dir.join(&resource_root);
    let parent = target.parent().ok_or_else(|| {
        Error::InvalidPath(format!("resource root {resource_root:?} has no parent"))
    })?;
    fs::create_dir_all(parent).map_err(io_error(parent))?;

    let target_name = target
        .file_name()
        .ok_or_else(|| {
            Error::InvalidPath(format!(
                "resource root {resource_root:?} has no final component"
            ))
        })?
        .to_string_lossy()
        .into_owned();
    let stage = parent.join(format!(
        ".{target_name}.trixdb-stage-{}",
        std::process::id()
    ));
    remove_path_if_exists(&stage)?;
    fs::create_dir_all(&stage).map_err(io_error(&stage))?;

    let result = (|| -> Result<()> {
        stage_manifest_and_files(&plan, &manifest, &stage)?;
        remove_path_if_exists(&target)?;
        fs::rename(&stage, &target).map_err(io_error(&target))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = remove_path_if_exists(&stage);
    }
    result?;
    Ok(manifest)
}

/// Compute the manifest for the current inputs without writing anything.
pub fn fingerprint(inputs: &MigrationInputs) -> Result<Manifest> {
    let plan = build_plan(inputs)?;
    manifest_from_plan(&plan)
}

/// Produce canonical manifest bytes for the current inputs.
pub fn fingerprint_bytes(inputs: &MigrationInputs) -> Result<Vec<u8>> {
    fingerprint(inputs)?.to_canonical_bytes()
}

/// Verify that `manifest_path` is the current manifest for `inputs`.
///
/// A stale manifest (any migration, seed, config, dialect or format dependency
/// change) fails with [`Error::StaleManifest`] and lists the differing parts.
pub fn verify_manifest(manifest_path: &Path, inputs: &MigrationInputs) -> Result<Manifest> {
    let bytes = read_limited_file(manifest_path, MAX_MANIFEST_BYTES)?;
    let existing = parse_manifest_bytes(&bytes)?;
    let current = fingerprint(inputs)?;
    if existing.fingerprint != current.fingerprint {
        let details = diff_manifests(&existing, &current);
        return Err(Error::StaleManifest {
            expected: existing.fingerprint,
            actual: current.fingerprint,
            details,
        });
    }
    if existing != current {
        let details = diff_manifests(&existing, &current);
        return Err(Error::StaleManifest {
            expected: existing.fingerprint,
            actual: current.fingerprint,
            details,
        });
    }
    Ok(existing)
}

/// Parse strict canonical manifest bytes and validate self-consistency.
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<Manifest> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::InvalidManifest(format!(
            "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|error| Error::InvalidManifest(format!("malformed JSON: {error}")))?;
    manifest.validate()?;
    let canonical = manifest.to_canonical_bytes()?;
    if canonical != bytes {
        return Err(Error::InvalidManifest(
            "manifest bytes are not in canonical form".to_string(),
        ));
    }
    Ok(manifest)
}

/// Verify a staged resource directory whose root directly contains
/// `manifest.json`, `migrations/` and `seeds/`.
pub fn verify_package_dir(resource_dir: &Path) -> Result<Manifest> {
    let manifest_path = resource_dir.join(MANIFEST_FILE_NAME);
    let bytes = read_limited_file(&manifest_path, MAX_MANIFEST_BYTES)?;
    let manifest = parse_manifest_bytes(&bytes)?;

    let mut expected_paths = BTreeSet::new();
    for entry in manifest.migrations.iter().chain(manifest.seeds.iter()) {
        expected_paths.insert(entry.path.clone());
        let path = entry_path(resource_dir, &entry.path)?;
        verify_file_against_entry(&path, entry)?;
    }

    for segment in [MIGRATIONS_SEGMENT, SEEDS_SEGMENT] {
        let dir = resource_dir.join(segment);
        if !dir.exists() {
            continue;
        }
        let mut discovered_sources = Vec::new();
        collect_all_files(&dir, segment, &mut discovered_sources, &mut Vec::new())?;
        let mut discovered: Vec<String> = discovered_sources
            .into_iter()
            .map(|source| source.logical_path)
            .collect();
        discovered.sort();
        for relative in discovered {
            if !expected_paths.contains(&relative) {
                return Err(Error::UnexpectedResource(relative));
            }
        }
    }
    Ok(manifest)
}

fn verify_file_against_entry(path: &Path, entry: &FileEntry) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::MissingResource(entry.path.clone()));
        }
        Err(source) => {
            return Err(Error::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.file_type().is_file() {
        return Err(Error::TamperedResource {
            path: entry.path.clone(),
            expected_size: entry.size,
            actual_size: metadata.len(),
            expected_sha256: entry.sha256.clone(),
            actual_sha256: String::from("<not-a-regular-file>"),
        });
    }
    let (size, sha256) = hash_file(path)?;
    if size != entry.size || sha256 != entry.sha256 {
        return Err(Error::TamperedResource {
            path: entry.path.clone(),
            expected_size: entry.size,
            actual_size: size,
            expected_sha256: entry.sha256.clone(),
            actual_sha256: sha256,
        });
    }
    Ok(())
}

/// Normalize a resource root (for example `trixdb/migrations`) and validate
/// that it cannot escape the output directory.
pub fn normalize_resource_root(root: &str) -> Result<String> {
    validate_logical_path(root)?;
    Ok(root.to_string())
}

/// Validate a normalized relative logical path (`a/b/c.sql`).
///
/// Rejects absolute paths, drive prefixes, backslashes, empty components,
/// `.`/`..` components and control characters.
pub fn validate_logical_path(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(Error::InvalidPath("path must not be empty".to_string()));
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err(Error::InvalidPath(format!(
            "path {path:?} must be relative with forward slashes"
        )));
    }
    if path.ends_with('/') {
        return Err(Error::InvalidPath(format!(
            "path {path:?} must not end with '/'"
        )));
    }
    if path.contains(':') {
        return Err(Error::InvalidPath(format!(
            "path {path:?} must not contain a drive or colon prefix"
        )));
    }
    for (index, component) in path.split('/').enumerate() {
        if component.is_empty() {
            return Err(Error::InvalidPath(format!(
                "path {path:?} contains an empty component"
            )));
        }
        if component == "." || component == ".." {
            return Err(Error::InvalidPath(format!(
                "path {path:?} contains a traversal component at position {index}"
            )));
        }
        if component.chars().any(|c| c.is_control()) {
            return Err(Error::InvalidPath(format!(
                "path {path:?} contains a control character"
            )));
        }
    }
    Ok(())
}

fn validate_utf8_text(value: &str, label: &str) -> Result<()> {
    if value.chars().any(|c| c.is_control()) {
        return Err(Error::InvalidInput(format!(
            "{label} must not contain control characters"
        )));
    }
    Ok(())
}

fn validate_config_entries(entries: &[ConfigEntry]) -> Result<()> {
    let mut previous: Option<&str> = None;
    for entry in entries {
        if entry.key.is_empty() {
            return Err(Error::InvalidInput(
                "config key must not be empty".to_string(),
            ));
        }
        validate_utf8_text(&entry.key, "config key")?;
        validate_utf8_text(&entry.value, "config value")?;
        if let Some(last) = previous
            && last >= entry.key.as_str()
        {
            return Err(Error::InvalidManifest(format!(
                "config keys are not strictly sorted at {:?}",
                entry.key
            )));
        }
        previous = Some(&entry.key);
    }
    Ok(())
}

fn validate_format_dependencies(entries: &[FormatDependency]) -> Result<()> {
    let mut previous: Option<&str> = None;
    for entry in entries {
        if entry.id.is_empty() {
            return Err(Error::InvalidInput(
                "format dependency id must not be empty".to_string(),
            ));
        }
        if entry.version.is_empty() {
            return Err(Error::InvalidInput(format!(
                "format dependency {} must have a non-empty version",
                entry.id
            )));
        }
        validate_utf8_text(&entry.id, "format dependency id")?;
        validate_utf8_text(&entry.version, "format dependency version")?;
        if let Some(last) = previous
            && last >= entry.id.as_str()
        {
            return Err(Error::InvalidManifest(format!(
                "format dependency ids are not strictly sorted at {:?}",
                entry.id
            )));
        }
        previous = Some(&entry.id);
    }
    Ok(())
}

fn validate_file_entries(entries: &[FileEntry], segment: &str) -> Result<()> {
    let prefix = format!("{segment}/");
    for entry in entries {
        validate_logical_path(&entry.path)?;
        if !entry.path.starts_with(&prefix) || entry.path.len() == prefix.len() {
            return Err(Error::InvalidManifest(format!(
                "resource path {:?} must be under {prefix:?}",
                entry.path
            )));
        }
        if !is_lower_hex_sha256(&entry.sha256) {
            return Err(Error::InvalidManifest(format!(
                "resource path {:?} has an invalid sha256 value",
                entry.path
            )));
        }
    }
    Ok(())
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn compute_digests(
    dialect: Dialect,
    config: &[ConfigEntry],
    format_dependencies: &[FormatDependency],
    migrations: &[FileEntry],
    seeds: &[FileEntry],
) -> Digests {
    Digests {
        dialect: digest_dialect(dialect),
        config: digest_config(config),
        format_dependencies: digest_format_dependencies(format_dependencies),
        migrations: digest_files(MIGRATIONS_DOMAIN, migrations),
        seeds: digest_files(SEEDS_DOMAIN, seeds),
    }
}

fn compute_fingerprint(
    schema: &str,
    schema_version: u32,
    dialect: Dialect,
    config: &[ConfigEntry],
    format_dependencies: &[FormatDependency],
    migrations: &[FileEntry],
    seeds: &[FileEntry],
) -> String {
    let digests = compute_digests(dialect, config, format_dependencies, migrations, seeds);
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    update_field(&mut hasher, "schema", schema.as_bytes());
    update_field(
        &mut hasher,
        "schemaVersion",
        schema_version.to_string().as_bytes(),
    );
    update_field(&mut hasher, "dialect", digests.dialect.as_bytes());
    update_field(&mut hasher, "config", digests.config.as_bytes());
    update_field(
        &mut hasher,
        "formatDependencies",
        digests.format_dependencies.as_bytes(),
    );
    update_field(&mut hasher, "migrations", digests.migrations.as_bytes());
    update_field(&mut hasher, "seeds", digests.seeds.as_bytes());
    hex(&hasher.finalize())
}

fn digest_dialect(dialect: Dialect) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DIALECT_DOMAIN);
    update_field(&mut hasher, "dialect", dialect.as_str().as_bytes());
    hex(&hasher.finalize())
}

fn digest_config(entries: &[ConfigEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CONFIG_DOMAIN);
    update_u64_le(&mut hasher, entries.len() as u64);
    for entry in entries {
        update_field(&mut hasher, "key", entry.key.as_bytes());
        update_field(&mut hasher, "value", entry.value.as_bytes());
    }
    hex(&hasher.finalize())
}

fn digest_format_dependencies(entries: &[FormatDependency]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(FORMAT_DEPENDENCIES_DOMAIN);
    update_u64_le(&mut hasher, entries.len() as u64);
    for entry in entries {
        update_field(&mut hasher, "id", entry.id.as_bytes());
        update_field(&mut hasher, "version", entry.version.as_bytes());
    }
    hex(&hasher.finalize())
}

fn digest_files(domain: &[u8], entries: &[FileEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    update_u64_le(&mut hasher, entries.len() as u64);
    for entry in entries {
        update_field(&mut hasher, "path", entry.path.as_bytes());
        update_field(&mut hasher, "size", &entry.size.to_le_bytes());
        update_field(&mut hasher, "sha256", entry.sha256.as_bytes());
    }
    hex(&hasher.finalize())
}

fn update_u64_le(hasher: &mut Sha256, value: u64) {
    hasher.update(value.to_le_bytes());
}

fn update_field(hasher: &mut Sha256, tag: &str, value: &[u8]) {
    hasher.update(tag.as_bytes());
    hasher.update([0u8]);
    update_u64_le(hasher, value.len() as u64);
    hasher.update(value);
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

struct SourceFile {
    logical_path: String,
    fs_path: PathBuf,
}

struct Plan {
    dialect: Dialect,
    config: Vec<ConfigEntry>,
    format_dependencies: Vec<FormatDependency>,
    migrations: Vec<SourceFile>,
    seeds: Vec<SourceFile>,
}

fn build_plan(inputs: &MigrationInputs) -> Result<Plan> {
    validate_config_entries(
        &inputs
            .config
            .iter()
            .map(|(key, value)| ConfigEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect::<Vec<_>>(),
    )?;
    let config: Vec<ConfigEntry> = inputs
        .config
        .iter()
        .map(|(key, value)| ConfigEntry {
            key: key.clone(),
            value: value.clone(),
        })
        .collect();

    let format_dependencies: Vec<FormatDependency> = inputs
        .format_dependencies
        .iter()
        .map(|(id, version)| FormatDependency {
            id: id.clone(),
            version: version.clone(),
        })
        .collect();
    validate_format_dependencies(&format_dependencies)?;

    let migrations = discover_migrations(&inputs.migrations_dir)?;
    let seeds = discover_seeds(inputs)?;
    Ok(Plan {
        dialect: inputs.dialect,
        config,
        format_dependencies,
        migrations,
        seeds,
    })
}

fn manifest_from_plan(plan: &Plan) -> Result<Manifest> {
    let migrations = plan
        .migrations
        .iter()
        .map(hash_source)
        .collect::<Result<Vec<_>>>()?;
    let seeds = plan
        .seeds
        .iter()
        .map(hash_source)
        .collect::<Result<Vec<_>>>()?;
    let digests = compute_digests(
        plan.dialect,
        &plan.config,
        &plan.format_dependencies,
        &migrations,
        &seeds,
    );
    let fingerprint = compute_fingerprint(
        MANIFEST_SCHEMA,
        MANIFEST_SCHEMA_VERSION,
        plan.dialect,
        &plan.config,
        &plan.format_dependencies,
        &migrations,
        &seeds,
    );
    Ok(Manifest {
        schema: MANIFEST_SCHEMA.to_string(),
        schema_version: MANIFEST_SCHEMA_VERSION,
        dialect: plan.dialect,
        config: plan.config.clone(),
        format_dependencies: plan.format_dependencies.clone(),
        migrations,
        seeds,
        digests,
        fingerprint,
    })
}

fn stage_manifest_and_files(plan: &Plan, manifest: &Manifest, stage_dir: &Path) -> Result<()> {
    for (source, entry) in plan.migrations.iter().zip(&manifest.migrations) {
        stage_source(source, entry, stage_dir)?;
    }
    for (source, entry) in plan.seeds.iter().zip(&manifest.seeds) {
        stage_source(source, entry, stage_dir)?;
    }
    let manifest_path = stage_dir.join(MANIFEST_FILE_NAME);
    let bytes = manifest.to_canonical_bytes()?;
    write_file(&manifest_path, &bytes)
}

fn stage_source(source: &SourceFile, entry: &FileEntry, stage_dir: &Path) -> Result<()> {
    let destination = entry_path(stage_dir, &entry.path)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(io_error(parent))?;
    }
    let mut input = File::open(&source.fs_path).map_err(io_error(&source.fs_path))?;
    let mut output = File::create(&destination).map_err(io_error(&destination))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = input.read(&mut buffer).map_err(io_error(&source.fs_path))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > entry.size {
            return Err(Error::TamperedResource {
                path: entry.path.clone(),
                expected_size: entry.size,
                actual_size: size,
                expected_sha256: entry.sha256.clone(),
                actual_sha256: String::from("<changed-during-packaging>"),
            });
        }
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(io_error(&destination))?;
    }
    output.flush().map_err(io_error(&destination))?;
    let actual_sha256 = hex(&hasher.finalize());
    if size != entry.size || actual_sha256 != entry.sha256 {
        return Err(Error::TamperedResource {
            path: entry.path.clone(),
            expected_size: entry.size,
            actual_size: size,
            expected_sha256: entry.sha256.clone(),
            actual_sha256,
        });
    }
    Ok(())
}

fn hash_source(source: &SourceFile) -> Result<FileEntry> {
    let (size, sha256) = hash_file_with_logical(&source.fs_path, &source.logical_path)?;
    Ok(FileEntry {
        path: source.logical_path.clone(),
        size,
        sha256,
    })
}

fn hash_file(path: &Path) -> Result<(u64, String)> {
    hash_file_with_logical(path, &path.display().to_string())
}

fn hash_file_with_logical(path: &Path, _logical: &str) -> Result<(u64, String)> {
    let mut file = File::open(path).map_err(io_error(path))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_error(path))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((size, hex(&hasher.finalize())))
}

fn discover_migrations(migrations_dir: &Path) -> Result<Vec<SourceFile>> {
    let metadata = fs::metadata(migrations_dir).map_err(io_error(migrations_dir))?;
    if !metadata.is_dir() {
        return Err(Error::InvalidInput(format!(
            "migrations directory {} is not a directory",
            migrations_dir.display()
        )));
    }
    let mut files = Vec::new();
    collect_sql_files(migrations_dir, migrations_dir, &mut files)?;
    if files.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no migration .sql files found under {}",
            migrations_dir.display()
        )));
    }

    let mut versioned: Vec<(MigrationVersion, String, SourceFile)> = Vec::new();
    let mut unversioned: Vec<SourceFile> = Vec::new();
    for file in files {
        let file_name = file
            .fs_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                Error::InvalidPath(format!(
                    "non-UTF-8 migration filename: {}",
                    file.fs_path.display()
                ))
            })?;
        match parse_migration_version(file_name)? {
            Some(version) => versioned.push((version, file.logical_path.clone(), file)),
            None => unversioned.push(file),
        }
    }

    let mut seen_versions: BTreeMap<Vec<u64>, (String, String)> = BTreeMap::new();
    for (version, path, _) in &versioned {
        let key = version.segments.clone();
        if let Some((first_path, first_display)) = seen_versions.get(&key) {
            return Err(Error::DuplicateVersion {
                version: format!(
                    "{} (normalized to {})",
                    version.display,
                    version.normalized_display()
                ),
                first: format!("{first_path} [V{first_display}]"),
                second: format!("{path} [V{}]", version.display),
            });
        }
        seen_versions.insert(key, (path.clone(), version.display.clone()));
    }

    versioned.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    unversioned.sort_by(|a, b| a.logical_path.cmp(&b.logical_path));

    let mut ordered = Vec::with_capacity(versioned.len() + unversioned.len());
    ordered.extend(versioned.into_iter().map(|(_, _, file)| file));
    ordered.extend(unversioned);
    Ok(ordered)
}

fn discover_seeds(inputs: &MigrationInputs) -> Result<Vec<SourceFile>> {
    let mut seeds = Vec::new();
    for seed_dir in &inputs.seed_dirs {
        let metadata = fs::metadata(seed_dir).map_err(io_error(seed_dir))?;
        if !metadata.is_dir() {
            return Err(Error::InvalidInput(format!(
                "seed directory {} is not a directory",
                seed_dir.display()
            )));
        }
        collect_all_files(seed_dir, SEEDS_SEGMENT, &mut seeds, &mut Vec::new())?;
    }
    for seed_file in &inputs.seed_files {
        let metadata = fs::symlink_metadata(seed_file).map_err(io_error(seed_file))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(Error::InvalidInput(format!(
                "seed input {} must be a regular file",
                seed_file.display()
            )));
        }
        let name = seed_file.file_name().ok_or_else(|| {
            Error::InvalidPath(format!("seed file {} has no filename", seed_file.display()))
        })?;
        let logical = format!(
            "{SEEDS_SEGMENT}/{}",
            normalize_relative_path(Path::new(name))?
        );
        seeds.push(SourceFile {
            logical_path: logical,
            fs_path: seed_file.clone(),
        });
    }
    seeds.sort_by(|a, b| {
        a.logical_path
            .cmp(&b.logical_path)
            .then_with(|| a.fs_path.cmp(&b.fs_path))
    });
    let mut seen = BTreeSet::new();
    for seed in &seeds {
        if !seen.insert(seed.logical_path.clone()) {
            return Err(Error::DuplicateSeed {
                path: seed.logical_path.clone(),
            });
        }
    }
    Ok(seeds)
}

fn collect_sql_files(root: &Path, dir: &Path, output: &mut Vec<SourceFile>) -> Result<()> {
    let mut entries = fs::read_dir(dir)
        .map_err(io_error(dir))?
        .collect::<io::Result<Vec<_>>>()
        .map_err(io_error(dir))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(io_error(&path))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::InvalidPath(format!(
                "symlinks are not allowed in migration inputs: {}",
                path.display()
            )));
        }
        if metadata.is_dir() {
            collect_sql_files(root, &path, output)?;
        } else if metadata.is_file() {
            let is_sql = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"));
            if is_sql {
                let relative = path.strip_prefix(root).map_err(|_| {
                    Error::InvalidPath(format!("{} escaped {}", path.display(), root.display()))
                })?;
                let logical = format!(
                    "{MIGRATIONS_SEGMENT}/{}",
                    normalize_relative_path(relative)?
                );
                output.push(SourceFile {
                    logical_path: logical,
                    fs_path: path,
                });
            }
        }
    }
    Ok(())
}

fn collect_all_files(
    root: &Path,
    prefix: &str,
    output: &mut Vec<SourceFile>,
    relative_stack: &mut Vec<String>,
) -> Result<()> {
    let mut entries = fs::read_dir(root)
        .map_err(io_error(root))?
        .collect::<io::Result<Vec<_>>>()
        .map_err(io_error(root))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(io_error(&path))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::InvalidPath(format!(
                "symlinks are not allowed in input trees: {}",
                path.display()
            )));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Error::InvalidPath(format!("non-UTF-8 filename: {}", path.display())))?;
        if metadata.is_dir() {
            relative_stack.push(name);
            collect_all_files(&path, prefix, output, relative_stack)?;
            relative_stack.pop();
        } else if metadata.is_file() {
            let mut parts = relative_stack.clone();
            parts.push(name);
            let relative = parts.join("/");
            validate_logical_path(&relative)?;
            let logical = format!("{prefix}/{relative}");
            output.push(SourceFile {
                logical_path: logical,
                fs_path: path,
            });
        }
    }
    Ok(())
}

fn normalize_relative_path(path: &Path) -> Result<String> {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                let text = value.to_str().ok_or_else(|| {
                    Error::InvalidPath(format!("non-UTF-8 path: {}", path.display()))
                })?;
                if text.is_empty()
                    || text == "."
                    || text == ".."
                    || text.contains('/')
                    || text.contains('\\')
                {
                    return Err(Error::InvalidPath(format!(
                        "invalid path component {text:?} in {}",
                        path.display()
                    )));
                }
                components.push(text.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::InvalidPath(format!(
                    "path must be relative without traversal: {}",
                    path.display()
                )));
            }
        }
    }
    if components.is_empty() {
        return Err(Error::InvalidPath(format!(
            "path has no components: {}",
            path.display()
        )));
    }
    let logical = components.join("/");
    validate_logical_path(&logical)?;
    Ok(logical)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MigrationVersion {
    display: String,
    segments: Vec<u64>,
}

impl MigrationVersion {
    fn normalized_display(&self) -> String {
        self.segments
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }
}

impl Ord for MigrationVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.segments.cmp(&other.segments)
    }
}

impl PartialOrd for MigrationVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_migration_version(file_name: &str) -> Result<Option<MigrationVersion>> {
    let bytes = file_name.as_bytes();
    if bytes.len() < 2
        || !matches!(bytes[0], b'V' | b'v')
        || !(bytes[1].is_ascii_digit() || matches!(bytes[1], b'_' | b'.'))
    {
        return Ok(None);
    }
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".sql") {
        return Ok(None);
    }
    let separator = file_name.find("__").ok_or_else(|| {
        Error::InvalidInput(format!(
            "migration {file_name:?} starts with a version but lacks '__<description>.sql'"
        ))
    })?;
    let version_part = &file_name[1..separator];
    if version_part.is_empty() {
        return Err(Error::InvalidInput(format!(
            "migration {file_name:?} has an empty version"
        )));
    }
    let mut segments = Vec::new();
    let mut current = String::new();
    for ch in version_part.chars() {
        if ch == '.' || ch == '_' {
            if current.is_empty() {
                return Err(Error::InvalidInput(format!(
                    "migration {file_name:?} has an empty version segment"
                )));
            }
            segments.push(parse_version_segment(&current, file_name)?);
            current.clear();
        } else if ch.is_ascii_digit() {
            current.push(ch);
        } else {
            return Err(Error::InvalidInput(format!(
                "migration {file_name:?} has a non-numeric version segment"
            )));
        }
    }
    if current.is_empty() {
        return Err(Error::InvalidInput(format!(
            "migration {file_name:?} has a trailing version separator"
        )));
    }
    segments.push(parse_version_segment(&current, file_name)?);
    let description = &file_name[separator + 2..file_name.len() - 4];
    if description.is_empty() {
        return Err(Error::InvalidInput(format!(
            "migration {file_name:?} has an empty description"
        )));
    }
    while segments.len() > 1 && segments.last() == Some(&0) {
        segments.pop();
    }
    Ok(Some(MigrationVersion {
        display: version_part.to_string(),
        segments,
    }))
}

fn parse_version_segment(segment: &str, file_name: &str) -> Result<u64> {
    segment.parse::<u64>().map_err(|_| {
        Error::InvalidInput(format!(
            "migration {file_name:?} has an out-of-range version segment {segment:?}"
        ))
    })
}

fn diff_manifests(existing: &Manifest, current: &Manifest) -> Vec<String> {
    let mut details = Vec::new();
    if existing.dialect != current.dialect {
        details.push(format!(
            "dialect changed from {} to {}",
            existing.dialect, current.dialect
        ));
    }
    if existing.config != current.config {
        details.push("config changed".to_string());
    }
    if existing.format_dependencies != current.format_dependencies {
        details.push("format dependencies changed".to_string());
    }
    if existing.migrations != current.migrations {
        details.push("migration files or order changed".to_string());
    }
    if existing.seeds != current.seeds {
        details.push("seed files changed".to_string());
    }
    if existing.digests != current.digests && details.is_empty() {
        details.push("component digests changed".to_string());
    }
    details
}

fn entry_path(resource_dir: &Path, logical: &str) -> Result<PathBuf> {
    validate_logical_path(logical)?;
    Ok(resource_dir.join(logical))
}

fn read_limited_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let metadata = fs::metadata(path).map_err(io_error(path))?;
    if metadata.len() > max_bytes {
        return Err(Error::InvalidInput(format!(
            "{} is {} bytes, exceeding the {max_bytes}-byte limit",
            path.display(),
            metadata.len()
        )));
    }
    let mut file = File::open(path).map_err(io_error(path))?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = file.read(&mut buffer).map_err(io_error(path))?;
        if read == 0 {
            break;
        }
        if bytes.len() as u64 + read as u64 > max_bytes {
            return Err(Error::InvalidInput(format!(
                "{} exceeds the {max_bytes}-byte limit",
                path.display()
            )));
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok(bytes)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_error(parent))?;
    }
    fs::write(path, bytes).map_err(io_error(path))
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                fs::remove_dir_all(path).map_err(io_error(path))
            } else {
                fs::remove_file(path).map_err(io_error(path))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}
