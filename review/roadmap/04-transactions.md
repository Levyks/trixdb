# Transactions, recovery and catalog visibility

[Queue](../../ROADMAP.md) · [Review](../README.md) · [Format and guard layout](05-format.md)

## C1

`crates/trixdb-storage/src/kv.rs`, `txn.rs`, `trixdb-core/src/error.rs`, `trixdb-sql/src/session.rs` and adapter error mapping. Treat the WAL race as an inspection finding until a deterministic test demonstrates it. Test hooks must be per-instance, disabled in production and bounded by the external watchdog.

1. Move the decisive `ensure_not_in_doubt()?` **inside** the consistency read/write guard in `snapshot`, `apply_batch`, `ensure_partition`, `mark_partition_dropped` and `sync`. Keep an earlier check only as a fast reject. Audit all helpers that can observe or change partition state. On poison reject new work until close and reopen. Permit releasing handles without cleanup that could invalidate recovery. Old complete immutable snapshots may finish their already pinned reads. No new commits through them.
2. Keep single-file fast path and multi-file order. Resolve all handles, validate and encode final operations, durably commit intent to partition zero, apply other files in fixed order, commit final metadata and remove WAL record in the same metadata transaction, publish lifecycle, then allow visibility. Never downgrade multi-file stages under Eventual. Never remove a recovery-referenced file before replay. After a durable intent, an error cannot promise a rollback.
3. Add structured `DbError::CommitOutcomeUnknown { batch_id: Option<u64>, detail: String }` and `DbError::RecoveryRequired`. Use generic vendor internal error numbers with explicit safe text saying to reconcile before retry. No automatic retries. Distinguish errors *before* any possibly durable commit from errors *during* a storage commit where persistence cannot be ruled out, including WAL commit itself and single-file commit. Mark backend in doubt before dropping the lock on uncertain I/O. On known durable intent, retain the identifier and note recovery will roll forward. A disconnected reply after enqueue is also unknown to that caller. A failed send before admission is definitely not applied.
4. `CoordinatorState::process_batch` currently stringifies all errors into `DbError::Storage`. Preserve structured outcomes for every accepted member. Use a cloneable internal failure description or derive Clone where fields allow. A rejected conflict remains a conflict. On unknown outcome do not increment normal sequence or publish speculative catalog state. Poison the engine, prevent reuse or successful logoff and stop the janitor. Keep enough events to identify the batch without logging data or credentials.
5. Add per-backend fault points and a child-process crash harness to `tests/redb_kv.rs` or dedicated `recovery_matrix.rs`. Use a temporary directory outside any real store. Parent starts the same test binary with exact helper test and selected failpoint. Child commits a two-data-file batch plus metadata and signals by flushing a separate marker before forced process exit. Parent asserts the expected child exit, opens twice and validates every row, index, guard, catalog and lifecycle entry. Repeat with an injected returned error so the reader race is tested within one process.

| Stop point | State after reopen | Live result on returned error |
|---|---|---|
| Validation failed before committing WAL | Old only | Ordinary failure, backend usable |
| During uncertain WAL commit | All old or all new | Unknown, no new work |
| After durable intent / after each file | All new via replay | Unknown, recovery required |
| After final metadata transaction before acknowledgement | All new, no duplicate application | No acknowledged rollback |
| During replay on second file | Next reopen completes all new | Startup fails closed until recovery succeeds |
| Malformed WAL version/payload or missing required data | No guessing or cleanup | Explicit error, preserve evidence |

Race test schedule. A writer holds consistency exclusive. A reader reaches the pre-lock hook and signals it is ready. Writer fails after first data file, poisons then releases. Reader must return RecoveryRequired. Repeat with a waiting writer, sync and partition lifecycle operation. Use channels or barriers with timeouts, never timing sleeps. A process-exit test establishes process recovery only. Real power interruption requires separate hardware evidence.

## C2

### Capture snapshot, sequence and writer lease together

`Storage::begin` currently samples sequence on either side of snapshot. An already applied batch may be visible before the sequence increment. Use one per-storage publication gate. Keep one lock order across every path.

```text
SQL schema permit if required → storage publication gate → backend consistency
→ partition handles. Writer lease bookkeeping is last, never held while taking KV locks.

begin:
    publication.read
    reject poisoned or closing storage
    obtain snapshot and current_seq
    register a lease for current_seq before releasing read guard
    return Transaction { snapshot, seq, lease, ... }

coordinator:
    validate ordered requests against history + earlier accepted writes
    publication.write
    apply accepted writes via KV
    on success publish new sequence and update writer history
    complete any pending catalog publication (C3)
    release publication.write
    drop completed leases and schema permits, deliver results
```

Use `std::sync::RwLock` only for synchronous publication sections. No awaiting under these guards. File apply can block. Route synchronous begin and bulk work from async servers to bounded workers, measure queue/wait. If lock contention grows, shorten via a measured versioned protocol only after the barrier tests prove equivalence. Do not add a spin loop around disk I/O. Keep the existing group property of one sequence per accepted batch. Make direct raw writes inaccessible to normal engine users. Document custom storage as an advanced boundary requiring exclusive ownership by one coordinator.

