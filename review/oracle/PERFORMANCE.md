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
