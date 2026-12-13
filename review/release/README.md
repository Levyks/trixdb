# TrixDB release review · 2026-12-13

**Hold production and public release.** A fully acknowledged commit can leave a unique index missing a row, admit a duplicate, and return different answers after restart depending on the access path. This is reproducible with ordinary sequential calls on two sessions. I also found an independent race with the same symptom, a torn template snapshot, and a cancelled batch whose first row can be committed.

Reviewed TrixDB `5435a02`, tnswire `bd024ce` and DbSaci / sybil `77a7d0d` on Windows. This review adds standalone diagnostics, timings and test instructions. Engine sources and the previous completion ledger are unchanged. See [performance and experiments](PERFORMANCE.md) and [reproduction instructions](REPRODUCE.md).

| Intended use | Decision today | Boundary |
|---|---|---|
| Private, disposable integration fixtures | Useful with restrictions | Finish migrations and seed, commit, quiesce, capture once, fork per test. Avoid cancelled batches and concurrent schema changes. Discard the child on errors. |
| Persistent or shared application database | Hold | Close A–D below, verify recovery and run the regression matrix on fresh builds. |
| Oracle-compatible listener | Local evaluation only | Also close E–G and verify real interrupt latency, bounded memory and client metadata. |
| Standalone crate or coordinated release with DbSaci | Hold | Fix H. Verify clean consumers in CI. |

The current roadmap status overstates completion. For example [P2](../roadmap/06-performance.md) explicitly requires removing materialization from the planner and replacing eager public result types. Both remain. Reopen the affected requirements with the reproductions below. No legacy format migration or API shims are needed for the stated first release.

## P0 · failures affecting stored state

### A. Failed DDL grants the next writer the DDL commit path

**Reproduced on RAM and redb, including file reopen.** See [run](probe.rs) and the last two sections of [probe output](probe.txt). Use the default Oracle profile with autocommit off. Execute in the order shown.

```sql
-- A
CREATE TABLE t(id INTEGER PRIMARY KEY, k INTEGER);
INSERT INTO t VALUES(1,10);
COMMIT;
CREATE TABLE t(id INTEGER);            -- expected TableAlreadyExists
INSERT INTO t VALUES(2,20);
-- B
CREATE UNIQUE INDEX uk ON t(k);
-- A
COMMIT;                                -- should reject stale writer
-- B
SELECT id FROM t WHERE k=20;           -- empty
SELECT id FROM t WHERE k+0=20;         -- 2
INSERT INTO t VALUES(3,20);            -- accepted
COMMIT;                                -- succeeds
```

After reopen, equality returns 3, the expression returns 2 and 3. The duplicate is physically committed. If A is rejected correctly, B can of course insert 3 because row 2 never committed. Assert consistency across plans and the final unique row count, not an unconditional error for row 3.

