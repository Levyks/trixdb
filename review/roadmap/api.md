# Public API decisions for the first release

[Implementation prompt](../../IMPLEMENT.md) · [Queue](../../ROADMAP.md)

The owner authorizes breaking changes. This document sets the target where baseline examples and earlier designs disagree. Apply each decision during the indicated ID. No separate API rewrite phase. Keep intermediate changes buildable by updating callers with each change.

## F1 and D1 — a small embedded facade

F1 can land with the current session spelling so the [tested prototype](template_lab.py) is easy to follow. At D1 update the application-facing examples, tests and callers to the following target. Expose these names directly from `trixdb`. Default builds are embedded-only. `features = ["tns"]` enables the listener.

```rust
use trixdb::{Database, DbError, MemoryTemplate, SessionConfig, Value};

async fn make_template() -> Result<MemoryTemplate, DbError> {
    let db = Database::in_memory()?;
    let mut s = db.session();
    s.execute("CREATE TABLE items(id INTEGER PRIMARY KEY)", &[]).await?;
    s.execute("INSERT INTO items VALUES (:1)", &[Value::Int64(1)]).await?;
    s.commit().await?;
    db.memory_template()
}

async fn test_example(base: &MemoryTemplate) -> Result<(), DbError> {
    let db = base.fork()?;
    let mut app = db.session();
    app.execute("INSERT INTO items VALUES (2)", &[]).await?;
    app.commit().await?;
    let mut other = db.session_with(SessionConfig::mysql());
    let mut rows = other.query("SELECT id FROM items ORDER BY id", &[]).await?;
    assert_eq!(rows.fetch(10, 4096).await?.len(), 2);
    rows.close().await
}
```

* Keep `Database::in_memory()`, `Database::open(path)`, `Database::in_memory_with_options(options)` and `Database::open_with_options(path, options)`. Keep the explicit options paths for real maintenance and durability choices. Use `Database::session()` for the default Oracle profile and `session_with(config)` for explicit configuration. Replace `oracle_session()` and the old one-argument facade `session(config)`. SQL engine internals may accept explicit config directly. One session per mutable transaction context. No hidden global session.
* Clone shares a live database by design. `memory_template()` freezes committed state. `MemoryTemplate::fork()` opens an independent database with janitor disabled. Keep `fork_with_options` for maintenance tests and `fork_in_memory` for a one-off child. No mutable reset or `clone_in_memory` alias.
* Remove public `Database::engine`, `Database::from_storage*` and wholesale `core`, `sql`, `storage` and `Engine` re-exports. Keep custom engine construction in the lower-level crate. Move tests of internal operations to their owning crate or use direct dev dependencies. Export only ordinary application-facing types, including `EngineOptions`, `RedbDurability`, row/value/description types and structured errors. Change `bench/src/engines.rs` to import durability directly. Give `bench/src/bin/trixdb_phase_probe.rs` explicit benchmark dependencies on SQL/storage for parser and codec microbenchmarks. No exposure of a writable KV or catalog through a live application handle.
* Keep `sync`, deterministic manual retention and explicit transaction/savepoint operations. Dropping an uncommitted session discards pending transactional writes. No implicit commit on Rust drop. Independent sequence allocation and Oracle logoff have their own documented rules.
* In D1, keep project-required protocol code mappings organized under `trixdb-core` in dedicated mapping modules. Remove vendor methods on the semantic error type. Use functions at the adapter boundary, e.g. `trixdb_core::codes::oracle(&error)`. Keep the numeric mapping tests for both vendors and structured variants for commit certainty. No matching on error text.

## P2 and P3 — one execution model

Use the `Execution`, `Outcome`, `MutationResult`, `Prepared` and `QueryCursor` contracts in [P2](06-performance.md#p2). Make query results lazy by default. Implement a single bound execution pipeline. The table lists async operations and their successful return types. All operations return `Result<_, DbError>`.

| Session call | Success | Contract |
|---|---|---|
| `execute(sql, binds)` | `Execution` | One statement, any supported result kind. Text uses the bounded cache. |
| `query(sql, binds)` | `QueryCursor` | SELECT convenience. Check kind before execution, reject mutations even with RETURNING. |
| `prepare(sql)` | `Prepared` | Explicit reusable handle with synchronous `describe()`. |
| `execute_prepared(&stmt, binds)` | `Execution` | Same outcome as text, no repeated SQL parsing. |
| `execute_many(&stmt, rows)` | `MutationResult` | Atomic batch with explicit failure index. |

`Execution` carries status and one typed outcome. Use `Outcome::Rows(cursor)` even for empty SELECT. Provide `QueryCursor::columns()`, bounded `fetch(max_rows, max_bytes)`, `close()` and explicit `collect()` for callers who intentionally want all remaining rows. Positive-size fetch returns an empty vector only at EOF. Make close idempotent at the resource level, including after EOF or cancellation. Bounded cursor internals and lifetime are specified in P3. Do not keep eager `ExecResult`, `QueryResult`, `run` or a second executor for old callers. During P2 a buffered cursor can implement the new contract until P3 removes internal eagerness. Update the TNS adapter and benchmark consumption in P2 too. Keep later wire protocol changes in W1–W3.

## W1–W3 — coordinated breaking changes

Keep `serve_tns` (catalog-only authentication; loopback development access is the explicit `TnsOptions::development_loopback`) and `serve_tns_with_options` for explicit options under the feature. Expose `local_addr`, `stop_accepting` and `shutdown(grace).await?` with a result-bearing report. Use `Duration::ZERO` for immediate cancellation. Remove the ambiguous `stop()` and fix tests to check shutdown. In tnswire converge on a single session contract. Convert the mock, TrixDB adapter and both DbSaci backends together. Share only the Oracle-facing request, response, bind, codec and server machinery. Preserve real client interoperability. Avoid long-lived adapters or parallel interfaces for old Rust callers.

## R1 — prove the API is usable

1. Compile the example above as a doctest with the embedded-only feature set. Also exercise explicit prepare, two different bind sets, an empty result, mutation counts, rollback, an early-closed cursor and a child surviving parent drop. Run one standalone consumer depending only on trixdb and its async runtime. It must not import engine internals.
2. Compile driver tests with `--features tns` and assert they actually ran. Check default dependencies with the D1 commands. Run clippy with and without TNS. Verify the bench workspace builds against the same checkout. An old baseline probe is allowed to require its recorded revision.
3. Search production crates, tests, examples, README and benchmark code for removed symbols and stale instructions. Exclude historical review files. Require a reason tied to a real call site for every public helper. Count allocations and bytes on point lookup and first fetch so ergonomics never hide eager loading or repeated cloning.
