# Oracle-program performance record

Previous-program performance state is the baseline: review/release/PERFORMANCE.md,
bench/ENDGAME.md, bench/v2durable.json. This file records oracle-program-era
measurements, including metadata-heavy/introspection workloads.

## Baseline carried forward (durability-matched, file backends)

| workload | trixdb-file | sqlite WAL FULL | ratio |
|---|---:|---:|---:|
| bulk_insert | 45094 | 83342 | 0.54x |
| point_select | 599970 | 249398 | 2.41x |
| range_scan_100 | 23190 | 23939 | 0.97x |
| index_branch_scan | 22179 | 19233 | 1.15x |
| aggregate_group_by | 1331 | 1346 | 0.99x |
| transfer_txn | 747 | 1005 | 0.74x |
| join_audit_count | 9356 | 40933 | 0.23x |

Memory-backend vs sqlite-memory (full harness): aggregate 1.16x ahead; scans
0.59-0.67x; join 0.46x; point 0.38x; writes 0.25-0.30x.

## Per-statement overhead decomposition (committed 2c2319f)

Memory backend, prepared point select, ~2us/op total:
- session entry machinery: 0.07-0.09us
- close/commit-frame machinery: 0.12-0.15us
- **execute_statement interior (plan cache + executor construction + execution): ~85-90%**
- storage primitives previously proven ~0.13us total (frame push/commit,
  frozen capture, point get)

Consequence: the fixed-cost lever is inside statement planning/execution
machinery, NOT storage and NOT session bookkeeping. Next decomposition step
(when P8.1 resumes): split execute_statement into plan-cache-lookup vs
executor-construction vs execution-run using the same section-timing idiom.

## P8.1 first optimization round (in progress)

Decomposition refinement with scan-interior probes (memory backend, prepared
point select `WHERE pk = ?`):

- scan glue dominated: key encode **0.711us/op** — one third of the whole
  statement — storage get only 0.12-0.13us, row decode only 0.10us,
  predicate analysis ~0.26us.
- Root causes: per-component Vec allocation churn in the order-preserving key
  codec (MSVC allocator), string conversion in decimal mantissa encoding,
  hash-container overhead in predicate analysis.

Optimizations implemented (encoding bytes bit-identical — golden byte tests
and ordering property tests green):

1. Key codec writes into caller-provided buffers; row keys single-allocation
   (`encode_key_component_into` / `encode_composite_key_into`).
2. Integral-decimal fast path: arithmetic digit extraction on a stack buffer
   instead of `to_string` for scale-0 decimals (the ordinary integer NUMBER
   key case).
3. Predicate analysis containers linear-scan small vectors instead of
   HashMap/BTreeMap (zero-to-three column comparisons in practice).

Results (same machine, same probes, noisy +/-0.3us but consistent across
repeated runs):

| measurement | before | after |
|---|---:|---:|
| key encode section | 0.711us/op | 0.250us/op |
| point by pk bind wall | 2.32us/op | 1.66-1.82us/op |

Remaining decomposition (post-change): scan+decode 1.24us of which measured
interior 0.77us (analyze 0.27, key encode 0.25, get 0.15, decode 0.11) —
~0.47us unaccounted scan-setup glue (bounds construction, iterator,
visibility). Next levers, in expected-value order:

- structural fast path: repeated execution of the same prepared statement
  re-instantiates and re-analyzes the predicate tree every time
  (instantiate 0.12 + analyze 0.27us); a validated point-lookup plan shape
  could encode keys directly from bind values. Design constraints already
  ledgered under the bounded-simple fast-path note.
- canonical_key_value decimal conversion inside analyze.
- residual+projection 0.38us and close 0.29us.

## Metadata workload measurements

(none yet — will accumulate with P4/P5 introspection work)

## Goal 1 exit benchmark (2026-12-14)

Before `8421735`, after `c5cdaa6` + `2201fa1`, back to back on one Windows host (Intel Core 7 250U), 5,000 rows, one series each.
Run by the repository owner; no engine failures or checksum mismatches. Raw reports are in [goal1-bench/](goal1-bench/).
One series only and SQLite itself moved between the two runs, so treat deltas as indicative; this is not the paired evidence P8 requires.
The reports contain no `sqlite-memory` rows, so no in-memory SQLite comparison is recorded here.

| trixdb-memory workload | before ops/s | after ops/s | delta |
|---|---:|---:|---:|
| bulk_insert | 253,852 | 296,224 | +16.7% |
| point_select | 468,746 | 504,007 | +7.5% |
| range_scan_100_rows | 26,168 | 34,625 | +32.3% |
| index_branch_scan | 22,841 | 28,385 | +24.3% |
| aggregate_group_by | 1,531 | 1,543 | +0.8% |
| transfer_txn_2_updates_1_insert | 68,968 | 84,525 | +22.6% |
| join_audit_count | 21,475 | 22,543 | +5.0% |

