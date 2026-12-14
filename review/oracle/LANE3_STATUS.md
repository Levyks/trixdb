# Lane 3 (performance) status: stopped at a checkpoint

Branch `goal3-perf`, based on `c7201b3`. Committed locally, nothing pushed. `txn.rs`, `tnswire` and the
value/key codecs are unchanged (the new code calls the existing key encoder).

**Read the numbers as exploratory.** Other lanes were compiling on this machine for most runs, the same binary
varied by up to 2x, and each comparison is a single run. The FINISH §7 rules (7+ alternating pairs, a second
series, CI, p50/p95/p99, RSS, allocations) are **not** met for any item, so no P8 item is formally closed.

## Plan against result

| Item | State | Short version |
|---|---|---|
| P8.3 instrumentation | Done | Opt-in `join-profile` phase timers and a probe |
| P8.4 merge / hash / batched probes | Mostly done | Batched sorted sweep kept; merge join not adopted |
| P8.5 statistics and cost selection | Partial | `ANALYZE` plus indexed-vs-hash choice |
| P8.6 covering `COUNT(*)` | Mostly done | No inner base reads or decodes; acceptance matrix incomplete |
| P8.7 write throughput | Partial | Measured; two small fixes, no throughput gain shown |
| P8.8 concurrent writers | Measured | Hot keys starve; needs row locks (lane 1) |
| P8.9 retention | Partial | No avoidable retention seen; template forks not measured |
| P8.10 commit tails | Partial | fsync dominates; queue/wakeup/GC not separated |
| Final paired measurements | Not done | Binaries built, runs not started |

## What was done

### Join (P8.3–P8.6)

- **Where the time went** (file, 5,000 accounts, 500 audit rows, ~430–500 µs per query before changes): outer
  row pull, probe setup, redb range descent (~1.75 µs per probe) and per-row key decode.
- **Count from index keys.** A pure `COUNT(*)` indexed join now sorts each chunk's encoded keys and counts them
  in one forward sweep of the index. After skipping 4 unwanted entries per key it gives up and seeks the rest
  one by one. No inner base reads, no inner decodes, no joined rows.
- **Limits:** single join key leading a secondary index, not float, no residual, unpartitioned inner table.
  Primary-key joins and residual queries use the old path.
- **Statistics.** `ANALYZE TABLE` gathers row count and, per leading index/PK column, distinct count, nulls and
  16 most common values. Held in memory, advisory, dropped on `TRUNCATE`, ignored after churn of a fifth of the
  table (at least 50 rows).
- **Cost choice.** With statistics on both tables, a non-count join picks the hash join when probing is estimated
  at over 1.2x its cost and the build fits the memory budget. Without statistics the plan is unchanged.

Medians in µs, `a.branch = ?`, before / after:

| Accounts, audit rows | Memory | File |
|---|---|---|
| 5k, 0 | 488 / 340 | 433 / 292 |
| 5k, 500 | 478 / 375 | 553 / 684 (worse; noisy run, not repeated) |
| 5k, 5k | 775 / 462 | 722 / 732 (no change in this run) |
| 5k, 50k | 1880 / 505 | 4603 / 748 |
| 50k, 5k | 3322 / 3655 (noise) | not run |
| 1M, 5k | 62071 / 40711 | not run |

- **The target is missed.** JOIN.md asks for ≤30 µs in memory and ≤60 µs on file for the 500-row case. The best
  seen here was about 160–180 µs, and SQLite is around 10 µs.
- **128→129 keys:** no drop over 20% per key in one noisy run (memory 3.80→3.36 µs/key, file 3.64→4.23).
- **Merge join rejected as a default:** forced merge was 1100 vs 504 µs (file, 500 rows) and 7.9 ms vs 0.58 ms
  (5,000 rows), because it decodes every right-side row. The sweep gives the merge benefit for counts.
- **Hash join**, measured before the sweep: 2–3x faster than the indexed loop when all 5,000 outer rows join
  (4.3 vs 12.4 ms, file, 500 rows) and about 30x slower on one selective branch.

### Writes (P8.7–P8.10)

- **Commit batch borrowed instead of copied twice** in the redb apply path (`kv.rs`). No measurable change.
- **Bind lookup is O(1)** instead of linear per placeholder (`params.rs`). A 1,000-row `VALUES` insert is still
  about 2x slower than `execute_many`; the cause was not found.
