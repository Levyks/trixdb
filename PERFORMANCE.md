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
