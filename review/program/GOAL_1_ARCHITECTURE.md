# Goal 1 — Stabilize, Sync Core, Modular Planner/Executor & Runtime-Agnostic `tnswire`

> **Primary objective:** Establish a clean, fast, maintainable foundation before expanding Oracle SQL/PLSQL (Goal 2) and running the full SQLite performance program (Goal 3).
> **Non-negotiable rules from [FINISH.md](../oracle/FINISH.md):** Never fake compatibility, never weaken assertions, use `python -B review/roadmap/check.py` for all Cargo commands, keep [ACCEPTANCE.md](../oracle/ACCEPTANCE.md) updated with exact commits/commands/results, and do not kill unrelated user processes or push/publish without explicit request.

---

## Stage 1.0 — Verify `49d100f` & Close Remaining Audit Repair Queue

Before refactoring, establish a rock-solid green baseline:

1. **Full workspace verification on `49d100f`:**
   * Run the full workspace test suite (`trixdb-core`, `trixdb-storage`, `trixdb-sql`, `trixdb-server-tns`, `trixdb`) and `tnswire` tests via `check.py`. Fix any regression introduced by `49d100f`.
2. **Finish remaining `FINISH.md` §2 repair queue items:**
   * **Structured error codes:** Replace `TypeMismatch` string-wrapped Oracle codes (`1427`, `913`, `1791`, etc.) with structured `DbError` variants mapped cleanly to both `oracle_code()` and `mysql_code()`.
   * **Correlated subquery per-row replanning:** Remove redundant per-row analysis/replanning where safe while preserving single-statement read view.
   * **Remaining `audit-b10419b` correctness items:**
     * Stable user/namespace identity (creating `AAA.Z` must not renumber existing users).
     * Separate constraint provenance from indexes (`CREATE UNIQUE INDEX` must not invent a `U` constraint).
     * MySQL embedded fixes from `independent.rs` (`VIEWS` columns, `SHOW CREATE TABLE` defaults/indexes, `DATE` discarding time, `DATETIME(6)` preserving fractions, `CONNECT BY` returning dialect error instead of internal error 600).
     * Incremental, memory-bounded `ConnectByExec` (passing the 4 KiB `LEVEL <= 1000 FETCH FIRST 1 ROW ONLY` test).
3. Commit cleanly once all Stage 1.0 tests are green.

---

## Stage 1.1 — True Synchronous Core (`trixdb-storage` + `trixdb-sql`)

Remove `tokio` completely from `trixdb-storage` and `trixdb-sql`. Both `redb` and the Volcano executor are already synchronous; eliminating fake-async removes runtime lock-in, simplifies `boltffi`/JNI embedding, prevents blocking Tokio worker threads on disk I/O, and cuts per-op latency on in-memory workloads.

### Required Changes
1. **`trixdb-storage` (zero `tokio` dependency):**
   * Replace `tokio::sync::{mpsc, oneshot, watch}` in `txn.rs` with `std::sync` (or lightweight `crossbeam-channel` / `std::sync::mpsc` + `Condvar`).
   * Run the Group Commit Coordinator on a dedicated `std::thread` (already partially threaded; remove all `async`/`.await` from `Transaction`, `CommitWaiter`, `Storage`, and `RedbKv`).
   * Add an **inline uncontended fast path** for single-writer commits (especially on `InMemoryKv`) so an uncontended writer avoids unnecessary thread wakeups while preserving full group commit under concurrency.
   * Keep `CommitWaiter::wait(&mut self)` (blocking) and `CommitWaiter::try_settle(&mut self)` (non-blocking) with identical cancellation/unknown-outcome guarantees.
2. **`trixdb-sql` (zero `tokio` dependency):**
   * Make `Session::execute`, `Session::query`, `Session::prepare`, `Session::execute_prepared`, `Session::commit`, `Session::rollback`, and `Engine` methods **100% synchronous**.
   * Run the optional background retention janitor on a lightweight `std::thread` sleeping on `Condvar::wait_timeout` (waking immediately on `Engine` drop—no Tokio runtime required).
