# Resume on the desktop

The `v2` branch contains the stopped agents' work. The historical pre-G03 checkpoint was `fc76c4bb5f1331d334c679f02fe6ee7efc0e4a17`. It includes the unfinished dialect changes, G01 isolation, G02 fixes, previously untracked modules and tests. No previous host's build cache, Claude history, temporary snapshot or Docker state is required.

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

G01, G02 and recovery R1 are closed. Start with [the supervisor guide](SUPERVISOR.md). Only the Sonnet integrator changes checkout or dependency state. Do not overwrite a newer reviewed sibling revision with the historical patch.

## Copy this prompt after pulling

```text
/goal Opus, supervise TrixDB on local branch v2 through G20 inclusive in one continuous run. Read AGENTS.md, review/architecture-v2/SUPERVISOR.md, THROUGH-G20.md and both linked work records. Follow the supervisor guide for roles and acceptance. R1 is complete. Keep the work at 4562a06 and repair it in place. Never repeat the revert.

You are the orchestrator and final reviewer. Spawn actual Sonnet subagents for all implementation, builds, testing, integration, conflict resolution, documentation and commits. Do not edit files or implement fixes yourself. You may inspect source and diffs, run the read-only progress audit, decide architecture, assign work and review results. If Sonnet delegation is unavailable, report that blocker.

Start by dispatching the independent audits in SUPERVISOR.md. Keep a rolling queue of scoped Sonnet assignments. Parallelize independent work safely. Give each candidate to a different read-only Sonnet reviewer, inspect it yourself, and send deficiencies back for repair. Only a designated Sonnet recorder marks IDs you approve. Resume from the records after compaction. No approval pauses between goals.

Preserve the existing engine and fast paths. Require actual production callers, retirement of superseded owners and meaningful evidence. Keep the three focused verification rounds light. Only broad qualification may be deferred. No parallel v2 API. No push.

Run python -B review/architecture-v2/audit_progress.py at startup, on resume and before completion. Open items mean dispatch more work. Require all 70 items, three evidenced rounds and independent F1–F4 reviews of the integrated tree. A passing audit alone is insufficient. Stop before G21. If genuinely blocked after exhausting independent work, report INCOMPLETE with exact open IDs and next assignments.
```