### Bound conflict memory without losing protection

1. Add RAII `WriterLease` registered in `BTreeMap<u64, usize>` by snapshot sequence. Creation under publication read. Move the lease from Transaction into CommitRequest **before** releasing its snapshot. Keep it through queue, validation and publication/definitive rejection even if the receiver is dropped. Release on rollback, transaction drop, unsent request, conflict, error and successful completion. A read-only cursor with no route to commit only needs its snapshot. A session SELECT that can later UPDATE still needs a lease.
2. Keep `committed_writers: HashMap<(PartitionId, key), last_seq>`. Add a FIFO of `(seq, keys_written_at_seq)`. While head sequence ≤ oldest registered sequence, discard entries only if the map's current value still equals that sequence. With no leases, cutoff = current published sequence. Limit GC to 4096 key visits per pass and schedule continuation on idle and last-lease release. Never delete a newer overwrite. Never age entries out simply because of a fixed ring size. Track oldest writer age, queue bytes and high water. Optional future age limits must actively abort the old writer first.
3. Keep validation against earlier accepted **physical** writes in the same batch. Lock-only conflict keys validate and create no new version. Preserve exact conflict results when keys are moved into shared buffers. Keep send and validation failure paths distinct.
4. Bounded admission. When a caller drops a future before enqueue, release everything. Once accepted, coordinator owns all completion state, leases and publication actions independently of the caller's runtime. Shutdown closes admission, drains accepted work, joins, then releases handles. No caller retry on an ambiguous reply. Test runtime drop and channel closure. Eliminate cloned mutable context access from routine SQL using explicit read/write/scan/checkpoint methods.

**Tests**. Pause between physical apply and sequence update. New begin and F1 capture cannot return mixed cuts. Hold a transaction past 10,000 commits with deletes and recreation of its target. Its stale write must conflict, a disjoint one must still work. Drop queued request's reply and run GC. A later same-key write still invalidates the original queued writer when appropriate. Repeated overwrites, lock-only keys and all outcomes must return lease count to zero and history to bounded idle size. Check `storage_matrix`, `txn` and SQL concurrency on both backends.

## C3

### Reproduce both directions first

```sql
-- A
CREATE TABLE t(id INTEGER PRIMARY KEY,k INTEGER);
INSERT INTO t VALUES(1,10);
COMMIT;
INSERT INTO t VALUES(2,20);
-- B
CREATE UNIQUE INDEX tk ON t(k);
-- A
SELECT id FROM t WHERE k=10;
SELECT id FROM t WHERE k+0=10;
COMMIT;
```

Both reads must return row 1. If B won, A's stale commit fails with SerializationConflict, none of row 2 survives, retry in a fresh transaction succeeds once and duplicate k=20 fails. If A won, B builds over both rows, including guard for k=20. Pause B after snapshot before backfill and queue A's commit. A must wait until B publishes, then fail. Run reverse schedule by pausing A after commit admission. B must wait for A and then see it. Repeat with a preexisting duplicate such that B must fail atomically. Reopen and compare indexed and scanned rows and dictionary entries. Include a writer that starts from an old read and modifies only after DDL.

### One catalog cut and one admission gate

1. Replace independent map locks and generation in `catalog.rs` with one immutable `Arc<CatalogState>` behind a short publication cell. Include schema generation, publication sequence, tables, views, sequences and active partitions. Share immutable definitions via Arcs. Use a monotonically increasing **global** destructive schema generation for the first implementation. Accept conservative conflicts on unrelated DDL. Never decrement or reuse a generation on DROP/CREATE or TRUNCATE. Use partition generation for owner identity. Keep additive interval creation separate from destructive changes.
2. Store a single `Arc<tokio::sync::RwLock<()>>` in the engine for schema admission. It protects commit admission, DDL and membership changes. **Never hold it while waiting for a client to end a transaction.** Use C2 publication to clone catalog and get storage snapshot in one cut. Add `Storage::begin_with` with a short synchronous capture closure under publication read, returning `(Transaction, Arc<CatalogState>)` to SQL. No nested begin. Pin this state for planning, description, virtual tables, access paths and transaction reads. Reject stale cache keys and never mix old data with live index definitions. Remove catalog reload from rollback. Clear per-transaction DDL state on every terminal path.
3. DML commit gets owned shared admission only when ready to commit. Recheck captured destructive generation against the current state while holding admission. Reject stale writers, discard buffer and require fresh transaction. Move the permit into the commit envelope. DDL first finishes preceding work per D3, gets **exclusive** admission, then begins its fresh backfill snapshot. Stage all catalog/index changes and construct the next immutable state before enqueue. Validate private metadata and use same storage coordinator. Only a successful apply swaps the catalog pointer. Prevent stale publication with sequence and generation checks. Read-only transactions may finish on their pinned cut.
4. Storage stays SQL-independent. Implement an internal completion interface like the following. Use one internal commit path with an optional completion for schema publication. Keep the gate's **owner** separate from the object that publishes to prevent reentrant lock acquisition and reference cycles.

