# What limits TrixDB performance

**The largest demonstrated opportunity is concurrent in-memory writes.** A fresh overlapping reader made a single update about 37× slower. A small prototype cut the median from 1,211 to 64 µs in that case. For a single session, eliminating redundant index work raised transfer throughput by 1.58–1.87× across two sets of experiments. On disk, sync policy explains much of the apparent SQLite gap. The remaining work depends heavily on the workload.

[Review and correctness blockers](README.md) · [Sample data](runs.csv) · [Phase timings and concurrency output](observations.txt)

## 1. What replicated

Windows, Ryzen 7 8700F, rustc 1.98.0, release builds. The committed nine-engine JSON and a fresh complete run matched on all reported row counts and checksums, with no engine failures. I also ran five focused repetitions of the **unchanged** default harness with the TrixDB and SQLite configurations, reversing engine order on alternate runs. Medians below are operations/s. Bulk means rows, transfers mean committed transactions, and all other rows mean complete queries.

| Default, 5,000 accounts | Handoff TrixDB RAM | Fresh TrixDB RAM | SQLite RAM | TrixDB file Immediate | SQLite file WAL NORMAL |
|---|---:|---:|---:|---:|---:|
| Bulk insert | 117,186 | 97,992 | 1,148,185 | 30,515 | 424,942 |
| Point lookup | 395,742 | 341,140 | 1,490,202 | 316,711 | 395,390 |
| Ordered range of 100 | 29,559 | 27,908 | 62,535 | 26,911 | 54,714 |
| Branch index | 31,206 | 25,553 | 72,690 | 17,197 | 61,874 |
| Grouped aggregate | 548 | 437 | 1,430 | 406 | 1,496 |
| Transfer | 22,893 | 14,137 | 269,745 | 469 | 19,362 |
| Join count | 12,341 | 10,024 | 81,900 | 6,039 | 67,935 |

The relative pattern held up. In the full run TrixDB RAM also led GlueSQL RAM except for aggregation and led DuckDB RAM on these OLTP shapes. The README's claim that 333k file point reads beats 423k is arithmetically reversed. This rerun also puts SQLite ahead. Don't treat the absolute differences from the handoff as a regression. They vary substantially across processes on this machine. A default SQLite join run is well under a millisecond total. Use the samples to rank experiments. Production sizing needs a representative workload.

