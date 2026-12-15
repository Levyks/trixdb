# Implementation record through G20

[Supervisor instructions](../SUPERVISOR.md) · [Opening work](RECOVERY-G04.md) · [Light verification](../THROUGH-G20.md)

**Resume here** — `v2` is at `cee6925`: ext-core (`341c10b`, fix `b7f38dd`) and G04-W1 merged; 4B and 4D recorded (REV-G04A). D5 still explains why earlier run reports do not describe `9a66756`..`8edfd1c`. Audit input: [EXTRACTION-MAP.md](EXTRACTION-MAP.md). Active: G03-W2, G04-W2 (4C/4E correction), G06-W2, G07-W2, G08-W1 re-review, G09-W2, G15-T7, G11-W1. Awaiting merge: 4A (`eng-g04-policy`), 3A and 3C (`4fc24ce`). Sibling: `../tnswire` is on local branch `trixdb-v2` at `3e90f3e`. Subagent transcripts live in `C:\Users\Levyks\.claude\projects\C--Users-Levyks-dev-libs-trixdb\bc1ac292-f008-4b34-9458-27ed0e48f444\subagents\` (the `tasks/*.output` files are empty). Next dispatch: see below. Decisions D10 (one `EvalCtx` replaces `aggregate_values`; slot frame and subquery runner through it), D11 (unsupported operators rejected at bind time) and D12 (diagnostics context per session, never thread-local) are in EXTRACTION-MAP.md; T9 starts after G09 and G03 merge, and G05-W1 follows G03 with its slots delivered with T9.

The earlier completion claim is withdrawn. The previous record is available with `git show 4562a06:review/architecture-v2/results/THROUGH-G20.md`. Its first round reported 29 tests. The second reported three tests but lacked an actual index path observation. The third reported one embedded test and two server compilation checks. Neither socket was exercised in that round. Reuse applicable observations only after reviewing their source and scope.

Use the original goal specifications. A box represents the full implementation of that checkpoint. For each Opus-approved ID the Sonnet recorder appends Path, Previous, Witness and Review in the [required format](../SUPERVISOR.md). Preserve open IDs until all substantive gaps are resolved. Keep broad qualification in the [main queue](../README.md).

## Dispatch log

| Assignment | Owned paths | Base | State | Candidate | Independent verdict |
|---|---|---|---|---|---|
| AUD-A G03/G05 audit | read-only | `8edfd1c` | done | report | 3A ACCEPT with two tests; 3B, 3C, 3D, G05.A-C REWORK |
| AUD-B G04 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| AUD-C G06-G07 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| AUD-D G08-G17 map | read-only | `8edfd1c` | done | report (EXTRACTION-MAP.md) | all IDs REWORK |
| AUD-E G18-G20 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| G03-W1 (3A-3D) | worktree trixdb-wt-g03 branch `eng-g03`; session/admission, execute, routine, effects, security, block, g03 tests | `6bf51c0` | done | `4fc24ce` | 3A and 3C ACCEPT (REV-G03A, awaiting merge); 3B and 3D REWORK |
| G04-W1 (4B, 4D, part of 4A) | worktree trixdb-eng/trixdb branch `eng-g04`; trixdb-eng/tnswire branch `trixdb-login-proof` | `8edfd1c` | merged `cee6925` | `a30229a` plus tnswire `3e90f3e` | ACCEPT (4B and 4D, REV-G04A) |
| G06-W1 | worktree trixdb-wt-difftest branch `g06-typed`; `crates/trixdb-difftest` | `8edfd1c` | done | `44f9e1c` | REWORK |
| G07-W1 | worktree trixdb-wt-bench branch `g07-bench`; `bench/` | `8edfd1c` | done | `7db858f` | REWORK |
| G08-W1 | worktree trixdb-wt-graph branch `g08-graph`; review/roadmap graph tool | `8edfd1c` | done, merge 3 queued | `f78295b` | ACCEPT (G08.A accepted; mechanism part of G08.C accepted) |
| G09-W1 | worktree trixdb-wt-diag branch `g09-diag`; core errors, renderers, producers except plsql/ddl/account | `8edfd1c` | done | `8f35953` | REWORK |
| G04-W2 (4A rest, 4C, 4E) | worktree trixdb-pol/trixdb branch `eng-g04-policy`; trixdb-pol/tnswire branch `trixdb-policy` | `e4b8b94` | done, merge 4 queued | `c55a3f8` plus tnswire `78f0860` | ACCEPT (4A, 4C, 4E; 4E also needs the g06-typed merge) |
| G08-T2 (leaf modules to trixdb-core) | worktree trixdb-wt-core branch `ext-core` | `6bf51c0` | merged `341c10b` (fix `b7f38dd`) | `0a70bd6` | merged into `cee6925` |
| G03-W2 (3B, 3D) | continues G03-W1 findings | `4fc24ce` | running | none | pending |
| G06-W2 | continues G06-W1 findings | `44f9e1c` | running | none | pending |
| G07-W2 | continues G07-W1 findings | `7db858f` | running | none | pending |
| G09-W2 | continues G09-W1 findings | `8f35953` | supervisor rework running | `3ed33ac` | rework by supervisor |
| G15-T7 (BoundExpr operators and subquery port, D1) | worktree trixdb-wt-ir branch `ir-ops` | `0a70bd6` | done, merge 5 queued | `d48e021` | ACCEPT (REV-T7) |
| G11-W1 (catalog format) | worktree trixdb-wt-cat branch `cat-format` | current `v2` | running | none | pending |

**Next dispatch**

- Independent review of each W1 candidate by a different Sonnet reviewer.
- Merge G03-W1 (3A and 3C) and G04-W2 4A when ready; the G05 writer waits for the G03 merge, since both edit `session/execute.rs` and the prepared paths.
- G04-W2: 4A, 4C and 4E policy, protection modes, fixtures, consumers and docs.
- G06-W2: reference profiles, variants and shrinking.
- G07-W2: engine spans.
- T2 and T3 leaf moves after G04, G03 and G05 integrate, then T5 onward (see EXTRACTION-MAP.md).

**Suites due at integration** (run once on merged `v2`, per D9; extend per assignment)

- `accounts`, `g03_admission`, `dictionary`, `sysrel_cross`
- trigger, plsql, view and batch suites
- `trixdb-server-tns`, `trixdb-server-mysql`
- `network_auth_readonly` and the migrated network fixtures

## Open evidence list

Items that need a live reference run before they can be claimed; until then they stay recorded as deferred.

- Oracle: sequence errors 8003, 8004, 4002-4010; 4080; DDL condition mappings.
- MySQL: 1052, 1055, 1582, 1792, 1829, 3105; texts of 1690 and 1366.
- `VALUE_ERROR` versus ORA-01426.
- DDL pre-commit ordering.
- `RETURNING` needing SELECT.
- ORA-04092 wording.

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

### Merged run at `cee6925` (G04-W1, ext-core and bench fix on `v2`)

- Reviewed source `a30229a` with tnswire `3e90f3e`; integrated `cee6925`. Sibling `../tnswire` on local branch `trixdb-v2`.
- Cargo runs went through `python -B review/roadmap/check.py root <timeout> test --locked ...` (watchdog).
- `trixdb-sql` integration suite (`--features test-support --test integration`): 680 passed, 0 failed, 1 ignored.
- `trixdb-server-tns`: 12 + 11 passed (as reported by the merging Sonnet; the two figures are the lib and the integration targets).
- `trixdb-server-mysql` lib: 3 passed.
- `trixdb` `network_auth_readonly`: 4 passed.
- Counts are as reported by the integrating assignment; the recorder did not rerun them. They cover 4B and 4D only; the G05, G17 and G20 rounds stay OPEN.

## Final review

- [ ] **F1** Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
- [ ] **F2** Trace a stored definition with a different caller dialect through persistence and execution.
- [ ] **F3** Trace each wire request through actual authentication, fetch, encoding and worker termination.
- [ ] **F4** Reconcile dependency edges, implementation gaps and deferred checks against the final tree.

Record the pre-G08 revision, sibling state, unresolved risks and first stabilization action.
