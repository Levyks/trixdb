# Campaign 3 baseline: profile of query patterns (2026-12-18)

The first Campaign 3 measurement: no engine code was changed. The goal is a broad, reviewable picture of where
TrixDB spends time and memory across the query shapes applications send, so a reviewer can choose what to
investigate first. Every number here comes from files in this directory; the commands that produced them are below.

> **Later rounds:** [round 1](../round1-2026-12-18/README.md) fixed the leads below and reran everything. It also
> found that the prepared-write slowdown and retained memory reported here came from the background janitor's guard
> sweep, which copied the whole database every minute, not from prepared statements.

**Start with [`summary/`](summary/)**, then the observations at the end of this file. Raw data stays beside it.

## What was measured

| Directory | Tool | What it is |
|---|---|---|
| `latency/` | `bench/src/bin/query_patterns.rs` (new) | 26 application query shapes, both dialects, unprepared text and prepared, memory backend twice and durable file backend once. Per-execution latency, allocations, peak and retained memory |
| `layers/` | `layer_baseline` (g07 harness, [bench/README.md](../../../../bench/README.md#layer-harness-and-paired-comparison)) | The same work measured at each engine layer: Redb, OrderedKv, Transaction, RowStore, Physical, Session, Wire. Every non-heavy grid point on the file backend; a quick matrix on memory |
| `instrument/` | `layer_baseline --features instrument` | Quick matrix with engine stage clocks and plan counters. Probe overhead inflates its timings |
| `engines/` | `sqlite_vs_trixdb` | 23 application workloads on TrixDB and SQLite (memory and durable file), checksummed against an independent model |
| `alloc-sites/` | `query_patterns` built with `--features dhat-heap` and debug info | dhat heap profiles of 13 patterns per dialect (memory, prepared, 20 + 200 executions): which code paths allocate, with source lines. Open `dhat-heap.json` in [dh_view](https://nnethercote.github.io/dh_view/dh_view.html) |
| `cpu/` | samply 0.13.1 (ETW via xperf) via `bench/campaign3/record_cpu_profiles.ps1` | Sampled CPU call stacks (4 kHz) while one prepared pattern loops for 10 s; 16 patterns per dialect on memory, 2 durable-write profiles. `query_patterns.symbols.json` names the TrixDB frames (see below) |
| `summary/` | `bench/campaign3/analyze.py` | Tables derived from all of the above |
| `logs/`, `status.txt` | `bench/campaign3/run_baseline.sh` | Console output and exit status of every step |

### The query patterns

Data per dialect, generated from seed `0x5452495844422026`: 10,000 customers (indexed region), 50,000 orders
(indexes on customer and on status+created), 100,000 order lines (primary key order+line), 100 documents of
100 KiB (CLOB / LONGTEXT), 1,000 counters. Each pattern runs 200 untimed then up to 2,000 timed executions,
stopping after a 20 s budget (slow patterns therefore have fewer, recorded as `n`). Every execution drains all
rows and folds them into a checksum. Writes are one transaction each, including the COMMIT; MySQL writes open
it with `START TRANSACTION`.

| Family | Patterns |
|---|---|
| point | `pk_point`, `pk_miss`, `in_list_10` |
| index / range | `secondary_eq`, `pk_range_100`, `index_order_limit` |
| scan / aggregate | `count_star`, `scan_filter`, `group_by_status`, `join_group_region`, `distinct_region` |
| join | `join_pk_2`, `left_join_3`, `join_range_100` |
| sort / window / subquery | `top_n_sort`, `window_row_number`, `exists_correlated`, `scalar_subquery` |
| LOB | `lob_read_100k`, `lob_write_100k` |
| write | `insert_commit`, `insert_100_commit`, `update_pk_commit`, `update_index_range_commit`, `delete_insert_commit`, `upsert_commit` (MERGE / ON DUPLICATE KEY) |

The SQL of every pattern is recorded in each sample's `sql` field.

## Environment and provenance

- Engine and harness revision `40f34c0701d8bb004bc4204422552b6b5bef1d15` (clean), `tnswire` `6e1d006f2f61eab4342df97ba197e996672ff05f`
  (clean); both embedded in every report.
- Release build, `opt-level=3`, system allocator wrapped by the g07 counting allocator; rustc 1.98.0, `x86_64-pc-windows-msvc`.
  The CPU-profile binary is the same release build with debug info (`CARGO_PROFILE_RELEASE_DEBUG=true`); the dhat binary
  replaces the counting allocator and also carries debug info.
- samply did not read the 680 MB PDB and named every TrixDB function `fun_<rva>`. `bench/campaign3/symbolize_cpu.py` resolved
  all 40,299 TrixDB frame addresses through Windows dbghelp, after checking the PDB matches the profiled build, into
  `cpu/query_patterns.symbols.json`. Inlined callees are attributed to the function they were inlined into. System DLLs
  without public symbols appear as `ntdll.dll!fun_…` (heap internals) and `vcruntime140.dll!fun_…` (memcpy/memmove/memcmp).
- AMD Ryzen 7 8700F (8 cores / 16 threads), 34 GB RAM, Windows 11 Home build 26300, NTFS on a PNY CS900 SSD, high-performance
  power plan. Two idle Docker containers from an earlier session were running (about 1–2 % CPU); nothing else.
- Single host, closed loop, one session per pattern. No product service targets are declared yet.

### Reproduce

```sh
python -B review/roadmap/check.py bench 2400 build --locked --release --bin layer_baseline --bin g07_compare --bin sqlite_vs_trixdb --bin query_patterns
python -B review/roadmap/check.py bench 2400 build --locked --release --features instrument --bin layer_baseline --target-dir target/instrument
CARGO_PROFILE_RELEASE_DEBUG=true python -B review/roadmap/check.py bench 2400 build --locked --release --bin query_patterns --target-dir target/prof
CARGO_PROFILE_RELEASE_DEBUG=true python -B review/roadmap/check.py bench 2400 build --locked --release --features dhat-heap --bin query_patterns --target-dir target/dhat
bash bench/campaign3/run_baseline.sh review/evidence/campaign3/<new-run>
# elevated PowerShell:
powershell -ExecutionPolicy Bypass -File bench\campaign3\record_cpu_profiles.ps1 -OutDir review\evidence\campaign3\<new-run>\cpu
python -B bench/campaign3/symbolize_cpu.py review/evidence/campaign3/<new-run>   # needs the target/prof PDB
python -B bench/campaign3/analyze.py review/evidence/campaign3/<new-run>
```

`STEPS="alloc"` (or any of `patterns layers instrument engines alloc`) reruns selected groups of the driver. Recording
needs the Windows Performance Toolkit (`winget install Microsoft.WindowsADK --override "/features
OptionId.WindowsPerformanceToolkit /quiet /norestart"`) and an elevated prompt.

The raw CPU profiles open in the Firefox Profiler with `samply load cpu/<name>.json.gz`.

## Reliability

- The two memory runs agree closely: median p50 ratio 1.004 across 104 samples (range 0.63–1.69; the extremes are
  MySQL prepared writes). `spread` in `summary/patterns.md` shows it per pattern.
- p99 needs at least 1,000 executions; 13 slow pattern samples per run stopped earlier and their tails are indicative.
  The layer grid uses 200 operations per thread, so its p99s are indicative too.
- Patterns run in a fixed order: text before prepared, and writes after reads, so later patterns see slightly larger
  write tables. A prepared-versus-text difference is therefore not proven until reversed.
- `retained_bytes` in the pattern reports is process-wide and includes cleanup deferred from earlier patterns: one run
  shows +150 MB for a pattern where the other shows −50 MB. Do not read it as a leak. The dhat profiles are the
  authority: memory still live at exit is the stored rows only (about 0.6 KiB per single-row insert, 26 KiB per
  100-row insert, 0.1 KiB per read).
- **Two allocation counters.** Allocations per execution quoted here come from the pattern reports (the g07 counting
  allocator over the timed loop). dhat reports 2–4× fewer for the large queries (e.g. `left_join_3` 453k against
  120k, MySQL `group_by_status` 490k against 156k) and about the same for small statements. The cause is not
  established; dhat may count a growing `Vec`'s reallocations differently. Use dhat for shares and call sites, the
  pattern reports for counts.
- **Harness overhead in the checksum.** Every value is folded into the checksum through `format!("{value:?}")`
  (`query_patterns.rs`, `drain`). For `lob_read_100k` this dominates: 70–85% of its CPU is the harness formatting the
  100 KB string, so that pattern's latency says little about the engine. Multi-row patterns carry a smaller share of
  the same overhead. The engine comparison (`engines/`) does not have this problem.

### Known harness issues in this run

The allocation-site group was rerun after rebuilding the dhat binary with debug info (the first pass truncated
function names); `status.txt` holds the rerun's lines. Five layer-grid points failed (`status.txt` records
`layers-file 1`; the report holds the other 123 samples):

- `client=embedded_owned`, `client=embedded_borrowed`, `client=tns`: the client points reuse one database and fail on
  `CREATE TABLE ... already exists`. Harness defect.
- `numeric=unsigned`: the point asserts that a MySQL session starts in snapshot isolation; MySQL sessions correctly start
  in REPEATABLE READ since Campaign 2. Stale harness assertion.
- `partition=retention_concurrent`: 41 operations fail with `stale prepared statement: compiled at catalog generation 21
  but the transaction pins 22; re-prepare and re-describe` while retention drops partitions concurrently. This is engine
  behavior worth review: Oracle re-parses such statements transparently.

## Observations

These are leads for review, not conclusions; each names the evidence to check. Times are p50 on the memory backend
(`summary/patterns.md`), Oracle dialect unless stated.

### Query planning

1. **MySQL prepared statements are planned again on every execution.** MySQL `pk_point` prepared takes 44 µs against
   24 µs as text and 6 µs for Oracle prepared. In its CPU profile 75% of the time is under
   `trixdb_sql::frontend_compiler::plan_query_with_column_usage` and 49% under `bind::bind_query`, called from
   `Session::execute_prepared`. The allocation profile shows the binder cloning scopes on every execution
   (`trixdb_ir::scope` clone from `bind_select` / `bind_table_factor`; 550 allocations per execution against 92 for Oracle). This is
   likely the main cause of the MySQL-versus-Oracle gap on small statements (point 3–7×, secondary index 2.5–4.5×,
   `join_pk_2` 3–5×). Evidence: `cpu/memory-mysql-pk_point`, `alloc-sites/mysql-pk_point`.
2. **Oracle prepared statements also redo work per execution.** In `memory-oracle-pk_point`, 30% of CPU is
   `direct::oracle_prepared_plan` and 16% `dialect_oracle::typing::complete_runtime`, for a lookup whose storage
   read is about 12%. The point path is fast (6 µs) but mostly not storage.
3. **`IN (10 keys)` scans the table.** 2.3 ms against 6 µs for one key (both dialects). 67% of CPU is
   `ExprRef::eval_ctx` evaluating the IN list against every row of a scan. Expected: ten point lookups.
   Evidence: `cpu/memory-*-in_list_10`.
4. **A key-filtered LEFT JOIN builds hash tables from whole tables.** `customers c LEFT JOIN orders LEFT JOIN
   order_lines WHERE c.id = ?` returns about 10 rows and takes 70 ms (Oracle) / 34 ms (MySQL), with 450k
   allocations per execution. In the dhat profile a third of the allocations each are `HashJoinExec::initialize_right` and full row
   decoding: the build side is the whole joined table on every execution. Expected: index lookups on
   `orders(customer_id)` and the order_lines primary key. Evidence: `alloc-sites/oracle-left_join_3`.
5. **MySQL correlated scalar subqueries rescan per outer row.** 50 ms on MySQL against 0.24 ms on Oracle for the
   same SQL. The MySQL profile is all full-scan machinery (`scan::decode_accepted`, `kv::visit`,
   `V2RowView::parse`); the Oracle one uses the `orders(customer_id)` index. Evidence:
   `cpu/memory-*-scalar_subquery`.
6. **Oracle MERGE scans its target table.** `MERGE INTO counters … ON (t.id = s.id)` takes 470 µs against 16 µs for
   MySQL `ON DUPLICATE KEY UPDATE`. `dml::merge_tracked` calls `scan::scan_table_rows` and evaluates the ON condition
   for each of the 1,000 rows (2,000 scan allocations per execution). Expected: a key lookup. Evidence:
   `cpu/memory-oracle-upsert_commit`, `alloc-sites/oracle-upsert_commit`.
7. **`ORDER BY … FETCH FIRST 10` sorts everything.** About 10 ms for 50k orders; the profile is row decoding plus
   `sort::compare_rows_for_sort` over the whole table. Expected: a bounded top-N heap.

### Execution cost per row

8. **Aggregation allocates per row.** `GROUP BY status` over 50k rows: 17 ms on Oracle, 38 ms on MySQL, with 490k
   allocations per execution on MySQL. In the dhat profile half of them are collation sort keys built per row (`collation::append`
   from `Uca::character`, via `Collation::key`): grouping a `utf8mb4_0900_ai_ci` column computes a fresh sort key
   for every row. Both dialects also allocate per row in `AggState::update`.
9. **Join plus aggregation**: `join_group_region` takes 100–115 ms with 1.7M allocations; the profile is dominated
   by `memory_tree::Tree::get` (per-row lookups) and memcpy.
10. **Heap traffic is a large fixed share everywhere.** On short statements 25–35% of CPU is in the Windows heap
    (`RtlFreeHeap`, `ntdll.dll!fun_55ad0`, `RtlAllocateHeap`) and another 5–15% in memcpy. Allocations per execution:
    92 (Oracle point), 359 (single-row insert), 550 (MySQL point). Many are rebuilt metadata, e.g.
    `Vec<ColumnMeta>` clones and `BoundExpr::leaf` per execution.
11. **Scans decode more than they need.** `count_star` takes 0.6 ms on memory and 2.6 ms on file for 50k rows;
    `scan_filter` 3–7 ms. Profiles show `V2RowView::parse` and `decode_v2_column` per row even for COUNT(*).

### Writes

12. **MySQL text assignment validates character by character.** MySQL `lob_write_100k` takes 400 µs against 56 µs on
    Oracle (memory). 82% of CPU is `trixdb_ir::mysql::store::assign`, 54% in `CharsetId::contains`, checking each
    character of the 100 KB value against the column charset.
13. **Commit uses SipHash.** `core::hash::sip` (std `HashMap` with `RandomState`, keyed by `(u64, Vec<u8>)`) is
    2.5–3.5% of single-row and batch commits on both backends.
14. **Durable commits cost about 1 ms.** Single-row commit on the file backend: 0.9–1.1 ms p50, close to SQLite WAL
    FULL (0.88 ms) and dominated by the flush (`NtFlushBuffersFile`, waits). Concurrent writers group-commit well:
    with 8 threads TrixDB is 4.5× faster than SQLite (`engines.md`, `mixed_80_20_t8`).
15. **Loading MySQL data is slow.** The same dataset loads in 2.2 s on Oracle and 21 s on MySQL (`load_seconds` in
    the reports), with explicit transactions on both. Not profiled.

### Against SQLite (`summary/engines.md`)

16. TrixDB is 2–7× slower than SQLite on single-statement reads and writes in memory, 1.1–2× on durable single-row
    writes (where fsync dominates both), about equal on window functions, and 2–5× faster with 4–8 concurrent
    durable writers. `insert_batch_1000` is 5.6× (memory) and 8.3× (file) slower per row.

### Not confirmed

- **Memory growth of prepared writes.** The process-wide `retained_bytes` suggested prepared writes keep 17–77 KiB
  per execution. dhat does not confirm it: memory live at exit is the stored rows only. See Reliability.
- **Prepared being slower than text in general.** Only MySQL shows it consistently, and observation 1 explains it.
  Elsewhere the differences are within run-order effects.

### Engine behavior seen by the harness

- `partition=retention_concurrent`: prepared statements fail with "stale prepared statement" while retention drops
  partitions concurrently (41 of the point's operations). Applications would see an error where Oracle would
  re-parse transparently.
