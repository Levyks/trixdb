# Working on TrixDB

[ROADMAP.md](ROADMAP.md) owns execution order and the one current handoff. [README.md](README.md) describes the product. Read the current code and the applicable linked specifications before editing. Use one agent in one checkout. No delegation, parallel implementation branches or concurrent build jobs. Ordinary compiler parallelism and concurrency inside database workloads are fine.

## Engineering rules

- Keep the embedded engine synchronous, pure Rust and usable without a runtime. Preserve a wasm-compatible memory build. Keep client libraries and comparison engines out of production dependencies.
- Parse the supplied dialect directly with `sqlparser` and native extensions. Never translate SQL between dialects. Keep presentation and vendor policy in frontends and adapters. Shared operations have explicit, testable semantics.
- Use the ordered key codec for keys. Keep storage borrows scoped. Physical writes go through the commit coordinator. Never hold a redb write transaction across statements or an await.
- Change unshipped APIs in place and migrate every caller. Preserve durable formats or provide verified migration. Delete replaced paths. Keep campaign names, wrappers created only for compatibility and progress comments out of production code. Explain non-obvious ownership, failure and cost decisions where they matter.
- Inspect Git state first. Preserve unrelated work, lockfile pins and sibling changes. Commit coherent changes locally. No blanket staging, pushes, publication or edits to unrelated repositories. Use only owned disposable data, sockets, directories and reference instances. Never touch an existing container or assume it was created for this run.
- Compare against independent expectations. Preserve diagnostics, coverage and ledger provenance. A skip, unsupported client, failed build or unavailable server cannot count as a pass.

## Verification cadence

Run one Cargo command at a time from the repository root using `python -B review/roadmap/check.py <root|bench|wire> <seconds> <subcommand> ...`. The wrapper terminates the process tree on timeout. Respect a clean locked build once the dependency graph is reconciled.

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
