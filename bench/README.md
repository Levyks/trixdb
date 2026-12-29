# Embedded SQL benchmark

## Simulator workload

Run `python -B review/roadmap/check.py bench 1800 run --locked --release --no-default-features --bin simulator -- file 200 30` from the repository root. Substitute `memory` for the in-memory control. The final arguments are meter and day counts.

The deterministic embedded workload generates 193 readings per meter per day, inserts and commits each day, then deletes and reinserts that day in separate committed transactions. It reports generation, initial insert, deletion and replacement times, with per-day measurements to reveal growth. It also measures fully consumed day counts, meter fetches, a meter/installation/box join and listing with a separate total. File mode uses a fresh temporary database with default durability. This is an engine-level analogue of the simulator workload and excludes Java, HTTP and wire overhead. Compare identical builds, backend, scale and host conditions.

This directory contains a standalone benchmark harness comparing trixdb with
other embedded/in-process SQL databases. It is intentionally a separate Cargo
workspace so benchmark-only dependencies (SQLite, GlueSQL, DuckDB) never become
dependencies of the pure-Rust trixdb crates.

Compared engines:

- `trixdb-memory`, `trixdb-file`
- `sqlite-memory`, `sqlite-file` (`rusqlite` with bundled SQLite)
- `gluesql-memory`, `gluesql-redb`
- `duckdb-memory`, `duckdb-file` (`PRAGMA threads=1` for a single-threaded comparison)

## Methodology

Schema:

- `bench_accounts(id INTEGER PRIMARY KEY, branch INTEGER NOT NULL, balance_cents INTEGER NOT NULL, name TEXT NOT NULL)`
- `bench_audit(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, amount_cents INTEGER NOT NULL)`
- secondary indexes on `bench_accounts(branch)` and `bench_audit(account_id)`

Default workload configuration:

- 5,000 account rows
- bulk insert in batches of 100 rows per transaction
- 2,000 point selects by primary key
- 100 range scans, each returning 100 rows in primary-key order
- 100 secondary-index branch scans (about 50 rows each)
- 20 grouped aggregates over all 5,000 rows and 100 branch groups
- 500 transfer transactions, each performing two updates plus one audit insert
- 30 join/count queries between accounts and audit rows

Every result row is consumed and checksummed by the harness. The checksums for
point selects, range scans, grouped aggregates, and join counts must be
identical across all engines; any divergence is a hard failure, never a
warning. `ops/s` uses the operation unit named in the workload: rows for bulk
insert, statements for selects/scans/aggregates/joins, and complete
multi-statement transactions for transfers. For bulk insert the per-operation
latency fields describe batch latency, while throughput is rows per second.

## Harness verification contract (report schema v2)

Report schema version 2 replaces the original harness. **Schema v1 result
files (`results-baseline.json`, `results-final.json` and the other
`results-*.json` in this directory) are incomparable with v2 output**: v1
picked zero-based account ids against one-based data (id 0 never existed, id N
was never queried — the known 50k-point-operation failure), hashed only value
lengths for strings, and downgraded mismatches and engine failures to
warnings.

Schema v2 verification, all of which must pass for a run to exit zero:

- `pick_index` is zero-based mixing; `account_id` adds one, so every picked id
  exists. Harness unit tests cover n=1,2,99,100,101,5000 including first/last
  legal range windows and a 50,000-operation point-select no-miss run.
- Every transfer requires exactly one affected row per UPDATE and per INSERT;
  any deviation rolls back and fails the engine.
- After bulk insert and again after transfers, each engine performs an
  untimed ordered full-table export of accounts and audit. The harness
  verifies every row — id, branch, exact balance and full name content —
  against an independent Rust model of the operation trace, plus the complete
  audit triple sequence.
- Before each timed read workload, fixed probe reads are replayed untimed at
  the same database state and compared value-by-value against the model:
  point lookups as sequences, range scans as ordered sequences, branch scans
  as sorted multisets (they carry no ORDER BY), aggregates and join counts as
  exact rows. No sum-only or count-only verification.
