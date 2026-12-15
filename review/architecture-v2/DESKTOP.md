# Resume on the desktop

The `v2` branch contains the stopped agents' work. The historical pre-G03 checkpoint was `fc76c4bb5f1331d334c679f02fe6ee7efc0e4a17`. It includes the unfinished dialect changes, G01 isolation, G02 fixes, previously untracked modules and tests. No previous host's build cache, Claude history, temporary snapshot or Docker state is required.

## Preserve the existing sibling

For the current desktop, leave `../tnswire` on its existing reviewed branch `trixdb-v2` at `78f0860` or its intended successor. Leave the three untracked items alone. Skip restoration when resuming there. The instructions below are only for an absent dependency on a new host.

Start at the TrixDB root on `v2`. Cargo resolves `../tnswire` by path even for a focused build. The separate repository is unchanged on its remote. This branch carries the [full sibling patch](results/artifacts/tnswire-v2.patch), the complete `git diff ff00f84 78f0860` that includes the long-heading change and the login-proof work. The earlier [long-heading-only patch](results/artifacts/tnswire-wire.patch) is kept as history. Use two sibling directories. Inspect an existing checkout before any changes.

```sh
git status --short --branch
git -C ../tnswire status --short --branch
git -C ../tnswire rev-parse HEAD
git -C ../tnswire hash-object src/wire.rs
```

If the directory is absent, clone it and select the recorded base in that **new clone only**.

```sh
git clone https://github.com/Levyks/tnswire.git ../tnswire
git -C ../tnswire switch --detach ff00f84be2293180e7d64221c33e1c6e9cc3b000
```

At that base the long-heading-only history is: patched `src/wire.rs` blob `245bb4126d33d745f6bf38096849e1e89c582c36` (original `dfee14b877efc19c9a9f36e32ab412ebed471bf4`). The current sibling state is the local branch `trixdb-v2` at `78f0860`, which contains that change (commit `d6d8895`). If `git -C ../tnswire rev-parse --short=7 HEAD` already prints `78f0860` skip application. If the checkout is clean at `ff00f84`, create the branch from a sibling that has the commit, or apply the full patch from TrixDB. The commands assume the folder is called `trixdb`. Adjust the path for another folder name.

```sh
git -C ../tnswire apply --check ../trixdb/review/architecture-v2/results/artifacts/tnswire-v2.patch
git -C ../tnswire apply ../trixdb/review/architecture-v2/results/artifacts/tnswire-v2.patch
```

Check the exit code after each command. If the existing sibling has unrelated changes or a different revision, preserve it. If the only difference is `src/wire.rs` with blob `245bb4126d33d745f6bf38096849e1e89c582c36`, it equals commit `d6d8895` and may be restored before switching to `trixdb-v2`. Otherwise use a fresh pair of sibling checkouts elsewhere and apply the patch there. No reset, overwrite, dependency repinning or sibling push. This local patch is intentional.

## Resume point

The [current assignment](THROUGH-G20.md) starts at G05 with the [handoff and checklist](results/THROUGH-G20.md). Keep the completed recovery, accepted work and current architecture decisions. Do not run Cargo in this pass.

## Copy this prompt after pulling

```text
/goal Implement the remaining TrixDB architecture work on v2 through G20 inclusive, directly in this checkout. Read AGENTS.md and review/architecture-v2/THROUGH-G20.md first. That file controls this run. Resume from f96a9e6 or its descendants. Preserve all 18 accepted items, existing commits, untracked work and the local tnswire branch. No repeated recovery. Work autonomously until all 52 remaining source items are addressed.

Zero Cargo commands, including metadata, tree and wrappers. No builds, tests, lint, formatting tools, benchmarks, Docker, graph checker or compiler-driven diagnostics, even at the end. I accept a broken build. Defer compilation repair and all execution to a separate stabilization run. Implement the actual functionality now.

Start with G05 in session/prepared.rs::simple_plan_cached and the validity checks in session/execute.rs. Use the extraction map and the ordered plan. Read the full relevant goal as you reach it. Move the real code, migrate production consumers and remove superseded owners. Preserve existing fast paths. One public API. No parallel v2 layer, re-export-only extractions, invented results or self-fulfilling tests.

Commit coherent source slices locally. For each checkpoint, trace the integrated path from its entry point, then record Path, Previous, Witness and Review in the specified SOURCE format. Leave partial items open and keep implementing. Maintain a precise resume line across compaction.

Run python -B review/architecture-v2/source_progress.py at startup, between major moves and at the end. It uses no Cargo. Open items or missing production paths mean continue. Never weaken the audit or count unimplemented functionality as deferred verification. Complete F1–F4 by inspecting the assembled source. Report actual progress, unresolved risks and deferred checks honestly. No push. Stop before G21.
```
