# Gemini source implementation through G20

One continuous run on `v2`. The handoff is `f96a9e6`. Work directly in the existing desktop checkout. Implement, integrate, inspect, commit and continue. The earlier supervisor workflow is retired. No review agents, dispatch log, authorization pauses or per-goal stopping prompts. The lettered goal files specify functionality. This document controls sequencing, verification and completion for this pass.

## Zero builds until a separate stabilization assignment

**Do not invoke Cargo in any form**, including metadata, tree, check, build, test, bench, fmt, Clippy, wrappers, scripts or editor actions that launch it. Do not run rustc, rustfmt, rust-analyzer, CI, test binaries, drivers, the graph checker, Docker, benchmarks or reference servers. No build tuning, target cleanup or waiting for diagnostics. Do not change global settings. No compiler run at the end of this assignment either.

Use Git, file inspection, searches and mechanical source transformations. Edit manifests and imports by hand or script. Let stabilization regenerate lockfiles. Preserve test intent, migrate affected callers and write discriminating regression cases alongside risky changes. Leave them unexecuted. A broken intermediate tree or an unconfirmed type signature may wait. A missing algorithm, unmigrated caller, pretend outcome or unchanged production path is implementation work now.

## Resume once

1. Read [the current record](results/THROUGH-G20.md) through the resume section and [the contract](CONTRACT.md). Check `git status --short --branch` and recent history. Preserve untracked files, local branches and existing work. R1 is complete. No resets, repeated reverts or pushes. Keep `../tnswire` at the desktop's reviewed `trixdb-v2` work (base `78f0860`) or its intended successor. Never apply the old patch over it. If the sibling needs changes, commit separately and record the exact revision and portable diff in the handoff.
2. Read decisions D1–D12 and section 1.6 of [the extraction map](results/EXTRACTION-MAP.md). D6 and D9 were supervisor operations and are suspended. Recheck all old file names against the actual source. Retain D1–D5, D7–D8 and D10–D12 as design inputs. Read each relevant goal before its changes.
3. Run `python -B review/architecture-v2/source_progress.py` from the root using Python 3.11+. This reads Git and Markdown only. Initial state is 18/70. Preserve R1, G03, G04, G06, G08.A and G09. Begin at the first incomplete dependency. Revisit accepted functionality only if a later move breaks it.
4. Start editing. Keep one short resume line updated with the last source commit, next specific call site and outstanding dependencies. Commit coherent source slices locally, then record their hashes in a documentation commit. Continue across compaction. No repeated inventories.

## Implementation order

Cross-goal work is expected. Keep a checkpoint open while its consumer is waiting on a later move. Continue into that dependency and return to close the earlier item. No progress credit for a declaration alone.

