# TrixDB Agent Guide

TrixDB is a pure-Rust embedded OLTP SQL database with an Oracle-compatible TNS/TTI listener. The detailed design authority is the embedded database specification/plan supplied by the user; do not replace the engine with SQL translation or an external database.

## Workspace layout

- `trixdb-core`, `trixdb-storage`, `trixdb-catalog` and `trixdb-rowstore` hold shared types, storage, catalog and row access.
- `trixdb-dialect-oracle`, `trixdb-dialect-mysql`, `trixdb-ir`, `trixdb-planner`, `trixdb-executor` and `trixdb-engine` are partially extracted. Follow real callers in `trixdb-sql`, which still owns substantial binding, planning, execution and session code.
- `trixdb` is the embedded facade. `trixdb-server-tns` and `trixdb-server-mysql` are the wire adapters. `trixdb-difftest` contains the comparison harness.

## Hard rules

- Pure Rust only; no SQLite/duckdb/libsql or C/C++ storage dependency.
- Never translate SQL strings into another database dialect. Parse `sqlparser::ast` and execute it directly.
- Never use postcard/bincode/serde_json for KV keys; keys must use the order-preserving codec. Postcard is for row values/catalog values only.
- Do not hold redb write transactions across `.await` or across SQL statements. Physical writes go through the commit coordinator.
- The MySQL wire listener is `crates/trixdb-server-mysql` (opensrv-mysql on Tokio, feature `mysql`); see `review/oracle/ACCEPTANCE.md` for what it is verified against.

## Current assignment through G20

[Source implementation plan](review/architecture-v2/THROUGH-G20.md) and [live record](review/architecture-v2/results/THROUGH-G20.md) control this pass. Continue directly from `1f7e57a` or its descendants. Prefer one maintainable implementation per responsibility. Remove superseded paths, compatibility shims and campaign-specific naming as consumers migrate. Follow [production paths](review/architecture-v2/results/INTEGRATION.md) from actual callers and retain working prior changes. No Cargo commands, wrappers, metadata, dependency checker, compilers, builds, tests, benchmarks, formatting tools, servers or Docker. Use Git, file edits and source searches. The old progress checker accepted disconnected code and cannot establish completion. Breaking API changes and temporary build failures are accepted. Preserve real production behavior and replace owners in place. Defer all execution to a separate stabilization assignment.

## Verification after the source pass

For the v2 rewrite, start at [the roadmap](review/architecture-v2/README.md) and follow [the verification schedule](review/architecture-v2/VERIFY.md). On a new host follow [DESKTOP.md](review/architecture-v2/DESKTOP.md) first. Batch related edits and run focused behavioral checks during implementation. Consolidate workspace, strict lint, feature, driver and benchmark sweeps at campaign boundaries. Always test affected integrity, authorization and recovery invariants. Use the watchdog for Cargo from the TrixDB root, including in the separate benchmark workspace.

```sh
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-sql --features test-support --test integration -- cancel_budget:: g02_namespace::
```

The network integration tests use `oracle-rs`, Python `oracledb` thin mode, ODP.NET managed, and Oracle JDBC Thin against `Database::serve_tns("127.0.0.1:0")`; they require no Docker or external Oracle server. The JDBC probe uses `JAVA_HOME` or `PATH`, honors `TRIXDB_OJDBC_JAR`, and otherwise downloads pinned `ojdbc11` 23.5.0.24.07 into the ignored workspace `target/` directory. Both listeners default to catalog-only authentication (there is no default password): provision test accounts through an embedded owner session (`crates/trixdb/tests/support/accounts.rs` is the shared fixture) or explicitly request `development_loopback(..)`, which is refused on any socket not bound to a literal loopback address. Listeners are plaintext: no TLS, and a client that requires native encryption or checksumming is refused.

## Benchmarks

Embedded benchmark harnesses live in the separate `bench/` Cargo workspace so SQLite, GlueSQL, and DuckDB never become dependencies of the pure-Rust database crates. Use `python -B review/roadmap/check.py bench 1800 run --locked --release --bin sqlite_vs_trixdb -- --quick --out <unused-absolute-json-path>` for a smoke benchmark. See `bench/README.md` for methodology and committed baseline/optimized results.
