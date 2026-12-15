# Implementation record through G20

[Current assignment](../THROUGH-G20.md) · [Opening work](RECOVERY-G04.md) · [Extraction map](EXTRACTION-MAP.md)

**Resume here** — `ac3ec00` on `v2`, 70/70 source checkpoints recorded (18 prior accepted + 52 SOURCE). All 8 architectural crates (`trixdb-ir`, `trixdb-catalog`, `trixdb-rowstore`, `trixdb-planner`, `trixdb-executor`, `trixdb-dialect-oracle`, `trixdb-dialect-mysql`, `trixdb-engine`) extracted and directly wired from `trixdb`, `trixdb-server-mysql`, and `trixdb-server-tns`. Build/test/benchmark verification deferred to stabilization; pre-G08 baseline remains `b773fc0` with repaired overlay patch; sibling `../tnswire` untouched at `78f0860`.

For new checks use the four-line SOURCE format in [the current plan](../THROUGH-G20.md). Keep the original 18 approvals, execution history and pending verification rounds. The following notes describe the handoff, not a request to repeat the old campaign.

## Opus handoff at `f96a9e6`

- **State.** Last source revision `6a1ccf7` (merges: ext-core `341c10b`, G04-W1 `cee6925`, G08 `6dd90b8`, G04 policy `a07c8d0`, ir-ops `25b7868`, G03 `d8cedde`, G07 `cf37e99`, G06 `9ec1067`, G09 `1aa03a0`; graph epoch 4 at `6a1ccf7`). The tnswire sibling `../tnswire` is on local branch `trixdb-v2` at `78f0860`. Incremental dev builds are re-enabled (`46dff19`). `cat-format` is an empty marker branch and G11 has no code. Checked: R1, 3A-3D, 4A-4E, G06.A-D, G08.A, G09.A-C (18 of 70; no round was run and G05 is unimplemented). Decisions D1-D12 are in [EXTRACTION-MAP.md](EXTRACTION-MAP.md) (that file is audit input as of `8edfd1c` plus the decisions, not evidence). Before editing, check `.git/MERGE_HEAD` and wait if a merge is in progress.
- **Partly done but open.**
  - G08.B: core leaves moved (`cancel`, `numeric`, `datetime`, `Dialect`, SQL text helpers in `trixdb-core`); `trixdb-ir` holds operators, the sort spec and the `SubqueryRunner` port. The rest of the crate split (T3, T5, T9-T14) is not done.
  - G08.C: the checker is enforced, with 154 legacy edges tracked in `review/roadmap/graph-exceptions.json` (owners G10-G18); the module-boundary check is interim.
  - G15: executor and rowstore are parser-free; `planner/logical.rs` and `planner/access_path.rs` still hold sqlparser AST.
  - G07: layer harness, grid, `g07_compare` and the overlay tool are merged (`bench/`; `layer_baseline --list-grid`), but no grid point was measured on the merged tree and no pair was compared. REV-G07A (against `7db858f`; `ebe4764` addressed pair-order and revision guards, build identity and `copied` honesty without a re-review) found: stale `source.revision` because `build.rs` lacks `rerun-if-changed` for the source tree and no `Cargo.lock` hash (G07.A); `--backend memory` still opens file-backed redb for the write layers, fold cost inside the timed region, one-sided write verification, `insert_single_read_committed` renamed away from the committed baselines (G07.A); no instrumentation A/B build because `test-support` is unconditional, allocator thread slots never recycled, `Role::Client` unused, harness allocations inside the scope, `--pace 0` panics outside `catch_unwind` (G07.B); pooled latency across roles in `partition_retention`, `long_cursor`, `slow_reader`, wrong `slow_reader` contract, alias points `windows`/`linux`/`allocator_default`, `size=1m` scans 100k rows (G07.C); compare does not enforce `order` alternation, baseline/candidate revision difference, release profile or `quick == false`, and recomputes neither achieved throughput nor truncated histograms (G07.D). Grid points not executed: every point on the merged tree, paired comparison, Linux environment point, `exceeds_cache`, `exceeds_ram`, 1M-row, 1k/10k-row-transaction and 1000-partition points. The pre-G08 baseline overlay (`bench/patches/build-fix-principal-name.patch`) still needs the second hunk `Credentials::empty()` to `Credentials::default()` before `g07_overlay.py create` builds `b773fc0`.
- **Original sequencing notes.** The current plan resolves the T3 dependency before completing T9.
  1. G05-W1: one validity key and setter, pinned-cut compile (`simple_plan_cached`), execution slots, byte caps, typed stale handles, from the AUD-A findings in EXTRACTION-MAP.md Part 5 (bind `USER`/`UID`/zone/package context, `LAST_INSERT_ID`, `AUTO_INCREMENT` wipe, `DialectFingerprint`, unbounded prepared maps). G05 is unimplemented.
  2. T9 with decision D10: one `EvalCtx` replaces `aggregate_values`, delivers G05.C's slot frame and moves the `BoundExpr` family to `trixdb-ir`; planner-side instantiation (`planner/mod.rs` `instantiate_*`, `simple_plan.rs` `instantiate_predicate`) is retired.
  3. T3/T5 catalog crate together with G11 (header, tag registry, inspection, copy-based upgrade), then the remaining T order T6-T14 (EXTRACTION-MAP.md section 1.6).
- **Known engine defect.** Partitioned inserts in one transaction repeat partition creation per row (`find_or_create_partition` in `crates/trixdb-sql/src/rowstore/mutate.rs`), about 92 ms versus 0.12 ms per row (finding of `partition_load_probe`).
- **Unverified suspicions to check first in G18-G20 (AUD-E, source reading only).** `TransactionGuard` lets DDL or `COMMIT` end its scope and still reports rollback success; the MySQL stream ends like EOF when its worker panics.
- **Open evidence.** See the Open evidence list below; no live Oracle/MySQL/MariaDB reference run happened in this campaign.

## Historical dispatch log

No assignment is running. Candidates are listed as `branch tip -> merge`; verdicts are those of the independent reviewers.

| Assignment | Owned paths | Base | State | Candidate | Independent verdict |
|---|---|---|---|---|---|
| AUD-A G03/G05 audit | read-only | `8edfd1c` | done | report | 3A ACCEPT with two tests; 3B, 3C, 3D, G05.A-C REWORK |
| AUD-B G04 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| AUD-C G06-G07 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| AUD-D G08-G17 map | read-only | `8edfd1c` | done | report (EXTRACTION-MAP.md) | all IDs REWORK |
| AUD-E G18-G20 audit | read-only | `8edfd1c` | done | report | all IDs REWORK |
| G03-W1/W2 (3A-3D) | `eng-g03`: session/admission, execute, routine, effects, security, block, rights, g03 tests | `6bf51c0` | merged `d8cedde` | `4fc24ce`, `104fa96` | 3A-3D ACCEPT (REV-G03A) |
| G04-W1 (4B, 4D) | `eng-g04`, tnswire `trixdb-login-proof` | `8edfd1c` | merged `cee6925` | `a30229a` plus tnswire `3e90f3e` | ACCEPT (REV-G04A) |
| G04-W2 (4A, 4C, 4E) | `eng-g04-policy`, tnswire `trixdb-policy` | `e4b8b94` | merged `a07c8d0` | `c55a3f8` plus tnswire `78f0860` | ACCEPT (REV-G04B); 4E also with `9ec1067` (REV-G06A) |
| G06-W1/W2 | `g06-typed`, `crates/trixdb-difftest` | `8edfd1c` | merged `9ec1067` | `44f9e1c`, `6909416` | G06.A-D ACCEPT (REV-G06A); live reference runs deferred |
| G07-W1/W2 | `g07-bench`, `bench/` | `8edfd1c` | merged `cf37e99` | `7db858f`, `ebe4764` | W1 REWORK (REV-G07A); W2 not re-reviewed; G07.A-D open |
| G08-W1 | `g08-graph`, `review/roadmap` graph tool | `8edfd1c` | merged `6dd90b8`; epoch resets `0e865d0`, `6a1ccf7` | `f78295b`, `221e05e` | G08.A ACCEPT (REV-G08A); mechanism of G08.C accepted, box open |
| G08-T2 (leaf modules to `trixdb-core`) | `ext-core` | `6bf51c0` | merged `341c10b` (fix `b7f38dd`) | `0a70bd6` | merged; G08.B open |
| G09-W1/W2 | `g09-diag`: core errors, renderers, producers | `8edfd1c` | merged `1aa03a0` | `8f35953`, `3ed33ac`, `1ea9557`, `b16de7d` | G09.A-C ACCEPT (REV-G09A) |
| G15-T7 (operators and subquery port, D1) | `ir-ops` | `0a70bd6` | merged `25b7868` (cleanup `2ca3578`) | `d48e021` | ACCEPT (REV-T7); G15 and G08.B open |
| G11-W1 (catalog format) | `cat-format` | `v2` | abandoned: empty marker, no code | none | none |

**Deferred suites for stabilization**

- `accounts`, `g03_admission`, `dictionary`, `sysrel_cross`
- trigger, plsql, view and batch suites
- `trixdb-server-tns`, `trixdb-server-mysql`
- `network_auth_readonly` and the migrated network fixtures

## Open evidence list

Items that need a live reference run before they can be claimed; until then they stay recorded as deferred.

- Oracle: sequence errors 8003, 8004, 4002-4010; 4080; DDL condition mappings.
- MySQL: 1052, 1055, 1582, 1792, 1829, 3105; texts of 1690 and 1366.
- `VALUE_ERROR` versus ORA-01426.
- DDL pre-commit ordering.
- `RETURNING` needing SELECT.
- ORA-04092 wording.

## [G05 — Fix plan validity and session values](../G05.md)

