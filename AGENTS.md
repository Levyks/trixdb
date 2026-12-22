# Working on TrixDB

Read [the current campaign](ROADMAP.md#current-position), the relevant specifications and the production callers. The user sets scope. Work through the requested campaign without pausing at internal milestones. Keep one short current position in ROADMAP.md. Replace obsolete status instead of appending agent diaries.

## Implementation approach

- Design the final ownership and data flow first. Make broad coherent changes across producers and consumers. Remove obsolete paths in the same pass. Prefer straightforward production code over layers of forwarding traits or a shortcut chosen for convenience.
- Break unshipped APIs where this improves the design. Write discriminating regressions alongside implementation. Do not spend time repairing code scheduled for deletion. Commit coherent checkpoints locally, including unfinished ones when interrupted. State clearly what is unverified.
- Parallelism is optional. If delegating, use independent scopes and isolated checkouts. Integrate before verification. Never use Astra for subagents. No external issues, messages, pushes or publication without explicit authorization.

## Engineering rules

- Keep the embedded engine synchronous, pure Rust and usable without a runtime. Preserve a wasm-compatible memory build. Keep client libraries and comparison engines out of production dependencies.
- Parse the supplied dialect directly with `trixdb-syntax`. Never translate SQL between dialects. Keep presentation and vendor policy in frontends and adapters. Shared operations have explicit, testable semantics.
- Use the ordered key codec for keys. Keep storage borrows scoped. Physical writes go through the commit coordinator. Never hold a redb write transaction across statements or an await.
- Change unshipped APIs in place and migrate every caller. Preserve durable formats or provide verified migration. Delete replaced paths. Keep campaign names, wrappers created only for compatibility and progress comments out of production code. Explain non-obvious ownership, failure and cost decisions where they matter.
- Inspect Git state first. Preserve unrelated work, lockfile pins and sibling changes. Stage explicit paths. Fix wire-library defects directly in `tnswire` under its designated owner. Keep other repositories untouched. Push only the repository and branch explicitly authorized by the user. No force pushes or publication. Use only owned disposable data, sockets, directories and reference instances. Never touch an existing container or assume it was created for this run.
- Compare against independent expectations. Preserve diagnostics, coverage and ledger provenance. A skip, unsupported client, failed build or unavailable server cannot count as a pass.

## Reuse before building

Before adding a parser, subsystem, custom algorithm or dependency, find the existing production implementation and its consumers. Reuse the standard library, workspace code or a maintained Rust crate where it meets the contract. Check the pinned version and available features. For a substantial custom implementation, identify a concrete missing behavior or measured constraint, the closest alternative and the smallest extension that closes the gap. Include the rationale in the review and keep enduring decisions beside the owning contract. No separate audit diary.

- [`trixdb-syntax`](crates/trixdb-syntax/src/lib.rs) is the only SQL lexer, parser and tree. Follow the [frontend boundary](ARCHITECTURE.md#parser-and-compiler-responsibilities). Extend its grammar where the construct is SQL. A grammar one vendor owns lives in its frontend and reads the same `Parser`. Never scan statement text with a second lexer or rewrite it before parsing. Every grammar change comes with the nearest valid and invalid input.
- Apply the same review to Unicode and collation, decimal arithmetic, dates and time zones, regex, JSON, serialization, caching, concurrency and tooling. Evaluate fidelity to the actual vendor behavior, malformed inputs, bounded resources, hot-path cost, license, maintenance, transitive code, minimum compiler, pure Rust and applicable wasm/runtime constraints. Verify feature closure per target.
- Keep database policy in the owning layer. A library can implement a primitive while TrixDB controls conversion, error phase, durability and compatibility. Prefer a small local operation to a heavy dependency when the additional abstraction adds no value. Never change persisted bytes or equality semantics silently.
- Review existing implementations as each owner touches them. Consolidate duplicates within the assigned scope. For larger changes belonging to another campaign, record the concrete gap, owner and acceptance case in the corresponding specification. Keep unrelated rewrites out of the current campaign.

## Verification cadence

Campaign 1 uses a broad source pass followed by one convergence window. An occasional targeted check is appropriate for consequential Rust ownership or interface uncertainty. No automatic build, test, lint, graph check or status commit per edit, command family or merge. Group related errors before rerunning. Keep iterating at convergence until verified or concretely blocked.

Campaign 2 uses reference-driven batches. Campaign 3 requires repeated implementation, correctness, measurement and profiling loops on a quiet host. Campaign 4 uses the full release matrix and the endurance order in ROADMAP.md.

Use one Cargo queue per host including native packaging. Run direct Cargo commands through `python -B review/roadmap/check.py <root|bench|wire> <seconds> <subcommand> ...`. Use the [pinned sibling](ROADMAP.md#wire-dependency). Reconcile stale locks deliberately and inspect changes. Avoid clean rebuilds. The workspace excludes the FFI manifest and migration tooling, so verify those explicitly. Use JDK 21 and rebuild native artifacts before Java acceptance.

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