The standalone memory phase probe gave 7.57 µs to parse the point SQL, 2.13 µs for a hot fixed-key execute, 26.1 µs for a 100-row execute, 1.85 ms per aggregate, 7.06 µs per insert inside a long transaction and 19.5 µs per insert with commit. These broadly reproduce the handoff. The [probe](../bench/src/bin/trixdb_phase_probe.rs#L101) discards query results, repeats a fixed key and warms caches. `SELECT 1 FROM DUAL` (2.44 µs) runs a different plan from a cached table lookup. It cannot be a universal fixed overhead, especially when the point operation is faster.

### What the old benchmark cannot tell us

* [Generated IDs](../bench/src/main.rs#L228) are 1 through N. [pick_id](../bench/src/main.rs#L481) is zero-based. Point and transfer calls can request 0 and omit N. At 50,000 point operations with 5,000 rows both TrixDB and SQLite failed on ID 0. The range start also misses the last legal window when N exceeds the width. The isolated write lab corrects point and transfer IDs for both engines. Its figures are a separate series.
* [Bulk](../bench/src/main.rs#L240) uses input size as the checksum. [Transfers](../bench/src/main.rs#L374) sum affected counts. [Strings and bytes](../bench/src/engines.rs#L155) are represented by lengths. Unordered branch queries use an order-sensitive checksum. [Mismatches](../bench/src/main.rs#L510) only warn and partial engine failure can exit successfully. Equality of those fields does not establish row-level correctness. The isolated lab recomputes balances from the generator, then verifies every TrixDB account, full name and audit tuple outside timing. It checks the other engines via the reported counts and hashes. Add a separate exact validation pass for every engine, canonicalize unordered results and fail closed.
* The RAM and file benchmarks are single-client embedded runs. SQLite uses prepared statements, TrixDB passes SQL text into a Tokio runtime once per operation, and read snapshots have different lifetimes. The workload uses INTEGER, explicit PKs, one unpartitioned file and no sequences. It bypasses the most concerning NUMBER, generated ID, snapshot and multi-file cases. Time end-to-end wire execution, first batch, cancel and slow fetch separately.
* Bulk per-operation percentiles are per batch. SQLite's explicit checkpoint is in write throughput but outside sampled transaction latencies. TrixDB volatile close/flush is outside timing. Break out checkpoint, sync, transaction latency and recovery as different resources.

## 2. The in-memory concurrency problem

[InMemoryKv](../crates/trixdb-storage/src/kv.rs#L136) shares an Arc to the entire BTreeMap for each partition. Dropping a writer's own snapshot before commit helps one session. If **another** transaction retains the current root, `Arc::make_mut` clones every key and value in that partition. All unpartitioned tables and indexes share partition zero. A single old snapshot forces a copy on the first write. Later writes may own the new root exclusively. The reader test deliberately acquires a fresh current snapshot before each write.

[The concurrency probe](review_load.rs) creates 5,000 accounts plus a branch index, times an update of a different row while a reader holds the current version, and times disjoint concurrent writers with four Tokio workers. Writers execute one UPDATE and native session commit per transaction. The transfer workload has two updates and an insert, so its rates belong in a separate comparison. Each population has three runs, 320 total RAM commits or 160 file commits per run, with final per-writer balances checked. Reader figures are medians of six 50-write samples after five warmups each. All times include client scheduling.

| First series | Stock RAM | [Paged prototype](pages.rs) RAM | Stock file Immediate |
|---|---:|---:|---:|
| Median update + commit, no reader | 33 µs | 30 µs | 1,275 µs |
| Same, fresh overlapping reader | 1,211 µs | 64 µs | 1,262 µs |
| 1 writer, txn/s | 30,728 | 24,460 | 780 |
| 4 writers, txn/s | 2,222 | 47,953 | 1,417 |
| 16 writers, txn/s | 2,158 | 78,351 | 2,250 |
| 16 writers, p95 latency | 11.34 ms | 0.31 ms | 10.08 ms |

The [prototype](pages.py) replaces the in-memory map in a scratch copy with sorted pages of up to 128 entries. Snapshots share pages, mutation copies the directory and touched pages when necessary. The 146 storage and SQL tests passed there. The second run also showed a large effect (4 writers, 769 → 63,857 txn/s). The exact multiplier is noisy. A verification build overlapped part of the second stock run. Prefer the first series for sizing. Measurements are small and closed-loop.

There is a tradeoff. In seven alternating single-session runs, stock versus paged point reads were 327,778 versus 272,584/s and transfers were 16,799 versus 13,396/s. A repeat gave 280,104 versus 255,748 and 17,347 versus 17,204. The prototype has a flat directory, no rebalancing after deletion and a linear skip inside a page range. Do not ship it as-is. Test an ordered persistent tree with path copying, shared immutable payloads, efficient range iteration and a unique-root fast path. Track bytes copied per commit, peak retained memory and snapshot age from 5k to 1M rows. Require both read and write regression budgets.

## 3. Write costs and isolated changes

I instrumented an isolated release build with scoped wall timers and repeated it three times. The counters measure elapsed-time shares of the **instrumented** workload. I did not take CPU samples. Timer overhead and scheduler waits count. The control and variants below have timers disabled. Each set has five runs with rotated variant order, 5k accounts, 100-row batches, 50k points, 1k of each scan, 50 aggregates, 3k transfers and 1k joins. All compared operation checksums and TrixDB post-state validations passed.

| Memory variant | Bulk rows/s | Transfers/s | Repeat bulk | Repeat transfers |
|---|---:|---:|---:|---:|
| Control | 110,423 | 19,716 | 101,167 | 19,378 |
| P, omit synthetic secondary PK structure | 170,625 | 30,234 | 162,931 | 27,933 |
| U, overwrite only the base row on a non-key update | 105,838 | 32,166 | 102,401 | 21,772 |
| Both | 172,896 | 36,816 | 158,843 | 30,612 |
| SQLite memory | 1,202,848 | 269,384 | 1,229,861 | 245,170 |

* **Bulk.** About 43% in row/index validation and writes, 26% awaiting commit, 13% in INSERT checks, target lookup, binding and input evaluation, and 9% in session setup. The handoff's DML cache hypothesis misses the larger costs. [DDL](../crates/trixdb-sql/src/ddl.rs#L216) creates a unique physical secondary for the PK. [Row writes](../crates/trixdb-sql/src/rowstore.rs#L875) already use the PK row key, then maintain a PK guard, PK secondary and user branch index, including a uniqueness range scan. Keep user-visible PK metadata, point it at the primary row tree, and keep necessary cross-partition enforcement. P omits that synthetic definition entirely in a fresh benchmark database, so it is a cost experiment only.
* **Transfers.** About 40% in the native commit call, 22% deleting and rebuilding rows/indexes on both updates, 13% in UPDATE setup **including finding the rows**, 8% in audit row/index validation and writing, 6% in session setup. [UPDATE](../crates/trixdb-sql/src/dml.rs#L389) currently removes and reinserts keys even though only the balance changes. Production U should compute column dependencies once, preserve constraint validation and modify only changed index entries. Keep the general path for key changes, partition movement and affected constraints. The U-only gain varied considerably. Combined gains held across both sets.
* **Next.** Retain the coordinator as the serialization point. Measure queue wait, validation, apply and wakeup separately. For RAM, benchmark an uncontended coordinator fast path or leader-driven group commit using the same validation and publication logic. Remove key/value cloning across [commit grouping](../crates/trixdb-storage/src/txn.rs#L105) and [redb normalization](../crates/trixdb-storage/src/kv.rs#L642). Once key correctness is proven, use a point guard as the authoritative unique check where possible. Benchmark block reservation for [hidden row IDs and sequence counters](../crates/trixdb-sql/src/catalog.rs#L545) with explicit gap semantics. Those currently add separate committed metadata work.
* **Then cache DML.** Compile targets, type conversions, assignments, defaults, key-change dependencies and placeholders once against a stable schema version. Share the constraint/mutation path with ordinary DML. Expose prepared handles and batch execution through the embedded API. A second independent SQL evaluator would multiply the correctness burden.

## 4. File durability and latency

Five matched-size reruns with corrected IDs and SQLite WAL FULL yielded **566 vs 1,018 transfers/s** (TrixDB Immediate vs SQLite FULL). The repeat was 487 vs 1,009. Bulk was 29,883 vs 96,167 rows/s in the first set. SQLite WAL NORMAL reached 19,362 transfers/s in the original series. [SQLite documents the extra WAL sync at FULL](https://www.sqlite.org/pragma.html#pragma_synchronous). FULL is a closer comparison of commit intent. These engines still differ in checkpoint policy, file layout and recovery work.

Keep Immediate as the default. The stock phase probe measured 1.35 ms for point update + commit and 192 µs for volatile mode. Flush latency is real. Sustained throughput is a different question. Sixteen writers completed 160 file transactions in a median of 42 coordinator sequence increments, versus 160 increments for one writer. Throughput rose with group commit and response latency increased. Test a small adaptive grouping window only against an explicit tail-latency budget. Measure multi-file transactions and time-bucket creation separately before considering changes to the WAL.

## 5. Read priorities

| Workload | Measured first-series share or result | Next experiment |
|---|---|---|
| Hot point | 29% session setup, 39% instantiating predicate through scan | An explicit prepared handle can avoid statement splitting, sequence text search, three cache probes and an internal savepoint. Compile a typed point operation, borrow key bytes on empty write buffers, reuse output metadata. Preserve a checked fallback. |
| PK range / branch | 62% / 81% in simple predicate setup and scan | Replace stacked collections with a bounded scan visitor. Cache the redb table handle per snapshot where practical. Cover branch + PK from the secondary key when only those fields are needed. |
| Aggregate | 59% gathering scan rows, 36% consuming input and updating groups | Feed projected rows straight into a reusable hash aggregate. Specialize integer grouping and checked accumulators after measuring the remaining arithmetic cost. |
| Join | 68% gathering both scan inputs, 16% in aggregate including join pulls | Avoid the left-side base probes where the branch index already contains account ID. Batch right probes and avoid rebuilding a hash join when a direct indexed join can preserve multiplicity and residuals. |

**A reproducible join threshold.** With 5,000 audit entries and 300 join queries, 12,800 accounts gave 3,433 joins/s. 12,900 accounts gave 473/s. The repeat was 3,543 vs 526. This is exactly 128 vs 129 distinct outer keys per branch. [The cutoff](../crates/trixdb-sql/src/planner.rs#L767) abandons the lookup and scans the right input. [Deduplication](../crates/trixdb-sql/src/planner.rs#L885) also linearly searches a growing vector. Compare bounded batches and hash-based deduplication with a simple cost rule based on distinct probes, right-side size and coverage. Test fanout, skew and NULLs. Raising a fixed threshold just moves the problem.

**Streaming can be incremental and safe.** [Memory and redb](../crates/trixdb-storage/src/kv.rs#L880) first collect rows, [Transaction::scan](../crates/trixdb-storage/src/txn.rs#L467) builds queues then another vector, [planning](../crates/trixdb-sql/src/planner.rs#L1343) reads actual data, [Session](../crates/trixdb-sql/src/session.rs#L507) collects the result and [the TNS adapter](../crates/trixdb-server-tns/src/backend.rs#L178) encodes all rows before the first fetch. Start by encoding only the requested batch. Add a scoped visitor over borrowed keys/values with early stop and a peeking write-buffer merge. For resumable cursors own the snapshot plus frozen transaction overlay, bounds and last emitted key. Resume on an exclusive lower bound. Keep blocking sort and hash-build stages explicit. This needs neither unsafe self-reference nor a write transaction surviving a fetch. Measure rows visited, bytes copied, time to first row and peak memory for FETCH FIRST, ROWNUM, early cursor close and full consumption.

## Reproducing the measurements

From the TrixDB root on Windows, run each command separately. Python stages fresh copies under ignored `target/`, isolates Cargo artifacts by checkout, logs output there and applies a 360-second external watchdog per cargo invocation. Use normal Python with assertions enabled. The patch scripts match this revision. These experiments use disposable databases only.

```powershell
python -B review/probes.py
python -B review/pages.py
python -B review/lab.py
```

[probes.py](probes.py) runs the stock SQL/wire and concurrency probes. [pages.py](pages.py) runs the page variant tests, concurrency probe and alternating single-session comparison. [lab.py](lab.py) runs write variants, WAL FULL, phase instrumentation and the join-threshold sweeps. Run the ordinary [bench harness](../bench/README.md) under a watchdog for the original unchanged default series. Keep separate build directories when comparing staged variants.

In [runs.csv](runs.csv), `9-way` is the full unmodified run, `default` the five focused runs, `control/P/U/PU` the longer lab runs, `sync` the FULL comparison, `12800/12900` the threshold runs, `pages` the preliminary page sweeps, and `pair-*` the alternating tests. `repeat-*` is the second series. [observations.txt](observations.txt) includes the complete phase counters in nanoseconds. Scan spans cover materialization. Aggregate spans include upstream iterator work. Do not sum nested timers or compare differently shaped workloads as speedups.

The next validation matrix should vary database size, partition count, writer count, read lifetime, hot-key contention, transaction size, durability and wire prefetch. Include real Oracle NUMBER and TIMESTAMP schemas. Report throughput, p50/p95/p99, aborts, batch size, memory and recovery time. The current measurements identify high-value changes. They do not establish a universal performance ceiling.