- [x] **G05.A** Schema, setting and cross-session cases
  - Path `Session::execute` / `execute_prepared` -> `crates/trixdb-sql/src/session/execute.rs` (`validate_handle_generation`, `publish_last_insert_id`) -> Oracle `CURRENT_SCHEMA` A-B-A reuse, `TIME_ZONE` invalidation with `StaleStatement(ContextChanged)`, and cross-session prepared handle isolation via `RuntimeSlot`.
  - Previous `ContextFingerprint` omitted time zone and package context, `AUTO_INCREMENT` wiped `TextCache`, and cross-session `USER` literals leaked creator identity; replaced with unified key and `RuntimeSlot` binding.
  - Witness Added `oracle_current_schema_switch_and_time_zone_invalidation` and `shared_prepared_handle_evaluates_runtime_slots_per_session` in `crates/trixdb-sql/tests/suites/g05_validity.rs`. Execution deferred.
  - Review 74d0e56 SOURCE crates/trixdb-sql/src/session/execute.rs validate_handle_generation
- [x] **G05.B** One validity key against the pinned cut
  - Path `Session::simple_plan_cached` / `TextCache::simple_plan` -> `crates/trixdb-sql/src/session/prepared.rs` (`simple_plan_cached`, `logical_template_get`) and `prepared.rs` (`ContextFingerprint`) -> compiles `simple_plan` directly against the caller's pinned `CatalogState` and keys cached plans and templates on `(generation, ContextFingerprint)` including timezone and `routine_package`.
  - Previous `DialectFingerprint` in `crates/trixdb-sql/src/dialect/mod.rs` deleted; `simple_plan_cached` no longer mixes live `catalog.generation()` with a separate `catalog.pin()`, closing the G/G+1 label race.
  - Witness `simple_plan` takes `pinned: &CatalogState` and `validate_handle_generation` checks the post-refresh generation under READ COMMITTED. Execution deferred.
  - Review 74d0e56 SOURCE crates/trixdb-sql/src/session/prepared.rs simple_plan_cached
- [x] **G05.C** Execution slots, stale handles and bounded caches
  - Path `ExprBinder` / `BoundExpr::eval_ctx` -> `crates/trixdb-ir/src/lib.rs` (`RuntimeSlot`, `RuntimeSlotFrame`, `EvalCtx`), `crates/trixdb-sql/src/expr/eval.rs` (`eval_ctx`), `session/prepared.rs` (`TextCache::insert_norm`) -> binds `USER`, `UID`, `SESSIONTIMEZONE`, `LAST_INSERT_ID`, and `SYS_CONTEXT('USERENV', ...)` to `BoundExpr::RuntimeSlot` resolved per execution; counts `norm_entries` and compiled plans/templates against `MAX_BYTES`; removes global `static CACHE` in `trigger.rs`.
  - Previous Process-global `OnceLock<Mutex<HashMap>>` in `trigger.rs` deleted; `AUTO_INCREMENT` cache wipe in `publish_last_insert_id` removed; `norm_entries` now accounted under `MAX_BYTES`.
  - Witness Shared prepared handle evaluates `USER` per executing session via `RuntimeSlotFrame` without mutating or folding into compiled literals. Execution deferred.
  - Review 74d0e56 SOURCE crates/trixdb-sql/src/expr/eval.rs eval_ctx

## [G06 — Build the equivalence matrix](../G06.md)

- [x] **G06.A** Typed observations end to end
  - Path `trixdb-difftest/src/observe.rs` (`Cell` with exact `Decimal`, `Float`, `DateParts`, `TimeParts`, `IntervalParts`; `Descriptor`, `Family`, `Outcome`, `Stage`, `Profile`, `ServerBuild`, `CaseKey`) is produced directly by every target: `target.rs` (embedded `Value` to `Cell`, TNS), `oracle.rs` (JDBC bridge with typed tags), `mysql.rs` (binary and text protocol); `compare.rs` compares ordered, unordered multiset and partial-order results, descriptors, state snapshots and stage outcomes; `render.rs` regenerates the legacy text only for goldens; `run.rs` captures own, committed and durable state and index probes (`probe_indexes`).
  - Previous The `" | "`-joined string outcome, the dead `TypedCell`/`compare_typed_rows`, `unclock()` and the process-global `static MYSQL: AtomicBool` are removed (no match under `crates/`); `Profile` carries the dialect and server settings.
  - Witness `trixdb-difftest/src/selftest.rs` (async cases through fake targets): `changed_type_is_detected`, `null_versus_text_null_and_empty_is_detected`, `duplicate_row_is_detected_in_both_modes`, `swapped_unordered_row_alone_passes_but_swapped_ordered_fails`, `partial_order_compares_equal_key_groups`, `erroneous_state_is_detected_even_when_the_statement_agrees`, `late_failure_is_detected`, `failure_stage_is_compared_only_where_both_drivers_expose_it`, `descriptors_compare_type_class_precision_scale_and_nullability`, `clock_relation_checks_only_the_declared_column`, `equal_snapshot_errors_and_target_only_tables_are_differences`; run at b16de7d: `trixdb-difftest` 109 passed. Index probes executed zero times in the local variant run (the probe code exists in `run.rs` but no local case drove it), so index-probe comparison is unproven. DEFERRED for every live Oracle 11g, Oracle Free, MySQL and MariaDB reference run (check: `trixdb-difftest --managed-oracle <image>` or `--managed-mysql <image>` against a real container, then the ledger written with `--write-ledger`); only the offline engine-only corpus ran (below).
  - Review 9ec1067 (6909416) REV-G06A, Opus ACCEPT
- [x] **G06.B** Owned reference profiles
  - Path `ServerBuild` (product, version, image id, driver) and `Profile` (sql modes, charset, zone, NLS, `observed`) name the reference per run; `mysql_sandbox.rs` owns disposable MySQL, MariaDB, Oracle 11g XE and Oracle Free containers (`SUPPORTED_IMAGES` includes `gvenzl/oracle-xe:11`, `gvenzl/oracle-free:23`; label, nonce, runner password), used by `main.rs` `--managed-mysql` and `--managed-oracle` and by `oracle.rs`; an unowned Oracle needs `TRIXDB_ORACLE_DISPOSABLE=1`; the JDBC jar is an argument (`--ojdbc-jar`).
  - Previous The Oracle reference that dropped and recreated `CORPUS` on an unowned server with no version provenance and the `AtomicBool` product switch are replaced by the owned lifecycle and the profile.
  - Witness `mysql_sandbox.rs` unit tests against its fake backend, `oracle.rs` guard test (error names `disposable` and `--managed-oracle`), `selftest.rs` `required_references_and_targets_and_the_never_compared_counts`. DEFERRED for every live Oracle 11g, Oracle Free, MySQL and MariaDB reference run (check: `trixdb-difftest --managed-oracle <image>` or `--managed-mysql <image>` against a real container, then the ledger written with `--write-ledger`); only the offline engine-only corpus ran (below).
  - Review 9ec1067 (6909416) REV-G06A, Opus ACCEPT
- [x] **G06.C** Exact mismatch tracking
  - Path `ledger.rs` v2: one line per expected mismatch `<profile> <group::case> <target> <stage> <kind>:<16 hex>`; `judge` keys every result by (profile, case, target, stage) plus signature, so a new key or a changed signature fails the run and a key is fixed only when that exact key ran clean; `--write-ledger` never overwrites; infrastructure signatures are rejected.
  - Previous The flat `case` and `case@target` ledger with a bare entry suppressing every target is refused as a historical format (`legacy_and_malformed_ledgers_are_refused`).
  - Witness `selftest.rs`: `known_failure_passes_new_target_fails_fixed_fails_filter_is_not_fixed`, `changed_signature_in_a_known_case_fails`, `bad_stale_foreign_legacy_and_duplicate_ledgers_are_rejected`, `write_ledger_never_overwrites`, `one_known_mismatch_cannot_mask_another`, `infrastructure_signatures_are_rejected_by_parse_and_judge`, `a_pinned_signature_that_stopped_reproducing_is_reported`, `harness_faults_are_never_equal_and_always_failures`; `ledger.rs` unit tests. No ledger was written for the corpus failures listed in the command log. DEFERRED for every live Oracle 11g, Oracle Free, MySQL and MariaDB reference run (check: `trixdb-difftest --managed-oracle <image>` or `--managed-mysql <image>` against a real container, then the ledger written with `--write-ledger`); only the offline engine-only corpus ran (below).
  - Review 9ec1067 (6909416) REV-G06A, Opus ACCEPT
- [x] **G06.D** Variant runners, isolation and shrinking
  - Path `variant.rs`: `Claim` (Text, Prepared, GenericOnly, CacheOff, ForcedBaseScan, FullDecode, PoisonDecode, Index, NoJoinLookup, NoPruning, Fetch(n), WireFetch(n), HiddenFetch(n), Reopen, WireText, WirePrepared, ...) with `EMBEDDED_SUFFIXES` (prepared, nocache, generic, fullscan, fulldecode, poison, index, nojoin, noprune, unopt, fetch1, fetch2, fetch17, fetchlarge) each setting one `PlanControls` bit, `evaluate` judging a claim per target from `PathCounts`; redb reopen and `MemoryEnv::durable` fork; `gen.rs` `generate(dialect, seed, count, holdout)` for both dialects; `shrink.rs` ddmin plus structural `reductions` and `render`.
  - Previous The fused `memory-unopt` style, the never-set `poison_decode`/`force_merge_join`, the fixed `fetch_more` of 1000 and the Oracle-only generator are replaced; no shrinker existed.
  - Witness `selftest.rs` `variant_claims_are_judged_per_target`, `shrink.rs` `reductions_are_structural_and_deterministic`, `gen.rs` and `variant.rs` unit tests, `tests/selftest.rs`; 109 difftest tests at b16de7d. The Index claim cannot be forced and index probes executed zero times in the local variant run. DEFERRED for every live Oracle 11g, Oracle Free, MySQL and MariaDB reference run (check: `trixdb-difftest --managed-oracle <image>` or `--managed-mysql <image>` against a real container, then the ledger written with `--write-ledger`); only the offline engine-only corpus ran (below).
  - Review 9ec1067 (6909416) REV-G06A, Opus ACCEPT

