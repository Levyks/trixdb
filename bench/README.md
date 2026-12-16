# Embedded SQL benchmark

This directory contains a standalone benchmark harness comparing trixdb with
other embedded/in-process SQL databases. It is intentionally a separate Cargo
workspace so benchmark-only dependencies (SQLite, GlueSQL, DuckDB) never become
dependencies of the pure-Rust trixdb crates.

Compared engines:

- `trixdb-memory`, `trixdb-file`
- `sqlite-memory`, `sqlite-file` (`rusqlite` with bundled SQLite)
- `gluesql-memory`, `gluesql-redb`
- `duckdb-memory`, `duckdb-file` (`PRAGMA threads=1` for a single-threaded comparison)

The results in this directory were collected on Windows with an AMD Ryzen 7
8700F using `rustc 1.98.0`. They are microbenchmarks, not a universal performance
model; rerun them on the target machine before making capacity decisions.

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
- Harness self-tests (`cargo test` in this workspace) inject a bad balance,
  an equal-length changed name, a dropped tuple, a duplicated tuple and a
  failing adapter; each must make verification fail, while a permutation of
  an unordered result must pass.

Important comparability notes:

- SQLite and DuckDB use cached prepared statements, including cached query plans.
  trixdb receives constant SQL text plus positional bind values and has a
  per-session parsed-SQL cache plus a conservative cached-plan fast path for
  simple single-table SELECTs (including the point-select workload here).
  INSERT/UPDATE/DELETE and non-simple SELECTs still bind and plan each execution.
- SQLite file mode is configured as `journal_mode=WAL` and
  `synchronous=NORMAL`. Default trixdb file mode pays a stronger synchronous
  redb commit/durability cost; `trixdb-file-volatile` shows the explicit opt-in
  relaxed-durability mode described below rather than weakening the default.
- trixdb's Oracle session starts transactions lazily. Consecutive read-only
  statements therefore share one MVCC snapshot until a write transaction is
  committed; the comparator engines use their normal embedded autocommit/read
  behavior. Write workloads use explicit equally shaped transactions.
- GlueSQL memory storage does not provide real transaction control; the harness
  treats its transaction begin/commit calls as no-ops.
- DuckDB is primarily an embedded analytical database, so it is included as a
  useful in-process SQL reference point rather than as an OLTP design twin.

## Running

Use Cargo rather than invoking the executable directly; Cargo arranges the
DuckDB dynamic-library path on Windows:

```powershell
cd bench
cargo run --release -- --out results.json
```

Useful variations:

```powershell
cargo run --release -- --quick
cargo run --release -- --engines trixdb-file,trixdb-memory,sqlite-file --out results.json
cargo run --release --bin trixdb_phase_probe -- memory
cargo run --release --bin trixdb_phase_probe -- file
```

`trixdb_phase_probe` isolates parse, point execution, scan, aggregate,
large-transaction write, and single-statement commit phases for trixdb.

## Optimization result

The first baseline exposed severe write-transaction, scan-planning, join, and
aggregation bottlenecks. The optimization pass included:

- a bounded per-session parsed-SQL cache plus a cheap bypass for statements
  that cannot contain `NEXTVAL`/`CURRVAL`;
- write-key validation directly from commit write sets instead of duplicated
  conflict-key vectors;
- a same-batch fast path that avoids unnecessary conflict-set allocation for a
  single commit;
- dropping transaction snapshots before enqueueing commits, preventing
  copy-on-write amplification in `InMemoryKv`;
- savepoint undo maps instead of repeatedly scanning/appending undo vectors;
- implicit transaction commit only when the transaction actually wrote data;
- merged/redundant and contradictory scan-bound handling in the planner;
- secondary-index scans with exact key bounds instead of broad scans plus
  residual filtering;
- conservative extraction of single-table WHERE predicates for scan access paths in inner joins;
- direct column projection that moves projected values instead of evaluating and cloning them;
- hash-based aggregate grouping instead of linear group lookup;
- shared `Arc` catalog table definitions instead of deep-copying table metadata
  for every lookup.

