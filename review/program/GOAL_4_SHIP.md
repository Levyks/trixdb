# Goal 4 — Real Clients, IDEs, Java App, `boltffi` Embedding & Release

> **Prerequisite:** [GOAL_3_PERFORMANCE.md](GOAL_3_PERFORMANCE.md) complete.
> **Authoritative requirements:** [FINISH.md](../oracle/FINISH.md) §§5, 6, and 8.

## Scope
1. **Wire, real drivers & GUI IDEs (`FINISH.md` §5):**
   * Full regression pass across `ojdbc8` 21.1.0.0, `ojdbc11` 23.5.0.24.07, `python-oracledb` thin, ODP.NET managed, and `oracle-rs` (including cancellation barriers, slow clients, disconnect, and both `tokio` & `smol` runtimes).
   * Strict `MetaProbe` verification against Oracle.
   * Real DBeaver CE and DataGrip interactive verification with sanitized evidence.
   * Isolated disposable `abstraction.mdc` Java suite: 4 classes, 32/32 tests passing on two independently reset TrixDB runs + Oracle XE baseline.
2. **In-memory test fixture ergonomics (`FINISH.md` §6):**
   * Full `MemoryTemplate::fork()` verification + benchmarks (0/5k/50k/1M rows, 1/1000 tables) + compiling Rust doctest/example + Java ephemeral listener recipe.
3. **Multi-language in-process embedding (`trixdb-ffi` via `boltffi`):**
   * Add a dedicated `crates/trixdb-ffi` crate wrapping the **synchronous** `trixdb` facade with flat FFI DTOs (`FfiDatabase`, `FfiSession`, `FfiValue`, `FfiRow`, `FfiColumnMeta`).
   * Expose `start_tns_server(addr) -> u16` (spawning a self-contained background runtime inside the FFI crate) so Java/Kotlin/C#/Swift/Python test suites can boot an in-process Oracle-compatible DB in `<1ms` and connect unmodified JDBC/ODP.NET drivers.
4. **Distribution, DbSaci/Sybil alignment & release decisions (`FINISH.md` §8):**
   * Resolve Sybil `BindValue::RefCursor` / `tnswire` pin alignment.
   * Clean packaging checks (`no-default-features`, `tns`, `runtime-smol`, `tnswire` standalone with/without `tcps`), Windows + Linux validation, refreshed docs, and final evidence-based release decisions per component.
   * *(Note: MySQL network listener via `opensrv-mysql` / `mysqlwire` remains cleanly decoupled for a subsequent standalone milestone.)*
