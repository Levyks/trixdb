# Engine architecture and public contracts

[Roadmap](ROADMAP.md#architecture) · [Storage](STORAGE.md) · [Measurements](PERFORMANCE.md)

This is the target design. Code sketches describe ownership and lifetimes. Reuse sound existing types and replace incomplete ones in place. A path is complete when the embedded API, both listeners and stored invocations all use it and its predecessor is gone.

## Where the work runs

`trixdb-engine` owns the session and everything that happens to it: login, rights, admission, the [execution driver](crates/trixdb-engine/src/execution.rs), the statement cache, [batches](crates/trixdb-engine/src/batch.rs), procedures, triggers and [schema commands](crates/trixdb-engine/src/schema/mod.rs). `trixdb-sql` is a compiler. It implements the ports of [trixdb-compiler-port](crates/trixdb-compiler-port/src/lib.rs) and returns typed programs. It holds no session and starts no transaction. The facade and the listeners compose the two.

One driver runs text, prepared, batch, trigger and routine statements. It admits, authorizes on one catalog cut, opens the statement frame, executes, retries what a concurrent commit overtook, and publishes receipts once. A definition change runs in a transaction of its own under exclusive schema admission and claims the write intent of every table it changes.

A stored definition carries a [creation context](crates/trixdb-catalog/src/creation.rs): dialect, schema, settings and whether its author had TrixDB's extensions. Its text compiles in that context for every later session.

The depth of a syntax tree is bounded in [one place](crates/trixdb-sql/src/frontend/shape.rs), right after the parser. Everything after it may recurse.

Trace a prepared SELECT, DDL, a trigger-driven write, a failed COMMIT and a partially read result when changing this. For each, identify who acquires a snapshot, resolves names, authorizes, allocates, owns undo, runs callbacks, publishes and encodes the result. Treat a second owner or an ambient session lookup as a defect.

## Dependency direction

| Component | Owns | Forbidden dependencies or responsibilities |
|---|---|---|
| `trixdb-core` | Checked scalars, domain specifications, portable identities, neutral faults, limits | Parser, session, storage, runtime, vendor error tables |
| `trixdb-syntax` | Lexer, syntax tree and parser of both dialects, spans, depth limit | Names, types, vendor error numbers and session state |
| `trixdb-catalog` | Versioned objects, grants, dependencies, definition metadata, immutable lookup | Text parsing, execution and physical IO policy |
| `trixdb-storage` | Ordered bytes, snapshots, transaction validation, durability, lifecycle | SQL, row projection, catalog name resolution |
| `trixdb-rowstore` | Row, index and guard encoding, typed visits, validated conversions | Statement policy and wire behavior |
| `trixdb-ir` | Owned commands, typed expressions and relations, effects, descriptors | Parser nodes, engine/session handles, I/O |
| `trixdb-planner` | Properties, legality, cost, compiled physical strategies | Syntax, session globals, runtime mutation |
| `trixdb-executor` | Operator state, row visits, budget, cancellation and instrumentation | Parser, listener, transaction publication |
| `trixdb-compiler-port` | Parser-independent compilation requests, programs, read-only ports and profile contracts | Parser, session ownership and execution |
| `trixdb-sql::frontend` | What both frontends need over the parser's trees and tokens | Vendor rules, runtime session ownership and catch-all re-exports |
| `trixdb-sql::dialect::{mysql,oracle}` | Native syntax extensions, builtins, settings policy, diagnostics, dictionary presentation and stored grammar | The other dialect's parser and runtime state |
| `trixdb-sql` | Compile original source with the requested frontend, bind, request planning, return owned programs | Database handles, admission, execution, commit or mutable session |
| `trixdb-engine` | Session, prepared validity, ACL, DDL application, mutation, invocation, cursor and transaction lifecycle | Direct parser, SQL implementation, dialect crate or adapter imports |
| `trixdb` and servers | Composition, public types and transport adapters | Alternate planner, SQL rewriting or independent rights checks |

The SQL compiler and both dialects share one Rust crate so the release build can share generated AST traversal, cloning and destruction code. Keep the dialect modules independent of each other and the shared frontend independent of both. The module graph checks these imports inside the compiler. Consumers of the former frontend packages can use the module paths above. Listeners use the SQL composition and diagnostic entry points only.

Use dependency inversion. Define the compiler port below both compiler and engine. Compose its implementation in the facade and listener composition root. Keep parser-aware helpers separate from the port crate. A runtime request carries only immutable settings and a catalog view. Return dialect policy as typed operations, handled by the shared engine or explicit profile services. Never execute strings constructed by pretty-printing a plan.

```rust
// Illustrative port. The output cannot borrow the request.
trait Compiler: Send + Sync {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault>;
}
struct CompileInput<'a> {
    source: &'a Source,
    catalog: &'a dyn CatalogRead,
    context: &'a ResolutionContext,
    parameters: &'a [BindType],
}
enum Command {
    Query(RelId), Mutation(MutationPlan), Schema(CatalogDelta),
    Access(GrantChange), Session(SessionChange), Transaction(TxnAction),
    Invoke(Invocation),
}
```

Move in dependency order. Extract request, result, failure and dependency types first. Convert lexical, relational and stored lowering to produce owned commands. Move preparation and cursors, then session, admission and mutation dispatch. Move creation-time compilation out of trigger execution. Wire clients through the facade and delete SQL runtime exports. Tighten package, module, transitive dependency and public export checks in the same changes. Add failing graph fixtures for an engine importing a dialect, a parser hidden behind a re-export, a listener constructing SQL execution state and a runtime entering the memory-only closure. Check real calls alongside graph output.

## Parser and compiler responsibilities

[`trixdb-syntax`](crates/trixdb-syntax/src/lib.rs) lexes and parses both dialects into one tree. Only the SQL frontend depends on it. The engine and everything below the compiler port consume resolved operations.

The crate replaced a general parser for three reasons. The tree holds only what TrixDB executes. Each dialect's grammar is read as written instead of being respelled first. The parser's cost is under our control, so a token borrows the text, a short name or number stays inline, and only tree nodes allocate. A refusal carries a neutral `Rule` or a position. The frontend turns it into the vendor's diagnostic.

| Stage | Reuse first | TrixDB owns |
|---|---|---|
| Lex and parse | `trixdb-syntax` tokens, spans, `Parser` cursor, tree and visitors | Session modes, original bind occurrences and diagnostics |
| Stored languages | Existing SQL expression and statement parsing inside language-specific blocks | Block structure, declarations, scope, control flow, handlers and creation settings |
| Bind and lower | Existing catalog resolution, domain checks, expression arena and relational and mutation lowering | Typed references, access requirements, effects, descriptor, dependency stamps and original spans |
| Plan and run | Existing planner, query and mutation programs, operator implementations | One immutable executable program per valid shape and independent per-execution state |

For each hand-written scanner, statement splitter, synthetic SELECT or fallback dialect, extend `trixdb-syntax` first. Cover escaped delimiters, comments, nested statements, placeholders, malformed trailing tokens and multibyte source locations. For scalar fragments require complete consumption. Where a vendor grammar stays outside the crate, isolate it in the owning frontend and test the nearest valid and invalid forms. Never format an AST to execute it again.

### Proving the compiler is connected

Start with a real prepared `SELECT name FROM people WHERE id = ?` and its Oracle bind equivalent. Trace public prepare through the injected compiler, existing binder and planner, then engine open, executor and storage. The output must carry typed operations sufficient to execute without a parsed tree, compiler downcast or SQL replay. Original source may remain for diagnostics, stored definitions and explicit invalidation. A statement category, empty output list or parser tree hidden in `Any` cannot stand in for a query plan.

1. Through the normal composition root, count actual compiler and lowerer calls. Inject a distinctive compile failure and assert that public preparation fails before effects. Restore the real compiler, check output metadata before fetch and execute with two keys returning different values. Include a missing table and wrong bind shape.
2. Reuse that path for the [stable execution proof](#prepared-execution). Derive settings, collation, privileges, dependencies and validity from the actual pinned context. Demonstrate a cache hit, a settings change and a schema or access change. Exercise both listeners and embedded sessions.
3. Repeat the connection proof for writes, schema changes, access changes, session and transaction control and invocation. Commands must contain resolved targets and operands. Remove parallel command classifiers and old execution paths after migration. Keep tests that fail if a caller bypasses the port.
4. For triggers, distinguish compilation during CREATE from lazy loading after reopen. Instrument both. Reuse the catalog's generation-scoped trigger index and cache body compilation per definition. Count index builds separately from body compilations. Repeated writes with many unrelated triggers must avoid rescanning all definitions. Test replacement, drop, reopen and a valid target header with an invalid body. Check that a failure stays scoped to the affected table and event.

## Binding and planning

1. Preserve the original source buffer, statement ranges, byte spans and quoted spelling. Assign bind slots by lexical occurrence and native repeated-name rules before rewrites. Keep a mapping from generated nodes to original spans. Validate UTF-8 boundaries, offsets, recursion, depth, node count and overflow. Preserve headings independently from expression identity.
2. Finish the [arena](crates/trixdb-ir/src/expr/arena.rs). Distinguish `ExprId`, `RelId`, `InputSlot`, `OutputSlot`, `OuterSlot`, `ParamId`, `DomainId` and persisted object IDs. Use checked conversion at allocation. Keep compact postorder offsets where useful. Associate type, nullability, evaluation scope, effect set and span with every node. Lower scalar, EXISTS, IN and quantified subqueries to relation IDs with explicit correlations and cardinality checks.
3. Validate before optimization and after rewriting. Reject out-of-range references, accidental cycles, inconsistent domains, capture of unavailable slots and wrong result shapes. Bind recursive CTEs via explicit seed, work table and step. Verify set operations, lateral dependencies, grouping, windows, hierarchy, pivot, locks and DML sources. Fuzz invalid IR without touching storage.
4. Infer required columns, candidate keys, equivalences, delivered order, bounds, distinctness, nullable sides, volatility, possible errors and read/write sets. For a left join, null-extend the right slots and retain a left key only with a proof of at most one matching right row. For UNION ALL discard uniqueness without a disjointness proof. Statistics influence cost only. Treat unproved facts as unknown.
5. Use legality checks before predicate pushdown, join reordering, decorrelation, CTE sharing, limit propagation or constant folding. Preserve evaluation count, NULL, observable errors and row locks. Compare original and rewritten plans on empty inputs, duplicates, overflow, throwing casts, volatile functions and nested outer joins. Keep forced strategies for [experiments](PERFORMANCE.md).
6. Order inner joins on the bound plan ([join_order.rs](crates/trixdb-sql/src/frontend_compiler/join_order.rs)). Equalities of WHERE join as those of ON do. Row counts come from statistics, or from the shape of the stored tree without them. The written order stays unless another is clearly cheaper. The costs live in [join_cost.rs](crates/trixdb-executor/src/join_cost.rs), which the executor shares.

A plan is a first guess. A join that probes an index goes on as a hash join once probing has cost as much. A probe along the inner primary key also reads what follows, so an outer side in that order reads the inner table once. An `IN` or `EXISTS` with few keys reads only the outer rows they name.

## Prepared execution

The current [program builder](crates/trixdb-sql/src/frontend_compiler/program.rs) can clone an expression and recursively reconstruct children via `to_expr()`. Repeatedly copying nested slices risks quadratic work on skewed trees. Remove that behavior and execution-time constant folding from stable hits. Measure visited nodes and copied bytes on balanced and skewed expressions at increasing depths.

```rust
struct Program {
    validity: Validity,
    command: Command,
    expressions: Arc<ExpressionArena>,
    operators: Box<[OperatorSpec]>,
    output: Arc<[ColumnDesc]>,
}
struct Execution {
    program: Arc<Program>,
    frame: SlotFrame,
    states: Vec<OpState>,
    read: FrozenReadView,
    budget: QueryBudget,
}
```

- Compile constants once. Compile parameters, captured values, statement clocks and volatile calls into slots or instructions with explicit evaluation points. Allocate a child frame per correlated invocation. Keep positions, hash tables, match bits, offsets and pending output local to each execution. No thread-local current statement.
- Validate engine identity, profile, schema/search path, settings, collation version, time zone, NLS, parameter types, rights context and object generations including failed lookups. Check against the actual pinned read view, again after refresh. Retain a conservative generation check until narrower dependencies are proved. Reauthorize every invocation. Preserve descriptor stability or demand a reprepare before effects.
- Compile guards for NULL, exact conversion, fractional ranges, contradictions, collation, skew and dynamic limits. Bound variant count and memory. Retain PK, unique, covering, pruning, residual, selective decode and early stop paths. A guard miss selects a verified generic plan and increments a reason counter. Exercise temporal binds, session functions, subqueries and MERGE.
- Charge source, normalized aliases, plans, backing arrays and specializations once per retained allocation. Reserve before growth. Account replacement, reset, invalidation, eviction and handles outliving the cache. Enforce byte and entry limits independently. Expose pinned and evictable totals.

**Acceptance.** On 10,000 valid executions of a stable shape, count one compilation, zero repeat parse/bind/lower/fold and correct changing values. Repeat with two sessions, overlapping cursors and concurrent invalidation. Compare generic and specialized outputs including diagnostics, phase, rows touched and effects. Force foreign handles, revoked access, shadow creation, type and descriptor change and same-name recreation.

## Semantic invariants

Use a single resolved domain contract for assignment, conversion, comparison, ordering, hashing, joins, DISTINCT, grouping, FK guards, ordered keys and probe bounds. Distinguish SQL predicate equality from grouping equivalence and unique-key NULL policy. Equal grouping values require equal hashes. For order-compatible non-NULL values compare the sign of the semantic ordering with the lexicographic order of encoded keys. Use a residual or reject an index strategy where equivalence is incomplete. Version any changed persisted representation.

Evaluate BETWEEN's operand once. Combine the two comparisons with SQL three-valued AND before negation. `10 NOT BETWEEN NULL AND 5` is true. Pair evaluator tests with planner null-rejection tests for each nullable position, NOT, outer joins and guarded errors. Exercise old encodings, mixed numerics, empty strings and collation ties through full decode, projection, scan and index-only reads.

## Session and transaction lifetime

Model authenticated identity, effective authorization stack, current schema, definition context, transaction, statement savepoint and cursor as separate state. Admission checks apply to text, prepared, batches, procedure calls, dynamic SQL and both protocols. Reject invalidated credentials and read-only effects before sequence, DDL, trigger or data changes. Recheck rights for cached object IDs. Implement a single visibility service for dictionary rows, SHOW and direct access.

A transaction guard owns a specific transaction epoch. Reject a statement that would implicitly end its protected transaction before dispatch, or expose a documented explicit transition. Never report successful rollback of an earlier committed epoch. A failure rolling back a statement or releasing a savepoint poisons the scope until recovery. Track active, committing, committed, rolled back, failed and outcome-unknown distinctly. Follow [publication rules](STORAGE.md#commit-and-publication).

A cursor retains its descriptor, read cut including own writes, evaluation frame and cancellation ownership. Later calls cannot rebind its inputs. Specify behavior at commit, rollback, session reset, shutdown and early close for each API. Test lazy errors after the first row and abandoned handles. A template fork sees one committed cut and has independent catalog, counters, writes, locks, credentials and lifecycle.

## One write pipeline

Lower INSERT, UPDATE, DELETE, upsert, REPLACE, MERGE, multi-table, view and batch operations into typed target and branch programs. Define the ordering of effects per dialect in that program. Freeze candidate identities where changing a scanned key could revisit a row. Resolve defaults and generated dependencies in a checked order. Keep old/new images, trigger phases, lock intent, uniqueness, FK actions, index deltas, undo, RETURNING and counts in the same statement scope. Restrict retries to provably restartable paths before observable effects. Bound recursion and cascade cycles.

Test a later-row conflict, a trigger raising after a cascade, concurrent parent deletion, moving keys and partitions, a self-select and cancellation during RETURNING. Inspect final data, indexes, trigger log, sequence effects, warnings, affected counts and transaction usability. Require the same internal pipeline for all callers.

## Application and transport boundary

Expose a synchronous builder, explicit profile selection, authenticated login, checked parameter layouts, typed nullable values, borrowed row getters, owned collection with bounds, streaming, transaction guards, cancellation and shutdown. Document defaults and costs. A scalar helper checks width and cardinality, reads at most two rows for cardinality and propagates a late failure. Separate command results, result sets, diagnostics and commit receipts. Allow matching application errors without parsing rendered messages. Remove duplicate builders, temporary aliases and leaked internals. Compile external examples for memory, reopen, login, typed NULL, two cursors and rollback.

Adapters negotiate capabilities, authenticate, decode, invoke, apply backpressure and encode. Compile encoders from descriptors and negotiated capabilities. Bound outstanding sessions, handles, workers, rows and bytes. Count queued workers before submission. Release only once actual work settles. Carry one absolute shutdown deadline through transport and worker settlement. Test zero grace, blocked sends, reader disconnect, panic before final packet and a worker still able to commit. Report outstanding work honestly. Never branch on a driver name to change semantics.

### Transport qualification

Treat plaintext listeners as an explicit current limitation. Inventory encrypted-transport requirements separately for the MySQL and Oracle clients. Specify supported negotiation, authenticated peer identity, configuration errors and downgrade refusal. Implement required secure transports in the optional adapters without adding a runtime to the core. Where a deployment relies on an external tunnel, state that dependency in the claim and test the complete deployment. Never advertise an unimplemented security capability. Keep unrestricted development identities loopback-only and opt-in. Exercise pre-bound sockets, mapped addresses, missing verifier, stale account, role-only login, password change and failed bootstrap atomicity.

Fix malformed parameter parsing and oversized execute allocation at the decoding boundary. A panic catcher or a second outer count check is defense in depth. Validate declared counts against available bytes and checked retained capacity before creating a buffer. Keep raw malformed-frame regressions through the real listener. Verify a second connection remains usable and a failed response cannot look like completed rows.

## Shared database contract

Persist immutable definition language, creation settings, object IDs, spelling, domain IDs, dependencies, owner and rights mode for expressions, views, constraints, triggers and routines. Make missing legacy provenance explicit during migration. Preserve original bytes where required for diagnostics. Resolve callbacks under the definition's profile. Encode the result and outer failure under the caller's profile, preserving the nested cause.

Run Oracle→Oracle, Oracle→MySQL, MySQL→Oracle and MySQL→MySQL for each relevant version, including simultaneous listeners over the same database. No vendor server can serve as a reference for a mixed execution. Compare each native half to its real product and check the combined transitions with an independent model.

| Scenario | Required observation |
|---|---|
| Create quoted names, change schema, shadow or recreate objects | Stable resolution or explicit invalidation before effects |
| Write empty text, bytes, large decimals, offset times and collation equivalents | Stored domain preserved after reads, updates, rebuild and reopen. Unrepresentable conversions fail explicitly |
| Invoke definer and invoker routines through a view, revoke a nested grant | Correct identity at each step, no leaked authority after error, cancellation or pooled reset |
| Race FK insert and delete, rollback a trigger, commit through either listener | Same committed cut, constraints and visible effects on both sides |
| Keep a cursor open across DDL, retention, fork and index rebuild | Original cursor remains coherent or returns its specified invalidation. A new query sees the complete new cut |
