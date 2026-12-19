# Campaign 3, round 3: allocations through the TNS listener and the engine

Round 3 measured whole requests through the Oracle listener as well as the
embedded engine, and removed allocations at every layer a request crosses:
the TNS wire library (`tnswire`), the TNS adapter, the engine's statement setup
and authorization, the executor, and the memory storage tree. Counts were the
steering signal, not timings: the host was in use during the round.

## How it was measured

- `bench/src/bin/wire_patterns.rs` serves an in-memory database over TNS (or
  MySQL) on a loopback port and drives it with oracle-rs (or mysql_async). It
  counts allocations per request across server and client. The `dhat-heap`
  build profiles the measured requests, and `bench/campaign3/wire_sites.py`
  splits the sites between server and client.
- `query_patterns` (from the baseline) measures the embedded patterns; its
  allocation counts here are directly comparable with round 2's.

## Files

- `wire/tns-allocs.txt`: allocations and bytes per TNS request, server and
  client together (counting allocator, release build).
- `wire/tns-server-sites.txt`: server allocations per request with their top
  sites (dhat build).
- `latency/patterns-memory.json`: every embedded pattern in both dialects. Its
  timings were taken on a busy host and are not a measurement.
- `summary-allocs-vs-round2.md`: allocations per execution, round 2 against
  round 3, for every embedded pattern.

## Results

TNS, server allocations per request:

| Request | Before round 3 | After |
|---|---:|---:|
| Prepared point read | 888 (with client) | 44 |
| 100-row range read | ~16 per row | about 160 total |
| Insert and commit | 876 (with client) | about 121 |
| Update and commit | | about 114 |
| Point read as literal SQL text | | about 74 |
| 1,000-row fetch (11 round trips) | | 262 total, about 24 per round trip |

Embedded, Oracle prepared statements, allocations per execution (round 2 → round 3):
point read 24 → 14; 100-row range 391 → 224; join with grouping over 10k
customers 341,561 → 12,422; DISTINCT 20,984 → 199; top-N sort 2,571 → 247;
correlated scalar subquery 2,760 → 1,654; insert and commit 108 → 77; update over
an index range 498 → 380; 100-row insert batch 7,789 → 5,476.
Across all 104 measured patterns, the median round 3 count is 0.84× round 2's.

## What changed

- **TNS wire.**
  - Payloads are parsed in place.
  - The parse that checks a frame is complete is reused for the execute.
  - NUMBER binds and integers are converted without temporaries.
  - Statement texts for re-execution are shared, and one cancel token serves
    a connection.
  - Result rows travel as a packed `RowBatch`: one buffer, no vector per value.
  - The backend receives the fetch's byte budget, so a fetch is one backend
    pull, not a ramp of seven.
- **TNS adapter.**
  - Per connection, it keeps what it derives from a statement text: the
    rendered SQL, routing analysis, bind shape and the column description.
  - It encodes values straight into the batch.
- **Engine.**
  - Typed handles are kept per session.
  - A query whose binds declare NUMBER or text keeps the direct point and
    index paths.
  - A repeated statement is authorized without rebuilding its rights:
    unchanged inputs reuse them, and a program they passed is not re-checked.
  - Result schemas are shared `Arc`s.
  - Statement setup reuses its diagnostics and runtime frame text.
- **Executor.**
  - Scans, ROWNUM operators and correlated subqueries share their schema and
    outer scope across plan opens.
  - The direct index-range path projects into vectors consumers give back.
  - Scans keep read-ahead rows as stored bytes and decode each into the
    consumer's row. Rows larger than the read-ahead are re-read instead of
    copied.
  - Projections assign their output in place (small values copied, large
    ones moved).
  - The index nested-loop join decodes probes in place, reuses its probe
    scans, groups and outer rows, and assigns joined rows.
  - Top-N reuses the rows it cuts.
  - `Value::clone_from` reuses text buffers.