```rust
// Proposed storage-side trait. No async, allocation, I/O or user code in publish.
// The SQL implementation holds an owned permit, a publication cell and a
// prebuilt next state. A DML completion only holds a permit.
trait CommitCompletion: Send {
    fn publish(&mut self, sequence: u64);
}
// Envelope owns Option<Box<dyn CommitCompletion>> until result is fixed.
// Call publish under C2 publication.write once on success, before replies.
// Drop it without publishing on failure. Never reload from storage here.
```

Prebuild a uniquely owned next state and set its sequence once before sharing. If an impossible publication failure occurs after apply, poison and require reopen. Keep code internal to workspace, never accept application callbacks under locks. Ensure no new SQL begin bypasses this pairing. Never acquire schema admission from the coordinator. Nested helpers invoked under exclusive admission receive an internal permit reference and cannot reacquire it, including counter and partition allocation.
5. Route `rowstore::find_or_create_partition` through an exclusive short metadata operation on a miss. Recheck table identity and current bucket after acquiring. Concurrent losers use the committed winner. On genuine miss allocate monotonic ID, ensure physical file, commit bucket and partition metadata as a serialized independent operation, publish a new immutable membership list without invalidating unrelated writers. No user rows committed by this operation. Record the resolved bucket in the requesting transaction's local routing overlay. A preexisting row snapshot may lack that file. Read old rows only from the snapshot and merge its own buffered rows for newly routed partitions, treating a known post-snapshot partition as initially empty. Global guards plus OCC cover simultaneous writes. Table generation changes reject the stale request. Empty committed buckets after user rollback are permitted. Failed unpublished files are recoverable orphans. Preserve the existing eight-writer one-bucket test.
6. Catalog visibility decision. Pin old membership with the reader until transaction end, plus its local routing overlay. Retention hides a partition from new transactions after publication. Replace current `scan_partitions_visible` mixing live membership with old snapshots. Document the change from live namespace visibility. Update the open-reader test to require the exact old count and verify release after the last reference. Destructive retirement bumps the validation generation. Physical unlink happens after commit, cannot precede durable logical removal, and must wait for old handles. Failed unlink is cleanup debt. No ID reuse.
7. Independently committed sequence and hidden counter operations revalidate identity against current definitions under admission. Never mutate committed global catalog to represent uncommitted work. Remove ordinary cache mutator/reload call sites and update `Session::simple_plan_cached`, DML, views and virtual tables to use pinned state.

**Exit**. Repeat both schedules for unique/nonunique CREATE INDEX, DROP INDEX and re-create, table drop/re-create, truncate, retention, interval-create versus DROP and two DDLs. Pause after admission, after snapshot, before enqueue, after apply and before delivery. Cancel at each point, validate engine health and reopen. Assert no stale row, orphan index, leaked permit, out-of-order catalog or missed unique violation. Run F1 atomic image test and G0 full-state checks.

## C4

1. Retention under C3 exclusive admission computes retired identities from an explicit clock cutoff. In one logical commit remove live membership and bucket record and mark generation retired. Guard-free tables must require zero row decodes. Do not enumerate expired rows to delete global guards. With K3 owner-bearing guards, a read resolves liveness in its catalog cut. A guard owned by a retired generation is reclaimable. Writers can replace that guard in the same OCC-protected transaction. Old readers preserve old semantics. Conflicting stale writers abort.
2. Implement incremental sweeping by guard namespace with resumable key position and at most 1,024 guards inspected per transaction. Re-read owner in the cleanup snapshot, check same retired generation and delete only that version. Replacements after the read conflict via ordinary physical-key validation. Never delete the live replacement. Persist any required retirement evidence until safe to forget. Repeated sweeps are idempotent across reopen. Measure debt, age, bytes and number of rows decoded. Test an INSERT reusing the same unique value with a barrier after the sweeper reads and before it deletes.
3. Explicitly expose `IsolationLevel::Snapshot` through a session accessor and docs. Demonstrate repeatable reads, read-your-writes and same-key conflicts. Describe possible write skew. Reject unsupported isolation requests instead of acknowledging them. [Oracle READ COMMITTED](https://docs.oracle.com/en/database/oracle/oracle-database/19/cncpt/data-concurrency-and-consistency.html) differs. Defer true read committed to separate work requiring a new snapshot per statement, preservation of own overlay and per-key validation from each original write, DML rechecks and cursor snapshot lifetimes. Merely replacing `snapshot_seq` would admit lost updates.
4. Sweep 1/10/100/1000 active files under point and pruned reads. Count opened read handles and time at begin. Preserve eager snapshots until a replacement can pin the same logical cut across files. Lazy opening current redb reads after commits would break snapshot isolation. Optimize only with a versioned snapshot strategy or a separately proven single-statement pruned read under the publication gate.