[session.rs](../../crates/trixdb-sql/src/session.rs#L1218) precommits earlier DML, takes exclusive admission and sets `catalog_dirty`. On ordinary non-autocommit failure [the error arm](../../crates/trixdb-sql/src/session.rs#L1343) undoes the frame, leaving the transaction and flag live after the guard is gone. [commit_txn_inner](../../crates/trixdb-sql/src/session.rs#L2206) trusts that flag as proof of exclusion and skips generation validation.

**Repair first.** Give DDL a private transaction after the implicit precommit. On failure or drop, discard it, including the pin, transaction scope, frame and generation state. Keep the successful precommit intact. Separate ordinary commit from DDL publication. Require the actual owned exclusive admission guard to publish DDL. No mutable session boolean should grant an exemption. Implement B's ownership rule for queued commits.

* Add an integration test in `crates/trixdb-sql/tests/` on both backends with the exact schedule. Require `SerializationConflict` on A, then fresh indexed and forced-base results both empty. Retry A from scratch, commit, reject a duplicate, compare both reads and reopen.
* Cover failed unique-index backfill, failed DDL after earlier DML, dropped DDL futures, no-op DDL, both autocommit settings and both orders of writer versus DDL. Check the generation changes exactly once per successful destructive publication.

### B. Transaction and template snapshots combine incompatible versions

**Reproduced with deterministic timing, without failed SQL.** [split_snapshot](probe.rs) wraps the real in-memory KV. It pauses threads at two boundaries and forwards the actual data unchanged. See [first 12 lines](probe.txt).

1. A starts a snapshot and takes the old catalog pin. Pause inside `kv.snapshot()`. B creates and publishes a unique index. A resumes, inserts a row and commits. The indexed query misses the row and a scan finds it. A was validated against a newer generation than the definitions it used.
2. Pause B after physical application of `CREATE TABLE late` and before catalog publication. Capture `memory_template_cut()`. A normal child reports `TableNotFound`. Reloading the catalog from that very same image finds the empty table. This contradicts the [facade contract](../../crates/trixdb/src/lib.rs#L30).

[Storage::begin_with](../../crates/trixdb-storage/src/txn.rs#L778) releases the read lock before registering the writer lease and acquiring the physical snapshot. [Session::ensure_txn](../../crates/trixdb-sql/src/session.rs#L965) reads the destructive generation later still. [Coordinator apply](../../crates/trixdb-storage/src/txn.rs#L360) happens before it takes the publication write lock. Merely moving the generation load cannot fix both schedules. The separate lease registration also contradicts the GC invariant in the comment.

**Implement one consistent publication protocol.** Start with a simple correctness reference. Use one synchronization gate to exclude captures from the beginning of physical application through catalog publication, generation bump and sequence publication. Capture the KV snapshot, catalog pin, generation and sequence under the same gate. Register the lease before releasing it. For template capture bind the memory image and pin together. Use a distinct lease registry lock with a single documented order, or one exclusive guard with a helper that mutates the already locked registry. Avoid read-to-write upgrades and recursive locking from lease destruction on errors. Never hold a synchronous guard across an await. Cover inline and queued backends and additive metadata commits. Keep the gate local to physical apply and publication, outside queue waits.

Holding a gate through durable I/O can stall readers. Measure reader p95 under writes. If needed, replace that reference design with versioned immutable published state or a validated retry protocol. Require observational equivalence to the reference, including error exits and GC.

* Move the barrier schedules into regression tests using bounded channels. Launch the competing operation on another thread and release the pause before waiting for both results. The current diagnostic intentionally waits for the broken interleaving and may time out after a repair.
* Accept either a complete old snapshot with stale-write rejection, or a complete new snapshot with all index entries. Compare a template child's entire schema, row data and indexes to a fresh decode of its image.
* Also fence [interval partition metadata](../../crates/trixdb-sql/src/rowstore.rs#L494) against drop/recreate and retention. Race creation against table replacement, assert no stale partition gets attached and no lost index entries. This is an inspection risk, separate from the two reproduced schedules.

**Closely related release risk by inspection.** [DDL and DML admission](../../crates/trixdb-sql/src/session.rs#L2241) currently lives on the caller's future. [CommitRequest](../../crates/trixdb-storage/src/txn.rs#L1163) takes the writer lease, but the caller can be dropped after enqueue and release schema admission before publication. Move owned read/write permits with the request until apply, completion or terminal failure. After successful send, loss of a reply is an unknown outcome. [The current mapping](../../crates/trixdb-storage/src/txn.rs#L1177) returns an ordinary storage error, bypassing the session's unknown-outcome invalidation. Keep an in-flight state in the session across cancellation, settle it before reuse or invalidate. Inject cancellation before send, after acceptance, after apply and before reply. Race DDL at each point. Verify recovery and exactly one terminal outcome. Do not automatically replay an ambiguous commit.

### C. Dropping execute_many leaks a partial batch and changes autocommit

**Reproduced on redb.** [cancelled_batch](probe.rs) creates an interval table and commits one January row. A MySQL-profile session batches another January row and the first February row. The second row needs an asynchronous metadata commit. Poll once to `Pending`, drop the future, inspect the session and issue `COMMIT`. [Observed](probe.txt) autocommit is now false and a different session reads IDs 1 and 2. Only ID 1 should exist.

[execute_many](../../crates/trixdb-sql/src/session.rs#L1640) stores the outer undo token and saved autocommit on the future, clears the session's pending frame and mutates configuration across an await. [repair_pending_statement](../../crates/trixdb-sql/src/session.rs#L1712) only knows about the inner frame.

* Pass an execution mode that suppresses inner commits. Keep configuration immutable. Store an outer batch scope separately from the active inner frame. On drop synchronously undo inner then outer, or guarantee that repair happens before any subsequent operation including commit and savepoint. Poison on failed undo. Preserve earlier explicit-transaction work. Once final commit is submitted apply B's outcome rules.
* Test cancellation at every suspension boundary in rows 0, 1 and last, with preexisting writes and both autocommit settings. Check current session, observer, commit, rollback and reopen. Use a test hook to force a pending state. Metadata allocation may persist independently, partial user rows may not.

## P1 · incorrect SQL and public contracts

### D. Silent numeric changes can alter keys and equality

**Reproduced.** The [support matrix](../roadmap/support-matrix.md) promises rejection of lossy integer and out-of-domain decimal input. [Probe output](probe.txt) demonstrates three boundary behaviors.

* A Float64 bind equal to 2^63 inserted into an INTEGER primary key succeeds as 9223372036854775807. [values.rs](../../crates/trixdb-sql/src/values.rs#L102) uses an inclusive comparison to `i64::MAX as f64`, which rounds up to 2^63. The cast then saturates. Use `v.is_finite() && v.fract() == 0.0 && (-9223372036854775808.0..9223372036854775808.0).contains(&v)`. Test both endpoints and adjacent representable floats in assignment, predicates and index bounds.
* `SELECT 1 FROM dual WHERE 1.00000000000000000000000000001 = 1` returns a row. Normal decimal parsing rounds here. Centralize exact parsing for [literals and implicit comparisons](../../crates/trixdb-sql/src/expr.rs#L671), string assignments, casts and wire conversions. Use `Decimal::from_str_exact` for plain input, normalize exponents with checked scale and significand arithmetic. Reject loss before precision checks. Test values one final nonzero digit out of range, trailing zeros, exponents, signed bounds and index/scan equivalence.
* A timestamp ending in `.1234567` comes back as `.123456`. The matrix specifies microseconds but leaves fractional conversion unclear. Choose explicit rejection of nonzero excess digits for this release and document it. Test negative epochs and TNS round trips too.

### E. Outer JOIN USING and prepared metadata

**Reproduced.** The full outer join in [extra](probe.rs) yields five columns instead of four, with the right-only ID missing from the first column. An unqualified `id` in a left join with `USING(id)` fails as ambiguous. [planner.rs](../../crates/trixdb-sql/src/planner.rs#L1221) explicitly defers this work. Implement a single common output slot using the preserved side or coalescing on FULL, with correct type, nullability and unqualified name resolution. Keep physical input slots for predicates. Test matched, unmatched, nullable, multi-key and chained joins, including star order and metadata. Until implemented, reject the unsupported shape before execution. See [Oracle SELECT, USING clause](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/SELECT.html).

`prepare("SELECT :1 AS p FROM dual")` describes VARCHAR. Executing with `Int64(1)` produces an INT64 cursor. [prepare](../../crates/trixdb-sql/src/session.rs#L1383) sets parameter types to `None` and runs physical planning with null binds against a fresh catalog pin. That planner can read join inputs during describe. [execute_prepared](../../crates/trixdb-sql/src/session.rs#L1520) checks the generation before acquiring a new transaction and only checks a lower bound on arity.

* Split logical binding and metadata derivation from executor construction. Describe under the actual transaction pin. Use an explicit unknown result type until typed binds are supplied, or require a type hint for indeterminate outputs. Never promise a descriptor that execution silently changes. Recheck against the acquired pin before effects and require exact logical slot count after normalization.
* Add a counting KV test requiring zero data reads for describe, including joins, and compare described columns with runtime columns for NULL, scalar and repeated binds. Include DDL between prepare and execute and a transaction pinned before DDL. Exercise via the drivers that use describe-only.
* Finish the [API decision](../roadmap/api.md). [execute](../../crates/trixdb-sql/src/session.rs#L988) remains eager, alongside `execute_streaming` and prepared execution. [The facade](../../crates/trixdb/src/lib.rs#L9) exports `ExecResult` and `QueryResult`. Make one lazy execution model with `query`, explicit bounded collection, and public result and cursor types. Move the simple point optimization behind a proof of bounded output. Keep generic streaming for unbounded shapes.

### F. A streaming cursor can still do work proportional to the entire input before fetch

**Measured on both backends.** In [cost.txt](cost.txt), opening a join with `FETCH FIRST 1 ROWS ONLY` decodes all 5,000 left rows before the first pull. After fetching one row the count is 5,001. [The join directive](../../crates/trixdb-sql/src/planner.rs#L1076) forces [outer materialization](../../crates/trixdb-sql/src/planner.rs#L2125) even for indexed lookup. [Deferred sequence projection](../../crates/trixdb-sql/src/session.rs#L1793) explicitly collects its input. A lazy driver fetch does not bound these allocations.

* Feed the join an executor, group only a bounded chunk, stream right fanout and stop when downstream stops. Budget the actual retained bytes. Charge blocking sort, hash and aggregate separately. Stream sequence projection with defined allocation order or make the exception explicitly budgeted. Require zero outer decodes at open on a plain indexed inner join, bounded work to first result on a fixture with a first-row match, and flat peak memory at 5k, 50k and 500k rows.
* [QueryCursor::fetch](../../crates/trixdb-sql/src/prepared.rs#L263) estimates logical value bytes and preserves one pending row. On EOF it leaves the executor in the cursor. Release the snapshot, buffers and cancel registration on known EOF, terminal error, explicit close and drop. Test retained exhausted cursors with a drop counter. Enforce an absolute row limit separately from the soft batch budget.

### G. Client break reaches the driver too late to save the work

**Measured using python-oracledb thin 4.0.2 and a loopback listener.** [Raw trace](cancel.txt) and [client](cancel.py). A CPU-bound count took 839 ms. Cancellation was sent at 55–64 ms and the error arrived at 834–842 ms. A later fetch spanning most of a filtered cross join took 982 ms uncancelled and 929–940 ms with cancellation at 50–65 ms. Reuse succeeded each time. This demonstrates slow interruption for these shapes. It does not establish the exact amount of server work or native OCI behavior.

[tnswire race_break_inner](../../../tnswire/src/server.rs#L2321) polls the backend future and socket on the same task. The adapter's [next_batch](../../crates/trixdb-server-tns/src/session.rs#L66) performs synchronous CPU work inline. Polling a flag every 256 rows helps only once another task can set it. Run the socket reader independently with bounded buffering and statement-specific cancellation, or run long backend work on a bounded worker pool. Ensure cancellation never crosses into the next cursor. Use a server-side counter or barrier to confirm early termination. Test execute, later fetch, break after switching cursors, disconnect and reuse. Require substantial work reduction versus uncancelled control as well as a driver error.

[The adapter](../../crates/trixdb-server-tns/src/session.rs#L73) fetches with `usize::MAX` bytes and infers EOF from a short batch. [tnswire](../../../tnswire/src/server.rs#L799) applies the encoded cap afterward in chunks of 1–32 rows, allowing a chunk of overshoot. Carry explicit EOF plus a soft byte limit and retain the first excess encoded row. Test many narrow rows followed by large rows, exact boundaries and a single valid oversized row. Limit absolute row and connection memory independently.

### H. Distribution and sibling consumers

**Reproduced packaging failure.** Local `cargo package -p trixdb --locked --offline --no-verify` fails before packaging because `trixdb-core` has no version requirement. [Workspace dependencies](../../Cargo.toml#L16) include a sibling path to `../tnswire`. A default embedded build avoids linking the listener, but resolving this workspace still needs that checkout. Add version requirements to all publishable dependencies. Verify a clean standalone consumer using released or locally staged registry packages, both with default features and with TNS. No publication was attempted.

**Source mismatch by inspection.** DbSaci's [CI](../../../sybil/.github/workflows/ci.yml#L11) and [Dockerfile](../../../sybil/Dockerfile#L18) pin `c5aa1d6102086cbd10c26dd2e6d51e96254cb9e0`. That revision lacks the `contract` API used by [backend.rs](../../../sybil/src/backend.rs#L1111) and [dbsaci.rs](../../../sybil/src/bin/dbsaci.rs#L578). Local unit and golden tests pass with the newer sibling. Make a verified revision reachable, pin that same revision in both consumers and test from empty checkouts. Check both backend corpus ledgers, container build, Linux CI and actual driver versions. Local tracking refs showed tnswire ahead by 17 and sybil by 7. Remote availability was not checked.

## Architecture and release order

Keep the current crate split. Storage and transaction mechanics are reusable, the default facade is embedded-only, and the shared catalog plus explicit dialect profiles give a second protocol a useful starting point. Keep MySQL wire work out of this release. The shared subset still has Oracle identifier policy, Oracle-flavored syntax and dictionary behavior. Resolve those through an explicit SQL dialect policy with cross-profile tests. A MySQL session profile alone cannot establish MySQL protocol or full SQL compatibility.

Keep framing, handshake, Oracle bind interpretation, Oracle type codecs, break handling and cursor lifecycle in tnswire. Move [SQLSTATE and backend-message inference](../../../tnswire/src/server.rs#L2485) into DbSaci. Preserve structured Oracle errors and batch row context in [the TrixDB adapter](../../crates/trixdb-server-tns/src/session.rs#L169). Accept a normalized bind layout at the SQL boundary to avoid [rendering dense SQL](../../crates/trixdb-server-tns/src/session.rs#L121) and scanning it again. Complete the reusable typed row writer after correctness. Keep SQL execution, catalog rules and database-specific error mapping outside the protocol crate.

1. Land failing regression tests for A–C, then fix A, B, C with separate reviewable changes. Recheck cancellation at every admission and commit boundary. Preserve default durability.
2. Close D and E, or reject unimplemented SQL explicitly. Enforce F and G with counters, memory limits and real clients. Settle the public API before packaging.
3. Resolve H. Run recovery with forced process termination, concurrent DDL/DML schedules, writer scaling, independent Windows and Linux builds, the driver matrix and both DbSaci corpora. Reconcile the README's [open items](../../README.md#open-risks) with actual evidence.
4. Rebaseline on the corrected engine. Apply [performance changes](PERFORMANCE.md) one at a time. A fast benchmark cannot waive a correctness gate.
