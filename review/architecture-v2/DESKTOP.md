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

Keep all changes at `6e61bfe`. Use the [Grok integration plan](THROUGH-G20.md), [source traces](results/INTEGRATION.md) and [live work record](results/THROUGH-G20.md). Reopen claims, preserve code and continue through G20. No Cargo or runtime checks.

## Copy this prompt after pulling

```text
/goal Finish TrixDB's production integration through G20 inclusive on branch v2. Start from 6e61bfe or its descendants. Read AGENTS.md, review/architecture-v2/THROUGH-G20.md and results/INTEGRATION.md under that directory. Follow the current plan over all earlier prompts. Work directly in the checkout, commit locally and continue across goals without pausing. Preserve existing code, untracked work and the local tnswire branch. No push.

The previous agent achieved 70/70 on a textual checker while public queries still bypassed its new planner and executor. Keep useful work. Independently assess the 52 reopened claims against the full goal specs. Credit working code in place. Never treat the checker, a manifest edge, a re-export or a function with no real caller as proof.

Start by tracing Database::session_with -> Session::prepare -> execute_prepared_inner -> actual cursor and storage read. Make the first implementation commit migrate a real prepared primary-key read and its production consumer. Preserve optimized and generic strategies. Do not redirect all SQL to the incomplete parallel interpreter. Move the mature algorithms, integrate callers and retire duplicate owners. Continue through writes, session state, catalog and language boundaries, facade, both wire protocols, tooling and F1–F4. Fix the unsafe upgrade and false durability receipt.

Zero Cargo commands including metadata, tree and wrappers. No compilers, tests, linters, benchmarks, Docker or verification runs, even at the end. Build breakage is acceptable. Missing implementation stays in scope. Use Git and source inspection. Record real callers, consumed results, retired paths and deferred assertions as you work. Resume from the earliest open dependency after compaction. Stop before G21. Report source-only progress honestly and never claim completion with open implementation gaps.
```
