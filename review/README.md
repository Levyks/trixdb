# TrixDB engineering review

12 December 2026 · TrixDB `f29545a` · tnswire `c5aa1d6` · DbSaci / sybil `0929c8f` · Windows

**Keep the crate split. Fix data integrity before shipping or expanding the fast paths.** I would use this build for disposable experiments. I would not entrust it with the only copy of application data. A successful unique-index build can leave a permanent hole, ordinary Oracle numeric values can bypass a primary key, and two equivalent joins can disagree. All three passed through the current test suite undetected.

[Wire library design and migration](WIRE.md) · [Measurements and priorities](PERFORMANCE.md) · [Reproductions and raw observations](observations.txt) · [Timing samples](runs.csv)

## Recommended order of work

| Priority | Change | Exit test |
|---|---|---|
| 1 | Make numeric keys, comparisons and hashes consistent. Fix implicit join projections. | Equivalent SQL returns identical results with and without indexes or projection pruning. Equal values conflict correctly, including after reopen. |
| 2 | Couple catalog visibility, DDL and commit validation. Close the WAL error window. | Both DDL/DML commit orders and injected partial commit failures preserve a consistent database or require an explicit restart. |
| 3 | Stabilize the server contract and cursor lifecycle. | Commented queries work, two listeners stop independently, and the existing driver suites keep passing. |
| 4 | Reduce index mutations and shrink the unit of memory copy-on-write. | Verify all updated rows, guards and indexes. Measure 1, 4 and 16 clients with a refreshed reader and record single-session regressions. |
| 5 | Make bounded scans and prepared execution share one typed plan. | Early fetch stops unnecessary work and the 128-key join threshold disappears without changing results. |

## Where the design is working

The embedded API and the listener really share an engine. SQL runs directly over the AST. The backend traits isolate redb and memory, and SQL statements buffer mutations without holding a physical writer during client think time. There is real work here worth preserving, particularly the ordered merge semantics, conflict checking between members of a batch, partition handles pinned by read snapshots, recovery-before-cleanup ordering, and integration tests with real drivers. The separate benchmark workspace is the right dependency boundary.

The two design documents are useful intent. Some of their assumptions need revision. A key codec with no type tag requires exactly one representation per declared column. A bounded commit history cannot be discarded while an older transaction can still write. Global unique keys complicate cheap partition deletion. The implementation improved on the proposed 4,096-entry conflict ring by tracking the last writer, but now needs garbage collection. The pure storage and SQL crates can be used without the listener. The facade unconditionally pulls in TNS, TLS and their build dependencies. Make that dependency and its exports an optional `tns` feature.

## Release blockers reproduced on both backends

The [probe](review_cases.rs) runs these against memory and fresh redb, reopens the files for the persistence checks and exercises a real listener. [Captured output](observations.txt) includes every statement. The `+0` comparisons below are controls that force expression evaluation for the specific numeric examples. They are not workarounds for application code.

### 1. A NUMBER column has two incompatible physical key formats

After inserting integer `1` into `nums(id NUMBER PRIMARY KEY)`, `WHERE id=1.0` found nothing and `WHERE id+0=1.0` found the row. Inserting `1.0` then succeeded. Both rows survived reopen. Even without mixed literals, storing `7` in an indexed non-PK `NUMBER` column made `WHERE k=7` miss it.

