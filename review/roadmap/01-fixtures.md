# In-memory databases for integration tests

[Queue](../../ROADMAP.md) · [Runnable baseline](fixture_probe.rs) · [Raw measurements](fixture-baseline.txt) · [Earlier concurrency experiment](../PERFORMANCE.md#2-the-in-memory-concurrency-problem)

## What works on the reviewed revision

`Database::in_memory()?` gives an independent database. `db.clone()` gives a handle to the same live engine. A second session on that handle sees commits according to its own snapshot. Ending a session, rolling back or cloning a database cannot undo work committed by application code, DDL, counter allocation or other connections. The specification mentions `base_db.clone_in_memory()` near its KV sketch. That method and a public `Database` template/fork API are absent from the reviewed code.

`InMemoryKv::fork()` already copies the partition directory and shares immutable partitions. I verified this lower-level workaround on the current code, including a committed seed, uncommitted parent write, index, view, partitioned table, sequence, child-only DDL and parent drop. See `semantics` and `migrate` in the probe for complete code. This abbreviated example uses existing APIs.

```rust
use std::sync::Arc;
use trixdb::{Database, DbError, EngineOptions, storage::{InMemoryKv, Storage}};

fn wrap(kv: InMemoryKv) -> Result<Database, DbError> {
    Database::from_storage_with_options(
        Storage::new(Arc::new(kv))?,
        EngineOptions { retention_janitor_interval: None, ..Default::default() },
    )
}

async fn seed() -> Result<InMemoryKv, DbError> {
    let kv = InMemoryKv::new();
    let db = wrap(kv.clone())?;
    let mut s = db.oracle_session();
    s.execute("CREATE TABLE items (id INTEGER PRIMARY KEY)", &[]).await?;
    s.execute("INSERT INTO items VALUES (1)", &[]).await?;
    s.commit().await?;
    drop((s, db));
    Ok(kv)
}
// let image = seed().await?;
// let a = wrap(image.fork())?;
// let b = wrap(image.fork())?;
```

Never construct two independent coordinators over `image.clone()`. They would see the same mutable KV with different catalogs and conflict histories. Keep the seed private. Use separate forks even when tests run serially.

### Measured cost

Windows, release, two Tokio workers. Run `python -B review/roadmap/fixture_probe.py` on the reviewed revision. Median microseconds, 50 children per size, parent dropped, janitor off. Each seed also includes a secondary index, view, sequence, partitioned table and one event. The read misses at zero rows. The measured commit inserts one new indexed row. Total includes all stages and is measured independently.

| Items | Raw fork | Build engine | Session and point read | Insert and commit | Drop | Total p50 | Total p95 |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0.3 | 32.0 | 28.4 | 32.0 | 51.3 | 144.4 | 183.4 |
| 5,000 | 0.6 | 46.9 | 62.5 | 1,844.7 | 876.7 | 2,825.1 | 3,328.1 |
| 50,000 | 0.8 | 60.2 | 78.2 | 18,681.2 | 8,703.6 | 27,462.5 | 29,315.7 |

Fresh default open and empty drop medians were 29.6 and 90.3 µs respectively. New database + the small migration + event, excluding database drop, took 344.6 µs with janitor off. These are separate timings from one machine. They do not measure application migrations or opening a network connection. Today's `Arc::make_mut` clones the whole touched partition, including unrelated tables in partition zero. The raw fork time hides almost all work for a writing test. Use fresh databases for tiny setups, a migrated template for repeated expensive setup, and measure representative seeded workloads.

## F1

**Target API** in `crates/trixdb/src/lib.rs`. Use the existing constructors for the F1 prototype. Apply the [final facade changes](api.md) in D1. Port the tests and examples then and again for lazy cursors in P2. `memory_template` captures only committed physical data at one instant. A concurrent commit can appear wholly before or wholly after the cut. Wait for the seeding session's commit to return if the test needs its writes. No implicit commit or rollback. `fork` uses deterministic maintenance defaults. `fork_with_options` opts back into the ordinary options. Keep the frozen image opaque, cloneable, Send + Sync. No runtime, engine, worker, session, locks shared with mutable children, network identity, statement cache or open transaction in the template.

```rust
#[derive(Clone)]
pub struct MemoryTemplate { image: storage::MemoryImage }

impl Database {
    pub fn memory_template(&self) -> Result<MemoryTemplate, DbError> {
        Ok(MemoryTemplate { image: self.engine.storage().memory_image()? })
    }
    pub fn fork_in_memory(&self) -> Result<Self, DbError> {
        self.memory_template()?.fork()
    }
}
impl MemoryTemplate {
    pub fn fork(&self) -> Result<Database, DbError> {
        self.fork_with_options(EngineOptions {
            retention_janitor_interval: None, ..Default::default()
        })
    }
    pub fn fork_with_options(&self, options: EngineOptions) -> Result<Database, DbError> {
        Database::from_storage_with_options(self.image.open_storage()?, options)
    }
}
```

1. In `trixdb-storage/src/kv.rs` add `#[derive(Clone)] pub struct MemoryImage(Arc<MemoryPartitions>);` with private field. Add object-safe `fn memory_image(&self) -> Result<MemoryImage, DbError>` to `OrderedKv` with default `Err(DbError::Unsupported("memory templates require InMemoryKv".into()))`. Custom KV and redb inherit that behavior. No downcasts, file exports or implicit backend changes.
2. Override in `InMemoryKv`. Acquire the same read lock as snapshot, clone the directory of Arcs, release. Each `MemoryImage::open_storage` creates a new `InMemoryKv` with a **new** `Arc<RwLock<_>>` containing a shallow copy of that directory, then calls `Storage::new(Arc::new(kv))`. Share the shallow copy implementation with `fork`. Re-export `MemoryImage`, add `Storage::memory_image` forwarding in `txn.rs`. At C2 capture inside the publication lock. At C3 couple to the catalog cut and discard unpublished or retired partitions in the **child** using the captured committed directory of live partition IDs plus zero. Fail on a missing live partition. Never filter against the parent's later catalog.
3. Reload catalog via `Engine::new_with_options` from the child storage. Start coordinator sequence and OCC map as for any new database. Keep persistent table/partition/sequence IDs, high-water marks, committed independent sequence/rowid allocations and unique guards. New sessions have no CURRVAL or user savepoints. A fork transmits no pending buffered rows. Sequence gaps are legal. A later block allocator must start a child above any reserved high-water mark. Use allocation size one for deterministic fixture mode.
4. Fix the “allocation-only” doc on `in_memory`. Today storage creates and joins a dedicated thread, and the engine can spawn a janitor if constructed in a runtime. No default janitor on template children. For retention tests add an internal explicit-cutoff entry point `run_retention_at(now_utc_micros)` and use it from `run_retention_now` and the janitor. Control the cutoff in tests. Keep regular fresh database defaults.
5. Add `crates/trixdb/tests/memory_template.rs` and a runnable example. Use a single integration test binary with modules when many tests want to share a seed. `OnceCell` shares one template per process. Separate integration binaries and subprocess-per-test runners reseed separately. Store only the frozen template across test runtimes.

```rust
use tokio::sync::OnceCell;
use trixdb::{Database, DbError, EngineOptions, MemoryTemplate};

static BASE: OnceCell<MemoryTemplate> = OnceCell::const_new();

async fn test_db() -> Result<Database, DbError> {
    let image = BASE.get_or_try_init(|| async {
        let db = Database::in_memory_with_options(EngineOptions {
            retention_janitor_interval: None, ..Default::default()
        })?;
        let mut s = db.oracle_session();
        s.execute("CREATE TABLE items (id INTEGER PRIMARY KEY)", &[]).await?;
        s.execute("INSERT INTO items VALUES (1)", &[]).await?;
        s.commit().await?;
        db.memory_template()
    }).await?;
    image.fork()
}

#[tokio::test]
async fn app_can_commit_without_dirtying_the_next_test() -> Result<(), DbError> {
    let a = test_db().await?;
    let mut s = a.oracle_session();
    s.execute("INSERT INTO items VALUES (2)", &[]).await?;
    s.commit().await?;
    let b = test_db().await?;
    let mut other = b.oracle_session();
    other.execute("INSERT INTO items VALUES (2)", &[]).await?;
    other.commit().await
}
```

Use the actual application migration runner once in place of the sample SQL. Avoid `unwrap` inside initialization. A failed migration returns an error, drops that database and permits a later retry. For driver tests start a listener **on the child** using `127.0.0.1:0`. Read `local_addr()`, migrate under the explicit session schema matching the login's uppercase username, or connect as `DEFAULT` for this sample. Close pool and sessions then await listener shutdown before dropping the child. At W1 use `shutdown(Duration::ZERO).await?` and inspect the report. The old `stop` leaks established sessions until W1, so keep explicit client cleanup. For parallel tests never use a fixed port or reuse a pool between children.

### Tested starting point for F1

Run `python -B review/roadmap/template_lab.py` from the root on the reviewed revision. The [lab](template_lab.py) stages a private source copy, adds the small storage methods, extracts the proposed API and example directly from this chapter and compiles [template_contract.rs](template_contract.rs). Five tests passed in an isolated Windows build. They cover the OnceCell example, clone versus fork identity and pending writes, cross-runtime reuse, 32 simultaneous children and file rejection with reopen. Copy the four independent test functions and helpers into the real integration suite when implementing F1. Keep the example runnable. The lab is a feasibility check. It leaves full lifecycle, cancellation, catalog publication races and C2/C3 hardening for the implementation. It does not change copy-on-write costs.

### F1 exit tests

| Test name | Required observations |
|---|---|
| `clone_shares_fork_isolates` | Commit through a clone. Fresh parent session sees it. Earlier frozen child does not. Repeat in reverse and fork a grandchild. |
| `template_has_only_commits` | Commit seed, hold pending insert, freeze, commit later. Child sees seed only. Child session has no CURRVAL. Verify own insert and same PK in sibling both commit. |
| `schema_and_data_survive_runtime_drop` | Build in runtime A, drop sessions, engine and A. Fork in B. Check view, defaults, index lookup, partition scan, sequence, hidden IDs, uniqueness. DROP, TRUNCATE and retention in A's child never affect B's sibling. |
| `parallel_children` | Barrier release 32 tasks. Each inserts identical new PK and unique value and writes a distinct label. Validate its own label, count and index, then re-fork and validate seed. Run on current-thread and multithread runtimes. |
| `atomic_image` | In a loop commit pairs across partition zero and another partition. Capture during every publication barrier. Both halves visible or neither. Repeat with DDL and retirement after C3. |
| `file_rejects_template` | `Unsupported`, original file reopens with unchanged data. Custom backend default compiles. |
| `lifetime` | Weak references or test counters show live workers, snapshots and sessions return to baseline after dropping children, including failed initialization. Repeated creation leaves no filesystem entries. |

```powershell
python -B review/roadmap/check.py root 300 test --locked -p trixdb --test memory_template
python -B review/roadmap/check.py root 300 test --locked -p trixdb --test memory_template -- --test-threads=1
```

## M1

Change only the in-memory representation behind the existing KV and image contracts. Keep `BTreeMap` as a test oracle. [pages.rs](../pages.rs) is a cost experiment. Its flat directory still scales with page count and its point performance regressed. Implement a persistent ordered B+ tree without unsafe code.

1. Add `trixdb-storage/src/memory_tree.rs`. Start with a maximum 128 entries per leaf and 32 children per branch. Use sorted vectors, immutable shared byte payloads, exact subtree maximums and a stack iterator. Keep an empty root leaf. Do not link siblings across versions.

```rust
type Bytes = std::sync::Arc<[u8]>;
#[derive(Clone)]
enum Node {
    Leaf(Vec<(Bytes, Bytes)>),
    Branch(Vec<Child>),
}
#[derive(Clone)]
struct Child { high: Bytes, ptr: std::sync::Arc<Node> }
#[derive(Clone)]
struct Tree { root: std::sync::Arc<Node> }
```

2. Descend to the first child with `high >= key` via `partition_point`, use last on insertion past the maximum. Binary search within the leaf. For mutation `Arc::make_mut` only on the root-to-leaf path, cloning handles and slots. Replace existing value without splitting. Split overflowing nodes in half, return new right sibling and refresh maximums up to root. For delete, borrow from a sibling above half full or merge underfull nodes within capacity. Refresh both high keys. Collapse single-child root. Missing delete is a no-op. Prevalidate every partition before any mutation. No fallible validation after the first mutation. Hold one directory write lock for atomic publication across partitions.
3. Seek lower bound once, advance via saved branch indices, stop at exclusive end. Skip empty/inverted ranges. Support prefix end without overflow. Reuse traversal for P3 visitor. Keep individual lookups and narrow scans logarithmic. Directory shallow copy remains proportional to partition count. Make directory itself persistent only if partition sweep demonstrates need.
4. Check invariants after each random operation in tests. Strict ordering, occupancy except root, correct maxima, equal leaf depths, no duplicate or lost keys. Compare gets and full and partial scans with `BTreeMap` at 127/128/129 and branch boundaries, ascending/reverse writes, random overwrites, deletion to empty, embedded zero bytes and long values. Save and fork random historical roots. Verify every retained version after destructive mutations. Run at least 20 reproducible seeds of 10,000 mixed operations, bounded by the watchdog.
5. Instrument copied nodes, slots, payload bytes, maximum height, time to drop and live versions under bench/test cfg. A single overwrite with a live snapshot copies at most one node per level, no old payload buffers. Only splits and rebalancing can involve siblings. Test holding one old snapshot separately from refreshing a reader before every write.

**Adoption criteria** on matched hardware and workloads from G0. With 50k seeded rows, 1 row inserted and committed then child dropped, aim for ≥10× lower p50 total than stock. Require 50k/5k p50 first-write ratio ≤3 and no linear copied-byte growth. Require ≥3× throughput for 4 disjoint writers with the 5k overlapping workload and ≤10% median loss on single-client point, range and transfer. Compare two separate series. If a gate fails, keep behind an experimental feature, measure node fanout 16/32/64 and leaf sizes 32/64/128 one variable at a time. Do not substitute the prototype or mask a regression with a different workload.

## M2

1. Extract shared synchronous `validate_apply_publish` in `txn.rs` from C2, with no channel dependency. Keep threaded group commit for redb and custom backends. For built-in memory add a serialized inline coordinator storing the same state. Pick via an explicit internal constructor for `Storage::in_memory` and `MemoryImage::open_storage`. Preserve `Storage::new` behavior for arbitrary backends. No raw direct writes from SQL.
2. Use a Tokio mutex for admission. Await admission before detaching any transaction resources. Once admitted, perform small memory commits synchronously with no await under a synchronous lock. For large batches (>256 mutations initially) hand owned admission and publication guards to a bounded blocking worker. Use the same state, sequencing, shutdown drain and error logic. Never block an executor thread waiting for a worker that must poll on that thread. Check runtime heartbeat, queue and p99. Test cancellation before admission, during handoff and after application. Compare group and inline strategies under contention.
3. For many-table fixtures, measure 1/100/1000 tables. If catalog reload dominates, store an immutable `Arc<CatalogState>` in a SQL-level template paired with its C3 image. Initialize new mutable publication cell and locks per child with that Arc. Reset storage sequence tags to the child's initial sequence. Keep immutable schema identities. Keep allocator state, dirty flags and session caches private. Validate against reload in debug tests. Never share an `Arc<Catalog>` that permits child publication back to the parent.
4. Add `bench/src/bin/fixture.rs` from the probe, replacing manual wrap by the public API. Measure migrate-each, fork-read, fork-write-drop, rollback-only where valid, and 1/8/32 concurrent tests with 0/5k/50k seeds. Include actual time to run 1,000 small tests, thread count, retained bytes after teardown and failed-test cleanup. Require zero dedicated commit threads per default child, continued isolation, no retained child state after drop and preserved M1 budgets. Document when plain fresh open still wins.