Throughput numbers are operations/second. "Before" is `results-baseline.json`;
trixdb "after" is `results-optimized-trixdb-only.json`.

| workload | trixdb-file before | after | speedup | trixdb-memory before | after | speedup |
|---|---:|---:|---:|---:|---:|---:|
| `bulk_insert` | 13,015 | 35,165 | 2.70x | 19,836 | 114,247 | 5.76x |
| `point_select` | 38,435 | 166,813 | 4.34x | 40,435 | 187,261 | 4.63x |
| `range_scan_100_rows` | 7,223 | 12,560 | 1.74x | 5,935 | 15,046 | 2.54x |
| `index_branch_scan` | 7,905 | 15,672 | 1.98x | 9,402 | 23,668 | 2.52x |
| `aggregate_group_by` | 173 | 395 | 2.28x | 175 | 437 | 2.50x |
| `transfer_txn_2_updates_1_insert` | 386 | 632 | 1.64x | 259 | 19,954 | 77.17x |
| `join_audit_count` | 182 | 4,312 | 23.73x | 193 | 5,181 | 26.79x |

The phase probe shows where the largest in-memory gain came from:

| probe | memory before | memory after | speedup |
|---|---:|---:|---:|
| point select execute | 38.6 µs | 5.5 µs | 7.0x |
| range scan, 100 rows | 209.9 µs | 67.1 µs | 3.1x |
| grouped aggregate | 8.56 ms | 2.40 ms | 3.6x |
| insert inside one large transaction | 190.8 µs | 7.3 µs | 26.2x |
| single-row insert + commit | 6.20 ms | 21.7 µs | 285.6x |
| point update + commit | 5.39 ms | 25.3 µs | 213.2x |

The dramatic in-memory commit improvement is primarily from avoiding snapshot
copy-on-write amplification and redundant commit-conflict work. File-backed
single-write commits are still dominated by synchronous storage durability:
about 1.71 ms for insert+commit and 1.19 ms for update+commit in the final probe.

## Second optimization round

The second round attacked the remaining bottlenecks listed above:

- **Projection-aware row decoding.** Scans now decode only the columns the
  query actually references (`decode_row_projected` in `trixdb-storage`),
  parsing the postcard row representation directly and substituting `NULL` for
  omitted columns so column indexes are preserved. Column usage is analyzed per
  query with a conservative AST visitor: wildcards, unqualified references, and
  any uncertainty mark more columns as needed, never fewer.
- **Simple SELECT plan caching.** Single-table SELECTs with direct column
  projections and ANDed column/placeholder comparisons are compiled once per
  SQL text into a conservative cached plan (`simple_plan.rs`). Cached plans are
  keyed by SQL string, validated against a monotonic catalog generation so DDL
  invalidates them, and still re-instantiate bind values and re-analyze access
  paths on every execution, so changed binds can switch between point, range,
  index, and full-scan access. ORDER BY ordinals, aliases, and source-column
  references are supported.
- **Indexed nested-loop join lookup.** For inner joins whose right input is a
  base table with an ordered access path on the join key, the planner uses the
  already-materialized outer rows (capped at 128 distinct keys) as lookup keys
  and scans only matching right-side index ranges instead of the full right
  table. The lookup is purely a scan restriction: the original join predicate
  still runs unchanged, duplicate outer keys cannot duplicate right rows
  (row-key deduplication), and NULL keys never match, preserving SQL semantics.
- **Covering index scans.** When the join key is the only right-side column the
  query needs and it has an exact key representation (integer, timestamp,
  boolean, varchar, bytes), rows are reconstructed directly from the index keys
  with no base-row probes at all. Decimal and float keys are excluded because
  their order-preserving encoding normalizes SQL-visible representation
  details (scale, signed zero). Round-trip decoding is pinned by unit tests.
