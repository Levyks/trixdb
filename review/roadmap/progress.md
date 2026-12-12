# Implementation records

[Queue and record format](../../ROADMAP.md#evidence-ledger)

No production step has been accepted yet. The initial review tested the current behavior and scratch implementations. Do not count these as implementation completions.

| Reviewed artifact | Scope | Evidence |
|---|---|---|
| Current public API | 14 embedded integration tests passed under [check.py](check.py) | `python -B review/roadmap/check.py root 120 test --locked -p trixdb --test embedded` |
| Current memory and dialect behavior | Manual fork isolation passed. Includes incorrect SQL results expected to change. | [fixture-baseline.txt](fixture-baseline.txt) |
| Proposed F1 API in staged copy | 5 passed, 0 failed, 0 skipped. No complete F1 race or resource proof yet. | [template_lab.py](template_lab.py) and [template_contract.rs](template_contract.rs) |
| Other review experiments | Existing baseline and prototypes, separate from eventual acceptance runs | [Performance review](../PERFORMANCE.md) |

## Work log

Append one entry per completed, rejected or blocked ID below. Link the relevant test files and evidence and keep the queue in sync.

### G0 §1 baseline — 2026-12-12 — baseline recorded (partial ID)

- Starting revision: trixdb `f29545a` (matches reviewed revision), tnswire `c5aa1d6`, sybil `0929c8f`, rustc 1.98.0, Windows, AMD Ryzen 7 8700F.
- Working tree: production code clean at start; roadmap inputs (`IMPLEMENT.md`, `ROADMAP.md`, `review/`) untracked and preserved.
- `python -B review/roadmap/check.py root 300 test --locked -p trixdb --test embedded`: 14 passed, 0 failed.
- Baseline workspace suite previously green at 181 tests on this revision (see f29545a commit message); full-suite rerun happens at the F1 boundary.
- Known intentional differences from reviewed revision: none — implementation started on the exact reviewed revision.
- Decision: baseline locked. Next: F1 implementation (done below), then G0 §1 support module/controls and §2 harness repair.

### F1 — 2026-12-12 — accepted

- Ending state: uncommitted implementation on top of `f29545a`; all F1 exit tests green.
- Public contracts changed: `trixdb::MemoryTemplate` added (opaque, Clone, Send+Sync); `Database::memory_template()`, `Database::fork_in_memory()`; `trixdb_storage::MemoryImage` with `OrderedKv::memory_image()` default-`Unsupported` object-safe method; `Storage::memory_image()`; `MemoryImage::open_storage()`; `trixdb_storage::live_commit_coordinators()` diagnostic; `Engine::run_retention_at(now_utc_micros)` explicit-clock entry point now shared by `run_retention_now` and the janitor.
- Implementation files: `crates/trixdb-storage/src/kv.rs` (MemoryImage, capture under the same read lock as snapshots, `InMemoryKv::from_partitions` shared with `fork`), `crates/trixdb-storage/src/txn.rs` (open_storage, coordinator thread counter with panic-safe drop guard), `crates/trixdb/src/lib.rs` (facade), `crates/trixdb-sql/src/session.rs` (explicit-clock retention).
- Tests: `crates/trixdb/tests/memory_template.rs` — 11 tests incl. clone-vs-fork identity, pending-write exclusion, CURRVAL absence in children, cross-runtime reuse via OnceCell + second runtime on own OS thread, schema object survival (view/default/index/sequence), DDL isolation between siblings, 32-child multi-thread and 8-child current-thread barrier runs, atomic capture of paired commits across partitions (30 rounds, group counts always even), file rejection with reopen verification, OnceCell shared-seed recipe. `crates/trixdb/tests/memory_template_lifetime.rs` — separate binary, coordinator thread count returns to baseline after 20 fork+drop cycles. Example: `crates/trixdb/examples/memory_template_fixture.rs` runs green.
- Commands: `cargo test -p trixdb --test memory_template` 11/11 pass both default and `--test-threads=1`; `cargo test -p trixdb --test memory_template_lifetime` 1/1; `cargo run --example memory_template_fixture` prints expected output.
- Known deviations from the chapter: file templates rejected with `DbError::Unsupported` as specified; C2 publication-lock capture and C3 catalog-cut coupling are later hardening steps and explicitly remain open. Children still copy whole partitions on first write (M1's job).
- Decision: accepted. Next: G0 test-support module, plan controls and differential suite, then bench harness repair.

### G0 §1 support module, controls, differential suite — 2026-12-12 — partial, uncommitted

- Non-default `test-support` feature on `trixdb-sql` exposes per-session `PlanControls` (six switches exactly as specified), `PlanStats` counters and `set_plan_controls`/`plan_stats`/`reset_plan_stats` on `Session`. The plumbing is always compiled; only the public accessors are feature-gated. No global or environment toggles anywhere.
- `crates/trixdb-sql/tests/support/mod.rs`: `Backend::Memory | File`, fixture retaining the TempDir with two independent janitor-disabled sessions, typed rows/schema/affected/error-category helpers, reopen that drops sessions before the engine so the redb lock is released.
- `crates/trixdb-sql/tests/differential.rs` (runs only under `--features test-support`, separate command as specified): handwritten simple-select/join/error/pruning scripts × memory/file, generated tiny cases (two seeds memory, one file) under **all 64 switch combinations**, transaction-shape comparisons across two sessions, all-64 reference comparison, counter evidence per switch, handwritten engine-independent expected results, file reopen test.
- **Correctness bug found by the suite within its first run and fixed**: the residual-filter elimination in both the simple-plan path and the generic planner recomputed exactness abstractly instead of reflecting the scan actually performed. Under forced base scans point queries returned unfiltered rows. Fixed by centralizing the decision in `rowstore::scan_exactly_enforces`, the single source of truth shared by scan access selection and every residual-elimination caller. In stock production the two deterministic analyses happened to agree, so this was latent rather than user-visible — exactly the divergence class the controls exist to expose.
- Second bug: `disable_join_lookup` was silently not honored (a patch that never landed during development); the counter evidence test caught it immediately. Fixed in `compile_join_lookup`.
- Instrumentation notes: pruning provably worked before instrumentation (EXPLAIN evidence `selected_partitions=1 total_partitions=3`) but the planner's partition-list computation bypassed the instrumented path; now wired.
- Commands: `cargo test -p trixdb-sql --features test-support --test differential` 15/15 pass; `cargo test --workspace` 193 passed 0 failed; strict clippy clean with and without the feature; fmt clean.
- Decision: controls and suite accepted as G0 infrastructure. Remaining G0 work: §2 bench harness repair (export verification, independent model, bad-adapter injection, pick_index, failure reports).

### G0 §2 bench harness repair — 2026-12-12 — accepted, uncommitted

- Rewrote `bench/src/main.rs` and `bench/src/engines.rs` around harness-owned verification. Engines now return fully typed canonical rows (`BenchValue::Null/Int/Text`); the harness alone consumes results, computes checksums and verifies state, so sink semantics are literally identical across the nine engine adapters.
- `pick_id` renamed to zero-based `pick_index`; `account_id` adds one so picked ids always exist (the schema-v1 bug: id 0 never existed and id N was never queried — the known 50k-point failure, now covered by a unit test). Range windows use the roadmap's exact `rows - width + 1` form; unit tests cover n=1,2,99,100,101,5000 and first/last legal windows.
- Config validation rejects rows=0, batch=0, write_ops>0 with rows<2, and i64-overflowing values before allocation.
- Every transfer requires exactly one affected row per UPDATE and per INSERT; deviations roll back and fail the engine. `rollback()` added to the `BenchEngine` trait for all four families.
- Untimed ordered full-table exports (`export_accounts`/`export_audit`) verified after bulk and after transfers against an independent Rust `Model` updated in lockstep with the transfer trace — every id, branch, exact balance, full name content and the complete audit triple sequence.
- Untimed validation reads replayed before each timed workload at the same database state with full-value comparison: point/range as sequences, branch scans as sorted multisets (no ORDER BY), aggregate/join exact rows. No sum-only verification anywhere.
- Checksums now hash a type tag, a length and the complete bytes of every value; unordered output absorbed as sorted multisets (permutation-invariant, content-sensitive — both properties unit-tested). Sink time measured separately and reported as `checksum_overhead_ms` per workload.
- Hard failures: any engine error or cross-engine checksum divergence is recorded in the machine-readable JSON report (`failures`, `checksum_mismatches`), which is still written, and the process exits nonzero. Nothing warns-and-continues. `schema_version` is now 2; README labels all schema-v1 `results-*.json` files incomparable and documents the v2 verification contract. Corrected the README claim that 333k "exceeds/is ahead of" 423k — trixdb file point selects are behind-but-same-order.
- Harness self-tests: 13/13 pass — injections of a bad balance, equal-length changed name, dropped tuple, duplicate tuple and failing adapter each fail verification; permuted unordered results pass; config-validation and checksum-mismatch unit tests included.
- Live evidence: the very first full-matrix run hard-failed on DuckDB returning COUNT(*) as HugeInt(i128) — exactly the kind of partial adapter deficiency the old harness length-hashed into silence. Fixed the conversion with range checking; rerun passed the complete matrix: schema 2, **0 failures, 0 checksum mismatches, 63 results across all 9 engines**, exit 0. Report at `bench/target/bench-g0-quick.json`.
- Commands: `cargo test` (bench workspace) 13/13; `cargo clippy --all-targets -- -D warnings` clean; fmt clean both workspaces.
- Decision: accepted. G0 is now complete except for §3's permanent `fixture`/`concurrency`/`sweep` binaries, which the chapter itself scopes to M1, M2 and P3. Next: D1.

### D1 — 2026-12-12 — accepted

- `crates/trixdb/Cargo.toml`: `default = []`, `tns = ["dep:trixdb-server-tns"]`, server dependency optional. `tokio` moved to dev-dependencies after checking feature resolution — the facade library never references it directly in either configuration.
- Facade narrowed per `api.md`: `Database::session()` is the zero-argument default-Oracle-profile constructor, `session_with(config)` replaces both `oracle_session()` and the old one-argument `session(config)`. Removed the public `engine()` accessor, `from_storage`/`from_storage_with_options` constructors, and the wholesale `core`/`sql`/`storage`/`Engine` re-exports. The facade still exports the ordinary application surface: `Database`, `MemoryTemplate`, `DbError`, `Value`/`Row`/`ColumnMeta`/`DataType`, `Dialect`, `EngineOptions`, `Session`/`SessionConfig`, `ExecResult`/`QueryResult` and now `RedbDurability` directly. TNS re-exports and both serve methods are `#[cfg(feature = "tns")]`; all four `tests/network_*.rs` carry the crate-level cfg. Custom engine construction remains available in `trixdb-sql` for callers that genuinely need it.
- `cargo tree -p trixdb --no-default-features -e normal` (run through `check.py`): no tnswire, TLS or Oracle-driver dependency anywhere in the embedded-only graph.
- `crates/trixdb-sql/src/dialect/{mod,oracle,mysql}.rs`: plain-value semantics types (`NullPlacement`, `ConcatMode`, `UniqueNulls`, `BoundSort`, `ParamSlot`), one closed `DialectSemantics::for_dialect` match, `SEMANTICS_VERSION` and `SessionConfig::fingerprint()` covering dialect, normalized default schema, empty-string mode and version. Scope note recorded in the module: behavioral adoption of every dimension is D3; the fingerprint already captures the dimensions so cached artifacts can never silently cross a semantic boundary.
- Vendor error codes moved out of `DbError` methods into `trixdb_core::codes::{oracle,mysql}` free functions, exhaustive over the error enum; the TNS adapter now calls `codes::oracle`. No display-string matching anywhere.
- Fake second frontend: `crates/trixdb-sql/tests/fake_frontend.rs`, 5 tests directly against `Session` with no wire feature — query with rows, zero-row metadata shape, exact affected counts including zero, rollback visibility, failed commit as structured `SerializationConflict` (session remains usable), unsupported statement as structured error, and a MySQL-profile session driving the same contract. Writing the test exposed that `BEGIN` is not an Oracle statement at all — the real contract is the implicit-transaction model with explicit `commit()`/`rollback()` methods, which the tests now use.
- Consumers updated: all facade tests/examples mechanically migrated to `session()`/`session_with()`; `memory_template_lifetime.rs` uses the direct `trixdb_storage` dev-visible dependency for the thread diagnostic; `bench` workspace gained explicit `trixdb-sql`/`trixdb-storage` path dependencies and no longer imports through facade re-exports.
- Commands/evidence: `check.py root 300 test --locked -p trixdb --no-default-features` green (embedded binaries only, network tests correctly compile empty); `check.py root 900 test --locked -p trixdb --features tns -- --nocapture` green exit 0 — all four drivers pass: oracle-rs 2/2, python-oracledb 1/1, JDBC Thin 1/1, ODP.NET 1/1, plus embedded 14/14 and memory-template 11/11+1/1; `cargo test --workspace` green with 0 failures in every suite; strict clippy clean both with default features and `--features trixdb/tns`; fmt clean; `cargo test -p trixdb-sql --test fake_frontend` 5/5.
- Known deviations/notes: `tnswire` remains a path dependency of the optional server crate for development, as the chapter anticipates — packaging/checkout-independence is explicitly not claimed. Doctest audit: no doctests in the facade referenced removed APIs (doc-test suites run green in the workspace pass).
- Decision: accepted. Next: D2 lexical bind slot assignment.
