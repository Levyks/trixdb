# TrixDB Orchestration Program — Path to Perfection

This directory splits the full [FINISH.md](../oracle/FINISH.md) program plus foundational architecture upgrades into **four focused, verifiable `/goal` milestones**.

## Why 4 Focused Goals Instead of One Monolith?

1. **Architecture before expansion:** `trixdb-sql` currently has 3,000+ line monoliths (`planner.rs`, `executor.rs`, `session.rs`) and `trixdb-storage`/`trixdb-sql` depend on `tokio/full` even though `redb` and the Volcano executor are synchronous. Adding `(+)` joins, `WITH`, analytics, PL/SQL, and 14 performance optimizations *before* fixing those foundations creates compounding complexity and bugs.
2. **Clean checkpoints:** Each goal ends with a green workspace, zero clippy warnings, updated [ACCEPTANCE.md](../oracle/ACCEPTANCE.md), and concrete evidence—preventing context-compaction drift.
3. **Zero loss of rigor:** Every single requirement in [FINISH.md](../oracle/FINISH.md) is preserved across Goals 1–4.

## Milestone Sequence

| Goal | Spec File | Focus | Key Exit Gate |
| :--- | :--- | :--- | :--- |
| **Goal 1** | [GOAL_1_ARCHITECTURE.md](GOAL_1_ARCHITECTURE.md) | Verify `49d100f`, finish audit repairs, **true sync core** (zero `tokio` in storage/sql), **de-monolith + real `LogicalPlan` IR**, **zero-alloc `RowBuf` executor**, and **runtime-agnostic `tnswire`** (`tokio` + `smol`). | Full workspace green; zero `tokio` in `trixdb-storage`/`trixdb-sql`; `tnswire` passes on both `tokio` and `smol`; all `audit-b10419b` defects closed. |
| **Goal 2** | [GOAL_2_ORACLE.md](GOAL_2_ORACLE.md) | `FINISH.md` §§1, 3, 4 + [DIALECTS_TYPES_AND_FUNCTIONS.md](DIALECTS_TYPES_AND_FUNCTIONS.md): independent Oracle differential harness, exact `NUMBER` & temporal types, P3 identities/READ COMMITTED, lazy `sysrel`, `(+)` joins, `WITH`, analytics, constraints, full dictionary, PL/SQL, embedded MySQL proof. | Differential harness green against real Oracle; `COMPATIBILITY.md` rows verified with permanent tests. |
| **Goal 3** | [GOAL_3_PERFORMANCE.md](GOAL_3_PERFORMANCE.md) | `FINISH.md` §7 (`P8.1`–`P8.14`): compiled reusable prepared plans, borrowed decode, merge/hash joins + covering index counts + sorted multi-probes, sorted secondary index batching, stats/cost selection, SQLite comparisons. | Rigorous paired SQLite benchmarks across file & memory; `join_audit_count` and memory point/write gaps closed with statistical proof. |
| **Goal 4** | [GOAL_4_SHIP.md](GOAL_4_SHIP.md) | `FINISH.md` §§5, 6, 8 + FFI: all 5 Oracle drivers, DBeaver/DataGrip, `abstraction.mdc` 32/32, `MemoryTemplate` ergonomics, `trixdb-ffi` (`boltffi`), DbSaci/Sybil pin alignment, packaging & release decisions. | All client/IDE/app gates verified; per-component release decisions recorded. |

## Runtime-Agnostic Networking Strategy (TNS & Future MySQL)

* **`tnswire` (Goal 1):** Owned by us and only touches Tokio in 4 files (`tns.rs`, `tls.rs`, `contract.rs`, `server.rs`). Refactor onto `futures-io` (`AsyncRead`/`AsyncWrite`) + `futures-rustls` + a small `AsyncRuntime` trait with feature-gated **`runtime-tokio`** (default) and **`runtime-smol`** adapters.
* **Future MySQL server (post-Goal 4):**
  * `opensrv-mysql` is tied to `tokio::io::{AsyncRead, AsyncWrite}`.
  * Because `trixdb-storage` and `trixdb-sql` are 100% sync, a future `trixdb-server-mysql` crate can either:
    1. Use `opensrv-mysql` directly under `runtime-tokio` and bridge `smol::net::TcpStream` via `async-compat::Compat` under `runtime-smol`, **or**
    2. Implement a small pure-`futures-io` `mysqlwire` crate mirroring `tnswire`'s `AsyncRuntime` trait (cleanest long-term, ~1,500 LOC).
  * Either way, the core engine remains 100% runtime-free.
