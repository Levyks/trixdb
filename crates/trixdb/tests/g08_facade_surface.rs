//! The facade exports items, never the internals behind them (G08.C).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
const FACADE: &str = include_str!("../src/lib.rs");

/// Every `pub use ...;` statement of the facade root, on one line each.
fn reexports() -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in FACADE.lines() {
        let line = line.trim();
        if current.is_none() && !line.starts_with("pub use ") {
            continue;
        }
        let statement = current.get_or_insert_with(String::new);
        statement.push_str(line);
        statement.push(' ');
        if line.ends_with(';') {
            out.extend(current.take());
        }
    }
    out
}

#[test]
fn only_the_public_surface_crates_are_reexported() {
    let statements = reexports();
    assert!(!statements.is_empty());
    for statement in statements {
        let path = statement.trim_start_matches("pub use ");
        let root = path.split("::").next().unwrap_or_default();
        assert!(
            [
                "trixdb_core",
                "trixdb_sql",
                "trixdb_server_tns",
                "trixdb_server_mysql",
                "typed",
            ]
            .contains(&root),
            "facade re-exports an internal crate: {statement}"
        );
        assert!(!path.contains('*'), "glob re-export: {statement}");
    }
}

#[test]
fn no_renderer_or_wire_module_is_reexported() {
    for statement in reexports() {
        for module in ["::oracle", "::mysql", "::parser", "::dialect", "::session"] {
            assert!(
                !statement.contains(module),
                "facade re-exports an internal module: {statement}"
            );
        }
    }
}
