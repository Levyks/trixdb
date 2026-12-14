# Goal 3 — Performance Program vs. SQLite (`P8.1`–`P8.14`)

> **Prerequisite:** [GOAL_2_ORACLE.md](GOAL_2_ORACLE.md) complete.
> **Authoritative requirements:** [FINISH.md](../oracle/FINISH.md) §7 (`P8.1`–`P8.14`), `E7`–`E11`, `JOIN.md`, and `G0` statistical controls.

## Focus Areas (Built on Goal 1's Sync Core + `RowBuf` + `LogicalPlan` IR)
1. **Prepared statement fast path (`P8.1`):** Reuse compiled bound predicate/scan structures across executions; bounded unique-point cursor specialization with exact domain/invalidation proofs (targeting `<0.5 µs` in-memory prepared point select).
2. **Zero-copy / borrowed decode & projection (`P8.2`):** Extend Goal 1's `RowBuf` + projected decode across narrow, wide, text, binary, reverse, top-K, and partitioned scans.
3. **Crush the `join_audit_count` (0.23x) gap (`P8.3`–`P8.6`):**
   * Instrument file-backed indexed join loops.
   * Sorted Merge Join (`P8.4`) + Hash Join + Batched Sorted Multi-Probe reusing open `redb` table handles.
   * Covering index `COUNT(*)` skipping base-table lookups and row decoding entirely (`P8.6`).
   * Real statistics (`GATHER_TABLE_STATS`) + cost-calibrated join selection (`P8.5`).
4. **Write throughput & concurrency (`P8.7`–`P8.10`):**
   * Reusable batch scratch buffers; **sort secondary index writes before applying to `redb`** for CoW B-tree page locality.
   * Measure 1/4/16 writers, group commit fairness, memory retention/reclamation, and commit-tail breakdown.
5. **Metadata & dialect overhead (`P8.11`–`P8.14`):**
   * Benchmark IDE tree walks/introspection on lazy `sysrel` providers.
   * Verify zero unnecessary overhead on the common embedded path; run final paired SQLite comparisons (file `Immediate` vs SQLite `WAL FULL`, memory vs SQLite memory) and implement one final measured hotspot pass per backend.

## Exit Criteria
* All `P8.1`–`P8.14` closed with paired statistical evidence (min/median/max, 95% CI, p50/p95/p99, RSS, allocs) in [PERFORMANCE.md](../oracle/PERFORMANCE.md) and [ACCEPTANCE.md](../oracle/ACCEPTANCE.md).
* Zero correctness, durability, or bounded-memory regressions.
