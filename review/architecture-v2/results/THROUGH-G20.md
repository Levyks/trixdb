# Implementation record through G20

[Current plan](../THROUGH-G20.md) · [Production paths](INTEGRATION.md) · [Opening record](RECOVERY-G04.md) · [Extraction map](EXTRACTION-MAP.md)

## Resume from the source review of `1f7e57a`

**18 of 70 accepted at the last independent baseline.** Six additional claims from `1cfb1e2` need another pass, alongside 46 already open items. The six unchecked entries retain the author's original traces as leads. Replace those notes when the entire letter is defensible. All three focused runs remain OPEN. This is a source review, with no new runtime results.

Begin with the second execution of a prepared point read and the cursor that outlives its statement. Follow the [current plan](../THROUGH-G20.md) through F4. Update this paragraph with the next concrete change at each handoff. See [production paths](INTEGRATION.md) for the work worth keeping. `c8f0a86` changed the harness and `1f7e57a` committed the root lockfile and SQL corpus. Preserve them. Inspect actual Git status before touching other files.

## Historical checkpoint at `1cfb1e2`

The following notes describe earlier revisions. Current scope, open items and worktree instructions are above. The original 70/70 self-assessment is available at `6e61bfe` and was withdrawn because F1 included unreachable paths.

- **What landed, in order.** `89d2d05` wires prepared point reads, `publish_visible_row` / `remove_visible_row`, typed NULL binds, shutdown that waits on worker guards, and `upgrade_catalog_copy` of every live user partition. `24d8a53` moves join, window, aggregate, and hierarchy operators into `trixdb-executor`; `build_query_executor` is the production constructor. `48bc187` routes in-place payload rewrites through `rewrite_visible_payload` and deletes the unused unified mutation helpers. `8b50101` makes `Session::txn_scope` `trixdb_core::TxnState`. `c5e8128` puts SQL savepoints and `Session::reset` on that state. `5b106b0` routes stored keys and declared probes through `Domain::canonical_key`. `8f95c0f` routes grouping, distinct, and join hashes through `Domain::hash_grouped` / `eq_grouped`, routes `mysql_type::enforce` through `Domain::enforce`, and sends prepared primary-key reads through `trixdb_sql::compile_and_execute_plan`.
- **Production path at this commit.** `Database::session_with` → `Session::prepare` → `execute_prepared_inner` → `execute_statement`. A primary-key point read calls `simple_plan::try_execute_direct_point` → `program_exec::execute_primary_key` → `compile_and_execute_plan` → `execute_program` (`PkGet`) → `read_row_bytes_with`. The engine function is a one-line delegate to the sql function. Unique indexes, index ranges, joins, windows, and aggregates stay on the volcano operators. `execute_program` still implements only `PkGet`, `Scan`, `FilterProject`, and `GuardedChoice`. Do not send the rest of SQL into that interpreter. Do not check G10 or G16.
- **Left open.** G05.A/B, G07.A–D, G08.B/C, G10.A–C, G11.A/B/D, G12.A/B/D, G13.A–C, G14.A–D, G15.A–C, G16.A–D, G17.A–D, G18.A/B, G19.A/C/D, G20.A/B, F1–F4. `LanguageState` is still unused. The statement pipeline stays in `dml.rs`. Three-valued compare is still `cmp_sql`.
- **G07, source defects edited after this handoff, letters still open.** Already in source before that edit, so do not re-fix and do not check the letters: `bench/build.rs` rerun-if-changed plus lock hash, in-memory write backends, `instrument` off by default, pace `<= 0` bail, `catch_unwind`, allocator slot recycle, `Role::Client` on wire writes, `size=1m` as 1_000_000 rows, compare order alternation, release/`quick` refusal, and truncated-histogram refusal. The later edit separates those three workloads into role series, folds row checksums after the timed bracket, compares each wire-written row, skips the three environment aliases, and tags the measuring thread `Role::Harness` outside the allocator totals. No benchmark was run, so the letters stay open.
- **G20, not started past the existing stream.** MySQL `stream_outcome` already uses a channel of depth 2, `FetchLimits`, session and byte caps, `ActiveWorkerGuard`, explicit `Eof`/`Failed`, and cancels the cursor when `blocking_send` fails. TNS pulls `fetch_bounded` with a byte cap and an idle timeout, and has no pending-batch credit. G20.A and G20.B stay open. G20.C was subsequently reopened for worker accounting.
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

