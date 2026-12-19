# Campaign 3 round 1: fixes for the baseline's leads (2026-12-18)

The same measurements as [the baseline](../baseline-2026-12-18/README.md), rerun after one round of fixes. The baseline
README explains every tool, file and caveat; this one lists what changed, what the numbers now say, and what is left.
Start with [`summary/`](summary/) and the comparison below.

## What changed

Engine commits since the baseline (`40f34c07`), each with its own regression tests:

| Commit | Change |
|---|---|
| `ac2310ef` | MySQL queries with an untyped parameter are planned once per set of bind types instead of on every execution. |
| `046dfe55` | `IN` lists on a one-column primary key read one point per key (new `Points` access path). |
| `3a32072d` | `LEFT JOIN` runs through the indexed nested loop, emitting unmatched rows with NULLs. |
| `2d76e8e7` | WHERE conjuncts on the preserved side of LEFT joins are pushed into its scan; a correlated MySQL subquery reaches its table through the correlated key; MySQL typed plans stay exact for value-dependent comparisons (two-digit years and the like); a trial bind no longer drops the binder's uncacheable mark; subquery reads count in the plan counters. |
| `54875cb3`, `1e900a57` | MERGE reads only the target rows its source keys select; ASCII sort keys for primary-level UCA collations come from the weight table; text assignment checks charset membership once per text. |
| `3a44faed` | The janitor's guard sweep seeks between guard ranges instead of copying the whole database every minute. |
| `fa6a8f88` | Oracle direct reads run the prepared plan unchanged when every bind already has its column's kind. |
| `bc5a310c` | Formatting and strict clippy. |
| `7a794d70` | Outer joins whose driving rows are a whole table hash again (found by this run; see Result). |

Harness commits: `f846cf3d` fixes the three layer-grid defects the baseline recorded, and `7dfd3333` folds text into the
pattern checksum without formatting it (the baseline's `lob_read_100k` was mostly harness).

## Result

Engine revision `7dfd3333` (clean) for everything in this directory except
`engines/sqlite_vs_trixdb-after-outer-join-fix.json`. That file was built from the same tree plus the change committed
as `7a794d70` (its manifest records the dirty tree and diff hash). It is there because this run's `engines/` caught a
regression: the indexed nested loop sent a reporting `LEFT JOIN` over whole tables through per-row probes, and it went
from 7.0 to 14.3 ms. `7a794d70` restores hashing for outer joins whose driving rows are a whole table, and the
after-fix run shows 6.9 ms.

Full tables: [`summary/vs-baseline-2026-12-18.md`](summary/vs-baseline-2026-12-18.md) (both backends, every pattern),
[`summary/patterns.md`](summary/patterns.md), [`summary/engines.md`](summary/engines.md),
[`summary/cpu-hotspots.md`](summary/cpu-hotspots.md), [`summary/alloc-sites.md`](summary/alloc-sites.md). The layer
grid runs clean: every point passes, against five harness failures in the baseline.

Prepared statements, memory backend, p50:

| Pattern | Baseline | Round 1 | Cause |
|---|---|---|---|
| 3-table LEFT JOIN for one customer | 43 ms (MySQL) / 71 ms (Oracle) | 37 / 46 us | outer indexed loop, filter on the preserved side |
| Correlated scalar subquery (MySQL) | 52 ms | 0.23 ms | correlated key reaches the scan |
| `IN` list of 10 keys | 2.3-2.4 ms | 21-26 us | point list access |
| Oracle MERGE upsert | 770 us | 19 us | keyed target read |
| MySQL primary-key read | 44 us | 4.7 us | plan cached per bind types |
| Oracle primary-key read | 6.2 us | 3.4 us | direct plan without per-execution typing |
| MySQL LOB write 100 KB | 375 us | 47 us | charset check once per text |
| MySQL `DISTINCT` / `GROUP BY` | 11.8 / 38.8 ms | 3.1 / 22.6 ms | ASCII collation keys |
| Prepared single-row commit | 12-19 us | 12 us | unchanged path; the baseline's slower prepared writes were the janitor (below) |

Against SQLite (`engines/`, after the fix): a prepared point read went from 6.6x to 3.8x SQLite's time in memory and
from 1.9x to 1.2x on durable files; whole-table joins, scans and aggregates are unchanged at 2-6x.

Noise: Oracle `count_star`, `scan_filter`, `group_by_status` and `top_n_sort` read 5-17% slower in this run's first
memory pass and equal to the baseline in its second; nothing this round touches full scans.

## The janitor finding

The baseline's "prepared writes slower than text" and "retained memory of prepared writes" were not about prepared
statements. Every minute the background janitor's guard sweep (`sweep_guard_debt`) materialized every key and value of
partition zero, from its cursor to the catalog, once per 1,024-key batch: the whole database, repeatedly, under one
read transaction. On the benchmark data that was about 1.4 GB of copying per pass, and the open transaction made the
commit coordinator keep conflict history, so commits slowed down and retained memory while it ran. Which patterns it
overlapped depended on timing. Guards exist only for partitioned tables, so on an ordinary database the sweep found
nothing. It now visits the guard key ranges only.

## Correctness findings, not fixed

- **CHAR key compared with a VARCHAR2 bind.** `SELECT ... FROM c WHERE code = ?` on a `CHAR(4)` key with the bind
  `'c3'`: the generic plan returns no row, as Oracle compares a VARCHAR2 bind unpadded; the compiled program fills the
  bind as a text literal, which compares blank-padded, and returns `'c3  '`. Recorded in
  `crates/trixdb-sql/tests/suites/oracle_direct_binds.rs`, which skips that combination.
- **CHAR target in MERGE.** `MERGE INTO labels t USING (SELECT 'ab' AS code FROM DUAL) s ON (t.code = s.code)` against a
  `CHAR(4)` key `'ab  '` does not match (Oracle's CHAR literal compares blank-padded and would), so the insert branch runs
  and fails the primary key.
- **MySQL load time.** Loading the same dataset takes about 21 s in MySQL and 2 s in Oracle, both in explicit
  transactions. Not profiled yet.

## Left for later rounds

The algorithmic leads of the baseline are closed. What remains is constant-factor work in the row pipeline, which
changes how values and rows are held rather than which plan runs:

- Grouping allocates about four times per input row (decoding a text column, evaluating the group expression, its key,
  and the aggregate input); a join plus grouping about nineteen (per-key probe setup in the indexed nested loop, a fresh
  row key per index entry).
- Statement overhead around 4–6 µs for a point read against SQLite's 0.6 µs, about a third of it in the heap.
- Scans decode every needed column of every row; `ORDER BY ... FETCH FIRST` keeps only the top rows but still reads the
  table.
