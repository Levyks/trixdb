# Starting state and preservation protocol

Inspected on 2026-12-15 after the user stopped both agents. The TrixDB checkout was `master` at `11b14df`, ahead of its remote by 27 commits, with 33 tracked modifications and three untracked source/corpus files. The sibling `../tnswire` was at `ff00f84` with a modified `src/wire.rs`. Treat counts as a historical observation. Recompute before starting. There was one registered TrixDB worktree. The changes overlap at file and hunk level.

This is a historical pre-G01 inventory. The preservation step and runner isolation have been completed. For a new checkout follow [DESKTOP.md](DESKTOP.md). Do not restore this old snapshot over v2 or repeat G01.

## Original preservation protocol

Run from TrixDB. Use the repository root on the current machine. Do not assume a fresh worktree includes these edits. The sibling is a path dependency in the workspace manifest.

```powershell
git rev-parse HEAD
git status --porcelain=v1 --untracked-files=all
git diff --stat
git diff --cached --stat
git worktree list
git -C ../tnswire rev-parse HEAD
git -C ../tnswire status --porcelain=v1 --untracked-files=all
```

Create a private, uniquely named local snapshot under an OS temporary directory outside both checkouts. For each repo separately record HEAD, status, `git diff --binary --output=<absolute-file> HEAD` and `git diff --cached --binary --output=<other-file>`. Use Git's output option for binary patches. Save a byte-for-byte copy of each existing changed tracked file and intended untracked source file, preserving relative paths. Include the planning folder if still untracked. Record deletion/rename entries separately. Compute SHA-256 on originals and copies and compare before editing. Exclude ignored builds, data stores and credentials. For unexpected untracked private data record only the path and leave it untouched. Never check the snapshot into Git. Preserve the working tree and index in place. A patch alone omits untracked files.

Report the local snapshot location, its manifest hash and the starting HEAD pair. Preserve inherited changes when forming any diff. No blanket staging, reset, stash, clean, checkout of files, mass formatting or automatic commit. If asked to commit later, stage only reviewed changes and verify the cached diff. Do not push, publish, stop existing containers or change another checkout as a side effect.

## Inherited work that must survive

| Group | Starting artifacts | Required disposition |
|---|---|---|
| Oracle evidence | `review/oracle/ACCEPTANCE.md` last section, `COMPATIBILITY.md`, `expected-failures.oracle-23.txt`, corpus and JDBC changes | Preserve target-qualified findings. Re-run against exact server builds. |
| New Oracle cases | Untracked `crates/trixdb-difftest/corpus/oracle_features.sql` | Count these separately from the earlier 683-case report. Include the full file in future sweeps. |
| Oracle JSON | Untracked `crates/trixdb-sql/src/json_clause.rs`, `expr/json.rs`, parser and binder edits | Implementation interrupted during verification. Keep and test against Oracle. |
| MySQL domains | Untracked `crates/trixdb-sql/src/mysql_type.rs`, `ColumnDef.declared`, column codec tag 7, DDL/DML coercion | Preserve useful limits and spelling. Convert semantics to typed domains in G10–G11. |
| MySQL session and DML | `session/mysql_stmt.rs`, `dml.rs`, `upsert.rs`, `sysrel/mysql.rs`, config and parser | Test database selection, declaration changes, affected counts and ordered mutations. Route through admission. |
| Shared edits | `codes.rs`, `error.rs`, `expr/bind.rs`, `planner/bind.rs`, `parser.rs`, `session/execute.rs`, `lib.rs` and difftest runner | Attribute by behavior. Keep per-target comparisons and Oracle fixes while replacing cross-vendor error translation. |
| Sibling | `../tnswire/src/wire.rs` | Long heading encoding change reported uncommitted. Record its hash. Test against it and keep sibling changes separate. |

## What the prior runs actually establish

The last Oracle handoff records 674/683 against a server reporting 23.26.4 before the new feature probes. Four of nine differences were specific to oracle-rs. The later 65 feature probes reportedly had 50 failures at their starting point. Neither is a current run. The old MySQL ledger named `mysql-8` came from MariaDB 11.8.10 with 142/221 passing. It cannot establish MySQL 8.4 behavior.

Last workspace failures included `mysql_audit`, `sysrel_cross`, `creation_context::mysql_view_...`, `release_numeric::float_two_pow_63...` and timing-sensitive cancellation. Reproduce each on the preserved tree. A reported failure is a clue. Never reverse an assertion to match current output.

The old performance narrative misses several passes. Use [Pass 3](../oracle/goal1-bench/goal3-pass3.md), [profiling notes](../oracle/HANDOFF.md), [allocator data](../../bench/RUST_ENGINES_COMPARISON.md) and the actual benchmark sources. Treat older release and roadmap documents as evidence of experiments. Compare only equivalent schemas, modes, workloads and durability contracts.

## Historical hazard fixed in G01

The inherited MySQL reference `prepare_group` enumerates all visible databases and attempts to drop all except four. Its `env` also unconditionally drops `corpus`. No external MySQL reference invocation before G01. A disposable flag by itself proves no ownership. The Oracle runner also recreates a fixed principal. Use only a fresh, isolated instance owned by the current run. Never reuse endpoints or container names from historical notes.
