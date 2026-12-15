# Opus assignment through G20

> Historical assignment completed at `f96a9e6`. The [current assignment](THROUGH-G20.md) replaces this workflow, including all delegation and verification requirements.

One continuous assignment on branch `v2`. Opus owns scheduling, architectural decisions, review, acceptance and communication. **Delegate all implementation, tests, command execution for builds, integration, documentation edits and commits to Sonnet subagents.** Opus may inspect files, Git history, diffs and the read-only progress audit. When a change is needed, give a Sonnet the finding and acceptance criteria, even for a small fix.

Read [the continuous assignment](THROUGH-G20.md), [the contract](CONTRACT.md), the [opening record](results/RECOVERY-G04.md) and the [remaining record](results/THROUGH-G20.md). The full G03–G20 specifications determine functionality. This file governs delegation, acceptance and continuation. Ignore the individual goal start prompts and earlier completion declarations. Stay within G20 inclusive. Keep the light verification schedule.

## Starting state

At `4562a06`, R1 is complete. **Do not revert anything again.** Retain useful work, including admission, cache invalidation, builder, cardinality helpers and the MySQL channel. The earlier reports are available via `git show 4562a06:review/architecture-v2/results/THROUGH-G20.md` and the corresponding opening record. Their run counts are historical. Reviewers may accept unchanged code after tracing it against the full specification. Reopened boxes do not require rewriting good code.

| Area | Findings to resolve or independently disprove |
|---|---|
| G03–G04 | Recheck admissions and their negative cases. The engine and facade still have separate bootstrap routines executing two committing statements. A mutex cannot make them crash-atomic. Give both callers one catalog transaction. Trace both authentication exchanges through session open, including stable identity, verifier changes, policy consistency, fixtures and ordinary restricted access. |
| G05 | Compare all cache users, pinned catalog validation, execution-time values and byte limits. A schema-switch fix and an existing cache constant do not establish those properties. |
| G06–G07 | Trace typed observations from real references through the runner and mismatch decisions. The comparator was only used in a unit test. The layer binary exercised two layers. Finish the runnable tools. Preserve `b773fc0` as a historical checkpoint. Pin the integrated tools and source inputs before substantive extraction for retrospective measurement. |
| G08–G17 | At the starting revision, the new IR was merely re-exported. The test in `g15_g17_integration.rs` constructed its own mutation counts. Replace that assertion with a real execution observation. Account for each old owner as catalog, rowstore, frontends, planner, executor and engine code moves. Inspect live calls, including generic and optimized paths. |
| G18–G19 | Check the actual transaction lifetime, transaction-control SQL, implicit commits, savepoints, typed bind retention and cursor byte bounds. The two-row cardinality helpers cover only part of G19. Keep a single public API. |
| G20 | The new MySQL queue counts batches. Prove byte limits, explicit EOF versus worker failure, generation cancellation and shutdown settlement on both protocols. Server compilation cannot prove a wire exchange. |

## Start dispatching immediately

1. Ask an independent read-only Sonnet to audit G03–G05 against current source. At the same time, ask another Sonnet to trace G06–G07 from CLI entry points and a third to map G08–G17 ownership and order the first real moves. Use fewer simultaneous agents if capacity requires. Give each a narrow output and a fixed base commit. Start the first writer as soon as its inputs are known.
2. Maintain a rolling queue. Assign one coherent change with explicit checkpoint IDs, input revision, allowed files or modules, excluded surfaces, contract, real consumer and expected observation. Split large checkpoints further. Parallelize independent research and review with implementation. Keep work moving when any task returns. A subagent's completion ends only its own assignment.
3. Prefer **one writer per checkout**. Readers inspect pinned commits using Git while a writer edits. If parallel writing is useful, isolate each writer on a local topic branch in its own worktree with the correct sibling path and a separate build directory. Never switch branches under another worker. Keep shared manifests, lockfiles, sibling changes and final conflict resolution under one designated Sonnet integrator. Serialize Cargo on a shared target. Use a single writer if worktree isolation is unavailable.
4. Give the resulting commit to a **different read-only Sonnet**. Require a per-ID verdict with file and symbol references, the old owner, an actual consumer and the strongest remaining counterexample. Opus inspects the diff and decides each ID. Reassign defects with precise reproduction or inspection instructions. Never let an implementer certify its own work.
5. A designated Sonnet integrates accepted work locally, resolves conflicts and updates the two records only for IDs explicitly approved by Opus. Review the integrated revision when conflicts, changed callers or later extractions invalidate earlier evidence. Use an independent reviewer for integration changes. Keep one short resume line with HEAD, active assignments, blockers and next dispatch. No push, publication, destructive Git operations or changes to existing containers.

### Scheduling dependencies

