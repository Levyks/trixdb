# Performance engineering

[Roadmap](ROADMAP.md#performance) · [Harness and report format](bench/README.md) · [Storage alternatives](STORAGE.md#layout-and-backend-decision)

The question is how much time each layer adds for the **same work**. A fast raw lookup does not measure SQL execution. A slow SQL query does not establish a redb limit. Keep short point reads, first fetch, large scans, indexed writes, long snapshots, client backpressure and recovery in the decision.

## Measurement contract

Reserve a quiet host for each timing window through the [supervisor](AGENTS.md#coordinated-parallel-work). Pause builds, other benchmarks and competing workloads there. In Wave 1, preserve a frozen pre-refactor checkout with a clean [wire pin](ROADMAP.md#wire-dependency). Record any dependency-only changes separately so later engine comparisons use identical wire inputs. Keep the historical overlay distinct.

**Wave 1 baseline acceptance.** Derive the measured engine, harness and sibling identities from the checked inputs for every binary. Verify the engine paths against the frozen base and list any reviewed build-only deltas. A constant base label or matching artifact hashes alone cannot establish provenance. Reject baseline promotion when a tree is dirty, a revision or workload differs unexpectedly, reports are missing or failed, or the clean wire pin differs. Diagnostic reports may still be kept. Exercise these rejection paths. Supply the actual report locations and digests so another maintainer can verify the measurements. Preserve the distinction between publication lock wait and time held.

Before optimizing, declare the service targets, maximum memory, fixture size, offered rates and workload weights for embedded fixtures, simulator reads, immediate commits, 1,000-row transactions, hot/disjoint writers and long cursors. Freeze these before inspecting results. If product targets are unknown, report a tradeoff table and keep the final choice open.

- Retain the 22-workload historical comparison, four-way memory and durability-matched file comparison, independent-model multi-engine suite and [paired layer harness](bench/README.md#layer-harness-and-paired-comparison). Label the `b773fc0` build fix and overlay. Include a clean contemporary baseline and the post-architecture revision.
- Pin commits, patches, lockfiles, compiler, release flags, allocator, machine, OS, filesystem, device, power policy, available RAM, background interference, seeds, data hashes and warmup. Record raw artifacts at new locations. Never combine different hosts into one paired verdict.
- Match isolation, autocommit, transaction size, durability, indexes, statement reuse, typed bind conversion, materialization, connection count and concurrency. Compare immediate durability to SQLite WAL FULL with equivalent acknowledgement semantics. Report relaxed and memory results separately.
- Generate data and parameters before timing. Validate row count, ordered typed result or multiset, data checksum, errors and final state with an independent implementation. Account for output consumption consistently. Include cache misses and aborted transactions. Reject runs with missing or substituted work.

### Wave 1 frozen baseline

Owner E measured the frozen pre-refactor engine at base `19fc6c9` with the final measuring harness at `07b8df6`
(harness-only commits after the frozen base; engine paths unchanged). Source, harness and the adjacent clean `tnswire`
at `b17cff6c54f06025a0bb4ace2e47c4018aeb5d34` were all clean at build time. Evidence is under
`review/evidence/wave1/performance/pre-refactor-19fc6c9-harness-07b8df6/`; `baseline-manifest.json` has SHA-256
`26d4f9c3428cbaff04d103a71cb45ea54d55db65795114a5748800d67bdf2530` (sidecar `baseline-manifest.sha256`). The historical
`b773fc0` overlay, build-fix patch and `bench/results-*.json` files remain untouched and are listed separately in the manifest.

Provenance is derived from checked Git tree objects, not a constant label:
- engine paths (`crates/`, `Cargo.toml`, `Cargo.lock`) at measured revision `07b8df6`: tree SHA-256
  `aeecabc9f28d372813e06e9dad3f958dd4c9c9ca54a004f721caf7c0dce2cde4`, identical to frozen base `19fc6c9`
  (`aeecabc9…2cde4`), changed-path delta `[]`, reviewed build-only deltas `[]`; current measured paths clean;
- harness `bench/` tree SHA-256 `04bdd3c5…9579707`, matching the embedded report identity and current clean tree;
- sibling `tnswire` tree SHA-256 `54c46279…6304c1`, 32 entries, clean at `b17cff6…`;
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
| Redb pk read close | 800 | 1,300 | 985,222 | 81 | 8,160 | 1,760 | null | 0 |
| OrderedKv pk read close | 800 | 1,500 | 1,139,601 | 121 | 8,996 | 1,760 | null | 0 |
| Transaction pk read close | 700 | 1,200 | 1,219,512 | 121 | 8,996 | 1,760 | null | 0 |
| RowStore pk read close | 1,800 | 3,900 | 498,132 | 481 | 44,992 | 1,760 | null | 0 |
| Physical pk read close | 18,900 | 23,900 | 51,968 | 10,681 | 747,752 | 10,175 | null | 0 |
| Session pk read close | 2,800 | 4,100 | 345,125 | 1,761 | 202,716 | 4,336 | null | 0 |
| Wire pk read close | 96,700 | 168,700 | 9,685 | 8,186 | 1,287,964 | 15,605 | null | 0 |
| Wire pk read end-to-end | 8,245,300 | 8,913,200 | 123 | 39,582 | 9,522,724 | 104,451 | null | 0 |
| Redb write chain (1 row) | 924,700 | 1,210,500 | 1,024 | 3,439 | 1,924,733 | 57,108 | null | null (no coordinator) |
| Transaction write chain | 1,035,700 | 1,966,400 | 890 | 5,790 | 2,279,637 | 60,673 | 3,720 | 40 enqueued/applied/published |
| RowStore write chain | 1,047,000 | 1,336,600 | 978 | 7,312 | 2,532,273 | 72,792 | 3,720 | 40/40/40 |
| Session write chain close | 1,054,900 | 1,369,000 | 930 | 12,831 | 3,055,393 | 72,914 | 3,720 | 40/40/40 |
| Wire write chain close | 1,226,700 | 1,727,200 | 795 | 27,411 | 4,893,182 | 83,396 | 3,720 | 40/40/40 |
| Session scan w12 surv10 | 394,300 | 422,400 | 2,477 | 66,601 | 11,930,120 | 159,976 | null | 0 |
| Session partition p10 touch1 | 21,400 | 26,600 | 45,532 | 12,961 | 1,391,400 | 8,918 | null | 0 |
| Session concurrency disjoint (2 workers) | 1,953,200 | 10,389,700 | 1,052 | 17,942 | 4,605,083 | 31,442 | 880 | 80 enqueued/62 published |

Representative grid (`file`): `writes=rows10` (10 rows per transaction, 400 rows over 40 ops) Session close
p50 1,204,100 ns, 861 ops/s, 45,166 allocs, high-water 269,954 B, 37,176 copied bytes, 40 commits;
`projection=surv100` (400,000 rows) Session close p50 5,778,100 ns, 156 ops/s, 2,072,721 allocs, high-water
2,824,218 B; `environment=cold_start` Session pk read p50 10,700 ns, p99 46,100 ns, 74,253 ops/s, high-water
212,113 B (process-cold only: OS cache not dropped). Memory quick comparison (same logical work, no durability):
Redb write chain p50 24,700 ns / 41,034 ops/s vs file 924,700 ns / 1,024 ops/s; Session write chain p50 14,200 ns /
68,882 ops/s vs file 1,054,900 ns / 930 ops/s.

Reproducibility: three default quick runs had zero non-timing deviations (identical workload set, ops, rows and
checksums across 42 samples; 33 artifacts SHA-256 verified; `g07_compare validate` exit 0). Timing varies on this shared
host at the tiny quick sample size (max elapsed ratio deviation 0.52–0.78 across pairs, p99 3.8–5.5× on microsecond
samples); an earlier attempt without the discarded warmup had cold/order bias and was not promoted. Three alternating
default/instrumented pairs (`--features instrument`: `trixdb-sql/test-support` + `stage-profile`) show median elapsed
ratio 1.0091 and median p50 ratio 1.0065 (max 1.783) — no clear median overhead at this sample size, but the spread is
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
