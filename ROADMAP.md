# TrixDB production roadmap

Build one embedded OLTP engine that an application can use primarily through MySQL 8.4 or through Oracle 11g and 23 Free. A transaction written through either listener must survive reopen and be visible through the other under documented rules. Keep memory-only use, predictable point reads, fast fixtures and durable writes first-class.

## Current position

**HOLD at the build baseline.** Source reviewed at `ca4e989`. Start by reconstructing the pinned wire dependency in a disposable checkout and fixing all three CI patch paths. Then establish the coverage inventory and close the data-safety risks below. Preserve any local sibling changes.

The tree contains substantial implementations, including prepared execution, sampled statistics, spill paths, a single-file redb default and two listeners. The previous integration reported workspace, lint and graph passes at `d2e6b00`. Those results predate the current candidate. Native MySQL behavior, the actual ownership split, storage selection, live comparisons and release qualification remain open. Both endurance runs are pending.

Maintain just these paragraphs at handoff. Record the next executable action, last **verified** revision, evidence path and blockers. Keep results with the affected capability or experiment. Never append a session history.

## How to execute

Use [AGENTS.md](AGENTS.md) for commands and cadence. One agent, one checkout, one build job. The entire plan is in scope, including experiments, client workflows and cleanup. Use this order. Each row depends on the preceding contracts it consumes. If a prerequisite is unavailable, record the exact missing evidence and continue independent work. Never declare a dependent exit complete on that basis.

| Order | Work | Evidence required to leave the step |
|---|---|---|
| 1 | [Build](#build) and [inventory](QUALIFICATION.md#inventory-and-evidence) | Rebuilt checkout, reference profiles pinned, all capability families decomposed, reproducible baseline and known skips |
| 2 | [Correctness](#correctness) | Regression per risk, safe inspection and publication, explicit commit outcomes, independent model and interruption results |
| 3 | [Architecture](#architecture) | One production owner per operation, complete parser-free execution path, lifetime and reuse proofs, enforced graph |
| 4 | [Compatibility](#compatibility) | Implement and compare both profiles by family, shared-database scenarios and application journeys. Close all in-scope leaves through reference verification |
| 5 | [Performance](#performance) and [storage selection](#storage-and-recovery) | Comparable measurements, candidate decisions, qualified migration path, losing code removed |
| 6 | [Qualification](#qualification) | Frozen integrated revision, all required evidence, both final runs in order, explicit ship or hold decision |

Begin measuring at step 1. Design persisted identities and domains before changing stored values. Feed cases discovered in later steps back into the owning specification and rerun affected checks. A milestone is an integration boundary, never an instruction to stop there.

## Build

1. Inspect both repositories with `git status -sb` and `git rev-parse HEAD`. Cargo resolves `../tnswire` even for an embedded build. The [workflow](.github/workflows/architecture.yml) pins `b80b4617d590c49cea44458c291b5d900126369d` plus the [local patch](patches/tnswire.patch). In a **fresh, owned** sibling at that revision, from the TrixDB root, use the following POSIX commands. An existing development sibling may already be modified.

   ```sh
   patch_path="$PWD/patches/tnswire.patch"
   git -C ../tnswire apply --check "$patch_path" && git -C ../tnswire apply "$patch_path"
   ```

   `git -C` resolves a relative patch inside the sibling. Correct every CI job and verify reconstruction on clean runners. Record both revisions, patch digest and resulting tree. Check cancellation, deadlines, LOBs and write observation. Never reset or publish somebody else's sibling.
2. Check the manifests, vendored MySQL patch and both lockfiles. Keep locked builds unless reconciliation is needed. Preserve unrelated pins. Exercise active targets, dependency graph and a clean external consumer. Require a real smoke through prepare with two keys, rollback, commit and file reopen.
3. Record the first passing revision, fixture hashes and environment. Capture the current [benchmark baseline](bench/README.md) before refactoring. Retain the separately disclosed `b773fc0` comparison. Log missing environments independently.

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
