# Acceptance ledger — FINISH.md execution

Live index mapping requirements to evidence. Status values: pending, failed, verified, blocked, measured-rejection.
Resume protocol: read this file + `git log --oneline` + `git status` in all three repos.

## 0. Checkpoint recovery

| Item | Status | Evidence / notes |
|---|---|---|
| HEAD trixdb | verified | b10419b (matches reviewed revision) |
| HEAD tnswire | verified | 09b3ed0 clean (matches) |
| HEAD sybil | verified | 121ef99 clean (matches) |
| (+) planner hunk | verified | saved at review/oracle/recovery/plus-join-hook-b10419b.diff; planner.rs restored to buildable; stray markers error in binder expr.rs:531 |
| Audit reproduction | verified | independent.rs ported to crates/trixdb-sql/tests/independent.rs; reproduced exactly: TRUNC wrong/panic, EXISTS agg cardinality, scalar subquery eager+codes, DATE key domain, user renumbering, unique-index-invents-constraint, mysql COLUMNS/VIEWS gaps, datetime fractions, connect-by internal-600-in-mysql, connect-by eager budget |
| td3.log/tdlongerr.log | pending | raw captures kept private, untracked |

## Repair queue (FINISH §2) — active

| Defect | Status | Test(s) | Notes |
|---|---|---|---|
| DATE keys: canonical_key_value rejects Date/Timestamp | verified | date_keys.rs 9/9 (pk/secondary/unique/composite/nulls/pre-epoch/binds/joins/reopen/desc) | codec admits (Date,Timestamp); probe keeps full micros; coercion already truncated correctly |
| TRUNC numeric wrong (123,-1)→123 | verified | independent+trunc_date_type green; Oracle-23.4-verified expectations | int/decimal/float/bind fixed; clamped digits, no overflow possible |
| TRUNC NULL vs omitted digits | verified | TRUNC(x,NULL)=NULL Oracle-verified; omitted=0 | implemented |
| EXISTS aggregate cardinality | verified | exists_cardinality.rs 6/6 + exists_probe 8/8 | row-presence eval; rewrite restricted to flat projections; multi-col EXISTS admitted |
| Scalar subquery eager evaluation | verified | subquery_shortcircuit 6/6, scalar_subquery 6/6 (49d100f) | demand-driven lazy ScalarSubqueryEval; eager machinery deleted |
| Error codes: 1427 vs 932 TypeMismatch | verified | scalar_subquery/subquery_shortcircuit/distinct_order_by assert codes::oracle() structurally | DbError structured variants: SingleRowSubqueryMultipleRows(1427), TooManyColumns(913), SetOpColumnCountMismatch(1789), SetOpColumnTypeMismatch(1790), DistinctOrderByNonSelected(1791), PlsqlCompileError(6550) — raise sites moved off TypeMismatch strings |
| Correlated per-row replanning | pending | measured: analyze ~5us + plan ~15-40us per row vs ~1-2us execution; empty-inner isolation 11.1us/row pure replan | design scoped: OuterRef positional cells to decouple values from binding, then plan caching; executor statefulness blocks naive caching until Stage 1.2 IR |
| **DELETE/UPDATE through covering index silently no-ops + corrupts commit** (pre-existing, not in audit) | verified-fixed | delete_covering.rs 4/4 | covering scan emitted empty LocatedRow.key; mutations targeted void key; commit panicked catalog.rs:970. Fix: always derive row key in covering path (byte-slice only, covering win preserved) |
| user renumbering on create table aaa.z | verified | stable_user_ids 4/4 + trixdb stable_ids_fork | persistent catalog registry, tag 0x1B (0x1A was the storage FORMAT_MARKER collision, caught); registration via metadata-commit pipeline; redb+memory+fork all green |
| CREATE UNIQUE INDEX invents U constraint | verified | constraint_provenance 4/4; sysrel_cross corrected to correct semantics | IndexDef provenance field (catalog TLV tag 8); ddl construction sites distinguish constraint-backed vs index-only; oracle+mysql dictionary producers provenance-aware |
| mysql: VIEWS columns empty, SHOW CREATE missing defaults/indexes | verified | mysql_audit 6/6 | information_schema.COLUMNS emits view columns; SHOW CREATE renders DEFAULT + UNIQUE KEY/KEY lines with declared spelling. GAP-NOTED: inferred view column names are canonical-case (uppercase) not declared-case — display-fidelity gap, not absence |
| mysql: DATE keeps time, DATETIME(6) drops fractions | verified | mysql_audit 6/6 | new canonical DataType::DateOnly (midnight-aligned micros, rem_euclid truncation correct pre-epoch); mysql DATE→DateOnly, DATETIME(fsp)→Timestamp preserving micros; catalog codec TYPE_DATEONLY=9; key codec/rowstore/keyutil/wire arms complete; Oracle DATE semantics unchanged (seconds truncation) |
| mysql: CONNECT BY → internal 600 not dialect error | verified | mysql_audit 6/6 | planner rejects CONNECT BY in MySQL dialect with DbError::Unsupported before row-index internals |
| ConnectByExec eager/budget | verified | connect_by 9/9: exact audit case (4KiB budget, LEVEL<=1000 FETCH FIRST 1) + streaming depth-100 under 4KiB + honest ResourceExceeded at depth-1000 | streaming DFS state machine; output rows never pre-materialized; frame stack IS the ancestor path; O(depth) retained state |
| WITH unsupported | pending | feature gap §4.2 | |
| COUNT(*) OVER() unsupported | pending | analytic functions §4.2 | |

