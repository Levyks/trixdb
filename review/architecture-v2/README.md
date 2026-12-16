# TrixDB architecture v2

Build one embedded OLTP database with two independently verified SQL frontends, two optional network protocols and a shared transactional catalog. Keep the existing memory tree, forkable fixtures and redb through the redesign. Make the persistent layout decision with measurements in G31. This is a pre-release engineering plan. Checked goals link to their evidence. The campaign table in VERIFY.md tracks the broader checks still due.

**Start here** — [Source integration through G20](THROUGH-G20.md) · [Desktop prompt](DESKTOP.md) · [Live record](results/THROUGH-G20.md) · [Extraction map](results/EXTRACTION-MAP.md)

Resume from `1f7e57a` or its descendants. The record preserves 18 accepted items and flags six provisional claims within the 52 open items. Start with [the actual prepared query path](results/INTEGRATION.md). The source pass supersedes the supervisor workflow, per-goal prompts, numerical order below and verification timing through G20. No Cargo or test runs in this pass. Keep the main queue for qualification after implementation.

Use the [engineering contract](CONTRACT.md). The [verification schedule](VERIFY.md) and [qualification rules](EVIDENCE.md) resume in a separate stabilization assignment. Keep [opening evidence](results/RECOVERY-G04.md) and the full recorded handoff.

## Standard workflow outside the current source pass

1. Work in numerical order. Each goal assumes the preceding changes, including migrations and API renames. Carry the previous evidence forward. For a narrower session, finish one lettered checkpoint and record exactly which checkpoint comes next.
2. Read the current code before following a path or symbol. These documents use the handoff names as search anchors. Rust fragments specify interfaces and invariants. They omit imports, derives and project-specific plumbing. Adapt them to actual lifetimes and existing types.
3. Every goal is in scope. Experiments include implementation, comparison and a recorded adoption or rejection. A measured rejection completes an experiment. Do not ship every competing prototype. An unrun experiment stays open.
4. Each goal ends with working, testable code. Keep the current engine usable during extraction. Replace old paths one feature family at a time with dual execution **in tests on independent databases**. Never dual-apply production writes.
5. The continuous assignment explicitly authorizes all goals through G20. Outside that assignment, work on the next goal only when explicitly tasked. If a prerequisite fails, isolate the failure, finish independent work, record the failing command and the smallest remaining action. Do not silently change a target or lower an acceptance threshold.

## Compatibility routing

The [case index](CASES.md) maps all three handoff ledgers and the interrupted Oracle feature corpus to their source locations and goal owners. Use a filtered case to reproduce and confirm a fix. Reserve profile-wide claims for complete runs at the scheduled boundaries.

## Goal queue

### I. Stabilization and evidence

| Done | Goal | Review artifact |
|---|---|---|
| [x] | [G01 · Isolate the MySQL reference runner](G01.md) | Owned disposable instances and failure-path tests. [Result](results/G01.md): implemented and live-verified; gate D clippy went green with the G02 `json.rs` fix |
| [x] | [G02 · Recover the interrupted integration](G02.md) | Reproductions, preserved fixes and a green local baseline. [Result](results/G02.md): focused desktop checks verified (28 integration tests, feature-off compile gated); all-features sweep deferred to stabilization |
| [ ] | [G03 · Unify statement admission](G03.md) | Effect checks shared by all execution paths. [Evidence in progress](results/RECOVERY-G04.md) |
| [ ] | [G04 · Separate trusted and authenticated access](G04.md) | Explicit listener credentials and principal lifecycle. [Evidence in progress](results/RECOVERY-G04.md) |
| [ ] | [G05 · Fix plan validity and session values](G05.md) | One dependency key and dynamic value slots |
| [ ] | [G06 · Build the equivalence matrix](G06.md) | Typed observations and reference provenance |
| [ ] | [G07 · Measure the actual baseline](G07.md) | Layer profiles, workload traces and a regression policy |

### II. Domain model and language boundaries

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G08 · Enforce the dependency graph](G08.md) | Workspace boundaries and compile-time checks |
| [ ] | [G09 · Replace cross-vendor error translation](G09.md) | Semantic diagnostics and independent mappings |
| [ ] | [G10 · Model domains and comparison semantics](G10.md) | Typed coercions and key equivalence |
| [ ] | [G11 · Version the catalog and upgrades](G11.md) | Round-trip fixtures, migration and recovery |
| [ ] | [G12 · Split session state and transaction lifecycle](G12.md) | Explicit state machines and reset contracts |
| [ ] | [G13 · Persist executable definition contexts](G13.md) | Cross-dialect views, defaults and code execution |
| [ ] | [G14 · Extract both SQL frontends](G14.md) | AST extension handling and source fidelity |