These are work groups within one run. Move on automatically and overlap independent work.

| Group | Suggested Sonnet assignments | Integration dependency |
|---|---|---|
| G03–G05 | Admission and nested execution, authentication and bootstrap, cache validity | Coordinate session ownership. Run focused round G05 after integration. |
| G06–G07 | Reference runner and typed comparison, measurement tools and real instrumentation | Can progress alongside the first group. Save the reproducible baseline before extraction. |
| G08–G11 | Graph checks and actual IR consumers, diagnostics, domains, catalog codecs and upgrades | Agree on stable IDs and domain semantics first. Check storage and catalog ownership together. |
| G12–G14 | Session state, definition rights and persistence, Oracle and MySQL frontends | Agree on a shared compiler boundary before splitting vendor writers. Confirm both consume shared domains. |
| G15–G17 | Bound operators, lowering and specialization, rowstore and mutation execution | Migrate real operator families incrementally. Preserve optimized algorithms. Run focused round G17 through production callers. |
| G18–G20 | Facade and transaction guards, typed binds and cursor ownership, each protocol and worker settlement | Freeze shared descriptor, fetch and cancellation contracts first. Run focused round G20 on the assembled facade and both sockets. |

## Resuming work

On resumption check the actual branch tip and uncommitted work before assigning a writer. Compare the resume line against Git. Recontact existing agents when available, then replace only missing workers. Ask a Sonnet recorder to keep a short table of assignment ID, owned files, base, state, candidate SHA and review verdict in the remaining record. Close stale assignments after inspecting their commits. Never assume a worker has stopped editing simply because its response timed out.

## Dispatch templates

Give each worker the relevant scope and current commit. Avoid sending the entire project to one worker.

```text
Sonnet implementer. Base <sha>. Own <IDs and files>. Read AGENTS.md, CONTRACT.md,
the named specifications and THROUGH-G20.md. Exclude <other owners>.
Trace <real caller> into <old owner>. Implement <behavior and invariants>,
migrate consumers and account for the old path. Preserve <specific properties>.
Provide <discriminating observation>. No broad builds. Run only <assigned checks>.
Commit locally, no push. Return SHA, diff summary, entry → symbols → effect,
retired code, observations with actual run status, gaps and integration risks.
Do not edit the work records or approve your own tasks.
```

```text
Sonnet reviewer. Read-only. Compare <base>..<candidate> against <IDs and specs>.
Start at a real consumer and follow the production path. Find the old owner.
Look for an unchanged bypass, lost behavior, fake counters, swallowed errors,
unused implementations and tests that would pass without the change.
For each ID return ACCEPT or REWORK, concrete symbols and evidence, and the
smallest correction needed. Distinguish source inspection from executed checks.
No edits, builds or commits. Do not rely on the author's summary.
```

## Acceptance and exit

The Sonnet recorder appends these four consecutive indented lines immediately after each accepted checkbox. Use concrete details. Keep identifiers stable. The reviewer label identifies the independent review assignment. Use the reviewed source SHA, never a future documentation commit.

```text
  - Path <entry point, actual files and symbols, changed behavior>
  - Previous <old owner removed, moved or explicitly retained and why>
  - Witness <specific observation or assertion, run ID or DEFERRED plus exact check>
  - Review <source SHA> <independent reviewer label and Opus decision>
```

For the three required rounds, replace each pending run line with `- Run G05 PASS <source SHA> <observations and check IDs>` using the appropriate goal number. Add the exact commands, counts, outcomes and failures below it. Record missing behavior as open work. Only broad verification can wait for stabilization. Do not use a pending run, zero selected tests or a compile-only result as a passing behavior check.

Opus runs this documentation-only check from the repository root at startup, after integration, on resume and before accepting completion.

```sh
python -B review/architecture-v2/audit_progress.py
```

Exit 1 means dispatch more work. Exit 2 means the records need repair. Exit 0 means the required entries are present. **The script cannot judge truth or terminate the agent.** Opus must still inspect the integrated source and independent findings. Never weaken the audit, delete IDs or narrow requirements to make it pass.

Before final acceptance, commission fresh read-only Sonnet reviews of the integrated product for F1–F4. Review all four personally. Reopen stale claims, delegate repairs and repeat affected reviews. Require all 70 items accounted for, the three scoped rounds evidenced, integrated commits on local `v2`, no unexplained changes and no unresolved implementation defects in scope. A gap in implementation goes back to the queue. Never report completion because the last available worker stopped.

If a real environment limitation prevents further work, finish independent tasks and leave a precise continuation record. Report incomplete status, current revision, open IDs, blocker and next assignment. Do not silently substitute another model. Context compaction, an agent timeout or a failed test alone is a reason to resume or reassign.
