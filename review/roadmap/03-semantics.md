# Make query results independent of execution strategy

[Queue](../../ROADMAP.md) · [Current reproductions](../review_cases.rs) · [Observed results](../observations.txt) · [Typed keys](05-format.md)

## Q1

Perform the following in order. Convert the relevant `review_cases.rs` outputs to hard assertions in `trixdb-sql/tests/plan_equivalence.rs`. Use G0 controls and both backends. Keep the failing SQL in the test. Each bug has passed the old suite.

### 1. Bound columns and implicit joins

```sql
CREATE TABLE lft(k INTEGER, x INTEGER);
CREATE TABLE rgt(k INTEGER, y INTEGER);
INSERT INTO lft VALUES (1,10);
INSERT INTO rgt VALUES (1,11);
SELECT x,y FROM lft JOIN rgt USING(k);
SELECT x,y FROM lft NATURAL JOIN rgt;
SELECT x,y FROM lft JOIN rgt ON lft.k=rgt.k;
```

All three must produce exactly `(10,11)`. In `planner.rs` the usage visitor runs before the synthetic equality exists. Disable projected decoding on both sides of USING/NATURAL, including nested joins, first. Then bind an explicit logical join with equated slot pairs, output slot mapping and residual. Compute needed slots backwards from output, ON, USING, NATURAL, residual, GROUP, HAVING, ORDER BY, aggregates, row identity and partition routing. Retain hidden inputs until their last consumer. SELECT * should expose a common USING key once, with correct outer-join value. If unsupported, reject the form at bind time rather than fabricating a result. For unsupported join shapes keep full decode. Remove the temporary disable only once all dependencies are represented.

Instrument `decode_row_projected` test builds with a presence bitmap at the row accessor. A read of an omitted slot fails even if its placeholder value is NULL. Compare aliases, same-name non-key columns, repeated keys, NULL keys, no shared columns, empty sides, chained joins and available outer joins under full/projected decoding. Match bag multiplicity, column labels and values.

### 2. Equality, ordering and hashing

Review `core/src/types.rs::cmp_sql/cmp_sort`, `sql/src/executor.rs::canonical_numeric_hash`, hash join, GROUP BY, DISTINCT, IN, sort and `storage/src/key_codec.rs`. Resolve **one comparison domain per bound operation across all inputs**. For integers only use i64. For exact integer/decimal use exact Decimal, normalized scale and one zero. For a mixed comparison requiring float promotion, promote both sides to finite f64. Apply that same domain to hash build and probe. A bare pairwise float promotion is unsafe as a transitive mixed-type grouping relation near 2^53. Coerce CASE, expression and union results to a common domain before grouping/sorting or reject incompatible types.

```rust
fn finite_hash_bits(x: f64) -> Result<u64, DbError> {
    if !x.is_finite() {
        return Err(DbError::TypeMismatch("non-finite float".into()));
    }
    Ok(if x == 0.0 { 0 } else { x.to_bits() })
}
```

Reject NaN and infinities from literals, binds, wire, arithmetic, casts and key creation. For defensive public value comparison use `None` for unordered NaN SQL inputs and define a consistent sort fallback placing all NaNs together last among numbers, before NULL placement. Preserve ±0 equality. For an untyped heterogeneous public total sort use a fixed representation rank with within-type total ordering, or a dedicated exact cross-type comparator. Choose fixed rank for mixed **numeric representations** if the public comparator cannot prove transitivity. SQL sorting must use the typed domain first. Document public behavior. Distinguish SQL equality (NULL unknown), grouping/DISTINCT (NULLs coalesce), join equi-keys (skip NULL) and unique enforcement (K3).

* Insert signed zeros into two BINARY_DOUBLE rows. GROUP BY yields one bucket with count two, DISTINCT one, self equality join four pairs, indexed equality two rows and a unique index build fails. Repeat with binds.
* Property-test reflexive and antisymmetric total sorting, transitivity, and equal ⇒ equal hash within each domain. Include negative decimals, trailing zero scale, ±0, 2^53 ± 1, i64 extrema and tiny finite floats. Use a deliberately colliding test hasher and compare true equality inside buckets.

### 3. Access proofs

`values.rs` assignment conversion may round. `rowstore.rs` may only narrow a scan when no true row can be lost. Introduce a single probe builder used by `simple_plan.rs`, `planner.rs`, DML, joins and partition pruning. Until K2, turn off unsafe NUMBER index probes and pruning where old keys may have mixed physical representations. Use fresh temporary databases for every test.

```rust
enum Proof {
    Exact,          // bound implies this one predicate for the scanned keys
    Superset,       // predicate implies bound, retain residual
    Unusable,       // no narrowing, evaluate on every candidate
}
struct Access {
    span: Option<KeyRange>,  // half-open bytes
    proof: Proof,
    predicate_id: usize,
}
```

1. Derive the evaluation domain of the original comparison. Validate the bound parameter without assignment rounding. Prove conversion order-preserving across the entire column. Allow exact same-domain values and exact integer → decimal. For narrow decimal scale require exact representability. If integer column compares to Float64, decimal compares to promoted float, bound is truncated, scale loss, overflow, unproved cast/collation, or operator unsupported, return Unusable. Keep residual. Retain the original comparison error if language conversion fails. Avoid “coerce then compare back” with a lossy domain.
2. Equality of a composite prefix scans `[prefix, successor(prefix))`. For a component K under fixed prefix P, ascending < ends at PK, ≤ ends at successor(PK), > starts at successor(PK), ≥ starts at PK. Here PK means concatenation P + encoded K. Cap both ends to the prefix range and handle no successor. Reverse operators once for descending keys. Account for excluded NULLs. Keep a residual whenever the span also covers NULL. Intersect proven AND bounds, preserve all unrelated predicates, and fall back on unproven OR. Never optimize LIMIT ahead of an unresolved residual. No directed rounding until separately proved.
3. Store consumed predicate IDs. Remove only exact predicates actually enforced by the chosen operator. Recheck re-bound values every execution. Compare SELECT, UPDATE, DELETE, joins and partition selection against forced scans. Use separate database forks for DML and compare post-state via full scans and forced index reads.