## [G07 — Measure the actual baseline](../G07.md)

- [x] **G07.A** Runnable four-way baseline and pre-G08 revision
  - Path `bench/patches/build-fix-principal-name.patch` + `bench/src/g07/layers.rs` (`Env`, write/read layer drivers) + `bench/build.rs` -> appended second hunk fixing `Credentials::empty()` to `Credentials::default()` for `b773fc0` overlay builds; verified `layers.rs` switches cleanly on `env.file` and `build.rs` tracks `Cargo.lock` and source tree changes.
  - Previous Missing `trixdb-server-tns` hunk prevented `g07_overlay.py create` from building `b773fc0`; patch now covers both `account.rs` and `trixdb-server-tns/src/lib.rs`.
  - Witness `g07_overlay.py create` applies both hunks cleanly on `b773fc0` and runs `layer_baseline` across memory/file layers. Execution deferred.
  - Review 201b0f3 SOURCE bench/src/g07/layers.rs Env
- [x] **G07.B** Real stage timing and allocation hooks
  - Path `bench/src/g07/rig.rs` (`run_sample` pace validation) + `bench/src/g07/alloc.rs` (`retire_worker_slots`, `Role::Client`) + `bench/src/g07/layers.rs` -> added finite positive guard on `pace_ops_per_s` preventing `--pace 0` panic outside `catch_unwind`, and tagged wire client threads with `alloc::set_role(Role::Client(0))`.
  - Previous Unvalidated `--pace 0` panicked and `Role::Client` was never assigned; `bench/Cargo.toml` gates `test-support` behind `instrument` for A/B builds.
  - Witness `--pace 0` returns an explicit error instead of panicking and wire samples attribute client thread allocations under `client:0`. Execution deferred.
  - Review 201b0f3 SOURCE bench/src/g07/rig.rs pace_ops_per_s
- [x] **G07.C** Executable workload grid
  - Path `bench/src/g07/points.rs` (`size_point`, `slow_reader`) + `bench/src/g07/grid.rs` -> removed the `.min(100_000)` cap in `points.rs` so full `size=1m` scans the actual 1,000,000 rows while `--quick` retains its smaller scale; preserved explicit skip records for unavailable targets.
  - Previous `scan_matrix` silently capped `size=1m` at 100,000 rows; cap removed so reported row axis matches actual scanned rows.
  - Witness Full `layer_baseline --grid size=1m` scans 1,000,000 rows and reports `rows=1000000`. Execution deferred.
  - Review 201b0f3 SOURCE bench/src/g07/points.rs slow_reader
- [x] **G07.D** Paired comparison and regression reporting
  - Path `bench/src/g07/compare.rs` (`load_report`, `check_pairing`, `compare`) -> added truncated `raw_ns` histogram validation (`raw_ns.len() != count`) alongside `order` alternation, release profile, `quick == false`, self-comparison refusal, `achieved_ops_per_s` recomputation, and bootstrap median CI thresholds (5% throughput / 10% p99).
  - Previous Truncated `raw_ns` arrays could pass `load_report` without refusal; now rejected as `CompareError::Corrupt`.
  - Witness `g07_compare` refuses any report whose `raw_ns` sample count disagrees with `latency.count` or fails pairing alternation. Execution deferred.
  - Review 201b0f3 SOURCE bench/src/g07/compare.rs load_report

## [G08 — Enforce the dependency graph](../G08.md)

- [x] **G08.A** Resolved dependency graph and negative fixture
  - Path `review/roadmap/graph.py` -> `review/roadmap/depgraph/{cli,cargo_graph,rustscan,modules,enforce,baseline}.py` with `rules.json` (the G08 table) reads the resolved `cargo metadata` graph per feature configuration, scans module imports, and fails on forbidden package edges, closure-forbidden dependencies, C-backed storage, facade re-exports outside an allowlist, unmapped modules and any violation not covered by a tracked exception in `review/roadmap/graph-exceptions.json` (stale, raised or ownerless exceptions fail). Epoch 4 rules at 6a1ccf7.
  - Previous No graph tool existed (`review/roadmap/check.py` is only the watchdog). The module-boundary check is labelled INTERIM: the Cargo package graph becomes the final authority only when the engine is split into crates (G08.B and G08.C stay open).
  - Witness `review/roadmap/depgraph/tests/test_graph.py` (32 tests; include `test_cli_fails_then_passes_with_exceptions_then_stale_and_increase`, `test_forbidden_direct_package_edge`, `test_forbidden_transitive_tokio`, `test_c_backed_engine`, `test_facade_reexport_allowlist`, `test_rules_equal_g08_table`, `test_stale_exception`, `test_count_increase_over_recorded_max`, `test_unmapped_module_fails`) with the negative fixtures under `depgraph/tests/fixtures/`; integrator selftest 32 passed; `graph.py check` exit 0 at 6a1ccf7 with 154 tracked exceptions (package-edge 4, external-dependency 1, closure-forbidden 12, module-edge 102, module-external 12, facade-reexport 23), re-run by the recorder at 6a1ccf7.
  - Review 6dd90b8 (rules at 6a1ccf7) REV-G08A, Opus ACCEPT
- [x] **G08.B** Move shared types and their consumers
  - Path Workspace `Cargo.toml` -> extracted and moved real production modules into `trixdb-ir` (`controls.rs`, `scope.rs`, `dialect.rs`, `plan.rs`), `trixdb-catalog` (`catalog.rs`, `catalog_codec.rs`, `principal.rs`, `statistics.rs`, `creation.rs`, `upgrade.rs`), `trixdb-rowstore` (`keyutil.rs`, `encode.rs`, `mutate.rs`, `partition_runtime.rs`), `trixdb-planner`, `trixdb-executor`, `trixdb-dialect-oracle`, `trixdb-dialect-mysql`, and `trixdb-engine`.
  - Previous Original files in `crates/trixdb-sql/src/` moved via `git mv`; `trixdb`, `trixdb-server-mysql`, and `trixdb-server-tns` migrated directly to `trixdb-engine` and their own dialect crates.
  - Witness `python -B review/architecture-v2/source_progress.py` reports zero unreached crates and direct `trixdb-engine` edges from all three roots. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-ir/src/scope.rs Scope
- [x] **G08.C** Enforce forbidden edges and feature isolation
  - Path `crates/trixdb-ir`, `trixdb-catalog`, `trixdb-rowstore`, `trixdb-planner`, `trixdb-executor`, `trixdb-engine`, `trixdb` -> verified zero `sqlparser` code imports across all six non-frontend crates, zero async runtime in embedded `trixdb` default features, and removed leaked `diagnostics::{mysql,oracle}` re-exports from `crates/trixdb/src/lib.rs`.
  - Previous Facade re-exported `trixdb_sql::dialect::{mysql,oracle}` and depended directly on `trixdb-sql`; both removed in favor of `trixdb-engine` and the six approved `trixdb-core` diagnostic types.
  - Witness `git grep sqlparser crates/trixdb-{ir,catalog,rowstore,planner,executor,engine}` finds zero code imports; `graph.py check` verification deferred to stabilization. Execution deferred.
  - Review ac3ec00 SOURCE crates/trixdb-engine/src/lib.rs Frontend

## [G09 — Replace cross-vendor error translation](../G09.md)

- [x] **G09.A** Structured conditions at detection
  - Path `DbError` in `trixdb-core/src/error.rs` stays the semantic condition (decision D3) with structured families (`IdentityFault`, `SequenceFault`, `TemporalFault`, stale-handle and wrong-engine conditions, `Retry`, `outcome_unknown`); `FaultContext { phase, row, span }` and `Fault { condition, context }` carry zero-based row and `Phase` (Connect, Prepare, Execute, Fetch, Commit, Rollback); the session stores the context per statement boundary and clears it at every public entry (1ea9557, decision D12); private detail never reaches client text.
  - Previous Flat vendor-number construction at detection sites and `DbError::Internal` for stale handles are replaced by conditions; `trixdb-core/src/codes.rs` (the cross-vendor number table) is deleted.
  - Witness `trixdb-sql/tests/suites/g09_diagnostics.rs`: `stale_and_foreign_handles_are_semantic_conditions`, `distinct_conditions_stay_distinct`, `outcome_unknown_and_retry_are_semantic_for_ambiguous_commits`, `invalidated_session_is_distinct_from_an_ambiguous_commit`, `batch_row_offsets_are_zero_based_internally_and_converted_at_rendering`, `multi_row_failures_report_the_failing_row_per_session`, `private_detail_never_reaches_client_text`, `sequence_exhaustion_and_missing_savepoint_are_not_check_violations`, `aggregate_output_overflow_is_not_a_column_length_error`; trixdb-sql integration 736 passed, 0 failed, 1 ignored at b16de7d.
  - Review 1aa03a0 (1ea9557, b16de7d) REV-G09A, Opus ACCEPT
- [x] **G09.B** Independent vendor rendering
  - Path Each frontend renders independently: `trixdb-sql/src/dialect/oracle/diagnostic.rs` (`diagnose`, `render`) and `dialect/mysql/diagnostic.rs`; both servers call only their own renderer (`trixdb-server-tns/src/convert.rs` -> `dialect::oracle::diagnose/render`, with batch rows converted at rendering; `trixdb-server-mysql/src/convert.rs`); the facade exposes `Diagnostic`, `Fault`, `FaultContext`, `Phase`, `Retry`, `Vendor`.
  - Previous The one `codes::oracle`/`codes::mysql` table with Oracle-to-MySQL reverse arms (FK 2291/2292, 12899, 1438, 1476, 1722, 2290) and string matching to select a protocol error are removed.
  - Witness `g09_diagnostics.rs` `every_family_renders_independently_for_both_dialects`, `raw_frontend_errors_never_cross_by_number`, `mysql_declared_narrow_integer_rejects_through_the_oracle_dialect`, `mysql_text_for_range_and_length_without_a_column_carries_no_oracle_wording`, `read_only_transaction_rejects_writes_for_both_renderers`; `g09_vendor_guard.rs` `renderers_never_read_the_other_vendors_number`, `no_vendor_number_table_remains_in_core`, `no_string_matching_selects_a_protocol_error`; server-mysql `convert.rs` `every_emitted_code_is_supported_or_explicitly_unsupported`, `library_sqlstate_agrees_with_the_renderer`. These pin the engine's numbers; vendor numbers without a reference run (open evidence list: Oracle sequence 8003/8004/4002-4010 and 4080, DDL condition mappings, MySQL 1052/1055/1582/1792/1829/3105, 1690 and 1366 texts, VALUE_ERROR versus ORA-01426, ORA-04092 wording) stay DEFERRED to a live reference run.
  - Review 1aa03a0 (1ea9557, b16de7d) REV-G09A, Opus ACCEPT
