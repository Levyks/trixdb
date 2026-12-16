# Verification recipes

**Deferred in full during the [source integration pass](THROUGH-G20.md).** No Cargo, tests or verification rounds during that assignment. The earlier [source audit](source_progress.py) only screens textual evidence.

## Separate stabilization assignment after G20

1. Inventory changes from `f96a9e6`, the source record and sibling state. Repair manifests, imports, ownership, feature combinations, lockfiles and consumer builds. Keep source-only claims separate from actual outcomes. Inspect dependency changes. Run the real dependency checker only after Cargo resolution works and reconcile the 154 historical exceptions.
2. Run G05 admission, identity and cache checks. Run G17 cross-dialect reopen, instrumented indexed versus generic execution and late rollback. Run G20 facade and actual TNS and MySQL sockets, including disconnect and settlement. Record commands, observed paths and counts in [the run log](results/THROUGH-G20.md). The original `audit_progress.py` still checks these rounds.
3. Apply the deferred campaigns below to the assembled revision. Preserve prior failure lists and provenance. Investigate the partition insertion finding and both reported transaction and streaming risks. Measure G07 on equivalent environments. Live vendor claims still require real references.

All paths below start at the TrixDB root. Use the watchdog for every Cargo command, including metadata and feature checks. PowerShell examples use full command names. Process exit codes matter. Run commands individually, capture exit codes, durations and test counts. If a lockfile legitimately changes, review and record the dependency diff first. Never automatically rewrite a repository lockfile to get past a failure.

## Fast verification during the rewrite

This policy sets the timing of verification for **all 42 goals**. Letters D, S, N, P, K and W identify recipes. A letter in an exit section selects the relevant checks for that change. Run complete suites at the boundaries below. A small edit, local checkpoint or commit does not trigger the whole recipe. Keep all functional requirements and all eventual qualification work.

### Inner loop

1. Implement a coherent slice. Collect related edits before compiling. Choose one targeted test command that also compiles the affected code. Use a focused `check` instead if there is no runnable behavior yet. Avoid a redundant check, build and test sequence for the same configuration. Documentation-only edits need link and diff checks.
2. Keep regression tests for externally observable behavior and critical invariants. A minimized reproduction, existing failing trace or independently verified expected result is enough to establish the old failure. Avoid swapping older source into the working tree for another rebuild.
3. Run the smallest representative test set for changed behavior. For example, pass several module filters to one Rust test binary after `--`. Confirm they selected tests. Keep the same package, target and features while iterating. Re-run failures and affected neighbors after a fix. Do not repeat an unchanged successful check.
4. Protect correctness immediately. For changes to authorization, read-only state, transaction atomicity, persistence, recovery or cancellation, run the relevant negative cases and invariant tests now. For SQL changes use affected real-reference probes when claiming vendor behavior. For optimizations assert equivalence and path engagement, then time the changed workload. For dependency changes check affected minimal, runtime and wasm configurations.
5. During migration, temporary internal warnings and isolated formatting drift may be recorded. No mass formatting or polishing code scheduled for removal. Never hide compiler errors, weakened assertions, an integrity issue or a newly failing behavior. Fix attributable regressions before leaving a slice. Defer unrelated issues with an owner and concrete follow-up.
6. Close a goal after its functionality and focused checks pass. Record the next campaign gate and any deferred checks separately. A checked goal never implies all release configurations passed. Keep the handoff short using [EVIDENCE](EVIDENCE.md).

### Campaign checkpoints

At a boundary, run one integrated workspace test sweep on the assembled changes. Use `--all-features` where the campaign spans feature boundaries and include an isolated default/minimal test if feature unification can hide a defect. Reuse results from the same code and configuration. Run both full workspace variants, strict Clippy, wasm and formatting together at the W checkpoints. One invocation that covers multiple goals counts once. If a fix affects only one component, repeat the affected checks and leave the next broad sweep for the next boundary. Qualify the complete final revision at G42.

| Campaign | End | Additional coverage due once |
|---|---|---|
| 1. Safety and state, G01–G05 | G05 | All-features sweep including interrupted G02 coverage, default SQL test build, focused network and isolation checks |
| 2. Evidence, G06–G07 | G07 | Harness self-tests, live representative profiles, same-host four-way baseline and selected allocation profiles |
| 3. Language boundaries, G08–G14 | G14 | W, graph, cross-dialect behavior, catalog migration and recovery |
| 4. IR and execution, G15–G17 | G17 | W, generic versus optimized matrix, representative performance replay |
| 5. Facade and wire, G18–G20 | G20 | W, public examples, both runtimes and driver matrix |
| 6. Performance, G21–G27 | G27 | W, full query benchmark grid, memory and spill stress |
| 7. Storage, G28–G31 | G31 | W, K, full layout and persistent performance comparison |
| 8. Oracle, G32–G36 | G36 | Both Oracle profiles, full Oracle corpus, TNS clients and trigger histories |
| 9. MySQL, G37–G39 | G39 | W, both MySQL-family references, complete corpus and clients |
| 10. Qualification, G40–G42 | G42 | All recipes and the full G42 release matrix on the candidate |

### Build economics

Keep the local build cache warm. On a new host compare the existing dev profile with a process-local `CARGO_INCREMENTAL=1` on a representative edit cycle only if rebuilds still dominate. Measure warm no-op, a small SQL edit and a test edit separately, record build versus test time and disk impact, then remove the override. Avoid changing shared profile defaults on anecdotal evidence. Run long independent checks while working on documentation or reviewing results. Avoid concurrent Cargo processes contending for a shared target or changing sources during a measured run.

