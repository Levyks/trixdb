# One continuous implementation run through G20

For Opus-led work, [SUPERVISOR.md](SUPERVISOR.md) controls roles, dispatch, evidence and final acceptance. This document defines engineering scope and verification timing. Resume on `v2` after R1, keep G01 and G02 closed, and finish [G20](G20.md) including both servers. Read AGENTS.md, [CONTRACT](CONTRACT.md) and the [work record](results/THROUGH-G20.md). Read each specification in full as it becomes relevant.

**One assignment authorizes the whole range.** Ignore individual start prompts, stop points, requirements for separate authorization between goals and intermediate qualification schedules. This document controls timing and reporting through G20. Keep every substantive implementation requirement, including tooling, failure paths, fixtures and test hooks. Continue after each commit and each review. Do not start G21, push, publish or touch existing containers.

## Establish the actual starting point

Inspect status, history and dependencies on the desktop. Follow [desktop setup](DESKTOP.md) if the sibling needs restoration. R1 is already complete. Do not repeat the [historical recovery](RECOVERY.md). Preserve unrelated work and completed recovery. Keep the production admissions work and repair the partial authentication changes. Use the [opening checklist](results/RECOVERY-G04.md) for those details and then proceed directly to G05.

## Work by following real calls

1. **Find the owner.** Start with a public call, wire request, runner command or benchmark. Trace the current path into the implementation and identify the state, algorithms and guarantees to preserve. Check concrete types and method signatures in the repository before writing replacements.
2. **Move the behavior.** Reuse the existing implementation where it already works. Move the responsibility, migrate the callers and delete the redundant owner. Preserve the optimized and generic execution paths where they serve different physical strategies. Both must share the same semantics. Keep a single public API. No versioned namespaces, public compatibility layer or alternate miniature engine.
3. **Inspect the result from the outside.** Trace an ordinary call again without starting at the new helper. Inspect feature gates, dependency edges and the diff against the starting revision. Identify what would break if the new code disappeared. If the same behavior would still run through the original path, the migration is incomplete. For tooling, trace the command through actual observations to serialized output.
4. **Prove the key claim.** Identify a discriminating witness such as a counter, storage read, wire packet, persisted record, state transition or negative fixture. Prefer existing coverage. Write compact tests for new invariants or risky changes. Cite the real test name and assertion even when execution is deferred. Source inspection can establish wiring. Only a run establishes runtime behavior.
5. **Record and continue.** Send findings to the supervisor. Only the designated recorder updates accepted checkboxes. Commit coherent slices locally. Do not create a separate report for every edit. Keep a short next action in the work record and continue without asking between goals. After context compaction read that record and resume the earliest open dependency.

Unimplemented operators must never silently succeed with empty rows, NULL, a no-op or a fabricated receipt. A temporary explicit unsupported error is an open implementation gap. Never remove existing capabilities to simplify extraction. Keep internal forwarding only while real callers still need it and record its removal point. Never keep two production implementations for compatibility.

## Lightweight verification budget

The default is three focused rounds across the entire run. Each should exercise a small number of relevant targets. Batch related changes first. Use `python -B review/roadmap/check.py` for every Cargo command. Adapt package names, features and filters to the actual tree. A targeted test also compiles its target. Avoid a separate check/build/test cycle, full integration runs when a filter suffices and repeated successful commands. Use cheap source inspection continuously.

| When | Minimum useful observation |
|---|---|
| After G05 | Run selected admission, identity and cache cases together. Include an optimized denial with no effects and a schema or session change on reused text. Carry actual network checks into the last round. |
| After G17 | Exercise production execution through the real caller. Include a stored cross-dialect definition after reopen, indexed versus forced generic execution with a path witness, and a late mutation error with row and index rollback. Combine cases in one focused target where practical. |
| After G20 | Exercise the new facade and a real bounded fetch on each protocol using local self-owned fixtures. Include allowed and refused access, cancellation or disconnect, worker settlement and independent MySQL status flags. Use the smallest relevant client binaries. |

Example starting command for the first round, once the relevant modules exist:

```sh
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support --test integration -- g03_admission:: g04_auth:: g05_validity::
```

Check each filter actually selected its intended cases. At G08 and after the last extraction, inspect the normal dependency edges from the facade and both servers. Watchdog-wrapped metadata or tree queries are inexpensive. Trace actual imports and calls as well. Run an extra narrowly scoped compile or test if it resolves a consequential uncertainty. Avoid turning the budget into a debugging loop. Repair discovered defects in batches and repeat affected checks. If an external blocker remains, record the exact failure and keep working on independent code. Revisit open implementation gaps before finishing.

Defer workspace sweeps, Clippy, formatting sweeps, broad feature/wasm builds, Docker reference matrices, full drivers and benchmark campaigns to consolidation after G20. Do not run them as part of this assignment. Implement G06 and G07 as runnable tools, including result checks, workload execution and instrumentation. Preserve a pre-G08 source commit, sibling state, commands, settings and seeds for a later same-host baseline. Never invent measurements or vendor outcomes.

## Final review before handing off

Reinspect the assembled tree against the recovered base. Follow one embedded prepared read, a constrained mutation, a stored definition and one request per protocol. Revisit earlier checklist entries whose paths changed. Check root and nested manifests, real user-visible exports and removal of superseded owners. Look for unused subsystems, silent fallbacks, lost fast paths, unbounded buffering and untracked workers. Repair what you find.

Report implementation progress and executed checks separately. The [main queue](README.md) uses the full [evidence standard](EVIDENCE.md). Keep its unchecked goals open where verification is deferred. The work record tracks source completion independently. End with remaining implementation gaps, exact deferred checks, pre-G08 revision and the next stabilization action. Stopping after G20 does not certify the branch.