| trixdb-file workload | before ops/s | after ops/s | delta |
|---|---:|---:|---:|
| bulk_insert | 39,290 | 43,018 | +9.5% |
| point_select | 458,863 | 634,820 | +38.3% |
| range_scan_100_rows | 22,568 | 30,116 | +33.4% |
| index_branch_scan | 20,605 | 20,210 | -1.9% |
| aggregate_group_by | 1,112 | 1,160 | +4.3% |
| transfer_txn_2_updates_1_insert | 815 | 728 | -10.7% |
| join_audit_count | 17,454 | 17,521 | +0.4% |

| trixdb-file-volatile workload | before ops/s | after ops/s | delta |
|---|---:|---:|---:|
| bulk_insert | 58,291 | 30,290 | -48.0% |
| point_select | 430,496 | 510,334 | +18.5% |
| range_scan_100_rows | 22,707 | 22,586 | -0.5% |
| index_branch_scan | 16,674 | 22,519 | +35.1% |
| aggregate_group_by | 1,096 | 1,117 | +1.9% |
| transfer_txn_2_updates_1_insert | 4,587 | 3,834 | -16.4% |
| join_audit_count | 16,019 | 14,420 | -10.0% |

| sqlite-file workload | before ops/s | after ops/s | delta |
|---|---:|---:|---:|
| bulk_insert | 155,689 | 304,212 | +95.4% |
| point_select | 432,554 | 369,256 | -14.6% |
| range_scan_100_rows | 48,603 | 42,994 | -11.5% |
| index_branch_scan | 35,332 | 29,078 | -17.7% |
| aggregate_group_by | 1,441 | 1,270 | -11.8% |
| transfer_txn_2_updates_1_insert | 8,698 | 6,444 | -25.9% |
| join_audit_count | 79,156 | 71,702 | -9.4% |

## Goal 3 optimization pass (branch goal3-optimize, 2026-12-14)

Work stopped on request after the mapped problems; the architecture ceiling
was not reached and is not claimed.

Raw reports: [baseline](goal1-bench/goal3-baseline.md) at `d621887`,
[final](goal1-bench/goal3-final.md) at `ae0880e`. Both are full runs with min,
p50, p95 and p99. The baseline was taken on a quiet machine; the final run was
on a shared one, and SQLite's own timings moved between them, so small changes
in ratio are noise. Allocations and RSS were not measured.

### Before and after (p50 microseconds, ratio TrixDB / SQLite)

| workload | mem TrixDB | mem ratio | file TrixDB | file ratio |
|---|---|---|---|---|
| point_pk_prepared | 3.99 -> 3.32 | 4.88x -> 4.59x | 4.77 -> 4.10 | 1.57x -> 1.59x |
| point_pk_text | 3.92 -> 3.86 | 4.77x -> 4.85x | 4.75 -> 4.68 | 1.51x -> 1.57x |
| point_pk_literal_text | 29.35 -> 21.62 | 10.90x -> 8.10x | 30.45 -> 22.66 | 6.17x -> 4.78x |
| secondary_unique_lookup | 5.28 -> 5.20 | 4.62x -> 4.79x | 6.63 -> 6.52 | 1.98x -> 2.03x |
| secondary_multi_lookup | 23.99 -> 23.12 | 6.38x -> 6.42x | 25.00 -> 23.91 | 4.08x -> 4.14x |
| topk_range_filter | 9770.94 -> 72.85 | 617x -> 5.71x | 10182.56 -> 81.18 | 589x -> 5.30x |
| wide_projected_scan | 3917.10 -> 1871.90 | 9.40x -> 4.34x | 4538.20 -> 2381.50 | 10.63x -> 5.52x |
| join_selective_topk | 25824.90 -> 416.70 | 166x -> 3.82x | 27182.40 -> 529.20 | 212x -> 4.81x |
| join_10k_x_2k | 25099.20 -> 6342.90 | 8.17x -> 2.12x | 25722.70 -> 6857.60 | 8.72x -> 2.26x |
| report_leftjoin_groupby_having | 11713.20 -> 9189.40 | 3.64x -> 2.88x | 13606.30 -> 9896.70 | 4.07x -> 3.19x |
| exists_semijoin | failed -> 1850.80 | n/a -> 1.11x | failed -> 2493.60 | n/a -> 1.48x |
| window_row_number | 7518.90 -> 4979.60 | 1.23x -> 0.90x | 8070.10 -> 5451.00 | 1.27x -> 0.99x |
| window_top3_per_group | 7713.60 -> 5177.60 | 1.26x -> 0.93x | 8177.50 -> 5725.90 | 1.37x -> 1.03x |
| insert_single | 22.90 -> 16.88 | 3.05x -> 3.09x | 1392.50 -> 1239.68 | 1.61x -> 1.52x |
| insert_single_read_committed | 24.75 -> 23.09 | 3.03x -> 4.03x | 1790.32 -> 1183.80 | 1.82x -> 1.51x |
| insert_batch_1000 | 8.76 -> 8.01 | 5.63x -> 5.82x | 53.44 -> 43.78 | 7.30x -> 6.92x |
| update_nonindexed | 18.01 -> 19.13 | 3.64x -> 4.65x | 1155.29 -> 1541.07 | 1.45x -> 1.59x |
| update_indexed | 38.03 -> 22.69 | 4.99x -> 4.29x | 1441.12 -> 1216.24 | 1.74x -> 1.66x |
| delete_indexed_range | 405.75 -> 180.45 | 7.63x -> 3.14x | 3195.20 -> 5446.20 | 2.77x -> 1.20x |
| mixed_80_20_t1 | 7.47 -> 5.43 | 3.05x -> 3.68x | 644.41 -> 312.18 | 1.62x -> 1.44x |
| mixed_80_20_t4 | 6.66 -> 5.34 | 1.67x -> 1.97x | 582.01 -> 424.61 | 0.61x -> 0.76x |
| mixed_80_20_t8 | 6.79 -> 5.80 | 1.32x -> 1.79x | 223.48 -> 195.78 | 0.29x -> 0.38x |

