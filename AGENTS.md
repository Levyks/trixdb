# Working on TrixDB

[ROADMAP.md](ROADMAP.md) owns execution order, [workstream assignments](ROADMAP.md#parallel-execution) and the one current handoff. [README.md](README.md) describes the product. Read the current code and applicable specifications before editing.

## Coordinated parallel work

For roadmap implementation, use one supervisor and parallel specialist agents. Keep the same owners through review and integration when possible. Start four to six independent workers where capacity permits. With fewer slots, launch the highest-priority independent work first and reuse slots as they free up. A worker with one assigned responsibility does not delegate further. Routine single-owner tasks can proceed directly.

1. **Supervisor.** Inspect Git state, select the requested wave and freeze the baseline revision. Agree on shared interfaces, scope and acceptance evidence before dispatching dependent work. Delegate implementation, test authorship and fixes. Keep the main context for architecture decisions, scheduling, code review, integration and the final report.
2. **Assignments.** Give each worker a base SHA, owned paths, read-only dependencies, required callers, negative cases, verification budget and exit condition. Maintain the ownership list in the session. Assign one writer per shared file, including manifests, lockfiles, facade exports, test registries, checker rules and inventory schema. Route changes across a boundary to its owner. Reassign explicitly when a dependency moves.
3. **Isolation.** Give each writer a dedicated branch and worktree from the agreed base. Preserve user work and unfinished branches. Resolve the [wire dependency](ROADMAP.md#wire-dependency) relative to each worktree before building. Source-only workers need no build tree. Keep integration and measured baseline inputs separate. Never run concurrent Git writes in one checkout or share mutable fixtures, ports or build output across workers.
4. **Review.** Workers commit coherent slices locally and return SHA, paths, production call chain, invariant, discriminating regression or measurement, checks actually run and remaining gaps. The supervisor reviews diffs and callers, challenges unsupported claims and returns defects to the owner. No self-acceptance, weakened gates, speculative compatibility wrappers or private substitutes for shared contracts.
5. **Integration.** Integrate reviewed commits in dependency order on one branch. Update dependents to the accepted contracts promptly. For conflicts, have the responsible author reconcile the combined behavior. Verify the integrated revision, including interacting changes, before accepting a wave. Only the supervisor updates the roadmap handoff. Stop at the requested wave boundary.

## Engineering rules

- Keep the embedded engine synchronous, pure Rust and usable without a runtime. Preserve a wasm-compatible memory build. Keep client libraries and comparison engines out of production dependencies.
- Parse the supplied dialect directly with `sqlparser` and native extensions. Never translate SQL between dialects. Keep presentation and vendor policy in frontends and adapters. Shared operations have explicit, testable semantics.
- Use the ordered key codec for keys. Keep storage borrows scoped. Physical writes go through the commit coordinator. Never hold a redb write transaction across statements or an await.
- Change unshipped APIs in place and migrate every caller. Preserve durable formats or provide verified migration. Delete replaced paths. Keep campaign names, wrappers created only for compatibility and progress comments out of production code. Explain non-obvious ownership, failure and cost decisions where they matter.
- Inspect Git state first. Preserve unrelated work, lockfile pins and sibling changes. Stage explicit paths. Fix wire-library defects directly in `tnswire` under its designated owner. Keep other repositories untouched. Push only the repository and branch explicitly authorized by the user. No force pushes or publication. Use only owned disposable data, sockets, directories and reference instances. Never touch an existing container or assume it was created for this run.
- Compare against independent expectations. Preserve diagnostics, coverage and ledger provenance. A skip, unsupported client, failed build or unavailable server cannot count as a pass.

## Reuse before building

Before adding a parser, subsystem, custom algorithm or dependency, find the existing production implementation and its consumers. Reuse the standard library, workspace code or a maintained Rust crate where it meets the contract. Check the pinned version and available features. For a substantial custom implementation, identify a concrete missing behavior or measured constraint, the closest alternative and the smallest extension that closes the gap. Include the rationale in the review and keep enduring decisions beside the owning contract. No separate audit diary.

- Keep `sqlparser` as the SQL parser. Follow the [frontend boundary](ARCHITECTURE.md#parser-and-compiler-responsibilities). Prefer its dialects, tokenizer, spans, parser entry points, AST and visitors. First prove a gap with a minimal input before adding grammar. No second general SQL parser.
- Apply the same review to Unicode and collation, decimal arithmetic, dates and time zones, regex, JSON, serialization, caching, concurrency and tooling. Evaluate fidelity to the actual vendor behavior, malformed inputs, bounded resources, hot-path cost, license, maintenance, transitive code, minimum compiler, pure Rust and applicable wasm/runtime constraints. Verify feature closure per target.
- Keep database policy in the owning layer. A library can implement a primitive while TrixDB controls conversion, error phase, durability and compatibility. Prefer a small local operation to a heavy dependency when the additional abstraction adds no value. Never change persisted bytes or equality semantics silently.
- Review existing implementations as each owner touches them. Consolidate duplicates within the assigned scope. For larger changes belonging to another wave, record the concrete gap, owner and acceptance case in the corresponding specification. Keep unrelated rewrites out of the current wave.

## Verification cadence

The supervisor schedules **one Cargo command at a time per host** across all workers, worktrees and repositories. Prefer a shared integration checkout for builds. Workers submit narrow requests and continue independent source work. Batch related requests. Include Cargo invoked by checkers and scripts. Ordinary compiler parallelism and concurrent database workloads are fine. Reserve the host exclusively for benchmark timing. Run Cargo from the TrixDB root using `python -B review/roadmap/check.py <root|bench|wire> <seconds> <subcommand> ...`. The wrapper enforces a timeout, not mutual exclusion. Respect locked builds once the dependency graph is reconciled.

1. **Baseline.** Confirm the matching sibling first. When locks are stale, use the first two checks below without `--locked` once. Inspect both lockfile diffs. Fix related compiler errors as a batch before repeating a failed command. No routine clean builds or wholesale dependency upgrades.
2. **Implementation.** Write regressions alongside changes. Run the narrowest relevant test target once per coherent behavior change. Let the test build cover compilation. Use a targeted check for major interface moves or an uncertain integration boundary. No automatic commands after individual files or commits. Re-run a failure after a substantive fix. Prefer short reports over repeated full logs.
3. **Integration.** At the completed architecture boundary run workspace tests, graph checks, feature checks and strict lint. Run crash tests at persistence boundaries and measured release comparisons at performance decisions. Run live comparisons in batches on the affected profiles. Reserve full client, benchmark and portability matrices for qualification. Repeat affected gates after fixes.
4. **Endurance.** Follow the [final endurance checks](QUALIFICATION.md#final-endurance-checks) only after all other work and verification are complete. The one-hour stress pass must succeed before the 24-hour soak can start as the sole remaining check. No early or background runs, including while waiting on external blockers.
5. **Handoff.** Check the staged diff. Record only the current next action, revision, meaningful results and unresolved blockers in the roadmap. Update the applicable [capability evidence](QUALIFICATION.md#inventory-and-evidence) when results change. Keep raw evidence separately. Never create agent-specific handoffs or a second task list.

Example commands for distinct checkpoints, not a sequence to run on every change.

```sh
python -B review/roadmap/check.py root 1800 check --locked --workspace --all-targets --features trixdb-sql/test-support
python -B review/roadmap/check.py bench 1800 check --locked --all-targets
python -B review/roadmap/check.py root 900 test --locked -p trixdb --test g05_g16_validity
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --test integration
python -B review/roadmap/check.py root 1800 test --locked --workspace
python -B review/roadmap/check.py root 1800 clippy --locked --workspace --all-targets --all-features -- -D warnings
python -B review/roadmap/check.py root 900 check --locked -p trixdb --no-default-features --target wasm32-unknown-unknown
python -B review/roadmap/graph.py selftest
python -B review/roadmap/graph.py check
```

Adapt package and target names when ownership moves. See the [CI matrix](.github/workflows/architecture.yml) and [benchmark guide](bench/README.md). Keep network tests separate from live vendor comparisons. For network tests use `JAVA_HOME` or `PATH` for Java and `TRIXDB_OJDBC_JAR` for a local JDBC jar. The [comparison runner](QUALIFICATION.md#reproduction) requires an absolute `--ojdbc-jar` argument. Use explicitly disposable, isolated vendor fixtures with no access to user data.
