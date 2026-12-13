# Performance review · 2026-12-13

**There is still material headroom.** The join gap reproduces even when indexed lookup is selected. Point updates slow down over 100× in a large uncommitted transaction. An isolated change to two in-memory tree paths improved three workloads substantially. The release blockers in [the review](README.md) take priority. These are single-host results, not a universal ceiling.

## Comparable embedded runs

[compare.py](compare.py) copies the v2 workload and the two adapters into a private benchmark workspace, removes unused engines and changes SQLite file mode to WAL with synchronous FULL. TrixDB file mode uses immediate durability. One warmup, then seven runs reversing engine order each time. 5,000 accounts, batches of 100 single-row inserts, 10,000 points, 500 of each scan, 50 aggregates, 500 transfers, 2,000 joins. The harness reported no failures or checksum mismatches and ran its normal validation. [All 196 measured results](pairs.csv).

Medians of seven per-run mean latencies in microseconds, except bulk throughput in rows per second. Single-client timings include adapter work. TrixDB uses the text execution path and its caches. SQLite uses cached prepared statements. These ratios describe the delivered adapters. Also measure reused typed handles and real batch APIs separately before attributing time to storage.

| Workload | TrixDB RAM | SQLite RAM | TrixDB file | SQLite file |
|---|---:|---:|---:|---:|
| Point select | 2.46 | 0.63 | 2.80 | 2.40 |
| Range, 100 rows | 38.15 | 20.11 | 41.17 | 22.38 |
| Branch index | 39.34 | 16.01 | 59.52 | 18.19 |
| Grouped aggregate | 1,768 | 656 | 1,935 | 642 |
| Join and count | 227.93 | 9.58 | 218.83 | 11.35 |
| Transfer, two updates and one insert | 25.41 | 5.19 | 1,102 | 907 |
| Bulk rows/s | 108,170 | 1,337,471 | 43,360 | 100,623 |