## Section status

| FINISH section | Status | Notes |
|---|---|---|
| §1.1 driver smoke post-CONNECT-BY | pending | rebuild serve, run ojdbc8/11, python, ODP.NET, oracle-rs |
| §1.2-1.4 differential harness + corpus port | pending | neutral runner, sybil corpus, holdout |
| §2 repair queue | in-progress | see above |
| §3 types/catalog/sessions | pending | NUMBER precision, temporal canonical, P3 identity, READ COMMITTED policy |
| §4.1 (+) joins | pending | hunk recovered; structural AST lowering per query block |
| §4.2 SQL completion | pending | derived/WITH/analytic/functions |
| §4.3 ConnectBy incremental | pending | overlaps repair queue |
| §4.4 DDL/constraints | pending | CHECK/FK enforcement |
| §4.5 dictionary | pending | after P3 |
| §4.6 PL/SQL | pending | staged |
| §5 wire/clients/IDE/java | pending | DBeaver/DataGrip, abstraction.mdc 32/32 rerun |
| §6 memory fork ergonomics | pending | R1 scenario |
| §7 P8.1-P8.14 | pending | P8.1 round1 done in prior era (revalidate); rest open |
| §8 distribution/final | pending | sybil pin resolution, packaging, release decisions |

## Environment facts

- Windows, 16 cores, 61GB free RAM, 97% disk used (careful with worktrees/target dirs)
- Oracle XE 11 docker container `oracle-xe-11` port 11523 (system/oracle), Oracle 23.4 free may also exist
- Do NOT kill java processes / unrelated processes (user constraint)
- cargo must go through `python -B review/roadmap/check.py root|bench|wire|sybil SECONDS ...`
- serve.exe locks build outputs; kill owned serve process before rebuilding (owned = started by us)
- ODP.NET probe: C:\Users\Levyks\dev\odp-probe (verify), port 15299 serve, SCOTT/trixdb/FREEPDB1
- Java harness copy: must use disposable copy, never modify existing checkouts

## Demand-driven scalar subqueries — IN PROGRESS (uncommitted at ledger time)

Architecture change replacing eager appended-column evaluation:
- Scalar subqueries now rewrite into self-contained `ScalarSubqueryEval`
  expression nodes carrying an `Arc<ScalarSubqueryEvaluator>`; evaluation
  happens exactly when a consuming expression demands the value.
- Removed: `SubqueryEvalExec` operator, `wrap_subquery_eval`, scope/row-layout
  surgery, eager `rewrite_scalar_subqueries`.
- Oracle-verified semantics now correct: unselected CASE/COALESCE branches
  never evaluate their subquery (probe result: 7).
- Permanent tests: `subquery_shortcircuit.rs` 6/6, `scalar_subquery` 6/6,
  `exists_probe` 8/8, `exists_cardinality` 6/6, independent audit probe green.
- Known follow-up: AND/OR do not short-circuit (legal — SQL predicate order
  undefined); recorded as optional optimization, not a correctness defect.
- Clippy trixdb-sql clean. Full sql-crate sweep running at commit time.
