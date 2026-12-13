# Closing the join gap

Start with the exact query. No schema changes or special indexes are needed for this case.

```sql
SELECT COUNT(*)
FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id
WHERE a.branch = $1
```

With the benchmark's DDL, SQLite 3.54.1 in the bundled rusqlite adapter produced this plan on a fresh schema without statistics.

```text
SEARCH a USING COVERING INDEX idx_accounts_branch (branch=?)
SEARCH t USING COVERING INDEX idx_audit_account (account_id=?)
```

In TrixDB the old [branch-zero counters](cost.txt) showed **51 index scans, zero covering scans, 60 projected row decodes**. There are 50 outer keys and 10 right matches. The SQL already has an indexed nested loop. The first priority is eliminating unnecessary table visits, rebuilding the predicate per key and constructing pairs that COUNT immediately discards.

## New experiment at 5435a02

Run `python -B review/release/join_lab.py` from the root with dependencies cached. It stages two workspaces under `target/shipcheck`, compiles in release mode via the repository timeout wrapper, captures SQLite's plan using the actual benchmark schema and embedded SQLite library, and writes `join-stock.txt` and `join-candidate.txt` under that directory. Use normal Python without `-O`. This revision-specific driver reuses [cost.rs](cost.rs), [the tree patch](tree_change.py) and [the ordered merge fragment](join_kernel.rs). Both the generated source and the Rust fragment belong to the lab. Never put rusqlite in the engine.

5,000 accounts, 100 branches, 50 IDs per branch. Vary the audit population 10×, holding the left side fixed. Same deterministic assignment as the earlier cost probe. No intervening transfers. Each case checks results for all 100 branches against counts accumulated during seeding. Median µs per query of seven measured means after one warmup, rotating mode order. 500 SQL executions or 2,000 direct operations per round. Warm snapshot, single client. [Stock output](join-stock.txt) and [candidate output](join-candidate.txt).

| Backend | Audit rows | Stock SQL | Candidate SQL | Stock seeks | Candidate seeks | Stock merge | Candidate merge |
|---|---:|---:|---:|---:|---:|---:|---:|
| Memory | 500 | 224.50 | 152.10 | 70.68 | 8.55 | 14.11 | **4.64** |
| Memory | 5,000 | 336.47 | 227.85 | 69.18 | **11.14** | 99.83 | 33.77 |
| File | 500 | 222.62 | 176.56 | 56.56 | 35.75 | 26.48 | **26.25** |
| File | 5,000 | 344.51 | 270.98 | 62.56 | **41.10** | 220.94 | 225.42 |

Candidate changes are confined to storage. They combine the earlier borrowed memory visitor and path-copy insertion, a redb read-only table held once per snapshot partition, and a no-allocation forward visitor shortcut on a completely empty overlay. **Only the SQL columns exercise end-to-end TrixDB SQL.** They still run the old join operator. The two other methods are specialized raw KV operations over the same committed data, bypassing generic SQL work. They are feasibility measurements for two proposed physical operators. They exclude preparation, row construction, broad type support, cancellation and most accounting. The earlier SQLite end-to-end numbers of 9.58 and 11.35 µs are useful context, not a direct comparison to the kernels.

The candidate passed 128 release storage tests with fault injection enabled. These are exploratory measurements, sequential builds and one series. Repeat ablations and full gates before adopting changes. The prior [performance review](PERFORMANCE.md) reports a separate tree-only experiment.

## J1 · prove coverage at bind time

The physical secondary key in [key_codec.rs](../../crates/trixdb-storage/src/key_codec.rs) consists of an index prefix, typed index columns and the ascending primary-key suffix. For this schema the branch index is ordered by branch then ID and the audit index is ordered by account ID then audit ID. Restricting branch to one equality leaves ordered IDs. Every right entry with an equal account ID contributes one match, even when that ID repeats.