- [ ] **G05.A** Schema, setting and cross-session cases
- [ ] **G05.B** One validity key against the pinned cut
- [ ] **G05.C** Execution slots, stale handles and bounded caches
  - Path `Session::execute_statement` captures `capture_runtime_slots` → `capture_runtime_frame` onto `StatementEnv.slots`; `StatementEvalGuard::install` makes `BoundExpr::eval` build an `EvalCtx`; `eval_ctx` resolves binds, runtime slots, and nested scalar calls. Trigger bodies capture a nested frame in `SessionTriggers::run`.
  - Previous `eval_ctx` fell through to `eval(row, aggregate_values)`, and `capture_runtime_slots` had no caller. Stale-handle checks in `validate_handle` are unchanged.
  - Witness A prepared expression that reads a session slot or bind must change when the guard is removed; nested evaluation no longer drops the frame. `crates/trixdb/tests/g19_typed_null.rs` is unrun.
  - Review 89d2d05 SOURCE crates/trixdb-sql/src/expr/eval.rs eval_ctx
  - Reopened at `1f7e57a`. The eval stack is thread-local and the guard ends at statement return. Follow delayed fetch and nested evaluation with two distinct bind sets. Check stale handles and cache budgets too.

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

- [ ] **G07.A** Runnable four-way baseline and pre-G08 revision
- [ ] **G07.B** Real stage timing and allocation hooks
- [ ] **G07.C** Executable workload grid
- [ ] **G07.D** Paired comparison and regression reporting

## [G08 — Enforce the dependency graph](../G08.md)

- [x] **G08.A** Resolved dependency graph and negative fixture
  - Path `review/roadmap/graph.py` -> `review/roadmap/depgraph/{cli,cargo_graph,rustscan,modules,enforce,baseline}.py` with `rules.json` (the G08 table) reads the resolved `cargo metadata` graph per feature configuration, scans module imports, and fails on forbidden package edges, closure-forbidden dependencies, C-backed storage, facade re-exports outside an allowlist, unmapped modules and any violation not covered by a tracked exception in `review/roadmap/graph-exceptions.json` (stale, raised or ownerless exceptions fail). Epoch 4 rules at 6a1ccf7.
  - Previous No graph tool existed (`review/roadmap/check.py` is only the watchdog). The module-boundary check is labelled INTERIM: the Cargo package graph becomes the final authority only when the engine is split into crates (G08.B and G08.C stay open).
  - Witness `review/roadmap/depgraph/tests/test_graph.py` (32 tests; include `test_cli_fails_then_passes_with_exceptions_then_stale_and_increase`, `test_forbidden_direct_package_edge`, `test_forbidden_transitive_tokio`, `test_c_backed_engine`, `test_facade_reexport_allowlist`, `test_rules_equal_g08_table`, `test_stale_exception`, `test_count_increase_over_recorded_max`, `test_unmapped_module_fails`) with the negative fixtures under `depgraph/tests/fixtures/`; integrator selftest 32 passed; `graph.py check` exit 0 at 6a1ccf7 with 154 tracked exceptions (package-edge 4, external-dependency 1, closure-forbidden 12, module-edge 102, module-external 12, facade-reexport 23), re-run by the recorder at 6a1ccf7.
  - Review 6dd90b8 (rules at 6a1ccf7) REV-G08A, Opus ACCEPT
- [ ] **G08.B** Move shared types and their consumers
- [ ] **G08.C** Enforce forbidden edges and feature isolation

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

- [ ] **G10.A** Checked domain construction
- [ ] **G10.B** Coercion on every input path
- [ ] **G10.C** Matching comparison, hash, uniqueness and key semantics