- **Explicit relaxed durability modes.** `RedbDurability::Eventual`/`None` are
  opt-in relaxed modes; the default `Immediate` is unchanged. `None` is
  explicitly volatile: single-file commits are visible in process but may vanish
  after a crash, while `sync()`/clean close flush them. Multi-partition atomic
  batches, roll-forward recovery records, and startup metadata writes always
  remain immediately durable. The harness measures this mode as
  `trixdb-file-volatile`; it is a documented durability tradeoff, not a
  benchmark hack.
- plus a cheaper hash join inner loop (reference-counted outer rows instead of
  per-probe deep row clones) and shared immutable scan rows instead of an
  up-front second copy.

## Current comparison

All rows below are from `results-final.json`, one run with identical workloads
and matching checksums across every engine. Numbers are operations/second;
higher is better.

| workload | trixdb-file | trixdb-file-volatile | trixdb-memory | sqlite-file | sqlite-memory | gluesql-memory | gluesql-redb | duckdb-memory | duckdb-file |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `bulk_insert` | 36,384 | 55,433 | 117,186 | 418,123 | 1,373,287 | 99,012 | 27,275 | 3,502 | 3,323 |
| `point_select` | 332,817 | 271,448 | 395,742 | 422,779 | 1,271,375 | 68,786 | 965 | 3,289 | 3,281 |
| `range_scan_100_rows` | 25,242 | 25,584 | 29,559 | 31,913 | 42,735 | 743 | 204 | 1,897 | 1,734 |
| `index_branch_scan` | 17,499 | 17,425 | 31,206 | 53,163 | 58,665 | 992 | 878 | 2,345 | 1,752 |
| `aggregate_group_by` | 475 | 490 | 548 | 1,539 | 1,524 | 694 | 190 | 1,876 | 1,907 |
| `transfer_txn_2_updates_1_insert` | 638 | 3,842 | 22,893 | 20,010 | 281,785 | 530 | 169 | 863 | 441 |
| `join_audit_count` | 7,281 | 6,016 | 12,341 | 77,061 | 93,226 | 758 | 262 | 1,352 | 1,293 |

Progress against the first-round optimized baselines (memory mode):

| workload | round 1 | round 2 | speedup |
|---|---:|---:|---:|
| `point_select` | 187,261 | 395,742 | 2.11x |
| `range_scan_100_rows` | 15,046 | 29,559 | 1.96x |
| `index_branch_scan` | 23,668 | 31,206 | 1.32x |
| `aggregate_group_by` | 437 | 548 | 1.25x |
| `transfer_txn_2_updates_1_insert` | 19,954 | 22,893 | 1.15x |
| `join_audit_count` | 5,181 | 12,341 | 2.38x |

Durability modes for file-backed transfer transactions: 638 txn/s with default
immediate durability versus 3,842 txn/s (6.0x) with the explicit volatile mode.
Reads do not meaningfully differ between the modes, as expected: durability
only affects commit latency.

Interpretation:

- trixdb now beats GlueSQL memory in every workload except grouped aggregation
  (548 vs 694 ops/s) and is far ahead of GlueSQL-redb everywhere. It remains
  far ahead of DuckDB on every OLTP-shaped workload except aggregation, where
  DuckDB's vectorized execution leads by roughly 3.4x.
- trixdb file-mode point selects are now within variance of SQLite file mode
  in this run (333k vs 423k — trixdb remains behind, but they are the same order
  of magnitude), and range scans are close (25k vs 32k). SQLite memory remains
  about 3.2x faster on point selects, 1.4-1.9x on scans, 2.8x on aggregation,
  7.6x on the join/count, and 12x on small write transactions.
- The remaining transfer-transaction gap is mostly per-statement binding,
  planning, and executor overhead for INSERT/UPDATE (the plan cache currently
  covers only simple SELECTs) plus generic `Value`-based execution.

Final phase-probe numbers for memory mode:

| probe | time |
|---|---:|
| parse point select | 7.5 µs |
| `SELECT 1 FROM DUAL` | 2.6 µs |
| point select execute (cached simple plan) | 2.2 µs |
| range scan, 100 rows | 26.3 µs |
| grouped aggregate | 1.91 ms |
| insert inside one large transaction | 7.3 µs |
| single-row insert + commit | 21.4 µs |
| point update + commit | 23.0 µs |

## Remaining bottleneck hypotheses

1. **DML planning/execution:** INSERT/UPDATE/DELETE still bind and plan on every
   execution and run through the fully generic executor. Extending the cached
   simple-plan machinery to single-row DML is the largest remaining
   write-transaction lever.
2. **True streaming scans:** scans still materialize `Vec<KvPair>` at the
   storage layer and `Vec<Row>` at the scan operator before pull-based
   execution. redb iterators are lifetime-bound, so streaming needs an
   architectural change rather than a local optimization; the current pull
   operators (hash join, aggregation) materialize anyway.
3. **Fixed per-statement overhead:** even `SELECT 1 FROM DUAL` costs about
   2.6 µs through session execution (transaction-state management, snapshot
   acquisition, catalog access, result construction). SQLite memory answers a
   prepared point query in about 0.7 µs; closing this gap means shaving fixed
   costs across the whole session path.
4. **Aggregation representation:** grouping is hash-based, but aggregate
   evaluation still uses generic `Value` arithmetic per row.
5. **Default file durability:** immediate-durability commits remain dominated by
   redb synchronous commit cost. The volatile mode exists for users who
   explicitly accept the weaker guarantee.

## Validation after the second round

- result checksums and row counts matched across all benchmark engines;
- `cargo fmt --all --check` passed for the root workspace and benchmark crate;
- strict `cargo clippy --workspace --all-targets -- -D warnings` passed for the
  root workspace and benchmark crate;
- `cargo test --workspace` passed with zero failures, including new regression
  coverage for cached-plan DDL invalidation, ORDER BY through cached plans,
  join lookup duplicate/NULL semantics, covering index reconstruction (integer
  and multi-byte/embedded-NUL varchar keys, ascending and descending), and
  volatile-durability flush-on-close behavior.

## Current results (schema v2, 2026-01-31, post-roadmap engine)

`results-v2-current.json` — all checksums identical across every engine
(hard verification passed). 5,000-account workload, Windows/Ryzen 8700F:

| workload | trixdb-mem | trixdb-file | sqlite-mem | sqlite-file | reading |
|---|---:|---:|---:|---:|---|
| point select | 2.9µs | 3.0µs | 0.7µs | 2.4µs | sqlite ahead 1.2-4× |
| range scan 100 rows | 47µs | 42µs | 22µs | 23µs | sqlite ~2× |
| index branch scan | 45µs | 61µs | 17µs | 18µs | sqlite ~3× |
| grouped aggregate | 2,074µs | 1,981µs | 698µs | 668µs | sqlite ~3× |
| join+count | 242µs | 218µs | 10µs | 12µs | **sqlite 18-24× — biggest genuine gap** |
| transfer txn (durability-matched*) | — | 153µs | — | 46µs | sqlite 3.3× |
| bulk insert rows/s (durability-matched*) | — | 77k | — | 195k | sqlite 2.5× |

\* Write comparisons must be durability-matched: `sqlite-file` here runs
WAL + `synchronous=NORMAL` (no per-commit fsync — commits can be lost on
power failure), so the honest comparator is `trixdb-file-volatile`
(redb durability None), not the default `trixdb-file`, which fsyncs every
commit and pays 7.8× for it on the transfer workload (1,183µs vs 153µs).
trixdb's default is the safe one; sqlite's numbers in this harness are not
power-loss-durable.

## Turso comparison (schema v2, added 2026-02-01)

`results-v2-current.json` now includes `turso-file`/`turso-memory` (turso
0.8.4, the pure-Rust SQLite rewrite). Zero checksum mismatches across all
11 engines — every engine returned byte-identical results on every
workload. Head-to-head (5,000-account workload):