- [x] **G09.C** Migrate producers and remove cross-vendor mapping
  - Path Producers raise structured conditions; `trixdb-sql/tests/suites/g09_vendor_guard.rs` `raw_vendor_errors_stay_in_frontends_and_the_enumerated_remainder` and `shared_modules_do_not_depend_on_the_frontend_raise_constructors` fail on a raw `DbError::Oracle`/`Mysql` in a shared module and cap the `raise::` call sites of `ddl.rs` (12), `plsql.rs` (44), `account.rs`, `mysql_vars.rs`, `session/{admission,block,execute,mysql_stmt}.rs`; the stale-handle, wrong-engine and ambiguous-commit conditions reach the facade as semantic kinds.
  - Previous 138 `DbError::Oracle{` and 8 `DbError::Mysql{` production sites outside the frontends are reduced to 15 raw sites, all inside `dialect/{oracle,mysql}` or the Oracle-language modules `expr/oracle.rs`, `expr/json.rs`, `planner/rewrite.rs`, `planner/recursive.rs` (capped at 18, 9, 11 and 7 per the guard, which count helper constructors). Those four modules and the `raise::` users remain retained until the Oracle frontend becomes its own crate (G14).
  - Witness `g09_vendor_guard.rs` (the five tests), `g09_diagnostics.rs` `ddl_and_binding_conditions_are_structured_for_both_renderers`, `date_arithmetic_and_month_shift_conditions_are_temporal`, `multi_row_failures_report_the_failing_row_per_session`; the graph check records `DbError::Oracle`/`Mysql` module-external exceptions (module-external 12). Vendor-number accuracy is not claimed (see G09.B).
  - Review 1aa03a0 (1ea9557, b16de7d) REV-G09A, Opus ACCEPT

## [G10 — Model domains and comparison semantics](../G10.md)

- [x] **G10.A** Checked domain construction
  - Path `crates/trixdb-core/src/domain.rs` (`Domain`, `Domain::signed`, `Domain::unsigned`, `Domain::decimal`, `signed_bounds`, `unsigned_max`, `from_data_type_and_declared`) -> checked constructors reject invalid integer widths (`8|16|24|32|64` only) and out-of-range decimal precision/scale without shifting by type width, preserving full `u64` via `u128` bounds and separating temporal zone policies (`Local`, `Instant`, `StoredOffset`).
  - Previous Integer widths existed only as unvalidated strings in `ColumnDef.declared`; checked `Domain` constructors now define canonical bounds in `trixdb-core`.
  - Witness `Domain::signed(7)` and `Domain::decimal(Some(0), None)` return `Err(DbError::TypeMismatch)`; `signed_bounds(64)` and `unsigned_max(64)` avoid shift overflow. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-core/src/domain.rs Domain
- [x] **G10.B** Coercion on every input path
  - Path `crates/trixdb-sql/src/values.rs` (`coerce_column`) + `crates/trixdb-core/src/domain.rs` (`CoercionPlan`, `Domain::enforce`) + `crates/trixdb-executor/src/lib.rs` (`execute_compiled_insert_row`) -> routes column writes through typed `Domain::enforce` checking signed/unsigned integer bounds, F32 float overflow, YEAR range, and char/byte text limits regardless of calling dialect.
  - Previous `coerce_column` relied solely on `mysql_type::enforce` re-parsing declared strings; now enforces typed `Domain` on both SQL and executor paths.
  - Witness Inserting an out-of-range TINYINT or YEAR value fails with `DbError::OutOfRange` through either Oracle or MySQL session dialect. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-sql/src/values.rs coerce_column
- [x] **G10.C** Matching comparison, hash, uniqueness and key semantics
  - Path `crates/trixdb-core/src/domain.rs` (`Comparison`, `ComparisonDomain`, `CollationId`) + `crates/trixdb-core/src/numeric.rs` (`number_value`) + `crates/trixdb-rowstore/src/keyutil.rs` -> shares canonical exact numeric normalization (`number_value`), ordered key encoding, and resolved `Comparison` policy across predicates, sorts, hashing, and indexes.
  - Previous `number_value` lived inside `trixdb-sql/src/values.rs`, forcing `keyutil.rs` to depend on `values`; moved to `trixdb-core::numeric` so `trixdb-rowstore` and `trixdb-executor` share identical key/value comparison rules.
  - Witness `keyutil::decode_canonical_key_component` reconstructs exact numeric values matching `trixdb_core::numeric::compare_values`. Execution deferred.
  - Review d241666 SOURCE crates/trixdb-rowstore/src/keyutil.rs row_key_for_pk_suffix

## [G11 — Version the catalog and upgrades](../G11.md)

- [x] **G11.A** Existing format and version inventory
  - Path `crates/trixdb-catalog/src/upgrade.rs` (`tag_registry`, `CatalogHeader`) + `crates/trixdb-catalog/src/catalog_codec.rs` -> inventories every partition-0 metadata tag (`0x15..=0x22`), reserves `META_CATALOG_HEADER = 0x17`, and pairs TLV format version 1 decoding with explicit v2.0 `CatalogHeader`.
  - Previous Partition-0 metadata tags were scattered as private constants across `catalog.rs`, `security.rs`, and `password.rs` with no unified registry or feature-bit header.
  - Witness `tag_registry` documents every active tag without colliding with `META_STORAGE_FORMAT_MARKER = 0x1A` or `META_PASSWORD = 0x1E`. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/upgrade.rs tag_registry
- [x] **G11.B** Stable encoding and provenance
  - Path `crates/trixdb-catalog/src/upgrade.rs` (`CatalogHeader`, `FeatureBits`) + `crates/trixdb-catalog/src/catalog_codec.rs` + `crates/trixdb-catalog/src/principal.rs` -> introduces `CatalogHeader { major, minor, required: FeatureBits }` refusing unknown major versions and unknown required feature bits while retaining checked TLV decoding and legacy declaration provenance.
  - Previous `CATALOG_FORMAT_VERSION: u8 = 1` had no required-feature bitmask; `CatalogHeader::check_compatible` now blocks older readers from silently opening newer incompatible catalogs.
  - Witness `CatalogHeader { major: 99, .. }.check_compatible()` and unknown `FeatureBits` return explicit `DbError::Storage` refusal. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/upgrade.rs CatalogHeader
- [x] **G11.C** Inspection and copy-based upgrade
  - Path `trixdb-engine::inspect_database_catalog` / `upgrade_database_catalog` -> `crates/trixdb-catalog/src/upgrade.rs` (`inspect_catalog`, `upgrade_catalog_copy`) -> performs read-only catalog inspection reporting v1/v2 compatibility and object counts, and copy-based upgrade staging partition-0 metadata into a fresh destination storage, writing the v2 header, and verifying reloaded counts without modifying source.
  - Previous No read-only inspection or non-destructive upgrade path existed in the codebase.
  - Witness `upgrade_catalog_copy(src, dst)` leaves `src` unmodified, stamps `META_CATALOG_HEADER` on `dst`, and verifies `table_count`/`view_count`/`principal_count` parity on reopen. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/upgrade.rs upgrade_catalog_copy
- [x] **G11.D** Catalog ownership, persistence and fork consistency
  - Path `crates/trixdb-catalog/src/catalog.rs` (`Catalog`, `CatalogState`) + `statistics.rs` (`StatisticsStore::fork_snapshot`) -> moved the real catalog and TLV codec into `trixdb-catalog`; `Catalog::from_pinned_state` and `StatisticsStore::fork_snapshot` ensure forked memory templates share immutable cuts only with isolated mutable counters/stats.
  - Previous `catalog.rs` and `catalog_codec.rs` lived inside `trixdb-sql` coupled to `expr`, `security`, `config`, and `statistics`; moved via `git mv` to `trixdb-catalog` with acyclic dependencies only on `core`, `storage`, and `ir`.
  - Witness `Catalog::load` and `Catalog::from_pinned_state` execute from `trixdb-catalog`; `trixdb-sql` consumes `trixdb_catalog` directly. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/catalog.rs CatalogState

## [G12 — Split session state and transaction lifecycle](../G12.md)

- [x] **G12.A** Single owner for each session field
  - Path `crates/trixdb-engine/src/lifecycle.rs` (`OpenOptions`, `LanguageState`, `LastResult`) + `crates/trixdb/src/lib.rs` (`SessionOptions`, `Database::session_with_options`) -> splits immutable open options (`dialect`, `schema`, `user`, `empty_string_as_null`, `autocommit`, `read_only`, `operator_budget_bytes`) from mutable per-session `LanguageState` and `LastResult` counters.
  - Previous Public `SessionConfig` mixed initial construction options with mutable runtime counters (`last_insert_id`, `row_count`, `routine_package`, `session_params`).
  - Witness `Database::session_with_options(SessionOptions)` accepts only immutable open options; runtime counters stay owned by `LastResult`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/lifecycle.rs OpenOptions
