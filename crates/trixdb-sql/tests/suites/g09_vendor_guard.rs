//! G09 graph check: raw vendor errors may not appear in shared modules.
//!
//! A raw `DbError::Oracle` / `DbError::Mysql` carries a vendor number chosen
//! at the detection site. Shared producers must raise a structured condition
//! and let each frontend render it. This test fails when a raw vendor error is
//! constructed outside the places that may hold one, and when the old
//! cross-vendor number table returns.
//!
//! Permitted places:
//! - the frontend modules `dialect/oracle` and `dialect/mysql` (unbounded);
//! - `ORACLE_LANGUAGE`: modules that implement Oracle-only language features
//!   (SQL function library, JSON clauses, outer-join and recursive-WITH
//!   rewrites) and raise conditions that exist nowhere else;
//! - `REMAINING`: producers still to be migrated, with the condition each
//!   site is meant to become. Counts only go down.

use std::path::{Path, PathBuf};

/// Oracle-language implementation modules: raw errors are legal here until
/// the Oracle frontend becomes its own crate.
const ORACLE_LANGUAGE: &[(&str, usize)] = &[
    ("trixdb-sql/src/expr/oracle.rs", 4),
    ("trixdb-sql/src/expr/json.rs", 3),
    ("trixdb-sql/src/planner/rewrite.rs", 1),
    ("trixdb-sql/src/planner/recursive.rs", 1),
];

/// Remaining raw sites, by file, with the structured condition each will
/// become (see the G09-W1 hand-off for the per-site table).
const REMAINING: &[(&str, usize)] = &[
    // PL/SQL: named exceptions and RAISE_APPLICATION_ERROR stay frontend
    // errors; ZERO_DIVIDE, INVALID_NUMBER and numeric overflow become
    // DivisionByZero, InvalidNumber and NumericOverflow.
    ("trixdb-sql/src/plsql.rs", 48),
    // DDL: dozens of Oracle DDL diagnostics; DROP of a missing table becomes
    // DropTargetMissing.
    ("trixdb-sql/src/ddl.rs", 35),
    // Oracle-only PL/SQL function purity rule (ORA-14551).
    ("trixdb-sql/src/routine.rs", 2),
    // Account management and admission belong to the authorization work.
    ("trixdb-sql/src/account.rs", 1),
    ("trixdb-sql/src/session/admission.rs", 2),
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if name != "tests" && name != "target" {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Production source files of every crate, as `crate/src/...` paths.
fn all_sources() -> Vec<(String, String)> {
    let root = crates_dir();
    let mut files = Vec::new();
    for krate in std::fs::read_dir(&root).unwrap() {
        let src = krate.unwrap().path().join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    files
        .into_iter()
        .map(|path| {
            let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            (rel, std::fs::read_to_string(&path).unwrap())
        })
        .collect()
}

/// Production code: comment lines and everything from the first
/// `#[cfg(test)]` module on are not part of it.
fn code(text: &str) -> String {
    let text = text.split("#[cfg(test)]").next().unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Constructions or matches of a raw vendor error carrying a number.
fn raw_sites(text: &str) -> usize {
    let text = code(text);
    let mut count = 0;
    for needle in ["DbError::Oracle", "DbError::Mysql"] {
        count += text.matches(needle).count();
    }
    count
}

#[test]
fn raw_vendor_errors_stay_in_frontends_and_the_enumerated_remainder() {
    let mut failures = Vec::new();
    for (path, text) in all_sources() {
        let n = raw_sites(&text);
        if n == 0 {
            continue;
        }
        let in_frontend = path.starts_with("trixdb-sql/src/dialect/oracle/")
            || path.starts_with("trixdb-sql/src/dialect/mysql/")
            // The enum definition itself.
            || path == "trixdb-core/src/error.rs";
        if in_frontend {
            continue;
        }
        let allowed = ORACLE_LANGUAGE
            .iter()
            .chain(REMAINING)
            .find(|(file, _)| *file == path)
            .map(|(_, max)| *max);
        match allowed {
            Some(max) if n <= max => {}
            Some(max) => failures.push(format!("{path}: {n} raw vendor errors, at most {max} allowed")),
            None => failures.push(format!("{path}: {n} raw vendor errors in a shared module")),
        }
    }
    assert!(
        failures.is_empty(),
        "raw vendor errors outside the permitted places:\n{}",
        failures.join("\n")
    );
}

#[test]
fn no_vendor_number_table_remains_in_core() {
    assert!(!crates_dir().join("trixdb-core/src/codes.rs").exists());
    for (path, text) in all_sources() {
        let text = code(&text);
        assert!(!text.contains("codes::oracle"), "{path} uses the removed Oracle table");
        assert!(!text.contains("codes::mysql"), "{path} uses the removed MySQL table");
    }
}

#[test]
fn renderers_never_read_the_other_vendors_number() {
    let root = crates_dir().join("trixdb-sql/src/dialect");
    for (dir, forbidden) in [("oracle", "Mysql {"), ("mysql", "Oracle {")] {
        let mut files = Vec::new();
        sources(&root.join(dir), &mut files);
        for path in files {
            let text = code(&std::fs::read_to_string(&path).unwrap());
            for line in text.lines() {
                if line.contains(forbidden) && line.contains("code") {
                    // Constructors in `raise.rs` build the dialect's own errors.
                    panic!(
                        "{} reads a vendor number of the other dialect: {line}",
                        path.display()
                    );
                }
            }
        }
    }
}

#[test]
fn no_string_matching_selects_a_protocol_error() {
    // The servers and the renderers choose numbers from the condition only.
    let root = crates_dir();
    let mut files = Vec::new();
    for dir in [
        "trixdb-sql/src/dialect",
        "trixdb-server-tns/src",
        "trixdb-server-mysql/src",
    ] {
        sources(&root.join(dir), &mut files);
    }
    for path in files {
        let text = code(&std::fs::read_to_string(&path).unwrap());
        for needle in [".to_string().contains(", ".message.contains(", "format!(\"{error}\").contains("] {
            assert!(
                !text.contains(needle),
                "{} selects behavior by matching error text: {needle}",
                path.display()
            );
        }
    }
}