The earlier handoff paired volatile redb with WAL NORMAL. [SQLite's synchronous documentation](https://www.sqlite.org/pragma.html#pragma_synchronous) distinguishes power loss from application crashes and describes the extra commit sync in WAL FULL. [RedbDurability::None](../../crates/trixdb-storage/src/kv.rs#L502) promises no crash durability for ordinary commits. The weaker modes have different guarantees. FULL versus Immediate compares per-commit durability intent more closely. The file transfer gap here is **1.21×** and bulk throughput differs by **2.32×**. Filesystems, checkpoint timing and hardware caches still matter. These measurements cannot certify power-loss safety. RAM is a different story, particularly the 12.4× bulk gap.

The GlueSQL comparison in the handoff cannot isolate redb's share of the gap. Two engines using the same KV library can have radically different access patterns. I did not independently rerun GlueSQL, DuckDB or Turso.

## 1. Eliminate whole-overlay copies on ordinary DML

In [cost.rs](cost.rs), insert N additional indexed rows in a transaction, time 41 single-row increments on an existing primary key without committing, then roll back. Median microseconds from [the measured run](cost.txt).

| Prior uncommitted inserts | RAM | File |
|---:|---:|---:|
| 0 | 4.3 | 4.2 |
| 100 | 14.8 | 16.0 |
| 1,000 | 104.4 | 112.4 |
| 5,000 | 555.9 | 568.4 |

[UPDATE](../../crates/trixdb-sql/src/dml.rs#L559) and [DELETE](../../crates/trixdb-sql/src/dml.rs#L648) clone the full ordered write buffer through [FrozenReadView::capture](../../crates/trixdb-storage/src/txn.rs#L1951). They already finish scanning into an owned list before applying mutations. This work scales with the transaction's entire pending write set even when the predicate selects one unrelated row. A growing sequence of writes with these captures can accumulate quadratic cost.

* Extract a read interface shared by live and frozen views. For synchronous DML borrow the transaction through key and row selection, end the borrow, then apply changes to the owned targets. Charge target bytes to the statement budget. Verify updates to indexed keys, self-referencing INSERT SELECT, rollback and the Halloween regression.
* Reserve immutable snapshot ownership for escaping cursors. Use shared immutable roots or a persistent ordered overlay with path copying and a cap on pinned bytes. Merely using `Arc::make_mut` around a whole map can still clone the entire map when a cursor is live.
* Add counters for overlay keys copied and bytes retained. Require zero whole-overlay copies on point UPDATE/DELETE, verify the oldest cursor still sees its original overlay and rerun the table above, including 50k prior writes.

## 2. Improve the in-memory tree

[tree_lab.py](tree_lab.py) creates a disposable copy, builds the same slim benchmark against it, and runs the storage and SQL release suites there. 485 passed, one ignored. The experiment changes two things together.

1. [MemoryTree::scan](../../crates/trixdb-storage/src/memory_tree.rs#L203) clones each branch vector on descent and the selected leaf's entry vector. Payload bytes remain shared, but short range and index seeks still pay for the handles. Use a borrowed forward visitor with early stop.
2. [cow](../../crates/trixdb-storage/src/memory_tree.rs#L389) clones even uniquely owned nodes. Mutate the path with `Arc::make_mut`, updating the affected child maximum and split only. A genuinely shared root still copies nodes along the first changed path. The experiment leaves delete and reverse scan alone.

One warmup and seven alternating pairs using the full v2 RAM workload. Same results and checksums, [raw pairs](tree.csv). These controls are from their own run.

| Workload | Current | Experiment | Effect |
|---|---:|---:|---:|
| Bulk rows/s | 108,646 | 179,610 | +65% throughput |
| Transfer µs | 25.14 | 18.67 | −26% time |
| Join µs | 230.81 | 156.14 | −32% time |
| Grouped aggregate µs | 1,801 | 1,691 | −6% time |
| Branch µs | 39.46 | 38.97 | small |
| Range µs | 38.50 | 38.44 | small |
| Point µs | 2.44 | 2.49 | slight regression |

This is feasibility evidence. No production change was applied. Split the experiment into independent visitor and insertion changes, run each alone and together. Preserve traversal bounds and callback errors, validate counters under shared roots and add differential randomized split/delete/range tests against `BTreeMap` with many live template forks. Test 1/4/16 writers, tail latency, allocation counts and retained memory. Carry over only improvements that pass the [existing methodology](../roadmap/06-performance.md). Treat the source-slicing script as specific to the reviewed revision.

## 3. The indexed join is already selected

```sql
SELECT COUNT(*) FROM bench_accounts a
JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = :1
```

The separate [join probe](cost.rs) recreates the 5,000 accounts and 500 audit keys with the benchmark distribution. It omits the balance transfers and uses a different write history. Counters are enabled. All 100 branch counts are validated against an independently accumulated array. The three paths rotate order after warmup. Median of seven runs in µs/query from [cost.txt](cost.txt).

| Path | RAM | File |
|---|---:|---:|
| Default SQL | 225.61 | 225.73 |
| Indexed join disabled | 256.32 | 284.54 |
| Specialized raw two-index traversal | 67.96 | 51.70 |

For branch zero, default SQL returns 10 and reports **1 lookup join, 51 index scans, zero covering index scans, 60 projected base-row decodes**. Disabling lookup gives one index scan, one full scan and 550 decodes. The selected operator is already helping. Statistics are useful for other distributions. They cannot eliminate these base-row reads.

The raw path uses a single transaction and copies the exact integer primary-key suffix from the branch index into a right prefix. It skips SQL binding, general coercion, result creation, residuals and most bookkeeping. It is a diagnostic of possible savings, neither a general join algorithm nor a speed forecast. It remains materially slower than SQLite even in this narrow case.

**Implementation order**

1. Teach projection analysis to recover the left ID from the secondary key suffix and satisfy the right side from index entries when only existence or multiplicity is needed. Reuse the exactness checks from [covering scans](../../crates/trixdb-sql/src/rowstore.rs#L1003). Require compatible encoded domains, correct partition, non-lossy keys and no uncovered predicate. Handle NULL and duplicates explicitly. Preserve fanout. Reject the optimization when uncertain.
2. Compile index ID, equality slots, coercion and bounds once per operator. [build_probe](../../crates/trixdb-sql/src/executor.rs#L1124) currently builds expression trees and a new lazy scan for each distinct key. Reuse buffers and immutable table metadata. Use an indexed count accumulator only when no residual needs a base row. Preserve aggregate overflow and empty-input behavior.
3. [Index refill](../../crates/trixdb-sql/src/rowstore.rs#L1950) copies keys, fetches each base row and can perform an empty tail seek. Record whether the visitor exhausted the range naturally. Finish immediately after consuming a short terminal chunk. Preserve exclusive continuation on early stop. Measure actual seeks separately from logical scan count.
4. For eligible count queries assert zero base probes and zero projected decodes. Compare exact results against forced base and hash paths on duplicate, NULL, skew, composite, cross-type, uncommitted, high-fanout and partitioned cases. Keep the generic fallback. Sweep 1/50/128/129/1,000 outer keys, then collect statistics for a cost rule. Never branch on benchmark table names or SQL text.

## 4. Cheap fixtures are real

The README quotes 4–8 µs for fork/write/drop. [The old fixture benchmark](../../bench/src/bin/fixture.rs#L90) opens storage images and writes a raw key. [fixture.rs](fixture.rs) uses the public API with real SQL, a primary and secondary index, a commit and a second session verifying the inserted row. Each child inserts the same key, so cross-test leakage would fail. The seed is dropped before the timed loop. One warmup plus seven rounds of 1,000 forks each, median round time per test. [Raw data](fixture.txt).

| Committed rows | One SQL seed run | Fork, insert, commit, indexed read, drop |
|---:|---:|---:|
| 0 | 0.82 ms | 25.3 µs |
| 5,000 | 46.6 ms | 31.7 µs |
| 50,000 | 532 ms | 36.5 µs |

These costs support seeding once for integration tests. They exclude the test runner, process startup and client connections. A clone of `Database` shares live state. Keep a `MemoryTemplate` and call `fork()` for each independent child. Until [finding B](README.md) is fixed, stop all writers and maintenance before capture.

## 5. Oracle comparison and remaining work

I reran the TrixDB side of [the endgame benchmark](../../bench/src/bin/endgame_trixdb.rs) on the current revision. [Fresh JSON](endgame.json) gives 2 µs for point select, 1,099/1,103 µs for insert/update with commit, 144k rows/s bulk, 5.813 ms for COUNT, 10.210 ms for SUM and 20 µs for the descending page. These are consistent with the [last table](../../bench/ENDGAME.md#final-measurement--2026-01-31-roadmap-completion). The [older checked-in JSON](../../bench/endgame-trixdb.json) still shows 12.884/26.444 ms for COUNT/SUM. Keep revisioned raw results for both sides.

I did not run the Oracle Docker workload. [The Oracle run](../../bench/endgame-oracle-final.json) uses [Python and a client connection](../../bench/endgame_oracle.py), while TrixDB runs embedded. That comparison is useful for those deployment choices. It cannot isolate database execution, commit flush cost or demonstrate a universal 26× advantage. Both scripts check the SUM row count and page length without validating the actual sum, IDs, ordering or amounts. The Rust harness truncates to whole microseconds. COUNT(*) alone does not prove the physical access path.

* Run the same Python thin client against both listeners with matched fetch, transaction and preparation settings. Keep embedded comparisons separate. Validate exact values and order outside timing, export plans and phase counters, record nanoseconds, p50/p95/p99, RSS and throughput across concurrency levels. Test beyond the page cache.
* [Format marker validation](../../crates/trixdb-storage/src/kv.rs#L713) counts every partition-zero key before handling an already valid marker. Return immediately for valid markers. Only check for a first key if the marker is absent. Verify cold open versus table size and keep corruption tests.
* [Conflict-history GC](../../crates/trixdb-storage/src/txn.rs#L264) checks a 4,096-key budget before taking a whole batch. A single large batch can exceed it arbitrarily and idle time after the last lease drops can retain history. Resume within the front entry and arrange bounded cleanup on idle. Measure tail latency after bulk transactions.
* Re-profile decode, base probes, allocations and scan throughput after these fixes. Test the bounded direct point path for prepared and wire cursors, shared plan state and grouped integer aggregation. Treat file fsync and multi-writer grouping as separate experiments. Never trade away immediate durability to win a comparison.