3. **`trixdb` facade & `trixdb-server-tns`:**
   * `trixdb` embedded API becomes synchronous (`sess.execute(...)`, `sess.query(...)`, `sess.commit()`, etc.) with **zero `tokio` dependency** when `default-features = false` (no `tns` feature)!
   * `trixdb-server-tns` bridges async network sessions to the sync `Engine` via a blocking-pool / runtime spawn-blocking hook so heavy queries and `redb` disk I/O never stall async network I/O threads.
4. **Verification:**
   * `cargo tree -p trixdb-storage` and `cargo tree -p trixdb-sql` MUST show **zero `tokio` crates**.
   * `cargo check -p trixdb --no-default-features` MUST compile with **zero `tokio` crates**.
   * Re-run full concurrency, recovery, cancellation, and `memory_template` test suites.

---

## Stage 1.2 — De-Monolith `trixdb-sql` & Separate `LogicalPlan` IR

Break up the 2,300–3,500 line monoliths so Goal 2 (`(+)` joins, `WITH`, analytics, PL/SQL) and Goal 3 (cost-based join selection, compiled prepared plans) can be built cleanly without regressions.

### Target Module Structure
1. **Split large files into cohesive submodules:**
   * `planner/` (`mod.rs`, `bind.rs`, `logical.rs`, `optimize.rs`, `physical.rs`, `access_path.rs`, `subquery.rs`)
   * `executor/` (`mod.rs`, `scan.rs`, `join.rs`, `agg.rs`, `sort.rs`, `filter.rs`, `connect_by.rs`, `dml.rs`)
   * `expr/` (`mod.rs`, `bind.rs`, `eval.rs`, `functions.rs`, `coerce.rs`)
   * `session/` (`mod.rs`, `execute.rs`, `prepared.rs`, `txn.rs`)
   * `rowstore/` (`mod.rs`, `encode.rs`, `scan.rs`, `mutate.rs`)
2. **Introduce an explicit `LogicalPlan` → `PhysicalPlan` → `Executor` boundary:**
   * **Binder:** `sqlparser::ast::Statement` → typed `LogicalPlan` (all name resolution, dialect rules, view expansion, and type coercion happen here—zero storage or `Executor` coupling).
   * **Optimizer:** `LogicalPlan` → `LogicalPlan` (constant folding, predicate pushdown, partition pruning) → `PhysicalPlan` (PK lookup, index range scan, covering scan, merge/hash/NL join selection, limit/rownum placement).
   * **Executor Builder:** `PhysicalPlan` → `Box<dyn Executor>` (purely mechanical instantiation).
3. **Constraint:** Pure structural refactor with behavioral parity—every existing test must pass unchanged.

---

## Stage 1.3 — Zero-Alloc `RowBuf` Volcano Executor Foundation

Eliminate per-row `Vec<Value>` heap allocations across the execution pipeline.

### Required Design
1. Introduce `RowBuf` (reusable caller-owned row buffer holding `Vec<Value>` with `clear()`/`resize()` reuse and optional scratch byte buffer).
2. Update the internal `Executor` trait:
   ```rust
   pub trait Executor: Send {
       fn schema(&self) -> &[ColumnMeta];
       /// Populate `out` with the next row. Returns `Ok(true)` if a row was
       /// produced, `Ok(false)` at EOF. Reuses `out`'s existing capacity.
       fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError>;
   }
   ```
3. Update scan/filter/project/join/aggregate operators to reuse internal `RowBuf` scratch slots rather than allocating a fresh `Row` per tuple.
4. Provide borrowed/projected decoding in `rowstore` (`decode_projected_into(bytes, &[col_indices], &mut RowBuf)`) so scans skip deserializing unused columns.
5. Keep public `QueryCursor::fetch` / `into_rows()` ergonomic (cloning/draining from `RowBuf` only at the materialization boundary).

---

## Stage 1.4 — Runtime-Agnostic `tnswire` (`tokio` + `smol`)

Make `../tnswire` independent of any single async runtime while keeping `tokio` as the default feature for seamless DbSaci compatibility.

