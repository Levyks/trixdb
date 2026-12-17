//! Helpers for consuming `trixdb-migrations` from a Cargo `build.rs`.
//!
//! The consuming crate owns its resolved configuration map and format
//! dependency versions and decides where to include the generated resources.
//! `package_for_build_script` emits `cargo:rerun-if-changed` directives for
//! every input directory and file before staging the package under
//! `$OUT_DIR/<resource_root>`.

use std::path::{Path, PathBuf};

use crate::{Error, Manifest, MigrationInputs, Result, package};

/// Number of files in a directory tree that Cargo should watch. This is only
/// used to enumerate concrete files in addition to the directory paths.
fn collect_tree(root: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    let metadata = std::fs::symlink_metadata(root).map_err(|source| Error::Io {
        path: root.to_path_buf(),
        source,
    })?;
    if metadata.file_type().is_symlink() {
        return Err(Error::InvalidPath(format!(
            "symlinks are not allowed in build inputs: {}",
            root.display()
        )));
    }
    if metadata.is_file() {
        output.push(root.to_path_buf());
        return Ok(());
    }
    if metadata.is_dir() {
        output.push(root.to_path_buf());
        let mut entries = std::fs::read_dir(root)
            .map_err(|source| Error::Io {
                path: root.to_path_buf(),
                source,
            })?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|source| Error::Io {
                path: root.to_path_buf(),
                source,
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            collect_tree(&entry.path(), output)?;
        }
        return Ok(());
    }
    Ok(())
}

/// Return every path that should be emitted as `cargo:rerun-if-changed=...`.
///
/// This includes migration and seed directories plus their files, any explicit
/// `watch_paths` (for example config files), and each input path in a stable
/// sorted order.
pub fn rerun_if_changed_paths(inputs: &MigrationInputs) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    collect_tree(&inputs.migrations_dir, &mut paths)?;
    for dir in &inputs.seed_dirs {
        collect_tree(dir, &mut paths)?;
    }
    for file in &inputs.seed_files {
        paths.push(file.clone());
    }
    for watch in &inputs.watch_paths {
        collect_tree(watch, &mut paths)?;
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Return Cargo directives as strings without printing them. Useful in tests
/// and when a caller wants to merge directives into another build script.
pub fn rerun_directives(inputs: &MigrationInputs) -> Result<Vec<String>> {
    Ok(rerun_if_changed_paths(inputs)?
        .into_iter()
        .map(|path| format!("cargo:rerun-if-changed={}", path.display()))
        .collect())
}

/// Print `cargo:rerun-if-changed` directives and package the migration
/// resources under `out_dir/<resource_root>/`.
pub fn package_for_build_script(
    inputs: &MigrationInputs,
    out_dir: &Path,
    resource_root: &str,
) -> Result<Manifest> {
    for directive in rerun_directives(inputs)? {
        println!("{directive}");
    }
    package(inputs, out_dir, resource_root)
}

/// Directory containing the packaged resource tree for a build script.
pub fn packaged_resource_dir(out_dir: &Path, resource_root: &str) -> PathBuf {
    out_dir.join(resource_root)
}
