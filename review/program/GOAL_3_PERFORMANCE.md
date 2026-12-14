# Goal 3 — Performance Program vs. SQLite (`P8.1`–`P8.14`)

> **Prerequisite:** [GOAL_2_ORACLE.md](GOAL_2_ORACLE.md) complete (`c6cc8d7` + Milestone 2.2/2.3).
> **Authoritative requirements:** [FINISH.md](../oracle/FINISH.md) §7 (`P8.1`–`P8.14`), `E7`–`E11`, `JOIN.md`, and `G0` statistical controls.

## Mission for the Next Agent

Optimize TrixDB iteratively until further speedups hit genuine architectural limits (`redb` copy-on-write B-tree vs. SQLite's mutable page-cache B-tree, and Rust typed `Value` execution vs. SQLite's bytecode VM). Do **not** game benchmarks with narrow special-case fast paths (e.g., optimizing only `SELECT COUNT(*)` joins): every optimization must accelerate **general, real-world SQL queries and mutations** across the engine.

---

## 1. The 4-Run Real-World Benchmark Protocol

Skip running bloated historical/external benchmark matrices during the optimization loop. Build/use one clean, fast, `--release` comparative harness (`bench/src/bin/sqlite_vs_trixdb.rs` using `rusqlite` bundled SQLite + `trixdb-sql`) executing **exactly 4 runs**:

1. **`trixdb-memory`** — `Engine::in_memory()`
2. **`trixdb-file`** — `Engine::open(...)` with `DurabilityMode::Immediate` (fsync per commit)
3. **`sqlite-memory`** — SQLite `:memory:` with matching schema & secondary indexes
4. **`sqlite-file`** — SQLite file DB with `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;`

### General Real-World Workloads (Required)
Compare fair Oracle-equivalent queries and DML returning real columns (never `COUNT(*)`-only stunts):

1. **OLTP Point Lookups (Prepared & Text):**
   - `SELECT col1, col2, col3 FROM orders WHERE id = :1` (PK lookup, multi-column decode)
   - Secondary-index point lookup returning non-indexed payload columns
2. **Range Scan + Filter + Top-K Pagination:**
   - `SELECT id, customer_id, total, status FROM orders WHERE created_at >= :1 AND status = 'PAID' ORDER BY created_at DESC FETCH FIRST 25 ROWS ONLY`
3. **Wide-Table Projected Scan:**
   - `SELECT id, total, note FROM wide_12col WHERE amount > :1 AND flag = 1` (selecting 3 columns of a 12-column table with filter pushdown)
4. **General Multi-Table Joins (No `COUNT(*)`-Only Tricks):**
   - Selective probe join: `SELECT o.id, o.total, c.name, c.tier FROM orders o JOIN customers c ON o.customer_id = c.id WHERE o.status = 'OPEN' AND c.tier = :1 ORDER BY o.id FETCH FIRST 50 ROWS ONLY`
   - Medium/large hash or merge join: joining 10k rows against 2k rows with residual filter and projection from **both** tables
5. **Real-World Reporting / Aggregation Query:**
   - `SELECT c.tier, COUNT(*), SUM(o.total), AVG(o.total) FROM customers c LEFT JOIN orders o ON o.customer_id = c.id WHERE c.active = 1 GROUP BY c.tier HAVING SUM(o.total) > 1000 ORDER BY c.tier`
6. **Correlated Subquery / Semi-Join (`EXISTS` / `IN`):**
   - `SELECT c.id, c.name FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.total > :1)`
7. **Analytic Window Top-N per Group:**
   - `SELECT id, customer_id, total, ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY total DESC) AS rn FROM orders WHERE status = 'PAID'`
8. **Real-World OLTP Writes & Maintenance:**
   - Single-row `INSERT` into a table with PK + 2 secondary indexes (with/without `READ COMMITTED`)
   - Batched `execute_many` 1,000-row `INSERT` into an indexed table
   - `UPDATE` by PK (both in-place non-indexed column and indexed column)
   - `DELETE` by indexed range
   - Mixed 80% read / 20% write concurrent worker throughput (1 / 4 / 8 threads) under `READ COMMITTED`

Run the baseline 4-way benchmark **before making any edits**, saving exact numbers (`min`, `p50`, `p95`, `p99`, allocations if instrumented, and `trixdb / sqlite` ratio for both memory and file).

---

## 2. Iterative Optimization Playbook (`Profile -> Optimize -> Verify -> Re-benchmark`)

Loop through the passes below (and add further profile-driven passes until gains flatten). Always profile in `--release` before guessing what is slow, and verify correctness + clippy after every pass.

