# Production integration through G20

One continuous implementation assignment on `v2`. Start from `1f7e57a` or its descendants. Work directly in the checkout. This page controls order, stopping and verification over earlier prompts. Read [CONTRACT](CONTRACT.md), [production traces](results/INTEGRATION.md), [the work record](results/THROUGH-G20.md) and each applicable full goal. The examples below identify defects and design constraints. All lettered requirements, including less convenient cases, remain in scope through F4. Stop before G21.

## Working rules

- **Source only throughout, including handoff.** Use Git, source searches and file edits. No Cargo of any kind, wrappers, metadata, tree, rustc, compiler services, formatters, linters, builds, tests, benchmark runs, servers, Docker, graph or progress checkers. Write meaningful regressions without executing them. Leave lockfile regeneration, compilation and empirical qualification to [stabilization](VERIFY.md). Fix visible type, lifetime, feature, API and logic errors now.
- Inspect branches, status and local work first. Preserve untracked files, committed corpus and lock, [opening recovery](results/RECOVERY-G04.md), baseline `b773fc0` with harness overlay, and the desktop [tnswire sibling](DESKTOP.md). If sibling work is needed, isolate and record its commit and reproducible patch separately. Commit coherent source changes locally as you go. No destructive cleanup, reset, push or publication.
- Keep the pure Rust, wasm and dependency bounds. Parse the original dialect directly. Keep parser ASTs and vendor policy out of shared execution, storage, catalog and core. Keep Tokio in the adapters and physical writes behind the commit coordinator. Preserve diagnostics, reference data and test intent. The [extraction map](results/EXTRACTION-MAP.md) supplies design decisions, with D6 and D9 suspended. Check its historical paths against HEAD.

## How to make design decisions

Time is available for the whole change. For a consequential choice, identify the invariant, competing designs, failure behavior, ownership and cost on the common path. Record the decisive tradeoff briefly in the corresponding production trace. Keep a simpler solution when it preserves the same guarantees. Reject shortcuts justified by file size, migration effort, earlier agent decisions or a checkbox. If a better design changes a sketch below, document how it meets the same contract.

- One authoritative owner per semantic decision and mutable state transition. Different physical strategies are useful when they share semantics. Use a trait at a real dependency boundary, keep internal types private and delete unused indirection. Move the mature algorithms and their callers together.
- This API has never shipped. Break it in place and migrate every consumer, including examples, features, tests, harnesses and drivers. Remove forwarding shells, dead implementations, compatibility aliases, duplicate registries, stale comments, phase tags and `v2` product names as you migrate. Preserve real file-format and protocol versions, durable upgrade support and user data. Keep campaign history in review documents.
- Inspect normal **and failure** paths. Reject unsupported operations explicitly before effects. No dummy identities, success on a no-op, guessed metadata, weakened assertions or test-only evidence paths. No per-row plan construction, avoidable full-row materialization, unbounded caches or blocking sleeps on runtimes. Separate structural cost from measured speed. Document any deliberate copy, cache key, synchronization or lifetime boundary that is non-obvious.

## 1. Start with the second prepared execution

Read [G05](G05.md), [G10](G10.md), [G15](G15.md) and [G16](G16.md). Trace `Database::session_with` → `Session::prepare` → `execute_prepared_inner` → `execute_statement` → `simple_plan::try_execute_direct_point` → `program_exec::execute_primary_key` → `execute_program` → `read_row_bytes_with`. Follow the result back through residuals, projection and fetch. Trace `generic_only` through `build_query_executor` on the same request.

At `1f7e57a` the point lookup really reaches storage. Yet `program_exec.rs` builds a synthetic all-column plan around the current key constants, hardcodes an exact-numeric comparison, supplies engine ID zero, empty dependencies and default runtime state, optimizes, lowers and allocates a program on execution. **Never cache that plan as-is.** The first key could become the next execution's key. Preserve the fast storage primitive and replace the per-call compilation in the real caller and consumer first.

Illustrative ownership and control flow, using existing types or replacing them in place. Avoid adding a second set of plan or cursor types merely to match this sketch.