## Command reference

When a package moves, use its current name and affected consumers. These commands are a menu. Scope them using the policy above.

### D — differential testing

```powershell
python -B review/roadmap/check.py root 900 test --locked -p trixdb-difftest
python -B review/roadmap/check.py root 900 clippy --locked -p trixdb-difftest --all-targets -- -D warnings
```

G01 adds the isolated smoke described in its file. For subsequent engine changes add S and the affected real-reference cases. For protocol work add N. Before claiming parity run the whole relevant corpus with version-specific ledgers. Never accept a result based on an unavailable reference. Difftest exit 0 with a ledger means no unexpected change to that set. Record actual case counts and the identities of the remaining failures.

```powershell
python -B review/roadmap/check.py root 1800 run --locked -p trixdb-difftest -- --targets memory,memory-prepared,memory-unopt,redb,tns --filter pseudocolumns_session::uid_is_numeric
python -B review/roadmap/check.py root 1800 run --locked -p trixdb-difftest -- --dialect mysql --targets mysql,mysql-wire --filter meta::use_database
```

Replace the example filter with a current ID from the [case index](CASES.md) when investigating a specific gap. Offline comparisons with no authored golden are useful for plumbing only. Never call them conformance. See G01 and G06 for reference setup. Never inherit a server endpoint from a previous session. Use only owned, disposable instances, unique generated credentials, loopback bindings and no host data mounts. Do not record passwords. Oracle reference execution requires Java, a recorded JDBC jar digest, an absolute `TRIXDB_OJDBC_JAR` and an owned server with the expected service. Set `TRIXDB_ORACLE`, `TRIXDB_ORACLE_ADMIN` and `TRIXDB_ORACLE_DISPOSABLE=1` only in the child process. The runner recreates CORPUS.

### S — semantic and state tests

```powershell
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-core
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support
python -B review/roadmap/check.py root 1200 test --locked -p trixdb --no-default-features
python -B review/roadmap/check.py root 1200 test --locked -p trixdb
```

For a focused run add `--test integration <module>::` to the SQL package invocation. Register files under `crates/trixdb-sql/tests/suites/` in `tests/integration.rs`, or `integration_test_support.rs` for planner controls. Confirm that the requested test count is positive. Tests needing persistent files must be feature gated when the product is built without redb.

### N — network contracts

Use focused engine checks when behavior changes. At a network boundary exercise both adapters.

```powershell
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-server-mysql
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-server-tns --all-features
python -B review/roadmap/check.py root 1800 test --locked -p trixdb --features tns,tns-smol,mysql -- --nocapture
```

Look for driver skips in stdout and stderr. Record actual runtime/client versions. A skipped external probe stays unverified. If sibling code is explicitly in scope, run `python -B review/roadmap/check.py wire 1200 test --locked --all-targets` plus the no-default-features variant and the sibling consumer's `sybil` library tests. Preserve its checkout and independent revision.

### P — performance

Run the affected equivalence tests first. Run bounds checks and negative tests before measuring. Use the [measurement contract](G07.md). Keep raw JSON outside tracked source until selected for evidence. Use unique absolute output paths for all repetitions. The benchmark workspace has its own lockfile.

```powershell
python -B review/roadmap/check.py bench 1800 test --locked
python -B review/roadmap/check.py bench 1800 run --locked --release --bin sqlite_vs_trixdb -- --quick --out "$report"
python -B review/roadmap/check.py bench 7200 run --locked --release --bin sqlite_vs_trixdb -- --out "$fullReport"
python -B review/roadmap/check.py bench 3600 run --locked --release --features join-profile --bin profile_hotpaths
python -B review/roadmap/check.py bench 1800 clippy --locked --all-targets -- -D warnings
```

Set `$report` and `$fullReport` to distinct unused absolute JSON filenames in an existing private evidence directory before running. Use `--features join-profile` where the counters require it. Measure uninstrumented release timing separately. The comparison and profiler are different experiments.

### K — storage

Choose the affected storage cases and related SQL invariants. At a storage boundary include the following commands. Compare immediate and explicitly relaxed modes separately. Use only private test directories.

```powershell
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-storage --features fault-injection
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-storage --no-default-features --lib
```

### W — workspace integration

```powershell
python -B review/roadmap/check.py root 3600 test --locked --workspace --no-fail-fast
python -B review/roadmap/check.py root 5400 test --locked --workspace --all-features --no-fail-fast
python -B review/roadmap/check.py root 2400 clippy --locked --workspace --all-targets --all-features -- -D warnings
python -B review/roadmap/check.py root 1800 clippy --locked --target wasm32-unknown-unknown -p trixdb-core -p trixdb-storage -p trixdb-sql -p trixdb --no-default-features -- -D warnings
python -B review/roadmap/check.py root 900 tree --locked -p trixdb --no-default-features -e normal
python -B review/roadmap/check.py root 900 fmt --all -- --check
```

Check the tree for Tokio and redb in the minimal graph. Check default embedded with redb and no network runtime separately. After G08 include all new embedded crates in wasm checks. Report existing formatting differences separately. Never hide a failure by rerunning only the passing configuration. If a previously failing test becomes intermittent, collect seeds, contention, scheduler trace and outcomes of every attempt.

## Test discipline

For each fix keep a regression that fails on the previous implementation. For optimization assert both the result and a counter proving the new path ran. For migration run the old-reader fixture before rewriting a copy. Test unsupported cases, cancellation, rollback, cleanup and one subsequent statement on the same session. Record unrelated failures separately with the follow-up owner. Keep compatibility and release claims tied to checks actually performed.
