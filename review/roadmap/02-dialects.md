# Keep the engine usable from a second protocol

[Queue](../../ROADMAP.md) · [Baseline](fixture-baseline.txt) · [Storage contract](05-format.md) · [Prepared execution](06-performance.md#p2)

## Diagnosis

The storage implementation is already reusable. `core/src/types.rs` is a workable shared set of signed integers, fixed decimals, floats, UTF-8 strings, bytes, booleans, timestamps and NULL. `DbError` has both Oracle and MySQL number helpers. The main coupling is in SQL and the public facade. Adding a MySQL socket alone would expose wrong results. The embedded `SessionConfig::mysql()` already selects a parser, lowercase names, empty strings and autocommit. Existing tests cover a few LIMIT, sort and DML cases.

I ran the same database through both sessions. Oracle `items` was missing to MySQL, which could then create a second `items`. With rows `(1,10),(2,NULL)`, both `ORDER BY v` and `ORDER BY v+1` returned IDs 1,2. `SELECT ? AS x FROM items WHERE id = ?` with [42,1] returned no rows. `NVL` worked there while `IFNULL`, `NOW()` and `START TRANSACTION` failed. Empty strings and a simple bound LIMIT query worked. These are separate tests. After fixing shared names, stop creating the second table in the same schema in the probe.

## D1

1. In `crates/trixdb/Cargo.toml` make TNS opt-in and apply the [facade decisions](api.md). Move the server dependency behind the feature. Gate the re-export and both serve methods in `src/lib.rs` with `#[cfg(feature = "tns")]`. Add the corresponding crate-level cfg to all four `tests/network_*.rs` and gate wire examples. Audit doctest links. Drop unused normal Tokio dependencies only after checking feature resolution.

```toml
[features]
default = []
tns = ["dep:trixdb-server-tns"]

# Replace the server dependency in the existing dependencies table.
[dependencies.trixdb-server-tns]
workspace = true
optional = true
```

2. `cargo tree` must show no normal dependency on tnswire, TLS or Oracle driver for the embedded-only facade. Check packaging separately. Cargo resolves optional workspace paths while reading manifests. A standalone distribution still requires a resolvable version for sibling packages. Keep current sibling paths for development. Do not claim checkout independence solely from this feature.
3. Add `trixdb-sql/src/dialect/{mod,oracle,mysql}.rs`. Use plain value types and a closed match over the two existing dialects. No dynamic dispatch per cell. Resolve semantics at parse/bind time. Retain `SessionConfig` constructors and explicit user overrides. Add a fingerprint consisting of dialect, normalized default schema, empty-string mode and semantics version. Include any later collation, time zone, mode or schema option affecting compilation. Keep mutable autocommit in session state.
4. Move the two code lookups to dedicated core mapping functions per [the API decisions](api.md). Exhaustively update both for new cases. SQL returns structured errors including object, category, source position and commit certainty where applicable. Adapters choose vendor text, status flags, SQLSTATE, transport handling and authentication. Never parse display strings to choose a code. Reshape `ColumnMeta` and P2 result descriptors together. Avoid duplicate metadata that can disagree.
5. Test a fake second frontend directly against `Session` with no wire feature, including query, zero rows, mutation, rollback, failed commit and unsupported statement. This is the boundary test for a future adapter. No MySQL networking dependency or new proxy in this program.

```rust
// Compile-time decisions. Execution consumes these lowered values.
enum NullPlacement { First, Last }
enum ConcatMode { EmptyIfOneNull, PropagateNull }
enum UniqueNulls { ExemptAllNull, ExemptAnyNull }
struct BoundSort { slot: usize, descending: bool, nulls: NullPlacement }
struct ParamSlot(u32); // zero-based
// Persistent semantics must use stable versioned tags, see K1.
```

| Layer | Owns | Exclude |
|---|---|---|
| Protocol | Login → principal, schema mapping, client parameters, encoding, fetch and close, vendor status | Deciding if SQL returns rows or silently approving unsupported SQL |
| Dialect modules | Parser choice, recognized syntax, builtins, identifier/empty-string rules, implicit conversions, DDL boundaries, pseudo-columns and dictionary providers | KV, network, login and transaction coordinator |
| Binder/optimizer | Typed column and parameter slots, result description, equality domain, sort flags, access proofs | Execution-time SQL text rewriting |
| Execution | Shared operators, typed scalar operation, checked conversions, mutation and transaction semantics | Oracle login, client persona, MySQL flags or SQLSTATE |
| Catalog | Durable object identity, creator context, column/constraint rules, key layout | Session cache, current wire user's preferences |
| Storage and core | Types, errors, ordered bytes, commit/recovery and snapshots | SQL syntax and dialect switches in KV |

```powershell
python -B review/roadmap/check.py root 180 tree -p trixdb --no-default-features -e normal
python -B review/roadmap/check.py root 300 test --locked -p trixdb --no-default-features
python -B review/roadmap/check.py root 900 test --locked -p trixdb --features tns -- --nocapture
```

## D2

**Invariant** Every placeholder occurrence has a slot before the planner visits any expression. Join pushdown, projection pruning, binder cloning, statement reuse and constant folding cannot change that slot. No cursor-like “next parameter” in `expr.rs`, `simple_plan.rs`, DML or plan instantiation.

1. Add `params.rs` with `BindLayout { occurrences: Vec<Occurrence>, arity: usize }`. Each occurrence holds an original byte range, label kind and zero-based slot. Retain immutable original SQL. Preserve Oracle embedded `:1` = slot 0, `:2` = slot 1 even in reversed order. Reject `:0`, overflow and pathological indexes before allocating. Named binds reuse the first lexical occurrence, case-fold unquoted names and preserve quoted names. `?` gets one new slot per occurrence. Reserve all explicit numeric positions first then assign free slots left-to-right for names and anonymous occurrences. Document that sparse embedded numbers require a slice through the largest slot. Preserve/lower existing dollar-number support consistently if accepted by that parser. Reject unsupported forms with positions. Use bounded checked arithmetic, e.g. at most 65,535 slots. W2 supplies an authoritative wire layout for compacted lists, including repeated and OUT binds. It supersedes the embedded numbering rule for that call.
2. Use the pinned sqlparser 0.62 tokenizer with locations for each dialect. Split only on real statement delimiters. Preserve comments and quoted strings. Keep byte offsets via a tested line/column-to-byte map handling UTF-8 and CRLF. Recognize `Token::Placeholder` and Oracle colon plus identifier/number tokens in supported value positions. Do not consume assignment operators, embedded text or dialect operators. Validate syntax first if a token has multiple meanings. Combine recognized spans into placeholder tokens in the **token stream**, preserving location. Never splice parameter values into text. Use an internal occurrence ID, independent of SQL spelling, and ensure users cannot inject internal IDs. Check each parsed occurrence maps exactly once and each AST placeholder resolves. Reject ambiguous layouts before executing.
3. Pass tokens to `Parser::new(dialect).with_tokens_with_locations(tokens).parse_statements()`. Map placeholder expression to slot by occurrence ID during lowering. Preserve original labels for descriptions and errors. Until Q2 removes sequence preprocessing, keep its transformed locations mapped, or bypass optimized path and re-tokenize the transformed statement with the same verified occurrence order. Limit Oracle DDL workarounds to Oracle and reject parameters in stored view/default definitions. For token transformations maintain a source map. Never serialize and reparse the entire AST to renumber parameters.
4. Change `expr::Binder` to bind `BoundExpr::Param { slot, expected }`. Compile simple operands from the same layout. Eliminate `simple_plan::placeholder_index`'s separate allocator. Pass slots through expressions in WHERE, projections, LIMIT, joins, UPDATE SET, INSERT tuples, RETURNING and subqueries. Direct execution can resolve an already assigned slot to the current bind on instantiation until P2. Store no actual values in a cached plan. Verify arity and input conversion before any engine side effects. Preserve current multi-statement API where supported. For bound multi-statement strings without a defined parameter convention return an explicit error before executing any part.
5. In `tests/parameter_order.rs` run these native, generic, optimized and later prepared twice with different values. Include empty matches so success requires the correct row content. Use `items(id INT PRIMARY KEY,v INT)` seeded with `(1,10),(2,20)`.

```sql
SELECT ? AS x FROM items WHERE id = ?;                -- [42,1] => [[42]]
SELECT ? + v FROM items WHERE id = ?;                -- [3,2] => [[23]]
UPDATE items SET v = ? WHERE id = ?;                 -- [31,1] => one, id 1 now 31
SELECT :2,:1,:2 FROM dual;                           -- [5,8] => [[8,5,8]]
SELECT :x,:x FROM items WHERE id = :id;              -- [42,1] => [[42,42]]
SELECT '?' AS s, ? FROM items /* ? */ WHERE id = ?;  -- [7,1] => [['?',7]]
```

Also cover nested SELECT, predicates pushed into multiple scans, quoted aliases with punctuation, one non-ASCII character before a bind, repeated literal strings, semicolon in a comment, missing/extra parameters and a NULL first execution followed by integer and decimal. Reject malformed spans, zero and overflow, and leave session usable after rejection.

## D3

**Policy choices for this project**. Shared ordinary objects are useful when clients use different protocols. Use a deterministic embedded name policy. MySQL's [identifier rules depend on platform and configuration](https://dev.mysql.com/doc/refman/8.4/en/identifier-case-sensitivity.html). This project's shared subset deliberately uses one policy across hosts.

1. In `ident.rs` fold ordinary identifiers to the current Oracle uppercase canonical spelling in both dialects, including schema, aliases, index, sequence and column references. Preserve exact Oracle double-quoted identifiers. Fold MySQL backtick identifiers like its ordinary names for this subset. Require explicit Oracle syntax to reach exact mixed-case Oracle objects. Keep original spelling for output labels. Distinguish default schema config from already resolved catalog names. Never normalize canonical names a second time. Reject duplicate canonical names at DDL time. Add tests for reserved words, same names in two schemas, quoted mixed case and a case-fold collision. Update any old lowercase-only tests with a note about the chosen identifier policy.
2. In `parser.rs` dispatch to separate parser paths before Oracle EXPLAIN normalization, hidden ROWID preprocessing, interval partition extraction, partition-DDL fallback and sequence option reordering. Reject Oracle-only syntax in MySQL even if sqlparser accepts it. Move Oracle dictionary resolution from `virtual_tables.rs` behind a provider chosen by dialect. Generic dual/no-FROM is a one-row constant source. Keep hidden row identity internal to storage. Gate Oracle spellings at bind time. In `planner.rs` split `with_rownum` into independent `owns_selection` and `needs_rownum`. Disabling ROWNUM must still apply WHERE exactly once. Test `SELECT 7 WHERE 1=0` returns no rows and `SELECT id FROM items WHERE id=2` filters in both modes. Never inject a fake visible column that shadows a real column.
3. Implement a builtin registry per dialect. Map function names to typed primitives once. Oracle keeps NVL, SYSDATE, SYSTIMESTAMP, TO_DATE, ROWNUM, sequence syntax and its dictionary. MySQL recognizes IFNULL (two arguments) and NOW() (one stable UTC statement instant under the current timestamp domain). Reject unsupported precision explicitly. MySQL `NVL` fails, and a user column named `sysdate` resolves normally. Keep COALESCE common. Oracle concatenation treats one NULL as empty, two NULLs as NULL. MySQL CONCAT propagates NULL. Reject unsupported MySQL `||` until a SQL mode defines it. Centralize implicit conversion decisions. Expose unsupported coercions instead of guessing through a string. Test empty literals, empty binds and computed empty values including wire conversion limitations.
4. Resolve ORDER BY once. Honor explicit placement where syntax permits. Default Oracle ascending last, descending first. [MySQL ascending first, descending last](https://dev.mysql.com/doc/refman/8.4/en/working-with-null.html). In both executors handle NULL ordering before applying direction to two non-null values. Require index ordering proof to include null placement, direction and collation, otherwise sort. Test `v`, `v+1`, multiple keys, reverse order, LIMIT, and index/no-index. Use ID as a stable final key.
5. At K1 persist creation dialect, schema, empty-string and conversion policy, collation and version for stored expressions and views. `catalog::ViewDef.query_sql` and `ColumnDef.default_sql` must never silently rebind under the caller's language in `planner.rs` and `dml.rs`. Bind with the definition context, verify object identity and columns after DDL. Keep caller authorization separate. Same table constraint behavior in either session, including K3 NULL policy. Store text as supplied after caller expression normalization and assignment checks. Reading a stored empty string never mutates the row. Oracle protocol may lose that distinction. Document this edge and avoid equating empty and NULL in physical keys.
6. Move transaction control dispatch before `Session::ensure_txn`. Use one explicit state machine in `session.rs`. Remove blanket `SET TRANSACTION` success from TNS. An unsupported clause must fail without changing active state. Reject unimplemented MySQL syntax and modes, including unsupported transaction characteristics. Keep ordinary Oracle implicit DDL commits.

```text
session = { configured_autocommit, scope: Idle | Implicit | Explicit, txn? }
effective autocommit = configured_autocommit && scope != Explicit
START TRANSACTION (MySQL) -> finish active transaction first, enter Explicit
ordinary statement -> start storage snapshot lazily, use statement undo
successful autocommit statement -> finish txn even for SELECT (cursor pins its own cut)
failed autocommit statement -> roll back that txn, report error
failed explicit statement -> undo only statement unless transaction is invalid
COMMIT or ROLLBACK -> finish, return Idle, preserve configured_autocommit
SET autocommit=1 from 0 -> commit first, then update flag only on success
SET autocommit=0 -> change session setting, no eager transaction
supported persistent DDL -> commit previous work first, own schema transaction,
                            commit schema on success, roll back schema on failure
unknown commit -> invalidate session, no automatic retry
```

Test two clients with a fresh observer transaction per read. Insert, observe visibility before and after commit/rollback, repeated START, autocommit restoration after explicit scope, DDL failure and failed statement inside a transaction. [MySQL transaction reference](https://dev.mysql.com/doc/refman/8.4/en/commit.html). Defer temporary tables, savepoint variants and modes outside the declared subset.
7. Add `tests/dialect_matrix.rs` exercising both modes on the same database in both directions, with reopen, prepared handles, matching schema and unsupported errors. Keep Oracle tests green. Add checked-in support matrix with exact type limits. Current signed Int64, rust_decimal capacity, UTC microseconds and binary string comparisons cannot represent all unsigned 64-bit, arbitrary precision, collations, zero dates or timezone-bearing values. Reject lossy input and incorrect metadata. Defer these extensions to explicit type/format work backed by a concrete client workload.

**Handoff for a later MySQL adapter**. Future crate depends on SQL/core, consumes P2 session outcomes and descriptions, maps bound parameters and records statement IDs per connection. It will need prepare/execute/close, transactions, affected rows versus matched rows, generated ID, warnings, charset and status. Keep those semantics available as neutral data. Never claim AUTO_INCREMENT by returning the hidden row ID. The present acceptance test is the embedded two-dialect suite plus a fake frontend with TNS disabled.