| Stored data | Probe | Required result with and without index |
|---|---|---|
| NUMBER(5,2) 1.23 | `= 1.234`, `< 1.234` | 0 then 1 rows |
| NUMBER(5,2) −1.23 | `> -1.234`, `<= -1.234` | 1 then 0 rows |
| INTEGER 9007199254740993 | `Float64(9007199254740992.0)` equality | Same as promoted full comparison, currently 1 |
| VARCHAR, timestamp and raw bytes | Exact prefix, next byte, NULL, extremes | Full result and order match |
| Composite ASC/DESC with repeated prefix | All equality and inequality operators plus residual | No false negative, no false positive |

### 4. Statement undo

`Session::execute` creates `__trixdb_stmt_N`. Transaction rollback-to keeps the named savepoint. Replace synthetic names with a private token recording undo length and user savepoint depth. On failure replay to the offset, pop internal frame and truncate statement-local conflict keys/deltas. On success remove internal frame while retaining undo required by earlier user savepoints. Preserve user rollback-to keeping its target. Release undo when no frame needs it. Use RAII or a pending-cleanup marker on session entry so a dropped async execution cannot leave partial writes usable. If rollback cannot be proved, poison that session and require rollback. Skip frames only for statements proven free of transactional writes and side effects.

Test 10,000 failing duplicate inserts in one transaction under a user savepoint that looks like an old internal name. Depth and undo length return to prior values each time. A successful insert followed by user rollback-to disappears. Test cancellation during multirow DML, failure on final tuple, explicit and autocommit. Ordinary rollback never reloads the catalog after C3.

## Q2

### 1. Omitted, DEFAULT and NULL

Replace “fill missing slots with NULL and run defaults wherever NULL” in `dml.rs`. Build an assignment map once, reject duplicate targets, preserve hidden-column policy, check tuple width before mutation. Use the following states even when an expression evaluates to NULL.

```rust
enum InputCell {
    Omitted,
    DefaultKeyword,
    Supplied(Value),
}
```

Evaluate ordinary defaults for Omitted and DefaultKeyword only. Without a default those produce NULL. A supplied NULL remains NULL. Oracle empty string normalized to NULL is still supplied. Reject unsupported `DEFAULT ON NULL` at DDL time until an explicit stored flag and behavior exist. Bind defaults once under creation context, evaluate per row, then checked column coercion, NOT NULL, constraints, routing and mutation. Apply to multi-values and INSERT SELECT. Test `(id INTEGER, v INTEGER DEFAULT 42)` with omitted, DEFAULT, explicit NULL, NULL bind, zero and 7. Expect 42,42,NULL,NULL,0,7. A NOT NULL column rejects supplied NULL. Cover post-reopen and cross-dialect invocation. [Oracle DEFAULT semantics](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/CREATE-TABLE.html).

### 2. Per-row sequence evaluation

Remove `rewrite_sequence_references` and its lexical helpers from `session.rs` after parity tests. Bind unquoted Oracle references in `expr.rs` to `SequenceRef { sequence_id, generation, op: Next | Current }`. Reuse the same resolution for expressions, defaults and supported insert/update forms. Validate syntax, object, permissions, expression context and input shape before any allocation. Reject unsupported grouped, DISTINCT, predicate or ambiguous contexts. EXPLAIN, prepare, descriptions, comments, quoted text and empty inputs consume nothing.

```text
for each qualifying logical row at the final sequence projection / DML point:
    for each distinct required NEXTVAL sequence in first-use order:
        value = await next_sequence_value_committed(id, generation)
        row_values[id] = value
        session.currval[(id, generation)] = value
    evaluate references using row_values first, then session.currval
    missing CURRVAL => structured error
    discard row_values before the next row
```

Collect required references from actual default choices and supported expressions. Avoid allocating for unused defaults. Keep asynchronous allocation at an operator boundary, outside synchronous scalar evaluation. Never execute a sequence twice through predicate retries or prefetch. Bind sequence identity against C3, revalidate before independent committed allocation, and keep session CURRVAL independent of user rollback. No duplicate allocation on cursor resume. Do not reuse dropped/recreated IDs.

Use `CREATE SEQUENCE s START WITH 11` and two qualifying input rows. `SELECT s.NEXTVAL,s.NEXTVAL,s.CURRVAL FROM t` yields `(11,11,11),(12,12,12)`. Next statement CURRVAL = 12, new session CURRVAL fails, rollback leaves next allocation at 13. Test insert defaults across two rows, explicit NULL, failure after allocation, supported update, concurrent allocation, CYCLE, negative increment, overflow and file reopen. [Oracle sequence pseudocolumns](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/Sequence-Pseudocolumns.html).

**Gate**. Run `trixdb-core`, `trixdb-storage`, all `trixdb-sql` and embedded tests. No plan-dependent differences for the supported matrix. Preserve a forced generic reference in tests after P2/P3.
