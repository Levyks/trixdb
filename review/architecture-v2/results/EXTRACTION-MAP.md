# Extraction map and audit input

> For the [source integration pass](../THROUGH-G20.md), D6 and D9 are suspended. Use the existing checkout. Defer every build, test, graph command and measurement. The old audit sections predate merged work. Consult the [handoff](THROUGH-G20.md) for actual current scope.

**Audit input as of `8edfd1c`. This is not acceptance evidence.** It condenses five read-only audits (AUD-B G04, AUD-C G06-G07, AUD-D G08-G17 map, AUD-E G18-G20, AUD-A G03/G05). Every audit read source only: nothing was built or run. "Verified" means read in source or computed over non-test code; "inferred" means not traced. Paths are relative to `crates/trixdb-sql/src` unless prefixed. Opus decisions are in the Supervisor decisions section; the status of work is in [THROUGH-G20.md](THROUGH-G20.md).

3A is ACCEPT pending two added tests; 3B, 3C, 3D, G05.A-C, all of G04 (4A-4E), G06 (A-D), G07 (A-D) and G18-G20 (A-C/D) were judged REWORK. The G08-G17 audit produced the map and the T1-T14 order below.

## Supervisor decisions

- **D1 Scalar-subquery port.** The AST replanning in `executor/filter.rs` (`ScalarSubquerySpec.query`, `planner::plan_query_with_column_usage`, `simple_plan::execute_simple_select_with_outer`, `routine::call_function`) is first put behind an opaque port defined in IR (interim). The port's AST implementation must be gone by the end of G16, replaced by compiled sub-plans (`Subquery(SubplanId)`).
- **D2 Scan and evaluator ownership.** `ScanExec` and residual evaluation live in the executor. Rowstore keeps scan, encode and mutate primitives and raw predicates. Constraints and defaults take an evaluator port from IR. No per-row dynamic dialect callback in hot scans: use static dispatch or per-batch dispatch.
- **D3 Errors.** `DbError` remains the one engine error enum and is the semantic condition. Vendor rendering lives only in the two frontend modules. A `Fault` context (phase, operation, row, span) accompanies it at the statement boundary.
- **D4 Credential version.** The credential version is a digest of the stored verifier record. Leases only come from successful verification against a ticket. Drop invalidates open sessions; rotation affects new opens only.
- **D5 Base commits.** Commits `9a66756` through `8edfd1c` do not compile `trixdb-sql` (`Principal.name` does not exist; see AUD-B). Earlier run reports therefore do not describe those commits. The pre-G08 baseline is `b773fc0` plus that one build-only patch plus the bench overlay.
- **D6 Concurrent writers.** Concurrent writers use isolated worktrees. `tnswire` changes live on local branch `trixdb-login-proof` until integrated. The supervisor integrates through a designated Sonnet.
- **D7 Rights of stored code.** Routines and packages run with definer rights of the owning schema's principal; triggers always do. Anonymous blocks run as the caller. Invoking another schema's routine needs EXECUTE. Nested frames inherit read-only restrictions. `AUTHID CURRENT_USER` is honored if already parsed, otherwise explicitly rejected. G13 persists the policy.
- **D8 Bind arity.** Bind arity is exact on every path (text cache miss, text cache hit, prepared, batch).
- **D9 Test scope (user-directed).** Tests are written with each change, but a branch runs only its new or changed tests plus a compile; pure moves only compile. Reviewers inspect source and do not rerun suites unless a specific doubt needs it. Affected existing suites are listed per assignment and run once on merged `v2` (see "Suites due at integration" in THROUGH-G20.md). The three rounds (G05, G17, G20) are unchanged.
- **D10 Expression execution context.** `BoundExpr::eval`/`eval_ref` already take `aggregate_values: Option<&[Value]>` at about 171 call sites. That parameter is replaced by one borrowed `EvalCtx` carrying aggregate values, the bind parameter frame, the runtime slot frame (user, user id, clock, zone, last id, previous count, user variables) and the subquery runner. `BindSlot`, `Runtime(slot)` and `Subquery(slot)` evaluate from the context; `ScalarSubqueryEval` no longer embeds an `Arc<ScalarSubqueryEvaluator>`. Expressions thus become immutable, parser-free and executor-free, so the `BoundExpr` family can move to `trixdb-ir` (T9); G05.C's slot frame and G16.A's Program/Execution split use the same mechanism; per-execution template instantiation (`planner/mod.rs` `instantiate_*`, `simple_plan.rs` `instantiate_predicate`) is retired. Operators own an execution frame, never the expression. No second slot mechanism for G05.
- **D11 Unsupported operators.** They are rejected at bind time (compile error), even in branches that never execute.
- **D12 Diagnostics context.** Row, phase and operation are stored per session at the statement boundary, never in thread-local or global state.
- **Order.** T9 starts after G09 and G03 merge, since all touch `expr/*` and `session/execute.rs`. G05-W1 (one validity key, setter, caches, pinned-cut compile) follows G03; its execution slots are delivered together with T9 through D10.

## Part 1. AUD-D: G08-G17 extraction map

### 1.1 Headline findings

- **One strongly connected component (verified).** 25 modules of the `crate::` graph form one cycle: account, catalog, catalog_codec, constraints, ddl, dml, executor, expr, keyutil, mysql_vars, parser, planner, plsql, prepared, routine, rowstore, security, seqproj, session, simple_plan, statistics, sysrel, trigger, upsert, values. No crate can be cut before the edges in 1.3 are removed.
- **`trixdb-ir` is dead code.** 63 lines. Only reference is `pub use trixdb_ir as ir;` (`lib.rs:3`). The only user of any IR type is `tests/suites/g15_g17_integration.rs:90`, which constructs `ir::MutationCounts` by hand. There is no `Plan`, `ExprNode` or `Rel`.
- **The IR duplicates existing types.** `ir::SortSpec` vs `executor::SortKey` (`executor/sort.rs:241`) and `dialect::BoundSort` (`dialect/mod.rs:56`); `ir::NullOrder` vs `dialect::NullPlacement`; `ir::TableId` is `u64` but `TableDef.id` is `u32` (`catalog.rs:195`) and index ids are `u32` (`keyutil.rs:44`). `PlanProperties` and `Specialization` have no production counterpart.
- **No G08 tooling.** `review/roadmap/check.py` is only a watchdog. No graph script, fixture or forbidden-edge test exists.

### 1.2 Module inventory (target crate, notable deps)

