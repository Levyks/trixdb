//! Captures the identity of the code being measured at build time, so a report
//! describes the binary that produced it even if the checkout moves on.
//!
//! Emits `G07_*` environment values consumed by `g07::manifest` via `env!`.
//! Nothing here changes how any benchmark is compiled.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(dir: &Path, program: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(program).args(args).current_dir(dir).output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn text(dir: &Path, program: &str, args: &[&str]) -> String {
    run(dir, program, args)
        .map(|b| String::from_utf8_lossy(&b).trim().to_string())
        .unwrap_or_default()
}

fn sha(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn emit(key: &str, value: &str) {
    println!("cargo:rustc-env={key}={}", value.replace('\n', " "));
}

fn repo_state(prefix: &str, dir: &Path, pathspec: &[&str]) {
    if !dir.join(".git").exists() && text(dir, "git", &["rev-parse", "--git-dir"]).is_empty() {
        emit(&format!("{prefix}_REV"), "");
        emit(&format!("{prefix}_DIRTY"), "unknown");
        emit(&format!("{prefix}_DIFF_SHA256"), "");
        return;
    }
    emit(&format!("{prefix}_REV"), &text(dir, "git", &["rev-parse", "HEAD"]));
    let mut status = vec!["status", "--porcelain", "--untracked-files=no"];
    status.extend_from_slice(pathspec);
    let dirty = !text(dir, "git", &status).is_empty();
    emit(&format!("{prefix}_DIRTY"), if dirty { "true" } else { "false" });
    let mut diff = vec!["diff", "HEAD", "--binary"];
    diff.extend_from_slice(pathspec);
    let bytes = run(dir, "git", &diff).unwrap_or_default();
    emit(&format!("{prefix}_DIFF_SHA256"), &if bytes.is_empty() { String::new() } else { sha(&bytes) });
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap().to_path_buf();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=overlay.json");
    println!("cargo:rerun-if-env-changed=G07_NOTE");

    // Engine source under measurement: crates/ and the workspace manifest only.
    // The bench overlay is described separately by bench/overlay.json.
    repo_state("G07_SRC", &root, &["--", "crates", "Cargo.toml", "Cargo.lock"]);
    let tnswire = root.parent().unwrap().join("tnswire");
    repo_state("G07_WIRE", &tnswire, &[]);
    emit("G07_WIRE_PRESENT", if tnswire.exists() { "true" } else { "false" });

    let overlay = std::fs::read_to_string(manifest.join("overlay.json")).unwrap_or_default();
    emit("G07_OVERLAY", &overlay.split_whitespace().collect::<Vec<_>>().join(" "));

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    emit("G07_RUSTC", &text(&root, &rustc, &["-vV"]).replace('\n', "; "));
    emit("G07_PROFILE", &std::env::var("PROFILE").unwrap_or_default());
    emit("G07_OPT_LEVEL", &std::env::var("OPT_LEVEL").unwrap_or_default());
    emit("G07_DEBUG", &std::env::var("DEBUG").unwrap_or_default());
    emit("G07_TARGET", &std::env::var("TARGET").unwrap_or_default());
    let mut features: Vec<String> = std::env::vars()
        .filter_map(|(k, _)| k.strip_prefix("CARGO_FEATURE_").map(|f| f.to_lowercase()))
        .collect();
    features.sort();
    emit("G07_FEATURES", &features.join(","));
    emit("G07_DEPS_REDB", "resolved-by-Cargo.lock");
}
