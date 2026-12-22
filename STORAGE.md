# Storage, recovery and migration

[Roadmap](ROADMAP.md#storage-and-recovery) · [Execution](ARCHITECTURE.md) · [Experiment policy](PERFORMANCE.md)

The memory tree and every persistent layout share the same logical contracts. Durability depends on the selected backend and policy. Record it in the open configuration, receipts and benchmark manifest. Never infer a safe retry from a transport error.

## Inspection and migration

Resolve these risks in the existing code before using the migration path on valuable data.

| Entry point | Risk to eliminate | Test that must fail on the unsafe path |
|---|---|---|
| [Single-file open](crates/trixdb-storage/src/single_file.rs) | Create-capable open and bootstrap can reach a pre-existing unmarked file | Present empty, truncated, valid empty redb, wrong layout, missing marker and foreign files. Opening an existing store must never initialize them |
| [Layout copy](crates/trixdb-storage/src/layout_migration.rs) and `migrate_database_layout` | Storage publishes before the engine loads the catalog. On a later failure `rollback_published_layout_destination` recursively removes the destination | Inject catalog failure, replace a path, create a racing destination and deny cleanup. No third-party entry may be removed. No unverified store may appear at the final path |
| [Spill](crates/trixdb-ir/src/spill.rs) and [executor](crates/trixdb-executor/src/spill.rs) | Temp data must be private, bounded and owned even under a permissive parent | Check file and directory access, link substitution, stale cleanup, cancellation, quota and disk failure |

### Open and format contract

Separate create-new from open-existing at the storage boundary. Detect the root once under ownership, distinguish absent from empty or corrupt and refuse mixed or ambiguous shapes. Validate the existing layout marker before entering a mutating recovery path. An explicit requested layout must agree with recorded layout. Never fall through from an unsuccessful open to another format.

Document a byte-level manifest for each format. Include magic, version, required and optional feature bits, layout ID, codec and collation revisions, partition lifecycle and catalog provenance. Decode lengths with checked arithmetic before allocation. Reject unknown required tags, duplicate mandatory fields, impossible IDs and incompatible features. Preserve explicitly skippable metadata on round trip. Do not invent a creation dialect for an old definition. Require an explicit conversion decision where behavior cannot be recovered.

### Offline protocol

1. Refuse aliasing, ancestor/descendant overlap, links, junctions, mount surprises, concurrent ownership and existing destinations. Use handle-based identity where available and fail safely if exclusive publication cannot be guaranteed. Pin the complete offline cut including catalog, partition set, dropped-partition tombstones and journal. A before/after timestamp check is insufficient.
2. Inspect without writing to the source. For recovery-required inputs either refuse with a specific diagnostic or replay on an isolated private copy. Hash the source file set and contents before and after in tests. Exclude normal opener cleanup from the source path.
3. Reserve a fresh same-filesystem staging directory exclusively. Use private permissions at creation, Unix 0700 directories and 0600 files or equivalent Windows ACLs. Track ownership through an unforgeable creation handle. Never adopt a pre-existing directory or recursively clean a path merely because its name matches.
4. Stream bounded batches. Layout-only moves preserve ordered logical keys, values and lifecycle exactly. Give dry-run counts and actionable failure identities without row secrets.
5. Flush, close, reopen **inside staging**, validate layout, load the engine catalog, resolve dependencies and compare both directions against the source. Verify logical row identity and values, exact partition set, indexes, guards, counters and tombstones. Detect same-count corruption and destination-only records. Close successfully and sync required files and directories.
6. Publish once with an atomic no-replace primitive supported by the platform. Sync the parent where needed. Before publication clean only the still-owned private staging area and surface cleanup errors. After publication never delete by path on failure. If durability is uncertain, return an explicit outcome and recovery instructions.

```rust
// Ownership sketch. Only verification produces a ready destination.
let source = OfflineCut::acquire(source_root)?;
let staged = PrivateStore::create_next_to(destination)?;
copy_checked(&source, &staged, budget)?;
let ready = staged.close_reopen_verify(&source, verify_catalog)?;
let receipt = ready.publish_no_replace(destination)?;
```

Keep storage independent of the catalog by passing a verification callback or returning a private staged handle to the engine. Validate cancellation and injected failures at every boundary in [layout migration tests](crates/trixdb-storage/tests/layout_migration.rs) and [facade cutover](crates/trixdb/tests/layout_cutover.rs).

**Operator rehearsal.** Stop writers, confirm backup restore independently, inspect and dry-run a disposable copy, migrate to a fresh destination, check the report, open read-only for application checks, then switch the application once. Before new writes, return to the untouched original if necessary. After new writes, require a tested export/reconciliation or restore-and-replay plan. The original lacks those writes. Keep the original until recovery and acceptance are proved.

## Bytes on disk

There is one format. The engine has not been deployed, so a store written by an
earlier layout is refused at open instead of converted. The marker
`TRIXDB-LAYOUT` ends in the format's number, and any change to what follows
changes it.

| Part | Encoding |
|---|---|
| Key | The partition in one byte when its number is small, the table in as few bytes as it needs, the kind of entry, the index if any, then the columns in their SQL order |
| Whole number in a key | A byte for sign and length, then only the significant bytes |
| Decimal in a key | A byte for sign and exponent, then pairs of digits |
| Row | The end of each column, in the smallest width that fits, then the columns. A column is a tag and its bytes. A whole number up to 127 is a tag alone, and NULL is nothing |
| Page | `redb` 5 with [three changes](vendor/redb/PATCHES.md). A page that fills is halved, except where keys arrive in order, where it is left full. The page cache of each open file is a [setting](PERFORMANCE.md#page-cache-size), 256 MB unless given |

[key_codec.rs](crates/trixdb-storage/src/key_codec.rs)
and [row_codec.rs](crates/trixdb-storage/src/row_codec.rs) own the
encodings.

The memory tree keeps the first twelve bytes of each key in its nodes, so a
search reads few of the pairs themselves.

## Commit and publication

A published cut binds one sequence to the catalog, partition membership, storage snapshots and validation history of that sequence. A session overlays own writes. A cursor freezes the overlay visible at open. No reader may pair a new catalog with old data, see half a cross-partition commit or observe a retired prefix reused for another identity.

| Boundary | Required behavior |
|---|---|
| Admission and preparation | Acquire bounded resources and locks, build private changes, remember read/write dependencies, track undo and cancellation. Never hold a redb write transaction across SQL statements or an await |
| Coordinator | Serialize conflicting validation and assignment of sequence numbers. Revalidate schema, uniqueness, parent/child guards, write conflicts, lifecycle and cancellation against the latest committed state |
| Apply | Apply one atomic transaction for one physical file. For multiple files use a durable decision with checksummed, versioned, idempotent replay records and expected identities. Do not acknowledge a partial apply |
| Publication | Install the complete next cut and conflict history before admitting later validation. Only then release leases, notify waiters and settle the receipt once |
| Failure | Give definite rollback only before any possible durable effect or with proof of abort. Fence uncertain stores, reject further work and reconcile by recovery. Separate an acknowledged commit from a committed result whose reply was lost |

Record guarantees of immediate, relaxed and memory-only policies separately. Specify assumptions about file flushes, parent persistence, device caches and directory replacement on each supported platform. Never upgrade a relaxed receipt to immediate. Group commit may share flushes only if ordered validation, failure attribution, cancellation and acknowledgement remain correct.

### Short publication experiment

In [txn.rs](crates/trixdb-storage/src/txn.rs) examine `publication.write()` around `kv.apply_batch` and the corresponding read lock during snapshot creation. Measure blocked readers during sync. Prototype `RwLock<Arc<PublishedCut>>`. Serialize writers under the coordinator. Prepare an immutable next cut privately, then take the short write lock to swap it. Readers clone one Arc while holding the read lock and use that cut throughout. Prove the old backend view stays accessible during private apply. A pointer swap over mutable live reads is unsafe.

Compare eager per-file snapshots, shared complete cuts and structural sharing of unchanged handles. Audit point, scan, read-committed refresh, prepared validity, statistics, maintenance, template capture, backup and recovery. Bound old generations, reader age, pinned pages, conflict history and retained handles. Test cancellation and failure before and after persistence. No acknowledgement or reuse while uncertain.

## History model

Use a small independent ordered map, catalog, guard and transaction model. Record a seed, schedule, invocation and return times, snapshot sequence, wait edges, effects, result and final cut. Enumerate two to four sessions with deterministic barriers, bounded clocks and minimized failures. A model must admit legal outcomes without assuming serializability for ordinary snapshot isolation.

- Exercise statement refresh, private writes, repeat reads, phantoms, write skew, lost updates, savepoint rollback and a cursor surviving a later write.
- Race unique collisions, FK creation and deletion, cascades, generated values, multi-table moves, DDL, revoke, deadlock, timeout, disconnect and late cancellation.
- Race interval partition creation with a backdated insert and retention sweep. Retire logically, defer physical deletion until the last lease ends, preserve tombstones across restart and never resurrect stale IDs.
- Fork during commits, DDL and sweeps. Check isolation of later rows, grants, sequences and catalog generations.
- Compare complete logical contents and derived indexes, guards, references, statistics and counters after each committed cut. Replay representative schedules on both native profiles for their observable waiting and rollback behavior.

## Fault matrix

Extend [recovery](crates/trixdb-storage/tests/recovery_matrix.rs) and [layout recovery](crates/trixdb-storage/tests/layout_recovery_matrix.rs). Use injected errors **and** abrupt child termination on single-file, legacy and grouped candidates. Kill only disposable children launched by the test. Include allocation refusal, write failure, full disk, torn record, checksum failure, unknown version, sync failure and interrupted cleanup.

| Interrupt around | Verify after restart and a second reopen |
|---|---|
| Creation, marker, partition allocation or retirement | Complete old or new lifecycle, no guessed format, no leaked visible partition |
| Journal creation, sync, decision and each file apply | Durable decision replayed exactly once or no commit. No mixed row/index/guard state |
| Single-file atomic commit, snapshot installation, metadata finalization, journal deletion | Consistent durable cut, monotonic sequence, no stale intent |
| Reply, disconnect and cancellation after persistence | No retry inferred from a lost reply. Every acknowledged immediate write survives |
| Recovery itself, migration, verification and publish | Replay remains idempotent. Source and unrelated destinations unchanged |

Maintain an independent pre-kill acknowledgement log and verify permitted outcomes for each fence. Process termination does not simulate device-level power loss. Use a faulting I/O model for dropped, reordered or torn writes and qualify claims accordingly.

## Layout and backend decision

The [Windows sample](review/roadmap/storage-layout-measurements.json) is one observation per configuration. With 1,000 partitions and 10,000 total rows, snapshot time fell from 1,529.2 to 9.3 µs and batch commit from 136,153.5 to 3,333.9 µs moving from file-per-partition to single-file. Raw point mean rose from 0.70 to 2.24 µs. This motivates a release comparison. It establishes neither tail performance nor a backend ceiling.

1. Compare file per partition, single-file and groups of 4/16/64 behind `grouped-layouts`. Persist the layout ID. Check big-endian partition namespaces, a reserved metadata range, empty keys, adjacent ranges, reverse visits, final-prefix overflow and deleted namespaces.
2. Sweep 1/10/100/1,000 partitions at fixed total rows and fixed rows per partition. Vary touched files, batch size, long readers, churn, retention, cold reopen and durable sync. Include space after repeated retire/recreate cycles. Measure snapshot and point CPU, commit tails, handles, peak space, write amplification, journal bytes, recovery time and reclamation lag.
3. Implement the same bounded forward/reverse visit, owned snapshot, atomic batch, lifecycle, durability and close contract in an isolated alternative pure Rust ordered backend. Review licensing, transitive native code, target and format constraints. If none qualifies, measure a durable snapshot prototype over the memory tree and document failed contracts.
4. Run the history and fault matrices on viable alternatives. Apply [performance decision rules](PERFORMANCE.md#decision-rules) including maintenance costs. Replace redb only for a demonstrated backend bottleneck and reproducible end-to-end improvement. Preserve a verified migration or export path. Remove losing experiments from normal builds and retain reproducible evidence.

## Inspecting storage usage

`Database::storage_usage()` walks a committed snapshot and reports the logical
key and value bytes of each SQL table and secondary index. It is an explicit,
potentially expensive operation and does not run as part of normal queries.

```rust
let usage = db.storage_usage()?;
for object in &usage.objects {
    println!("{}.{} {:?}: {} entries, {} key bytes, {} value bytes",
        object.schema, object.table, object.index, object.entries,
        object.key_bytes, object.value_bytes);
}
if let Some(physical) = usage.physical {
    println!("shared KV files: {} bytes, {} stored bytes, {} fragmented bytes",
        physical.file_bytes, physical.stored_bytes, physical.fragmented_bytes);
}
```

The physical figures describe shared backend trees, including non-row data.
File length includes space beyond stored values. Physical statistics are
collected separately and can reflect a later commit than `snapshot_sequence`.
They do not attribute pages or fragmentation to individual SQL objects. Memory
backends do not report physical figures.

Use `EXPLAIN ANALYZE SELECT ...` to execute a query and inspect its chosen
access paths, bounds and aggregate `SCAN ENTRIES examined` count. The count
includes storage entries visited by scans, including prefetched entries and
repeated probes. It is not the number of result rows or physical pages read.