| workload | trixdb-mem | turso-mem | trixdb-file | turso-file | reading |
|---|---:|---:|---:|---:|---|
| point select | 1.9µs | 11.4µs | 2.0µs | 10.6µs | **trixdb 5-6× faster** |
| range scan 100 rows | 33µs | 61µs | 24µs | 35µs | trixdb 1.5-1.9× faster |
| index branch scan | 35µs | 37µs | 35µs | 34µs | parity |
| grouped aggregate | 1,322µs | 1,109µs | 1,485µs | 938µs | turso 1.2-1.6× faster |
| join+count | 137µs | 32µs | 153µs | 31µs | **turso 4-5× faster — trixdb's biggest gap** |
| bulk insert rows/s | 144k | 337k | 51k | 83k | turso 1.6-2.4× faster |
| transfer txn | 19µs | 17µs | 1,153µs | 949µs | parity (both durable) |

Durability note that makes the file-mode write comparison meaningful:
turso's default is `synchronous=FULL` — fsync per commit, the same
durability contract as trixdb-file's immediate mode. The file-mode
transfer-txn parity (949µs vs 1,153µs) is therefore a genuine
apples-to-apples durable-commit comparison, unlike sqlite-file's 47µs
WAL/NORMAL number, which can lose commits on power failure. Turso's
write cost is its fsync; so is trixdb's.

Interpretation:

- **trixdb wins the read path against turso.** Turso pays 10µs+ even for
  a primary-key point select (sqlite-c does it in 0.6µs) — per-operation
  async/statement-machinery overhead in a young engine. trixdb's direct
  index probe is 5-6× cheaper.
- **turso wins joins, bulk insert, and grouped aggregation** — it
  inherits sqlite-grade query planning (the join gap is now confirmed
  against TWO independent sqlite-family implementations, so it is
  unambiguously a trixdb planner/execution gap, not an artifact).
- Against sqlite-c itself, turso is uniformly slower (2-18× depending on
  workload) — the rewrite has not yet caught the original. Since trixdb
  beats turso on reads and loses to sqlite on reads, the engine-maturity
  ordering on this workload is consistent: sqlite-c > turso ≈ trixdb
  overall, with trixdb ahead on point/range reads and behind on
  joins/aggregation/bulk writes.

Same-technology reference point: against `gluesql-redb` — the other
pure-Rust redb-backed SQL engine — trixdb wins every workload by 5-25×
(e.g. join 218µs vs 3,855µs). The gap to SQLite is engine maturity, not
the Rust/redb substrate: sqlite is 25 years of C optimization with no
MVCC overlay merge, no ordering-preserving key codec, and a
byte-comparable key format trixdb deliberately trades away for type
correctness. DuckDB's OLAP vectorized shape is worst-in-class at this
OLTP small-scale workload (300µs+ point selects) — engine-shape mismatch,
not a slowness bug.

## G07 layer harness, workload grid and paired comparison

Sources: `src/g07/` (library `g07`), `src/bin/layer_baseline.rs`, `src/bin/g07_compare.rs`, `build.rs`.
Cargo is always run through the watchdog from the TrixDB root. Build the two tools by name:
several legacy probes under `src/bin` (`group_probe`, `join_stats_probe`, `covercheck`, `trixdb_phase_probe`, `outer_join_probe`, ...)
still call the old async API and do not compile, so a bare `cargo build`/`cargo test` of this package fails independently of G07.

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
  sibling `tnswire` revision/dirty/patch hash, rustc, profile, opt level, cargo features, allocator, OS/arch/CPU/RAM,
  seed, dataset manifest (rows, DDL, SHA-256 of the generated stream), argv, timer overhead, and `comparable`,
  the settings two reports must share to be compared.
