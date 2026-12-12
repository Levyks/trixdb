# TrixDB implementation handoff

**Start here.** Reviewed 12 December 2026 on Windows against TrixDB `f29545a`, sibling tnswire `c5aa1d6` and sibling sybil/DbSaci `0929c8f`. This is a proposed engineering program. Unchecked items are work to do. The production code is unchanged. The review includes runnable baselines and a tested scratch implementation of F1. Rust sketches specify target behavior and ownership. New modules and interfaces are proposals. Translate sketches into compiling code against the local checkout.

## Implementation instructions

Give the next agent [IMPLEMENT.md](IMPLEMENT.md). Read [the public API decisions](review/roadmap/api.md) before changing interfaces. The owner explicitly authorizes breaking changes. Remove obsolete entry points, update all active callers and test the intended behavior. No legacy shims, old file readers or upgrade tooling. Keep real Oracle client interoperability, both DbSaci backend capabilities, data integrity and the stated durability guarantees.

## Execution queue

Read the linked chapter for each ID. The order below is the default even if the chapter contains later work. Keep each ID independently reviewable. Split a large ID at its numbered steps. Use fresh database directories.

| Done | ID | Deliverable and gate |
|---|---|---|
| [ ] | [G0](review/roadmap/00-proof.md#g0) | Lock baselines, differential controls, trustworthy workload and reproducible test entry points. |
| [ ] | [F1](review/roadmap/01-fixtures.md#f1) | Public frozen memory template, cross-runtime tests and fast test recipe. Works with today's map. |
| [ ] | [D1](review/roadmap/02-dialects.md#d1) | Make TNS opt-in and narrow the embedded facade. Define the neutral statement boundary and placement of policy. |
| [ ] | [D2](review/roadmap/02-dialects.md#d2) | Assign lexical parameter slots once. Fix query and mutation bind order before caching more plans. |
| [ ] | [Q1](review/roadmap/03-semantics.md#q1) | Fix implicit joins, SQL equality/hash, residual safety and statement undo. |
| [ ] | [C1](review/roadmap/04-transactions.md#c1) | Fence uncertain WAL outcomes. Add recovery and fault tests. |
| [ ] | [C2](review/roadmap/04-transactions.md#c2) | Atomic snapshot/sequence, bounded conflict history, cancellation-safe commit ownership. |
| [ ] | [C3](review/roadmap/04-transactions.md#c3) | Immutable catalog and DDL, retention and writer ordering. Repeat F1 during concurrent changes. |
| [ ] | [K1](review/roadmap/05-format.md#k1) | First supported on-disk layout, format marker and fresh fixtures. |
| [ ] | [K2](review/roadmap/05-format.md#k2) | Typed key bytes for every writer and reader. Duplicate, range and reopen proofs. |
| [ ] | [K3](review/roadmap/05-format.md#k3) | Single constraint and mutation path, logical primary index, owner guards and consistency tests. |
| [ ] | [Q2](review/roadmap/03-semantics.md#q2) | Defaults and sequences with persisted definition context and per-row evaluation. |
| [ ] | [D3](review/roadmap/02-dialects.md#d3) | Shared names, dialect lowering, NULL order, MySQL embedded subset and transaction states. |
| [ ] | [C4](review/roadmap/04-transactions.md#c4) | Bounded retirement, guard collection and explicit isolation guarantees. |
| [ ] | [M1](review/roadmap/01-fixtures.md#m1) | Structural sharing for large fixture writes, snapshots and concurrent clients. |
| [ ] | [M2](review/roadmap/01-fixtures.md#m2) | Remove one thread per in-memory child, share frozen definitions safely and remeasure. |
| [ ] | [P1](review/roadmap/06-performance.md#p1) | Incremental update deltas and measured commit improvements. |
| [ ] | [P2](review/roadmap/06-performance.md#p2) | One prepared execution path, typed descriptions, reusable execution and batches. |
| [ ] | [P3](review/roadmap/06-performance.md#p3) | Resumable ordered scans, first-batch latency, projection, joins and aggregates. |
| [ ] | [W1](review/roadmap/07-wire.md#w1) | Per-listener ownership, shutdown and transaction/error lifecycle. |
| [ ] | [W2](review/roadmap/07-wire.md#w2) | Single standalone tnswire contract, bind layout, typed outcomes and codecs. |
| [ ] | [W3](review/roadmap/07-wire.md#w3) | Migrate TrixDB, both DbSaci backends and mock. Verify clients and pins before cleanup. |
| [ ] | [R1](review/roadmap/00-proof.md#r1) | Complete evidence pack, compatibility notes, recovery exercise and release verdict. |

**Fast path for the first handoff.** If the immediate deliverable is test isolation, run G0 §1's baseline commands first, take F1, then finish the G0 differential controls and benchmark corrections before any optimization. The [scratch template lab](review/roadmap/template_lab.py) and [ready-to-copy tests](review/roadmap/template_contract.rs) show the minimum working shape. The lab changes only a staged copy. It does not satisfy the complete F1 gate.

**Useful stopping points.** For disposable schema fixtures, G0 + F1 is the first useful delivery. For large seeded fixtures, M1 is the critical milestone. W1 can move directly after C3 if server shutdown is urgent. W2 and W3 form one coordinated interface change after P2/P3. Update consumers in that change. K1–K3 are one release unit. Require all functional and recovery gates before recommending persistent use. A speed experiment that misses its budget can close with a documented rejection and the old implementation retained. Keep the performance goal explicitly open if it remains unmet.

## Decisions that apply throughout

**Fresh databases only.** The owner confirmed that the current version has never been deployed. Change keys and catalog records directly. Skip legacy readers, data conversion, file upgrades and downgrade support. Keep application schema setup in F1, recovery of files created by the new version and interoperability with both tnswire consumers.

* Keep the five crates. `core` owns values, types and semantic errors. `storage` owns physical ordering, snapshots and atomicity. `sql` owns language policy, catalog, execution and transactions. Protocol adapters map identities, descriptors, values and errors. `trixdb` remains a small facade. tnswire remains a separate reusable Oracle server library.
* Keep direct AST execution and pure Rust. SQLite, DuckDB and GlueSQL stay in `bench/`. Preserve ordered keys, postcard only for record/catalog values where applicable, and the coordinator as sole writer. Never hold a redb writer over an await, fetch or statement boundary. No SQL-string translation in TrixDB.
* Preserve Oracle as the existing default. Make the embedded MySQL subset honest and testable. Defer MySQL listener, authentication, packet codec and full dialect parity. Never put either vendor's wire types into storage or execution.
* Preserve shared `Database::clone()`. Implement isolated fixtures by freezing committed memory and forking a child per test. Keep fresh open cheap. No global reset under other tests. Keep file durability Immediate by default. No relaxed sync, skipped constraint or weaker isolation as a performance optimization.
* Keep snapshot isolation as the named default in this program. Oracle compatibility is a supported subset. Do not claim complete Oracle READ COMMITTED, MySQL server compatibility or power-loss certification.
* Prefer one shared definition of binding, comparison, key creation, constraints and deltas. Optimize physical operations behind those contracts. Keep diagnostics opt-in. No second evaluator living in a fast path.

## Running work safely

From the TrixDB root, run each command separately and stop on failure. [check.py](review/roadmap/check.py) runs Cargo in the selected checkout and kills its process tree on timeout. Use it for builds, tests, examples and benchmarks. The existing Windows lab scripts have their own watchdog. Use a clean, disposable temporary directory for each persistent test. Disable interleaving builds while timing.

```powershell
git status --short
git rev-parse HEAD
git -C ../tnswire rev-parse HEAD
git -C ../sybil rev-parse HEAD
python -B review/roadmap/check.py root 300 test --locked -p trixdb --test embedded
python -B review/roadmap/check.py root 300 test --locked -p trixdb-sql --test concurrency
python -B review/roadmap/check.py root 300 test --locked -p trixdb-storage
python -B review/roadmap/check.py root 600 test --locked --workspace -- --nocapture
python -B review/roadmap/check.py root 600 clippy --locked --workspace --all-targets -- -D warnings
python -B review/roadmap/check.py root 120 fmt --all -- --check
```

After D1, the default feature set excludes network tests. Also run these commands at chapter boundaries.

```powershell
python -B review/roadmap/check.py root 900 test --locked -p trixdb --features tns -- --nocapture
python -B review/roadmap/check.py root 600 clippy --locked -p trixdb --features tns --all-targets -- -D warnings
python -B review/roadmap/check.py bench 900 check --locked --all-targets
```

Use the smallest relevant package during a step. Run the workspace gate at chapter boundaries. If a deliberate manifest edit changes resolution, regenerate only the necessary lockfile through the wrapper without `--locked`, review the diff and restore `--locked` for checks. Preserve unrelated baseline failures explicitly. Check for skipped drivers in the output.

## Evidence ledger

For each ID append one record to [progress.md](review/roadmap/progress.md) when implementing. Tick above only after the record is complete. Keep raw artifacts under an ID-specific path with no credentials or real data.

```text
ID / date / starting and ending revisions or diff identifier
Failure before (exact test, seed, expected and observed)
Public and persisted contracts changed / active callers updated
Implementation files / tests added / remaining fallback
Commands, exit codes, counts, skips, durations, artifact paths
Correctness invariants checked / applicable performance paired ratios and tail latency
Decision (accepted, rejected experiment, blocked) / next ID or exact blocker
```

### Evidence to keep with the handoff

[Original engineering review](review/README.md) · [wire boundary](review/WIRE.md) · [performance review](review/PERFORMANCE.md) · [SQL and concurrency observations](review/observations.txt) · [timing samples](review/runs.csv) · [new fixture and dialect probe](review/roadmap/fixture_probe.rs) · [captured results](review/roadmap/fixture-baseline.txt). Reproductions targeting the reviewed revision deliberately exercise broken behavior. Use the assertions in these chapters as the desired results.
