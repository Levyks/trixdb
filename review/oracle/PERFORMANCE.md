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
