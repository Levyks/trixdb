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

## Goal 1 Architecture & Dialect Wave 1 — COMPLETED

Program spec: `review/program/GOAL_1_ARCHITECTURE.md` + `review/program/DIALECTS_TYPES_AND_FUNCTIONS.md` (Part 1 Wave 1).

### Commits (local `master`, unpushed)

- `../tnswire` `5115e29`: runtime-agnostic `AsyncRuntime` abstraction (`TokioRuntime`, `SmolRuntime`, `runtime-tokio` / `runtime-smol` features, TLS on both runtimes).
- `26c55dd`: Stage 1.0c correlated subquery `OuterRef` bind-once plan caching, `[profile.dev]` `incremental = false` build optimization, and `review/program/DIALECTS_TYPES_AND_FUNCTIONS.md`.
- `8d40908`: Stage 1.1 synchronous core (`trixdb-storage`, `trixdb-sql`, embedded `trixdb` free of `tokio` / `async`).
- `e45d3a9`: Stage 1.2 modular split (`expr/`, `rowstore/`, `executor/`, `session/`, `planner/` explicit `AST -> LogicalQuery -> optimize_logical -> PhysicalQuery -> build_query_executor` pipeline) + Dialect Part 1 Wave 1 type aliases and shared scalar functions.
- `b75b847`: Stage 1.3 `RowBuf` / `Executor::next_into` / `decode_projected_into` buffer reuse across all executor operators.
- Stage 1.4b + Goal 1 verification fixes (this commit): runtime-agnostic `trixdb-server-tns` (`TrixdbBackend<R>`, `serve_with_runtime`, `runtime-tokio` + `runtime-smol`), `trixdb` `tns-smol` (`Database::serve_tns_with_runtime`), `network_smol_oracle_rs`, `txn.rs` lease-release ordering before commit wakeup, `datetime.rs` `.FF` chrono format fix, `release_p0.rs` PauseKv mode 4 `DbError::Storage` injection, clippy cleanups, and this ledger entry.

### Final Verification Sweep

- `cargo test -p trixdb-core`: **4 passed, 0 failed**.
- `cargo test -p trixdb-storage --features fault-injection`: **131 passed, 0 failed** (`lib` 37, `format_marker` 8, `frozen_read_view` 5, `inline_commit` 7, `key_codec_property` 11, `memory_tree` 12, `recovery_matrix` 13, `redb_kv` 9, `scan_visit` 7, `scan_visit_reverse` 5, `storage_matrix` 5, `txn` 12).
- `cargo test -p trixdb-sql --features test-support`: **689 passed, 0 failed, 1 pre-existing ignored** (`lib` 52/52; `integration` 534 passed, 0 failed, 1 ignored `z_ablation::scan_ablation`; `integration_test_support` 103/103).
- `cargo test -p trixdb-server-tns`: **15 passed, 0 failed** (`lib` 6, `tests/backend.rs` 9).
- `cargo test -p trixdb --no-default-features`: **29 passed, 0 failed** (`embedded` 14, `memory_template` 12, `memory_template_lifetime` 1, `stable_ids_fork` 1, doctests 1).
- `cargo test -p trixdb --features "tns,tns-smol" --test network_oracle_rs --test network_smol_oracle_rs --test acceptance --test embedded --test memory_template --test memory_template_lifetime --test stable_ids_fork`: **37 passed, 0 failed** (`acceptance` 2, `embedded` 14, `memory_template` 12, `memory_template_lifetime` 1, `network_oracle_rs` 6, `network_smol_oracle_rs` 1, `stable_ids_fork` 1).
- `cargo clippy --workspace --all-targets --features "trixdb-sql/test-support,trixdb/tns,trixdb/tns-smol" -- -D warnings`: **exit 0, 0 warnings**.
- Zero-`tokio` non-dev dependency proof (`cargo tree ... -e no-dev` matching `"tokio"` = **0 matches**): `trixdb-storage`, `trixdb-sql`, `trixdb --no-default-features`, `trixdb-server-tns --no-default-features --features runtime-smol`, `trixdb --no-default-features --features tns-smol`, and `../tnswire --no-default-features --features runtime-smol`.
- Note: external-driver network tests (`network_jdbc`, `network_dotnet_odp`, `network_python_oracledb`, `z_py_stream`) were not run in this sweep; pure-Rust `network_oracle_rs` and `network_smol_oracle_rs` were run and passed.


## Goal 1 exit follow-up (2026-12-14, code at 2201fa1)