* [values.rs, 113–149](../crates/trixdb-sql/src/values.rs#L113) can retain an integer inside a declared decimal. [key_codec.rs, 51–93](../crates/trixdb-storage/src/key_codec.rs#L51) encodes the runtime variant. [keyutil.rs, 124–161](../crates/trixdb-sql/src/keyutil.rs#L124) skips an index component according to the declared type. A small positive integer begins with 0x80 after its tag, which the decimal reader treats as a one-byte zero. It then extracts the wrong PK suffix.
* Introduce a single schema-directed key encoder for rows, indexes, guards, equality probes, ranges, backfill, join lookups and deletion. Preserve integer row values where useful. For NUMBER keys, normalize through one exact decimal domain. Make the property test compare different runtime representations valid in the **same** column, including in composite and descending keys.
* The owner confirmed there are no deployed databases. Change this format directly, create fresh fixtures from schema SQL and verify the new format on reopen. See [the implementation plan](../ROADMAP.md).

### 2. Adding an index changes the answer even without concurrency

For a stored `NUMBER(5,2)` value of `1.23`, `p=1.234` returned zero rows before index creation and one afterwards. `p<1.234` lost the row after indexing. A Float64 bind of 2^53 also missed INTEGER 2^53+1 where the engine's own promoted comparison matched.

[Predicate analysis](../crates/trixdb-sql/src/rowstore.rs#L134) treats successful assignment coercion as proof of exact comparison. [Bound generation](../crates/trixdb-sql/src/rowstore.rs#L263) rounds or narrows the search value. Both [simple](../crates/trixdb-sql/src/simple_plan.rs#L451) and [general](../crates/trixdb-sql/src/planner.rs#L1417) plans can drop the residual. Reinstating it removes false positives but cannot recover a row excluded by a too-tight scan.

Make access-path construction return the range **and** what it proved. Require exact, superset with residual, or no usable bound. Initially fall back to a scan for lossy or cross-domain conversions. Then prove directed rounding separately for each inequality. Apply the same rule to DML candidate scans, pruning and join restrictions. Differential-test forced scans versus every eligible access path across scales, signed values, extrema and bind types.

### 3. Concurrent DDL can publish an incomplete unique index

| Step | Session A | Session B |
|---|---|---|
| 1 | Create `t(id INTEGER PRIMARY KEY,k INTEGER)`, insert (1,10), commit | |
| 2 | Insert (2,20), leave open | |
| 3 | | `CREATE UNIQUE INDEX tk ON t(k)` succeeds |
| 4 | `k=10` returns nothing, `k+0=10` returns row 1. Commit succeeds | |
| 5 | | `k=20` misses row 2. Insert (3,20) and commit both succeed |
| Reopen | Index finds only row 3 for 20. Expression finds rows 2 and 3 | |

Two separate issues are visible. The reader consults a current catalog over a pre-index snapshot. The writer prepared its row under an old definition and never emitted the new index entry or guard. [Backfill](../crates/trixdb-sql/src/ddl.rs#L518) reads a snapshot and [OCC](../crates/trixdb-storage/src/txn.rs#L105) checks physical write keys. Neither validates this dependency. Invalidating cached plans cannot repair a transaction already holding writes.

For v1, fence index builds and destructive DDL against writers on the affected table. Drain or abort pre-existing writers, take the backfill snapshot **after** acquiring the fence, build and publish, then admit new writers. Validate the table epoch of staged writes at commit, including within a group. Cover the reverse order too, where DML commits after the backfill snapshot but before DDL commits. A one-way check on DML alone misses that case. Pin an immutable catalog version compatible with each read snapshot or explicitly force restart on incompatible DDL. Keep mutable partition membership semantics explicit.

[Catalog reload](../crates/trixdb-sql/src/catalog.rs#L237) replaces four independently locked maps and increments the generation afterwards. Concurrent reloads can publish out of order. Publish one immutable state with its storage sequence, reject stale publications, and avoid reloading all tables on ordinary [rollback](../crates/trixdb-sql/src/session.rs#L758). Exercise DROP, TRUNCATE, partition expiration and index-ID reuse with barriers in both commit orders. I identified these additional risks by inspection. They still need concurrency tests.

### 4. Projection pruning removes implicit join keys

Given one row per table with a shared `k=1`, both `SELECT x,y FROM lft JOIN rgt USING(k)` and the NATURAL form returned nothing. Explicit `ON lft.k=rgt.k` returned (10,11). [The visitor](../crates/trixdb-sql/src/planner.rs#L1088) sees expression references, while [the binder](../crates/trixdb-sql/src/planner.rs#L706) synthesizes the equality later. Projected decoding substitutes NULL for the missing inputs.

Disable pruning on these forms immediately. Derive required column slots from bound expressions including implicit keys, predicates, residuals, grouping, ordering and hidden columns. In tests, make reads of omitted slots fail loudly. A real SQL NULL is a poor sentinel for a planner bug.

### 5. Equal floating-point zeros hash differently

Two BINARY_DOUBLE rows bound as −0.0 and +0.0 produced two groups and two self-join matches. The engine compares them equal, so the results should be one group and four matches. [canonical_numeric_hash](../crates/trixdb-sql/src/executor.rs#L917) preserves the sign bit while [the key codec](../crates/trixdb-storage/src/key_codec.rs#L449) folds zero. Normalize zeros before hashing. Test the invariant that equal values have equal hashes. Separately define NaN ordering and equality consistently. [cmp_sql](../crates/trixdb-core/src/types.rs#L58) currently returns Greater for NaN versus itself, which is unsuitable as a total sort order.

## Oracle behavior to resolve

| Observed behavior | Action |
|---|---|
| Explicit NULL in a column with ordinary DEFAULT 42 stored 42. [Insert preparation](../crates/trixdb-sql/src/dml.rs#L229) checks for NULL after constructing the row. | Track supplied columns separately. Only apply ordinary defaults to omitted values or DEFAULT. [Oracle distinguishes DEFAULT ON NULL](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/CREATE-TABLE.html). |
| A composite UNIQUE accepted (1,NULL) twice. [Guards](../crates/trixdb-sql/src/rowstore.rs#L923) and [backfill](../crates/trixdb-sql/src/ddl.rs#L531) exempt any NULL. | Exempt all-NULL keys, agree on partially NULL keys across insertion, backfill and recovery. [Oracle composite uniqueness](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/constraint.html) |
| Two result rows got the same NEXTVAL. Two references in one row got different values. | Replace [lexical substitution](../crates/trixdb-sql/src/session.rs#L790) with a bound expression and a per-row sequence-value cache. Keep allocation outside user rollback. [Oracle sequence rules](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/Sequence-Pseudocolumns.html) |
| A second SELECT saw 10 after another session committed 42. After ending the transaction it saw 42. | Transaction snapshots fit the supplied storage design. [Oracle's default read committed](https://docs.oracle.com/en/database/oracle/oracle-database/19/cncpt/data-concurrency-and-consistency.html) uses statement snapshots. Name the current isolation level, expose a deliberate choice and reject unsupported SET TRANSACTION clauses. Refreshing just the snapshot without handling buffered writes and concurrent DML is insufficient. |

## Storage and maintainability findings from code inspection

* **WAL error window.** [RedbKv::snapshot](../crates/trixdb-storage/src/kv.rs#L941) checks `wal_in_doubt` before waiting for the consistency lock. A reader can pass that check, wait behind a multi-file commit that fails after a partial apply, then obtain a mixed snapshot. Check under the lock for every guarded operation. [The post-WAL failure path](../crates/trixdb-storage/src/kv.rs#L1024) returns an ordinary storage error even though reopen will roll forward the durable record. Expose an explicit unknown commit outcome and prevent blind retry. Test with injected I/O failures, paused readers and process termination at each durability boundary. I did not perform power-loss tests.
* **Retention is linear in expired rows.** [The janitor](../crates/trixdb-sql/src/session.rs#L230) scans and decodes every row to release global guards before unlink. It does this even without global guards. With user PKs, [partitioned writes](../crates/trixdb-sql/src/rowstore.rs#L889) touch metadata and the data file, taking the durable multi-file path even in relaxed mode. Avoid scans for guard-free tables. For global keys, store owning partition and generation in each guard, make retirement atomic, and reclaim obsolete guards in bounded batches with compare-before-delete. Alternatively offer local uniqueness only when the partition key participates. Those are different SQL contracts. Fence writers during retirement. Monitor cleanup debt. The [janitor starts](../crates/trixdb-sql/src/session.rs#L135) only inside an active Tokio runtime.
* **Snapshot and OCC costs grow with history.** [Redb snapshots](../crates/trixdb-storage/src/kv.rs#L941) open reads on every active file before pruning. [committed_writers](../crates/trixdb-storage/src/txn.rs#L85) retains keys even after deletion or retention. Track the oldest live writer-capable snapshot through queued validation and prune safely. A fixed-length history without invalidating older transactions is unsafe. [Storage::begin](../crates/trixdb-storage/src/txn.rs#L358) can also observe physically applied data before the sequence increment, leading to conservative false conflicts. Make publication and sequence capture one synchronized operation.
* **Statement cleanup.** [Failed statements](../crates/trixdb-sql/src/session.rs#L468) roll back to an internal named savepoint. [Rollback keeps its target](../crates/trixdb-storage/src/txn.rs#L555), so repeated failures grow the stack until transaction end. Separate anonymous statement undo scopes from user savepoints and pop on both outcomes. Avoid the scope entirely for proven read-only plans. Avoid exposing mutable transaction internals and raw physical write APIs as routine facade operations.
* **Complexity.** [Unique-index backfill](../crates/trixdb-sql/src/ddl.rs#L528) searches a growing vector and even saves copies for non-unique indexes. [DISTINCT](../crates/trixdb-sql/src/executor.rs#L351) similarly scans prior rows. Use canonical key sets or hash buckets with collision rechecks once equality is fixed. No unbounded materialization should be hidden behind a cursor API.
* **Code structure.** Module boundaries are legible. The main maintenance risk is duplicated semantic decisions across AST visitors, simple plans, generic plans, DML, key encoding and hashing. Bind once into typed slots, derive projections and access proofs there, then specialize physical execution. Keep one implementation of constraints and mutation deltas. Build a debug switch for generic plan, full decode, no lookup and forced scan. Re-run the same generated cases with each switch and compare rows, errors and post-commit state. Reuse the applicable SQL subset of DbSaci's corpus as an external compatibility ledger.

## Verification and scope

The unmodified workspace passed 181 tests. tnswire passed 44 unit tests, 5 integration tests and a doctest. DbSaci passed 67 library tests. I did not run its PostgreSQL/MariaDB container matrix or verify every Oracle feature. The review covers source and targeted experiments. Crash safety still needs fault injection. No production source was changed.

From the repository root on Windows, `python -B review/probes.py` stages copies under `target/`, runs the SQL/wire reproducer and the concurrency probe, and prints the output location. The reproducer prints observations, including deliberately incorrect results on this revision. Convert each observation into an assertion of the corrected behavior when fixing it. [Benchmark instructions](PERFORMANCE.md#reproducing-the-measurements) cover the other scripts.