```rust
// Immutable, reusable across executions with compatible pinned dependencies.
struct PointAccess {
    key: Box<[KeyPart]>,       // typed expression/parameter slots, ordered by PK
    decode: ColumnSet,         // projection + residual + any required hidden slots
    residual: Option<ExprId>,  // omitted only with an exactness proof
    output: Box<[ExprId]>,
}

// Pseudocode inside the production statement entry.
let cut = session.pin_statement()?;
let shape = layout.validate(params)?;
let program = prepared.resolve(&cut, shape, &controls)?; // compile only on miss
let frame = session.capture_execution(cut, params, cancel)?;
program.open(frame) // owns retained state until EOF, error, cancellation or drop
```

1. Resolve against the actual engine, pinned catalog, principals, settings, dependencies and typed layout. Keep conservative generation invalidation until complete. Reject foreign handles and incompatible descriptors before effects. Revalidate after refresh. Bound bytes, entries and specializations. Eviction must leave live cursors sound.
2. On a stable hit, bind key slots into reusable scratch, perform the proven lookup, decode required fields only and apply residuals and output exactly once. Keep transactional visibility, partition pruning, index-only reads and lazy fetch. Avoid an intermediate vector of rows for a single lookup. Reuse the same checked comparison, coercion, collation and key semantics for optimized and generic paths, including composite text keys and NULL.
3. Replace `expr/eval.rs::STATEMENT_EVAL` and `TypedNullGuard` ambient state with explicit execution state. Borrow values during synchronous use, own only what outlives the call. Pass a borrowed evaluation context recursively, including functions, aggregates, subqueries and DML. Give child calls explicit outer slots and separate mutable state. A paused cursor must survive statement return, another execution and permitted worker changes. Preserve per-execution and per-row evaluation timing.
4. Use the existing volcano operators as production implementations where sound. Finish scans, filters, sort, distinct, unique and covering ranges, joins, grouping, windows, hierarchy, locks and correlated subplans. Inspect `trixdb-planner::lower_plan` for lost hash keys and predicates. Ensure each emitted physical operator has a real implementation. Remove the partial parallel interpreter or subsume its useful specializations, migrate the rest of `simple_plan.rs` and retire template reconstruction. Keep forced-generic controls and honest instrumentation.

**First review checkpoint.** Write a regression that prepares once and alternates two keys with different payloads, a miss and a residual rejection, including a projected session value. Interleave two cursors, change schema/settings and exercise invalidation. Compare both strategies with independently specified expected results. Count compiles at actual lowering and access at storage. A stable second execution must use fresh values and add zero binds of the SQL tree, optimizations or lowerings. Commit the working source path and continue immediately.

## 2. Own writes and transaction settlement

Read [G12](G12.md), [G17](G17.md) and [G18](G18.md). Trace ordinary INSERT, prepared batch with late uniqueness failure, UPDATE, DELETE, MERGE, INSERT ALL, views, triggers and cascades. The executor's `publish_visible_row`, `remove_visible_row` and `rewrite_visible_payload` are physical primitives. Move the statement semantics from `dml.rs` and `session/execute.rs` into a shared mutation pipeline. Preserve checks, locks, visibility, guards, trigger order, counts, RETURNING, restart and undo. Keep optimized batches with a common semantic contract. Trace a late failure back to prior caller work, stats, temporary rows and locks.

Move real session, transaction, prepared and cursor ownership out of the SQL monolith. Reconcile `TxnState` with transaction fields, invalidation flags and pending commit ownership. Derive durability from actual settlement, retain waiter and lease ownership after cancellation, settle once, quarantine uncertainty and prevent recycling. Cover ordinary failure, unknown outcome, rollback failure and pool reset. Keep observable cleanup failure on drop without panicking.

In `crates/trixdb/src/lib.rs`, `SavepointGuard::release` currently sets only `settled`. Call the real session operation, track actual scope identity, keep storage undo and statistics synchronized and handle failure before disarming the guard. Use internal operations for savepoint creation and rollback too. Check release followed by rollback to the same name, duplicate names, nested guards, DDL, transaction-control SQL and implicit commits through stored calls. Prevent a guard from claiming another scope's result.

## 3. Protect persisted data and isolate language policy

Read [G08](G08.md), [G10](G10.md), [G11](G11.md), [G13](G13.md) and [G14](G14.md). Finish actual crate ownership, binding, extensions and dictionary providers. Follow a declared value through literal, typed bind, assignment, three-valued comparison, grouping, hash equality, index bounds, storage and result metadata. Check mixed numeric widths and collation. Preserve G09 diagnostics. Follow an Oracle definition created, persisted, reopened and invoked by MySQL. Name the encoded fields, decoder, creation context, effective rights, caller identity and nested frame. Integrate or remove unused context types.