- **Storage.**
  - In-memory range visits walk the tree on the stack.
  - Lock and conflict keys are shared `Arc<[u8]>`, so the lock table, lock
    log, commit validation and history hold one copy.
  - Released lock-table containers are reused.
- **Statements.**
  - An idle cancel flag is reused.
  - The PL/SQL block check doesn't copy the text.
  - Oracle's text and token rewrite passes return their input when nothing
    applies.
  - Literal normalization matches keywords without copying words.
  - Over TNS, bind-free statements are analysed by their literal shape, so a
    literal point read skips the parser.
- **tnswire** is clippy-clean.

MySQL wire work in this round was limited to buffering and in-place row
encoding. The listener is to be replaced by a TrixDB-owned `mysqlwire` crate,
measured against this TNS baseline.

## Verified

On 2026-12-19:
- every workspace test binary (100);
- clippy with `-D warnings` on the workspace, bench and FFI (with
  `native-allocator`);
- the wasm memory build;
- the FFI tests;
- tnswire's tests;
- the network suites: oracle-rs, smol, JDBC with ojdbc 11, read-only auth,
  both listeners, the listener matrix and strict vendor.

New regressions:
- declared NUMBER binds keep the direct path (`oracle_core`);
- re-executed statements follow DDL (`network_oracle_rs`);
- in-place MySQL encoding writes the owned bytes;
- `RowBatch` behaviour;
- a fetch makes one pull carrying its budget;
- `visit_range` matches `scan`;
- NUMBER decoding and the SQL rejection checks.

Not verified, or open:
- Over TNS, a `fetch_more` after an execute that already returned the whole
  result (exactly one full first batch), followed by re-running the cached
  statement, makes oracle-rs fail with "early eof". The pre-round baseline
  fails the same way. oracle-rs never surfaces the "more rows" flag, so it
  fetches past the end; drivers that read the flag may never take this path.
  Narrowed down: it needs bind values whose encoded length changes between
  runs (ranges 1-100, 151-250, 301-400 over a larger table). The client's
  third execute packet holds exactly the bytes its header declares. After
  answering it, the server reads its next TNS header from mid-stream bytes
  that look like NUMBER bind data (length 0xC2050102), and drops the
  connection. `TNSWIRE_WIRE_DUMP=1` shows the exchange. Whether oracle-rs or
  tnswire is out of step needs a capture against real Oracle.
- `c4_sweep::sweep_reclaims_across_reopen` is timing-sensitive under
  full-suite load too.
- `c4_sweep::manual_partition_drop_leaves_debt_that_sweep_reclaims` failed
  once under full-suite load and passed in six reruns: it is timing-sensitive.
- A NUMBER-declared bind compared with a VARCHAR2 column is refused at prepare
  time, where Oracle converts the column. This predates the round.
- TrixDB now requires tnswire at `trixdb-v2` past `6e1d006`; the CI pin needs
  updating when both are pushed.

## What remains, and why it is structural

- **Commits:** what remains is the work itself: the tree's copies of each
  key and value, the undo and history records, and per-commit containers.
- **INSERT ... VALUES:** builds literal expressions and four intermediate
  vectors per row. Bind cells could go straight to values.
- **Correlated subqueries:** re-open their compiled plan per outer row. Scans
  and ROWNUM now share their schema and the outer scope is shared, but the
  other operators still copy theirs, and Oracle completes the filled
  expressions again on each open.
- **Statements sent as literal text:** a simple statement is analysed and
  cached by its literal shape, both in the engine and on the TNS connection;
  a complex one is still parsed per distinct text.
- **Clients:** the oracle-rs client allocates more than the server on every
  pattern (1,344 per 100-row fetch).

## Where the floor is

A prepared point read over TNS makes 44 server allocations. Each is one
object a request needs in this design:
- the request packet and bind values;
- the response buffer;
- the typed cursor;
- the result row and its batch;
- the blocking-task spawn;
- the snapshot;
- the cancel claim.

No path allocates per row or per value, and no statement repeats work a
connection or session already did. Reducing further would mean pooling those
per-request objects one at a time, for about one allocation each.
