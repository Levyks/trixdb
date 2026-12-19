# Correlated projections and ranged lookup joins

Measured on Windows with the clean pinned tnswire 4ec411c2e53f840b3caa36dd949d8ea02e515e62. The JSON files retain source and harness diff hashes, host details, checksums and latency distributions. Baseline production was 21ee6a72 with the new benchmark shapes and tests. The candidate includes the implementation in this commit. Both runs used the system allocator, release build, seed 12345 and prepared statements. The host was not reserved exclusively, so latency is indicative. Checksums matched for both dialects.

| Shape | Oracle allocations/op | MySQL allocations/op | Oracle p50 | MySQL p50 |
| --- | --- | --- | --- | --- |
| Correlated expression | 710 → 550 | 1102 → 602 | 132.6 → 52.3 µs | 89.5 → 51.8 µs |
| Range join | 586 → 410 | 597 → 421 | 183.1 → 101.7 µs | 91.5 → 86.5 µs |

The Oracle baseline expression and join timings varied considerably across earlier runs. Allocation counts were stable. Direct subquery projection now accepts row-local arithmetic, including MySQL arithmetic calls, and borrows the outer row when possible. Other expressions and limited subqueries retain the general path. The lookup cache stores keys and rows in shared buffers, comparing full encoded keys on hash collisions.

The point and durable-write files are candidate-only observations. They are not paired speedup claims. The file backend uses its default durability. The write harness verifies affected rows and consumes responses; compare its checksum and errors alongside the timings.

Reproduce with the pinned sibling and `python -B review/roadmap/check.py bench 1800 run --locked --release --bin query_patterns -- --backend memory --mode prepared --dialect both --filter scalar_correlated_projection --iters 200 --warmup 30 --seed 12345 --out <new-path>`. For the join use `join_range_100` and 300 iterations. For point use `pk_point` and 500 iterations with 50 warmup. For durable writes use `--backend file --filter insert_commit --iters 100 --warmup 20`.

The locked workspace test suite passed in the clean paired checkout. Regressions cover direct versus general arithmetic, NULL and missing rows, multirow scalar errors, division by zero, prepared rebinding and uncommitted updates, repeated join keys and deliberate cache hash collisions.