**Keep `upgrade_catalog_copy` away from user data.** The source now enumerates partitions, yet inspection, partition list and read transaction need one consistent cut or enforced offline exclusion. Destination probes use only source IDs. Partition creation can precede a failed copy. Build a fresh private destination, reject aliases and existing stores, validate source compatibility and references, migrate typed records and rebuild changed keys with checked encoders. Preserve all rows, partitions, identifiers, indexes, guards, sequences, grants and definitions. Verify logical contents, reopen via normal open, then expose the validated store with a safe cutover and rollback contract. Specify failures for same-count corruption, a destination-only partition, concurrent retention, interruption, key collision and unsupported versions. No source mutation or exposure of partial state.

## 4. Complete the facade and both protocols

Read [G18](G18.md), [G19](G19.md) and [G20](G20.md). Reconcile `params!` producing `Vec<OwnedBind>` with transaction, savepoint and scalar helpers accepting `&[Value]`. Use one checked layout across named and positional parameters, tuples, slices, borrowed cells and typed NULLs. Trace text and prepared execution through descriptors, fetch bounds, late errors and retained cursor values. Migrate all callers in place.

For MySQL and both TNS runtimes, follow authentication, statement ownership, real status flags, encoding, byte credit, pending batches, slow readers, cancellation and worker exit. Retain explicit EOF and failure handling. Address the MySQL terminator limitation honestly. Register ownership before scheduling blocking work, release on failed submission or actual worker exit, and close admission before observing zero. Give each worker a cancellation route and event-driven settlement. Use one documented shutdown budget, avoid blocking runtime threads and report unresolved work even if the transport succeeded. Cover queued work, mid-fetch disconnect, panic without EOF, blocked send and a worker still able to commit after timeout.

## 5. Review the assembled product

Finish [G07](G07.md) and G08. Compare the harness at `c8f0a86` and later with the historical findings in the record. Preserve the role split, post-timer checksums and repaired validation. Inspect build identity, isolation, instrumentation, workload sizes, paired comparison and overlay validity. Leave actual measurements pending. Inspect crate manifests and imports, including feature-specific consumers. No exception expansion, epoch resets or checker changes.

Then perform F1–F4 against the final source. Re-read the diff as a maintainer who inherits this code without the campaign documents. Search both directions from public roots and from new symbols. Remove obsolete owners, duplicate abstractions and unreferenced bypasses. Check that public examples, module visibility and feature gates match. Reopen and fix regressions in previously accepted paths. Continue until no independently actionable implementation work remains.

## Evidence and finish

Use one concise [integration record](results/INTEGRATION.md) for the five groups. Keep individual IDs in the [work record](results/THROUGH-G20.md). Update both as you go. Keep the 18 earlier approvals as the baseline, all 70 task IDs and three OPEN round lines. Replace provisional evidence as each reopened letter is resolved. Keep runtime-only obligations explicitly pending. A source checkbox means implemented and inspected. Only a later run can verify runtime behavior.

For each newly integrated task, use these four adjacent lines immediately under its box. Cross-reference a group trace to avoid repeating a long explanation. The review line cites a source commit and a current concrete symbol. If prior work already meets the requirement, cite its genuine commit and describe what you checked. Never make gratuitous edits to satisfy a checker.

```text
  - Path Actual caller file and symbol -> callee -> result consumed or failure propagated
  - Previous Superseded path and disposition, including any remaining caller
  - Witness What would go wrong if disconnected, actual source evidence and deferred assertion
  - Review <source SHA> SOURCE <repo-relative Rust source path> <identifier>
```

Use Git and source searches. Leave audits deferred. `source_progress.py` only checks record shape and limited textual references. Its previous 70/70 result included dead code. It cannot authorize completion. Do not modify the checkers, count re-exports or infer successful execution. If a direct trace contradicts a checkbox, reopen it and fix the path.

Before handing off, inspect `git diff --stat 1f7e57a..HEAD`, the integrated implementation and the remaining uncommitted work. Continue until all groups and all substantive requirements through G20 are handled. If blocked after all independent work, report INCOMPLETE with precise IDs and next code change. Otherwise report source integration only, remaining build risks and deferred stabilization. No G21, runtime verification or push.
