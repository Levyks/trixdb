# Implementation record through G20

[Supervisor instructions](../SUPERVISOR.md) · [Opening work](RECOVERY-G04.md) · [Light verification](../THROUGH-G20.md)

**Resume here** — Starting source `4562a06`. R1 already completed. Dispatch the opening reviews and keep the current code. The Sonnet recorder updates this line with the latest integrated revision, active owners, outstanding findings and next dispatch.

The earlier completion claim is withdrawn. The previous record is available with `git show 4562a06:review/architecture-v2/results/THROUGH-G20.md`. Its first round reported 29 tests. The second reported three tests but lacked an actual index path observation. The third reported one embedded test and two server compilation checks. Neither socket was exercised in that round. Reuse applicable observations only after reviewing their source and scope.

Use the original goal specifications. A box represents the full implementation of that checkpoint. For each Opus-approved ID the Sonnet recorder appends Path, Previous, Witness and Review in the [required format](../SUPERVISOR.md). Preserve open IDs until all substantive gaps are resolved. Keep broad qualification in the [main queue](../README.md).

## Dispatch log

| Assignment | Owned paths | Base | State | Candidate | Independent verdict |
|---|---|---|---|---|---|

## [G05 — Fix plan validity and session values](../G05.md)

- [ ] **G05.A** Schema, setting and cross-session cases
- [ ] **G05.B** One validity key against the pinned cut
- [ ] **G05.C** Execution slots, stale handles and bounded caches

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

## Focused rounds

Use the [actual target observations](../THROUGH-G20.md). Keep one summary line per round. Reference the command log below it. A rerun must retain previous failures, fixes and counts.

- Run G05 OPEN Admission, identity, cache validity
- Run G17 OPEN Cross-dialect reopen, actual index path, rollback
- Run G20 OPEN Facade and both live sockets, status, cancellation, settlement

## Command log

Record commands, revision, target observations, exits, passed, failed, skipped and ignored counts here.

## Final review

- [ ] **F1** Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
- [ ] **F2** Trace a stored definition with a different caller dialect through persistence and execution.
- [ ] **F3** Trace each wire request through actual authentication, fetch, encoding and worker termination.
- [ ] **F4** Reconcile dependency edges, implementation gaps and deferred checks against the final tree.

Record the pre-G08 revision, sibling state, unresolved risks and first stabilization action.
