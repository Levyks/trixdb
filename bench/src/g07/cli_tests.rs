//! End-to-end checks of the `g07_compare` binary's exit codes. They run the
//! already built binary (see `binary`).

use crate::compare::testing::write_pairs;
use std::process::Command;

/// The binary under test. `cargo test` would build every bin of this package,
/// and several legacy probes do not compile (pre-existing), so the test uses
/// the already built `g07_compare` (build it with `build --release --bin g07_compare`,
/// or point G07_COMPARE_BIN at it).
fn binary() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("G07_COMPARE_BIN") {
        return p.into();
    }
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let exe = if cfg!(windows) {
        "g07_compare.exe"
    } else {
        "g07_compare"
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(profile)
        .join(exe);
    assert!(
        path.exists(),
        "build {} first: cargo build --bin g07_compare",
        path.display()
    );
    path
}

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(binary()).args(args).output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

#[test]
fn good_directory_compares_with_exit_zero() {
    let d = tempfile::tempdir().unwrap();
    write_pairs(d.path(), 5, 1.0, 2_000);
    let (code, out, err) = run(&["compare", "--dir", d.path().to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("claim allowed"), "{out}");
}

#[test]
fn regression_is_reported_and_can_fail_the_run() {
    let d = tempfile::tempdir().unwrap();
    write_pairs(d.path(), 5, 1.3, 2_000);
    let (code, out, _) = run(&[
        "compare",
        "--dir",
        d.path().to_str().unwrap(),
        "--fail-on-regression",
    ]);
    assert_eq!(code, 10);
    assert!(out.contains("CREDIBLE REGRESSIONS"), "{out}");
}

#[test]
fn missing_corrupt_and_short_inputs_exit_nonzero_with_a_clear_error() {
    let d = tempfile::tempdir().unwrap();
    let (code, _, err) = run(&[
        "compare",
        "--dir",
        d.path().join("absent").to_str().unwrap(),
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("missing result"), "{err}");

    write_pairs(d.path(), 4, 1.0, 2_000);
    let (code, _, err) = run(&["compare", "--dir", d.path().to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("at least 5 alternating pairs"), "{err}");

    std::fs::write(d.path().join("pair-00-baseline.json"), "{ not json").unwrap();
    let (code, _, err) = run(&[
        "compare",
        "--dir",
        d.path().to_str().unwrap(),
        "--exploratory",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("corrupt result"), "{err}");
}

#[test]
fn validate_rejects_a_foreign_schema() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("r.json");
    std::fs::write(&p, r#"{"schema_version": 7, "kind": "x"}"#).unwrap();
    let (code, _, err) = run(&["validate", p.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("schema mismatch"), "{err}");
}