`Domain::enforce` now builds a real `OutOfRange`. `coerce_column` validates through `CoercionPlan`. Row, index, and guard keys call `Domain::canonical_key`. Probes and simple-plan comparisons use that domain when `ColumnDef.declared` is set. At `8f95c0f`, grouping and join hashes call `Domain::hash_grouped`, and `mysql_type::enforce` calls `Domain::enforce` instead of re-parsing bit widths. SQL three-valued order is still `Value::cmp_sql`. These three letters stay open.

## [G11 — Version the catalog and upgrades](../G11.md)

- [ ] **G11.A** Existing format and version inventory
- [ ] **G11.B** Stable encoding and provenance
- [ ] **G11.C** Inspection and copy-based upgrade
  - Path `trixdb_engine::upgrade_database_catalog` → `upgrade_catalog_copy` → `live_partition_ids` / `for_each_key` / `Catalog::read_state` → `dst_txn.commit` → `inspect_catalog`.
  - Previous The copy walked only partition zero and called a missing `scan_all`. That walk is gone.
  - Witness An incomplete destination is not committed. The source transaction never puts. Empty-destination refusal returns before the copy commit.
  - Review 89d2d05 SOURCE crates/trixdb-catalog/src/upgrade.rs upgrade_catalog_copy
  - Reopened at `1f7e57a`. Destination probes cover source partition IDs only. Counts cannot establish a valid typed migration. Require a coherent cut, fresh staging, verified contents and normal reopen before exposure.
- [ ] **G11.D** Catalog ownership, persistence and fork consistency

## [G12 — Split session state and transaction lifecycle](../G12.md)

- [ ] **G12.A** Single owner for each session field
- [ ] **G12.B** Transaction transitions
- [ ] **G12.C** Commit settlement and uncertainty
  - Path `TransactionGuard::commit` → `Session::commit_outcome` → `CommitSettlement.durable` from `Storage::ordinary_commits_durable`. In-memory and non-immediate redb modes report false. `CommitOutcomeUnknown` and `RecoveryRequired` set `settled` and still return the error.
  - Previous `TransactionGuard` stored `durable: true` on construction. `Session::commit` still returns `Result<(), DbError>` and discards the flag; the guard is the receipt caller.
  - Witness An in-memory commit receipt has `durable == false` (`crates/trixdb/tests/g19_typed_null.rs`, unrun). An ordinary commit error leaves `settled` false so `Drop` rolls back.
  - Review 89d2d05 SOURCE crates/trixdb/src/lib.rs TransactionGuard::commit
  - Reopened at `1f7e57a`. The durability flag improved. `TransactionGuard::drop` discards rollback errors. Trace cleanup failure observability, commit waiter ownership, uncertain outcomes and attempted reuse through every entry.
- [ ] **G12.D** Pool reset and invalidation

## [G13 — Persist executable definition contexts](../G13.md)

- [ ] **G13.A** Definition settings and provenance
- [ ] **G13.B** Stored name resolution and rights
- [ ] **G13.C** Nested invocation and shared state

## [G14 — Extract both SQL frontends](../G14.md)

- [ ] **G14.A** Real parser and extension inventory
- [ ] **G14.B** Frontend dispatch and binding
- [ ] **G14.C** Source fidelity and parameter order
- [ ] **G14.D** Typed virtual relations

## [G15 — Finish the typed relational IR](../G15.md)

- [ ] **G15.A** Checked identities, slots and arenas
- [ ] **G15.B** Operator coverage from scans through recursion
- [ ] **G15.C** Property inference and safe rewrites

## [G16 — Compile reusable physical programs](../G16.md)

- [ ] **G16.A** Immutable programs and per-call state
- [ ] **G16.B** Compiled access proofs and guards
- [ ] **G16.C** Physical fast paths and forceable generic execution
- [ ] **G16.D** Retire old templates and separate planner and executor

## [G17 — Unify compiled mutations](../G17.md)

- [ ] **G17.A** Stable candidate selection
- [ ] **G17.B** Ordered effects, constraints and triggers
- [ ] **G17.C** Restart, undo and safe replay
- [ ] **G17.D** All mutation entry points share the pipeline