- External drivers: `python -B review/roadmap/check.py root 580 test -p trixdb --features tns --test network_jdbc --test network_dotnet_odp --test network_python_oracledb --test z_py_stream`: 4 passed, 0 failed, no skips (ojdbc11 23.5.0.24.07, ODP.NET managed, python-oracledb 26.2.0 thin with the 1000-row stream and abandoned-cursor probe).
- Exit benchmark: before/after recorded in `PERFORMANCE.md`, no checksum mismatches.

## Lane 1 — Goal 2 §2 core (branch `goal2-core`)

### (1) Exact `NUMBER` and distinct temporal types

| Item | Status | Evidence |
|---|---|---|
| `Number`: 38 significant digits, 1E-130..1E126, exact parse, half away from zero, `Int64` as the small form | done | `trixdb-core/src/number.rs` unit tests (including an `i128` differential); `exact_types`; JDBC `exactTypes` round trip |
| One representation per `NUMBER` value, so indexes cover it | done | `keyutil` tests; `covering_engagement` |
| Order-preserving keys for the new decimal, TSTZ, TIME and interval forms | done | `key_codec_property`, `keyutil` tests |
| `TIMESTAMP(p)`, `TIMESTAMP WITH TIME ZONE`, `TIME`, `INTERVAL YEAR TO MONTH`, `INTERVAL DAY TO SECOND` as distinct types through catalog, rows, SQL and TNS | done, with the limits in `COMPATIBILITY.md` (L1 rows) | `exact_types` (memory, file, reopen), `catalog_codec::temporal_column_types_round_trip`, `values` and `convert` unit tests, JDBC `exactTypes` |
| MySQL unsigned / `DECIMAL` | room only: `Number` holds `u64::MAX` and `DECIMAL(38,s)`; there is no `UInt64` type | `number.rs` |
| Behavior compared with a real Oracle | **unverified** | no Oracle reference was available |

On-disk format changed (decimal keys, row and catalog tags); older database files are not readable.

Verification, 2026-12-14:

- `check.py root 900 test --workspace --features trixdb-sql/test-support,trixdb-storage/fault-injection,trixdb/tns,trixdb/tns-smol --no-fail-fast -- --test-threads=4 --nocapture`: **904 passed, 0 failed, 1 ignored** (`z_ablation::scan_ablation`), no skip messages. Includes ojdbc11, ODP.NET managed, python-oracledb 26.2.0 (`network_python_oracledb`, `z_py_stream`), `oracle-rs` on tokio and smol.
- `check.py root 900 clippy --workspace --all-targets` with the same features, `-D warnings`: exit 0.
- `check.py bench 1200 check --bin trixdb-bench`: builds. `check --all-targets` in `bench/` fails in `decode_probe`, `commit_costs` and `count_scan_probe`, which still `.await` the synchronous API (not touched here).
- Timing-sensitive tests (`ddl_exit_matrix::*_rejects_open_writer`, `cancel_budget::concurrent_cancel_*`) failed in some runs at full test parallelism and passed with `--test-threads=4`.

### (2) Identities, grants, roles and session context

| Item | Status | Evidence |
|---|---|---|
| Persisted users and roles with stable ids; authenticated user separate from current schema | done | `accounts::user_ids_are_stable_*`, `accounts_and_grants_survive_reopen` |
| Object and system privileges, roles, `PUBLIC`, grant/admin option, cascading revoke, view owner's rights, checked per execution | done | `accounts` suite |
| `USER`, `SYS_CONTEXT('USERENV', ...)`, `SESSIONTIMEZONE`, zoned `SYSTIMESTAMP`/`CURRENT_TIMESTAMP` | done | `accounts::session_context_*`, `zoned_clock_readings_*` |
| `ALTER SESSION` `CURRENT_SCHEMA`, `NLS_DATE_FORMAT`, `NLS_TIMESTAMP_FORMAT`, `TIME_ZONE`; `Session::reset` for pools | partial | NLS formats apply to `TO_DATE`/`TO_TIMESTAMP` only; `TO_CHAR` format models are not implemented |
| Dictionary visibility by privilege | not done here | belongs to item (4) |
| Behavior compared with a real Oracle | **unverified** | |

Verification, 2026-12-14: workspace tests with all features and `--test-threads=4`: 913 passed, 1 failed, 1 ignored. The failure was the sleep race in `ddl_exit_matrix`; those four tests now wait on a channel and passed 10 of 10 runs. Clippy with `-D warnings`: exit 0.

## Goal 2 follow-up: READ COMMITTED, Part 1 types, first comparison with real Oracle (2026-12-14)

