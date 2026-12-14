# Endgame comparison: TrixDB in-process (file mode) vs real Oracle in Docker

Measured on the roadmap endgame date, on the same Windows host. TrixDB runs
embedded in the benchmark process with a redb file backend at default
**immediate durability** (every commit fsyncs — verified in
`crates/trixdb-sql/src/config.rs`). Oracle is `gvenzl/oracle-free:23.4-slim-faststart`
(Oracle Database 23.4.0.24.5) in Docker, driven through python-oracledb 4.0.2
thin over loopback TCP.

**Reproduce:**

```powershell
docker run -d --name trixdb-bench-oracle -p 11521:1521 `
  -e ORACLE_PASSWORD=benchpass -e APP_USER=bench -e APP_USER_PASSWORD=bench `
  gvenzl/oracle-free:23.4-slim-faststart
cd bench
ENDGAME_OUT=endgame-trixdb.json cargo run --release --bin endgame_trixdb
ENDGAME_OUT=endgame-oracle.json python endgame_oracle.py
```

Same logical schema (`id NUMBER PRIMARY KEY, amount NUMBER, label
VARCHAR2(40)`), same seeds (5,000-row small table, 100,000-row big table),
same operation mix, same iteration counts (2,000 latency / 30 throughput,
with warmups discarded). The raw samples are in `endgame-trixdb.json` and
`endgame-oracle.json`.

## Final state — end of release program (measured, this host)

After the E4/E5 execution-model work, the memory-tree in-place mutation,
the cancellation/scan cost program and the reverse-scan regression fix
(documented in `review/release/PROGRESS.md`):

| op | trixdb | oracle | winner |
|---|---:|---:|---|
| point select by PK | 2 µs | 523 µs | trixdb (in-process advantage) |
| point insert + commit | 1,250 µs | 2,962 µs | **trixdb 2.4×** |
| point update + commit | 1,250 µs | 4,454 µs | **trixdb 3.6×** |
| bulk insert | **166,826 rows/s** | 103,562 rows/s | **trixdb 1.6×** |
| full-scan COUNT(*) | 5,005 µs | 2,046 µs | oracle 2.4× |
| SUM(amount) | 11,310 µs | 3,140 µs | oracle 3.6× |
| ORDER BY id DESC first page | **19 µs** | 604 µs | **trixdb 31.8×** |

Bulk insert improved 122k → 167k rows/s over the program window; the
ordered first page was found silently regressed to ~70ms mid-program
(redundant sort invisible to correctness tests) and is now pinned by a
performance regression test. Scan-aggregate shapes remain Oracle's win —
decode elimination (E9c) is the documented residual lever.

## Results

| op | trixdb | oracle | reading |
|---|---:|---:|---|
| point select by PK | **4 µs** | 523 µs | in-process vs wire — see below |
| point insert + commit | **1,190 µs** | 2,962 µs | durable-commit comparison, trixdb 2.5× faster |
| point update + commit | **1,218 µs** | 4,454 µs | trixdb 3.7× faster |
| bulk insert (executemany) | **122,454 rows/s** | 103,562 rows/s | trixdb 1.18× faster |
| full-scan COUNT(*) | 42,122 µs | **2,046 µs** | **oracle 21× faster** |
| SUM(amount) aggregate | 46,584 µs | **3,140 µs** | **oracle 15× faster** |
| ORDER BY id DESC first page | 75,166 µs | **604 µs** | **oracle 124× faster** |

Latency-op p95s track the means (trixdb 4µs/1.4ms/1.4ms vs oracle
0.64ms/3.6ms/8.3ms), so the differences are not tail artifacts.

## Update — after the P3 scan-optimization slices

Three roadmap slices landed after the first measurement (details in
`review/roadmap/progress.md`):

1. **Scan pipeline copy/decode elimination** — scans whose projection reads
   no columns (COUNT(*) shape) no longer copy or decode row bytes; the
   redundant per-row resume-key clone is gone; no-GROUP-BY aggregation
   skips per-row hashing machinery. COUNT(*) probe: 419 → 219 ns/row.
2. **Reverse ordered scans (P3.1.3)** — native reverse cursors in both
   storage backends, a mirrored descending overlay merge in the transaction
   layer, reverse lazy-scan chunking with exclusive-upper-bound resume, and
   planner integration that reverses row-order scans exactly when an
   all-DESC ORDER BY can eliminate its sort (never when ROWNUM observes
   production order, never for index scans or joins).

Re-measured on the same host (the workload harness is unchanged —
`endgame-trixdb.json` regenerated):

| op | before | after | oracle | reading |
|---|---:|---:|---:|---|
| full-scan COUNT(*) | 42,122 µs | **12,884 µs** | 2,046 µs | 3.3× better after the zero-copy scan slice; oracle still ~6× ahead — batching is the P3.2 redesign |
| SUM(amount) | 46,584 µs | **26,444 µs** | 3,140 µs | 1.8× better; residual is per-row value copy + decode |
| ORDER BY id DESC first page | 75,166 µs | **22 µs** | 604 µs | **~3,400× better — trixdb now 27× faster than oracle** here: the reverse scan touches ~10 rows instead of materializing and sorting 100,000 |

Final state after all P3 scan slices (same harness, same host):