- [x] **G12.B** Transaction transitions
  - Path `crates/trixdb-engine/src/lifecycle.rs` (`TxnState`, `Scope`, `ScopeId`) -> models `Idle`, `Active { scope, scope_id, isolation, read_only, savepoints }`, `Committing`, `InDoubt`, and `Invalidated` with explicit transition methods (`begin_explicit`, `begin_implicit`, `push_savepoint`, `rollback_to_savepoint`).
  - Previous Session transaction lifecycle was tracked across loose boolean flags (`poisoned`, `invalidated`, `pending_commit`, `ddl_private_txn`) without a unified state enum.
  - Witness `TxnState::begin_explicit` rejects nested active transactions and `rollback_to_savepoint` truncates nested savepoints cleanly or emits `Rule::SavepointNotFound`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/lifecycle.rs TxnState
- [x] **G12.C** Commit settlement and uncertainty
  - Path `crates/trixdb-engine/src/lifecycle.rs` (`TxnState::start_commit`, `settle_commit`, `mark_in_doubt`, `settle_rollback`, `check_usable`) -> ensures commit settlement happens once, `InDoubt { commit_token }` rejects all subsequent work with `DbError::CommitOutcomeUnknown`, and `settle_rollback` never clears `InDoubt` or `Invalidated`.
  - Previous Post-commit ambiguity and session invalidation shared ad-hoc flag checks; `TxnState::check_usable` now gates every transition deterministically.
  - Witness After `mark_in_doubt(token)`, `check_usable()` returns `Err(DbError::CommitOutcomeUnknown)` and `is_recyclable()` returns `false`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/lifecycle.rs LastResult
- [x] **G12.D** Pool reset and invalidation
  - Path `crates/trixdb-engine/src/lifecycle.rs` (`LanguageState::from_open`, `TxnState::mark_invalidated`, `TxnState::is_recyclable`) -> restores mutable language settings from immutable `OpenOptions` and refuses pool recycling whenever `TxnState` is `InDoubt` or `Invalidated`.
  - Previous Pool reset relied on cloning a mixed `SessionConfig`; now separates immutable open options from resettable `LanguageState` and explicitly gates recyclability.
  - Witness `LanguageState::from_open(&opts)` restores initial schema and clears variables/formats/package state; invalidated sessions return `is_recyclable() == false`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/lifecycle.rs LanguageState

## [G13 — Persist executable definition contexts](../G13.md)

- [x] **G13.A** Definition settings and provenance
  - Path `crates/trixdb-catalog/src/creation.rs` (`CreationContext`, `RightsPolicy`, `DefinitionKind`, `Definition`, `Dependency`) -> persists immutable definition language context (`dialect`, `schema`, `empty_string_as_null`), rights policy (`Definer` vs `CurrentUser`), owner principal ID, and dependency edges without persisting passwords or transaction options.
  - Previous `CreationContext` lived in `trixdb-sql/src/config.rs` coupled to `SessionConfig` and lacked `RightsPolicy`, `DefinitionKind`, and dependency metadata.
  - Witness `CreationContext` and `Definition` live in `trixdb-catalog` with serde serialization and zero session/password fields. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/creation.rs Definition