### Verified against Oracle

Servers: Oracle AI Database 26ai Free 23.26.4.0.0 (`gvenzl/oracle-free:23-slim`)
and Oracle Database 11g XE 11.2.0.2.0 (`gvenzl/oracle-xe:11-slim`), disposable
containers, removed afterwards. Client: ojdbc11 23.5.0.24.07 through
`crates/trixdb-difftest/java/OracleBridge.java`. Targets: `memory`,
`memory-prepared`, `memory-unopt`, `redb`, `tns`, `oracle`; 682 corpus cases.

| Server | Passed | Failed | Known differences |
|---|---|---|---|
| 26ai Free | 622 | 60 | `expected-failures.oracle-23.txt` |
| 11g XE | 613 | 69 | `expected-failures.oracle-11.txt` |

The embedded targets fail 55 (26ai) and 64 (11g) of these; the other five fail
only on `tns` (the listener renumbers placeholders, respells interval `CAST`s
and differs on one parenthesised union). The 11g extras are mostly syntax 11g
does not have (`FETCH FIRST`, identity columns, `DEFAULT ON NULL`).

What still differs on the embedded targets:

- Not implemented: stored functions, procedures, packages and triggers;
  `ROWID`, `UID`; materialized views; function-based indexes; `DISABLE`
  constraint state; named time zones; `LATERAL`; `KEEP (DENSE_RANK ...)`;
  `GET_DDL`; some `ALTER SESSION` settings.
- Metadata: `DATE` literals, `SYSDATE`, `CURRENT_DATE` and date arithmetic are
  described as `TIMESTAMP`; `q'[...]'` literals, comments, inlined `WITH`
  queries and `DBMS_LOB.SUBSTR` head their columns differently.
- Behavior: a qualified `NATURAL JOIN` column is accepted (Oracle: ORA-25155);
  `NANVL` of NaN fails; `MONTHS_BETWEEN` carries one digit less.
- Expected: the `v$version` banner; `(+)` with `OR` raises ORA-01719 as 11g
  does (26ai: ORA-25556).
- Harness artifact: one read-only case hits ORA-01466 on a table it just made.

Corpus expectations Oracle contradicted were changed to Oracle's answer
(stored offset of `TIMESTAMP WITH TIME ZONE`, `CONNECT BY` clause order,
storage clause order, `TEXT` columns in setups, `all_triggers.before_row`,
ORA-01841 for a `CAST` of text with no year, ORA-25155).

Not verified against Oracle: anything without a corpus case, including the new
JSON functions, `WITH LOCAL TIME ZONE`, READ COMMITTED lock waits and write
conflicts between concurrent sessions (the corpus has only sequential
visibility cases), and PL/SQL beyond the corpus. The MySQL features were not
compared with any MySQL or MariaDB server.

### Driver smoke

`check.py root 580 test -p trixdb --features tns,tns-smol --test network_oracle_rs
--test network_smol_oracle_rs --test network_python_oracledb --test z_py_stream
--test network_dotnet_odp --test network_jdbc`: 11 passed, none skipped
(oracle-rs on tokio and smol, python-oracledb thin with the streaming probe,
ODP.NET managed, ojdbc11 23.5.0.24.07). `network_jdbc` again with
`TRIXDB_OJDBC_JAR` set to the absolute path of ojdbc8 21.1.0.0 (Maven Central,
SHA-1 50044485aea10afd7defeee8109c5195b4d3cae2): passed, not skipped. A
relative path there makes the probe print a skip and report `ok`.

### Workspace verification

`test --workspace --all-features --no-fail-fast`: 1006 passed, 1 failed,
1 ignored. The failure was
`cancel_budget::concurrent_cancel_interrupts_insert_batch` (the timing
sensitivity noted under Lane 1); it passed 5 of 5 reruns of that group and in
the whole `integration` binary with `--test-threads=4` (605 passed). `clippy
--workspace --all-targets --all-features -- -D warnings`: clean.


## MySQL track (state at the commit that added this section)

Not complete. What exists and what was measured:

- `crates/trixdb-server-mysql`: MySQL protocol over `opensrv-mysql` 0.7 on
  Tokio, `mysql_native_password` against the stored `PasswordVerifiers`
  (catalog-only by default; a shared development password for names that are
  not catalog principals exists only when `MysqlOptions::development_loopback`
  is requested, and only on a loopback socket),
  text and prepared statements, read-only option, connection limit.
  `Database::serve_mysql` behind the `mysql` feature. Driver test:
  `check.py root 900 test -p trixdb-server-mysql` with `mysql_async` (wrong
  password refused, DDL/DML, binary-protocol prepared statements, error code
  1146): passed. No other driver (libmysqlclient, JDBC, PyMySQL) was run.