### III. Compilation and public interfaces

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G15 · Finish the typed relational IR](G15.md) | Parser-free binding result and property checks |
| [ ] | [G16 · Compile reusable physical programs](G16.md) | Reusable plans, per-execution state and specialization |
| [ ] | [G17 · Unify compiled mutations](G17.md) | One DML pipeline with counts, triggers and undo |
| [ ] | [G18 · Redesign the embedded API](G18.md) | Builders, transaction guards and statement handles |
| [ ] | [G19 · Implement typed parameters and results](G19.md) | Typed binds, rows, cursors and result helpers |
| [ ] | [G20 · Stream both network protocols](G20.md) | Backpressure, descriptors, cancellation and shutdown |

### IV. Performance

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G21 · Specialize exact numeric execution](G21.md) | Raw numeric predicates and exact fallback |
| [ ] | [G22 · Reduce allocations and batch execution](G22.md) | Borrowed cells, arenas and vectorized operators |
| [ ] | [G23 · Optimize indexed write batches](G23.md) | Compiled encoders and table-local fast paths |
| [ ] | [G24 · Expose plan and runtime measurements](G24.md) | EXPLAIN, actual cardinalities and cost attribution |
| [ ] | [G25 · Improve estimates and join planning](G25.md) | Statistics, rewrites and join ordering |
| [ ] | [G26 · Implement physical alternatives](G26.md) | Probe batches, merge, aggregation and top-K |
| [ ] | [G27 · Bound memory and implement spill](G27.md) | External sort, partitioned joins and aggregation |

### V. Storage and recovery

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G28 · Verify MVCC and crash recovery](G28.md) | Histories, fault points and invariant checking |
| [ ] | [G29 · Decouple read acquisition from durable apply](G29.md) | Measured publication prototype with safe fencing |
| [ ] | [G30 · Compare physical partition layouts](G30.md) | Three redb layouts and retention results |
| [ ] | [G31 · Decide the persistent backend](G31.md) | Measured choice, alternative prototype and migration |

### VI. Oracle verification and completion

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G32 · Complete Oracle type and driver fidelity](G32.md) | Exact descriptors, numerics, temporal and client evidence |
| [ ] | [G33 · Complete Oracle SQL and dictionary behavior](G33.md) | Headings, JSON, relational cases and metadata |
| [ ] | [G34 · Implement Oracle locking and constraint states](G34.md) | Versioned lock behavior, row identity and DDL |
| [ ] | [G35 · Complete stored program execution](G35.md) | Compilation, rights and functions in DML |
| [ ] | [G36 · Complete trigger semantics](G36.md) | Event coverage, mutation checks and output |

### VII. MySQL verification and completion

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G37 · Complete MySQL scalar and session behavior](G37.md) | Versioned modes, functions, variables and diagnostics |
| [ ] | [G38 · Complete MySQL schema and mutation behavior](G38.md) | DDL, DML, type limits and affected counts |
| [ ] | [G39 · Complete MySQL metadata and stored code](G39.md) | Dictionary, procedures, functions and triggers |

### VIII. Consumer and release qualification

| Done | Goal | Review artifact |
|---|---|---|
| [ ] | [G40 · Prove the simulator and driver topology](G40.md) | Live mixed-language compatibility workloads |
| [ ] | [G41 · Harden under adversarial workloads](G41.md) | Fuzz, soak, resource and portability evidence |
| [ ] | [G42 · Consolidate and qualify the release](G42.md) | Reproducible release dossier and public contracts |

## What success means

- An application inserts through embedded MySQL, serves Oracle and MySQL compatibility views concurrently and can reopen or fork the same committed state. Neither reader changes the language of a stored expression.
- A prepared statement cannot observe another user's identity or a stale schema. An optimization cannot bypass privileges, read-only state, cancellation, constraints, undo or diagnostics.
- The facade supports small synchronous applications without pulling in a runtime. Both listeners use that engine with bounded memory and accountable shutdown.
- Real-server and driver evidence identifies support per version, feature and execution path. The product documents unresolved incompatibilities.
- Measured hot paths have attributable costs. The final storage decision includes a comparison on the intended workload, recovery evidence and an upgrade plan.

The program targets the capabilities in the review and the two existing compatibility tracks. It does not promise arbitrary vendor feature parity. Keep a versioned support matrix and a reproducible failing example for every remaining gap.