- Timed results are consumed through one harness-owned sink with identical
  semantics for every engine: a type tag, a length and the complete bytes of
  every value feed the checksum (ordered workloads in arrival order, the
  unordered branch scan as a sorted multiset). Time spent inside the sink is
  measured separately and reported per workload as `checksum_overhead_ms`.
- Any engine error, verification failure or cross-engine checksum divergence
  produces a machine-readable `failures` / `checksum_mismatches` entry in the
  JSON report (which is still written) and a nonzero process exit. Nothing is
  skipped or downgraded to a warning.
- Harness self-tests inject a bad balance,
  an equal-length changed name, a dropped tuple, a duplicated tuple and a
  failing adapter; each must make verification fail, while a permutation of
  an unordered result must pass.

### Comparability

Record prepare and plan reuse, session isolation, autocommit, result ownership and sink mode per engine. The durability-matched comparison uses SQLite WAL FULL and redb immediate. Keep SQLite NORMAL and relaxed redb in separate series. Report unsupported transaction semantics explicitly. Preserve independent model and checksum verification in every mode.

## Running

Coordinate timing through the [host build queue](../AGENTS.md#verification-cadence). Use a frozen checkout and [clean pinned wire dependency](../ROADMAP.md#wire-dependency) for current comparisons. The sibling diff hash in the manifest records provenance. Reject a dirty sibling for new baseline and candidate runs. The historical build fix below applies only to the historical TrixDB baseline.

Run benchmarks from the repository root using the watchdog. Use a new output path per run. Reserve quick mode for smoke checks. The [performance plan](../PERFORMANCE.md#decision-rules) defines comparison policy and the [qualification grid](../PERFORMANCE.md#qualification-grid) defines coverage.

```sh
python -B review/roadmap/check.py bench 1800 run --locked --release --bin sqlite_vs_trixdb -- --quick --out <unused-absolute-json-path>
```

## Layer harness and paired comparison

The layer harness lives in `src/g07/` with binaries `layer_baseline` and `g07_compare`.

```sh
python -B review/roadmap/check.py bench 3000 build --release --bin layer_baseline --bin g07_compare
python -B review/roadmap/check.py bench 3000 test --release --lib            # compare-tool negatives + CLI exit codes (needs g07_compare built)
python -B review/roadmap/check.py bench 1800 run --release --bin layer_baseline -- --list-grid
python -B review/roadmap/check.py bench 1800 run --release --bin layer_baseline -- --quick --out <unused-absolute-json-path>
```

### What a report is

`layer_baseline` writes one sealed JSON report (`schema_version` 1, `kind` `trixdb.g07.layer-report`, SHA-256 `integrity`).
Never overwrite a committed result: the tool refuses an existing `--out`.

* `manifest`: source revision, `dirty` flag and SHA-256 of `git diff HEAD -- crates Cargo.toml Cargo.lock`, `overlay` (see below),
  separate harness (`bench/`) revision/dirty/diff hash, sibling `tnswire` revision/dirty/patch hash, rustc, profile,
  opt level, cargo features, allocator, OS/arch/os_version/os_build/machine/CPU/RAM/available RAM/filesystem/device/power
  policy/background process and CPU-load snapshot, lockfile hashes (bench, workspace, sibling), seed, dataset manifest
  (rows, DDL, SHA-256 of the generated stream, including write/partition/commit-burst datasets), argv, timer overhead,
  and `comparable`, the settings two reports must share to be compared.
* `samples`: one per layer x workload x variant. Fields include (`layer, workload, seed, threads, ops, rows, elapsed_ns,
  allocs, bytes, copied, high_water, retained, latency, counters`) plus `variant` (`close` / `end_to_end`), `params`, `ttfr`, `queue_wait`,
  offered/achieved rate, `errors`, `contract` (isolation, autocommit, durability, prepared, result ownership, transaction size,
  sink, which settings were read back), `checksum` (expected from the generator vs observed), and `unavailable`
  (field -> reason). A field that was not measured is `null` with an entry there; nothing is defaulted to 0.
  `retained` is the signed net bytes allocated minus freed inside the timed scope at scope end (pre-scope buffers may
  be freed inside it). `counters` also carries structured `visited_cells`, `decoded_columns`, `decoded_rows`,
  `rejected_rows`, `variants`, `fallbacks`, `compile_count`, `conflicts`, `retries`, `waits`, `flushes`,
  `applied_bytes` and `publication_lock_duration_ns`; each is null with an `unavailable` entry when the build/layer
  cannot produce it. `decoded_rows` is the Session PlanStats sum of projected+full row decodes; `decoded_columns`,
  `rejected_rows` and `flushes` are null with a hook note when a stage counter recorded 0 on a path whose
  PlanStats/returned rows/commit publications show the action happened (partial stage wiring).
  `stage-profile` counters (`decoded_columns`, `rejected_rows`, `flushes`, `waits`, `stages`, `events`) require
  `--features instrument`; Session `PlanStats` (`counters.plan`, compile/fallback/variant fields) also require it.
  `publication_lock_duration_ns` is the `Stage::Publication` span (time holding the publication lock after
  acquisition) in instrumented builds. `visited_cells` and `applied_bytes` have no production counter yet and stay
  null with the exact hook request (owner B production hooks needed).
* `grid`: a record per grid point (`ran`, `not_selected`, `skipped` with reason, `failed`). `unavailable`: layer/workload
  combinations that cannot run, with the exact hook needed.

Allocator counts come from `g07::alloc::CountingAlloc` installed as the binary's global allocator: scoped to the timed region,
per thread (`alloc_threads`: harness, `worker:N`, and `engine_or_runtime` for threads the engine spawned, i.e. the commit
coordinator and TNS runtime workers). `high_water` is the peak of live bytes inside the scope across all threads and
`retained` is the signed net allocated-minus-freed bytes at scope end. `copied` is the commit coordinator's
`payload_bytes_cloned` delta on write paths and null elsewhere. Raw Redb/OrderedKv writes have no commit coordinator, so
both `counters.commit` and `copied` are null with that reason.

For the instrumentation overhead A/B pair build the same tree twice and run the same arguments just like the reported
release build:

```sh
python -B review/roadmap/check.py bench 3000 build --release --bin layer_baseline --bin g07_compare
python -B review/roadmap/check.py bench 3000 build --release --features instrument --bin layer_baseline
```

The Wave 1 baseline runner (`bench/wave1_baseline.py run` / `verify`) produces and checksum-verifies the evidence directory
under `review/evidence/wave1/performance/`, including the two matching quick invocations and the instrumentation pair.
It manages the shared timing marker before every timed child process.

Baseline provenance is checked from Git tree objects, not from a base label or artifact hash alone:

* `run` embeds the checked identities in every binary's report manifest (engine paths `crates/`, `Cargo.toml`,
  `Cargo.lock`; harness `bench/`; sibling `tnswire` revision/dirty/patch hash), then writes `provenance.json`,
  `verification.json` and `rejection-tests.json` beside `baseline-manifest.json`.
* Engine paths at the measured source revision are compared to the frozen base (`19fc6c9`) tree with
  `git ls-tree`/`git diff`; unexpected deltas or overlay use reject promotion. The current clean measured tree must still
  match the measured engine and harness trees, and the sibling must be clean at the recorded wire pin.
* `verify` rejects missing artifacts/reports, failed commands/checksums, workload/settings/seed/ops/row differences,
  dirty engine/harness/sibling trees, wrong clean wire pins and revision mismatch. `run` refuses to promote unless
  verification and all rejection-path tests pass. The Wave 1 final wire pin expected by default is
  `166f3fdad39368161eda5b94521ee77e22ac4a3e` (override with `--expected-wire-pin` only for explicit diagnostics).
* `publication_lock_duration_ns` is the publication lock-held span (`Stage::Publication`). The publication-lock
  acquisition wait is a separate, currently unavailable counter (null with hook request) and is recorded distinctly in
  `provenance.json`.

### Layers

PK read (`SELECT grp, v ... WHERE id = :1`, seeded ids, identical projection and sink at every layer) and the write chain
(identical row, index and unique-guard keys through one immediate commit; key set precomputed through the RowStore path and replayed
verbatim at Redb / OrderedKv / Transaction, state verified key by key afterwards):
Redb (raw redb file seeded from the engine's own bytes), OrderedKv (`RedbKv` snapshot / `apply_batch`), Transaction,
RowStore (`scan_table_rows`, `write_row_and_indexes`), Physical (`planner::plan_query` + executor drain from a parsed AST),
Session (prepared / unprepared), Wire (loopback `Database::serve_tns` with a catalog user from `bootstrap_admin`, client `oracle-thin`).
Physical writes are reported unavailable (no public DML entry without a Session). Physical reads cannot separate a cached program
hit from planning; the sample says so.

### Grid

`--list-grid` prints every configured axis and value with `runnable`, `runnable(heavy)` or `skipped` and the reason.
Select with `--axis size,projection`, `--point axis=value`, `--grid-all` (all non-heavy), or `--quick` (matrix plus one point
per axis). Heavy points (1M rows, 1k/10k-row transactions, 1000 partitions) run only when named. `--no-matrix` skips the layer matrix.

### Paired comparison

```sh
g07_compare run --baseline BASE.exe --candidate CAND.exe --pairs 5 --out-dir <new dir> -- --out-is-added --seed 1 ...layer_baseline args
g07_compare compare --dir <dir> [--json <new file>] [--fail-on-regression] [--exploratory]
g07_compare validate REPORT.json...
```

(`run` appends `--out`, `--pair-index`, `--role`, `--order` itself; do not pass them.) Pair 0 runs baseline first, pair 1 candidate
first, and so on. `compare` needs at least 5 pairs for a claim (`--exploratory` prints numbers with no claim), keeps raw per-request
latencies from each run, takes the paired median of per-run ratios (throughput, p50, p95, p99, max) with a 95% bootstrap interval
over pairs, flags throughput below -5% and p99 above +10% as `regression` only when the interval excludes no-change (`review` when
it spans it), and refuses a p99 verdict below 1000 requests per run. Exit codes: 0 ok, 2 missing/corrupt/schema/checksum/incomparable
input, 3 fewer than 5 pairs, 10 credible regression with `--fail-on-regression`, 64 usage.

### Reconstructing the earlier baseline

The last pre-G08 commit `b773fc0` does not build on its own (`session/account.rs` reads `Principal.name`; the fix is
`bench/patches/build-fix-principal-name.patch`). The baseline is therefore `b773fc0` + that patch + the bench overlay, and every
report says so in `manifest.source` (`dirty: true`, `dirty_diff_sha256`, `overlay.base_revision`, `overlay.patches`, file hashes).

```sh
python -B bench/g07_overlay.py create                 # worktree ../trixdb-wt-prega at b773fc0, patch applied, tools copied
cd ../trixdb-wt-prega
python -B review/roadmap/check.py bench 3000 build --release --bin layer_baseline --bin g07_compare
python -B review/roadmap/check.py bench 1800 run --release --bin layer_baseline -- --quick --out <unused-absolute-json-path>
python -B bench/g07_overlay.py refresh   # after editing the tools, re-copy them (keeps the built deps)
python -B bench/g07_overlay.py remove --dir ../trixdb-wt-prega     # from the main tree when finished
```

For the paired baseline run build both trees, then `g07_compare run --baseline <prega>/bench/target/release/layer_baseline --candidate <new>/bench/target/release/layer_baseline ...`
with identical flags and seed on the same host. The tools are written against the current engine API; for a tree without
`crates/trixdb-ir` the overlay applies `bench/patches/tools/pre-g08-api.patch` to the copied files, which maps them to that tree's
entry points without changing the workloads. An edit to the tools near a patched line requires regenerating that patch.