| Module (LOC) | Target | Deps |
|---|---|---|
| cancel 161, numeric 406, datetime 388 | core | leaves |
| password 124, auth 147, controls 161 | engine | leaves |
| params 621 | frontend-shared | Dialect |
| config 208 | split: `Dialect` to core, `CreationContext` to catalog, `SessionConfig` to engine | |
| ident 108 | frontend-support or core | config |
| keyutil 667 | rowstore | values(1) |
| values 1125 | split: coercion and formatting to core, AST type-lowering to frontends | datetime(13), parser(2, `INTERVAL_*_TYPE` `:17,134`), expr(1, `canonical_json` `:553`), catalog(1, `coerce_column` `:243`), mysql_type(1) |
| mysql_type 184, mysql_vars 103 | dialect-mysql | values |
| catalog 2347, catalog_codec 1238 | catalog | security(16), config(2), statistics(2), expr(1, `Scope` `catalog.rs:12`) |
| security 782 | data and codec (`:79-245`) to catalog; `authorize` (`:521`) and `Access` to engine | parser(3), session(1, `statement_kind_name` `:677`) |
| statistics 280 | `StatisticsStore` to catalog; `gather` (`:153`) to rowstore | rowstore(3) |
| partition 976 | runtime to catalog/rowstore; sqlparser parsing (`:9`) to frontends | |
| rowstore 4023 | rowstore | catalog(23), session(12), cancel(10), keyutil(8), executor(4) |
| constraints 620, upsert 195 | rowstore runtime; parse parts to frontend | planner, dml, expr, params |
| expr 7812 | split (below) | values(9), params(8), datetime(6), planner(2), executor(2), account(1) |
| planner 8146 | planner, `bind*` to frontends | expr(36), executor(13), rowstore(12), catalog(10), routine(4), sysrel(4) |
| executor 5850 | executor | rowstore(23), expr(12), planner(6), simple_plan(2), routine(2), dml(2) |
| simple_plan 2319 | delete (G16.D) | session(17), catalog, rowstore |
| ddl 5865, dml 3334 | ddl: frontends and engine; dml: engine and executor | ddl: catalog(46), constraints(8), plsql(5); dml: seqproj(27), catalog(20), expr(16), trigger(7) |
| parser 2832, effects 210 | frontends | effects(10), ddl(5), account(3), dml, planner |
| plsql 7526, account 862 | dialect-oracle | plsql: parser(2), prepared(2: `QueryCursor` `:112,150`), values(1); account: catalog(5), security, ddl |
| sysrel (oracle 2361, mysql 1159, mod 185) | dialect-oracle, dialect-mysql, engine port | catalog(16), plsql(8) |
| routine 400, trigger 199, seqproj 174 | engine (host-port consumers) | plsql, planner, executor, catalog |
| prepared 471, session/* 6385 | engine | everything |
| consistency 255 | test-support only | keyutil, rowstore |

`expr` splits five ways: `Scope`/`ScopeColumn` (`expr/mod.rs:20-146`) to ir; the `BoundExpr` family to ir; the evaluator (`eval` 915, `functions` 1953, `coerce`, `json`) to the executor; `bind.rs` 2009, `oracle.rs` 844, `mysql*.rs` 670 to frontends; `json_clause` 457 to frontends.

### 1.3 Cycle-forming edges (verified symbols)

1. **rowstore to session.** `st_clock_pub`, `st_elapsed_pub`, `st_add_extra` at `rowstore/scan.rs:565-592` and `simple_plan.rs:1196-1364`; thread-local `ST_EXTRA` at `session/mod.rs:670-707`. A process-global test hook; delete or replace with per-instance instrumentation.
2. **rowstore to executor.** `RowBuf` (`rowstore/encode.rs:224,278`), `impl Executor for ScanExec` (`scan.rs:3081-3086`), `collect_expr_columns` (`scan.rs:1619`).
3. **rowstore to expr.** `BoundExpr` at `scan.rs:13`; `sqlparser::ast::BinaryOperator` matched at `scan.rs:95,289,1424-1491,1885`.
4. **executor to planner, simple_plan, routine.** `executor/filter.rs:426-442` `ScalarSubquerySpec { query: sqlparser::ast::Query, .. }` replans per outer row (`:534,555,612,633`), calls `simple_plan::execute_simple_select_with_outer` (`:590`) and `routine::call_function` (`:642`). `executor/connect_by.rs:7` uses `planner::logical::HierarchyExtras`. `executor/dml.rs` is a 3-line re-export.
5. **planner to executor.** `physical.rs:245-256` `build_query_executor` builds `Box<dyn Executor>`; uses `JoinType`, `FetchWindow`, `SortKey`, `WindowExec::new`, `ForUpdateExec::new`, `ScalarSubquery*`. `PhysicalQuery` (`physical.rs:23`) and `LogicalQuery` (`logical.rs:31`) carry `BoundExpr` and executor types.
6. **expr to planner/executor/account.** `planner::map_bound_children_pub` (`expr/eval.rs:494,518`), `executor::ScalarSubqueryEvaluator` (`expr/mod.rs:254`, `eval.rs:506`), `account::zone_offset` (`expr/oracle.rs:832`).
7. **catalog to expr, security, config, statistics.** `catalog.rs:12`, `:557-559,693-703,971-978,1887-1890,2003-2013`, `:209,349`, `:575`.
8. **parser to ddl, dml, account, planner.** `parser.rs:1085-1118` (`account::parse`, `ddl::parse_oracle_ddl_statement`, `ddl::preprocess_oracle_ddl`, `dml::scan_insert_all`), `:1459` (`planner::oracle_heading_of`).
9. **plsql to prepared** (`QueryCursor`) and **values to parser** (type-name constants). Both small.
10. **seqproj to planner/expr.** `DeferredProjection`, `map_bound_children_pub` (`seqproj.rs:16,161`).
11. **session to everything.** `session/prepared.rs:240-363` takes `sqlparser::ast::Query`; triggers via `TriggerHost` (`session/execute.rs:129`).

### 1.4 Parser AST leaking below the binder (verified)

| Location | Holds |
|---|---|
| `expr/mod.rs` `BoundExpr::{Unary,Binary}` (~`:265-270`) | `sqlparser::ast::BinaryOperator`, `UnaryOperator` |
| `expr/mod.rs:544` `ScalarSubqueryCapture.query` | `Box<sqlparser::ast::Query>` |
| `executor/filter.rs:426` `ScalarSubquerySpec.query` | `sqlparser::ast::Query` |
| `expr/bind.rs:154` | `Option<Vec<OrderByExpr>>` |
| `planner/logical.rs:85` `LogicalTableScan.extracted_selection` | `Option<Expr>` |
| `planner/logical.rs:118` `LogicalConjunct.ast` | `Option<Expr>` |
| `planner/access_path.rs:29` `enforced_conjuncts` | `Vec<Expr>` |
| `executor/join.rs:697-704,1357` | builds `BinaryOperator::{Eq,And}` ASTs |
| `rowstore/scan.rs:95,289,1424-1491,1885` | matches and builds `BinaryOperator` |
| `planner/cost.rs`, `optimize.rs`, `mod.rs:583-588` | AST operators |
| `session/prepared.rs:240-363` | `&sqlparser::ast::Query` parameters |

`planner/rewrite.rs` (534) and `semijoin.rs` rewrite the AST before binding; `rowid.rs:22-23`, `pivot.rs:11-12` re-parse with `GenericDialect`. `catalog.rs` has no sqlparser import (stores SQL text and rebinds under `CreationContext`); `constraints.rs:16`, `partition.rs:9`, `upsert.rs:7`, `values.rs:3,93` do.

### 1.5 Per-goal state

**G09 diagnostics.**
- Missing: Condition/Fault/Diagnostic types; phase, row offset, object ids; a stale-handle variant (`DbError::Internal` still used); frontend rendering; CI check for raw vendor errors.
- Raw vendor codes in producers: 138 `DbError::Oracle{` and 8 `DbError::Mysql{`. Top files: `plsql.rs` 49, `ddl.rs` 32, `dml.rs` 8, `planner/bind.rs` 7, `expr/bind.rs` 7, `values.rs` 6 (examples `values.rs:479` 12899, `mysql_type.rs:145` Mysql 1264).
- Cross-vendor mapping still present: `core/src/codes.rs:105-122` maps Oracle 2291/2292/12899/1438/1476/1722/2290/18xx to MySQL numbers. G09 forbids this.
- Already present: structured variants (`SingleRowSubqueryMultiRow`, `SetOperation*`, `CommitOutcomeUnknown`, `Cancelled`, `ResourceExceeded`); total `codes::oracle` and `codes::mysql` with a coverage unit test.

**G10 domains.**
- Existing: `NumericDomain { Int, Decimal, Float }` (`numeric.rs:39`) is comparison-only; `core::DataType` (`types.rs:7`) lacks signed widths.
- Integer width lives in a string: `ColumnDef.declared: String` (`catalog.rs:49`, codec tag 7 `catalog_codec.rs:507,516`), re-parsed per write at `values.rs:246` to `mysql_type::enforce` (`:153`) to `integer_range`; `sysrel/mysql.rs:177-189` splits it too.
- Partly met (G10.C): `domain_value_eq/hash/cmp`, `opaque_key_*` in `numeric.rs`; key tests `trixdb-storage/tests/key_codec_property.rs`, `format_marker.rs`.
- Missing: `Domain` enum, `ColumnType`, checked constructors, per-assignment coercion plan, boundary matrix.

**G11 catalog.**
- Present: TLV codec with tag and duplicate checks (`catalog_codec.rs:111-124`); golden bytes (`tests/suites/catalog_codec.rs:73`, produced by the current writer so earlier-writer bytes are unproven); corruption matrix; immutable `Arc` `CatalogState` (`catalog.rs:543`) pinned via `Catalog::pin()`; storage format marker (`storage/src/kv.rs:428-429,767-806`); `MemoryTemplate` (`session/mod.rs:184-207`).
- Missing: `CatalogHeader{major, minor, features}` (only `CATALOG_FORMAT_VERSION: u8 = 1` `:23`), tag registry, per-object versions, dependency lists, read-only inspection, compatibility report, copy-based upgrade (inferred), fork-cost measurements.
- G11.D: catalog is extractable after edge 7 and the `Scope` move; `CreationContext::binding_config` (`config.rs:56`) builds a `SessionConfig` and must become a binder free function.

**G12 session state.**
- `SessionConfig` is public and mixed (`config.rs:80-100`): `last_insert_id`, `row_count`, `operator_budget_bytes`, `routine_package`, free-form `session_params: BTreeMap` (12 uses).
- `Session` uses flags (`session/mod.rs:764-815`): `txn`, `poisoned`, `invalidated`, `pending_commit`, `pending_statement_frame`, `ddl_private_txn`; only `TxnScope` exists (`:601`).
- Present: `opened_with` plus reset (`:768`, `session/account.rs`), poison and invalidation fence, `CancelHandle`/`CancelSlotGuard`. Missing: `TxnState` enum, transition table and model test, typed settings.

**G13 definition contexts.**
- Present: `CreationContext{dialect, schema, empty_string_as_null}` (`config.rs:38`) persisted on `TableDef` (`catalog.rs:209`) and `ViewDef` (`:349`), encoded at `catalog_codec.rs:729-775`, applied to views (`planner/bind.rs:2226`), defaults (`dml.rs:340,1898`), checks (`constraints.rs:386`), dictionary (`sysrel/oracle.rs:1062`). Tests: `tests/suites/creation_context.rs`, `g15_g17_integration.rs`.
- Missing: context on `ProgramUnitDef` (`catalog.rs:457`); `TriggerHost::run` parses with the caller's dialect (`session/execute.rs:139`); `stored_subprogram` resolves with caller schema (`:218-221`); `routine.rs:344` uses `runtime.config.dialect`; trigger header cache is a process-global `static CACHE` (`trigger.rs:35`); no `Definition`, rights policy, dependency validation or `Invocation` frame.

**G14 frontends.**
- Present: `DialectSemantics::for_dialect` closed match (`dialect/mod.rs:96`; `dialect/{oracle,mysql}.rs` are 16-line stubs); `sysrel` is already a typed relation provider (covers most of G14.D); `ParsedStatement` (`parser.rs:30-48`) holds ad-hoc extension fields; `PlsqlHost` trait (`session/execute.rs:170`) is a narrow host port.
- Missing: `Frontend` enum, `CompiledStatement`, `Extensions`, `OriginMap`, `Arc` sharing. About 170 runtime `Dialect` branches: `values.rs` 45, `functions.rs` 43, `parser.rs` 33, `expr/bind.rs` 20, `ddl.rs` 16, `params.rs` 14.

**G15 IR.** `LogicalQuery`/`PhysicalQuery` use `BoundExpr` with positional `Column{index}`, not slot ids; `BoundExpr` (`expr/mod.rs:210-316`) is the best starting material. Missing: `Plan`/`Rel`/`ExprNode` arenas, verifiers, property inference, golden IR dumps.

**G16 compiled programs.**
- Per-execution work: `plan_from_logical_template` (`planner/mod.rs:229-238`) clones, instantiates, optimizes, lowers and builds the executor per execution.
- Present: `Compiled` (`prepared.rs`) shares simple plan, column usage and logical template via `Arc`; text/plan LRU keyed on catalog generation and `ContextFingerprint`; `InsertProgram` precedent; `PlanControls` has `generic_only`, `disable_cache`.
- Missing: `Program`/`Execution` split; `simple_plan.rs` (2319) is a live parallel semantics path; describe runs a probe transaction (`session/prepared.rs:~434`, inferred); `PkGet`/`UniqueGet` typed operators.

**G17 mutations.**
- Present: `InsertProgram` (`dml.rs:312`); statement-end constraint finalization (`dml.rs:300`); trigger timing hooks; `InputCell`.
- Separate pipelines: `update_tracked` (`dml.rs:788`), `delete_tracked` (`:1059`), `merge_tracked` (`:2103`), `try_execute_insert_all` (`:2994`); batch insert rebuilds the AST per row (`session/execute.rs:~1736-1800`).
- Missing: `MutationPlan`; `ir::MutationCounts` is never produced; `TableTriggers::for_table` (`trigger.rs:57-80`) scans and parses every program unit per statement; `InsertProgram::compile` runs per batch (`session/execute.rs:1552`) and per statement (`dml.rs:140`).

### 1.6 Dependency-ordered assignments T1-T14

Each move is `git mv` plus import edits, leaves a `pub use` forwarder in `trixdb-sql` until the last caller migrates, and names the consumer proving it.

**Wave 0 (parallel, disjoint files)**
- **T1 Graph tool (G08.A, part of C).** New files under `review/roadmap/` only: metadata reader, per-feature edge JSON, intra-crate module-import check, forbidden-edge fixture. About 600 lines. Proof: prints today's edges and fails the fixture.
- **T2 Core leaves (G08.B).** Move `cancel.rs`, `numeric.rs`, `datetime.rs` to `trixdb-core`, and `Dialect` out of `config.rs`. Owns those files, `core/src/lib.rs`, `use` lines in `sql/lib.rs`. About 1.1k lines. Proof: sql integration suite compiles through forwarders.
- **T3 Catalog prep inside trixdb-sql.** Split `security.rs:79-245` into a catalog-bound module; move `CreationContext` out of `config.rs` (free-function `binding_config`); move `StatisticsStore` out and `gather` to the rowstore side; move `Scope`/`ScopeColumn` to `trixdb-ir`. Proof: `cargo metadata` shows ir used; `catalog.rs` no longer references expr, `security::authorize`, config or session.
- **T4 G09 core taxonomy.** Owns `core/src/{error,codes}.rs` and new `fault.rs`. Migrates FK 2291/2292/1452/1451, duplicate 1/1062 and width 12899/1406 producers (`values.rs:479`, `constraints.rs`, `rowstore/mutate.rs`, `mysql_type.rs:145`). Deletes `codes.rs:105-122`; updates both servers' converters. Proof: table-driven embedded-versus-wire report test.

**Wave 1 (after Wave 0)**
- **T5 Create `trixdb-catalog`** (needs T2, T3). Moves `catalog.rs`, `catalog_codec.rs`, principal/grant module, `StatisticsStore`, `CreationContext` (about 4.4k lines). Single writer: owns the root manifest. Proof: golden bytes pass; facade reopens a database.
- **T6 `plsql.rs` to `trixdb-dialect-oracle`** (needs T5, T2). Replaces `QueryCursor` use (`plsql.rs:112,150`) with a handle trait. Parallel with T7.
- **T7 `BoundExpr` operators and subquery port** (decision D1). Replace sqlparser operators in `BoundExpr` with IR operator enums; replace the two `.query` fields with an opaque `SubqueryHandle` port defined in IR and implemented in the engine. Removes executor to planner, simple_plan and routine edges. About 2k lines, riskiest Wave 1 item; all runtime-subquery tests must pass.
- **T8 G10 domains** (needs T5). Typed integer width and checked constructor on `core::DataType`; replace `mysql_type::enforce(declared)` (`values.rs:246`); update codec tags, `ddl.rs:344,3327,4210-4254`, `sysrel/mysql.rs:177-189`.

**Wave 2 (serial, one writer on hot files)**
- **T9 Move the `BoundExpr` family into `trixdb-ir`** (needs T3, T7). Also `AggregateSpec`, `WindowSpec`, `SortKey`, `JoinType`, `FetchWindow`, `FetchCount`. `impl BoundExpr { fn eval }` (`expr/eval.rs:14`) cannot stay as an inherent impl; use an extension trait (171 `.eval(` call sites; `functions.rs` 58, `dml.rs` 49).
- **T10 Split `ScanExec` out of rowstore and create `trixdb-rowstore`** (needs T5, T9; decision D2). Moves `rowstore/{encode,mutate}`, scan primitives, `keyutil`, partition and constraint runtime; `ScanExec` (`scan.rs:3081ff`) to the executor; resolves `RowBuf`; deletes `st_*` hooks.
- **T11 `trixdb-planner`** (needs T9, T10). Removes `build_query_executor`; planner emits physical specs, executor lowers.
- **T12 `trixdb-executor`** (needs T11). Moves `executor/*` plus the evaluator.

**Wave 3**
- **T13 `trixdb-dialect-mysql`, finish `trixdb-dialect-oracle`** (needs T11, T12). sysrel providers, `expr/{oracle,mysql*}`, `mysql_type/vars`, `account.rs`, DDL preprocessing, AST-rewrite planner files. One writer per dialect once the shared binder is agreed.
- **T14 `trixdb-engine`** (needs T9-T13). `session/*`, `dml`, `upsert`, `trigger`, `routine`, `seqproj`, `prepared`. Behavior work for G12, G13, G16, G17 lands here, one assignment each, serial.

**Parallelism.** Safe in parallel: T1-T4; T6 with T7 and T8. Strictly serial: T5 (root manifest), T9-T12, T14. Manifest and lockfile edits go to one designated integrator.

### 1.7 Verified versus inferred

Verified: module dependency counts and SCC (script over non-test `crate::` paths), IR usage, leaking-AST list, line numbers. Inferred: target-crate assignments, absence of migration tooling in sql/storage (grep by filename), hot-path cost claims, the describe probe path. Not checked: TNS and MySQL server crates in detail, `bench/`, `trixdb-difftest/src/target.rs`, whether the 27.9k test lines import internal modules in a way a split breaks (counted: `trixdb_sql::prepared` 26, `catalog` 12, `controls` 7, `config` 5).

## Part 2. AUD-B: G04 (all five IDs REWORK)

**Build state.** `session/account.rs` uses `principal.name` at lines 57, 64, 70, 92, 118, 119, 122, but `security::Principal { id, kind }` (`security.rs:85`, returned by `catalog.rs:693`) has no `name`. The uncommitted working-tree edit replaces it with the caller's `user` and `lease.name` (build fix only; other compile errors unchecked). This is the basis of D5.

**4B identity proof.**
- `Engine::issue_verified_lease(user)` (`session/account.rs:78`) is public and checks no password; `Engine::login_user` (`:185`) mints in one call. Not opaque or unforgeable.
- Identity is re-looked-up by name after the handshake. TNS: `server-tns/src/backend.rs:55-72` (takes `login.username`, `is_catalog_user`, then `issue_verified_lease`), after verification in `lib.rs:113-131`. MySQL: `server-mysql/src/session.rs:~285` mints by name; the session opens lazily at the first statement (`session():78`). `LoginContext` has no field to carry a proof.
- `credential_epoch` is the whole `catalog.generation()` (`session/account.rs:69,91`); `open_authenticated` (`:101-131`) never reads it. `ALTER USER` writes only `password_key` (`account.rs:534`); `CatalogDiff::from_write_buf` likely publishes nothing for it (read, not run). `PasswordVerifiers` (`password.rs:38`) has no version field.
- Drop/recreate is caught only at open (`principal.id`; `USER_ID` counter `catalog.rs:1545` only increases). After open a `Session` holds `restricted: bool` and `config.user` (a name); per-statement checks re-resolve the name live (`admission.rs:244,277,315`, `account.rs:599`, `security.rs:527,692`, `sysrel/oracle.rs:1180`, `sysrel/mysql.rs:403`). Counterexample: alice opens, `DROP USER alice`, `CREATE USER alice` with other grants; the old session continues with the new alice's rights.
- Dev listener races: TNS user passes verifier check, is dropped before `open_typed`, falls into `engine.login(config)` (`backend.rs:78`) giving an unrestricted owner session; a name absent from the catalog passes the dev password, then a same-named user is created before open. MySQL has the same shape (`session():94-97`).
- Historical reads use `pinned.with_security_of(&live)` (`catalog.rs:674`, `admission.rs:~310`); no test.
- Post-login behavior (rotation, drop, grant change) is undefined and untested; only revoke-applies-at-once is covered (`accounts.rs:60`).
- Smallest fix: `Engine::begin_login(user)` returns a private `LoginTicket { id, credential_version, verifiers }` from one storage snapshot; `ticket.finish(engine)` is the only lease constructor (make `issue_verified_lease`/`login_user` private); credential version bumped by `ALTER USER` (decision D4: digest of the verifier record); `open_authenticated` rejects id or version mismatch and stores `principal_id` on `Session`; replace name lookups with `Session::live_access(&catalog)` comparing id; drop kills the session, rotation does not; TNS carries the ticket as an opaque `Arc<dyn Any + Send + Sync>` on `AuthSecret` and `LoginContext` (`tnswire/src/credentials.rs`, `backend.rs`).

**4A trusted/dev/authenticated/schema separation.**
- Verified correct: missing user rejected (`UnknownPrincipal`); a role is not a user (`Access::of`, `authenticate`, `verifiers()`); absent verifier rejected (`authenticate`, TNS `secret_for` `lib.rs:125`, MySQL `stored` None); missing `CREATE SESSION` denied in `open_authenticated` (`backend.rs:457` asserts ORA-01045); schema switch does not change user (`alter_session`, `reset` restores `opened_with`).
- Open: `Engine::login` (`:194`) and `Database::login` give an unregistered name an unrestricted owner session (embedded owner kept on purpose; the dev-listener reuse is the defect). Missing tests: same-name replacement on an open session, login races.

**4C credential policy and listeners.**
- Catalog-only is the default in `TnsOptions::default`, `MysqlOptions::default`, `TrixdbBackendFactory::with_runtime`.
- Bind validation: `validate_listener_bind` on the real `local_addr()` (TNS `lib.rs:191`, MySQL `lib.rs:98`; tnswire `server.rs:439` second check). Wildcard, `::`, `::ffff:127.0.0.1`, `::ffff:0.0.0.0` refused (mapped case unspecified and untested). Facade has no pre-bound API.
- Not done: `PasswordVerifiers` exposes `salt_11g`, `hash_11g`, `key_12c`, `mysql_native`; TNS copies fields (`lib.rs:118`), MySQL does SHA1 itself (`session.rs:117`), so algorithm details are outside the authentication boundary. Stored verifiers include unsalted `SHA1(SHA1(pw))` and the 11g SHA1 hash for every user (weakening G04 forbids). TNS answers all ANO exchanges with the null adapter (`wire.rs:83`) and never inspects demanded protection; `ServerConfig` uses `..Default::default()` so TLS is unreachable; MySQL advertises no SSL (client gets an I/O error, not an ERR). `TnsOptions.credentials` is pub but never read. `development_loopback("")` silently downgrades to `CatalogOnly`. Docs and `README.md:101` still say the default dev credential is `trixdb`.
- Redaction is in place for `DevCredentials`, `LoginContext`, `AuthSecret`, `Credentials`, `PasswordVerifiers`. Suspects: bootstrap sends passwords as SQL text through `session.execute` (parse error, tracing or text cache may retain it); passwords as quoted identifiers may hit identifier-length rules.

**4D bootstrap.**
- Two routines: `Engine::ensure_bootstrap_admin` (`session/account.rs:136-180`, serialised by `retention_lock` only against engine callers, first check released before the lock) and `Database::ensure_bootstrap_admin` (`trixdb/src/lib.rs:337`, no lock; loser gets `NameConflict`). Each commits `CREATE USER` then `GRANT DBA` separately; a crash between leaves a user without DBA and later calls see the user and return `Ok`.
- Design: `AccountStatement::BootstrapAdmin { name, password }` unreachable from the parser; in `account::apply` (`account.rs:~600`) under the admission-fresh cut: existing user is a no-op, existing role is `NameConflict`, absent runs the `CreateUser` arm plus `put_grant(txn, &GrantKey { grantee: id, grantor: SYS_ID, privilege: Privilege::Role(DBA_ID) }, false)`; expose `DBA_ID` via `pub(crate) fn builtin_role_id("DBA")` (`security.rs:31`); extract `Session::execute_account_ddl` body (`session/account.rs:284-343`) into a permit-free `run_account_ddl(&stmt)` ending in one `commit_ddl_private` (`txn.rs:266`); both callers become thin wrappers; delete the `retention_lock` hack. Do not auto-repair a half-created admin; never elevate an existing identity.
- Tests: concurrent init; commit failpoint then reopen; same-name role; pre-existing non-admin; rotated password preserved. Existing `g04_auth.rs:106`, `network_auth_readonly.rs:341` are sequential only.

**4E consumers.** Every consumer still uses the any-user/password-`trixdb` model against the catalog-only default and fails at login by reading: `trixdb/tests/{network_oracle_rs,network_jdbc,network_dotnet_odp,network_python_oracledb,network_smol_oracle_rs}.rs`, `z_py_stream.rs`, `acceptance.rs:91`, `trixdb-difftest/src/oracle.rs:432`, `target.rs:637`, `mysql.rs:273`, `trixdb-server-mysql/tests/wire.rs`, `trixdb-server-tns/tests/backend.rs:18-35`, `examples/serve.rs`, `README.md:86,101`, `AGENTS.md:33`, `review/release/cancel.rs`, `review/review_cases.rs`. No test uses `development_loopback`. Nothing exercises refusal on a real wildcard socket, MySQL catalog grants, or a restricted MySQL user.

**Discriminating tests.** Working: `g04_auth.rs:11`, `network_auth_readonly.rs:121`, `backend.rs:457`. Not discriminating: the `validate_listener_bind` unit test (pure function), `DevCredentials` Debug test.

**Proposed split.**
- **G04-W1 writer A (trixdb-sql core):** `auth.rs`, `session/{account,admission,mod}.rs`, `security.rs`, `password.rs`, `account.rs`, `sysrel/{oracle,mysql}.rs`, tests `g04_auth.rs`, `accounts.rs`. Ticket, lease, credential version, `principal_id`, atomic bootstrap, verifier math behind `Engine::verify_*`. Lands first.
- **Writer B (servers, facade, tnswire):** `trixdb-server-tns/src/{lib,backend}.rs`, `trixdb-server-mysql/src/{lib,session}.rs`, `trixdb/src/lib.rs`, sibling `tnswire` (`credentials.rs`, `backend.rs`, `server.rs`). Carry the ticket, remove `TnsOptions.credentials`, explicit dev-credential and protection-mode rejection, pre-bound facade API, delete the facade bootstrap duplicate, fix docs.
- **Writer C (consumers, docs, after A and B):** `trixdb/tests/network_*.rs`, `z_py_stream.rs`, `acceptance.rs`, difftest `{oracle,target,mysql}.rs`, server tests, `examples/serve.rs`, `README.md`, `AGENTS.md`, `review/release/*`. Provision accounts or explicit dev options; matrix tests (bind mode, credential mode, user type, login result, statement result); isolated-socket loopback negatives.

## Part 3. AUD-C: G06-G07 (all eight IDs REWORK)

**G06 flow.** `main.rs:82 args()`, `parse_args`, `targets()` (`:214`), `compare()` (`:283`), `run::run_group` (`run.rs:441`), `observe` (`:113`), `Conn::run`, `Outcome`; `diff` (`run.rs:309`) yields `Vec<String>`; ledger logic `main.rs:351-410`; exit code `main.rs:416`. Paths under `crates/trixdb-difftest/src`.

**G06.A typed observations.**
- Stringified at source: `target::Outcome::Rows{columns: Vec<(String,&'static str)>, rows: Vec<String>}` (`target.rs:44`) joins cells with `" | "` in `run_embedded` (`target.rs:~255`), `Wire::query` (`~480`), `oracle::outcome/cell` (`oracle.rs:84,123`), `mysql::finish/wire_cell` (`mysql.rs:111,170`). NULL is literal `"NULL"`; bytes are `"0x.."`; `number()` trims zeros so scale and `-0` are lost; column metadata is a family string only.
- `TypedCell`, `RunProfile`, `compare_typed_rows` (`target.rs:774-830`) are dead outside the unit test `g06_typed_tests`; `TypedCell` lacks decimal, date, timestamp, interval; `RunProfile` never constructed; no `Observed`, `Descriptor`, `StateDelta`, `CaseKey`.
- Lossy paths: embedded (`Float64` via `to_string`; `TimestampTz` drops offset; `Decimal` via text; fallback arm `{other:?}`); oracle-rs (`WireValue::Number` text; failed LOB becomes the string `<lob read failed>`); JDBC bridge `java/OracleBridge.java:131-171` collapses to tagged hex text (DATE and TIMESTAMP both `LocalDateTime`); MySQL `wire_cell` uses `from_utf8_lossy`, text protocol without binds and binary with (`mysql.rs:217`).
- State capture `snapshot()` (`run.rs:95`) sorts row strings, clears columns, blanks error messages; own/committed/durable are `SELECT *` text; no index probes.
- `unclock()` (`run.rs:~290`) regex-rewrites any datetime within 60 minutes of now in every cell, including stored data. Unordered comparison is `sorted(Vec<String>)`. Only execute and first fetch are distinguished via `Phase`; no prepare, describe, commit, rollback comparison.
- Global state: `static MYSQL: AtomicBool` (`target.rs:20`) read by `is_mysql()` in `BASELINE()`, `error_label`, `family`, `embedded_value`, `Embedded::new`; set by `set_mysql` in `args()`.
- `tests/selftest.rs` uses authored goldens only; no check for swapped unordered rows, type change, NULL vs text 'NULL', late failure, skipped target.

**G06.B owned references.** `Oracle::new` (`oracle.rs:315`) needs an external server in `TRIXDB_ORACLE` with admin credentials and runs `DROP USER CORPUS CASCADE` (`:329`), guarded only by `TRIXDB_ORACLE_DISPOSABLE=1`; no container lifecycle; no version or NLS provenance (11g vs Free indistinguishable). MySQL is real: `mysql_sandbox.rs` (1079 lines, Fake backend tests), `SUPPORTED_IMAGES` mariadb:11.8, 11.8.9, 12.3, mysql:8.4; `OwnedServer.version`/`image_id` never reach a profile or ledger key. One product per invocation; no run-local profile object; JDBC jar from `TRIXDB_OJDBC_JAR` or hard-coded relative path.

**G06.C mismatch tracking.** Flat ledger of `case` or `case@target` (`main.rs:257`) parsed from the `[target]` prefix of failure messages; no stage or signature. A bare `case` entry suppresses every target (`main.rs:~357`), hiding new failures. `case@target` counts as fixed if the case ran and that target had no failure even if never executed (fails closed). Present: duplicate-target and conflicting-alias validation, explicit `--write-ledger`, ledger-did-not-run detection.

**G06.D variants.** Present: `memory`, `memory-prepared` (fetch 1), fused `memory-unopt` (`Style::Unoptimized`, `target.rs:~100`: cache-off, generic-only, full-decode, base-scan, no-pruning), `Redb` + `durable()`, `MemoryEnv::durable` fork, wire `tns`, `tns-jdbc`, `mysql-wire`. Missing: `poison_decode` never set; `force_merge_join` unused; `PlanControls` not varied independently; wire prepared/text and fetch 1/2/17/large absent (`fetch_more` fixed 1000); no index variant. `gen.rs:60` is a seeded Rng over Oracle-only SQL (cannot run `--dialect mysql`); `--holdout` only renames; no shrinking.

**G06 reusable:** corpus loader/parser (`case.rs`), target and env traits, `MemoryTemplate` forking, MySQL sandbox and tests, `PlanControls` (`controls.rs`), `config_tests` harness-error matrix, exit-code semantics. **Hollow:** typed comparator, profiles, ledger identity, variants, shrinking.

**G07.A baseline.** `bench/src/bin/layer_baseline.rs` cannot compile: line 66 `txn.put(0, ..)?` (`Transaction::put` returns `()`, `txn.rs:1683`); line 109 `session.query_prepared` exists nowhere. Not registered in the README, never run. `Layer` has 3 of 7 spec variants (`OrderedKv`, `Transaction`, `Session`); `Redb`, `RowStore`, `Physical`, `Wire` absent; `OrderedKv` never measured. `Sample` lacks `allocs`, `bytes`, `copied`, `high_water`, `counters`, `seed`, `threads`, `rows`. `sqlite_vs_trixdb.rs` is the real harness (four engines, fixed `SEED`, reversed order per sample, checksums, JSON at `:1284`) but JSON records only seed, quick, sqlite_version, sizes (no git revision, build options, host, isolation, autocommit, durability, ownership). `insert_single` vs `insert_single_read_committed` (`:738-739`) differ only by an unread-back `ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED` (`:286`), which is Oracle's default. `profile_hotpaths.rs:22-70` global `CountingAlloc` is not thread-scoped or wired to the report.

**G07.B spans.** `storage/src/profile.rs` has 11 join phases only, thread-local, gated by `join-profile`. Reusable: `commit_metrics()` (`txn.rs:1045`), `PlanStats`/`plan_stats()` (`controls.rs`, `session/mod.rs:918`), `CoordinatorState` (`txn.rs:581`). None of the ~20 spec spans exist (parse, bind, optimize, lower, instantiate, pin, read gate wait, overlay, key bytes, guards, queue wait, validation, apply, syncs, publication, client encoding); no A/B overhead run.

**G07.C grid.** No grid executor; fixed workloads only (10k and 1M, fixed `mixed_80_20_*`); no beyond-cache, partition, projection, numeric, trigger or index-count axes; no skip records.

**G07.D comparison.** No compare binary, bootstrap CI, percentile reader, missing/corrupt result check; 5% throughput and 10% p99 thresholds unimplemented; no `schema_version` in the main report (`layer_baseline` has 1 but does not compile).

**Valid baseline (decision D5).** `b773fc0` is the exact parent of `62317f4` (G08-G17). It carries G05 prototype claims the record has reopened, has no working layer harness or instrumentation, and its dependency patch is `results/artifacts/tnswire-wire.patch` with the sibling `tnswire` state unrecorded. A valid baseline is a worktree of `b773fc0` plus the one build-only patch plus the repaired bench overlay (bench is a separate workspace, so path dependencies work), black-box layers only (Redb, OrderedKv, Transaction, Session), with a manifest of revision, patch hash, build flags, hardware, seeds, sibling commit. Span comparisons start from the commit that adds hooks.

**Proposed minimal design.**
- G06: `observe.rs` with `Cell` (exact decimal, micros, interval integers), `Descriptor { name, family, precision, scale, nullable }`, `Observed`, `CaseKey`, `ServerBuild` (product, version, image_id, driver, sql_modes, charset, tz, NLS), `Profile` replacing the `AtomicBool`; `Outcome::Rows` carries `Vec<Vec<Cell>>` with a `render` module regenerating legacy text for goldens; producers write cells directly (bridge protocol needs real NUMBER/DATE/TIMESTAMP/INTERVAL/RAW tags); `diff` on `Observed` (sequence, `BTreeMap<Vec<Cell>,usize>` multiset, equal-key groups); delete `unclock`; ledger `case|target|stage|signature` with migration and no bare entries; `Variant` enum of `Style` plus independent `PlanControls` bits, `Fetch(n)`, `Wire{Text,Prepared}`; `shrink.rs` ddmin; `OracleBackend` on the `mysql_sandbox` Backend trait; selftests for type change, NULL vs text, duplicates, skipped target.
- G07: `layers.rs` with full `Sample`, scoped thread-local `CountingAlloc`, one workload per `Layer`; `manifest.rs`; `grid` binary with explicit skips; `compare` binary (alternating order, at least five paired runs, bootstrap CI on paired medians, negative checks); engine spans via a `trixdb-storage::profile` `Span` enum and `span!` macro behind a `spans` feature (clock-free when off), forwarded as `trixdb-sql/spans`, `trixdb-bench/spans`.

**Writer assignments.**
- **G06-W1 core** (`observe.rs`, `render.rs`, `case.rs`, `run.rs`, `target.rs`, `main.rs`, `tests/selftest.rs`): typed model, comparator, ledger v2, selftests; critical path.
- **G06-W2 producers** (`oracle.rs`, `java/OracleBridge.java`, `mysql.rs`; after W1 types): typed cells, JDBC tags, wire text/prepared, fetch sizes.
- **G06-W3 references and generation** (`mysql_sandbox.rs`, new `oracle_sandbox.rs`, `gen.rs`, new `shrink.rs`; parallel with W1).
- **G07-W4 bench** (`bench/src/bin/layer*.rs`, `grid.rs`, `compare.rs`, `manifest.rs`, `bench/README.md`; fully parallel; needs no engine changes for black-box layers).
- **G07-W5 instrumentation** (engine hooks in `crates/trixdb-storage/src/{profile,txn,kv}.rs`, `crates/trixdb-sql/src/{session,planner,executor,rowstore}`; after W4's span schema and after G08 settles ownership; A/B overhead run).
- Order: W1 and W4 now, W3 parallel, W2 after W1's `Cell` merge, W5 after W4. Baseline is produced once W4 passes against the `b773fc0` overlay.

Keys: `crates/trixdb-difftest/src/{main,run,target,oracle,mysql,mysql_sandbox,gen}.rs`, `bench/src/bin/{layer_baseline,sqlite_vs_trixdb,profile_hotpaths}.rs`, `crates/trixdb-storage/src/{profile,txn}.rs`.

## Part 4. AUD-E: G18-G20 (all ten IDs REWORK)

The tnswire sibling has an uncommitted edit in `src/wire.rs`; record its base before sibling work. Only tests for these goals: `crates/trixdb/tests/g18_g20_round3.rs` (one embedded test) and `crates/trixdb-server-mysql/tests/wire.rs` (one round trip).

**G18.A builder and lifecycle.** `crates/trixdb/src/lib.rs`: `DatabaseBuilder` (`:137-165`) exposes only `durability` and `unique_build_budget`; its `Result` is never a validation result. No `Dialect` argument on `session`; `session_with` takes the engine's `SessionConfig`, not a `SessionOptions`. `sync` (`:434`) only calls `Engine::sync`; no `Database::close`; sessions and cursors hold `Engine` Arcs so last-drop teardown (`EngineInner`/`StorageInner` Drop) is deferred.

**G18.B ownership.** Facade re-exports engine internals (`:62-74`): `Session` with full mutable surface (`commit`, `rollback`, `savepoint`, `set_read_only`, `execute_many`), `SessionConfig`, `EngineOptions`, `Execution`, `Outcome`, `QueryCursor`, all of `trixdb_sql::prepared`, `RedbDurability`. No cancellation or typed transaction status exposed. No Send/Sync or compile-fail tests (`assert_send`, `trybuild`, `compile_fail` absent from `crates/`).

**G18.C guards.** `TransactionGuard` (`:170-215`):
- `execute`/`query` pass raw SQL; engine dispatch (`session/execute.rs` ~577-640) runs `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `START TRANSACTION`, `SET TRANSACTION` as session operations; Oracle DDL does `self.commit()` first (~`:760`). Counterexamples: `tx.execute("INSERT ..")`, `tx.execute("CREATE TABLE x(..)")`, `tx.rollback()` returns `Ok` and the insert survives; `tx.execute("COMMIT")` then more inserts while the guard believes it owns the scope.
- `begin` wrong on both dialects: Oracle `SET TRANSACTION READ WRITE` (`execute.rs` ~`:604`) opens no scope, so with `SessionConfig.autocommit` true each statement autocommits; MySQL `START TRANSACTION` (`txn.rs` ~`:153`) implicitly commits pending work.
- `commit` returns `()` (no `CommitReceipt` or ambiguity type); `Drop` discards the `rollback()` result and never invalidates the session. No `Session::transaction()`, `Savepoint`, nesting or `ScopeId`. No tests for unwinding, nesting, early return, wrong-engine statements, ambiguous commit.

**G19.A typed binds.** `Param`, `ValueRef`, `Domain`, `ColumnDesc`, `FromCell`, params macro, `StatementRef` exist nowhere in `crates/`. `Value` (`trixdb-core/types.rs:100`) has no u64 or Date-vs-Timestamp distinction; only `&[Value]` binds (no named, typed NULL, borrowed). Text path accepts extra binds (`binds.len() < arity` at `execute.rs:373,438`) while `execute_prepared_inner` requires exact match.

**G19.B retention and conversion.** No owned-frame retention, slice/array/tuple conversions, column lookup policy or structured conversion error; helpers return `DbError::TypeMismatch(String)`.

**G19.C cardinality.** Only `query_one` and `query_optional` (`lib.rs:218-252`) as free functions returning `(Vec<ColumnMeta>, Row)`; `query_scalar`, `query_optional_scalar`, `next_ref`, owned iterator missing. Preflight by AST variant: `Session::query` (`execute.rs:320`) accepts only `Statement::Query`, so `SHOW` forms are rejected.

**G19.D cursor fetch.** `QueryCursor::fetch` (`prepared.rs:340-406`): `exec.next_into(&mut buf)?` at `:391` returns `Err` and drops rows already in `out` (fetch(100) with row 40 failing loses rows 1-39); no EOF signal (a short batch is ambiguous under a byte limit; `trixdb-server-tns/src/session.rs:275` treats `rows.len() < n` as exhausted, safe only with `usize::MAX`); no hard value cap and byte cost is a fixed estimate (Decimal always 24); `close()` is a no-op. Late-error and short-batch tests missing.

**G20.A connections and workers.** MySQL (`trixdb-server-mysql`): `max_sessions` defaults `None`; refused connections drop silently (no 1040); `prepared: HashMap` unbounded and `next_statement += 1` can overflow; no read/write deadlines; `spawn_blocking` unbounded. TNS: `TnsOptions` hides `max_cursors_per_session` (64), `max_cached_statements`, `max_pending_output_bytes` (4 MiB) in `ServerConfig::default()`. Reusable: one session per connection, no session mutex across awaits.

**G20.B backpressure.** MySQL `STREAM_BATCH_ROWS = 256`, `STREAM_MAX_PENDING_BATCHES = 2` (`session.rs:39-41`) count batches, not bytes (one 16 MB row per batch is about 64 GB). A worker panic drops `tx`, `rx.recv()` returns `None`, and `send()` (`:227-244`) calls `writer.finish()`, so a truncated result looks complete; no explicit EOF vs failure item. Encoders are not compiled per column (`convert.rs:152-214`): `Cell::Int` on an unexpected type silently falls back to text, `Cell::DateTime` mismatch becomes an `io::Error` killing the connection; `TimestampTz` drops offset (`convert.rs:87`); `param_value` maps Date and Datetime both to `Value::Timestamp`. TNS (`session.rs:255-288`): fetches with `usize::MAX` bytes (no byte budget into the engine); cursor moved into `spawn_blocking` and restored afterward, so a dropped future loses it and the next `next_batch` hits `.expect("cursor present outside fetch")`; a late error discards fetched rows. Reusable: tnswire `BufferedCursor::pull_capped` (`server.rs` ~`:1010`) with pending-row retention, 4 MiB cap, oversized-row rule.

**G20.C status, cancel, shutdown.** MySQL OK path uses independent `config().autocommit` and `execution.status.in_transaction` (matches MySQL); row results carry no flags: opensrv-mysql 0.7 emits the terminator with empty status and hardcodes warnings to 0, so `IN_TRANS`/`AUTOCOMMIT` on result sets needs a patched or vendored opensrv. `MutationResult.matched` and `changed` are always `None` (`execute.rs` ~`:1160`, `execute_prepared_inner`) and `warning_count` is 0, so affected-rows and `CLIENT_FOUND_ROWS` cannot be correct. MySQL never uses `session.cancellation()`; disconnect only drops `rx`; `MysqlHandle::stop` aborts tasks, waits 5 s, discards the result, no counts. TNS: `tnswire/server.rs` ~`:675-690` shutdown `cancel_fut` makes the connection future resolve `Ok(())` and `count_outcome` counts it `drained`; `timed_out` counts tasks not engine workers; the engine closure continues on the blocking pool after its future is dropped; `ShutdownReport` has no `outstanding`; `session.lock().unwrap_or_else(into_inner)` keeps using a session after a worker panic. `Request.cancel` (`tnswire/contract.rs`) is unused by `trixdb-server-tns`; cancel goes via `session.cancel()` to a slot-scoped (not generation-scoped) `CancelHandle`, so a late break could hit the next statement.

**Reusable:** `MemoryTemplate`, `Database::open`/`in_memory`, `Engine::sync`, `CancelHandle`, `CursorCancelGuard`, `QueryCursor` deferred-pending-row design, `execute_many`/`BatchFailure`, tnswire `CancelToken` generations, `BufferedCursor`, supervisor `FuturesUnordered` tracking, `ShutdownReport` shape, `max_cursors_per_session`.

**Smallest complete design.**
1. `ColumnDesc { name, data_type, nullable, kind }` in core replaces `ColumnMeta` in place (facade, both servers, TNS describe consume it).
2. `ValueRef<'a>` and `Param<'a>` (`Null(DataType)`, `U64` mapped to Int64 or exact Decimal, zone-carrying).
3. One bind checker against `BindLayout` (named, numbered, repeated).
4. `fetch(FetchLimits{rows: NonZero, bytes, value_cap}) -> Batch{rows, bytes, eof}`; late error held in a `pending_error` slot and delivered after the rows; shared `Value::cost()` in core.
5. `Execution` and `QueryCursor` carry a generation id and a Send `CursorCancel`; `CancelHandle::cancel(gen)` is a no-op for stale generations.
6. `Session::transaction() -> Transaction<'_>` with `commit(self) -> CommitReceipt`, `rollback(self)`, `savepoint(&mut self) -> Savepoint<'_>`; guard owns a `ScopeId`; engine `classify(sql)` returns `TxControl | ImplicitCommitDdl | SessionState | Ordinary` and the guard rejects the first three; `begin` fails if a transaction is active and enforces an explicit scope under autocommit; `Drop` rolls back only an active owned scope and invalidates on failed cleanup; remove `Session` and `prepared` re-exports in favour of facade types.
7. New std-only `trixdb-server-core`: `StreamEvent::{Batch, Eof, Failed}` (a channel closed without `Eof` is an error); byte-weighted `ByteBudget` with `max_queued_bytes` and separate `max_oversize_row`; `WorkerRegistry` (admitted, active, settled, cap, `catch_unwind`); `ShutdownReport{accepted, drained, cancelled, outstanding_workers, timed_out, errors}`; disconnect, timeout and shutdown call `CursorCancel(gen)` then wait for settlement.

**Discriminating tests.** Guard: `CREATE`, `COMMIT`, `START TRANSACTION` rejected and rollback undoes the insert; unwind via `catch_unwind`; begin under autocommit and inside an active transaction. Fetch: late error after prior rows; short batch under byte limit is not EOF; one-row-over-limit makes progress; giant value hits the hard cap. Cardinality: 0, 1, 2 rows on `query_one`/`query_optional`/`query_scalar`; typed NULL; duplicate column names; reused named bind. MySQL: worker panic yields an ERR packet; 1M-row slow reader keeps RSS flat; disconnect mid-value settles the worker and the registry returns to zero; `IN_TRANS` and `AUTOCOMMIT` on result-set and OK terminators; connection and statement caps return 1040 or 1243. TNS: shutdown during a commit reports `outstanding_workers > 0`, not `drained`; dropping the fetch future leaves a recoverable cursor; a late break does not cancel the next statement. Byte fixtures for NULL maps, `TimestampTz` offset, Decimal, embedded zeros.

**Writer assignments.** Freeze first (**G20-W0**): `ColumnDesc`, `Param`, `FetchLimits`/`Batch`, `CursorCancel` and generation, `StreamEvent` and `WorkerRegistry` API, `ShutdownReport`. W0 owns `trixdb-core/src/{types,desc}.rs`, `trixdb-sql/src/{prepared,cancel}.rs`, `session/execute.rs` only for status counters, and new `trixdb-server-core`. Then in parallel: **W1 embedded API** (`crates/trixdb/src/*` new modules, new `trixdb-sql/src/session/classify.rs`, `crates/trixdb/tests`; G18.A-C and G19.A-D); **W2 MySQL** (`crates/trixdb-server-mysql/src/*` and a vendored opensrv patch `finish_with_status` carrying flags and warnings, scoped separately); **W3 TNS** (`crates/trixdb-server-tns/src/*`); **W4 tnswire sibling** (separate repo and review; W3 needs its trait change).

**Required tnswire sibling changes.** Replace `OracleCursor::next_batch(n)` and `is_exhausted` with `fetch(budget) -> Fetched{rows, eof}`; add worker accounting (`BackendSession::settle` or `outstanding`) and fix `drained` counting; add `outstanding_workers` to `ShutdownReport`; honour or remove `Request.cancel`; expose `max_cursors_per_session`, `max_cached_statements`, `max_pending_output_bytes`, write deadline; send an explicit TNS refusal at the session cap; verify `race_break` covers fetch-phase breaks.

## Part 5. AUD-A: G03 and G05 (3A accept with two tests; the rest REWORK)

Read only, working tree at `8edfd1c`; nothing built or run. "Verified" means traced in source; "suspected" means a plausible path not fully confirmed. Paths under `crates/trixdb-sql/src`.

| ID | Verdict |
|---|---|
| 3A | ACCEPT, add two tests |
| 3B, 3C, 3D | REWORK |
| G05.A, G05.B, G05.C | REWORK |

**3A.** `Session::admit` (`session/admission.rs:199`) runs first on every normal route: `execute_parsed_core_with` (`execute.rs:523`), `execute_batch` (`:1363`), MySQL `create_database`/`drop_database` (`mysql_stmt.rs:213,252`), before any commit, namespace write, transaction, sequence draw, lock or rowid. `execute`, `query`, `execute_prepared`, `execute_synthetic`, `execute_many` reach those. Oracle read-only exceptions (NEXTVAL, DDL) match `effects.rs:66-74`. Add: (1) lock witness: after a denied `FOR UPDATE`, a second session can lock the row with NOWAIT; (2) decide `ANALYZE` (`effects.rs:139` refuses it read-only while `DBMS_STATS.GATHER_TABLE_STATS` is allowed at `block.rs:112` and does the same publish).

**3B (verified unless noted).**
1. Nested authorization uses stale grants: `check_privileges` merges pinned objects with live grants (`admission.rs:309-310`) but `authorize_nested` calls `security::authorize(parent.cut, ..)` (`admission.rs:154`) on the pin-time grants. Counterexample: SERIALIZABLE user inserts into `t`, trigger inserts into `aud`, admin revokes INSERT on `aud` after the pin; trigger insert succeeds. Fix: `Authorized` carries the `with_security_of(&live)` view, nested checks reuse it.
2. Stored-function bodies skip authorization: `ReadOnlyHost::query_rows` (`routine.rs:342-373`) plans with no privilege check; no EXECUTE check anywhere in `security.rs`. Counterexample: BOB without SELECT on `scott.emp` runs `SELECT scott.get_sal(1) FROM dual`. Fix per D7.
3. Arity differs between miss and hit: miss requires exact (`execute.rs:480`, `!=`), hit only `<` (`:373,:438`); `parse_statement_cached` caches before the miss check. Counterexample: `execute("SELECT 1 FROM dual WHERE 1=:1", &[1,2])` fails first, succeeds second. Fix: D8.
4. Open transaction after a denied statement: `ensure_txn` (`execute.rs:748`) precedes `authorize` (`:838`); denial rolls back only under effective autocommit (`:846`); Oracle defaults off. Counterexample: denied `DELETE FROM scott.emp` then `SET TRANSACTION READ ONLY` gives ORA-01453. `execute_batch` has the same order (`:1366-1368`). Fix: discard an empty transaction opened by this statement.
5. No vendor evidence for the DDL pre-commit: `execute.rs:761` precommits before the privilege check; `ddl_refused_for_privilege_still_precommits_in_oracle` only comments the claim. `is_ddl()` (`parser.rs:55`) omits `CreateDatabase`, `CreateSchema`, `Analyze` (MySQL path uses `precommit_for_namespace_ddl`).
6. No test of authorization after an RC refresh or restart (code re-authorizes at `execute.rs:836-838`).

**3C.**
- Verified: `drive_insert_batch` and the per-row path share `admit`/`authorize` in `execute_batch` (`:1363-1405`).
- No counter shows which path ran: g03 test `an_authorized_batch_is_admitted_and_authorized_once_on_both_paths` asserts the same event list `[Admitted, Authorized, FirstEffect, Executed]` for both and would pass if the fast path were deleted. Add a compiled-insert-program counter or recorder event; cover the `has_sequence` branch. Mid-batch revoke is untested (`set_batch_observer` unused by g03).
- Defect (verified): batch token not renewed after an RC refresh. `run_admitted` reuses it only for attempt 0 (`execute.rs:836-837`); a per-row restart refreshes the pin (`:1041`); if DDL changed the generation the next row's `authorized.covers()` (`:1879`) fails with `Internal("authorized against a different catalog cut")`. Fails closed with the wrong error. Fix: re-authorize when the row's pin generation differs.
- Defect (verified): the fast path updates no session counters; per-row sets `config.row_count` and `last_insert_id` (`execute.rs:1001-1013`), `drive_insert_batch` neither (and registers no namespace), so state after `execute_many` depends on the path.
- Zero-row and first/middle/last failure positions are fine.

**3D.**
- Trigger and PL/SQL rights: `TriggerHost::run` passes `env.config.user` (`execute.rs:141-146`), invoker rights; the audit-table pattern fails for a user with INSERT only on the base table. Resolved by D7 and G13 (record as deferred to G13 or implement).
- Anonymous blocks and `CALL` route to `execute_block` before classification (`execute.rs:235-241`); safety rests on inner statements using `session.execute` (`block.rs:150`); no EXECUTE check.
- Suspected: DDL inside a trigger body. `authorize_nested` does not reject `changes_schema` or extension DDL, so catalog rows would be written into the user's transaction with no schema admission; commit then fails closed ("catalog writes reached the ordinary commit path") and discards the DML. Unconfirmed that the trigger parser accepts `EXECUTE IMMEDIATE`. Fix: `authorize_nested` rejects schema effects.
- Suspected: DML through a view. `require_view_owner` (`security.rs:431-460`) checks only the owner's SELECT on base tables even for INSERT/UPDATE/DELETE.
- The "nested frame cannot switch off read-only" claim has no discriminating case today.
- Missing tests in `g03_admission.rs`: read-only session or transaction running a PL/SQL block; trigger DML; stored function under a restriction; restricted user with a view or `RETURNING`; MySQL prepared commands (refused as direct-only, acceptable).

**G05 caches found.**

| Cache | Key | Invalidation | Cap |
|---|---|---|---|
| `TextCache.entries` (parsed, usage, `simple_plan`, template) | SQL text | whole-cache wipe at 5 scattered sites; `(sql, generation)` tags on plan and template | 128 entries; "bytes" = `len+512`, counts neither plans nor templates |
| `TextCache.norm_entries` | normalized text | wipe only | 128 entries, 0 bytes counted |
| `Prepared` handle (plan, template, usage) | handle identity | `ContextFingerprint` plus generation equality | none |
| Trigger header cache (`trigger.rs:34`, process-global static) | source text | `clear()` above 1024 entries | count only |
| Regex cache (`expr/oracle.rs:292`, thread-local) | pattern and flags | FIFO | 8 entries |
| MySQL server prepared map (`server-mysql/session.rs:337`) | statement id | on close | unbounded |
| View, routine and PL/SQL parses | none | re-parsed each use | n/a |

The trigger cache is a process-global mutable cache (forbidden by CONTRACT for session semantics); a pure parse cache cannot go stale but has no byte cap.

**G05.A.** The A to B to A schema test passes only because `USE` wipes the cache (`mysql_stmt.rs:85`); Oracle `ALTER SESSION SET CURRENT_SCHEMA` untested. Untested: parameters, join, view, index predicate, zone, format, user variable, `LAST_INSERT_ID`, `ROW_COUNT`, `USER`, `UID`, reset, revoke, same-name drop/recreate. `cross_session_prepared_handle_does_not_inherit_creator_user` is tautological (never calls `prepare`; two sessions have separate caches); `prepared_handle_rejects_wrong_engine_and_context_change` asserts only `is_err()`. No concurrency, barrier, cache on/off, byte-cap or hot-hit test.

**G05.B.**
- Two fingerprints: `ContextFingerprint` (dialect, schema, empty-string policy, two formats) and `DialectFingerprint` (`dialect/mod.rs:97`, no callers). The text cache has none; artifacts are guarded only by a catalog generation integer and manual wipes; no single setter.
- Prepared-handle context not in the key (verified): `ALTER SESSION SET TIME_ZONE` bakes `time_zone_minutes` into templates (`column_read`, `expr/bind.rs:866`) and the simple-plan decision (`simple_plan.rs:387`); `SESSIONTIMEZONE` (`expr/bind.rs:938-950`) and `LAST_INSERT_ID()` (`:880,:1714`) are not `template_uncacheable` (only the text cache is wiped).
- Suspected: package context missing from the text key. `routine::lower_query` depends on `config.routine_package`, `enter_package` (`block.rs:199`) mutates it, templates keyed `(sql, generation)` (`execute.rs:815`); two packages with different sibling `helper`s may reuse the first's bound function.
- Race (verified): `simple_plan_cached` reads live `catalog.generation()` (`prepared.rs:~369`) and `simple_plan` separately pins and compiles against the live catalog, so a plan built on G+1 can be labelled G. Fix: compile on the pinned cut, label with `pinned.generation()` (the template path already does, `execute.rs:810-815,935`).
- Handle validation vs RC refresh: `execute_prepared_inner` checks generation against `self.pinned_catalog` (`execute.rs:1141-1155`) before `run_admitted` refreshes (`:786`). Counterexample: under RC another session creates a table, then `prepare` uses the live catalog and every `execute_prepared` in the open transaction fails "stale". Result metadata is never revalidated after refresh.
- AUTO_INCREMENT wipe: every MySQL INSERT changing the generated id wipes the text cache (`execute.rs:1007-1013`); hot hits never stabilize and counters are lost.
- Byte cap is nominal.

**G05.C.**
- Identity baked in: `USER`, `UID`, `CURRENT_USER`, `SESSION_USER`, `USER()` become literals (`expr/bind.rs:932,:929,:1235,:1818`), unmarked; `ContextFingerprint` has no user and the engine check is `Arc::ptr_eq`. Counterexample: s1 (U1) prepares `SELECT USER, id FROM t`; s2 same engine and schema executes the handle and gets `'U1'` (FROM DUAL template not confirmed). Fix: `RuntimeSlot::User`/`UserId` filled at statement start, or `template_uncacheable`.
- Clock, `@var`, `@@var`, ROW_COUNT already set `template_uncacheable`; no slots or per-execution frame. Counters update per row on the fallback path and not at all on the compiled path (see 3C).
- No typed stale-handle error: wrong engine is `Internal` (`execute.rs:1127`), context mismatch `Unsupported` (`:1132`), stale generation `Internal("stale prepared statement..")` (`:1149`); `DbError` has no variant (links to G09).
- `execute_batch` validates handles after opening the transaction (`:1397`, before any row). MySQL server prepared map is unbounded.

**Writer split.**
1. **G03-W1 admission and rights** (first; owns the shared hot file). Owns `session/admission.rs`, `session/execute.rs`, `effects.rs`, `security.rs`, `routine.rs`, `session/block.rs`, `session/mysql_stmt.rs`, `session/txn.rs`, `session/account.rs`, `tests/suites/g03_admission.rs`. Covers 3B items 1-5, 3C renewal and path counter, 3D nested-DDL rejection, plus the 3A/3B/3C/3D tests.
2. **G05-W1 validity and slots** (starts after G03-W1 merges its `execute.rs` edits). Owns `session/prepared.rs`, crate `prepared.rs`, `dialect/mod.rs` (delete `DialectFingerprint`), `expr/bind.rs`, `planner/bind.rs`, `simple_plan.rs`, `config.rs`, `trigger.rs`, `tests/suites/g05_validity.rs`. One setter and key, pinned-cut compile, user/zone/package context as key or slots, byte caps, typed stale error, bounded server prepared map. Touches `execute.rs` only at ~785-820 and 1001-1013.
3. **G05-W2 independent tests and counters** (after both). Server-mysql/server-tns wire tests; cache on/off comparison; barrier test with DDL between validation and snapshot; cross-session handle test; records the DDL pre-commit vendor evidence.