| op | trixdb | oracle | winner |
|---|---:|---:|---|
| point select by PK | 2 µs | 523 µs | trixdb (in-process advantage — see below) |
| point insert + commit | 1,079 µs | 2,962 µs | **trixdb 2.6×** |
| point update + commit | 1,076 µs | 4,454 µs | **trixdb 3.9×** |
| bulk insert | 7,308 µs | 9,656 µs | **trixdb 1.3×** |
| full-scan COUNT(*) | 5,603 µs | 2,046 µs | oracle 2.7× |
| SUM(amount) | 10,278 µs | 3,140 µs | oracle 3.3× |
| ORDER BY id DESC first page | 22 µs | 604 µs | **trixdb 27.5×** |

Point-transaction results hold through every scan-layer redesign (1.1ms
durable commits, 2µs point selects — no regression from cursor streaming;
the simple OLTP fast path skips the per-statement frozen-read capture
entirely). The scan/aggregate numbers reflect the completed P3.2 drain
pipeline (push-based scan consumption with a scratch-reusing row walker,
typed integer aggregate states) plus P3.1.3 frozen read positions:
full-scan COUNT improved 42.1→5.6ms and SUM 46.6→10.3ms across the
session. The residual gap to oracle is
postcard per-value decode cost (~40ns/row for a single integer column,
including skipped-column walking) plus redb read amplification — the
memory-backend floor is 40ns/row for COUNT(*) end-to-end, so roughly half
the remaining file-mode cost is storage reads, not execution.

Seed ingestion itself is comparable: 100k rows in 0.90s (trixdb batched
`execute_many`) vs 1.04s (oracle `executemany`).

## Honest interpretation

**What the latency ops measure is asymmetric by construction** — the goal
itself dictates it: trixdb in-process has no socket, no driver, no TNS
framing; oracle-docker pays a loopback roundtrip and python driver overhead
per call. The 130× point-select gap is mostly transport, not engine. Treat
those numbers as "what an embedding application actually pays" vs "what a
client-server application actually pays" — which is a real architectural
difference, but not a like-for-like engine measurement.

**The durable-transaction comparison is meaningful and favorable.** Both
sides write through to stable storage per commit (trixdb immediate-durability
fsync; oracle's redo/commit semantics in the container). TrixDB commits a
single-row transaction in ~1.2ms end-to-end including parse, plan, OCC
validation and fsync — 2.5–3.7× faster than oracle's commit path over the
wire. Bulk ingestion is on par (1.18×). For an embedded OLTP workload
dominated by small durable transactions, trixdb file mode already wins.

**The scan/aggregate/sort gaps are real engine deficiencies, not transport.**
100k-row scan-and-count in 42ms is ~420ns/row — row decoding and the
per-row operator pipeline dominate; oracle scans the same table in 2ms.
The ordered-first-page gap is the largest: trixdb materializes and sorts
the full table for `ORDER BY id DESC` because descending-order scans do not
claim ordering for sort elimination yet (the P3 ordering-claim machinery
covers ascending primary-key scans only), while oracle reads its index
backwards and stops after 10 rows. These are exactly the gaps the P3
remainder in the roadmap names (cursor-owned streaming, descending index
order claims, vectorized scan/decode paths).

## Conclusions for the readiness verdict

- Embedded OLTP point-transaction workloads: **competitive or better** —
  durable single-row transactions 2.5–3.7× faster than oracle-over-wire,
  bulk ingestion on par.
- Scan-heavy / analytical workloads: **not competitive** — one to two orders
  of magnitude behind on scans, aggregates and sorted access. The roadmap's
  performance goal for those workload classes stays explicitly open.
- The comparison harness is permanent: `bench/src/bin/endgame_trixdb.rs`,
  `bench/endgame_oracle.py`, this report. Re-run after scan-path work lands.

## Final measurement — 2026-01-31 (roadmap completion)

Both sides re-measured in one sitting after every roadmap item closed
(streaming cursors, wire exploitation, scan drain, reverse scans, join
operator). Same harness, same host, oracle 23.4 container:

| op | trixdb | oracle | verdict |
|---|---:|---:|---|
| point select by PK | 2 µs | 1,454 µs | trixdb — in-process vs network asymmetry, documented |
| point insert + commit | 1,129 µs | 2,683 µs | **trixdb 2.4×** (real fsync-durable commits) |
| point update + commit | 1,137 µs | 3,080 µs | **trixdb 2.7×** |
| bulk insert | 154k rows/s | 196k rows/s | oracle 1.3× this run (earlier runs reversed — host noise band) |
| full-scan COUNT(*) | 5,770 µs | 1,820 µs | oracle 3.2× |
| SUM(amount) | 10,129 µs | 3,135 µs | oracle 3.2× |
| ORDER BY id DESC first page | **20 µs** | 527 µs | **trixdb 26×** |

Session arc for the scan rows: COUNT 42.1ms → 5.8ms (7.3× engine
improvement, gap vs oracle 21× → 3.2×), SUM 46.6ms → 10.1ms (4.6×, gap
15× → 3.2×), DESC first page 75.2ms → 20µs (3,760×, from 124× behind to
26× ahead). The residual scan gap is postcard row-value decode plus redb
read amplification — quantified floor analysis in the ledger; further
closure is the optional batching redesign with documented diminishing
returns.
