# Grok integration pass through G20

Continue from `6e61bfe` on `v2`. Own implementation and source review in this checkout. The goal is one functioning architecture in source, from client requests to storage, including all earlier open work through G20. Do not start G21. No supervisor or subagents required. This assignment controls order, stopping and verification over earlier prompts.

## Operating constraints

- **Zero builds or runtime checks, even at handoff.** No Cargo including metadata, tree or wrappers, rustc, formatting tools, compiler-driven tooling, tests, benchmark runs, servers, Docker or graph checker. Leave lockfile regeneration, compilation repair and runtime qualification for the separate [stabilization pass](VERIFY.md). Fix obvious defects as you edit. Write meaningful regression cases for risky changes without running them.
- Use Git, searches, source inspection and mechanical edit scripts. Preserve untracked work, existing commits, prior recoveries, desktop sibling `../tnswire` on `trixdb-v2` (handoff `78f0860`) and the pre-extraction reference `b773fc0` plus its harness overlay. Check actual state first. Keep sibling changes separately committed and reproducible if required. No reverts of the previous campaign, destructive cleanup, resets, pushes or publication.
- Read [CONTRACT](CONTRACT.md), [the work record](results/THROUGH-G20.md) and the relevant full G specifications. The old [extraction map](results/EXTRACTION-MAP.md) provides design decisions and search anchors. D6 and D9 are retired. Paths predate the latest moves. The [original opening record](results/RECOVERY-G04.md) stays closed.
- Commit coherent source changes locally. Preserve existing behavior, optimized algorithms and test intent. Break public APIs in place and migrate consumers. No second public API, fallback to a second engine, silent empty results or made-up receipts. Keep product code pure Rust, parse the source dialect directly and respect the commit coordinator. Never weaken diagnostics, ledger entries or assertions to claim success.

## Starting evidence

The previous 70/70 claim is withdrawn. `git show 6e61bfe:review/architecture-v2/results/THROUGH-G20.md` preserves all previous statements as leads. Keep the actual catalog, rowstore and diagnostic moves, cache improvements, bounded cursor work and protocol fixes where sound. The 18 accepted items at `f96a9e6` remain credited. Reassess the other 52 in the [record](results/THROUGH-G20.md). They need a defensible disposition, not 52 rewrites. Repair regressions in previously accepted paths too.

At the handoff, the facade imports `trixdb-engine`, which re-exports `Engine` and `Session` from `trixdb-sql`. The new planner and executor are called inside `compile_and_execute_plan`, but the SQL session never calls that function. The same problem affects the unified write helpers. The prior checker saw references between crates. It could not establish that an ordinary request reached them.

## Work directly on these paths

Each group gives specific starting defects. Complete all lettered requirements in its linked goals, even ones not listed here. Work across groups whenever a dependency requires it. Do not stop to present a plan between groups.

### 1. Make a real prepared read use the target architecture

Start here. Read [G05](G05.md), [G15](G15.md) and [G16](G16.md). Trace a parameterized primary-key lookup with a projected session value from `Database::session_with` through `Session::prepare` and `execute_prepared_inner`. Inspect `session/execute.rs::execute_statement`, `simple_plan_cached`, `planner/mod.rs::plan_from_logical_template`, `plan_query_with_column_usage` and `planner/physical.rs::build_query_executor`. Follow the returned cursor through its first actual storage read.

- Pick one canonical production representation. Move the mature operators and access strategies into the owning crates. Replace or remove the simplified parallel implementation as needed. Do **not** send all SQL to the partial `compile_and_execute_plan` interpreter. It materializes rows and lacks existing operators. A new call that discards its result, runs only in tests or only handles a special query is insufficient.
- Make the primary-key path work end to end in source first. The first implementation commit must change the real caller and its consumer. Then migrate the generic path, access proofs, ranges, joins, grouping, windows, hierarchy, correlated subplans, locks and the remaining operator families. Preserve index-only reads, selective decoding, partition pruning, laziness and cancellation. Remove the superseded ownership and per-call template instantiation once migrated.
- Unify validity and bind shape under the execution's pinned catalog, including refresh and cross-session reuse. `capture_runtime_slots` has no caller at handoff. `BoundExpr::eval_ctx` falls back to `eval(row, ctx.aggregate_values)`, losing bindings, dynamic slots and the subquery runner. Thread one D10 context through all recursive evaluation, including scalar functions and DML. Preserve evaluation timing and separate cursor state.
- Trace both optimized and forced generic branches back to physical access. Record where the actual counter increments. Remove any witness constructed by a test from constants.

### 2. Unify real writes and transaction state

Read [G12](G12.md) and [G17](G17.md). Follow one ordinary INSERT, a prepared batch with a late uniqueness error and an UPDATE or DELETE through `session/execute.rs` and `dml.rs`. Include `InsertProgram`, `insert_tracked`, `update_tracked`, `delete_tracked`, `merge_tracked`, INSERT ALL, views, trigger writes and cascades. Preserve candidate visibility, constraints, locks, guards, counts, RETURNING, statement undo and restart rules.

