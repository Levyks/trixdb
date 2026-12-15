# TrixDB Agent Guide

TrixDB is a pure-Rust embedded OLTP SQL database with an Oracle-compatible TNS/TTI listener. The detailed design authority is the embedded database specification/plan supplied by the user; do not replace the engine with SQL translation or an external database.

## Workspace layout

- `crates/trixdb-core`: canonical `Value`, `DataType`, `Row`, `ColumnMeta`, partition metadata, and `DbError` / protocol error-code mapping.
- `crates/trixdb-storage`: order-preserving key codec, `OrderedKv` implementations (`InMemoryKv`, `RedbKv`), MVCC transaction merge, savepoints, and group commit.
- `crates/trixdb-sql`: catalog, Oracle-dialect parsing/binding/planning/execution, transactions, virtual dictionary tables, interval partitioning and retention.
- `crates/trixdb-server-tns`: thin conversion/session adapter between `trixdb-sql` and the sibling `tnswire` crate.
- `crates/trixdb`: embedded facade (`Database::open`, `Database::in_memory`, sessions, `serve_tns`).

## Hard rules

- Pure Rust only; no SQLite/duckdb/libsql or C/C++ storage dependency.
- Never translate SQL strings into another database dialect. Parse `sqlparser::ast` and execute it directly.
- Never use postcard/bincode/serde_json for KV keys; keys must use the order-preserving codec. Postcard is for row values/catalog values only.
- Do not hold redb write transactions across `.await` or across SQL statements. Physical writes go through the commit coordinator.
- The MySQL wire listener is `crates/trixdb-server-mysql` (opensrv-mysql on Tokio, feature `mysql`); see `review/oracle/ACCEPTANCE.md` for what it is verified against.

## Architecture work

Read the [current queue](review/architecture-v2/README.md) before starting. The earlier G03–G20 sprint report is superseded. For supervised work through G20, read [SUPERVISOR.md](review/architecture-v2/SUPERVISOR.md) for roles, reviews and acceptance, then [THROUGH-G20.md](review/architecture-v2/THROUGH-G20.md) for scope and lightweight checks. The prototype recovery has already been applied. The [completion rules](review/architecture-v2/EVIDENCE.md) govern full qualification. Replace behavior in place and migrate production callers. Keep one public API. The roadmap name belongs in planning documents only. Internal file formats may carry explicit versions.

## Verification

For the v2 rewrite, start at [the roadmap](review/architecture-v2/README.md) and follow [the verification schedule](review/architecture-v2/VERIFY.md). On a new host follow [DESKTOP.md](review/architecture-v2/DESKTOP.md) first. Batch related edits and run focused behavioral checks during implementation. Consolidate workspace, strict lint, feature, driver and benchmark sweeps at campaign boundaries. Always test affected integrity, authorization and recovery invariants. Use the watchdog for Cargo from the TrixDB root, including in the separate benchmark workspace.

```sh
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-sql --features test-support --test integration -- cancel_budget:: g02_namespace::
```

The network integration tests use `oracle-rs`, Python `oracledb` thin mode, ODP.NET managed, and Oracle JDBC Thin against `Database::serve_tns("127.0.0.1:0")`; they require no Docker or external Oracle server. The JDBC probe uses `JAVA_HOME` or `PATH`, honors `TRIXDB_OJDBC_JAR`, and otherwise downloads pinned `ojdbc11` 23.5.0.24.07 into the ignored workspace `target/` directory. Both listeners default to catalog-only authentication (there is no default password): provision test accounts through an embedded owner session (`crates/trixdb/tests/support/accounts.rs` is the shared fixture) or explicitly request `development_loopback(..)`, which is refused on any socket not bound to a literal loopback address. Listeners are plaintext: no TLS, and a client that requires native encryption or checksumming is refused.

## Benchmarks

Embedded benchmark harnesses live in the separate `bench/` Cargo workspace so SQLite, GlueSQL, and DuckDB never become dependencies of the pure-Rust database crates. Use `python -B review/roadmap/check.py bench 1800 run --locked --release --bin sqlite_vs_trixdb -- --quick --out <unused-absolute-json-path>` for a smoke benchmark. See `bench/README.md` for methodology and committed baseline/optimized results.
