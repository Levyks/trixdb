# Resume on the desktop

The `v2` branch contains the stopped agents' work. The source checkpoint is `fc76c4bb5f1331d334c679f02fe6ee7efc0e4a17`. It includes the unfinished dialect changes, G01 isolation, G02 fixes, previously untracked modules and tests. No previous host's build cache, Claude history, temporary snapshot or Docker state is required.

## Restore the sibling once

Start at the TrixDB root on `v2`. Cargo resolves `../tnswire` by path even for a focused build. The separate repository is unchanged on its remote. This branch carries the [exact long-heading patch](results/artifacts/tnswire-wire.patch). Use two sibling directories. Inspect an existing checkout before any changes.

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

At that base an already patched `src/wire.rs` has Git blob `245bb4126d33d745f6bf38096849e1e89c582c36`. Skip application if it matches. On a clean matching base with original blob `dfee14b877efc19c9a9f36e32ab412ebed471bf4`, run from TrixDB. The commands assume the folder is called `trixdb`. Adjust the path to the patch relative to `../tnswire` for another folder name.

```sh
git -C ../tnswire apply --check ../trixdb/review/architecture-v2/results/artifacts/tnswire-wire.patch
git -C ../tnswire apply ../trixdb/review/architecture-v2/results/artifacts/tnswire-wire.patch
git -C ../tnswire hash-object src/wire.rs
```

Check the exit code after each command. Require the patched blob above. If the existing sibling has unrelated changes or a different revision, preserve it. Use a fresh pair of sibling checkouts elsewhere and apply the patch there. No reset, overwrite, dependency repinning or sibling push. This local patch is intentional.

## Resume point

- **G01 closed.** Managed MariaDB and MySQL runs already exercised isolation. Do not recreate snapshots or rerun reference setup for this handoff.
- **G02 checkpoint.** The [original report](results/G02.md) predates its final cancellation and namespace work. Latest default workspace run reported 1,058 passed, 0 failed and 1 ignored. Workspace Clippy finished clean. The last all-features log ends during execution. The previous all-features result covered an earlier tree. Repository-wide formatting drift is known. Keep it separate.
- **First task.** Use one focused test binary to cover the changed cancellation and namespace behavior. Confirm the tests exercise the intended branches. Run a targeted difftest check only if its previously recorded evidence is missing or code changes.

```sh
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support --test integration -- cancel_budget:: ddl_cancellation:: ddl_exit_matrix:: statement_undo:: g02_namespace::
```

The new poll hooks require `test-support`. Inspect ordinary package builds for unguarded calls to those test-only APIs. The workspace can hide this through feature unification. When needed use `python -B review/roadmap/check.py root 900 check --locked -p trixdb-sql --tests` once to check normal test compilation. Place test-support cases in the correct test target or gate just the test-specific hooks and retain equivalent coverage. Never enable the hooks in production to solve a test build.

Finish any demonstrated G02 gaps, append a short result and start [G03](G03.md). The active [verification policy](VERIFY.md) defers the interrupted all-features rerun to the first campaign boundary. No full sweep before G03.

## Copy this prompt after pulling

```text
/goal On trixdb branch v2, follow review/architecture-v2/DESKTOP.md. Read AGENTS.md, CONTRACT.md, VERIFY.md and the G02 result. Restore the pinned sibling safely if needed. Close only remaining G02 gaps with focused tests, then fully implement G03.md including admission for optimized batches, read-only restrictions, nested work and MySQL commands. Follow the fast verification policy. Use check.py, batch related edits, keep behavioral regressions and record concise evidence. Do not repeat G01, run full qualification or modify existing containers. Stop after G03 with the handoff for G04. No push.
```
