# Resume on the desktop

The `v2` branch contains the stopped agents' work. The historical pre-G03 checkpoint was `fc76c4bb5f1331d334c679f02fe6ee7efc0e4a17`. It includes the unfinished dialect changes, G01 isolation, G02 fixes, previously untracked modules and tests. No previous host's build cache, Claude history, temporary snapshot or Docker state is required.

## Preserve the existing sibling

For the current desktop, leave `../tnswire` on its existing reviewed branch `trixdb-v2` at `78f0860` or its intended successor. Preserve any untracked work. The corpus and root lockfile were committed at `1f7e57a`. Skip restoration when resuming there. The instructions below are only for an absent dependency on a new host.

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

On the desktop, inspect `git status --short --branch`. On a clean `v2` tracking `origin/v2`, use `git pull --ff-only origin v2`. Preserve divergent or local work. The current [source plan](THROUGH-G20.md) starts with the [production paths](results/INTEGRATION.md) at `1f7e57a`. Use the [live record](results/THROUGH-G20.md) for subsequent resumes.

## Copy this prompt after pulling

```text
/goal Finish TrixDB's production implementation through G20 and F1–F4 on v2 in one continuous assignment. Read AGENTS.md and review/architecture-v2/{THROUGH-G20.md,results/INTEGRATION.md,results/THROUGH-G20.md}, then the full applicable goal specs. Use the current plan over older handoffs. Inspect the actual checkout. Preserve local work and the tnswire sibling. Commit locally as you go. No push.

Start with the second execution of a prepared primary-key query. Replace per-call synthetic planning with reusable typed access and explicit execution state in the real production path. Never cache the first key. Trace fresh binds, overlapping cursors, selective decoding, invalidation and forced-generic parity. Then keep going through all 52 open items, including the six reopened claims. Do not stop between goals.

Prioritize correctness, performance, maintainability and extensibility over speed. Explain consequential tradeoffs. Keep proven algorithms, break APIs in place, migrate every caller and delete superseded paths. No compatibility layers, v2 product names, fake metadata, pass-through architecture or silent success. Review both success and failure paths. Write regression cases. Record the real caller, consumed result, retired path, deferred assertion and source commit for each completed item. Recheck the assembled product from public entry points.

Source only, even at the end. No Cargo of any kind, compiler tooling, builds, tests, linters, benchmarks, servers, Docker or audit scripts. Fix visible defects. Keep verification OPEN. Resume after compaction from the live record. Stop before G21. Report remaining risks and precise gaps honestly.
```