File-backed write timings are dominated by fsync and swung by more than the
effect of any change here (SQLite's delete p50 went from 1155 to 4544 us).

The final run predates `c45629d`, which restored UTF-8 and boolean checks on
unread columns. That costs the wide scan about 13%: in four alternating quick
runs, mem p50 was 1744-2003 us without the checks and 1996-2359 us with them.
The other workloads were not re-measured.

### What changed

- In-scan predicate filtering; unread columns are skipped without building
  values (12-column row, 2 read: 243 -> 73 ns in a probe).
- ORDER BY satisfied by primary key or index order with early stop; bounded
  top-N sort.
- Unique-key lookup joins; pushdown of filters that cannot fail below joins.
- Equality-correlated EXISTS / NOT EXISTS / IN and uncorrelated IN / NOT IN as
  hash semi-joins; prepared statements can run subqueries.
- Plain queries and DML skip the DDL preprocessing passes (parse about 30 ->
  18 us in a probe).
- Transaction write buffer shared with read views instead of copied
  (in-transaction delete about 18 -> 3.7 us per row).
- In-memory tree removal no longer copies unshared nodes (delete commit about
  12 -> 4 us per row).

### Mapped and not fixed

- Generic planning costs about 14 of 16 us for a small non-unique lookup
  (bind about 7.5, optimize 0.7-1.9, lower 2.5-4, build 0.8-1.5). This is why
  secondary_multi_lookup did not move. No plan caching was added.
- Literal-text statements are still parsed and planned on every execution.
- Batched and single-row insert paths were not reworked.
- Point lookups remain about 4.6-4.9x in memory.
- Join and aggregate keys are still `Vec<Value>` with per-row allocation.
- Wide projected scans remain 4-5x; top-K and selective joins about 4-6x.

None of these has been shown to be architectural. The redb copy-on-write tree
and typed `Value` execution are plausible floors, but no profile here isolates
them.

### Rejected

- Running EXISTS as a semi-join from the first outer row: probing per row is
  cheaper when the correlated column is indexed and few rows are asked for, so
  the first 16 rows probe and the hash set is built afterwards.

### P8 item status

| item | status |
|---|---|
| P8.1 prepared overhead | partial: parse gating only; no unique-point cursor specialization; streaming of unbounded ORDER BY not separately verified |
| P8.2 borrowed decode | partial: column skipping and in-scan filtering; no borrowed cells and no width/type sweep |
| P8.3 file join instrumentation | not done |
| P8.4 streaming merge join | not done (lookup joins and ordered scans added instead) |
| P8.5 statistics and costing | not done |
| P8.6 J1-J4 acceptance | not done |
| P8.7 write programs | partial: write buffer and tree removal; insert batch unchanged |
| P8.8 writer concurrency | not done beyond the mixed workload |
| P8.9 readers and memory growth | not done |
| P8.10 commit tail | not done |
| P8.11 consumer gates | not done |
| P8.12 final comparison | partial: one paired run; no extra candidate implemented |
| P8.13 metadata workloads | not done |
| P8.14 feature cost | not done |

### After merging to master (2026-12-15)

The merge exposed a wrong-result bug: a view, derived table or `WITH` query
over a lookup join returned NULL for the joined table's columns (fixed in
`46f8e9b`). The full comparison was then rerun on an otherwise idle build
machine: [merged run](goal1-bench/goal3-merged.md), no result mismatches, CPU
performance limit 100% in all four samples taken during it. A second run of the
same build agreed closely on most ratios. In-memory `insert_batch_1000` was
7.0x and 7.2x against 5.6x at baseline, a possible regression that has not been
investigated.