- `difftest --dialect mysql` runs the embedded MySQL dialect, TrixDB behind
  its MySQL listener and a disposable MariaDB 11.8.10 as the reference.
  Command: `docker run -d --rm --name trixdb-maria -p 13306:3306 -e
  MARIADB_ROOT_PASSWORD=root mariadb:11.8`, then
  `TRIXDB_MYSQL=127.0.0.1:13306 TRIXDB_MYSQL_DISPOSABLE=1 check.py root 1500
  run -p trixdb-difftest -- --dialect mysql --ledger
  crates/trixdb-difftest/expected-failures.mysql-8.txt`.
- Corpus `crates/trixdb-difftest/corpus/mysql/`: 221 cases with no authored
  goldens, so the reference server decides every result. Against MariaDB:
  **142 pass, 79 are ledgered** in `expected-failures.mysql-8.txt`, each with
  its first difference. MySQL 8.4 itself was not run (the image was not
  available locally and was not downloaded); MariaDB differs from MySQL in
  places, so a 8.4 run may move some ledger lines either way.
- Known gaps behind the ledger: division by zero in a `SELECT` should give
  `NULL`; DML forms (`INSERT ... SET`, `UPDATE ... ORDER BY/LIMIT`, joined
  `UPDATE`, `DELETE ... LIMIT`, `REPLACE`); foreign-key and range errors map
  to code 1105 instead of 1451/1452/1264/1406; `RENAME TABLE`, `CREATE TABLE
  ... LIKE`; view/`CREATE TABLE AS` column spelling; `WEEK`, `MAKETIME`,
  `ADDTIME`, hashes, most JSON constructors; information_schema column and
  key content; `DATABASE()` is the schema key (`DEFAULT`), not a
  user-created database name. Routines and triggers on the MySQL dialect and
  MySQL type coverage beyond the cases above are not started.

## Oracle lane: ledger closure against Oracle 26ai Free 23.26.4 (2026-12-15)

Reference: `gvenzl/oracle-free:23-slim`, container `trixdb-ora23` on 11523.
Command (from the repo root):
`TRIXDB_ORACLE=localhost:11523/FREEPDB1 TRIXDB_ORACLE_ADMIN=system/oracle TRIXDB_ORACLE_DISPOSABLE=1 TRIXDB_OJDBC_JAR=<abs>\target\ojdbc11-23.5.0.24.07.jar python -B review/roadmap/check.py root 1800 run -p trixdb-difftest -- --ledger crates/trixdb-difftest/expected-failures.oracle-23.txt`

| Run | Result |
|---|---|
| Baseline | 682 cases, 668 passed, 14 failed (the 16 ledger lines, 2 already passing) |
| After fixes, with the new `tns-jdbc` target | 683 cases, 674 passed, 9 failed; every failure is a ledger line |

Status: **not committed.** The tree is shared with the MySQL lane, whose
in-flight edits break its own tests, so the full `test --workspace` gate could
not be made green from here (see "Gate" below).

### Fixed (removed from the ledger)
- `cte::with_referenced_twice`, `types::dbms_lob_substr`,
  `ansi_window::rank_keep_dense_rank_first`: headings now show what the client
  wrote (`planner/bind.rs`: CTE queries are pinned; the parser's `DBMS_LOB."SUBSTR"`
  and `KEEP_FIRST_*` respellings are undone in the heading).
- `data_dictionary::all_triggers_reports_timing_event_action_type`:
  `ALL/USER_TRIGGERS` now reports `NO` for the per-part flags and `CROSSEDITION`
  (it said `NONEDITIONABLE`), `ACTION_TYPE` as `CHAR(11)`, and has `FIRE_ONCE`,
  `APPLY_SERVER_ONLY`. Checked against the real dictionary.
- `translator_review::outer_join_marker_with_or_is_ora_01719`: 23ai gives
  ORA-25556 when an OR operand lacks `(+)` and *accepts* OR when every operand
  has it. Implemented; corpus updated. 11g still says ORA-01719, so this case
  moves into the 11g ledger.
- `triggers::before_update_trigger_with_when_clause`: the corpus case was
  invalid Oracle (`OLD.` without a colon in the body); Oracle rightly gave
  ORA-04098. The corpus is corrected. Gap noticed: TrixDB accepts the invalid
  trigger instead of failing it at compile time.
