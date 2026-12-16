# TrixDB production plan

Deliver one synchronous embedded OLTP engine over the memory tree and durable storage. A MySQL application can populate it, an Oracle client can query it, and both can keep working across rollback, schema change, restart and retention. The same execution and recovery contracts apply at every entry point.

## Current position

**Next work:** Continue [Architecture](#architecture) by extracting the parser/frontend and planner/executor responsibilities still inside `trixdb-engine` into their owning crates, then remove the remaining module-boundary and parser-dependency exceptions. Last verified implementation commit is `fb3121b`, plus the current tree's deterministic malformed-input fuzz regressions (parser, bind scanner, catalog TLVs, key/row decoders); the `trixdb-sql` package is removed and its runtime source lives in `trixdb-engine`, with workspace tests, examples, difftest and bench tools consuming `trixdb-engine` directly. Verified evidence on this tree: workspace tests pass, wasm32 `trixdb` check passes, graph check passes with zero package/closure/facade/unmapped/config violations (1 engine->sqlparser external exception pending frontend extraction; 53 module-edge and 8 module-external ownership entries), Oracle golden differential 749/749 across memory/prepared/unopt/redb/TNS, and MySQL differential 221/221 across embedded/wire. Real Oracle/MySQL/MariaDB reference servers and external driver matrices remain unavailable, so reference-server qualification is unverified; record that blocker rather than treating golden profiles as reference passes.

Use [AGENTS.md](AGENTS.md) for workflow and commands. Work in order, completing independent work if an external prerequisite is unavailable. At a handoff update the Next work line with the next action, last verified commit, evidence location and real blockers. For each substantive change, connect the real caller to its observable result and name the test or measurement that would fail if disconnected. Keep raw data in reproducible artifacts. No per-session reports, duplicate progress tables or completion percentages. A phase closes when its exit condition holds on the integrated code.

## Build

1. Inspect `git status -sb` and the sibling's branch, revision and local changes. Cargo resolves `../tnswire` even for embedded builds. The desktop had `trixdb-v2` at `b80b461` with write deadlines, cancellation, LOBs and a write observer. The older patch ending at `78f0860` is insufficient. Preserve the complete working revision. Make it reproducible from a clean checkout via an immutable accessible revision or a verified complete patch against an available base, including new files. Make CI use the same input. Prove reconstruction in a disposable directory. Never overwrite a sibling or publish it.
2. Review manifest changes, including `trixdb-frontend-support` and `vendor/opensrv-mysql`. Let the first unlocked check of each workspace reconcile its lockfile, inspect the diff and retain unrelated pins. Use locked commands thereafter. Fix integration errors in dependency order, including arena views, feature gates, borrowing across cursor boundaries and driver types. Port or explicitly retire unused obsolete probes. Preserve active workload coverage.
3. Establish one buildable baseline. Exercise the public embedded example, prepared query with two different keys, rollback and persistent reopen. For the benchmark baseline record both repository revisions, patches, build profile, seeds, machine and settings. Retain the earlier comparison point `b773fc0` with the disclosed fixes and harness overlay in [bench](bench/README.md).

**Exit.** A fresh checkout can reproduce both locks and build all active targets. A small smoke suite demonstrates real reads and writes. Preserve the first passing revision for later comparisons.

## Correctness

Start with the following risks identified in source. Add a failing behavioral case for each family. Resolve the invariant in its owner and exercise every affected entry point.

- **Data safety.** `trixdb-engine/src/upgrade.rs::open_existing` enters normal redb recovery and orphan cleanup even for inspection. Implement a genuinely non-mutating inspector. Refuse dirty sources requiring recovery or operate on an isolated copy. Pin one offline cut including the partition directory. Acquire exclusive ownership of a fresh staging directory before cleanup is possible. Reject aliases and nonempty targets. Keep memory bounded during copy, rebuild keys and guards using validated domains, detect collisions, compare logical rows and all derived state, close, reopen, verify and only then publish. Exercise interruption, same-count corruption, destination-only partitions and source byte preservation. Retain format readers, required-feature checks, versioned tags, unknown provenance, backup, dry run and rollback before first new write.
- **Semantics.** Define BETWEEN as two comparisons combined by SQL AND with one evaluation of the operand. `10 NOT BETWEEN NULL AND 5` is true. Fix `trixdb-ir/src/expr/eval.rs` and `trixdb-planner/src/nulls.rs` together. Test each nullable position, NOT, outer joins and guarded errors. Check equivalence of assignment, SQL comparison, grouping, hashing, ordering, probe conversion and persisted key encoding across old and new rows. Compare forced generic, full decode, optimized and index-only results.
- **Visibility.** Route MySQL `SHOW TABLES` and views through the same principal-aware visibility rules as the dictionary. Cover grant, revoke, role, same-name recreation and pooled reset. Recheck admission, read-only rules and privileges before any effect in embedded, batch, procedural, prepared and wire paths. Test authenticated identity separately from effective rights and schema selection.
- **Lifetime.** In `session/prepared.rs` account retained parse trees, plans, normalized aliases and specializations on insert, replacement, invalidation, eviction and reset. Reserve before growth. Avoid duplicate charges for shared backing. Exercise repeated invalidation and large plans against both byte and entry limits. Keep evicted live handles valid. Test deferred fetch after a different call, savepoint release failure, implicit commits attempted under a guard, cancellation, uncertain commit and reuse of invalidated sessions.
- **Wire.** Propagate actual status and warnings through the legacy column EOF in `vendor/opensrv-mysql` as well as final packets. Apply one absolute shutdown deadline through transport and worker settlement on both listeners. Count queued workers before submission, release on actual completion, signal cancellation and report outstanding work honestly. Test zero grace, blocked send, disconnect, panic before EOF and a worker still capable of committing.

**Exit.** Focused regressions demonstrate the corrected outcomes on memory and applicable file or wire paths. Exercise the normal public API, including negative cases. Never run upgrades on valuable data.

## Architecture

Make ownership evident in imports, construction and actual consumption. Use [dependency rules](review/roadmap/depgraph/rules.json) as the executable boundary specification. Move a complete path with its callers and remove the obsolete owner each time.

| Owner | Single responsibility |
|---|---|
| Core, catalog, storage, rowstore | Values and checked domains, persisted identities and versions, MVCC and publication, ordered row/index codecs |
| Oracle and MySQL frontends | Original source and spans, parser extensions, resolution policy, grammar, builtin signatures, language-specific behavior, diagnostics and dictionary presentation |
| IR and planner | Parser-free bound operations, typed identities, effects, logical properties, legal rewrites and physical strategies |
| Executor | Reusable operator definitions, execution state, storage access, resource accounting and cancellation |
| Engine | Admission, authorization, session state, preparation, transactions, shared mutations, cursors, stored invocations and lifecycle |
| Facade and adapters | A small synchronous application API, optional runtime-specific transport, authentication, encoding and backpressure |

**Binding.** Finish `trixdb-ir/src/expr/arena.rs` with checked expression, input, output, parameter and domain IDs, source spans, typed subqueries, outer references and verifiers. Cover every operator including recursion, locks, windows and hierarchy. Infer keys, NULL behavior, order, cardinality bounds, required columns, effects and error sensitivity. Propagate only proved properties. Resolve vendor grammar in its own frontend. Share operations with identical contracts. Preserve lexical bind order, quoted spelling and headings without executing formatted syntax.

**Prepared execution.** Make a program immutable and shareable. Check engine, profile, search path, modes, collation, NLS, typed bind shape and object versions including negative resolution against the pinned catalog, also after read-committed refresh. Retain generation checks until complete. A changed descriptor or foreign engine must fail before effects. Scope captured clocks, identity and counters to their documented evaluation point.

```rust
// Ownership sketch. Adapt existing types in place.
struct Program {
    dependencies: Validity,
    expressions: Arc<ExpressionArena>,
    operators: Box<[OperatorSpec]>,
    output: Arc<[ColumnDesc]>,
}
struct Execution {
    program: Arc<Program>,
    frame: SlotFrame,       // binds, dynamic values, outer slots
    state: Vec<OpState>,    // positions, buffers, match flags
    read: FrozenReadView,   // catalog, data and own-write cut
    budget: QueryBudget,
}
```

Eliminate recursive `Frame::fill(child.to_expr())`, per-hit folding and repeated subtree clones in `planner/program.rs`. Reference immutable expressions by ID. Borrow short-lived inputs and own retained values once. Give correlated invocations independent frames. Preserve direct PK, unique and covering range reads, pruning, lazy limit, selective decode and residuals. Compile guard alternatives for NULL, overflow, collation, range contradictions and skew. Bound variants. Handle currently uncacheable session calls, temporal binds, subqueries, MERGE and dynamic limits. Track each fallback reason.

**State and writes.** Move actual session and engine ownership out of `trixdb-sql` and retire its runtime re-exports. Separate language settings, principal, transaction state, statement undo and cursor lifetime. One mutation pipeline must own candidate visibility, generated values, constraints, locks, triggers, cascades, counts, RETURNING and restart. Include upserts, multi-target writes, batch failures and views. Bind transaction guards to a real scope, keep rollback failure observable and settle each commit exactly once. Freeze open cursors and isolate committed template forks. Migrate all public consumers to one checked parameter layout and typed result API with bounded cardinality and honest commit receipts.

**Exit.** Trace the embedded API and both listeners to storage and back. For 10,000 stable prepared executions show one compilation, zero repeat binding or lowering and correct changing values, including two sessions and overlapping cursors. Force generic alternatives and compare outcomes, privileges, failure phase and effects. Demonstrate pre-effect rejection on invalidation. Enforce package and feature boundaries in CI without temporary exceptions. Keep the embedded build runtime-free and the memory path usable on wasm.

## Performance

**Measure first.** Run the [harness](bench/README.md) on the build baseline and again after architecture changes. Preserve the 22-workload comparison, the four-way memory and durability-matched file comparison, and the independent-model multi-engine suite. Compare immediate durability with SQLite WAL FULL. Separate relaxed modes. Assert isolation, autocommit, result ownership, transaction size, preparation and concurrency. Precompute inputs and verify typed results and data checksums outside timing.

Decompose identical work through raw redb, ordered KV, MVCC, rowstore, operators, session and wire. Count allocations, copies, decoded columns, rejected rows, snapshots, locks, conflicts, queueing, validation, syncs, apply, publication and client sink separately. Include coordinator and worker threads. Measure instrumentation overhead against a disabled build. Expose versioned structured EXPLAIN and stable text with estimates, actuals, cost breakdown, access proofs, rejected alternatives and fallback reasons. Plain explain cannot read rows, lock, allocate sequence values or run user code. Analyze admitted effect-free reads by default. Mark incomplete consumption.

Implement and compare each candidate below. Retain a specialized path only with demonstrated equivalence and a material benefit. Keep forced alternatives for diagnosis. A reproducible rejection is a valid outcome for an experiment.

1. **Numeric evaluation.** Compile comparisons from domain and promotion rules. Use raw signed integer operations only when both actual operands fit exactly. Promote checked accumulators on overflow. Preserve fractional endpoints, scale, exceptional values, malformed-row validation and SQL UNKNOWN. Exercise mixed tags, 64-bit limits, 2^53 neighbors, old rows and fractional binds. Assert fast-path and fallback counters.
2. **Borrowing and batches.** Preserve scoped page visitors. Filter before copying variable-width survivors into bounded arenas. Distinguish an absent projected cell from NULL. Compare scalar pull and drain with fused scan/filter/project, selection vectors and 16/64/256/1024-row byte-capped batches. Compile common expressions to typed instructions with jumps for lazy branches. Keep first fetch cheap. Account retained capacity and shed oversized buffers. No escaped page borrows.
3. **Indexed writes.** Measure partitioned inserts first. Trace repeated partition setup, catalog refresh, guard checks and undo cost per row. Resolve once per applicable cut and partition. Compile bind-to-encoder recipes, defaults, generated dependencies, trigger masks and affected indexes. Reuse row and key scratch. Compare grouped physical index updates while preserving logical order, self-visibility, first failing row, generated IDs and undo. Test repeated keys, late duplicates, unrelated triggers and concurrent retention.
4. **Estimates and search.** Publish bounded sampled row/byte counts, null fractions, common values, histograms, ranges, seed, generation, churn and confidence atomically. Cost seek, fetch, residual, order, early stop, hash, memory and spill from measurements. Use estimates only for cost. Bound connected inner join search initially to eight relations, then use deterministic greedy expansion. Preserve outer, lateral, lock, error, volatility, hierarchy and limit barriers. Cover stale statistics, skew, correlated limits, NULL-aware anti joins, view projections and CTE reuse.
5. **Physical alternatives.** Batch and deduplicate normalized probes by partition, restore all input positions and multiplicity. Compare indexed nested loops, merge, specialized hash and semi/anti strategies. Check equality on collisions. Preserve residual match flags, null extension and duplicate cross products. Stream ordered groups, use exact typed aggregates, share group and DISTINCT keys, compare bounded top-K plus offset against sort. Handle ties, percent, ordered aggregates and windows.
6. **Memory and spill.** Reserve checked capacity hierarchically across database, session, query and operator. Include hash growth, queues, recursion, oversized rows and retained buffers. Report pinned snapshots separately. Implement opt-in private spill with byte and file quotas, checked records and ownership-based cleanup. Use bounded fan-in external sort, partitioned joins with skew fallback and mergeable partial aggregates. Cover DISTINCT and windows. Inject disk full, corrupt runs, permission errors, cancellation and competing queries. Return a predictable resource error where spill is unavailable.

**Exit.** Report time to first row, throughput, offered rate, queue wait, errors, allocations and retained memory, plus request p50/p95/p99/max. Alternate at least five independent release pairs on matching hosts and seeds. Report paired medians and bootstrap intervals. Require at least 1,000 requests per run for a p99 verdict. Investigate credible losses above 5% throughput or 10% p99. Never trade durability or correctness for a score.

## Storage and recovery

**Prove the current model first.** Model histories for two to four sessions with deterministic barriers, bounded waits and minimized failing schedules. Include read committed plus own writes, snapshot isolation and write skew, savepoints, unique collisions, parent delete versus child insert, DDL, retention, forks, cancellation and lost replies. Verify rows, secondary entries, guard ownership, references, statistics, catalog and counters against an independent model.

Kill only owned children on disposable stores around WAL creation, uncertain sync, each partition apply, metadata finalization, WAL deletion, acknowledgement and replay. Include one and many files, torn or malformed records, interrupted recovery and a second reopen. Distinguish failed, outcome unknown and acknowledged durable. Fence uncertainty before new work. Document fsync assumptions and use a faulting I/O model for power-loss claims.

**Measure competing designs under the same recovery contract.**

- Prototype a short lock around an immutable published snapshot, initially `RwLock<Arc<PublishedCut>>`. Serialize validation and private apply under the coordinator. Publish sequence, storage and catalog together, install conflict history before later validation, then release leases and acknowledge. Audit every read path including maintenance and template capture. Fence failures after possible persistence. Bound retained pages, generation chains and reader age.
- Compare a file per partition, a single redb file and groups of 4/16/64 partitions. Persist the layout ID. Use checked big-endian namespaces and a reserved metadata range. Verify reverse scans and adjacent bounds. Count touched files, use a single transaction for one file and idempotent recovery across files. Compare eager snapshots, shared published cuts and structural sharing. Retire logically before reclaiming files or prefixes after the last reader. Race backdated inserts with interval creation and sweeps.
- Before choosing, set workload weights and service targets for fixtures, simulator reads, durable writes, 1,000-row batches, hot/disjoint writers and long cursors. Benchmark an isolated alternative pure Rust ordered backend with snapshots, bounded forward/reverse visits, atomic batches, lifecycle, durability and close. Review licensing, transitive native dependencies, targets and recovery. If none qualifies, benchmark an independent durable snapshot prototype over the memory tree. Record failed contracts.

**Exit.** Repeat the crash and history matrix on viable candidates. Vary 1/10/100/1,000 partitions at fixed total rows and fixed rows per partition. Measure open, snapshot, point CPU, commit tails, WAL and write amplification, pinned pages, handles, peak space, reclamation lag and reopen. Choose the simplest qualifying layout. Replace redb only for a measured backend bottleneck and a repeatable improvement after recovery and maintenance costs. Keep a migration or explicit export path and remove losing prototypes from normal builds. Never guess a format on open failure.

## Compatibility

Use [the case index](crates/trixdb-difftest/CASES.md), all current corpora and target-specific failure ledgers as inputs. Establish independent profiles against real Oracle 11g and 23 Free, MySQL 8.4 and MariaDB. Preserve exact server and client versions, SQL, binds, session settings, descriptors, typed values, order or multiset, warnings, failure phase, vendor diagnostics, transaction effects and final state. Compare embedded text and prepared, generic and optimized, memory and reopened file, then real sockets. Require nonempty coverage. Confirm suspected harness limitations with another client. Never generate expected vendor results from TrixDB.

**Shared semantics.** Persist definition language, names, creation settings, dependency versions, owner and rights policy for expressions, views, routines and triggers. Separate principal, effective rights, schema and response language. Invoke stored definitions under their declared semantics after restart. Run all four creation/reader dialect combinations, including quoted names, revoked grants, same-name recreation, empty strings, exact decimals, temporal edges and cross-schema keys. Preserve stored data across changes of caller dialect.

**Oracle.** Resolve DATE bind and describe, precision and zones, intervals, NaN and NANVL, MONTHS_BETWEEN precision, parenthesized UNION, repeated CTE headings, KEEP, quoted aliases, DBMS_LOB, legacy joins, pagination and SQL/JSON clause combinations. Verify USER/ALL/DBA privileges, trigger timing flags, constraints and genuine server identity. Model row/table locks, WAIT, NOWAIT, SKIP LOCKED, deadlines, deadlocks and read-only DDL history. Persist enablement separately from validation. Prototype stable hidden identity for disabled primary keys and ROWID through joins, views and DML.

**MySQL.** Complete session modes, names, variables, counters, autocommit, numeric conversion and overflow, DIV, bitwise and null-safe operators, collations, strings, regex, hashes, JSON, temporal arithmetic, fractional TIME and invalid-date policy. Implement atomic namespace dependencies, database selection and drop, multi-rename, temporary shadowing, LIKE, CTAS, views, defaults, generated columns, ALTER backfill, ENUM, unsigned, binary and length limits. Cover INSERT SET, REPLACE, upsert, joined and ordered mutations, LIMIT, affected versus matched rows, warnings, generated IDs, FK actions, INFORMATION_SCHEMA and SHOW. Keep MariaDB differences explicit.

**Stored code.** Use native frontend grammars over a shared invocation mechanism. Remove the MySQL dependency on PL/SQL parsing. Verify packages, overloads, modes, handlers, defaults, invalidation, recursion, nested diagnostics, output, cursors and functions inside all DML expressions. Compile per-table event indexes and WHEN predicates. Check OLD/NEW, mutating-table detection, statement, row, compound and INSTEAD OF triggers, MERGE branches, INSERT ALL, cascades, replacement and view writes. Compare real event logs, rollback and cancellation per product.

**Transport.** Exercise both TNS runtimes and MySQL text/binary paths with bounded sessions, prepared handles, row/byte credit, packet splitting, slow readers and cancellation. Compile encoders from descriptors and negotiated capabilities. Obtain real captures for LOB locators and chunked reads across clients. Verify multibyte offsets, cursor outputs, bind arrays, temporary LOBs, write and trim semantics, describe-only and early close. Reject unsupported operations explicitly. Never branch on application identity.

**Exit.** Exercise simultaneous listeners over one embedded database through update, rollback, commit, index rebuild, DDL, fork and retention with a cursor open. Use oracle-rs, python-oracledb, JDBC Thin 8/11, ODP.NET, OCI, MySQL Rust, Connector/J, PyMySQL and native clients. Include DBeaver, DataGrip, simulator, Java and ORM workflows on disposable data. Publish a versioned support matrix with minimal reproductions and precise exclusions. Unavailable environments stay unverified.

## Qualification

- Fuzz lexical extensions, binds, plans, catalog TLVs, key/row decoders, numeric and temporal operations, protocol frames and resource limits. Save seeds and minimized failures. Compare legal generated histories with an independent model under varied schedules.
- On Windows and native Linux exchange verified fixtures. Test path encoding, time zones, read-only directories, interrupted sync, disk pressure and failed cleanup. Run workspace tests, strict Clippy, formatting, graph checks, minimum compiler and feature matrix, including default, minimal, redb, Tokio, smol and MySQL. Build wasm32 and run a memory smoke in a supported runner. Compile public examples from an external crate. Inspect docs, package contents, dependency licenses, credentials, transport restrictions and absence of machine-local distribution paths.
- On the selected revision repeat vendor and driver qualification, crash matrix and full benchmark grid. Include 10k, 1M, beyond-cache and beyond-RAM data, narrow/wide projections, 0/1/10/50/100% selectivity, mixed domains, 1/10/100/1k/10k writes, 0/2/8 indexes, FKs, triggers, 1/2/4/8/16 workers, skew, cold/warm starts, allocator comparison and slow clients. Record omissions and worst regressions.
- Rehearse clean installation, backup, migration from prior fixtures, interruption, recovery, cutover and rollback. Document lifecycle, cancellation, limits, isolation including write skew, errors, durability and operational recovery. Remove redundant code and temporary exemptions. Complete the final design and code review, apply its fixes and repeat affected checks. Prepare a local release candidate with revision, evidence and changelog.

### Final endurance checks

**The 24-hour soak is the last test in the entire roadmap.** Finish all implementation, experiments, cleanup, review, fixes and every qualification check above before starting either endurance run. If anything is unfinished, failed, skipped or blocked by an unavailable environment, leave both runs pending. Continue other work or record the blocker. Never start a run in the background while finishing other tasks.

1. Run the one-hour stress pass on the frozen release candidate using dedicated disposable storage. Vary abandoned cursors, long readers, login failures, DDL churn, hot writers, forks, cancellation and retention. Track leaks, handles, memory, queue depth, stalls, disk growth and recovery after interruption.
2. Only after that pass succeeds, confirm the same revision is still under review and the soak is the sole remaining check. Run the 24-hour soak on that revision with the same monitoring. If a defect requires changes, fix it and requalify the revised candidate before starting a new soak.

Record the result and explicit ship or hold decision. Publication requires separate authorization.

**Exit.** Another maintainer can reproduce the supported configuration and its correctness, compatibility and performance claims from a clean checkout. Unresolved integrity, authorization or durability failures block release.