| Work | Production change required |
|---|---|
| 1. [G05](G05.md) and T9 preparation | Start with `session/prepared.rs::simple_plan_cached`, `session/execute.rs`, `prepared.rs::ContextFingerprint` and `dialect/mod.rs::DialectFingerprint`. Follow exact text, normalized text, prepared handles, generic, optimized and batch execution. Unify settings and validation against the execution's pinned catalog. Handle schema, NLS, engine/fork identity, rebind, revoke and restart before effects. Cap all relevant caches. Implement the single D10 frame. Finish moving its types after T3. |
| 2. [G07](G07.md) | Finish the actual benchmark harness and overlay fixes listed in the resume record, including source identity, backend selection, timed boundaries, grid dimensions, allocator scopes and comparison guards. Inspect which fixes already landed. Preserve `b773fc0` plus the build-only overlay and the current harness revision. Leave numerical baseline, timing and experimental conclusions open. No new baseline invented from the current engine. |
| 3. [G08](G08.md), [G10](G10.md), [G11](G11.md) | T1, T2, T4 and T7 landed in whole or part. Do T3 before moving the full expression family. Split principal records from authorization, move scope shapes to IR, isolate definition settings and statistics. T5 moves the real catalog, codec and ownership. Implement inspection, copy-based migration and stable tags. T8 connects checked domains to coercion, comparison, hash, uniqueness and ordered keys on both language paths. Update the graph rules for actual moves. Never expand exceptions, reset graph epochs or claim a checker result to hide incomplete migration. |
| 4. T9–T10 and [G15](G15.md) | Move bound expressions, resolved properties, aggregates and windows into IR. Replace argument threading and literal substitution with one borrowed evaluation context. Follow every eval caller, including functions and DML. Separate storage scan primitives from execution. Move encode, mutation, constraints, index maintenance and partition operations into the real rowstore. Trace `find_or_create_partition` under repeated writes in one transaction. Preserve visibility, uniqueness and undo. Record performance questions for later measurement. |
| 5. [G14](G14.md), G15, [G16](G16.md) | T6 and T11–T13. Resolve dependency cycles using typed ports. Move both language compilers, procedural binding, vendor diagnostics and virtual relations. Remove parser nodes from logical and access plans. Replace AST subquery replanning with compiled subplans and independent invocation frames. Move planning and actual operators into their packages. Preserve existing index, covering, join, window and streaming strategies, plus generic execution. Retire template instantiation and old owners once callers move. |
| 6. [G12](G12.md), [G13](G13.md), [G17](G17.md) | Start the session and definition contracts earlier if needed. T14 must own production sessions, state transitions, settlement, pooling, stored rights and nested frames. Connect text, prepared, batch, MERGE, INSERT ALL, views, cascades and triggers to shared candidate selection and effects. Cover restart, locks, counters and statement undo. Remove stale integration edges when their last caller moves. |
| 7. [G18](G18.md), [G19](G19.md) | Migrate the actual facade, in-tree users, examples, protocol adapters and tools. One API with real transaction and savepoint ownership, typed binds, rows, descriptors and bounded cursors. Investigate transaction-control SQL and implicit-commit DDL inside guards. Never claim rollback after a committed scope. Keep the six approved diagnostic exports. Remove the internal dialect exports. |
| 8. [G20](G20.md) | Follow real text and prepared requests on both MySQL and TNS, including both TNS runtime adapters. Bound bytes, rows, queues and workers. Require explicit terminal success. Sender loss or a panicking worker cannot end a truncated result successfully. Propagate cancellation, track actual settlement and report shutdown accurately. Retain independent transaction and autocommit flags. |
| 9. F1–F4 | Trace the final embedded read and constrained write, stored definition under a different caller, and both sockets. Check the full production graph, real call sites and retired paths. Fix holes, update stale source references, repeat the source audit. Stop before G21. |

## Source evidence and stopping rule

Use the [live record](results/THROUGH-G20.md). Each remaining checkbox requires the entire implementation for its letter. Keep the existing 70 IDs, task descriptions, approved evidence, old observations and three OPEN run lines. Write task-specific Path, Previous and Witness lines for each letter. The audit flags duplicate wording. Do not replace an open task with a smaller one. Use four adjacent indented lines under every newly checked box.

```text
  - Path Real entry point -> file and symbol -> changed behavior and invariant
  - Previous Original owner, what was moved or deleted, and why remaining paths exist
  - Witness Specific source observation and exact future assertion. Execution deferred.
  - Review <integrated-source-commit> SOURCE <current-repo-relative-rust-path> <symbol>
```

Use a 7–40 character source commit hash, a changed Rust file under `crates/<package>/src/` or `bench/src/` and a current Rust identifier. No backticks or punctuation around those three fields. The named file must have changed by that commit relative to `f96a9e6`. Cite a representative integrated consumer for cross-cutting work. Earlier source references that move must be updated. SOURCE means self-inspected, never independently verified. Never claim a run, measurement or review that did not happen.

At each major move inspect `git diff --stat f96a9e6..HEAD`, search for the old owner and follow calls from outside the new code. A re-export, a new manifest edge or a test constructing its own expected counter cannot establish integration. No public versioned layer, unused engines, silent NULL or empty-result fallbacks, guessed metadata, fake durability, lost fast paths or broad suppressions.

The source audit reads working records and committed code. Exit 1 means more work or outstanding structural gaps. Exit 2 indicates inconsistent evidence or an audit failure. Exit 0 only screens documentation, changed source references and ordinary direct dependency syntax. It does not resolve Cargo features, type-check Rust, prove a path executes or detect every bypass. It expects ordinary package names from G08 and qualified imports. Investigate any mismatch. Do not add unused imports, shrink scope or edit audits for a green result.

Do not stop at a time limit of your own choosing, a phase boundary or a compiler concern. Work through all open items. If genuinely blocked, finish independent work and report INCOMPLETE with the exact IDs, last commit and next source change. At the end report the actual count, integrated revisions, retired paths, residual risks and [stabilization work](VERIFY.md). A complete source pass is still unbuilt and untested.
