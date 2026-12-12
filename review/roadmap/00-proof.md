# Proof before optimization and final acceptance

[Queue and commands](../../ROADMAP.md) · [Original timings](../PERFORMANCE.md) · [Reproductions](../review_cases.rs) · [Fixture observations](fixture-baseline.txt)

## G0

This is a clean-start engine. Create databases from schema SQL every run. Keep the existing bench workspace separate. Use the wrapper from the queue for every cargo invocation. Capture toolchain, OS, CPU, power profile, worker count, package revisions and dirty diffs. Run one timing process at a time with a warmed release build. No compilation, debugger, trace logging or unrelated load during measured intervals.

### 1. Baseline and failure ledger

On the reviewed revision `python -B review/probes.py` and `python -B review/roadmap/fixture_probe.py` stage source under ignored `target/` and bound each Cargo invocation. They use a sibling tnswire checkout. They emit observations. A zero exit does **not** certify the results. The older `pages.py` and `lab.py` patch exact source snippets in scratch copies. Leave them as historical evidence, port the useful workloads into permanent tests and benchmarks. No editing production files to run variants. Run the embedded and package tests from the queue and record baseline failures separately. Baseline review observed 181 workspace tests, 50 tnswire tests including docs, 67 DbSaci library tests and four real TrixDB drivers. Full DbSaci containers and power interruption remain unverified.

Add `trixdb-sql/tests/support/mod.rs` with `Backend::Memory | File`, a test fixture retaining a TempDir until close, two independent sessions with janitor disabled and helpers for rows, schema, affected count, structured error and reopen. Prefer test modules inside the crate for private hooks. Integration tests compile the dependency without `cfg(test)`. If external controls are needed, use a non-default `test-support` feature throughout the dependency chain. Tests using it must run in a separate command in CI.

```rust
#[derive(Default, Clone, Copy)]
struct PlanControls {
    generic_only: bool,
    full_decode: bool,
    force_base_scan: bool,
    disable_join_lookup: bool,
    disable_cache: bool,
    disable_pruning: bool,
}
```

Store controls per session and count operators actually taken. No global environment toggles shared by concurrent tests. Reference run enables all six. Force-base only affects candidate discovery, never constraint enforcement. Run stock, each independent switch and all switches. Require evidence that a requested alternative actually executed. For tiny generated cases use all 64 combinations. Give execution a fixed clock/seed and the same initial objects on each run. Compare results as typed values including NULL and full bytes, metadata, affected counts, error categories, per-table state and index/guard consistency after commit or rollback. With deterministic ORDER BY compare sequence, otherwise compare multisets including duplicates. Generate a unique final sort key for tied LIMIT queries. Preserve shrunk failure SQL, binds, seed and selected plan. Keep handwritten expected results independent of the engine for critical cases.

| Case to carry forward | Failure or risk to assert | Owning ID |
|---|---|---|
| Clone plus independent fixture | Shared commit leaks through clone, template forks isolate | F1 |
| SELECT parameter before WHERE | Planner traversal changes value | D2 |
| USING/NATURAL, ±0, 1.234, 2^53 | Plan disagreement, lost rows or wrong grouping | Q1 |
| Mixed NUMBER PK and indexed suffix | Duplicate logical PK or lookup miss | K2 |
| Stale writer around backfill | Missing row or duplicate guard | C3 |
| Reader queued behind partial apply | In-doubt backend must refuse snapshot | C1 |
| Explicit NULL, repeated NEXTVAL, partial-NULL unique | Per-row and definition rules | Q2, K3 |
| Same unquoted table, NULL ordering, START | Embedded dialect behavior | D3 |
| Commented SELECT, live client after stop | Wrong dispatch and leaked task | W1, W2 |
| 128 vs 129 outer join keys | Discontinuous work for adjacent inputs | P3 |

Add one red test at the start of its owning step and make it green in that step. Do not commit a default suite full of ignored or expected-broken tests. Preserve known red cases as reproducible observations until implemented.

### 2. Repair the harness first

In `bench/src/main.rs` rename zero-based `pick_id` to `pick_index`. Retain deterministic mixing and salts. Reject rows=0, batch size=0, invalid operation counts and values overflowing i64 before allocation. Require ≥2 rows if transfers requested. Use the following bounds. The half-open end must fit in i64.

```rust
fn account_id(op: usize, n: usize, salt: u64) -> i64 {
    debug_assert!(n > 0);
    (1 + pick_index(op, n, salt)) as i64
}
let first = account_id(operation, config.rows, 0x33);
let mut second = account_id(operation, config.rows, 0x44);
if first == second { second = first % config.rows as i64 + 1; }
let width = 100.min(config.rows);
let start = account_id(operation, config.rows - width + 1, 0x22);
let end = start + width as i64;
```

Point uses salt `0x11`. Test n=1,2,99,100,101,5000 and enough samples to exercise 1 and N, first and last legal windows. Use 50,000 point operations for the known failure. Every transfer requires exactly one affected row for each UPDATE and INSERT and rollback on failure. Remove “warn and succeed” for mismatches, partial failures, missing workload or missing engine. Emit machine-readable failed reports before exiting nonzero. Increment report schema and label old results as incomparable. Correct the statement in bench README that 333k exceeds 423k.

