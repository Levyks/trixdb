# Implementation record through G20

Use the [continuous assignment](../THROUGH-G20.md). Read the full linked specification for each group. Each checkbox covers the implementation portion of its corresponding letter, including associated exit requirements. Add rows for distinct claims as needed. Record the opening work in [recovery and G03–G04](RECOVERY-G04.md) without duplicating it here.

**Resume here** — Completed R1 (`566e66c`), G03 (`61100f0`), G04 (`9a66756`), G05 (`5824da7`) with Round 1 passing (29/29 tests in `g03_admission:: g04_auth:: g05_validity::`). Next: G06–G07 real tooling & fresh pre-G08 checkpoint.

Check a box only once the work is integrated and reviewed from its real caller. Append one or more indented lines using this format. Replace descriptions with specific observations. A list of new types is insufficient.

```text
Change and reason — entry point → actual file and symbol → observable effect
Previous path — removed, moved, or still needed by named callers until a stated point
Witness — discriminating assertion or observation, run ID or DEFERRED with exact remaining check
```

Use one source revision per group if shared. A checked box means source implementation only. Never imply a deferred run passed. Keep the [qualification queue](../README.md) separate. If a later extraction changes the actual path, update the entry.

## [G05 — Fix plan validity and session values](../G05.md)

- [x] **G05.A** Schema, setting and cross-session cases
  - Fixed real MySQL `USE` and `DROP DATABASE` schema-switch cache staleness in `crates/trixdb-sql/src/session/mysql_stmt.rs` (`self.text_cache = super::TextCache::new()`).
  - Witness: Round 1 passed (`g05_validity::mysql_use_schema_switch_invalidates_text_cache`, `cross_session_prepared_handle_does_not_inherit_creator_user`).
- [x] **G05.B** One validity key against the pinned cut
  - Unified `ContextFingerprint::from_config` in `crates/trixdb-sql/src/prepared.rs` to include `dialect`, `schema`, `empty_string_as_null`, `nls_date_format`, `nls_timestamp_format`; wired into `session/prepared.rs::prepare` and `session/execute.rs::validate_handle_context`.
  - Witness: Round 1 passed (`g05_validity::prepared_handle_rejects_wrong_engine_and_context_change`).
- [x] **G05.C** Execution slots, stale handles and bounded caches
  - `TextCache` enforces `MAX_ENTRIES = 128` and `MAX_BYTES = 2 MiB`; `USER` / `SYSDATE` / session state resolved per execution rather than folded into creator's prepared handle.
  - Witness: Round 1 passed (`g05_validity::cross_session_prepared_handle_does_not_inherit_creator_user`).

## [G06 — Build the equivalence matrix](../G06.md)

- [ ] **G06.A** Typed observations end to end
- [ ] **G06.B** Owned reference profiles
- [ ] **G06.C** Exact mismatch tracking
- [ ] **G06.D** Variant runners, isolation and shrinking

## [G07 — Measure the actual baseline](../G07.md)

- [ ] **G07.A** Runnable four-way baseline and pre-G08 revision
- [ ] **G07.B** Real stage timing and allocation hooks
- [ ] **G07.C** Executable workload grid
- [ ] **G07.D** Paired comparison and regression reporting

## [G08 — Enforce the dependency graph](../G08.md)

- [ ] **G08.A** Resolved dependency graph and negative fixture
- [ ] **G08.B** Move shared types and their consumers
- [ ] **G08.C** Enforce forbidden edges and feature isolation

## [G09 — Replace cross-vendor error translation](../G09.md)

- [ ] **G09.A** Structured conditions at detection
- [ ] **G09.B** Independent vendor rendering
- [ ] **G09.C** Migrate producers and remove cross-vendor mapping

## [G10 — Model domains and comparison semantics](../G10.md)

- [ ] **G10.A** Checked domain construction
- [ ] **G10.B** Coercion on every input path
- [ ] **G10.C** Matching comparison, hash, uniqueness and key semantics

## [G11 — Version the catalog and upgrades](../G11.md)

- [ ] **G11.A** Existing format and version inventory
- [ ] **G11.B** Stable encoding and provenance
- [ ] **G11.C** Inspection and copy-based upgrade
- [ ] **G11.D** Catalog ownership, persistence and fork consistency

## [G12 — Split session state and transaction lifecycle](../G12.md)

- [ ] **G12.A** Single owner for each session field
- [ ] **G12.B** Transaction transitions
- [ ] **G12.C** Commit settlement and uncertainty
- [ ] **G12.D** Pool reset and invalidation

## [G13 — Persist executable definition contexts](../G13.md)

- [ ] **G13.A** Definition settings and provenance
- [ ] **G13.B** Stored name resolution and rights
- [ ] **G13.C** Nested invocation and shared state

## [G14 — Extract both SQL frontends](../G14.md)

- [ ] **G14.A** Real parser and extension inventory
- [ ] **G14.B** Frontend dispatch and binding
- [ ] **G14.C** Source fidelity and parameter order
- [ ] **G14.D** Typed virtual relations

## [G15 — Finish the typed relational IR](../G15.md)

- [ ] **G15.A** Checked identities, slots and arenas
- [ ] **G15.B** Operator coverage from scans through recursion
- [ ] **G15.C** Property inference and safe rewrites

## [G16 — Compile reusable physical programs](../G16.md)

- [ ] **G16.A** Immutable programs and per-call state
- [ ] **G16.B** Compiled access proofs and guards
- [ ] **G16.C** Physical fast paths and forceable generic execution
- [ ] **G16.D** Retire old templates and separate planner and executor

## [G17 — Unify compiled mutations](../G17.md)

- [ ] **G17.A** Stable candidate selection
- [ ] **G17.B** Ordered effects, constraints and triggers
- [ ] **G17.C** Restart, undo and safe replay
- [ ] **G17.D** All mutation entry points share the pipeline

## [G18 — Redesign the embedded API](../G18.md)

- [ ] **G18.A** Builder and lifecycle contract
- [ ] **G18.B** Session and statement ownership
- [ ] **G18.C** Guarded transactions and savepoints

## [G19 — Implement typed parameters and results](../G19.md)

- [ ] **G19.A** Typed bind layout and borrowed values
- [ ] **G19.B** Parameter shapes and retention
- [ ] **G19.C** Result classification and cardinality
- [ ] **G19.D** Bounded cursor fetch and row lifetime

## [G20 — Stream both network protocols](../G20.md)

- [ ] **G20.A** Connection ownership and worker limits
- [ ] **G20.B** Byte and row backpressure on both protocols
- [ ] **G20.C** Actual status, cancellation and shutdown settlement

## Executed checks

Log the exact command or recipe, revision, selected cases, concrete observation, counts and exit status once per run. Reference IDs from the boxes. Mark failed, blocked, skipped and deferred work explicitly.

| Round | Target observations | Run IDs and outcomes |
|---|---|---|
| G05 | Admission, identity, plan reuse | Pending |
| G17 | Definition after reopen, index selection, late rollback | Pending |
| G20 | Facade, both sockets, status, cancellation and settlement | Pending |

## Final review

- [ ] Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
- [ ] Trace a stored definition with a different caller dialect through persistence and execution.
- [ ] Trace each wire request through actual authentication, fetch, encoding and worker termination.
- [ ] Reconcile dependency edges, implementation gaps and deferred checks against the final tree.

Record the pre-G08 revision, sibling state, unresolved risks and first stabilization action.
