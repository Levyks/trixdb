# Engineering contract

## Scope and priorities

Protect data and transaction outcomes first. Preserve exact result and metadata semantics next. Improve cost under those constraints. Replace the public API in place and migrate all in-tree consumers with it. Breaking public API changes are welcome. No parallel `v2` namespace, legacy facade, public alias layer or compatibility switch. Keep one production implementation per behavior. Persisted format versions and vendor profiles are independent of the roadmap name. Destructive in-place database upgrades require an explicit migration operation.

Read the applicable [AGENTS.md](../../AGENTS.md). Use pure Rust for the product. Keep the embedded dependency graph synchronous, runtime-free and buildable without redb for wasm32. Keep C-backed reference engines confined to the separate benchmark workspace. Parse `sqlparser::ast` and execute via binding and lowering. No translation of SQL into a different dialect or external execution as a product implementation. Preserve source spans for vendor extensions. Use ordered key encodings, versioned catalog values and checked row codecs. No physical redb write transaction across statements, callbacks into clients or await boundaries. The coordinator owns physical commit.

## End-state ownership

```text
trixdb                         facade, builders, listeners behind features
  trixdb-engine                sessions, access, transaction and cursor ownership
    trixdb-dialect-oracle      Oracle AST binding, PL/SQL, descriptors, diagnostics
    trixdb-dialect-mysql       MySQL AST binding, session commands, diagnostics
    trixdb-planner             algebra rewrites, properties, costing and lowering
    trixdb-executor            immutable program interpreter and runtime state
    trixdb-rowstore            scans, index and constraint enforcement
    trixdb-catalog             immutable schema, persisted metadata and codecs
    trixdb-ir                  typed expressions, relations and physical specs
    trixdb-storage             ordered KV, MVCC, locks, WAL and backend implementations
    trixdb-core                identifiers, domains, values and semantic errors
trixdb-server-{tns,mysql}     engine consumers, framing and bounded streaming
trixdb-difftest, bench         external observers
```

This is an ownership map. The precise acyclic edges are in [G08](G08.md). Migrate modules behind internal ports before extracting packages. During extraction `trixdb-sql` may internally forward to the new owner. Name the remaining callers and removal milestone. Remove the forwarding code with the last caller. Preserve rollback through Git and recoverable data copies. A crate split is complete only when the forbidden edges fail CI. Avoid creating an abstraction for each function or a dynamic dialect callback per row.

## Semantic decisions

| Decision | Owner | Lifetime |
|---|---|---|
| Identifier resolution, syntax, operator overloads, literal typing and implicit conversions | Frontend and binder | Statement compilation |
| Default NULL order, concatenation, arithmetic behavior, aggregate limits | Typed expressions or operator options | Plan |
| Column domain, collation, uniqueness participation, key encoding, constraint state | Catalog objects | Across sessions and restart |
| Stored expressions, views, routines, triggers | Definition context, explicit rights policy | Across sessions and restart |
| Bind values, effective user, current time, current zone, previous result counters | Execution slots | Capture once at defined evaluation point |
| Schema, search path, version profile, SQL modes, NLS settings used to bind | Session and dependency key | Invalidate affected compiled artifacts |
| Snapshot, read-only status, lock waits, retry, commit certainty | Engine and storage | Statement or transaction |
| Vendor code, SQLSTATE, wording, heading, metadata and affected-count convention | Calling frontend plus negotiated protocol | Response |

One physical store. A table created with a narrow integer domain rejects out-of-domain values through either dialect. An Oracle-created view may call NVL when read by a MySQL client. Empty text already stored by MySQL survives reads and rewrites. The Oracle input policy applies at designated literal and bind boundaries. Use explicit compatibility projections for a different presentation. Never change existing data when changing the caller's dialect.

Keep object lookup keys separate from declared spelling, quoting and stable object identity. Preserve the existing shared unquoted fold and exact quoted Oracle identifiers for the initial profile. Any case-sensitive MySQL profile requires explicit collision handling and persistent resolution semantics. Do not silently recreate indexes or reinterpret data when a client requests a different profile.

## Non-negotiable invariants

- Every entry point shares effect classification, read-only and privilege enforcement. Every optimized write shares semantic validation, locking, undo and publication with the general path.
- No result changes under a forced generic plan, full decoding, another valid join order or smaller fetch size. Where SQL leaves order unspecified compare multisets. Add unique tie-breakers to deterministic benchmark queries.
- A cursor observes a frozen data, catalog and statement-overlay cut. A concurrent commit cannot change its remaining rows. A fork captures committed state only and owns independent mutable state.
- A successful immediate commit is durable. A post-commit ambiguity is fenced and surfaced. Never retry it automatically. Explicit relaxed durability remains visible in the API and reports.
- Resource ceilings, checked arithmetic and cancellation apply inside every loop including rejected rows, build sides, trigger recursion, long expressions and result production.
- No manufactured server identity, guessed metadata, SQL-text-specific shortcuts, ledger erasure, skipped comparison or TrixDB-generated compatibility golden. A harness limitation is scoped to the exact target and demonstrated independently.
- No global allocator selection in library code. No process-global mutable session semantics. Per-instance test controls and metrics must be removable from production hot paths.

## Decision protocol

When a model in this plan conflicts with observed semantics, produce a minimized versioned vendor case or invariant test. Record the competing designs, costs, selected behavior, compatibility impact and migration. Keep recoverable source revisions and data snapshots through qualification. Restrict side-by-side execution to isolated test fixtures. Track new gaps by case and owner. Explicitly distinguish an intentional product boundary from a pending investigation.