In `bench/src/engines.rs` extend every BenchEngine adapter with untimed ordered account and audit export. Compute expected state in an independent Rust model from the input trace. Verify all rows, IDs, branch, exact balance, name content and audit triples after bulk and after transfers. Validate query rows for point, range, branch, group and join outside the timed loop by replaying fixed reads at the same database state, with full-value comparison. No sum-only verification. For ordered checksums hash a type tag, length and complete bytes. For unordered output validate sorted multisets. Timed code must actually consume results, using identical sink semantics. Inject one bad balance, an equal-length changed name, a dropped tuple, a duplicate and a failed adapter. Each makes the harness fail. Deliberately permuting an unordered result passes. Collect checksum overhead separately.

### 3. Measurement contract

```powershell
python -B review/roadmap/check.py bench 900 run --release --locked -- --quick
python -B review/roadmap/check.py bench 1800 run --release --locked -- --out ../target/bench-g0.json
python -B review/roadmap/check.py bench 600 run --release --locked --bin trixdb_phase_probe -- memory
python -B review/roadmap/check.py bench 600 run --release --locked --bin trixdb_phase_probe -- file
```

Use these smoke commands for initial confidence. Add permanent `fixture`, `concurrency` and `sweep` binaries for M1, M2 and P3. Document CLI flags. For serious comparisons generate one fixed trace for control and candidate. 5k accounts, batches of 100, 50k points, 1k of each scan, 50 aggregates, 3k transfers and 1k joins are the starting focused trace. Repeat pure reads inside a sample until ≥1 second wall time. For writes repeat whole fixtures with fresh databases. Use one warm-up then ≥7 paired samples, alternating AB/BA, and a second independent series for acceptance. Rotate engines. Keep raw samples. Report median paired candidate/control ratio, min/max, p50/p95/p99 from individual operations, total measured time, number of operations and dispersion. Bootstrap a 95% interval over paired ratios with a fixed seed. If a decision straddles the budget, rerun with ≥15 pairs. Label inconclusive cases. No best-of selection.

* Match prepared vs prepared, text vs text, runtime crossings, bind distributions, transactions, read lifetime, schema, result consumption and checkpoint accounting. Compare memory vs memory, TrixDB Immediate vs SQLite WAL FULL, and relaxed modes in a separate clearly named chart. The [SQLite sync documentation](https://www.sqlite.org/pragma.html#pragma_synchronous) explains why WAL NORMAL has a different sync cost. Do not assume identical crash guarantees. Record flush and close separately plus a steady-state run including checkpoint and sync.
* Sweep sizes 5k, 50k and 1M, 1/4/16 writers, no reader, one pinned old reader, fresh overlapping reader per commit, disjoint keys and one hot key. Include 1/100/1000 row transactions, zero/one/four indexes, explicit and generated IDs, INTEGER and NUMBER and TIMESTAMP, one and multiple files, retention and bucket creation. Use focused slices first. For each optimization rerun its stress case plus the common single-client suite.
* Measure queue wait, validation, apply, sync, acknowledgement, allocations, copied bytes, entries touched, snapshot count, backlog, RSS, first row and full consumption. Use a separate instrumented build and release build without timers. A timer inside an iterator includes upstream work. Never sum overlapping spans. Benchmark wire execution separately with prefetch 1/10/100/1000, slow reader, early close and full fetch.
* Proposed general adoption gate for optional optimizations is ≥10% gain on the target, no >5% loss in unrelated median throughput or >10% p95 latency increase across repeated paired tests, and identical state. Specific M1 budget supersedes this for the tree. Correctness fixes always stay. Investigate their cost independently. No absolute SQLite parity target. Keep a Pareto table for point lookup, writes, contention, memory and latency.

## R1

1. Execute all root commands in [the queue](../../ROADMAP.md#running-work-safely), plus D1 no-default-feature checks, G0 controlled suite, release probes against the **new** engine, M1/M2 fixtures, C1 crash matrix, K3 checker and W3 driver/consumer gates. Ensure no skipped tests are counted as executed. Check formatting, warnings, lockfiles, feature tree, fresh checkout and documentation examples. Include Windows file close/reopen and a Linux CI run. All tests and builds need an external watchdog.
2. Add the following acceptance scenario to `crates/trixdb/tests`. Freeze a schema with NUMBER PK, index, nullable default, sequence, view and partitioned events. Launch two siblings, one via TNS and one embedded with both dialects in the same schema. Commit conflicting IDs successfully across siblings. Within one child verify correct conflicts and DDL ordering. Disconnect mid-fetch and stop listener. Check remaining sibling and freshly forked seed. Run the same logical fixture from scratch in redb, reopen and check physical state. File templates must still be rejected.
3. Publish project-local docs with embedded quickstart, application template example, listener lifecycle, supported dialect/type matrix, isolation, durability, commit certainty, cancellation and performance methodology. Include revisioned before/after table, raw samples, failed experiments, open risks and exact reproduction commands. Keep tnswire standalone docs and adapter ownership separate.
4. Report independent readiness for disposable embedded fixtures, persistent storage, TNS server, standalone tnswire and DbSaci consumers. No release recommendation for a component with red correctness, recovery or relevant client gates. Unavailable infrastructure is an explicit unverified gate. Cleaning up a failed experiment does not prove the proposed performance goal. No requirement to recover earlier development database layouts.