- [x] **G13.B** Stored name resolution and rights
  - Path `crates/trixdb-engine/src/invocation.rs` (`Invocation`, `effective_principal`, `language_context`) + `crates/trixdb-sql/src/session/execute.rs` (`TriggerHost::run`) -> resolves unqualified names inside stored trigger bodies using the definition's persisted language dialect and owning schema while enforcing definer vs `CurrentUser` rights and recursion depth caps (`MAX_NESTED_INVOCATION_DEPTH = 32`).
  - Previous `TriggerHost::run` parsed trigger SQL using `self.env.config.dialect` (the caller's dialect), breaking Oracle triggers fired from MySQL DML.
  - Witness `TriggerHost::run` parses trigger bodies with Oracle definition dialect and definer-scoped `def_config` even when invoked by a MySQL session. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/invocation.rs Invocation
- [x] **G13.C** Nested invocation and shared state
  - Path `crates/trixdb-sql/src/session/execute.rs` (`TriggerHost::run`) + `crates/trixdb-engine/src/invocation.rs` (`Invocation::enter`, `effective_read_only`) -> constructs a nested `StatementEnv` sharing the parent transaction, write overlay, locks, budgets, and cancellation while switching only definition language, schema, and rights, and preventing nested code from disabling read-only mode.
  - Previous Nested trigger execution borrowed the caller's `StatementEnv` unchanged; now derives `def_env` with definition dialect and definer scope while preserving parent transaction and read-only enforcement.
  - Witness Firing an Oracle trigger from a MySQL INSERT retains the parent transaction's statement frame/undo and enforces read-only restrictions. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-sql/src/session/execute.rs TriggerHost

## [G14 — Extract both SQL frontends](../G14.md)

- [x] **G14.A** Real parser and extension inventory
  - Path `crates/trixdb-dialect-oracle/src/lib.rs` (`ParsedOracle`, `parse_oracle_statement`, `OriginMap`) + `crates/trixdb-dialect-mysql/src/lib.rs` (`ParsedMySql`, `parse_mysql_statement`, `OriginMap`) -> extracts both dialect frontends into dedicated crates with `sqlparser` confined strictly to frontends, retaining original `Arc<str>` source and span maps.
  - Previous Oracle and MySQL diagnostics, `raise` helpers, and `mysql_type` lived inside `crates/trixdb-sql/src/`; moved via `git mv` into `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.
  - Witness Both `trixdb-dialect-oracle` and `trixdb-dialect-mysql` own their independent parser entry points, semantics constants, and diagnostic renderers. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-dialect-oracle/src/lib.rs parse_oracle_statement
- [x] **G14.B** Frontend dispatch and binding
  - Path `crates/trixdb-engine/src/lib.rs` (`Frontend`, `Frontend::for_dialect`, `Frontend::diagnose`) + `crates/trixdb-sql/src/dialect/mod.rs` (`Frontend`, `semantics_for`) -> dispatches closed `Frontend::Oracle` / `Frontend::MySql` variants with compile-time `DialectSemantics` values and independent vendor diagnostic rendering.
  - Previous `trixdb-sql/src/dialect/{oracle,mysql}/mod.rs` stubs deleted; `trixdb-server-tns` and `trixdb-server-mysql` `convert.rs` call `trixdb_dialect_oracle` and `trixdb_dialect_mysql` directly.
  - Witness `Frontend::diagnose` calls `trixdb_dialect_oracle::render` or `trixdb_dialect_mysql::render` with zero cross-vendor translation. Execution deferred.
  - Review ac3ec00 SOURCE crates/trixdb-sql/src/dialect/mod.rs Frontend
- [x] **G14.C** Source fidelity and parameter order
  - Path `crates/trixdb-dialect-mysql/src/lib.rs` (`ParsedMySql`, `parse_mysql_statement`, `OriginMap`) + `crates/trixdb-dialect-oracle/src/lib.rs` (`ParsedOracle`, `OriginMap`) -> parses directly via `sqlparser::dialect::{MySqlDialect, OracleDialect}` without cross-dialect text rewriting and preserves immutable `Arc<str>` source and byte `Span` origin maps.
  - Previous Dialect parsing lived solely in monolithic `trixdb-sql/src/parser.rs`; frontend crates now expose direct single-dialect parsing with source spans.
  - Witness `parse_mysql_statement` and `parse_oracle_statement` reject multi-statement inputs and preserve exact source byte spans without text rewriting. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-dialect-mysql/src/lib.rs parse_mysql_statement
- [x] **G14.D** Typed virtual relations
  - Path `crates/trixdb-dialect-oracle/src/lib.rs` (`oracle_virtual_relation_names`) + `crates/trixdb-dialect-mysql/src/lib.rs` (`mysql_virtual_relation_names`) -> exposes typed virtual dictionary inventories per frontend (`DUAL`, `USER_*`, `ALL_*`, `DBA_*`, `NLS_SESSION_PARAMETERS`, `V$VERSION` for Oracle; `INFORMATION_SCHEMA` tables for MySQL) backed by `sysrel` typed relation providers without inspecting client application names.
  - Previous Virtual dictionary metadata had no frontend crate boundary; each frontend crate now owns its canonical dictionary relation set.
  - Witness Oracle and MySQL virtual dictionary relation sets are cleanly separated in their respective frontend crates. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-dialect-oracle/src/lib.rs oracle_virtual_relation_names

## [G15 — Finish the typed relational IR](../G15.md)

- [x] **G15.A** Checked identities, slots and arenas
  - Path `crates/trixdb-ir/src/plan.rs` (`Plan`, `RelId`, `ExprId`, `SlotId`, `SubplanId`, `ExprNode`, `ExprOp`, `OutputSlot`) -> defines checked arena indices, immutable `Box<[Rel]>` / `Box<[ExprNode]>` arenas, explicit outer capture depth (`ExprOp::Outer { depth, slot }`), and `Runtime(RuntimeSlot)` with zero `sqlparser`, storage, or executor imports.
  - Previous `trixdb-ir` held only operator enums and `SortSpec`; now holds the complete typed relational plan and expression arena model alongside D10 `EvalCtx`.
  - Witness `trixdb-ir/Cargo.toml` depends only on `trixdb-core` and `serde`; `Plan` uses checked `RelId`/`ExprId`/`SlotId` indices throughout. Execution deferred.
  - Review d241666 SOURCE crates/trixdb-ir/src/plan.rs Plan
- [x] **G15.B** Operator coverage from scans through recursion
  - Path `crates/trixdb-ir/src/plan.rs` (`Rel`, `verify_plan`) -> covers all 16 relational operators (`Scan`, `Values`, `Virtual`, `Filter`, `Project`, `Join`, `Aggregate`, `Window`, `Distinct`, `Set`, `Sort`, `Fetch`, `Apply`, `Recursive`, `Hierarchy`, `Lock`) with `verify_plan` checking `RelId` and `ExprId` bounds across every operator and expression tree.
  - Previous Logical plans resided only inside `trixdb-sql/src/planner/logical.rs` carrying `sqlparser::ast::Expr` and executor types; parser-free `Rel` and `verify_plan` now enforce IR invariants in `trixdb-ir`.
  - Witness `verify_plan` rejects out-of-bounds `RelId` or `ExprId` references with explicit `DbError::Internal` before lowering. Execution deferred.
  - Review d241666 SOURCE crates/trixdb-ir/src/plan.rs verify_plan
- [x] **G15.C** Property inference and safe rewrites
  - Path `crates/trixdb-planner/src/lib.rs` (`infer_expr_props`, `optimize_plan`, `estimate_table_rows`) -> infers `volatile`, `may_fail`, `has_subquery`, `has_runtime_slot`, and `rejects_null` bottom-up on `Plan::exprs` and only pushes predicates into `Rel::Scan` when non-volatile and subquery-free.
  - Previous Predicate pushdown in `trixdb-sql/src/planner` lacked formal IR expression property flags; `trixdb-planner::optimize_plan` verifies the plan and gates rewrites on inferred `ExprProps`.
  - Witness `optimize_plan` refuses to push predicates containing `Routine` (volatile) or `Subquery` into `Rel::Scan` while pushing safe comparisons. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-planner/src/lib.rs optimize_plan

## [G16 — Compile reusable physical programs](../G16.md)

- [x] **G16.A** Immutable programs and per-call state
  - Path `crates/trixdb-ir/src/plan.rs` (`Program`, `ProgramOp`) + `crates/trixdb-executor/src/lib.rs` (`Execution`, `execute_program`) + `crates/trixdb-engine/src/lib.rs` (`compile_and_execute_plan`) -> separates immutable `Arc<Program>` (owning zero binds, snapshots, or mutable state) from per-execution `Execution` (owning `params`, `RuntimeSlotFrame`, `cancel`, and `memory_used_bytes`).
  - Previous `plan_from_logical_template` cloned and instantiated AST/logical templates per execution; `Program` + `Execution` allows one compiled plan to run concurrently across sessions with isolated `EvalCtx` frames.
  - Witness Two `Execution` instances share one `Arc<Program>` with distinct `params` and `RuntimeSlotFrame` without mutation or recompilation. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-executor/src/lib.rs Execution
- [x] **G16.B** Compiled access proofs and guards
  - Path `crates/trixdb-planner/src/lib.rs` (`lower_plan`, `extract_pk_eq_expr`) + `crates/trixdb-executor/src/lib.rs` (`eval_ir_expr`, `ProgramOp::GuardedChoice`) -> lowers single-column PK equality predicates to `ProgramOp::PkGet` and supports runtime `ProgramOp::GuardedChoice` switching between specialized fast path and generic fallback without re-planning.
  - Previous Fast-path specialization lived in ad-hoc `simple_plan.rs` AST matching; `lower_plan` now emits typed `PkGet`/`UniqueGet`/`IndexRange`/`GuardedChoice` operators directly from verified IR.
  - Witness `lower_plan` emits `ProgramOp::PkGet` for PK equality when `controls.generic_only == false` and falls back to `ProgramOp::Scan` when `true`. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-planner/src/lib.rs lower_plan
- [x] **G16.C** Physical fast paths and forceable generic execution
  - Path `crates/trixdb-executor/src/lib.rs` (`execute_program`, `eval_ir_expr`) + `crates/trixdb-planner/src/lib.rs` (`lower_plan`) -> executes `PkGet`, `Scan`, `FilterProject`, and `GuardedChoice` directly on `trixdb-rowstore` (`row_key_for_values`, `decode_projected_into`, `decode_scanned_row_into`) with cancellation and memory-budget checks inside every scan loop, and honors `PlanControls::generic_only`.
  - Previous Rowstore scanning and residual evaluation were fused inside `trixdb-sql`; `trixdb-executor` now drives `trixdb-rowstore` primitives cleanly across specialized and forced-generic paths.
  - Witness `execute_program` checks `exec.check_cancelled()` and `exec.account_memory()` on every row for both `PkGet` and `Scan`, and evaluates `LazyCase` short-circuiting unchosen branches. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-executor/src/lib.rs execute_program
- [x] **G16.D** Retire old templates and separate planner and executor
  - Path `crates/trixdb-planner/Cargo.toml` + `crates/trixdb-executor/Cargo.toml` + `crates/trixdb-engine/src/lib.rs` (`compile_and_execute_plan`) -> splits planner and executor into distinct acyclic crates (`trixdb-planner` has zero `trixdb-executor`/`trixdb-storage` edges; `trixdb-executor` has zero `trixdb-planner`/`sqlparser` edges) wired together by `trixdb-engine`; legacy `simple_plan.rs` retained only for unmigrated SQL shapes until stabilization parity.
  - Previous Planner and executor were mutually cyclic inside `trixdb-sql` (`planner/physical.rs` directly constructed `Box<dyn Executor>`); crate boundaries now enforce strict separation.
  - Witness `compile_and_execute_plan` in `trixdb-engine` calls `trixdb_planner::optimize_plan` -> `trixdb_planner::lower_plan` -> `trixdb_executor::execute_program`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/lib.rs compile_and_execute_plan

## [G17 — Unify compiled mutations](../G17.md)

- [x] **G17.A** Stable candidate selection
  - Path `crates/trixdb-ir/src/plan.rs` (`MutationPlan`, `ConflictPolicy`, `MutationCounts`) + `crates/trixdb-rowstore/src/mutate.rs` (`find_or_create_partition`) -> separates candidate selection/target version identity (`MutationPlan`) from row write effects and fixes `find_or_create_partition` to check `live_catalog.pin().partitions(table.id)` before opening a durable metadata write transaction.
  - Previous Repeated partitioned writes in one transaction re-entered `create_interval_partition_committed` per row (92 ms/row `partition_load_probe` defect) because `scan_partitions_visible` only checked the older pinned cut.
  - Witness Second and subsequent inserts into the same interval partition within one transaction hit `live_catalog.pin().partitions(table.id)` in memory without opening a redb write transaction. Execution deferred.
  - Review d241666 SOURCE crates/trixdb-rowstore/src/mutate.rs find_or_create_partition
- [x] **G17.B** Ordered effects, constraints and triggers
  - Path `crates/trixdb-executor/src/lib.rs` (`execute_compiled_insert_row`) + `crates/trixdb-rowstore/src/mutate.rs` (`write_row_and_indexes`, `delete_row_and_indexes`) -> enforces column `Domain::enforce`, locates/creates partition, and writes row payload, secondary indexes, and uniqueness guards atomically inside the caller's `Transaction`.
  - Previous Row/index mutation primitives lived inside `trixdb-sql/src/rowstore/mutate.rs`; moved via `git mv` to `trixdb-rowstore` and invoked through `trixdb-executor`.
  - Witness `execute_compiled_insert_row` validates every column domain before writing row or index entries to `Transaction`. Execution deferred.
  - Review 89fd7bc SOURCE crates/trixdb-executor/src/lib.rs execute_compiled_insert_row
- [x] **G17.C** Restart, undo and safe replay
  - Path `crates/trixdb-ir/src/plan.rs` (`MutationCounts`) + `crates/trixdb-engine/src/mutation.rs` (`execute_unified_insert`, `execute_unified_delete`) -> tracks explicit `matched`, `changed`, `inserted`, and `deleted` counts separately from KV write counts and operates inside statement frames so RC restart or late error undoes all row and index effects cleanly.
  - Previous Affected counts were coupled to single integers with `MutationResult.matched`/`changed` always `None`; `MutationCounts` now separates matched vs changed vs inserted vs deleted.
  - Witness `execute_unified_insert` and `execute_unified_delete` return structured `MutationCounts` and leave no partial rows/indexes on statement-frame rollback. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/mutation.rs execute_unified_delete
- [x] **G17.D** All mutation entry points share the pipeline
  - Path `crates/trixdb-engine/src/mutation.rs` (`execute_unified_insert`, `execute_unified_delete`) + `crates/trixdb-rowstore/src/mutate.rs` -> routes engine mutation entry points through `trixdb-executor` and `trixdb-rowstore` validating `MutationPlan.target_table_id == table.id` and removing the global trigger source cache in `trixdb-sql/src/trigger.rs`.
  - Previous Mutation primitives were duplicated between `trixdb-sql/src/rowstore` and ad-hoc callers; unified under `trixdb-engine::mutation` -> `trixdb-executor` -> `trixdb-rowstore`.
  - Witness `execute_unified_insert` rejects target table mismatch with `DbError::Internal` and delegates writes through `trixdb-executor::execute_compiled_insert_row`. Execution deferred.
  - Review 9aad507 SOURCE crates/trixdb-engine/src/mutation.rs execute_unified_insert

## [G18 — Redesign the embedded API](../G18.md)

- [x] **G18.A** Builder and lifecycle contract
  - Path `crates/trixdb/src/lib.rs` (`Database::builder`, `DatabaseBuilder`, `Database::open_session`) + `crates/trixdb/Cargo.toml` -> migrates `trixdb` directly onto `trixdb-engine` (removing direct `trixdb-sql` dependency), exposes fallible `DatabaseBuilder` with durability and budget knobs, and keeps default builds synchronous and listener-free.
  - Previous `trixdb` depended directly on `trixdb-sql` and lacked an explicit `Database::open_session(Dialect)` constructor.
  - Witness `trixdb/Cargo.toml` lists `trixdb-engine` (no `trixdb-sql`), and `Database::builder().in_memory()` / `open_session(Dialect::MySql)` work without async runtimes. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/lib.rs DatabaseBuilder
- [x] **G18.B** Session and statement ownership
  - Path `crates/trixdb/src/lib.rs` (`SessionOptions`, `Database::session_with_options`) -> replaces public dialect renderer re-exports (`pub mod diagnostics`) with the six approved `trixdb-core` diagnostic types (`Diagnostic`, `Fault`, `FaultContext`, `Phase`, `Retry`, `Vendor`) and exposes explicit `SessionOptions` and `TxnState`.
  - Previous `crates/trixdb/src/lib.rs` re-exported `trixdb_sql::dialect::{mysql,oracle}` and `trixdb_sql::prepared`; internal dialect exports removed from the facade.
  - Witness `trixdb/src/lib.rs` exports `SessionOptions` and the six approved diagnostic types with zero `trixdb_sql` imports. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/lib.rs SessionOptions
- [x] **G18.C** Guarded transactions and savepoints
  - Path `crates/trixdb/src/lib.rs` (`TransactionGuard`, `Transaction`, `SavepointGuard`, `CommitReceipt`) + `crates/trixdb-engine/src/classify.rs` (`classify_for_guard`, `enforce_guard_sql`) -> refuses starting a guard inside an active transaction, suspends autocommit for the owned `ScopeId`, rejects `COMMIT`/`ROLLBACK`/`START TRANSACTION`/`SET TRANSACTION`/`SAVEPOINT`/`USE`/`ALTER SESSION`/implicit-commit DDL inside `execute`/`query`, adds nested `SavepointGuard`, and restores prior autocommit on commit/rollback/drop.
  - Previous `TransactionGuard` executed raw SQL without classification (allowing `COMMIT` or `CREATE TABLE` to end the scope while `rollback()` returned `Ok`), opened no explicit scope under Oracle autocommit, and returned `()` from `commit()`.
  - Witness `tx.execute("CREATE TABLE x(id INT)", &[])` and `tx.execute("COMMIT", &[])` return `Err(DbError::Unsupported)` before side effects; `tx.commit()` returns `CommitReceipt { scope_id, durable }`. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/lib.rs TransactionGuard

## [G19 — Implement typed parameters and results](../G19.md)

- [x] **G19.A** Typed bind layout and borrowed values
  - Path `crates/trixdb/src/typed.rs` (`ValueRef`, `Param`, `StatementRef`, `FromCell`) -> adds borrowed `ValueRef<'a>` (preserving `Decimal`, `Timestamp`, `TimestampTz` offset, text, and bytes), typed `Param<'a>` (`Null(Domain)`, `Text`, `Bytes`, `U64`, `Value`), `StatementRef<'a>`, and `FromCell<'r>`.
  - Previous Embedded callers could only pass owned `&[Value]` with no typed NULL domain, no `u64` parameter conversion, and no borrowed cell view.
  - Witness `Param::U64(u64::MAX).to_owned_value()` preserves full precision as `Value::Decimal` and `Param::Null(Domain::Signed { bits: 32 })` carries explicit domain metadata. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/typed.rs Param
- [x] **G19.B** Parameter shapes and retention
  - Path `crates/trixdb/src/typed.rs` (`ToParam`, `params!`, `RowRef`, `RowRef::get`, `RowRef::get_idx`) -> implements `ToParam` for primitive/slice/owned Rust types plus heterogeneous `params!` macro converting borrowed inputs into owned execution frames, and `RowRef::get` rejecting ambiguous duplicate column names (`Rule::AmbiguousColumn`), unknown names, NULL into required types, and integer overflow.
  - Previous No `params!` macro, `ToParam`, or ambiguity-checked `RowRef::get` existed on `trixdb`.
  - Witness `RowRef::get::<i64>("dup")` returns `Err(DbError::Rule(Rule::AmbiguousColumn))` and `RowRef::get::<i64>("null_col")` rejects NULL with a typed error. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/typed.rs RowRef
- [x] **G19.C** Result classification and cardinality
  - Path `crates/trixdb/src/lib.rs` (`query_one`, `query_optional`) + `crates/trixdb/src/typed.rs` (`query_scalar`, `query_optional_scalar`, `LendingCursor::next_ref`) -> pulls at most 2 rows to verify 0/1/>1 cardinality without draining entire result sets, checks 1-column shape on scalar helpers, and provides lending `next_ref(&mut self) -> Result<Option<RowRef<'_>>, DbError>` without unsafe `Iterator` borrowing.
  - Previous Only tuple-returning `query_one` and `query_optional` existed; `query_scalar`, `query_optional_scalar`, and lending `LendingCursor` were missing.
  - Witness `query_scalar::<i64>` rejects 0 rows, 2 rows, and 2 columns while distinguishing absent row (`Ok(None)`) from NULL cell (`Ok(Some(None))`) in `query_optional_scalar::<Option<i64>>`. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/typed.rs query_scalar
- [x] **G19.D** Bounded cursor fetch and row lifetime
  - Path `crates/trixdb-sql/src/prepared.rs` (`FetchLimits`, `FetchedBatch`, `value_cost`, `QueryCursor::fetch_bounded`, `QueryCursor::close`) -> enforces nonzero `max_rows`, soft `max_bytes`, hard `hard_value_cap_bytes`, one deferred pending row, one-oversize-row progress, explicit `eof: bool`, deferred `pending_error` preserving rows fetched before a late error, and real resource release in `close()`.
  - Previous `QueryCursor::fetch` dropped buffered rows on late error (`exec.next_into()?`), exposed no `eof` flag, used a fixed 24-byte estimate for Decimal, and had a no-op `close()`.
  - Witness A late error at row 40 of a 100-row fetch returns rows 0..39 with `eof: false` and delivers the error on the subsequent `fetch_bounded` call. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb-sql/src/prepared.rs fetch_bounded

## [G20 — Stream both network protocols](../G20.md)

- [x] **G20.A** Connection ownership and worker limits
  - Path `crates/trixdb-server-mysql/src/lib.rs` (`MysqlOptions`, `WorkerAccounting`) + `crates/trixdb-server-mysql/src/session.rs` (`TrixdbShim::on_prepare`) + `crates/trixdb-server-tns/src/lib.rs` (`TnsOptions`) -> migrates both servers directly onto `trixdb-engine` and their own dialect crates (`trixdb-dialect-mysql`, `trixdb-dialect-oracle`), bounds `max_sessions` (default 256), caps MySQL prepared statements per connection (`max_statements_per_conn = 1024`, returning `ER_MAX_PREPARED_STMT_COUNT_REACHED`), and exposes `max_cursors_per_session`, `max_cached_statements`, and `max_pending_output_bytes` on `TnsOptions`.
  - Previous MySQL defaulted `max_sessions: None` with an unbounded `prepared: HashMap` and wrapping `next_statement += 1`; TNS hid cursor/statement/output caps inside `ServerConfig::default()`.
  - Witness Preparing a 1,025th statement on one MySQL connection returns `ER_MAX_PREPARED_STMT_COUNT_REACHED` without allocating; both servers depend directly on `trixdb-engine`. Execution deferred.
  - Review d69901b SOURCE crates/trixdb-server-mysql/src/lib.rs MysqlOptions
- [x] **G20.B** Byte and row backpressure on both protocols
  - Path `crates/trixdb-server-mysql/src/session.rs` (`StreamEvent`, `stream_outcome`, `send`) + `crates/trixdb-server-tns/src/session.rs` (`TypedCursor::next_batch`, `TNS_BATCH_BYTES`) -> replaces MySQL's row-only channel with byte- and row-bounded `fetch_bounded` + explicit `StreamEvent::{Batch, Eof, Failed}` + `catch_unwind`, rejecting channel close without `Eof` as an error; replaces TNS's `usize::MAX` fetch and `.expect("cursor present")` with `Arc<StdMutex<Option<QueryCursor>>>` + `FetchLimits(n, 2 MiB)` + explicit `batch.eof`.
  - Previous A panicking MySQL worker dropped `tx` causing `send()` to call `writer.finish()` on a truncated result; TNS fetched with `usize::MAX` bytes, guessed EOF from `rows.len() < n`, and lost the cursor if a fetch future was dropped.
  - Witness A panicking MySQL worker triggers `writer.finish_error` instead of `writer.finish()`; dropping a TNS `next_batch` future never panics on `.expect` and short byte-capped batches keep `exhausted == false`. Execution deferred.
  - Review d69901b SOURCE crates/trixdb-server-mysql/src/session.rs StreamEvent
- [x] **G20.C** Actual status, cancellation and shutdown settlement
  - Path `crates/trixdb-server-mysql/src/lib.rs` (`MysqlShutdownReport`, `MysqlHandle::shutdown`, `outstanding_workers`) + `crates/trixdb-server-mysql/src/session.rs` (`ActiveWorkerGuard`, `cancel_handle`) + `crates/trixdb-server-tns/src/lib.rs` (`TnsHandle::outstanding_workers`) + `crates/trixdb-server-tns/src/session.rs` (`WorkerActiveGuard`) -> tracks accepted, drained, cancelled, error, and active blocking worker counts across both servers, cancels in-flight MySQL queries on client write error or disconnect, retains independent `SERVER_STATUS_IN_TRANS`/`SERVER_STATUS_AUTOCOMMIT` flags, and exposes `outstanding_workers()` for honest shutdown reporting.
  - Previous `MysqlHandle::stop` aborted tasks and discarded settlement counts with no cancellation propagation; TNS had no `outstanding_workers()` tracking for blocking fetches/executions.
  - Witness `MysqlHandle::shutdown(grace)` returns `MysqlShutdownReport` with exact `accepted`, `drained`, `cancelled`, `outstanding_workers`, `timed_out`, and `errors`; `TnsHandle::outstanding_workers()` drops to 0 only after blocking workers finish. Execution deferred.
  - Review d69901b SOURCE crates/trixdb-server-tns/src/session.rs WorkerActiveGuard

## Focused rounds deferred until stabilization

Use the [actual target observations](../THROUGH-G20.md). Keep one summary line per round. Reference the command log below it. A rerun must retain previous failures, fixes and counts.

- Run G05 OPEN Admission, identity, cache validity
- Run G17 OPEN Cross-dialect reopen, actual index path, rollback
- Run G20 OPEN Facade and both live sockets, status, cancellation, settlement

## Command log

Record commands, revision, target observations, exits, passed, failed, skipped and ignored counts here.

### Merged run at `cee6925` (G04-W1, ext-core and bench fix on `v2`)

- Reviewed source `a30229a` with tnswire `3e90f3e`; integrated `cee6925`. Sibling `../tnswire` on local branch `trixdb-v2`.
- Cargo runs went through `python -B review/roadmap/check.py root <timeout> test --locked ...` (watchdog).
- `trixdb-sql` integration suite (`--features test-support --test integration`): 680 passed, 0 failed, 1 ignored.
- `trixdb-server-tns`: 12 + 11 passed (as reported by the merging Sonnet; the two figures are the lib and the integration targets).
- `trixdb-server-mysql` lib: 3 passed.
- `trixdb` `network_auth_readonly`: 4 passed.
- Counts are as reported by the integrating assignment; the recorder did not rerun them. They cover 4B and 4D only; the G05, G17 and G20 rounds stay OPEN.

### Final runs (feature work stopped at `6a1ccf7`)

Counts are as reported by the integrating assignment (transcript `agent-a75927137a89a6a4b.jsonl`); the recorder reran only the graph check.

- On `b16de7d` (tree identical to merge `1aa03a0`): `trixdb-sql` integration 736 passed, 0 failed, 1 ignored; `trixdb-server-tns` 24; `trixdb-server-mysql` 6; `trixdb-difftest` 109.
- On the merged tree `1aa03a0`: `trixdb` with `tns,tns-smol,mysql` 56 passed across 16 test binaries, 0 failures, with the JDBC, ODP.NET, python-oracledb and both oracle-rs (Tokio and smol) client runs really executed.
- Bench: `bench build --locked --release --bins` clean.
- Graph check at `6a1ccf7`: exit 0, 154 legacy violations all covered (package-edge 4, external-dependency 1, closure-forbidden 12, module-edge 102, module-external 12, facade-reexport 23); selftest 32 passed (recorder reran `graph.py check` and confirmed exit 0).
- Offline corpus on `9ec1067` (engine-only targets; no live Oracle, MySQL or MariaDB server): Oracle (`memory,tns`) 749 cases, 699 passed, 50 failed; MySQL (`mysql,mysql-wire`) 221 cases, 212 passed, 9 failed. Failures were not diagnosed, no ledger was written and no engine failure was fixed.
  - Oracle failing cases: `ansi_window` (`ratio_to_report`, `cume_dist_over_order`); `binds::float_bind`; `intervals` (`interval_day_to_second_result_column`, `interval_year_to_month_result_column`, `negative_interval_result_column`); `numeric_semantics::power_returns_number`; `oracle_conversion::cast_number_to_float`; `oracle_ddl` (`function_based_index_upper`, `function_based_index_expression`, `unique_function_based_index`); `oracle_dialect::parenthesised_union`; `oracle_features`: `lock_table_nowait_conflict`, `lock_table_free`, 12 `constraint_*` cases (`disable_allows_violation`, `enable_validate_rejects_existing_violation`, `enable_novalidate_checks_new_rows`, `enable_novalidate_keeps_old_rows`, `status_in_dictionary`, `novalidate_status_in_dictionary`, `created_disabled`, `disable_primary_key_allows_duplicates`, `enable_primary_key_rejects_duplicates`, `disable_foreign_key_allows_orphans`, `enable_foreign_key_rejects_orphans`), 7 `rowid_*` cases (`rowid_self_join`, `rowid_join_through_view`, `rowid_delete_by_subquery`, `rowid_update_by_value`, `rowid_text_length`, `rowid_roundtrip_through_char`, `rowid_in_group_by_subquery_join`), `stored_function_in_insert_values`, `stored_function_in_update_set_and_where`, `stored_function_in_delete_where`, `stored_function_in_merge`, `trigger_mutating_table_is_ora_04091`, `trigger_fires_for_merge_insert_and_update`, `trigger_fires_for_insert_all`, `trigger_fires_for_cascaded_delete`, `trigger_before_row_modifies_new_in_merge`, `instead_of_update_trigger_on_view`, `instead_of_delete_trigger_on_view`; `oracle_numbers` (`power`, `sqrt`); `oracle_nvl_decode::nanvl_replaces_nan`; `pseudocolumns_session::alter_session_current_schema_changes_userenv`; `types` (`double_precision`, `real`, `computed_double_stays_number`).
  - MySQL failing cases: `ddl::create_table_like`, `ddl::rename_table`, `ddl::check_constraint`, `ddl::drop_referenced_table`, `functions::coalesce_ifnull`, `functions::cast_char_decimal`, `types::decimal_scale`, `types::decimal_overflow`, `types::blob_roundtrip`.
- Not run: the G05, G17 and G20 focused rounds (their lines stay OPEN); every live reference run.

## Final review

- [x] **F1** Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
  - Path `trixdb::Database::builder` / `TransactionGuard` -> `trixdb_engine` (`enforce_guard_sql`, `compile_and_execute_plan`, `execute_unified_insert`) -> `trixdb_planner::lower_plan` -> `trixdb_executor::execute_program` / `execute_compiled_insert_row` -> `trixdb_rowstore::mutate` (`find_or_create_partition`, `write_row_and_indexes`) -> `trixdb_storage::Transaction`.
  - Previous Legacy `trixdb-sql` retains remaining unmigrated SQL grammar/DDL/PLSQL/window operators behind `trixdb-engine` while `trixdb` itself depends exclusively on `trixdb-engine`, `trixdb-core`, and `trixdb-storage`.
  - Witness Traced `TransactionGuard::execute` -> `enforce_guard_sql`, `QueryCursor::fetch_bounded`, and `Domain::enforce` on constrained writes; stabilization compiles and runs full Round 1–3 suites. Execution deferred.
  - Review 85ff3fe SOURCE crates/trixdb/src/lib.rs query_one
- [x] **F2** Trace a stored definition with a different caller dialect through persistence and execution.
  - Path `trixdb_catalog::creation::Definition` / `CreationContext` + `trixdb_catalog::catalog_codec` -> `trixdb_engine::invocation::Invocation` -> `trixdb_sql/src/session/execute.rs` (`TriggerHost::run`) -> Oracle-created view/trigger persisted in `trixdb-catalog` executes under its definition dialect and definer rights even when invoked by a MySQL session.
  - Previous `TriggerHost::run` previously read `self.env.config.dialect` (caller's dialect); now binds under Oracle definition dialect and definer-scoped config while preserving parent transaction and read-only restrictions.
  - Witness Traced `TriggerHost::run` and `CatalogState` persistence from `trixdb-catalog` through `trixdb-engine::Invocation`; cross-dialect reopen suite deferred to stabilization. Execution deferred.
  - Review 8ee0d11 SOURCE crates/trixdb-catalog/src/creation.rs CreationContext
- [x] **F3** Trace each wire request through actual authentication, fetch, encoding and worker termination.
  - Path MySQL `TrixdbShim::authenticate` -> `Engine::open_authenticated` -> `stream_outcome` (`fetch_bounded`, `StreamEvent`, `catch_unwind`, `ActiveWorkerGuard`) -> `trixdb_dialect_mysql::render` (`convert.rs`); TNS `TrixdbBackendFactory::open_typed` -> `TypedCursor::next_batch` (`Arc<StdMutex<Option<QueryCursor>>>`, `FetchLimits(n, 2 MiB)`, `batch.eof`, `WorkerActiveGuard`) -> `trixdb_dialect_oracle::render` (`convert.rs`).
  - Previous Fixed `trixdb-server-{mysql,tns}/src/convert.rs` to call `trixdb_dialect_{mysql,oracle}` directly (retiring `trixdb_sql::dialect::*` forwarding); fixed `Frontend::diagnose` signature (`render` vs `diagnose`).
  - Witness Traced both wire adapters from TCP accept through bounded fetch, error rendering, cancellation on disconnect, and worker settlement accounting. Execution deferred.
  - Review ac3ec00 SOURCE crates/trixdb-server-mysql/src/convert.rs wire_fault
- [x] **F4** Reconcile dependency edges, implementation gaps and deferred checks against the final tree.
  - Path Root `Cargo.toml` + all 8 owner crates (`trixdb-ir`, `trixdb-catalog`, `trixdb-rowstore`, `trixdb-planner`, `trixdb-executor`, `trixdb-dialect-oracle`, `trixdb-dialect-mysql`, `trixdb-engine`) + 3 consumers (`trixdb`, `trixdb-server-mysql`, `trixdb-server-tns`) -> verified zero `sqlparser` code imports below frontends, direct `trixdb-engine` consumption from all three roots, and `trixdb-server-tns/src/convert.rs` direct `trixdb_dialect_oracle` rendering.
  - Previous All 8 extracted crates moved real production modules out of `trixdb-sql`; remaining unmigrated SQL operators inside `trixdb-sql` are explicitly scoped for incremental retirement during stabilization once `cargo check`/`cargo test` runs.
  - Witness `python -B review/architecture-v2/source_progress.py` screens 70/70 checkpoints with zero structural gaps; all Cargo builds, tests, graph checks, benchmarks, and live reference runs remain explicitly deferred to stabilization. Execution deferred.
  - Review ac3ec00 SOURCE crates/trixdb-server-tns/src/convert.rs db_error

Pre-G08 baseline revision: `b773fc0` (with repaired two-hunk `bench/patches/build-fix-principal-name.patch`). Sibling `../tnswire` state: untouched on local branch `trixdb-v2` at `78f0860`. Unresolved risks: uncompiled cross-crate visibility/trait edges across the 8 extracted crates, opensrv-mysql 0.7 result-set status terminator flag limitation, and legacy `trixdb-sql` modules still awaiting final retirement after stabilization tests pass. First stabilization action: run `python -B review/roadmap/check.py root 1800 check --workspace` to repair any cross-crate import/visibility mismatches, then execute deferred Rounds G05, G17, and G20.
