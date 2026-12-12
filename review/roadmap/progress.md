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