### Pass 1 — Prepared Hot Path, Zero-Copy Cell Decode & Open `redb` Handles (`P8.1`, `P8.2`)
- **Prepared Plan & Session Entry Trim:**
  - Eliminate remaining per-call overhead in `Session::execute_prepared_inner` and `simple_plan.rs`: avoid repeated `Arc` cloning of catalog/instrumentation, avoid cloning `Vec<ColumnMeta>` on every execution when returning a cursor/rows (share `Arc<[ColumnMeta]>` or lazily clone on demand), and pre-resolve statement frame/catalog pin checks.
  - Extend `SimpleSelectPlan` carefully to cover general single-table `SELECT cols FROM t WHERE pk/idx_eq [ORDER BY ...] [FETCH FIRST n]` queries cleanly with exact domain/invalidation proofs (never hardcoding query text!).
- **Scan Predicate Pushdown & Borrowed Decoding (`rowstore/scan.rs`, `key_codec`):**
  - Evaluate simple predicates (`col = lit`, `col > lit`, `IS NULL`, `AND`) directly against encoded byte slices in `LazyScan` **before** decoding unused columns or allocating `Value::Varchar(String)` / `Decimal` on rejected rows.
  - Use a zero-allocation `RawRowSlice` / borrowed cell iterator for projected columns so wide-table scans only allocate the columns that survive the filter AND are actually projected.
- **Reuse Open `redb::ReadOnlyTable` Handles (`trixdb-storage/src/kv.rs` + `rowstore/scan.rs`):**
  - Currently repeated `get()`/`scan_visit()` calls inside a loop or join re-open `redb` partition tables or re-lock table maps on every probe. Cache open `ReadOnlyTable` handles per partition inside a cursor/operator (`ReadTableCache` scoped to `FrozenReadView` / `Transaction` snapshot lifetime) so probes inside `redb` pay only B-tree traversal cost.

### Pass 2 — General Joins, Compact Hash/Agg Engines & Bounded Top-K (`P8.3`–`P8.6`)
- **Generalize Batched Sorted Multi-Probe in `IndexedNestedLoopExec` (`executor/join.rs`):**
  - Remove any special-case reliance on `count_only`: collect batches of N (e.g., 256–1024) left-side join keys, deduplicate/sort probe keys per batch, scan/probe the inner table/index once in sorted B-tree order while keeping left row references, decode only `needed_columns`, and stream full joined rows (`INNER` and `LEFT` joins).
- **Semi-Join / Anti-Join Lowering & Correlated Subquery Caching:**
  - Lower non-trivial `EXISTS` / `IN (subquery)` predicates to hash/index semi-joins in the planner instead of nested per-row subquery re-planning whenever correlation keys are simple equalities! Also finish/refine positional `OuterRef` parameterized plan caching in `simple_plan.rs` for general correlated subqueries.
- **Cost-Calibrated Planner (`planner/cost.rs`, `access_path.rs`):**
  - Use `StatisticsStore` (and `DBMS_STATS.GATHER_TABLE_STATS` histograms/NDV/row counts!) to choose cleanly between `IndexedNestedLoop` (selective outer / point probes), `MergeJoin` (when both sides are sorted or PK-ordered), and `HashJoin` (medium/large unsorted inputs), including join-side swapping (`smaller build side`).
- **Compact Typed Hash Join & Hash Aggregate (`executor/join.rs`, `executor/agg.rs`):**
  - Replace generic `Vec<Value>` hash keys with specialized fast hashers (`i64` -> `FxHashMap`/`ahash::AHashMap<i64, ...>` without heap allocation per key, single `str` slice / small-string key without `Vec` wrapper) for single-column keys, plus typed unboxed `i64` / `i128` (`Decimal`) accumulators for `SUM`/`COUNT`/`MIN`/`MAX`/`AVG` instead of boxing `Value` on every input row!
- **Bounded Top-K Sort (`ORDER BY ... FETCH FIRST k`):**
  - Push `Limit { limit, offset }` directly into `SortExec` (`BinaryHeap` of size `offset + limit`) whenever there is no `WITH TIES` / `PERCENT`, turning `ORDER BY ... LIMIT 25` over 100k rows from $O(N \log N)$ allocation + sort into $O(N \log k)$ with $O(k)$ memory!

### Pass 3 — Expression VM, `RowBuf` & Allocation Elimination
- **Profile Allocators & Hot Loops:** Count allocations per query (e.g. via a counting global allocator in a test/bench mode) so every pass reduces actual heap allocations per row.
- **Flatten Hot `BoundExpr` Evaluation (`expr/eval.rs`):**
  - Fast path for column comparison, arithmetic without cloning intermediate `Value::Decimal` / `Value::Varchar`, short-circuit boolean evaluation returning `Option<bool>` without wrapping intermediate `Value::Bool`, and in-place evaluation into `RowBuf`.
