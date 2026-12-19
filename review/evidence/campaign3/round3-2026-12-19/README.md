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

TNS, server allocations per request (dhat, final tree; clients excluded):

| Request | Before round 3 | After |
|---|---:|---:|
| Prepared point read | 888 (with client) | 33 |
| Point read as literal SQL text | | 63 |
| 100-row range read | ~16 per row | 101 |
| 1,000-row range read (11 round trips) | | 204 |
| Insert and commit | 876 (with client) | 89 |
| Update and commit | | 86 |

The 1,000-row read costs about 11 allocations more per 100 rows than the
100-row read: one fetch round trip each, nothing per row.

Embedded, prepared statements, allocations per execution (round 2 → end of
round 3), Oracle then MySQL:

| Pattern | Oracle | MySQL |
|---|---:|---:|
| Point read | 24 → 9 | 38 → 9 |
| IN list of 10 keys | 287 → 80 | 413 → 359 |
| 100-row key range | 391 → 180 | 315 → 210 |
| Join and GROUP BY over 10k customers | 341,561 → 12,417 | 331,309 → 2,457 |
| DISTINCT | 20,984 → 194 | 20,684 → 197 |
| Top-N sort | 2,571 → 242 | 2,114 → 247 |
| Correlated scalar subquery | 2,760 → 1,109 | 2,435 → 1,561 |
| Insert and commit | 108 → 38 | 126 → 40 |
| 100 inserts in one transaction | 7,789 → 2,066 | 26,135 → 2,268 |
| Update over an index range | 498 → 294 | 528 → 318 |
| Upsert and commit | 231 → 175 | 105 → 47 |

All 104 measured patterns allocate less than in round 2; the median is 0.54×
round 2's.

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
- **Writes and commits.**
  - INSERT bind cells become input values without building an expression;
    supplied values move into the row, and the row buffers are kept from row
    to row.
  - The commit coordinator keeps its per-batch lists and the conflict-key
    lists of published requests and collected history.
  - The statement undo log is keyed by shared keys and its tables are reused
    by the next statement, and the statement's new keys reach the lock table
    without copies.
  - A read-committed statement keeps its snapshot when nothing was published
    since it was taken.
  - The memory tree stores a key and its value in one shared allocation.
  - A MySQL write forks the stored-function branch only when it may call a
    stored function. Forking it for every write copied the transaction's
    whole write buffer per statement, so a long transaction grew
    quadratically.
- **Binds and completion.**
  - Bind, outer and session slots fill in as literal nodes, and a key that is
    one bind is read as its value.
  - Oracle's runtime completion returns the expression as it is when no
    conversion applies, checked by a borrowed pass that mirrors it. Debug
    builds run the full completion beside it and assert that they agree.
  - A MySQL query planned by bind types reads the committed snapshot once the
    plan for those types is cached, as Oracle's point reads do.
- **Statements.**
  - The cancel flag of the last statement and the retry flag are reused.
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
- Fixed here: the listener's packet guard followed each packet's declared
  length. oracle-rs counts its fetch request two bytes short, and tnswire reads
  it to its real end, so the guard lost its place after such a fetch and
  closed the connection a few statements later ("early eof"). The guard now
  follows tnswire's rule. The pre-round tree had the same bug.
  `network_oracle_rs::oracle_rs_fetches_keep_the_packet_guard_in_step`
  covers it.
- `both_listeners` reopened its database right after an immediate listener
  stop, which can return while an engine worker still holds the file. It now
  shuts down with a grace period that waits for the workers.
- `c4_sweep::sweep_reclaims_across_reopen` failed once under the full
  workspace run, with a serialization conflict on the commit after an insert
  that created an interval partition. It passed eight targeted runs and four
  full integration runs, so the cause is not found: it is open.
- `c4_sweep::manual_partition_drop_leaves_debt_that_sweep_reclaims` failed
  once under full-suite load and passed in six reruns: it is timing-sensitive.
- TrixDB now requires tnswire at `trixdb-v2` past `6e1d006`; the CI pin needs
  updating when both are pushed.

## What remains, and why it is structural

- **Commits:** the memory tree stores each written pair in one allocation
  and the undo log keeps one shared key per written key; both are the data
  itself.
- **Expression rebuilds:** an expression is an arena of nodes. Any rewrite
  at execution time (a conversion that does apply, a MERGE's source
  expressions, a correlated subquery's filled predicates) builds each
  rewritten child as its own arena. MERGE spends most of its 175 there.
- **Correlated subqueries:** a single-aggregate subquery is folded on the
  direct path (Oracle 1,109 → 921, MySQL 1,561 → 1,032); other shapes still
  re-open their compiled plan per outer row.
- **Joins:** fixed after the tables above: join probe groups are chained,
  not bucketed, so the Oracle 10k-customer join is 2,693 (was 12,417).
- **MySQL statements planned by bind types:** binds compared with a column
  are now planned by type without width (IN list 359 → 90); a bind elsewhere
  still keys its plan by width.
- **MERGE:** source keys are evaluated directly (Oracle upsert 174 → 127).
- The figures above the tables predate these last four commits.
- **Statements sent as literal text:** a simple statement is analysed and
  cached by its literal shape, both in the engine and on the TNS connection;
  a complex one is still parsed per distinct text.
- **Clients:** the oracle-rs client allocates more than the server on every
  pattern (1,344 per 100-row fetch).

## Where the floor is

A prepared point read over TNS makes 33 server allocations, and an embedded
one 9. Each is one object a request needs in this design:
- the request packet and bind values;
- the response buffer;
- the typed cursor;
- the result row and its batch;
- the blocking-task spawn;
- the snapshot.

The cancel claim, the statement's cancel and retry flags, its undo tables and
the coordinator's lists are reused between requests.

No path allocates per row or per value, and no statement repeats work a
connection or session already did. Reducing further would mean pooling those
per-request objects one at a time, for about one allocation each.