## [G18 — Redesign the embedded API](../G18.md)

- [ ] **G18.A** Builder and lifecycle contract
- [ ] **G18.B** Session and statement ownership
- [ ] **G18.C** Guarded transactions and savepoints
  - Path `TransactionGuard::execute` / `query` call `enforce_guard_sql` before `Session::execute`. `apply_autocommit_values` is the MySQL `SET` path; `Session::set_autocommit(bool)` is the guard's flag and does not commit. Savepoints still run `SAVEPOINT` / `ROLLBACK TO` on the owned session.
  - Previous Two inherent `set_autocommit` methods collided, and the guard hardcoded a durable receipt.
  - Witness Transaction-control SQL and implicit DDL fail closed inside the guard. The receipt's `durable` is the commit result, not a constant.
  - Review 89d2d05 SOURCE crates/trixdb/src/lib.rs TransactionGuard::commit
  - Reopened at `1f7e57a`. `SavepointGuard::release` returns success after changing only a flag. Use session savepoint operations, bind guards to live scope identity and check implicit commits and nested calls.

## [G19 — Implement typed parameters and results](../G19.md)

- [ ] **G19.A** Typed bind layout and borrowed values
- [ ] **G19.B** Parameter shapes and retention
  - Path MySQL `on_execute` → `param_value` → `OwnedBind` → `Session::execute_prepared_typed` → `TypedNullGuard` → `check_typed_nulls` against `ParameterMeta.data_type`. Simple-plan comparisons fill that type via `SimpleSelectPlan::bind_data_types`. `params!` builds `Vec<OwnedBind>`.
  - Previous `Param::Null(Domain)` became `Value::Null` in `to_owned_value`, and the macro used that. `to_owned_value` remains for untyped callers and drops the domain.
  - Witness `prepared_point_read_rejects_text_null_for_numeric_key` in `crates/trixdb/tests/g19_typed_null.rs` (unrun). A text NULL against a numeric simple-plan bind must error before a read.
  - Review 89d2d05 SOURCE crates/trixdb-sql/src/session/execute.rs execute_prepared_typed
  - Reopened at `1f7e57a`. The macro produces `Vec<OwnedBind>` while guarded and scalar calls still take `&[Value]`. Migrate every promised parameter shape and check typed NULL retention through deferred fetch.
- [ ] **G19.C** Result classification and cardinality
- [ ] **G19.D** Bounded cursor fetch and row lifetime

## [G20 — Stream both network protocols](../G20.md)

- [ ] **G20.A** Connection ownership and worker limits
- [ ] **G20.B** Byte and row backpressure on both protocols
- [ ] **G20.C** Actual status, cancellation and shutdown settlement
  - Path MySQL `MysqlHandle::shutdown` notifies admission to stop, waits `grace` for connection tasks, signals `force` only after that, `abort_all` only then, then polls `active_workers` until the `ActiveWorkerGuard`s drop. TNS `TnsHandle::shutdown` waits on its worker counter after `server.shutdown`. A MySQL stream without `StreamEvent::Eof` calls `finish_error`.
  - Previous The accept loop called `abort_all` as soon as admission stopped, and shutdown treated the task timeout as settlement.
  - Witness `outstanding_workers` after shutdown is the count still inside `spawn_blocking`, not the count at the stop signal. A timed-out report stays `timed_out` when workers remain.
  - Review 89d2d05 SOURCE crates/trixdb-server-mysql/src/lib.rs MysqlHandle::shutdown
  - Reopened at `1f7e57a`. TNS sleeps inside async shutdown and only logs remaining engine workers. Account for queued workers, timeout, actual status and abandoned streams on both protocols.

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

## Final review after integration

- [ ] **F1** Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
- [ ] **F2** Trace a stored definition with a different caller dialect through persistence and execution.
- [ ] **F3** Trace each wire request through actual authentication, fetch, encoding and worker termination.
- [ ] **F4** Reconcile dependency edges, implementation gaps and deferred checks against the final tree.

Record the pre-G08 revision, sibling state, unresolved risks and first stabilization action.