* `samples`: one per layer x workload x variant. Fields follow G07.md (`layer, workload, seed, threads, ops, rows, elapsed_ns,
  allocs, bytes, copied, high_water, latency, counters`) plus `variant` (`close` / `end_to_end`), `params`, `ttfr`, `queue_wait`,
  offered/achieved rate, `errors`, `contract` (isolation, autocommit, durability, prepared, result ownership, transaction size,
  sink, which settings were read back), `checksum` (expected from the generator vs observed), and `unavailable`
  (field -> reason). A field that was not measured is `null` with an entry there; nothing is defaulted to 0.
* `grid`: a record per grid point (`ran`, `not_selected`, `skipped` with reason, `failed`). `unavailable`: layer/workload
  combinations that cannot run, with the exact hook needed.

Allocator counts come from `g07::alloc::CountingAlloc` installed as the binary's global allocator: scoped to the timed region,
per thread (`alloc_threads`: harness, `worker:N`, and `engine_or_runtime` for threads the engine spawned, i.e. the commit
coordinator and TNS runtime workers). `high_water` is the peak of live bytes inside the scope across all threads. `copied` is the
commit coordinator's `payload_bytes_cloned` delta on write paths and null elsewhere.

### Layers

PK read (`SELECT grp, v ... WHERE id = :1`, seeded ids, identical projection and sink at every layer) and the write chain
(identical row, index and unique-guard keys through one immediate commit; key set precomputed through the RowStore path and replayed
verbatim at Redb / OrderedKv / Transaction, state verified key by key afterwards):
Redb (raw redb file seeded from the engine's own bytes), OrderedKv (`RedbKv` snapshot / `apply_batch`), Transaction,
RowStore (`scan_table_rows`, `write_row_and_indexes`), Physical (`planner::plan_query` + executor drain from a parsed AST),
Session (prepared / unprepared), Wire (loopback `Database::serve_tns` with a catalog user from `bootstrap_admin`, client `oracle-rs`).
Physical writes are reported unavailable (no public DML entry without a Session). Physical reads cannot separate a cached program
hit from planning; the sample says so.

### Grid

`--list-grid` prints every axis/value from G07.md with `runnable`, `runnable(heavy)` or `skipped` and the reason.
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

### Retrospective pre-G08 baseline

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
The pre-G08 same-host measurement itself has not been run by this assignment.

### Status of the G07 harness at integration

Honest state when this branch was merged into `v2`; nothing here is a measurement.

* **Executed at integration:** `build --release --bins` (all binaries compile against the merged engine), `test --release --lib`
  (19 passed: compare-tool negatives and CLI exit codes) and `layer_baseline --list-grid`. No `layer_baseline` run was made, so
  no grid point has been measured on the merged tree and no `layer_baseline` result file is committed. Which points the branch
  author executed before handing over is not recorded in the repository and is not claimed here.
* **Not executed:** every grid point on the merged tree, the paired comparison (`g07_compare run`/`compare`), the Linux
  environment point, `exceeds_cache` (no cache-size knob on `RedbKv`), `exceeds_ram` (release-campaign host), and the heavy points
  (1M rows, 1k/10k-row transactions, 1000 partitions), which run only when named. `p1_touch2` and `p1_touchmany` are skipped
  by construction.
* **Pre-G08 baseline procedure is unfinished.** The overlay in `bench/patches/build-fix-principal-name.patch` fixes only the
  `Principal.name` read. A second hunk is needed for the baseline to build: `Credentials::empty()` must become
  `Credentials::default()`. Until the overlay carries both hunks, `g07_overlay.py create` does not produce a building tree and no
  pre-G08 report exists.
* **Finding from `partition_load_probe` (not fixed here):** within one transaction, every row written to a partition that was
  created earlier in that same transaction repeats the partition creation path, because `find_or_create_partition` in
  `crates/trixdb-sql/src/rowstore/mutate.rs` does not see the partition created earlier in the transaction. The probe measured
  about 92 ms per row for such a partition against about 0.12 ms per row for a plain table. Any partition workload that creates
  partitions and fills them in one transaction measures this path, not steady-state insert cost.
