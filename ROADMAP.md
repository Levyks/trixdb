# TrixDB production roadmap

Build one embedded OLTP engine that an application can use primarily through MySQL 8.4 or through Oracle 11g and 23 Free. A transaction written through either listener must survive reopen and be visible through the other under documented rules. Keep memory-only use, predictable point reads, fast fixtures and durable writes first-class.

## Current position

**HOLD at [Wave 1](#wave-1-foundations).** Verified code revision `6254bb3`: the session type and runtime state are engine-owned `trixdb_engine::session::Session<F>` (Engine/config/SessionCore/TransactionManager + opaque frontend state, lifecycle Drop on the engine); its parser-free public API is inherent on that engine type (configuration, read-only, cancellation/run_cancellable, plan controls/stats, isolation, transaction status/guards, commit/rollback/savepoints, autocommit, invalidation, user/current_schema, prepared-handle validation/batch preflight, and `execute_compiled_program` through `CompiledProgramFrontend`). Parser-free account commands (`AccountStatement`, `SessionSetting`, `Item`, `IsolationSetting`) live in `trixdb-compiler-port::account`; `trixdb-engine` owns the privilege/account domain (`Access`, `Subject`, `CatalogPrivileges`, grant helpers, `account::apply`), engine account command dispatch (`execute_account`), ALTER SESSION mapping/dispatch (`alter_session` through `SessionChange`), and complete account DDL orchestration (`AccountExecutionFrontend`, exclusive schema admission, private DDL transaction, precommit, authorization hook, engine account apply, private commit publication and partition unlink). SQL supplies only its parser-aware authorization/observer/drop-host hooks and definer-frame/cache state. SQL's parser-aware methods live in `SessionExt`/crate-private `SessionRuntime` frontend extension traits over the engine session, with `SessionExt` re-exported through `trixdb_sql` and the facade and every in-repo caller migrated. `trixdb-engine` owns Engine, storage/catalog lifecycle, authentication, transaction manager and typed transaction-command dispatch (`TxnAction`), session transaction lifecycle/guards/statement repair, session runtime reset, parser-free session-change dispatch (`SessionChange`), identity checks, temp rows, cancellation/plan controls, results/cursors, dialect policy, structured database-DDL errors, `Prepared` metadata/validity/`from_program`/batch-shape and bind-domain validation, and compiled-program orchestration (`CompiledProgramFrontend`, `CompiledProgramRequest`, `ProgramAuthorization`, `AdmissionObserver`, admission, deferred projection, cursor lifetime and failure settlement). Engine has no dialect/frontend/parser dependencies; compiler-port owns parser-free DML/subquery/source-query/account contracts; listeners route classification through `Engine::analyze_source`; target boundaries and facade public surface are enforced (`graph.py check`/`selftest` pass). The clean `tnswire` sibling is detached at `166f3fdad39368161eda5b94521ee77e22ac4a3e` (also tip of `origin/trixdb-v2`) with direct wire fixes `bb1cc48`/`166f3fd`; CI checks the exact clean pin and TrixDB applies no downstream tnswire patch. Windows spill identity uses volume/file index. Locked workspace tests, strict clippy `-D warnings`, wasm facade check, 10,000-execution reuse proof, both inventory checks and frozen baseline provenance verification at `2809c66` pass. Next executable action: invert the remaining parser-dependent statement dispatch in `crates/trixdb-sql/src/session/ext.rs` (DML/DDL execution orchestration and legacy prepared mutation/batch execution driver) into typed compiler-port commands executed by engine orchestration, then delete SQL runtime exports and update the SessionExt boundary. Blocker: although Session ownership, state, public control API, prepared-handle validation/batch preflight, compiled-program entry, privilege/account domain, parser-free account commands, account dispatch and account DDL orchestration are engine-owned, SQL still performs parser-dependent DML/DDL execution dispatch and the legacy batch mutation driver; live MySQL 8.4 and Oracle 11g/23 Free reference profiles have no reachable endpoints/credentials in this environment and remain recorded as missing evidence in both inventories.

The tree contains substantial implementations, including prepared execution, sampled statistics, spill paths, a single-file redb default and two listeners. The previous integration reported workspace, lint and graph passes at `d2e6b00`. Those results predate the current candidate. Native MySQL behavior, the actual ownership split, storage selection, live comparisons and release qualification remain open. Both endurance runs are pending.

Maintain just these paragraphs at handoff. Record the next executable action, last **verified** revision, evidence path and blockers. Keep results with the affected capability or experiment. Never append a session history.

## Parallel execution

Follow the [supervisor and worker rules](AGENTS.md#coordinated-parallel-work). The four waves cover the entire plan. Use the requested wave as the stopping point. Independent work within a wave starts together. Integrate small reviewed changes as their dependencies land. Keep one host build queue and reserve exclusive timing windows.

### Wave 1. Foundations

For [embedded JDBC and fixtures](BINDINGS.md#delivery-order), A reviews facade requirements and E measures schema scaling separately from the frozen baseline. Implementation starts in Wave 2.

These six assignments can start immediately from the same recorded TrixDB base. Where slots are limited, start F, A and B first. Prepare baseline inputs early and schedule C, D and E as capacity opens. The supervisor owns integration and reviews contracts. The letters identify assignments, never production names.

| Owner | Exclusive work | Required integrated result |
|---|---|---|
| F. Dependencies and CI | [Build](#build), [wire dependency](#wire-dependency), workflow, graph tooling, workspace manifests and locks | Reviewed fixes committed directly in tnswire, immutable accessible pin, clean reconstruction without patching, working CI commands, strict graph rules and failing boundary fixtures |
| A. Engine and API | [Architecture](ARCHITECTURE.md), engine and SQL ownership, compiler ports, facade, adapters, shared IR and session correctness, excluding B's files | Engine owns actual state, dispatch, transactions, preparation and cursors. SQL compiles owned commands. Migrate every caller, remove obsolete exports, prove reuse, invalidation, rights, failure and shutdown behavior |
| B. Persistence | [Storage](STORAGE.md#inspection-and-migration), storage crate, engine `db_upgrade.rs`, spill files, migration and recovery fixtures | Safe existing-file open, private staging and spill, verified publication, truthful commit outcomes, independent histories, deterministic faults and child-process interruption on current layouts |
| C. MySQL evidence | [MY01 through MY34](MYSQL.md), MySQL corpus, MySQL inventory records and reference probes | Map vendor features and implementation gaps, including absent behavior, to individual versioned contracts. Add discriminating cases for modes, charset, collation, transaction visibility and native routines |
| D. Oracle evidence | [OR01 through OR30](ORACLE.md), Oracle corpus and records, shared [inventory schema and validator](QUALIFICATION.md#inventory-and-evidence) | Separate 11g and 23 Free evidence, preserve ledger provenance, add probes for typed DATE, headings, intervals and triggers. Validate both inventories with failing fixtures |
| E. Performance baseline | [Harness](bench/README.md), workload generator, measurements and evidence, excluding manifests and locks | Freeze datasets, controls and environment. Capture a reproducible pre-refactor [baseline](PERFORMANCE.md#measurement-contract), identify missing counters and measure overhead. Preserve the earlier comparison point separately |

**First agreements.** A defines the compiler port, validity and engine ownership with F before graph rules change. B defines the offline cut, verification callback and commit receipts with A. D publishes the shared inventory schema and owns shared runner files. C contributes MySQL observations through that interface. E specifies instrumentation with A and B, who wire their own code. F alone edits shared manifests, locks, graph rules and the sibling. Assign other overlapping files explicitly before editing.

**Review before adding infrastructure.** Each owner applies [reuse before building](AGENTS.md#reuse-before-building) to existing and proposed code. A demonstrates the [compiler connection](ARCHITECTURE.md#proving-the-compiler-is-connected) before extending the command model. F reconciles manifest and lock changes from every worker, including any new port crate and benchmark dependencies. Confirm the integrated graph and preserve the measured baseline separately.

**Integration order.** F produces the clean dependency and baseline build first. E measures the frozen baseline before any refactor is included in that measured tree. Other branches can advance meanwhile. Merge the inventory schema before the profile records. Integrate A's ports before dependent runtime changes. Integrate B's verification and recovery changes against those ports. Land enforcement alongside the ownership moves, then migrate remaining consumers and delete obsolete paths. Use [correctness](#correctness) as a checklist throughout.

**Exit.** Review all six deliverables against the integrated code. Require a clean paired checkout, both locks, [integration checks](AGENTS.md#verification-cadence), active feature and graph gates, storage fault results, API smoke and the 10,000-execution reuse proof. Require [both production inventories](QUALIFICATION.md#inventory-and-evidence) and a [verified measurement baseline](PERFORMANCE.md#measurement-contract). Record unavailable profiles or missing evidence as blockers. Continue independent work while blocked. Native feature completion and the full vendor matrix belong to later waves. Stop here under a Wave 1 goal.

### Wave 2. Native dialects and interoperability

Requires stable Wave 1 ports, identities, publication contracts and inventories. Complete [compatibility](#compatibility). Assign the following responsibilities independently, queuing excess work behind available slots.

| Shared dependency or owner | Parallel work after the relevant interface is agreed |
|---|---|
| Domain owner defines versioned conversion, collation, hash and key rules | MySQL language and builtin owner, Oracle language and builtin owner |
| Catalog and mutation owners define identity, DDL, authorization, lock, undo and invocation contracts | MySQL schema and stored-program owner, Oracle PL/SQL and trigger owner |
| Engine owner defines descriptors, warnings, statement receipts, fetch and cancellation | MySQL protocol owner and Oracle TNS owner. The latter owns direct `tnswire` fixes |
| Bindings owner consumes the synchronous facade and stable cursor contract | [BoltFFI and embedded JDBC](BINDINGS.md), both Hibernate dialects, pools, Flyway and Java memory templates |
| Evidence owners maintain independent observations and fixtures | Native application journeys and the [mixed-dialect matrix](ARCHITECTURE.md#shared-database-contract) |

**Exit.** Every in-scope native leaf reaches reference verification on each applicable release. Reconcile missing features, client paths and cross-dialect effects. Unavailable environments stay open.

### Wave 3. Performance and storage selection

Measure [schema construction and cold startup](BINDINGS.md#1-measure-schema-setup-first). Implement [portable images and build tooling](BINDINGS.md#5-portable-images-and-build-tooling) and compare import against SQL replay and template reuse.

Use the [performance experiments](PERFORMANCE.md#experiments) and [storage selection](#storage-and-recovery). Assign indexed writes (P01), prepared execution (P02), numeric and batch work (P03/P04), statistics and search (P05), physical operators and spill (P06/P07), commit and layout experiments (P08), and wire encoding (P08) to independent owners. Agree on shared counters, plan properties, operator interfaces and memory reservations first. Reuse the same baseline, correctness oracles and exclusive measurement queue.

**Exit.** Measure every candidate, explain rejected alternatives and regressions, prove recovery and migration for the selected design and remove losing production paths. Repeat affected compatibility checks.

### Wave 4. Qualification

Include the [embedded JDBC and image release checks](BINDINGS.md#release-checks) before freezing the candidate.

Run independent [qualification](#qualification) assignments for client and vendor matrices, platform exchange, crash histories, fuzzing, distribution and design review on isolated resources. Integrate fixes and repeat affected checks on one frozen revision. Serialize final benchmark timing. The one-hour stress pass and then the 24-hour soak run alone, last, under the [endurance rules](QUALIFICATION.md#final-endurance-checks).

## Build

1. Reconstruct the [wire dependency](#wire-dependency) first. Prove clean source and lock resolution for the integration checkout, CI and any worker that builds.
2. Check the manifests, vendored MySQL changes and both lockfiles. Keep locked builds unless reconciliation is needed. Preserve unrelated pins. Exercise active targets, dependency graph and a clean external consumer. Require a real smoke through prepare with two keys, rollback, commit and file reopen.
3. Record the first passing revision, fixture hashes and environment. Capture the [benchmark baseline](bench/README.md) against those inputs. Retain the separately disclosed `b773fc0` comparison. Log missing environments independently.

### Wire dependency

**Fix TNS library defects in [Levyks/tnswire](https://github.com/Levyks/tnswire) itself.** TrixDB owns the adapter and database behavior. The wire library owns negotiated capabilities, codecs, framing, count validation, protocol state and generic transport behavior. Keep it usable by other consumers. Never add consumer-specific branches, duplicate codecs or maintain a downstream wire patch.

1. Inspect both repositories and their remotes. The current [workflow](.github/workflows/architecture.yml) uses `166f3fdad39368161eda5b94521ee77e22ac4a3e` from `Levyks/tnswire` directly with a clean sibling checkout and no downstream patch. Start a dedicated library branch from the verified pin in an isolated checkout. Preserve existing sibling files, including uncommitted changes. Never switch, reset or patch a user's development checkout.
2. Review each historical hunk against the library and both consumer contracts. Cover chrono features, binary float and interval negotiation, long chunk termination, LOB define replies, prefetch and end-of-call framing. Implement correct behavior at its owner, including bounded execute-count validation before allocation. Share decoded fields and validation across paths. Distinguish incomplete frames from invalid counts with typed errors. Never select a parser fallback by matching a formatted error prefix. Add positive and malformed packet tests in the library, plus adapter regressions. Explain rejected hunks. Blindly committing the patch is insufficient.
3. Commit library fixes in that repository. Verify the library via the `wire` watchdog and exercise TrixDB consumers against the exact clean commit. Record the SHA and confirm a fresh clone can fetch it before changing the shared pin. Use only an explicitly authorized library push destination. Without that permission retain local commits, continue independent work and leave the remote-pin gate open.
4. Update every CI checkout to the same immutable library SHA, remove all patch application steps and delete `patches/tnswire.patch` in the same TrixDB change. Update these instructions to name the final pin. Keep one reproducible source of the pin across runners. Preserve unrelated patches, including historical benchmark inputs.
5. Cargo resolves `../tnswire` even for embedded targets. Give each building checkout an adjacent clean sibling at the exact SHA, for example `<owned-root>/integration/trixdb` and `<owned-root>/integration/tnswire`. Use a clean detached checkout after the library owner commits. Check HEAD and a clean status before and after. Reproduce from scratch, including graph, default, minimal, TNS runtimes and benchmark builds. No mutable branch tip, uncommitted overlay, machine-specific override or build-time patch may be required.

## Correctness

Prioritize silent corruption, unauthorized effects, ambiguous commits and false success. Some paths have regressions already. Inspect and extend them before writing replacements.

- [Storage safety](STORAGE.md#inspection-and-migration) comes first. Resolve existing-file initialization, verification after publication, source consistency and spill privacy. Prove crash and history outcomes on the current default before changing layouts.
- [Execution](ARCHITECTURE.md#semantic-invariants) must preserve nullable predicates, short-circuit errors, domain equality and index probes. Exercise forced full scans against optimized paths, including older persisted rows.
- [Session and wire](ARCHITECTURE.md#session-and-transaction-lifetime) must enforce effective rights, bounded caches, truthful transaction guards, fetch lifetimes, warnings, failure before EOF and one shutdown deadline. Keep regressions through the public callers.
- Establish negative cases for accepted settings that do nothing, fabricated metadata, parser fallback across dialects and comparison runs with no actual observations. A silent approximation is a correctness defect.

## Architecture

Follow [ARCHITECTURE.md](ARCHITECTURE.md) through the facade, both servers, compiler, storage and back. Finish ownership before expanding runtime policy. Move one working path at a time, remove its predecessor and update all consumers. Break unshipped APIs in place. Durable data has a separate compatibility contract.

## Compatibility

Use [MYSQL.md](MYSQL.md) and [ORACLE.md](ORACLE.md) as implementation requirements. Start each layer with MySQL to expose accidental Oracle assumptions, then prove the same engine contract against both Oracle profiles. Neither dialect may depend on the other's grammar. Keep [COMPATIBILITY.md](COMPATIBILITY.md) as the reader-facing claim index.

1. Establish native grammar, session state, type domains, conversion, collation, binds and diagnostics.
2. Complete names, DDL, metadata, rights, relational operators, builtins, writes, locks and transaction semantics.
3. Complete stored languages, triggers, protocol state machines and application workflows. Run [mixed-dialect scenarios](ARCHITECTURE.md#shared-database-contract) throughout.
4. Reconcile the inventories in both directions. Every supported native operation has reference evidence and every documented vendor surface has a disposition. Case counts and ledger lengths cannot establish parity.

The product includes application-facing SQL, stored programming, metadata, ordinary account administration, transactions and drivers on a single embedded database. Replication, distributed coordination, vendor server installation, physical file compatibility and vendor fleet administration are outside that product boundary. Record any client-visible effects and rejection behavior. MariaDB is excluded. Any further scope reduction requires an explicit owner decision. Difficulty, low usage and missing fixtures leave work open.

## Performance

Implement and measure every [performance experiment](PERFORMANCE.md). Establish the bottleneck at each layer, verify semantics and compare alternatives on representative loads. Retain the simplest path meeting the recorded targets. A measured rejection closes an experiment. It cannot close a missing product capability.

## Storage and recovery

[STORAGE.md](STORAGE.md) defines the safety contract for all phases. Compare publication strategies, file layouts and a second ordered backend under the same contract. Single-file redb remains provisional until durable tail latency, point CPU, retention, recovery and migration costs are measured together.

## Qualification

[QUALIFICATION.md](QUALIFICATION.md) owns evidence, platform, reference, release and [endurance gates](QUALIFICATION.md#final-endurance-checks). Finish the work and clear every blocker before starting the one-hour stress pass. The 24-hour soak is the last check in the entire plan. Publication requires separate authorization.