1. Move key layout information into a shared storage codec descriptor. Record object/index identity, typed components, direction, nullability, suffix mapping and lossless reconstruction properties. Add an iterator over borrowed component spans with checked bounds. Reuse K2 canonicalization. The lab's nine-byte slices are valid only for this fixture. No fixed offsets, unchecked slicing, SQL string tests or relation names in the optimizer.
2. Compute required slots from projection, join keys, ON, WHERE, grouping, HAVING, ORDER BY and residuals after binding. Distinguish a slot needed for equality from one returned to a client. Only mark an index covering when it proves every required value or predicate exactly and has all needed visible entries. A normalized key may support comparison yet lose the output representation. Retain a residual and a base lookup when proof fails.
3. Initially optimize inner equality, ascending compatible non-null signed integer domains, one partition per side and one leading right key. Use encoded comparisons only when physical encodings and SQL equality agree. Add nullable and composite support once forced-reference tests pass. NULL equality never matches. Don't infer uniqueness from a non-unique secondary. For right outer, left outer, FULL, nonbinary comparison or unproven slot identity, use a correct fallback. Preserve index direction and the PK suffix's actual order.
4. Bind immutable `ProbeSpec` once per compiled operator, including the chosen access, index prefix, domains, conversions, projection, exactness proof and residuals. Allocate probe scratch once per execution. At [build_probe](../../crates/trixdb-sql/src/executor.rs#L1124), remove the per-key construction of `BoundExpr` trees and repeated access analysis. Keep exam counters, cancellation and budgets. Bound arguments must never be retained across executions.

Suggested internal shape, with names adapted to local types.

```rust
enum JoinAccess {
    IndexedProbe(ProbeSpec),
    OrderedMerge(MergeSpec),
    HashBuild(HashSpec),
}
enum JoinSink {
    Project { left: SlotMask, right: SlotMask },
    CountAll,
}
struct ProbeScratch {
    low: Vec<u8>,
    high: Vec<u8>,
    positions: Vec<usize>,
}
```

Reserve reusable buffers using descriptor widths. A prefix upper bound uses the codec's prefix successor with the correct unbounded fallback. Resuming after a consumed entry is a different operation. Use exclusive last physical key in scan direction. Never skip longer keys sharing a prefix.

## J2 · make the ordinary indexed loop cheap

* Remove left-side eager materialization in [planner.rs](../../crates/trixdb-sql/src/planner.rs#L2125). Retain a lazy executor and binding metadata separately. Begin first-page queries with small demand. Grow toward 256 rows / 256 KiB per chunk for throughput, counting owned key bytes, strings and position lists. A valid oversized row has an explicit one-row rule under the hard cap.
* When left keys are provably unique, probe directly. For already ordered non-unique keys use consecutive runs. Otherwise group in bounded chunks with a canonical hash and equality recheck. Never reorder visible output when a parent relies on the current order. Carry match positions and the current right row across fetches. Stream high fanout.
* Empty probes need one seek. A short terminal range needs no second empty seek. Use an explicit exhausted flag from the visitor. Avoid copying every key twice in [refill_index_probe](../../crates/trixdb-sql/src/rowstore.rs#L1950). Count physical range initializations, visited entries, table gets, and bytes decoded separately. A logical scan count is inadequate.
* Avoid cloning the entire active input row for every candidate in both join executors. Evaluate residuals against two borrowed slot sets and project only required columns. In hash join retain the current bucket identifier and position instead of copying candidate vectors per probe. Keep collision rechecks and unmatched-row emission.
* Add a physical count sink when the downstream result is exactly one global COUNT(*) of an inner join and all filtering is applied. Initially exclude DISTINCT, grouping, windowing, outer joins, sequences, volatile expressions, LIMIT below the aggregate, HAVING and residuals. Restrict the first implementation to exact predicates. General projections must also benefit from ordinary covered scans. Maintain checked integer accumulation and the same overflow error as the reference. Emit exactly one zero on empty input.

```text
for each group of equal nonnull left keys in this bounded input:
    right_count = count visible entries in the exact matching prefix
    delta = checked_mul(group.multiplicity, right_count)
    total = checked_add(total, delta)
```

Read through the frozen merged view, including updates, tombstones, own inserts and savepoint rollbacks. Use the same visibility rules for covering and base access. Never count physical history or unique guards. Do not build per-match rows in the count sink. Do not cache query answers.

## J3 · ordered merge and cost selection

The diagnostic merge visits a single range between the first and last outer IDs. This beats 50 seeks at 500 audit rows. At 5,000 audit rows it loses on both backends. A fixed branch-count cutoff cannot choose correctly.

* Implement a streaming, forward-only two-input merge for proven compatible order. For count, hold one key and run length per side. Advance the smaller key, skip NULL, multiply matched run lengths with overflow checks. For projected joins begin with unique left keys so right duplicates can stream. Fall back to the general loop if an unbounded equal-key run would have to be buffered. No full left ID array like the lab. Open right at the first eligible key. Use a tighter upper bound only when the plan proves it. Stop at left EOF. Never restart the right scan per small chunk.
* Provide deterministic test-only force controls for covered seeks, merge, ordinary lookup, hash and forced base. A forced ineligible choice must report why it was rejected. Show actual algorithm, proof, estimated rows, distinct keys, estimated cost and fallback reason in EXPLAIN or structured plan diagnostics. Keep correctness independent of estimates.
* Start with optional per-index statistics from an explicit analyze operation or existing table/index build. Capture row count, null count, sample size, leading-key distinct estimate and equi-depth boundaries. Scope them to object ID, schema generation, partition and data sequence. Keep them bounded and advisory. No full scan during prepare, no mandatory synchronous metadata write per DML row. Mark stale on rebuild, truncate, retention, high churn or material overlays. Re-estimate parameter selectivity per execution. Initially use ordinary covered probes when stats are absent and the outer cardinality is uncertain. Measure that default separately.
* Calibrate per backend from independent traces. Define D as distinct nonnull probe keys, M as right matches, S as estimated entries in the right span, R as total right entries, L as left input rows. Add residual, uncovered base and projection costs to each applicable alternative. Use saturating estimates. Treat the formula as an initial model, then fit and validate it.

```text
probe = D * seek + M * visit + L * grouping
merge = seek + S * sequential_visit + L * compare
hash  = R * (sequential_visit + build) + L * hash_probe
```

Only offer merge for compatible order with bounded state. Only offer hash when the build fits. Prefer lower startup cost for row goals. Switch away from the usual probe path when its calibrated cost is at least 1.2× the eligible alternative. Separate startup from full-consumption cost. Preserve the chosen ordering contract. No replay after emitting results. Validate holdout traces with skew and high miss rates.

## J4 · acceptance and next investigation

* Compare complete typed results, multiplicity, metadata, error classes and cancellation with controls on both backends, text/prepared/streaming, fresh and long transactions, both dialects. Include empty, all-NULL, mixed NULL, different numeric types, duplicate left/right keys, collapsed prefixes, descending components, residuals, unmatched rows, same ID across allowed partitions, own writes and deletes, rollback, concurrent DDL and open cursors. Repeat after file reopen. Add key-codec roundtrip and malformed-key tests.
* For the motivating query, after seeding and with no DDL in flight, require zero base table probes, zero base row decodes, zero per-probe plan builds, zero per-match joined Row allocations and exact counts for every branch. Verify no preliminary full left materialization. Show data-access counters at open, first fetch and EOF. Separate forced eligibility from normal planner selection.
* Vary account counts 5k/50k/1M, audit counts 0/50/500/5k/50k, outer distinct counts 1/32/64/127/128/129/130/256/512/1024, duplicate fanout, key widths, cold/warm cache and selective/empty ranges. Include the original 12,800 vs 12,900 row cliff test. No >20% throughput cliff at 128→129. Cover 500 and 5k audit crossover with and without statistics and at least one unseen distribution. Run the same cases with projection instead of COUNT and a residual needing a table column.
* First engineering target on this host is end-to-end median ≤30 µs RAM and ≤60 µs file for the 500-audit case, then push toward SQLite's measured latency using profiles. These are stretch goals, not measured delivery. Report actual gaps even on a miss. Use the [paired acceptance protocol](../roadmap/00-proof.md) before keeping optimizations.
* If redb range setup still dominates, benchmark a bounded multi-probe visitor with sorted targets and monotone traversal inside economical spans, ending a span and reseeking across large gaps. Prove sortedness, snapshot equality, tombstones, duplicate semantics and early cancellation. Compare to simple seeks and merge on sparse and dense cases. Avoid a persistent secondary copy, broad result cache or redb replacement without new evidence.