### Required Design
1. **Replace `tokio` primitives in `tnswire`'s 4 async files (`tns.rs`, `tls.rs`, `contract.rs`, `server.rs`):**
   * Stream I/O: generic over `futures_io::AsyncRead + futures_io::AsyncWrite + Unpin + Send`.
   * Sync primitives: `event-listener` (replacing `tokio::sync::Notify`), `async-channel` (replacing `tokio::sync::mpsc`), `async-lock` (replacing `tokio::sync::Semaphore`).
   * TLS (`tcps` feature): `futures-rustls` (works identically over `futures_io` on both `tokio` and `smol`!).
2. **Define a small `AsyncRuntime` trait in `tnswire::runtime`:**
   ```rust
   pub trait AsyncRuntime: Send + Sync + Clone + 'static {
       type Stream: futures_io::AsyncRead + futures_io::AsyncWrite + Unpin + Send + 'static;
       type Listener: AsyncTcpListener<Stream = Self::Stream> + Send + 'static;
       type JoinHandle<T: Send + 'static>: Future<Output = Result<T, TaskJoinError>> + Send + 'static;

       fn bind(&self, addr: &str) -> impl Future<Output = std::io::Result<Self::Listener>> + Send;
       fn spawn<F>(&self, fut: F) -> Self::JoinHandle<F::Output>
       where
           F: Future + Send + 'static,
           F::Output: Send + 'static;
       fn sleep(&self, dur: Duration) -> impl Future<Output = ()> + Send;
       fn spawn_blocking<F, R>(&self, f: F) -> Self::JoinHandle<R>
       where
           F: FnOnce() -> R + Send + 'static,
           R: Send + 'static;
   }
   ```
3. **Feature-gated runtime adapters:**
   * `runtime-tokio` *(default)*: thin adapter wrapping `tokio::net`, `tokio::spawn`, `tokio::time::sleep`, `tokio::task::spawn_blocking`, and `tokio_util::compat::TokioAsyncReadCompatExt` (or `futures-io` shim).
   * `runtime-smol`: thin adapter wrapping `smol::net`, `smol::spawn`, `smol::Timer::after`, and `smol::unblock`.
   * Keep `#[cfg(feature = "runtime-tokio")]` convenience entrypoints (`serve(...)`) so existing DbSaci/TrixDB callers stay ergonomic, plus `serve_with_runtime(runtime, ...)` for `smol` or custom runtimes.
4. **Update `trixdb-server-tns` & `trixdb`:**
   * Support both `runtime-tokio` (default with `tns`) and `runtime-smol` (`serve_tns_with_runtime`).
5. **Verification:**
   * `tnswire` compiles & passes tests with `--no-default-features --features runtime-smol` (zero `tokio` in `cargo tree`!) AND with default `runtime-tokio,tcps`.
   * End-to-end test proving `trixdb` serves an Oracle client (`oracle-rs`) on **both** `tokio` and `smol`!

---

## Goal 1 Exit Criteria

- [ ] Full workspace tests green (`trixdb`, `tnswire`, `no-default-features`, `tns`, `test-support`).
- [ ] Zero Clippy warnings across all crates and feature combinations.
- [ ] Zero `tokio` in `cargo tree` for `trixdb-storage`, `trixdb-sql`, `trixdb --no-default-features`, and `tnswire --no-default-features --features runtime-smol`.
- [ ] `planner.rs`, `executor.rs`, `expr.rs`, `session.rs`, `rowstore.rs` split into clean modules with an explicit `LogicalPlan` → `PhysicalPlan` → `Executor` boundary.
- [ ] `RowBuf` reusable executor & projected decoding active and tested.
- [ ] All `audit-b10419b` defects closed with permanent regression tests.
- [ ] Quick sanity benchmark comparing post-Goal-1 vs `review/oracle/PERFORMANCE.md` baseline (confirming no regression and documenting early sync + `RowBuf` gains).
- [ ] [ACCEPTANCE.md](../oracle/ACCEPTANCE.md) updated with exact commits, commands, and evidence.
