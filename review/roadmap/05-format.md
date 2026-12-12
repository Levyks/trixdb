# Key correctness, constraints and the first supported format

[Queue](../../ROADMAP.md) · [Current failures](../README.md#release-blockers-reproduced-on-both-backends) · [C1–C4](04-transactions.md)

Use fresh, disposable databases. The current version has no deployed stores. Change the layout directly. Skip conversion, old readers and repair utilities. Keep tests for reading the new format across process restarts.

## K1

### Define the first supported format

1. Use one fixed format marker in partition zero at key `[0x1a]` with exact bytes `b"TRIXDB\x01"`. In `RedbKv::open_with_durability` distinguish a genuinely new root from an existing `meta.redb`. Initialize through the normal bootstrap coordinator before admitting SQL writes. Read and validate the marker before replay, catalog decoding or orphan cleanup on reopen. A missing marker on a populated store, unknown version or malformed data returns an explicit error. Never auto-delete or convert any directory. Do not silently create a new meta file if the root contains partition files but no meta file. Add tests for fresh create, interrupted initialization, bad marker and reopen. Preserve C1 recovery ordering. No migration command.
2. Reserve `0x10..0x1a` for metadata including lifecycle `0x17`. Table-prefixed keys start with a big-endian u32. Constrain table IDs to `1..=0x0fff_ffff`. Reject exhaustion before allocation. Test the last ID and the following failure. Never wrap counters. Keep WAL and row payload versions independent.
3. Version persisted catalog values explicitly. Use stable serialized DTOs rather than persisting evolving in-memory enums by incidental variant order. Fixed numeric tags with checked decoding and unknown-tag rejection. Decide the following **before writing the first fixture**.

```text
ObjectIdentity = immutable object id + creation generation
DefinitionContext = semantics version + dialect tag + resolved default schema
                  + empty-string mode + binary collation tag
Table = identity + canonical/display names + columns + PK slots + physical layout
        + indexes + next_index_id + partition definition + definition context
Column = canonical/display names + type and limits + nullable + hidden
         + optional default expression text and context
View = names + context + query text + output schema + dependency identities
Index = stable id + name + ordered column slots and direction + kind
        + uniqueness + unique NULL policy + creation generation
Partition = persistent id + generation + owning table identity + bounds
GuardOwner = owner partition id + generation + encoded PK suffix
```

Use immutable table/partition IDs with monotonically increasing allocation, including truncate/recreate. Use a distinct generation for table incarnation changes, separate from C3's in-process validation epoch. Preserve unchanged guard owner generations when unrelated indexes change. Record logical index kind explicitly. Add golden byte fixtures and roundtrip tests for each tag and corruption/truncation case. Reopen must validate IDs, slot ranges, revisions and unsupported semantics. Do not infer creation dialect from spelling or current client.

### Physical layout

```text
p = physical partition or zero, t and i = u32 big endian
row        p : t | 01 | ascending typed PK
secondary  p : t | 02 | i | directed typed index tuple | ascending typed PK
global PK  0 : t | 03 | ascending typed PK                         -> owner
unique     0 : t | 04 | i | ascending typed indexed tuple          -> owner
```

Guards represent equality, regardless of index direction. Encode owner values as version byte, big-endian u64 partition and generation, then remaining exact encoded PK suffix with checked bounds. Use partition zero plus table incarnation for unpartitioned owners. Keys always use the order-preserving codec. No serialized struct keys. Keep physical secondary entry values empty unless separately versioned. A user PK remains visible in dictionary metadata even when its physical backing is the row tree.

## K2

### One codec per declared type

Current `values.rs` deliberately retains Int64 in some Decimal columns. `key_codec::encode_key_component` uses the runtime variant. `keyutil::index_key_pk_suffix` skips bytes based on declared type. This breaks both uniqueness and suffix slicing. Fix the mismatch at one schema-directed boundary. Keep the useful integer representation in row payloads.

1. In `trixdb-storage/src/key_codec.rs` add typed append and skip operations over `DataType`. Canonicalize only already assigned rows or **proven exact** probes from Q1. Never round search values in the encoder. Enforce tuple arity and direction count. Append into one preallocated Vec. Existing raw low-level helpers may remain for tests. Disallow SQL call sites from constructing logical keys with untyped helpers. A minimal first version follows.

```rust
fn append_component(out: &mut Vec<u8>, ty: &DataType, value: &Value, desc: bool)
    -> Result<(), DbError>
{
    use rust_decimal::Decimal;
    let canonical;
    let v = match (ty, value) {
        (_, Value::Null) => value,
        (DataType::Decimal { .. }, Value::Int64(n)) => {
            canonical = Value::Decimal(Decimal::from(*n));
            &canonical
        }
        (DataType::Decimal { .. }, Value::Decimal(_))
        | (DataType::Int64, Value::Int64(_))
        | (DataType::Bool, Value::Bool(_))
        | (DataType::Varchar { .. }, Value::Varchar(_))
        | (DataType::Bytes, Value::Bytes(_))
        | (DataType::Timestamp, Value::Timestamp(_)) => value,
        (DataType::Float64, Value::Float64(x)) if x.is_finite() => value,
        _ => return Err(DbError::TypeMismatch("key domain mismatch".into())),
    };
    out.extend_from_slice(&encode_key_component(v, desc));
    Ok(())
}
```

2. Keep existing signed integer transform, normalized decimal ordering and zero sentinel, zero-escaped strings/bytes and finite float ordering with both zeros identical. Verify decimal zero consumes the tag plus one byte, nonzero tag plus 19 payload bytes in this codec. Descending inversion includes the tag and terminator. Move component traversal from `keyutil.rs` beside the encoder. Use one validated decoder/skip routine, checked offsets, bad tag/truncation errors. Require exact suffix consumption. No panic, unchecked slicing or fake missing row on malformed index. Allow covering index reads only for lossless representation, otherwise get the row.
3. In `trixdb-sql/src/keyutil.rs` compile `KeySpec` from immutable columns into `(slot, DataType, desc)` tuples for primary, secondary and equality guard forms. `KeySpec::encode_row` selects slots, `encode_probe` accepts an exact validated prefix, and `split_secondary` returns checked suffix. Share the same PK suffix bytes in all entries for a row. Replace all paths in `rowstore.rs`, `dml.rs`, `ddl.rs`, `planner.rs`, `simple_plan.rs`, retention, partition moves and join probes. Audit with the following search. Every remaining call must have a documented reason.

```powershell
rg -n 'encode_(composite_key|key_component)|row_key\(|index_key\(|guard_key\(|index_key_pk_suffix' crates/trixdb-sql/src
```

4. Add properties in `tests/key_codec_property.rs` and SQL differential tests. For each legal declared type, sorting encoded bytes agrees with the same-domain comparator and physical NULL order. Equivalent inputs yield identical bytes. Decode/skip followed by PK suffix yields exact original PK bytes. Test mixed int/decimal representations in **one** column, negatives, scale, i64 extrema, trailing zeros, NULL, empty/zero bytes, composite direction changes and prefix successor edge cases. Pin examples as golden bytes. Test random truncated data and corrupted lengths. Consider direct-to-buffer encoding only after equivalence passes.

```sql
CREATE TABLE nums(id NUMBER PRIMARY KEY, k NUMBER);
INSERT INTO nums VALUES(1,7);
CREATE INDEX nums_k ON nums(k);
SELECT id FROM nums WHERE id=1.0;    -- exactly one
SELECT id FROM nums WHERE k=7;       -- exactly one
SELECT id FROM nums WHERE k=7.00;    -- exactly one
INSERT INTO nums VALUES(1.00,8);     -- UniqueViolation
```

Repeat creating the index before inserts, reversing integer and decimal input order and testing UPDATE, DELETE, rollback, guard reuse, cross-partition conflicts, mixed binds, joins and reopen. Compare forced scans and all eligible access paths, including Q1. Demand exact row and error agreement.

## K3

### Constraints and physical operations

1. In `catalog.rs` add `IndexKind::PrimaryAlias | Secondary`. Replace the implicit physical `SYS_C{table_id}_PK` secondary creation in `ddl.rs` with an explicit logical alias backed by the row key. Preserve name, dictionary visibility, primary-key constraint, optimizer point/range eligibility, and object identity. Prevent ordinary DROP INDEX from silently removing a PK constraint. Exclude aliases from secondary writes, backfills and secondary lookups. No synthetic alias for a hidden-only PK. Preserve partitioned user-PK global guard. Unpartitioned row-key existence and write conflict enforce PK uniqueness.
2. Build one constraints module used for insert, update, delete, backfill and validation. Persist `UniqueNulls` at constraint creation. Oracle allows multiple all-NULL keys and rejects a repeated partially NULL composite with equal remaining values. [Oracle constraints](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/constraint.html). MySQL allows repeated keys containing NULL in this subset. [MySQL unique indexes](https://dev.mysql.com/doc/refman/8.4/en/create-index.html). Use the definition's policy for all writers. PK components must be non-null.

```rust
fn guard_required(policy: UniqueNulls, key: &[Value]) -> bool {
    match policy {
        UniqueNulls::ExemptAllNull => !key.iter().all(Value::is_null),
        UniqueNulls::ExemptAnyNull => !key.iter().any(Value::is_null),
    }
}
```

3. Compute `RowEntries { partition, row_key, payload, secondaries, guards }` with owner-bearing guards. Validate against merged snapshot plus pending writes before changing buffers. Existing live owner other than the exact old row means UniqueViolation. An identical PK INSERT is still a violation. Old owner exceptions apply only to replacing that row. Allow reclaim of an owner retired in this cut. Missing metadata or malformed owner fails closed. Each changed guard must be a real OCC write. Handle tombstones, same-value delete then reinsert, key updates and partition moves. C4 reuses this logic.
4. For CREATE UNIQUE INDEX scan stable rows under C3, build canonical guards and check duplicate using transaction read-your-writes or a hash set of exact guard bytes. Avoid scanning a growing vector. Nonunique builds keep no seen set. On error discard the entire build, publish no metadata. Preserve one logical atomic commit. Bound workspace by a configured budget and return an explicit resource error before exhaustion. Do not silently chunk into independently visible index fragments.
5. Add a test-only consistency checker rebuilding expected entries from row payloads and comparing both directions to actual row keys, secondaries, guards, catalogs and partition placement. Report missing, duplicate, stale and dangling entries separately, allowing only recorded retired-owner debt. Keep old uniqueness scan as an assertion in tests until this checker passes every scenario. Remove hot redundant range scans only after proof. Never let “index disabled” bypass constraints.
6. Test matrix for `(1,NULL)`, `(NULL,1)`, `(NULL,NULL)`, `(1,2)`, repeated PK values across partitions, primary alias dictionary, secondary uniqueness, duplicate in one INSERT, update collision, rolling back to savepoint, failure halfway through backfill, simultaneous same-guard commits, drop and recreate index, retire/reuse guard, hidden IDs and reopened file. For each verify result, exact error category, row set, physical entry counts and consistency checker.


**Gate**. Recreate each fixture from SQL, commit, close, reopen twice, verify rows and the full physical checker, then run C1 crash cases with this format. Exercise hidden ID and sequence continuation. Never open a previous benchmark's database as a correctness baseline.