- **Minimize `Decimal` & `Value` Overhead:**
  - Keep `Int64` fast paths intact whenever values fit cleanly without overflow; avoid `Decimal::normalize()` allocations when scales already match; keep `Row` / `RowBuf` capacity reused across operators (`next_into(&mut RowBuf)`) cleanly throughout `FilterExec`, `ProjectExec`, `JoinExec`, and `QueryCursor`.

### Pass 4 — Write Path, Secondary-Index Locality & Commit Tail (`P8.7`–`P8.10`)
- **Sorted Per-Partition Write Application in `redb` (`trixdb-storage/src/kv.rs` / `txn.rs`):**
  - `Transaction::submit_commit` groups writes by `PartitionId`. Because `redb` uses a copy-on-write B-tree, inserting unsorted secondary index keys touches many cold interior pages and multiplies page writes. Sort writes lexicographically per partition (and coalesce `Put`/`Delete`) in the transaction buffer / batch commit before calling `table.insert()` / `table.remove()`!
- **Scratch Buffer Reuse in Codec & Batch DML (`key_codec`, `rowstore/encode.rs`, `dml.rs`, `execute_many`):**
  - Reuse encoding `Vec<u8>` scratch buffers across rows in `insert_tracked`, `update_tracked`, and `drive_insert_batch_row` instead of allocating a fresh `Vec<u8>` for every row payload, every primary key, and every secondary index key.
  - Audit single-row `INSERT`/`UPDATE` commit latency (`Sync` / `CommitCompletion` / `LockTable` overhead): avoid unnecessary allocations when `conflict_keys` or `lock_log` is empty or small (`SmallVec`), and batch constraint checks when safe.
- **Group Commit & Durability Modes:**
  - Verify `DurabilityMode::Immediate` group-commit coalescing under 4 and 16 concurrent writers (`fsync` amortizes across concurrent committers!), plus confirm zero memory bloat (`RSS` stability after 100k commits + drops).

### Pass 5+ — Metadata / Network Paths (`P8.11`–`P8.14`) & Allocator Comparison
- **Lazy `sysrel` Introspection & Filter Pushdown (`sysrel/*`):**
  - Benchmark DBeaver / DataGrip / JDBC `DatabaseMetaData` dictionary queries (`ALL_TABLES`, `ALL_TAB_COLUMNS`, `ALL_CONSTRAINTS`, `ALL_CONS_COLUMNS`) and push equality predicates (`OWNER = :1`, `TABLE_NAME = :2`) into `OracleCursor` / `MysqlCursor` so schemas with 1,000+ tables answer single-table metadata probes in $O(1)$ catalog lookups instead of full scans!
- **Default Allocator vs. `mimalloc` / `jemalloc` (Transparent Reporting Only):**
  - Keep the **primary** 4-run SQLite comparison on the default system allocator so comparisons are 100% fair. Optionally run an explicitly labeled secondary comparison with `mimalloc` or `jemalloc` enabled on TrixDB (e.g. a bench feature flag) to quantify allocator sensitivity separately in `PERFORMANCE.md`.

---

## 3. When to Stop (Architecture Ceiling Criteria)

Stop iterating when **all** of the following hold:
1. Profiling (`perf` / `cargo-flamegraph` / section timers) shows no single query-engine operator (`planner`, `expr`, `decode`, `hash`, `sort`, `lock_table`) dominates >15% needlessly with easy algorithmic wins left; remaining time is dominated by:
   - `redb` CoW B-tree traversal / `fsync` / page splits vs. SQLite's mutable C page cache, OR
   - Rust typed `Value` enum checks & exact `Decimal` semantics vs. SQLite's typeless C VDBE (`sqlite3_value`).
2. Prepared PK lookups, wide projected scans, top-K queries, general multi-table joins, aggregations, and batched writes all show large, measured speedups over Goal 2 baseline across both **in-memory** and **file** runs.
3. All correctness, ACID, isolation (`Snapshot` + `ReadCommitted`), deadlock/lock safety, bounded memory, and full workspace + `../tnswire` tests (`--features test-support` and `-- -D warnings` clippy) pass cleanly after the final optimization commit.

## 4. Deliverables (`PERFORMANCE.md` & `ACCEPTANCE.md`)
- Check off `P8.1`–`P8.14` in `review/oracle/ACCEPTANCE.md` with exact commit hashes and observed command outputs.
- Write the paired 4-run comparison tables (Goal 2 baseline vs. Goal 3 final, `min / p50 / p95 / p99`, allocations, RSS, and `trixdb / sqlite` ratios) plus an explicit architectural ceiling analysis in `review/oracle/PERFORMANCE.md`.
