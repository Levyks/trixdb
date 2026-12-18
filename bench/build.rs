//! Captures the identity of the code being measured at build time, so a report
//! describes the binary that produced it even if the checkout moves on.
//!
//! Emits `G07_*` environment values consumed by `g07::manifest` via `env!`.
//! Nothing here changes how any benchmark is compiled.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(dir: &Path, program: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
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
    emit(
        &format!("{prefix}_REV"),
        &text(dir, "git", &["rev-parse", "HEAD"]),
    );
    // Untracked (not ignored) files count as dirtiness and enter the hash.
    let mut status = vec!["status", "--porcelain", "--untracked-files=all"];
    status.extend_from_slice(pathspec);
    let dirty = !text(dir, "git", &status).is_empty();
    emit(
        &format!("{prefix}_DIRTY"),
        if dirty { "true" } else { "false" },
    );
    let mut diff = vec!["diff", "HEAD", "--binary"];
    diff.extend_from_slice(pathspec);
    let mut bytes = run(dir, "git", &diff).unwrap_or_default();
    let mut others = vec!["ls-files", "--others", "--exclude-standard"];
    others.extend_from_slice(pathspec);
    for name in text(dir, "git", &others).lines() {
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
        bytes.extend(std::fs::read(dir.join(name)).unwrap_or_default());
    }
    emit(
        &format!("{prefix}_DIFF_SHA256"),
        &if bytes.is_empty() {
            String::new()
        } else {
            sha(&bytes)
        },
    );
    // Re-run when the checkout moves: HEAD, the index and the refs it points at.
    for what in ["HEAD", "index"] {
        let p = text(
            dir,
            "git",
            &["rev-parse", "--path-format=absolute", "--git-path", what],
        );
        if !p.is_empty() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    let head_ref = text(dir, "git", &["symbolic-ref", "-q", "HEAD"]);
    if !head_ref.is_empty() {
        let p = text(
            dir,
            "git",
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                &head_ref,
            ],
        );
        if !p.is_empty() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap().to_path_buf();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=overlay.json");
    println!("cargo:rerun-if-env-changed=G07_NOTE");
    for p in [
        "../crates",
        "../Cargo.toml",
        "../Cargo.lock",
        "Cargo.toml",
        "Cargo.lock",
        "src",
    ] {
        println!("cargo:rerun-if-changed={p}");
    }
    for v in [
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTFLAGS",
        "CARGO_PROFILE_RELEASE_LTO",
        "CARGO_PROFILE_RELEASE_CODEGEN_UNITS",
        "CARGO_PROFILE_RELEASE_OPT_LEVEL",
    ] {
        println!("cargo:rerun-if-env-changed={v}");
    }

    // Engine source under measurement: crates/ and the workspace manifest only.
    // The bench overlay and harness are described separately (G07_BENCH_* and
    // bench/overlay.json) so a dirty harness cannot hide behind clean engine files.
    repo_state(
        "G07_SRC",
        &root,
        &["--", "crates", "Cargo.toml", "Cargo.lock"],
    );
    repo_state("G07_BENCH", &root, &["--", "bench"]);
    let tnswire = root.parent().unwrap().join("tnswire");
    repo_state("G07_WIRE", &tnswire, &[]);
    emit(
        "G07_WIRE_PRESENT",
        if tnswire.exists() { "true" } else { "false" },
    );
    for (key, path) in [
        ("G07_ROOT_LOCK_SHA256", root.join("Cargo.lock")),
        ("G07_WIRE_LOCK_SHA256", tnswire.join("Cargo.lock")),
    ] {
        let bytes = std::fs::read(&path).unwrap_or_default();
        emit(
            key,
            &if bytes.is_empty() {
                "absent".to_string()
            } else {
                sha(&bytes)
            },
        );
    }

    let overlay = std::fs::read_to_string(manifest.join("overlay.json")).unwrap_or_default();
    emit(
        "G07_OVERLAY",
        &overlay.split_whitespace().collect::<Vec<_>>().join(" "),
    );

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    emit(
        "G07_RUSTC",
        &text(&root, &rustc, &["-vV"]).replace('\n', "; "),
    );
    emit("G07_PROFILE", &std::env::var("PROFILE").unwrap_or_default());
    emit(
        "G07_OPT_LEVEL",
        &std::env::var("OPT_LEVEL").unwrap_or_default(),
    );
    emit("G07_DEBUG", &std::env::var("DEBUG").unwrap_or_default());
    emit("G07_TARGET", &std::env::var("TARGET").unwrap_or_default());
    let mut features: Vec<String> = std::env::vars()
        .filter_map(|(k, _)| k.strip_prefix("CARGO_FEATURE_").map(|f| f.to_lowercase()))
        .collect();
    features.sort();
    emit("G07_FEATURES", &features.join(","));
    // Resolved dependency identity: the bench lock hash and the redb version it pins.
    let lock = std::fs::read(manifest.join("Cargo.lock")).unwrap_or_default();
    emit(
        "G07_LOCK_SHA256",
        &if lock.is_empty() {
            "absent".to_string()
        } else {
            sha(&lock)
        },
    );
    let lock_text = String::from_utf8_lossy(&lock);
    let mut redb = Vec::new();
    let mut lines = lock_text.lines();
    while let Some(l) = lines.next() {
        if l.trim() == "name = \"redb\"" {
            if let Some(v) = lines.next().and_then(|v| {
                v.trim()
                    .strip_prefix("version = ")
                    .map(|v| v.trim_matches('"').to_string())
            }) {
                redb.push(v);
            }
        }
    }
    emit(
        "G07_DEPS_REDB",
        &if redb.is_empty() {
            "not-in-lock".to_string()
        } else {
            redb.join(",")
        },
    );
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS")
        .unwrap_or_default()
        .replace('\u{1f}', " ");
    emit(
        "G07_RUSTFLAGS",
        &if flags.is_empty() {
            "none".to_string()
        } else {
            flags
        },
    );
    // [profile.<name>] from bench/Cargo.toml plus CARGO_PROFILE_* overrides; LTO is Cargo's default (off) when unset.
    let toml = std::fs::read_to_string(manifest.join("Cargo.toml")).unwrap_or_default();
    let header = format!("[profile.{}]", std::env::var("PROFILE").unwrap_or_default());
    let mut section = Vec::new();
    let mut inside = false;
    for l in toml.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == header;
        } else if inside && !t.is_empty() && !t.starts_with('#') {
            section.push(t.to_string());
        }
    }
    for (k, v) in std::env::vars().filter(|(k, _)| k.starts_with("CARGO_PROFILE_")) {
        section.push(format!("{k}={v}"));
    }
    let lto = section
        .iter()
        .find(|l| l.starts_with("lto") || l.contains("_LTO="))
        .cloned()
        .unwrap_or_else(|| "lto = default (thin-local, no cross-crate LTO)".into());
    emit(
        "G07_PROFILE_SETTINGS",
        &if section.is_empty() {
            "cargo defaults".to_string()
        } else {
            section.join("; ")
        },
    );
    emit("G07_LTO", &lto);
}