- `intervals::*` (3) and `oracle_dialect::parenthesised_union`: **harness gap**, not a
  server fault. The `tns` client (oracle-rs) cannot decode INTERVAL and loses a
  parenthesised set operation's second branch. python-oracledb and JDBC thin
  decode the same server correctly. Added target `tns-jdbc` (TrixDB's TNS
  server read through `OracleBridge.java`, the reference client); it passes
  these. The four `@tns` ledger lines are per-target so they cannot hide a
  regression in `tns-jdbc`.
- Real server bug found by `tns-jdbc`: a result column heading over 63 bytes
  panicked the TNS server for JDBC (`tnswire/src/wire.rs` `write_dalc`); now uses
  the CLR long form. (`tnswire` change is also uncommitted.)
- Lock wait: 23ai reports an expired `WAIT n` as ORA-00054 (not ORA-30006);
  `codes.rs` maps it so. 11g keeps ORA-30006 (11g ledger).

### Intentional or justified gaps (still in the 23 ledger)
- `data_dictionary::v_version_banner`: the banner says TrixDB; claiming to be Oracle would be fabricated metadata.
- `oracle_dates::months_between_shape`: Oracle returns 39 significant digits for a
  positive result (38 for negative); `Number` is capped at 38 digits.
- `transactions_concurrency::read_only_transaction_rejects_writes`: Oracle raises
  ORA-01466 when a read-only transaction reads a table created seconds
  earlier (confirmed: gone after 3 s). That is a snapshot-SCN race, not a rule.
- `binds::date_bind_roundtrip`: bound values have no DATE vs TIMESTAMP tag. Open
  limitation (a `Value::Date` or bind-type hint would fix it), not a choice.
- `oracle_nvl_decode::nanvl_replaces_nan`: open. Oracle supports NaN/Infinity in
  BINARY_DOUBLE (`NaN = NaN` is true, NaN sorts last, `IS NAN`, `IS INFINITE`,
  `BINARY_DOUBLE_NAN`, `1d/0` = Inf); TrixDB rejects non-finite floats.
- ORA-01045 is already implemented (`CreateSessionDenied`); `COMPATIBILITY.md`
  L1-LOGIN-ERR is stale. Not re-verified on the wire this session.

### Feature leftovers: probe corpus `corpus/oracle_features.sql`
65 cases judged by real Oracle (new harness step `-- hold:` keeps a second
session's uncommitted locks open). With the tree at the start of the
feature work, 50 failed, in these areas (none fixed yet except JSON, below):
- JSON_VALUE/QUERY/EXISTS clauses: **implemented, unverified.** `json_clause.rs`
  folds clauses into an argument before parsing; `expr/json.rs` evaluates
  RETURNING, wrappers, ON ERROR/EMPTY, and `?(...)` filters. Run `--filter oracle_features::json --targets memory,oracle`: 24 of 25 passed; the
  failure (a lone scalar from a clause-less `JSON_QUERY` returned NULL) was then
  fixed, builds, but was not re-run. Learned
  from Oracle 23ai: `JSON_QUERY` returns scalars unwrapped, even with a
  conditional wrapper; non-scalar JSON_VALUE is 40456, multiple values 40470.
- Lock waits: `LOCK TABLE` unsupported; WAIT/NOWAIT/SKIP LOCKED itself works.
- Constraint `DISABLE`/`NOVALIDATE`: rejected today. Plan: states on CHECK,
  FK, NOT NULL, UNIQUE; PRIMARY KEY disable is unrepresentable (the primary
  key is the row key).
- `ROWID` in joins, views, DML, `ROWIDTOCHAR`/`CHARTOROWID`: ORA-00904/03001.
- Stored functions inside INSERT/UPDATE/DELETE/MERGE: unsupported.
- Triggers: no mutating-table ORA-04091; none for MERGE, INSERT ALL, cascaded
  deletes; INSTEAD OF only for INSERT.
- `expected-failures.oracle-11.txt` not re-verified against 11g (image
  `gvenzl/oracle-xe:11-slim` is local, not started).

### Gate
`check.py root 1800 test --workspace --no-fail-fast`: failures were
MySQL-lane tests (`mysql_audit`, `sysrel_cross` MySQL cases,
`creation_context::mysql_view_...`, `release_numeric::float_two_pow_63...`) and
`cancel_budget::concurrent_cancel_interrupts_insert_batch` (timing under load).
clippy and the wasm32 clippy were not run.