- **Sorting index writes: rejected by inspection.** The write buffer is a `BTreeMap`, so one transaction's
  writes are already in key order. Group batches are concatenated sorted runs; sorting them was not measured.
- **Inserts:** about 17–20 µs per row in memory at large batches, not profiled. A file commit of one row is
  ~2.9 ms, of which ~2.8 ms is redb apply/fsync.
- **Writers, disjoint keys:** file throughput 132 → 307 → 731 txn/s at 1/4/16 writers (mean batch 7.7 at 16).
  A single idle writer is not delayed.
- **Writers, 10 hot keys:** optimistic conflicts. At 16 writers: ~13k retries for 4,800 transactions, p99 1.35 s,
  139 txn/s on file. Row locks in lane 1 are the fix.
- **Pinned reader:** memory backend 7 → 17 MiB over 20,000 commits, 11 MiB after release. File grew 1.5 → 17 MB
  and keeps the size after release.

### Extra, not in the plan

- Probes `crates/trixdb-sql/examples/join_lab.rs` and `write_lab.rs`.
- Tests `tests/suites/join_count_sweep.rs` (4), plus unit tests for cost and statistics.
- A `cost_hash_joins` plan counter.

## What is missing

**P8.4–P8.6**

- Final alternating-pair measurements on an idle machine.
- Re-timing the indexed/hash choice after the sweep and cost selection (only the chosen plan is tested).
- Residual joins are still slow (file, 1,024 keys: 18.6 ms vs 3.0 ms for the plain count).
- Sweep for primary-key and composite-key joins.
- From the J4 matrix: MySQL dialect, file reopen, concurrent DDL and open cursors, composite keys, partitions,
  prepared/streaming variants, a cancellation test for the sweep, allocation counts.
- Statistics: no equi-depth boundaries, no `EXPLAIN` diagnostics, no startup vs full-consumption costs, merge is
  not a candidate, constants were set by hand, skew checked by one test only.
- Statistics caveats: shared between a memory template and its forks; uncommitted writes count as churn; a
  retention partition drop does not invalidate them.
- `DBMS_STATS.GATHER_TABLE_STATS` is still a no-op: lane 2 can call `statistics::gather`.

**P8.7–P8.10**

- Per-row insert profiling; generated IDs; unchanged index keys being rewritten on `UPDATE`.
- Memory growth with template forks and large overlays.
- Separate queue, wakeup, sync and GC timings (the coordinator is in `txn.rs`).
- `txn.rs` clones each written key twice during validation. Left alone: editing it needs the coordinator's OK.

**Not started (outside this task or blocked):** P8.1, P8.2, P8.11–P8.14.

## Verification

- `trixdb-sql` with `test-support`: 55 + 534 + 107 passed, 1 ignored.
- `trixdb-storage` with `fault-injection`, `trixdb-core`, `trixdb-server-tns`: passed.
- `trixdb` facade: `--no-default-features` passed (before the last two small fixes). The run with `tns` and
  `tns-smol` was stopped while still compiling, so it has **no result**.
- Clippy, workspace with `test-support`, `tns`, `tns-smol`, `-D warnings`: clean.
- Not run: JDBC, ODP.NET and Python driver tests. Python `oracledb` is now installed system-wide; the two
  Python tests were started and stopped before finishing.
- **Flaky under load:** three `ddl_exit_matrix` `*_rejects_open_writer` tests and
  `concurrent_cancel_interrupts_insert_batch` failed twice while the machine was saturated and passed on a
  quieter one. They depend on 5 ms / 30 ms sleeps. Not checked against the untouched baseline.

## For the merge

- `master` (`b7b4e78`, exact NUMBER and temporal types) is **not** merged into this branch.
- Likely conflicts: `session/execute.rs`, `catalog.rs` (`CatalogState` has a new `statistics` field), `dml.rs`,
  `planner/*`, `executor/join.rs`, `params.rs`.
- If lane 1 changes key encodings, rerun `join_count_sweep`: the sweep and statistics rely on equal values
  encoding to equal bytes.
- Some `bench/src/bin` probes still use the async API (seen by reading; `bench` was not built).
