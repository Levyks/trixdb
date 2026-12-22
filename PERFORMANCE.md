# Performance engineering

[Roadmap](ROADMAP.md#performance) · [Harness and report format](bench/README.md) · [Storage alternatives](STORAGE.md#layout-and-backend-decision)

The question is how much time each layer adds for the **same work**. A fast raw lookup does not measure SQL execution. A slow SQL query does not establish a redb limit. Keep short point reads, first fetch, large scans, indexed writes, long snapshots, client backpressure and recovery in the decision.

## Measurement contract

Reserve a quiet host for each timing window through the [supervisor](AGENTS.md#verification-cadence). Pause builds, other benchmarks and competing workloads there. In Wave 1, preserve a frozen pre-refactor checkout with a clean [wire pin](ROADMAP.md#wire-dependency). Record any dependency-only changes separately so later engine comparisons use identical wire inputs. Keep the historical overlay distinct.

**Historical baseline acceptance.** Derive the measured engine, harness and sibling identities from the checked inputs for every binary. Verify the engine paths against the frozen base and list any reviewed build-only deltas. A constant base label or matching artifact hashes alone cannot establish provenance. Reject baseline promotion when a tree is dirty, a revision or workload differs unexpectedly, reports are missing or failed, or the clean wire pin differs. Diagnostic reports may still be kept. Exercise these rejection paths. Supply the actual report locations and digests so another maintainer can verify the measurements. Preserve the distinction between publication lock wait and time held.

Before optimizing, declare the service targets, maximum memory, fixture size, offered rates and workload weights for embedded fixtures, simulator reads, immediate commits, 1,000-row transactions, hot/disjoint writers and long cursors. Freeze these before inspecting results. If product targets are unknown, report a tradeoff table and keep the final choice open.

- Retain the 22-workload historical comparison, four-way memory and durability-matched file comparison, independent-model multi-engine suite and [paired layer harness](bench/README.md#layer-harness-and-paired-comparison). Label the `b773fc0` build fix and overlay. Include a clean contemporary baseline and the post-architecture revision.
- Pin commits, patches, lockfiles, compiler, release flags, allocator, machine, OS, filesystem, device, power policy, available RAM, background interference, seeds, data hashes and warmup. Record raw artifacts at new locations. Never combine different hosts into one paired verdict.
- Match isolation, autocommit, transaction size, durability, indexes, statement reuse, typed bind conversion, materialization, connection count and concurrency. Compare immediate durability to SQLite WAL FULL with equivalent acknowledgement semantics. Report relaxed and memory results separately.
- Generate data and parameters before timing. Validate row count, ordered typed result or multiset, data checksum, errors and final state with an independent implementation. Account for output consumption consistently. Include cache misses and aborted transactions. Reject runs with missing or substituted work.

### Historical frozen baseline

Owner E measured the frozen pre-refactor engine at base `19fc6c9` with the final measuring harness at `2809c66`
(harness-only commits after the frozen base; engine paths unchanged). Source, harness and the adjacent clean `tnswire`
at `166f3fdad39368161eda5b94521ee77e22ac4a3e` were all clean at build time. Evidence is under
`review/evidence/wave1/performance/pre-refactor-19fc6c9-wire-166f3fd-harness-2809c66/`; `baseline-manifest.json` has SHA-256
`e8c5b4595b462b97b2f8e1739c11947c3cbc6854ee257a1c19660639e09104ca` (sidecar `baseline-manifest.sha256`). The historical
`b773fc0` overlay, build-fix patch and `bench/results-*.json` files remain untouched and are listed separately in the manifest.
Earlier harness/wire-revision evidence was diagnostic only and is not promoted.

Provenance is derived from checked Git tree objects, not a constant label:
- engine paths (`crates/`, `Cargo.toml`, `Cargo.lock`) at measured revision `2809c66`: tree SHA-256
  `aeecabc9f28d372813e06e9dad3f958dd4c9c9ca54a004f721caf7c0dce2cde4`, identical to frozen base `19fc6c9`
  (`aeecabc9…2cde4`), changed-path delta `[]`, reviewed build-only deltas `[]`; current measured paths clean;
- harness `bench/` tree SHA-256 `f3e5fa7dddffed9d21fa277c76731223d896d07eac38d8c6aee87a31056fd17d`, matching the
  embedded report identity and current clean tree;
- sibling `tnswire` tree SHA-256 `221b6d00705f04c31719247337a89dee28422f85bd44eba2037dcb8d34876095`, 32 entries, clean
  at `166f3fd…`;
- `provenance.json` and `verification.json` record identity for both measured binaries (default/`instrumented`) from
  their embedded report manifests, plus recorded binary hashes; `rejection-tests.json` records 13/13 expected rejections
  (source/harness/sibling dirty, live dirty measured tree, wrong wire pin, engine differs from frozen base, workload
  differs, missing/failed report, failed checksum, harness revision differs, artifact tamper, sidecar tamper).
- quick workload signature `0fa00fd8…` (42 samples, all quick default/instrument/warmup reports match);
  representative signature `47a6ffed…` (13 samples). Publication lock-held time is
  `counters.publication_lock_duration_ns` (`Stage::Publication` span inside the publication write lock); publication-lock
  acquisition wait is separately `null` with a hook request.

Recorded controls: seed decimal `6075999490727354406` (`0x5452495844422026`); quick matrix `rows=2000`, `ops=40/thread`,
`warmup=10`, `txn_rows=1`, `workers=4` (`concurrency=workers2` uses 2), closed-loop, file backend `redb:Immediate`,
system allocator, release `opt-level=3`, no RUSTFLAGS/LTO, rustc `1.98.0 (88d9e12ae 2026-08-18)`, target
`x86_64-pc-windows-msvc`. A separate `--backend memory` quick and a representative grid (`writes=rows10`,
`projection=surv100`, `environment=cold_start`, `--no-matrix`) were also captured. Host: Windows 11 Home build 26300,
AMD Ryzen 7 8700F (8 cores/16 logical), 33.95 GB RAM, NTFS on PNY CS900 1TB SSD, high-performance power plan;
background snapshot at manifest time is recorded in `host.background` (`timing_window` names owner E). Product service
targets, maximum memory and workload weights are not yet declared, so the manifest records them as unavailable and keeps
the tradeoff table open; offered rates are closed-loop (paced mode supported by `--pace`). Datasets, DDL, row counts and
stream SHA-256s are recorded in the manifest for pk, wide12, numeric, partition and write-chain/commit-burst inputs.

Quick medians of three timed default runs (`ops=40/thread`, file backend; microsecond point samples make single-run p99
noisy):

| Workload | p50 ns | p99 ns | ops/s | allocs | bytes | high-water B | copied B | commit counters |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| Redb pk read close | 600 | 1,100 | 1,179,941 | 81 | 8,160 | 1,760 | null | 0 |
| OrderedKv pk read close | 1,000 | 1,600 | 915,332 | 121 | 8,996 | 1,760 | null | 0 |
| Transaction pk read close | 400 | 700 | 2,072,539 | 121 | 8,996 | 1,760 | null | 0 |
| RowStore pk read close | 1,100 | 1,800 | 847,458 | 481 | 44,992 | 1,760 | null | 0 |
| Physical pk read close | 18,500 | 44,700 | 49,310 | 10,681 | 747,752 | 10,175 | null | 0 |
| Session pk read close | 2,800 | 3,400 | 347,222 | 1,761 | 202,716 | 4,336 | null | 0 |
| Wire pk read close | 95,700 | 154,600 | 9,463 | 8,192 | 1,288,191 | 15,764 | null | 0 |
| Wire pk read end-to-end | 8,074,700 | 8,590,900 | 126 | 39,502 | 9,500,044 | 113,616 | null | 0 |
| Redb write chain (1 row) | 4,204,600 | 4,516,600 | 239 | 3,439 | 1,924,733 | 57,108 | null | null (no coordinator) |
| Transaction write chain | 4,212,000 | 6,343,300 | 233 | 5,790 | 2,279,637 | 60,673 | 3,720 | 40 enqueued/applied/published |
| RowStore write chain | 4,245,800 | 4,520,100 | 235 | 7,312 | 2,532,273 | 72,792 | 3,720 | 40/40/40 |
| Session write chain close | 4,330,200 | 4,552,800 | 233 | 12,831 | 3,055,393 | 72,914 | 3,720 | 40/40/40 |
| Wire write chain close | 4,476,300 | 4,790,700 | 224 | 27,408 | 4,893,022 | 83,396 | 3,720 | 40/40/40 |
| Session scan w12 surv10 | 387,300 | 441,000 | 2,510 | 66,601 | 11,930,120 | 159,976 | null | 0 |
| Session partition p10 touch1 | 21,400 | 94,300 | 35,991 | 12,961 | 1,391,400 | 8,918 | null | 0 |
| Session concurrency disjoint (2 workers) | 4,232,500 | 9,331,700 | 344 | 17,360 | 4,264,286 | 29,988 | 880 | 80 enqueued/56 published |

Representative grid (`file`): `writes=rows10` (10 rows per transaction, 400 rows over 40 ops) Session close
p50 4,331,200 ns, 234 ops/s, 45,166 allocs, high-water 269,954 B, 37,176 copied bytes, 40 commits;
`projection=surv100` (400,000 rows) Session close p50 5,601,500 ns, 162 ops/s, 2,072,721 allocs, high-water
2,824,218 B; `environment=cold_start` Session pk read p50 6,400 ns, p99 32,000 ns, 120,591 ops/s, high-water
212,113 B (process-cold only: OS cache not dropped). Memory quick comparison (same logical work, no durability):
Redb write chain p50 23,700 ns / 42,822 ops/s vs file 4,204,600 ns / 239 ops/s; Session write chain p50 14,000 ns /
60,837 ops/s vs file 4,330,200 ns / 233 ops/s.

Reproducibility: three default quick runs had zero non-timing deviations (identical workload set, ops, rows and
checksums across 42 samples; 33 artifacts SHA-256 verified; `g07_compare validate` exit 0). Timing varies on this shared
host at the tiny quick sample size (max elapsed ratio deviation 0.37–1.28 across pairs, p99 0.87–34× on microsecond
samples); earlier cold/order attempts were discarded and not promoted. Three alternating
default/instrumented pairs (`--features instrument`: `trixdb-sql/test-support` + `stage-profile`) show median elapsed
ratio 1.0111 and median p50 ratio 1.0115 (max 1.812) — no clear median overhead at this sample size, but the spread is
too wide for a release-precision overhead claim. Instrumented builds supply `counters.plan` (including program
executions/compiles/fallbacks/lowerings), `decoded_rows`, `variants`, `waits`, `flushes` (where wired) and the
`Stage::Publication` lock-held duration (`publication_lock_duration_ns`) together with stage spans/events.

Missing counters remain null with an `unavailable` reason. The production hooks requested from A/B (not edited by E):

- **B, `crates/trixdb-storage/src/txn.rs`**: add `applied_bytes` to `CommitMetrics`, incremented over merged write key+value
  lengths before `kv.apply_batch`; add a publication-lock acquisition wait counter (or stage) around
  `self.publication.write()`, separate from the existing lock-held `Stage::Publication` span; optionally mirror
  `Stage::Sync`/flush counts in `CommitMetrics` for non-instrumented builds.
- **A, `crates/trixdb-executor/src/scan.rs` / `trixdb-rowstore/src/encode.rs` / direct-decode paths**: add a
  `visited_cells` counter (rows/cells visited per storage scan visitor); count `DecodedColumns` and
  `rejected_rows` on the direct/program and scan predicate paths where `DecodedColumns` and `RawPredicateFailed` currently
  stay 0 while PlanStats/returned rows show decoding/rejection (Session direct reads/scans, RowStore scans).
- `counters.storage_profile` stays unavailable until the bench is built with the `join-profile` feature; full
  instrumentation A/B over five release pairs and p99 claims remain future work (quick has only 40 requests/thread).

### Position against SQLite

Milliseconds on one Windows host, 2026-12-22, one session, 10,000 customers,
100,000 orders and their lines, no statistics gathered, best of two alternated
rounds. "Before" is this tree at b285ebe5. Neither TrixDB build is profiled. A
screening comparison, not a qualification run.

| In memory | SQLite | Oracle before | Oracle | MySQL before | MySQL |
|---|---:|---:|---:|---:|---:|
| Filtered sum over a scan | 6.4 | 7.6 | 7.4 | 9.2 | 8.3 |
| Decimal sum over a scan | 10.8 | 59.2 | 40.0 | 76.8 | 75.3 |
| Join, one row out of all orders | 19.6 | 66.6 | 50.3 | 64.7 | 49.0 |
| Join and group | 65.8 | 53.7 | 45.3 | 59.2 | 50.4 |
| Sort of all orders | 46.2 | 68.7 | 67.2 | 69.0 | 66.5 |
| First rows of a sort | 7.1 | 27.8 | 16.7 | 27.9 | 16.8 |
| Window over all orders | 112.2 | 72.3 | 70.6 | 73.9 | 72.9 |
| `IN` with a subquery | 1.0 | 12.9 | 5.2 | 13.0 | 4.7 |
| Count of distinct values | 3.4 | 11.9 | 10.3 | 12.0 | 10.3 |
| Create an index | 42.3 | 94.8 | 103.1 | 94.7 | 99.6 |
| Update 10,000 rows | 1.2 | 10.5 | 9.8 | 13.7 | 14.3 |
| Delete 10,000 rows | 0.9 | 10.6 | 9.8 | 12.6 | 11.9 |
| Insert 50,000 rows from a query | 9.7 | 90.7 | 48.1 | 89.1 | 54.9 |

Reads took 0.88 (Oracle) and 0.91 (MySQL) of their time before, geometric mean,
and 0.92 and 0.95 on files. Over all statements TrixDB takes 2.05 and 2.33 times
as long as SQLite in memory, and 2.12 and 2.34 on files. It is far behind in bulk
updates and deletes, where each row keeps its versions and undo, in recursion and
in joins that keep few rows. It is ahead in grouping, windows, set operations and
reads from several threads. MySQL sums of an expression did not gain, and
creating an index measured 5 to 9% slower. The timed build decoded wide rows 12 to
19% slower, which was then corrected and is level with before.

A read by key with a parameter as its limit took 4.42 µs on MySQL and 2.76 on
Oracle. It takes 0.86 and 1.29, as with a constant one.

### redb 5 against the patched redb 2.6

Three versions of `redb` under the same statements: the 2.6 vendored before, with
its own page split and file growth, the published 5.0.1, and 5.0.1 with
[three changes](vendor/redb/PATCHES.md), which is the one in use.
The first is from before every other dependency was brought up to date. Best of
three alternated rounds on files, geometric mean of time over patched 2.6, no
build profiled. Stores in memory do not use `redb`. The published crate was timed
with statistics gathered, the one in use without, and it includes the
[faster bulk writes](#bulk-writes) above `redb`.

| File store | Published 5.0.1, Oracle | MySQL | In use, Oracle | MySQL |
|---|---:|---:|---:|---:|
| All statements | 0.90 | 0.90 | 0.86 | 0.90 |
| Reads | 0.90 | 0.91 | 0.89 | 0.92 |
| Writes | 0.88 | 0.88 | 0.75 | 0.79 |

The first query after reopening a MySQL store takes 1.12 times as long as on
2.6, and point reads from eight threads 1.09 times.

| Closed file, MB | Patched 2.6 | Published 5.0.1 | In use | SQLite |
|---|---:|---:|---:|---:|
| Loaded, Oracle | 44.4 | 72.9 | 37.9 | 28.6 |
| Loaded, MySQL | 44.4 | 74.3 | 38.9 | 28.6 |
| After 100,000 updates, Oracle | 44.4 | 145.2 | 38.5 | |
| After 100,000 updates, MySQL | 44.4 | 148.7 | 39.4 | |

The published crate leaves pages full only at the end of its table, and a store
keeps all its tables and indexes in one, so an ordered load leaves most pages
half full. The first change leaves them full wherever keys arrive in order. The
published crate also leaves files at twice their size after many updates, since
it takes free pages at the end of the file first. The second takes the lowest.

The third tells the planner about how many rows a table in a shared file has.
The published crate cannot, so there a table of more than 65,536 rows is taken to
be as large as the file until statistics are gathered. A join that reads few of
such rows then took 134 ms instead of 0.7.

Memory in use after loading a file is the median of three runs: 76, 148 and
123 MB on Oracle and 44, 155 and 132 MB on MySQL, in the order above. The runs
vary, on 2.6 from 44 to 107 MB. About 44 MB of it is freed memory that the
allocator has not returned yet, and closing the store returns the rest. The
profiled Windows x64 library is 16,542,720, 16,778,752 and 16,867,328 bytes,
and the unprofiled one 18,199,552, 18,489,856 and 18,507,264.

### Page cache size

Each open file keeps up to 256 MB of its pages in memory, set by
`DatabaseBuilder::page_cache_bytes`, `pageCacheBytes` in a JDBC URL and
`Page Cache Bytes` in .NET. It fills as pages are read, so a smaller file takes
at most its own size. Screening on Windows, 2026-12-22, unprofiled, MySQL, with
12 million rows of 2.4 GB, primary key and one index, best of two rounds of
three. The operating system had the file in its own cache, so a miss here costs a
read call and not a disk access. Nothing larger than memory was measured.

| Page cache, MB | 16 | 64 | 256 | 512 | 1,024 |
|---|---:|---:|---:|---:|---:|
| Read by key anywhere, µs | 9.5 | 7.8 | 6.5 | 6.0 | 5.9 |
| Read by key in a tenth of the rows, µs | 5.9 | 5.1 | 2.0 | 2.0 | 2.0 |
| The same on four threads, thousand reads/s | 161 | 204 | 1,493 | 1,465 | 1,487 |
| 21 rows through the index, µs | 206 | 171 | 136 | 123 | 105 |
| Scan of 600 MB, repeated, ms | 709 | 733 | 742 | 711 | 407 |
| Memory in use, MB | 53 | 122 | 398 | 753 | 1,454 |

What is read again and again should fit. A tenth of the rows is about 240 MB,
and once it fits a larger cache gains nothing. Reads that miss do not scale over
threads on Windows. Updates of 10,000 rows varied by as much between runs as
between sizes. On a file of 38 MB, sizes of 16 to 128 MB took the same time
within 1%.

### Bulk writes

Milliseconds in memory before and after sorted commits went into the tree leaf by
leaf, locks took fewer lookups, every statement shared one row encoder and whole
numbers skipped decimal arithmetic. Best of three alternated rounds.

| In memory | Oracle before | Oracle | MySQL before | MySQL |
|---|---:|---:|---:|---:|
| Insert 50,000 rows from a query | 109.0 | 83.2 | 107.0 | 87.3 |
| Update 10,000 rows | 12.9 | 9.5 | 15.8 | 12.8 |
| Update 10,000 indexed rows | 35.8 | 28.1 | 39.1 | 32.2 |
| Delete 10,000 rows | 11.1 | 10.1 | 13.2 | 11.8 |
| Create an index | 109.6 | 90.9 | 108.3 | 90.9 |

Over all writes that is 0.85 (Oracle) and 0.89 (MySQL) of the time, and on files
0.94 and 0.95. Reads and commits of one row did not change.

Rows inserted from a query are since held until the statement ends and written
together, which brought 90.7 ms to 48.1 and 89.1 to 54.9. Tables with triggers,
an identity column, partitions or unique indexes besides the key write row by row.

### Profile-guided release builds

The released library ([how](review/release/README.md#profile-guided-optimization)),
loaded and timed on the statements above, which are not those it trains on. Two
runs each, geometric mean of time against the same library without a profile.

| Library, Windows x64 | Size | Oracle | MySQL |
|---|---:|---:|---:|
| Link-time optimization only | 18,207,744 | 1 | 1 |
| Profile, default hot cutoff | 18,846,208 | 0.77 | 0.77 |
| Profile, 95% hot cutoff, as released | 16,549,376 | 0.78 | 0.79 |

No statement was slower in both runs. The JNI library is 16,566,784 bytes. A profile taken from a program that links
the library matches none of its functions, since Cargo puts the way a crate is
built into its symbols. That build was larger and no faster.

## Attribute cost before choosing a path

| Layer | Hold constant | Measure separately |
|---|---|---|
| Raw redb and ordered KV | Same encoded data, key distribution, direction, output ownership and durability | Tree seek, visit, bounds, cursor setup, page faults, copy, transaction and sync |
| MVCC and rowstore | Same view age, visible rows, columns and mutation set | Snapshot pin, overlay merge, tombstones, validation, key encoding, row decode, secondary lookup |
| Operators and planner | Same data, output and parameter stream | Bind, simplify, plan, compile, open, per-node input/output, residual, hash, sort, spill and teardown |
| Session and public API | Same identity, rights, preparation, transaction and consumption | Admission, invalidation, locks, queue wait, conversion, borrowed versus owned output, cancellation |
| Listener and client | Same SQL, values, fetch count, bytes and negotiated features | Encode, frame, scheduling, blocked sends, transport, client decode and sink |

Record per-request counters across caller, coordinator and worker threads. Track allocation count and bytes, high-water and retained memory, copied bytes, visited cells, actual decodes, rejected rows, variants, fallbacks, compile count, conflicts, retries, waits, flushes, applied bytes and publication lock duration. Compare disabled and enabled instrumentation builds. Attribute shared work once. Pair nested timers with exclusive totals to avoid double counting.

Provide versioned structured EXPLAIN and stable text. Include operator IDs, estimated cardinality and confidence, cost components, required/delivered order, candidate paths, proof of access bounds, rejected alternatives and fallback reasons. Plain EXPLAIN must avoid data visits, locks, sequence allocation and user code. Admit only proved effect-free reads for ANALYZE by default. Report actual rows, loops, waits, memory, spill and incomplete consumption including early close.

## Experiments

For every experiment identify a production caller, existing control path, forced candidate, discriminating counter, semantic oracle and failure case. Test existing implementations before replacing them. Include measured negative results. Preserve comparison switches for useful general paths. Remove losing prototypes from the release build.

### P01. Partitioned and indexed writes

Trace repeated catalog lookup, interval creation, snapshot acquisition, partition open, guard reads, uniqueness, trigger discovery, undo and commit. Compare one row per transaction with many rows in one transaction and many rows in one statement. Vary partition count independently of touched partitions. Verify that invariant setup follows the number of affected partitions and generations rather than the row count.

Compile a write recipe for input slots, conversions, defaults, generated-column dependency order, event masks, affected indexes and encoder sizes. Reuse checked row/key scratch. Skip unchanged index entries only when the encoded value and referenced semantics are equal. Compare grouped physical updates against per-row application while preserving logical row order, own-write visibility, first failing row, generated IDs, warnings and undo. Probe repeated keys, late duplicates, unrelated triggers, partition moves and concurrent retention.

### P02. Prepared and point paths

Measure cold text, warm text, prepare once, open, first row, complete drain and close. Follow the [program contract](ARCHITECTURE.md#prepared-execution). Specialize PK, unique and covering probes with exact bind conversion. Cache key encoding recipes, never previous bind values. Deduplicate normalized batched probes by partition and restore positions including duplicates and missing rows. Compare random with clustered keys, hot/skewed data, wide rows, negative lookups and refresh during schema churn.

**Proof.** After warmup show compile and tree-copy counters, visited pages, decoded columns and allocations per operation. A covering read must demonstrate zero base-row reads where all semantics are covered. A LIMIT that can stop early must demonstrate bounded visits. Check output under poisoned unprojected cells.

### P03. Exact numeric evaluation

Compile promotion, comparison and arithmetic from the resolved domain. Take the signed integer path only when both actual values are exactly representable. Use checked accumulators and promote on overflow without losing prior contributions. Derive inclusive/exclusive bounds for fractional endpoints without truncation errors. Preserve scale, unsigned range, mixed tags, special values, SQL UNKNOWN, warning semantics and malformed-row checks.

Exercise i64 edges, u64 maximum, 2^53 neighbors, negative zero, fractional binds, old encodings and NULL. Compare generic decimal, specialized scalar, batch and index scans. Count eligible hits, promotions and every fallback reason. Check aggregates before and after spill.

### P04. Borrowing, batches and typed instructions

Keep page lifetimes inside a visitor. Decode only cells needed for the predicate, then project surviving values. Distinguish absent, SQL NULL and present. Copy retained variable-width data once into an accounted arena. Release the page before a callback can suspend, escape or re-enter the database.

```rust
enum Cell<'a> { Absent, Null, Value(ValueRef<'a>) }
struct Batch {
    columns: Vec<ColumnBuffer>,
    selected: Vec<u32>,
    retained_bytes: usize,
}
```

Compare scalar pull, drain, fused scan/filter/project and byte-capped 16/64/256/1024-row batches. Lower frequently executed expressions to typed instructions with validity masks and control flow for lazy branches. Preserve evaluation order for errors and volatile operations. Use a low startup cost for the first fetch and short LIMIT. Shed oversized buffers. Measure allocation, bandwidth, latency to first row, full drain and cancellation overshoot.

### P05. Statistics and join search

Use [planner properties](crates/trixdb-planner/src/properties.rs), [access](crates/trixdb-planner/src/access.rs) and [ranges](crates/trixdb-planner/src/range.rs). Publish bounded sampled row and byte counts, null fractions, heavy hitters, histograms, min/max, generation, sample seed, churn and confidence as a consistent unit. Invalidate on incompatible DDL. Compare fresh, stale, absent and adversarial statistics. Measure estimation error separately from actual plan regret against forced alternatives.

Calibrate seek, sequential visit, base fetch, conversion, residual, ordering, early stop, build/probe, memory and spill costs. Bound connected inner-join search initially to eight relations and compare deterministic greedy expansion above the bound. Keep an explicit planning budget. Test 33+ relations and checked masks beyond the representation limit. Preserve outer, lateral, lock, exception, volatility, recursion, hierarchy and limit barriers. Evaluate skew, correlated limits, view pushdown, CTE sharing and NULL-aware anti joins.

### P06. Joins, grouping and windows

- Compare nested loops, indexed batched loops, merge, specialized hash, semi and anti strategies. Check full equality after hash collisions. Preserve residual match flags, duplicates, empty sides, NULL extension and duplicate cross products. Compare build-side reversal under skew.
- Stream groups on a proved order. Share compatible grouping and DISTINCT keys. Verify exact aggregate states and merge behavior including empty groups, collation ties and ordered aggregates.
- Compare bounded top-K plus checked offset against sort. Preserve percentage and ties, partition ordering, stable requirements, peer groups, empty and sliding window frames. Compare shared sorts and incremental state to independent evaluation. Measure retained rows, comparisons and time to first output.

### P07. Budgets and spill

Enforce hierarchical database, session, query and operator reservations before growth. Charge vector capacity, hash resize peaks, key arenas, recursion, queues, output, oversized cells and retained scratch. Release on unwind and cancellation. Report snapshots and pinned pages separately. Use [spill tests](crates/trixdb-sql/tests/suites/spill.rs) as a starting point.

Provide opt-in private spill with file and byte quotas, validated record lengths, version, integrity check and ownership-based cleanup. Use bounded fan-in external sort, partitioned joins with a terminating skew fallback, mergeable aggregates and partitioned DISTINCT/window processing. Test one oversized row, all-equal keys, disk full, corrupt runs, permission errors, cancellation at every transition and competing sessions. Return predictable resource errors when disabled or impossible. Never silently exceed the cap.

### P08. Commit, layout and wire costs

Measure validation, group waiting, physical apply, sync, publication and post-commit cleanup individually. Run the [short publication experiment](STORAGE.md#short-publication-experiment) and [backend comparison](STORAGE.md#layout-and-backend-decision). Compare fixed-size writes with long readers, growing history and retention. Include the cost of recovery and maintenance.

Compile per-descriptor wire encoders. Measure direct encoding, batched frames and row/byte credit under fast and stalled readers. Include LOB chunks, multibyte boundaries, cancellation, small fetches and connection reuse. Compare client-observed values and status packets. Faster serialization cannot omit warnings, shorten a result or defer an error past success.

## Qualification grid

Run quick cases for development. For the release, publish the exact grid, generated combinations and reference workloads. Mark impossible combinations with reasons. Keep separate results for every applicable axis and include boundary interactions.

| Axis | Required values |
|---|---|
| Size and shape | 10k, 1M, beyond cache and beyond RAM where applicable. Narrow and wide projections, mixed domains, small and large blobs |
| Read | Point hit/miss, range both ways, join, aggregate, sort, window, correlated read, first row and full drain. Selectivity 0/1/10/50/100% |
| Write | 1/10/100/1k/10k rows per transaction, 0/2/8 secondary indexes, constraints, FKs, triggers, partitions and late errors |
| Contention | 1/2/4/8/16 workers, skew and uniform, hot and disjoint keys, mixed reads/writes, long readers, DDL, retention and slow clients |
| Environment | Memory, durable and relaxed files, cold/warm, allocator alternatives, both dialects, text/prepared, embedded and network, native Windows and Linux |

## Decision rules

Alternate baseline and candidate order for at least five independent release pairs with matched seeds and host. Publish individual pairs, paired median ratios and bootstrap intervals over **pairs**. Record time to first row, throughput, offered rate, queue wait, conflicts, errors, allocations, retained memory and p50/p95/p99/max. Require at least 1,000 requests per run for a p99 verdict. Include waiting from scheduled arrival to response on open-loop workloads. Show raw request distributions and worst regressions.

Investigate credible losses exceeding 5% throughput or 10% p99 in any important class. Do not hide a class behind a weighted average. Repeat noisy or inconclusive comparisons. Reject any semantic, authorization, memory-bound or durability regression. Keep a specialization only for material reproducible benefit after complexity and maintenance costs. Record decision, evidence, limits and rollback strategy. Claim a backend ceiling only when matched lower-layer measurements and a substitutable backend isolate it.
