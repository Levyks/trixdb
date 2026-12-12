# Performance work in measured order

[Queue](../../ROADMAP.md) · [Measurement rules](00-proof.md) · [Evidence and experiments](../PERFORMANCE.md) · [Memory track](01-fixtures.md#m1)

Use fresh stores on both sides of each comparison. Keep the same on-disk semantics. Structural sharing for memory is M1. Redundant PK work disappears at K3. Measure that removal separately from update deltas using an instrumented counter or test-only equivalent of duplicate physical writes on fresh stores. Never remove required metadata for a benchmark.

| Observation on reviewed code | Implication for the next experiment |
|---|---|
| Overlapping reader 1,211 µs vs 33 µs no reader, paged experiment 64 µs with reader | M1 first. Check single-client regressions before adoption. |
| Raw fork <1 µs, first insert and commit 18.7 ms at 50k seeded rows | Measure fork through child drop. M1 and M2 address separate costs. |
| Bulk 43% timed in validation/writes, 26% awaiting commit | Count key writes after K3 before adding DML caches. |
| Transfers 40% in commit, 22% rebuilding rows and indexes | Specialize unchanged keys. Measure validation, queue and wakeup separately. |
| Combined scratch changes 1.58–1.87× transfer throughput | Directional evidence. Production implementation retains constraints and dictionary. |
| 128→129 distinct outer keys, 3433→473 joins/s | Replace hard switch and linear deduplication. |
| Immediate 566 vs WAL FULL 1018 transfers/s in one series | Compare matched commit intent. Keep full sync by default. |

## P1

### 1. Update only entries that change

In `trixdb-sql/src/dml.rs::update` and `rowstore.rs` replace unconditional remove/reinsert with a planned mutation. Bind assignment destinations and dependencies once. Each row is evaluated from the old immutable input before any changes. Preserve statement atomicity and existing affected-row semantics. Read target identities from the statement cut so an update of an indexed column cannot re-enter its own scan.

```text
dependencies = pk_slots ∪ partition_slot ∪ each_secondary_slots ∪ constraint_slots
possible_changes = slots assigned by SET plus any implicit generated changes
for each candidate matching residual:
    new = evaluate_assignments_against(old)
    coerce_and_validate_all_affected_constraints(new)
    if possible_changes disjoint from dependencies:
        put(existing_partition, existing_row_key, encode_row(new))
    else:
        before = entries(old)
        after = entries(new)
        validate_all_replacements(before, after)
        stage delta by (partition, bytes) and compare payload/guard owner
```

Compare canonical physical key and owner bytes, never raw `Value::PartialEq`. A PK suffix change invalidates every secondary even when indexed values did not change. An unchanged global guard key with changed owner still requires a write. Changed partition deletes old local entries and writes new ones. Preserve base write conflict semantics even when the new payload equals the old. Keep SQL matched and changed counts distinguishable. A failed new unique value must not erase the old one. Stage changes behind Q1 undo. The initial implementation may route every dependency hit through generic K3 replacement, then narrow by per-index masks.

Assert physical counts after K3 for unpartitioned user PK + one branch index. INSERT = base + branch, balance-only UPDATE = one base write, branch move = base plus old/new branch keys, PK change = old/new base and old/new secondary. Add unique email, nullable composite, descending index, partition move, unchanged same assignment, repeated UPDATE in one transaction and rollback-to. Compare full rebuild reference in tests. Include two concurrent balance updates and require one winner. Count logical mutations separately from coalesced writes.

### 2. Commit costs and file behavior

1. Add counters in `storage/src/txn.rs` at enqueue, dequeue, validation, grouping, apply, publication and awake. Separate coordinator batch size from transactions and retries. Track payload bytes cloned and key bytes retained by history. Count redb file writes, WAL and sync phases in `kv.rs`. Measure instrumented and clean release builds separately.
2. Move owned buffers out of `TxnContext` once. Preserve sort order and last-write-wins for the same physical key. Use shared immutable key buffers for write history and grouping if allocation samples warrant it. Reduce `normalized_writes`, `metadata_input`, `data_writes` and multi-file WAL vector clones. Serialize final operations from borrowed slices where possible. Leave exact replay semantics and metadata-last ordering intact. Run C1–C3 after each change.
3. Keep current opportunistic grouping as control. Sweep added wait 0/25/50/100 µs at 1/4/16 file writers. Admit immediately for an idle single client. Experiment with bounded queue depth, e.g. 64 requests or 1 MiB, end group on first limit, allow a larger single request subject to statement budget. Test queue saturation and fairness under a large bulk writer plus small point commits. Adopt a different default only with sustained throughput gain within G0 latency gates and unchanged immediate durability. Never conflate Eventual throughput with Immediate.
4. Measure hidden row ID and sequence metadata commits independently. If important, reserve **hidden IDs only** in blocks of 64 per engine and table incarnation with durable high-water advancement before use. Preserve non-rollback, crash gaps, restart, fork and no-reuse semantics. Disable in deterministic fixtures. Keep public sequence allocation one at a time with ordering and cycle behavior. No speculative allocation to accelerate EXPLAIN or zero-row queries.

### 3. Regression gate

Compare four cases independently, using the old, corrected generic implementation as the reference where applicable. K3 primary alias, optimized update, both, and neither. Record logical puts/deletes, guard probes, allocations and prepared/unprepared transactions. Use full G0 post-state verification. Compare at 5k/50k and multiple index counts. Keep the smallest winning specialization. Remove a rejected experimental branch from the default build.

## P2

### 1. One preparation pipeline

Current `session.rs` splits SQL, parses, inspects text for sequences and checks three caches. `planner.rs` can touch data during planning. Separate logical binding from evaluation. Preparing a SELECT does no row reads, user writes, default/sequence evaluation or physical partition creation. DDL, transaction control and unsupported shapes may remain direct-only with a precise prepare error.

```rust
// Target public surface. Make fields private where invariants matter.
#[derive(Clone)]
pub struct Prepared { inner: std::sync::Arc<Compiled> }
pub struct Description {
    pub parameters: Vec<ParameterMeta>, // position, optional type, nullable/unknown
    pub columns: Vec<ResultColumn>,     // ColumnMeta plus precision, scale, origin
    pub kind: StatementKind,           // Query, Mutation, MutationReturning, Command
}
pub struct MutationResult {
    pub affected: u64, pub matched: Option<u64>, pub changed: Option<u64>,
    pub generated_id: Option<u64>, pub outputs: Vec<Value>,
}
pub struct SessionStatus {
    pub in_transaction: bool, pub autocommit: bool, pub warning_count: u32,
}
pub enum Outcome { Rows(QueryCursor), Mutation(MutationResult), Command }
pub struct Execution { pub outcome: Outcome, pub status: SessionStatus }
// Session::prepare(&mut self, sql: &str) -> Result<Prepared, DbError> (async)
// Prepared::describe(&self) -> &Description
// Session::execute_prepared(&mut self, stmt: &Prepared, args: &[Value]) -> Result<Execution, DbError> (async)
// QueryCursor::fetch(&mut self, max_rows: usize, max_bytes: usize) -> Result<Vec<Row>, DbError> (async)
// QueryCursor::close(self) -> Result<(), DbError> (async)
// Session::execute_many(&mut self, stmt: &Prepared, rows: &[Vec<Value>]) -> Result<MutationResult, DbError> (async)
```

* Store engine identity, D1 fingerprint, immutable schema generation/dependencies, original SQL, D2 layout, compiled result descriptors and bound operator tree. A handle can be reused by sessions with matching engine, context and schema. `db.clone()` matches. Forked template child and other engines fail before data access. A stale explicit handle returns `StalePlan` before side effects, requiring reprepare and re-describe. Text execution evicts and rebinds once before execution. Never retry after dispatch. Use transaction-pinned schema when checking handles. An active old transaction can use its pinned compatible plan until C3 validates commit.
* A prepared handle holds no snapshot, actual rows, binds, mutable buffers, labels from the first data value, sequence value or live physical handles. Determine parameter type from context. Keep unknown parameters open. If result type truly depends on a bind, require provided type hints for prepare or report unresolved metadata at description. Never guess from a NULL first row. Rebuild access proofs per invocation for values that change scale or domain.
* Use one bounded per-session text cache, initially 128 entries and 2 MiB estimated bytes. Include exact text, semantic fingerprint and schema generation. Enforce both limits, skip oversized keys and evict least recently used. Keep explicit handles independent of cache eviction. Counters for hit, miss, invalidation, compilation and bytes. Old query usage and simple plan caches retire once the equivalent information is on `Compiled`.
* Bind to slot-based logical nodes with output schemas and required columns. Choose physical `PointGet`, `Range`, `Secondary`, `Filter`, `Project`, `Join`, `Aggregate`, `Sort`, `Limit` and `Mutation` nodes. Reuse Q1 comparison, K2 key and K3 constraints on every route. Convert simple SELECT into a physical specialization after binding. A rejected fast path falls back with no work applied. DML compiles targets, conversions, dependency masks and defaults once. Apply [the public API decisions](api.md). Text and prepared execution return `Execution`. Use `query` for checked SELECTs and `collect` only by explicit request. Replace eager result types and update active callers in the same change.
* `execute_many` initially supports one mutation without RETURNING. Validate shape up front. One statement undo scope across all rows, one autocommit upon complete success or leave buffered in caller transaction. On first error return original error plus zero-based row index and undo all batch effects except independent allocations. Return checked count. Empty batch is a no-op. No implicit chunk commits. Wire array semantics requiring partial success get a separate explicit mode, never silently use atomic mode for a different contract.

### 2. P2 acceptance

Run all G0 controls on text, prepared and re-executed statements. Test repeated placeholder, NULL→numeric, precision change, default change, ALTER/DROP/CREATE, cross-engine reuse, same-schema different dialect, cache eviction, invalid handles, failed batch last row, hidden IDs, sequence expression and same query concurrently on sibling sessions. Compare statement kind and description for zero and nonzero row results. Verify zero user data visits on prepare. Measure prepared hot and cold point, fixed versus random key, text cache warm and cold, batch 1/10/100/1000, point updates and transfers. Profile only after semantic equivalence.

## P3

### 1. Stop scans early

1. Add object-safe borrowed visitor to `KvSnapshot` with default eager fallback only during transition. Implement native range walking in both memory and redb. Replace eager `scan` call sites. Keep a collector only where a caller explicitly requests materialization. Never await, run SQL recursively, send network data or hold a borrowed KV slice after the callback.

```rust
enum Visit { Continue, Stop }
type Visitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<Visit, DbError> + 'a;
// fn visit(&self, partition: PartitionId, start: &[u8], end: &[u8],
//          visitor: &mut Visitor<'_>) -> Result<(), DbError>;
```

2. In `Transaction::scan` implement a peeking sorted merge of snapshot and overlay within the same bounds. Emit smaller overlay puts before next base key, suppress tombstones, equal key consumes both and overlay wins. Drain remaining overlay only if visitor has not stopped. Propagate errors once. Optimize empty overlay and point get. Test all edge permutations, empty range, exact boundary, same-key overwrite, tombstones, stop after one and old snapshots. No temporary full result queue.
3. Move materialization out of `planner.rs`. P2 cursors own the snapshot Arc, a frozen ordered overlay, pinned metadata and per-operator state. Capture pending writes by immutable shared root or one bounded snapshot copy at cursor open. A later session mutation cannot change prior results. Set cursor budgets. Release resources on EOF, explicit close, cancellation, disconnect and drop. No self-referential iterators. Resume with an **exclusive** bound on the last fully consumed physical key. For byte strings a new inclusive start of `last_key` followed by a zero byte skips just that exact key. `prefix_successor(last_key)` may skip keys sharing a prefix. Reverse scans use an exclusive upper bound. Track partition position, merge heap for ordered multi-partition scans, current join fanout and pending output row when a byte budget interrupts.
4. Count LIMIT, OFFSET, ROWNUM, residuals and emitted rows in the proper order. A filtered-out row is consumed even if it emits nothing. Never skip an unreturned match at a fetch boundary. Treat fetch of zero rows explicitly as describe-only or a caller error with no progress. Reject a row over the absolute statement budget. If a valid row exceeds a soft batch limit, emit it alone. Cancellation checks at least every 256 examined rows and between batches. Blocking sort, hash build and aggregates may need full input. Enforce a byte budget and explicit resource error there until spilling is implemented.
5. Prove `FETCH FIRST 1` on ordered PK touches only a bounded prefix with no blocking operator. Verify 1/2/127/128/129/1000 fetches concatenated match full consumption. Cover early drop, concurrent DML, commit during fetch, sequence projection across batches, wide bytes and a slow wire consumer. Measure peak bytes, first row, visits and allocations per returned row. A nonblocking unfiltered first batch must scale with requested batch, independent of 5k vs 1M total rows.

### 2. Aggregation and index coverage

Push bound projection into decode. Cover branch + ID from index only when K2 can recover exact logical values and the bound projection and residual need no other columns. Count base probes and require zero for eligible covering scans. Reuse reusable key/row scratch buffers. Stream aggregate input into typed group states. Replace quadratic DISTINCT with hash buckets plus equality recheck from Q1. Preserve NULL semantics, empty global aggregate, COUNT(*) versus COUNT(expr), numeric overflow behavior and sorted output requirements. Specialize integer accumulation only with checked arithmetic and the same overflow/fallback rules as the generic path. Test skew, all unique, all equal, deliberately colliding hashes, NULL and exact decimal sums.

### 3. Remove the join cliff

The current `JOIN_LOOKUP_KEY_LIMIT` switches to a broad scan after 128 distinct keys. Replace the inner equality case in `planner.rs` with a batched indexed nested loop operator. Restrict initially to INNER with compatible Q1 equality, a right base index on the leading equality slots and a supported residual. Keep the generic hash join for other forms.

```text
pull up to 256 left rows or 256 KiB
group eligible non-NULL typed keys by hash with equality recheck
maintain original left row order and list of left positions per key
probe right index once per distinct key in the chunk
for each matching right row emit each qualifying left/right pair exactly once
apply full residual, retain fanout position across fetches, then discard chunk
```

Use bounded fanout handling. For high fanout stream right matches against left positions instead of buffering an unbounded list. Without ORDER BY SQL result order need not follow probe order. Preserve physical ordering guarantees advertised to parent operators. Choose an indexed lookup whenever available for an unknown small outer. Once statistics exist compare estimated distinct probes × (seek + average fanout × fetch cost) to right scan rows × scan cost + hash build cost. Calibrate constants from recorded phase data, log the choice in EXPLAIN, use hash build if estimated lookup is ≥1.2× scan and fits budget. Never discard completed chunk output and restart a plan. No fixed cutoff on total key count.

Sweep 1/32/64/127/128/129/130/256/512/1024 distinct keys at fixed right size, including 12,800 and 12,900 accounts with 5k audits and identical trace. Test duplicate and NULL keys, no matches, skew, arbitrary order, non-key residual, multiple matches, empty inputs and forced hash control. Require correct bags and no >20% median throughput drop from 128 to 129 under matched conditions. Record plan, right rows visited and total probes. Apply G0 regression gates.

**Stop condition**. Re-profile corrected engine after each accepted change. Keep target workloads and comparison intent fixed. If a remaining cost is dominated by external sync, output bandwidth or application work, quantify that floor. Do not claim a universal ceiling, drop constraints, switch to unsafe unchecked reads or trade durability for a headline.
