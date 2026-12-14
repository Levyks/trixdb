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

## Metadata workload measurements

(none yet — will accumulate with P4/P5 introspection work)
