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

## Verification

Use targeted package commands while sibling crates are under active development. Always bound test/build invocations with an external timeout or watcher; a hung executor test can otherwise accumulate large amounts of memory:

```sh
cargo test -p trixdb-core
cargo test -p trixdb-storage
cargo test -p trixdb-sql
cargo test -p trixdb-server-tns
cargo test -p trixdb
cargo clippy --workspace --all-targets -- -D warnings
```

The network integration tests use `oracle-rs`, Python `oracledb` thin mode, ODP.NET managed, and Oracle JDBC Thin against `Database::serve_tns("127.0.0.1:0")`; they require no Docker or external Oracle server. The JDBC probe uses `JAVA_HOME` or `PATH`, honors `TRIXDB_OJDBC_JAR`, and otherwise downloads pinned `ojdbc11` 23.5.0.24.07 into the ignored workspace `target/` directory. The default development wire password is `trixdb` unless explicit `TnsOptions` credentials are supplied.

## Benchmarks

Embedded benchmark harnesses live in the separate `bench/` Cargo workspace so SQLite, GlueSQL, and DuckDB never become dependencies of the pure-Rust database crates. Use `cargo run --release -- --quick` from `bench/` for a smoke benchmark, `cargo run --release -- --out results.json` for the default comparison, and `cargo run --release --bin trixdb_phase_probe -- memory|file` for phase-level trixdb timings. See `bench/README.md` for methodology and committed baseline/optimized results.
