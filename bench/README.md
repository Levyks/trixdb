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
point selects, range scans, grouped aggregates, and join counts are identical
across all engines, which validates comparable query results rather than only
measuring query submission time. `ops/s` uses the operation unit named in the
workload: rows for bulk insert, statements for selects/scans/aggregates/joins,
and complete multi-statement transactions for transfers. For bulk insert the
per-operation latency fields describe batch latency, while throughput is rows
per second.

Important comparability notes:

- SQLite and DuckDB use cached prepared statements, including cached query plans.
  trixdb receives constant SQL text plus positional bind values and has a small
  per-session parsed-SQL cache, but still binds and plans each execution.
- SQLite file mode is configured as `journal_mode=WAL` and
  `synchronous=NORMAL`. trixdb file mode currently pays a stronger synchronous
  redb commit/durability cost. This is intentionally not weakened just to win a
  benchmark.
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

## Current comparison

`trixdb` and SQLite rows below are from the optimized run. GlueSQL and DuckDB
implementation/configuration did not change, so their reference values are from
the baseline run with the same workload.

| workload | trixdb-file | sqlite-file | trixdb-memory | sqlite-memory | gluesql-memory | gluesql-redb | duckdb-memory | duckdb-file |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `bulk_insert` | 35,165 | 366,574 | 114,247 | 1,174,619 | 56,570 | 17,294 | 2,772 | 2,980 |
| `point_select` | 166,813 | 320,518 | 187,261 | 1,004,823 | 47,109 | 678 | 2,140 | 3,019 |
| `range_scan_100_rows` | 12,560 | 44,743 | 15,046 | 41,761 | 466 | 243 | 1,035 | 1,479 |
| `index_branch_scan` | 15,672 | 68,027 | 23,668 | 49,680 | 608 | 903 | 1,628 | 1,379 |
| `aggregate_group_by` | 395 | 1,547 | 437 | 1,343 | 407 | 132 | 1,201 | 1,277 |
| `transfer_txn_2_updates_1_insert` | 632 | 20,819 | 19,954 | 273,658 | 361 | 88 | 507 | 326 |
| `join_audit_count` | 4,312 | 62,709 | 5,181 | 87,007 | 763 | 220 | 783 | 835 |

Interpretation:

- trixdb is now broadly competitive with GlueSQL for this OLTP-shaped workload
  and is much faster than DuckDB on point/write-heavy operations. DuckDB remains
  stronger at larger scans and aggregation because that is its design center.
- SQLite remains ahead, especially in cached prepared-statement point queries,
  small write transactions, scan execution, and joins. That is expected: SQLite
  is a mature C engine with prepared plans and a highly optimized storage path.
- trixdb file-mode point selects are within about 2x of SQLite file mode in this
  run; scans and aggregates are roughly 2-4x behind; small write transactions
  and join/count queries remain more than an order of magnitude behind.
- trixdb memory mode is useful for moderate OLTP workloads, but the remaining
  write-transaction gap to SQLite memory is still large.

## Remaining bottleneck hypotheses

1. **Prepared planning:** parsed SQL is cached per session, but there is no
   prepared bind/plan cache, so repeated statements still pay binding and
   planning work each time. SQLite and DuckDB cache prepared statements,
   including their plans, in this harness.
2. **Row materialization:** base scans materialize owned row values before
   executor operators consume them. Secondary-index scans also probe the row
   table for every index entry. There is no streaming scan, covering-index
   scan, or projection-aware partial row decode yet.
3. **Join strategy:** joins are hash/table-scan oriented; there is no nested-loop
   secondary-index join for selective outer inputs.
4. **File durability:** each trixdb file commit performs durable redb work and
   participates in the roll-forward multi-partition protocol. SQLite's WAL +
   `synchronous=NORMAL` comparison is less strict. Any durability relaxation
   should be an explicit, configurable design decision rather than a benchmark
   hack.
5. **Aggregation representation:** grouping is now hash-based, but aggregate
   evaluation still uses generic `Value` values and decodes input columns that a
   more specialized executor could avoid.

## Validation after optimization

- result checksums and row counts matched across all benchmark engines;
- `cargo fmt --all --check` passed for the root workspace and benchmark crate;
- strict `cargo clippy --workspace --all-targets -- -D warnings` passed for the
  root workspace and benchmark crate;
- `cargo test --workspace` passed: 172 tests, 0 failures.
