//! G09 graph check: raw vendor errors may not appear in shared modules.
//!
//! A raw `DbError::Oracle` / `DbError::Mysql` carries a vendor number chosen
//! at the detection site. Shared producers must raise a structured condition
//! and let each frontend render it. This test fails when a raw vendor error is
//! constructed outside the places that may hold one, and when the old
//! cross-vendor number table returns.
//!
//! Permitted places:
//! - the frontend crates `trixdb-dialect-oracle` and `trixdb-dialect-mysql`
//!   (unbounded);
//! - `ORACLE_LANGUAGE`: modules that implement Oracle-only language features
//!   (SQL function library, JSON clauses, outer-join and recursive-WITH
//!   rewrites) and raise conditions that exist nowhere else;
//! - no list of producers still to be migrated: every other module raises
//!   structured conditions only, and only `RAISE_USERS` may call the
//!   frontend `raise` constructors.

use std::path::{Path, PathBuf};

/// Oracle-language implementation modules: raw errors (and the module-local
/// helpers that build them) are legal here until the Oracle frontend becomes
/// its own crate. Caps are the actual counts; they only go down.
const ORACLE_LANGUAGE: &[(&str, usize)] = &[
    ("trixdb-ir/src/expr/oracle.rs", 18),
    ("trixdb-ir/src/expr/json.rs", 9),
    ("trixdb-sql/src/planner/rewrite.rs", 11),
    ("trixdb-sql/src/planner/recursive.rs", 7),
];

/// Modules that implement Oracle- or MySQL-language statements and may call
/// the frontend `raise` constructors. Every other module is shared and must
/// raise a structured condition: a `raise` import from shared code would be a
/// dependency cycle once the frontends are crates.
/// Each carries the number of `raise::` call sites it has today; the count
/// only goes down, so a new vendor-numbered constructor cannot be used from
/// these modules unnoticed.
const RAISE_USERS: &[(&str, usize)] = &[
    ("trixdb-sql/src/ddl.rs", 12),
    ("trixdb-sql/src/plsql.rs", 44),
    ("trixdb-sql/src/account.rs", 1),
    ("trixdb-sql/src/mysql_vars.rs", 1),
    ("trixdb-sql/src/session/admission.rs", 1),
    ("trixdb-sql/src/session/block.rs", 1),
    ("trixdb-sql/src/session/execute.rs", 2),
    ("trixdb-sql/src/session/mysql_stmt.rs", 3),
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

/// Production code: comment lines and `#[cfg(test)]` modules (matched by
/// braces) are not part of it; production code after a test module still is.
fn code(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..at]);
        let after = &rest[at + "#[cfg(test)]".len()..];
        // Skip the attributed item: a block `{ .. }` or a `;` item.
        let mut depth = 0usize;
        let mut end = after.len();
        for (i, c) in after.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                ';' if depth == 0 => {
                    end = i + 1;
                    break;
                }
                _ => {}
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Constructions or matches of a raw vendor error, plus calls of the helper
/// constructors modules use to build one.
fn raw_sites(text: &str) -> usize {
    let text = code(text);
    let mut count = 0;
    for needle in ["DbError::Oracle", "DbError::Mysql"] {
        count += text.matches(needle).count();
    }
    for helper in ["oracle(", "ora(", "my(", "json_error("] {
        for line in text.lines() {
            if line.contains("fn ") {
                continue;
            }
            let mut from = 0;
            while let Some(at) = line[from..].find(helper) {
                let start = from + at;
                let boundary = line[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '.')));
                if boundary {
                    count += 1;
                }
                from = start + helper.len();
            }
        }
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
        let in_frontend = path.starts_with("trixdb-dialect-oracle/src/")
            || path.starts_with("trixdb-dialect-mysql/src/")
            // The enum definition itself.
            || path == "trixdb-core/src/error.rs";
        if in_frontend {
            continue;
        }
        let allowed = ORACLE_LANGUAGE
            .iter()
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
fn shared_modules_do_not_depend_on_the_frontend_raise_constructors() {
    let mut failures = Vec::new();
    for (path, text) in all_sources() {
        if path.starts_with("trixdb-dialect-oracle/src/")
            || path.starts_with("trixdb-dialect-mysql/src/")
        {
            continue;
        }
        let text = code(&text);
        if let Some((_, cap)) = RAISE_USERS.iter().find(|(file, _)| *file == path) {
            let used = text.matches("raise::").count();
            if used > *cap {
                failures.push(format!("{path}: {used} raise:: call sites, at most {cap} allowed"));
            }
            continue;
        }
        for needle in ["oracle::raise", "mysql::raise", "raise::"] {
            if text.contains(needle) {
                failures.push(format!("{path} uses a frontend raise constructor ({needle})"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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
    let root = crates_dir();
    for (dir, forbidden) in [
        ("trixdb-dialect-oracle/src", "Mysql {"),
        ("trixdb-dialect-mysql/src", "Oracle {"),
    ] {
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
        "trixdb-dialect-oracle/src",
        "trixdb-dialect-mysql/src",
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