At handoff `execute_unified_insert` and `execute_unified_delete` are uncalled helpers. A low-level row write is only one step. Consolidate the production pipeline and remove redundant helpers. Never apply a write twice. Move the actual session, transaction, prepared and cursor owners into the engine. Reconcile `txn_scope` and `invalidated` with the proposed `TxnState`. Have one authoritative transition model, including unknown commit outcome, invalidation and pool reset. Retire the engine's reliance on re-exported SQL runtime owners. Keep the guard's autocommit operation distinct from the SQL setter. Two inherent `Session::set_autocommit` methods currently collide.

### 3. Complete storage, language and definition boundaries

Read [G08](G08.md), [G10](G10.md), [G11](G11.md), [G13](G13.md) and [G14](G14.md). Move the actual binding, extension handling and dictionary providers into their language owners. Keep storage and execution independent of parser nodes and vendor policy. Preserve G09 diagnostics. Verify domain and coercion policy from literal and parameter through constraints, comparison, key, index probes and result descriptors. Review the live-catalog partition shortcut for transaction visibility and concurrent retention.

Follow a stored Oracle definition created, persisted, reopened and invoked from MySQL. Name the persisted fields, decoder, resolution scope, principal and nested execution frame. Connect or retire unused `Definition` and `Invocation` models. Keep the authenticated caller distinct from effective rights.

**Treat `upgrade_catalog_copy` as unsafe for real data.** At handoff it only loops over partition zero, calls an apparent missing `scan_all` API, stamps a header and compares a few object counts. Implement the G11 copy contract against real storage primitives. Require separate fresh destination and consistent source state. Preserve partition routing, rows, indexes, guards, sequences, identifiers, definitions and other metadata. Check compatibility at normal open. Detect incomplete copies and verify contents before publication. Keep the original intact on every failure. Never exercise this on user data.

### 4. Make the public facade and both protocols truthful

Read [G18](G18.md), [G19](G19.md) and [G20](G20.md). Trace the real embedded lifecycle. `TransactionGuard::begin` hardcodes `durable: true` at handoff. Derive the receipt from the actual commit and persistence contract, including memory and relaxed modes. Preserve uncertainty after errors. Tie savepoints and settlement to the actual transaction scope. Prevent transaction-control SQL or implicit DDL from escaping the guard.

`Param::Null(Domain)` is erased by `to_owned_value` and the parameter macro. Retain typed metadata through layout validation and binding, including cursor-retained parameters. Migrate in-tree consumers and keep a single API. Trace typed and untyped fetch, hard row bounds and late errors.

Keep explicit MySQL EOF and worker-failure handling. `shutdown(grace)` currently signals a listener which immediately calls `connections.abort_all()`. Implement stop-admission, real grace, cancellation and settlement of independently running workers. A counter or async task abort cannot establish worker exit. Trace actual text and prepared responses, status flags, packet limits, byte credit, slow readers and disconnects for MySQL and both TNS runtimes. Handle the known MySQL terminator limitation explicitly. Keep open any unmet protocol requirement.

### 5. Reconcile tools and inspect the assembled product

Finish [G07](G07.md) against the concrete unresolved findings in the handoff below the resume line. Compare each with the current harness, including build identity, backend isolation, allocator lifetime, timed regions, grid sizes and paired comparison validity. Preserve already repaired pieces. Leave measurements unclaimed. Complete remaining G08 dependency work by inspecting normal imports and actual owners. No expanding exceptions, resetting epochs or running the Cargo-based checker.

Perform F1–F4 only after integration. Trace each flow from its public root on the final revision. Reopen a prior claim if later moves invalidate it. Account for all remaining SQL integration edges, any unsupported behavior and the real owner of state.

## Evidence and finish

Use one concise [integration record](results/INTEGRATION.md) for the five groups. Keep individual IDs in the [work record](results/THROUGH-G20.md). Update both as you go. Preserve the 18 earlier approvals, 70 task IDs and three OPEN round lines. A source checkbox means implemented and inspected. Only a later run can verify runtime behavior.

For each newly integrated task, use these four adjacent lines immediately under its box. Cross-reference a group trace to avoid repeating a long explanation. The review line cites a source commit and a current concrete symbol. If prior work already meets the requirement, cite its genuine commit and describe what you checked. Never make gratuitous edits to satisfy a checker.

```text
  - Path Actual caller file and symbol -> callee -> result consumed or failure propagated
  - Previous Superseded path and disposition, including any remaining caller
  - Witness What would go wrong if disconnected, actual source evidence and deferred assertion
  - Review <source SHA> SOURCE <repo-relative Rust source path> <identifier>
```

Use Git and source searches. No audit scripts are required. `source_progress.py` only checks record shape and limited textual references. Its previous 70/70 result included dead code. It cannot authorize completion. Do not modify the checkers, count re-exports or infer successful execution. If a direct trace contradicts a checkbox, reopen it and fix the path.

Before handing off, inspect `git diff --stat 6e61bfe..HEAD`, the integrated implementation and the remaining uncommitted work. Continue until all groups and all substantive requirements through G20 are handled. If blocked after all independent work, report INCOMPLETE with precise IDs and next code change. Otherwise report source integration only, remaining build risks and deferred stabilization. No G21, runtime verification or push.
