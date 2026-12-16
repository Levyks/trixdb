# Implementation record through G20

[Current plan](../THROUGH-G20.md) · [Production paths](INTEGRATION.md) · [Opening record](RECOVERY-G04.md) · [Extraction map](EXTRACTION-MAP.md)

**Resume here** — Source pass closed at `e115b7c`, then `round2-ir`, `round2-storage`, `round2-wire`, `round2-lang` and `round3-small` were merged and reconciled. Merge `99b8fd7` reopened six claims against `1f7e57a`; those notes are superseded by this record. 58 of 70 checked; **nothing has been compiled or run**. First stabilization action: regenerate both stale lockfiles, then type-check the workspace with `--all-targets` and `test-support` through the watchdog. Pre-G08 revision `b773fc0`; sibling `../tnswire` on `trixdb-v2` at `b80b461` (required, not pushed). Details in [Final state](#final-state-of-the-source-pass).

## Final state of the source pass

**Nothing in this campaign was compiled, built, formatted, tested, benchmarked, served or checked by script.** A checked box means implemented, reached from a production caller and read in source. It is not runtime evidence. The per-assignment reports in [reports](reports/) are kept as claims; where they disagree with a box or a gap line, this record decides.

- **Checked.** 58 of 70: the 18 earlier approvals (R1, 3A-3D, 4A-4E in [RECOVERY-G04](RECOVERY-G04.md); G06.A-D, G08.A, G09.A-C here) and 40 of the other 52: G05.A-C, G07.B, G07.D, G10.A-C, G11.A-D, G12.A-D, G13.A-C, G14.A-D, G17.A-D, G18.A-C, G19.A-D, G20.A, G20.C, F1-F4.
- **Still open from the `cd6c484` handoff.** None. G18.C and G19.B were closed by the round-two language pass; G05.C, G11.C and G20.C by the earlier round-two merges.
- **Merge review.** G20.B (LOB locators for compact thin clients only) is unchecked; see its gap line.
- **Earlier approvals.** None reopened. G09.C needed a repair (e115b7c). The 4x and G06 approvals were not re-reviewed line by line.
- **Pre-G08 revision.** `b773fc0`, with `bench/patches/build-fix-principal-name.patch` and `bench/patches/tools/pre-g08-api.patch`; never built.
- **Closed after the merges.** G14.A and G14.C, in `eeda636`, `a85742c`, `408c911` and `5bf6322`; unrun. New risks: verbatim definition text (dictionary views now show the client's spelling), splicing in PL/SQL embedded SQL, and reserved `TRIX$`/`TRIXDB$` names in client SQL.
- **G14.B pass** (`614213f` to `77e0506`; unrun). Behavior changes to qualify: MySQL reads `?` only (`:name` and `$n` are refused); splitting follows each dialect's quoting; `ALTER TABLE ADD` honors `AUTO_INCREMENT`, keeps inline constraint names as resolved and restricts an inline check to its column; `CREATE TABLE ... AS` refuses generated and auto-increment columns; recursive `WITH`, duplicate `WITH` name and six DDL refusals are `Rule`s whose text has no `ORA-` prefix; builtin calls over literals fold; MySQL session calls such as `CURDATE()` are refused in stored checks.
- **Sibling.** `../tnswire`, local branch `trixdb-v2`, commit `b80b461` required (socket write observer on top of `c484b19`: LOB locators and chunked reads; includes `98d81f4`, `ServerConfig::write_timeout` and unarmed `CancelToken`). Not pushed.
- **Lockfiles.** `Cargo.lock` and `bench/Cargo.lock` do not match the manifests (new crates, dependency edges and the vendored `vendor/opensrv-mysql` path dependency), so `--locked` commands fail until they are regenerated.
- **G14.D pass.** `graph-exceptions.json` was not edited: its `sysrel::{oracle,mysql}` entries and the `values -> ident` edge are now stale and want `shrink-exceptions`; `sysrel` also imports `dml`, `plsql`, `definitions` and `trigger`, which the unrun checker may report.
- **Unresolved risks.** (1) No code since `6e61bfe` has been type-checked, so expect compile errors in several crates, most likely around moved modules, async `Send` bounds and borrows. (2) Behavior changes unconfirmed against vendors: `MERGE`/`INSERT ALL` fire triggers, parent-key `UPDATE` no longer cascades deletes, defaults and views follow the caller's NLS settings, views bind as templates. (3) `Domain::enforce` refuses values the old code passed through; reopen of existing data is unexercised. (4) The catalog copy upgrade builds the whole copy in one in-memory transaction, so a store larger than memory cannot be upgraded; it has never run on a real store. (5) `graph-exceptions.json` is unverified, and `trixdb-engine -> trixdb-sql` is an untracked forbidden edge (G08.C open). (6) Partitioned inserts repeat partition creation per row (known engine defect). (7) The round-two and round-three merges were reconciled by reading only. (8) The statement registries charge an estimate against a 16 MiB default.
- **First stabilization action.** Regenerate the lockfiles, then a watchdog-wrapped workspace type-check of all targets with `test-support`, then the `trixdb-sql` integration binaries including `g09_vendor_guard`, then both server crates with the sibling above. Keep the three round lines OPEN until those pass.

## Checkpoint handoff at `cd6c484` (history, superseded by the final state)

- **Progress.** 24 of 70 (34%). The original 18 stay accepted: R1, 3A–3D, 4A–4E, G06.A–D, G08.A, G09.A–C. This campaign checked six more: G05.C, G11.C, G12.C, G18.C, G19.B, G20.C. The G05–F4 list in this file has 14 `[x]` marks; the other 10 of the 24 sit in the earlier R/3/4 set. Nothing else is checked.
- **What landed, in order.** `89d2d05` wires prepared point reads, `publish_visible_row` / `remove_visible_row`, typed NULL binds, shutdown that waits on worker guards, and `upgrade_catalog_copy` of every live user partition. `24d8a53` moves join, window, aggregate, and hierarchy operators into `trixdb-executor`; `build_query_executor` is the production constructor. `48bc187` routes in-place payload rewrites through `rewrite_visible_payload` and deletes the unused unified mutation helpers. `8b50101` makes `Session::txn_scope` `trixdb_core::TxnState`. `c5e8128` puts SQL savepoints and `Session::reset` on that state. `5b106b0` routes stored keys and declared probes through `Domain::canonical_key`. `8f95c0f` routes grouping, distinct, and join hashes through `Domain::hash_grouped` / `eq_grouped`, routes `mysql_type::enforce` through `Domain::enforce`, and sends prepared primary-key reads through `trixdb_sql::compile_and_execute_plan`.
- **Production path at this commit.** `Database::session_with` → `Session::prepare` → `execute_prepared_inner` → `execute_statement`. A primary-key point read calls `simple_plan::try_execute_direct_point` → `program_exec::execute_primary_key` → `compile_and_execute_plan` → `execute_program` (`PkGet`) → `read_row_bytes_with`. The engine function is a one-line delegate to the sql function. Unique indexes, index ranges, joins, windows, and aggregates stay on the volcano operators. `execute_program` still implements only `PkGet`, `Scan`, `FilterProject`, and `GuardedChoice`. Do not send the rest of SQL into that interpreter. Do not check G10 or G16.
- **Left open.** G05.A/B, G07.A–D, G08.B/C, G10.A–C, G11.A/B/D, G12.A/B/D, G13.A–C, G14.A–D, G15.A–C, G16.A–D, G17.A–D, G18.A/B, G19.A/C/D, G20.A/B, F1–F4. `LanguageState` is still unused. The statement pipeline stays in `dml.rs`. Three-valued compare is still `cmp_sql`.
- **G07, source defects edited after this handoff, letters still open.** Already in source before that edit, so do not re-fix and do not check the letters: `bench/build.rs` rerun-if-changed plus lock hash, in-memory write backends, `instrument` off by default, pace `<= 0` bail, `catch_unwind`, allocator slot recycle, `Role::Client` on wire writes, `size=1m` as 1_000_000 rows, compare order alternation, release/`quick` refusal, and truncated-histogram refusal. The later edit separates those three workloads into role series, folds row checksums after the timed bracket, compares each wire-written row, skips the three environment aliases, and tags the measuring thread `Role::Harness` outside the allocator totals. No benchmark was run, so the letters stay open.
- **G20, not started past the existing stream.** MySQL `stream_outcome` already uses a channel of depth 2, `FetchLimits`, session and byte caps, `ActiveWorkerGuard`, explicit `Eof`/`Failed`, and cancels the cursor when `blocking_send` fails. TNS pulls `fetch_bounded` with a byte cap and an idle timeout, and has no pending-batch credit. G20.A and G20.B stay open. G20.C stays checked. Next protocol work is credit, cancellation, and worker-exit settlement beyond that MySQL channel, on both listeners.
- **Do not touch.** Sibling `../tnswire` (auth at `78f0860`). Dirty `Cargo.lock`. Untracked `crates/trixdb-sql/tests/corpus/` and `review/oracle/convert_sybil_corpus.py`, `validate_ported_corpus.py`. Do not run Cargo, tests, or benchmarks. Unrun regression files already in the tree: `crates/trixdb/tests/g19_typed_null.rs`, `g17_inplace_update.rs`, `g12_savepoint_reset.rs`, `g10_domain_key.rs`.

18 items remain accepted. The 52 later self-assessments are reopened for source review. The implementation remains in the checkout. Reuse valid changes. Retrieve the prior claims with `git show 6e61bfe:review/architecture-v2/results/THROUGH-G20.md`. The old F1 trace is contradicted by the absence of callers of `compile_and_execute_plan` and `execute_unified_insert` at that revision.

Use the four-line format in the [current plan](../THROUGH-G20.md) and link the appropriate trace in [INTEGRATION](INTEGRATION.md). Leave all three run lines OPEN until stabilization. The earlier handoff below describes `f96a9e6`. Its assignments and findings predate Gemini's partial integration.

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
  - Path Cross-session cases over `Session::prepare` -> `execute_prepared` and the text path in `crates/trixdb/tests/g05_g16_validity.rs`.
  - Previous No joins, views, non-unique index predicates, user variables, `LAST_INSERT_ID()`, `ROW_COUNT()`, `UID`, reset, revoke or same-name drop/recreate cases.
  - Witness `joins_views_and_non_unique_index_text_follows_the_current_schema`, `same_name_drop_and_recreate_never_runs_the_old_plan`, `reset_returns_settings_and_variables_to_their_opening_values`, `user_variables_and_previous_statement_counters_belong_to_the_executing_session`, `uid_is_the_principal_id_and_revoke_applies_to_a_shared_handle`; unrun.
  - Review 6feafa7 SOURCE crates/trixdb/tests/g05_g16_validity.rs
- [x] **G05.B** One validity key against the pinned cut
  - Path `Session::prepare` (`session/prepared.rs`) records `Validity { engine, BindKey, generation, objects }` -> `execute_prepared_inner` / `run_admitted` (`session/execute.rs`) recheck it on the pinned cut -> `StaleStatement` before effects. Text and direct-plan entries are keyed by generation and `BindKey`.
  - Previous Split `ContextFingerprint`/`DialectFingerprint` checks against the live generation with no dependency list.
  - Witness Disconnected, a schema or NLS change would run an old plan. Catalog generation stays as the conservative guard; `crates/trixdb/tests/g05_g16_validity.rs` unrun.
  - Review 9fe436b SOURCE crates/trixdb-ir/src/lib.rs BindKey
- [x] **G05.C** Execution slots, stale handles and bounded caches
  - Path `Session::refresh_user_id` (session open, authentication, reset, `run_admitted`, `register_namespace`) sets `LanguageState::user_id`; `capture_runtime_frame` and the `UID` binder literal read it. TNS `StatementCache` and MySQL `on_prepare` charge `Prepared::retained_bytes` (an estimate) against `max_statement_bytes`, 16 MiB by default.
  - Previous `UID` was a hash of the user name and both server registries were capped by entries only.
  - Witness `uid_is_the_principal_id_and_revoke_applies_to_a_shared_handle`, `statement_cache_is_bounded_by_bytes_as_well_as_entries`, `the_statement_cache_is_bounded_by_bytes`; unrun.
  - Review 6feafa7, 13eb860 SOURCE crates/trixdb-sql/src/session/admission.rs refresh_user_id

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
  - Gap: no baseline was run and the harness plus pre-G08 overlay has never been built against `b773fc0`.
- [x] **G07.B** Real stage timing and allocation hooks
  - Path `ServerConfig::write_observer` (sibling `b80b461`) -> `TnsStream::send` -> `stage::record(Stage::Sink)`, set by `trixdb-server-tns` only in `stage-profile` builds; MySQL writes keep their span. Earlier stages as before in `trixdb-core/src/stage.rs`.
  - Previous The TNS socket write was made inside `tnswire` with no sink time.
  - Witness `writes_are_not_timed_unless_an_observer_is_set` (`tnswire`), unrun. The A/B overhead measurement is execution and was not done.
  - Review a26cb56 SOURCE crates/trixdb-server-tns/src/lib.rs write_observer
- [ ] **G07.C** Executable workload grid
  - Gap: no grid point has been sampled.
- [x] **G07.D** Paired comparison and regression reporting
  - Path `g07_compare compare` -> `compare` -> `request_metrics` -> `render` / `--json`: time-to-first-row and queue-wait p50/p99, offered and achieved rate, error totals; a figure a run cannot observe is `refused`, p99 below the sample floor too.
  - Previous Only throughput and service-latency percentiles were reported.
  - Witness `compare.rs::reports_first_row_queue_wait_rates_and_errors`, unrun. No comparison has been run.
  - Review 14a85d7 SOURCE bench/src/g07/compare.rs request_metrics

## [G08 — Enforce the dependency graph](../G08.md)

- [x] **G08.A** Resolved dependency graph and negative fixture
  - Path `review/roadmap/graph.py` -> `review/roadmap/depgraph/{cli,cargo_graph,rustscan,modules,enforce,baseline}.py` with `rules.json` (the G08 table) reads the resolved `cargo metadata` graph per feature configuration, scans module imports, and fails on forbidden package edges, closure-forbidden dependencies, C-backed storage, facade re-exports outside an allowlist, unmapped modules and any violation not covered by a tracked exception in `review/roadmap/graph-exceptions.json` (stale, raised or ownerless exceptions fail). Epoch 4 rules at 6a1ccf7.
  - Previous No graph tool existed (`review/roadmap/check.py` is only the watchdog). The module-boundary check is labelled INTERIM: the Cargo package graph becomes the final authority only when the engine is split into crates (G08.B and G08.C stay open).
  - Witness `review/roadmap/depgraph/tests/test_graph.py` (32 tests; include `test_cli_fails_then_passes_with_exceptions_then_stale_and_increase`, `test_forbidden_direct_package_edge`, `test_forbidden_transitive_tokio`, `test_c_backed_engine`, `test_facade_reexport_allowlist`, `test_rules_equal_g08_table`, `test_stale_exception`, `test_count_increase_over_recorded_max`, `test_unmapped_module_fails`) with the negative fixtures under `depgraph/tests/fixtures/`; integrator selftest 32 passed; `graph.py check` exit 0 at 6a1ccf7 with 154 tracked exceptions (package-edge 4, external-dependency 1, closure-forbidden 12, module-edge 102, module-external 12, facade-reexport 23), re-run by the recorder at 6a1ccf7.
  - Review 6dd90b8 (rules at 6a1ccf7) REV-G08A, Opus ACCEPT
- [ ] **G08.B** Move shared types and their consumers
  - Gap: binder, access-path lowering, cost, procedural runtime and session ownership remain in `trixdb-sql`; `trixdb-engine` still forwards to it (`package-edge:trixdb-engine->trixdb-sql`). Waits on G15/G16.
- [ ] **G08.C** Enforce forbidden edges and feature isolation
  - Path `.github/workflows/architecture.yml` -> `review/roadmap/graph.py check` (`depgraph/{cargo_graph,enforce,modules}.py`, `rules.json`) plus `cargo check` of every facade feature set and wasm32 -> a forbidden edge, hidden Tokio, unlisted facade export or unexcepted violation fails the job. catalog no longer depends on ir; both servers and the facade reach storage, the frontends and `trixdb-sql` only through `trixdb-engine`; value functions raise `DbError::Function`.
  - Previous No CI; catalog -> ir, servers -> `trixdb-sql` and the dialect crates, TNS -> `sqlparser`, facade -> storage, 36 Oracle-numbered raises in `trixdb-ir`, and 23 per-item facade exceptions.
  - Witness `crates/trixdb/tests/g08_facade_surface.rs`, the depgraph negative fixtures, `value_function_failures_keep_their_oracle_numbers`; all unrun. Named legacy edges stay: engine, facade and servers reach `trixdb-sql` (G08.B) and chrono pulls `futures-*` into core crates. The CI needs `Levyks/tnswire` `trixdb-v2` pushed and regenerated lockfiles; the hand-edited epoch 5 exceptions need one reconciling checker run.
  - Review SOURCE .github/workflows/architecture.yml

**G08.C is open.** The direct server and facade edges to `trixdb-sql` are gone and CI is wired, but `trixdb-engine -> trixdb-sql` is a forbidden edge until G08.B. The epoch 5 baseline, the added exception and the facade allowlist from `eeda636` were reverted: exceptions may only shrink. The graph check is expected to fail on that edge and on stale entries until `shrink-exceptions` runs.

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
  - Note (final tree) the renderers moved to `trixdb-dialect-{oracle,mysql}/src/diagnostic.rs`; `dialect/mod.rs` in `trixdb-sql` re-exports them.
- [x] **G09.C** Migrate producers and remove cross-vendor mapping
  - Path Producers raise structured conditions; `trixdb-sql/tests/suites/g09_vendor_guard.rs` `raw_vendor_errors_stay_in_frontends_and_the_enumerated_remainder` and `shared_modules_do_not_depend_on_the_frontend_raise_constructors` fail on a raw `DbError::Oracle`/`Mysql` in a shared module and cap the `raise::` call sites of `ddl.rs` (12), `plsql.rs` (44), `account.rs`, `mysql_vars.rs`, `session/{admission,block,execute,mysql_stmt}.rs`; the stale-handle, wrong-engine and ambiguous-commit conditions reach the facade as semantic kinds.
  - Previous 138 `DbError::Oracle{` and 8 `DbError::Mysql{` production sites outside the frontends are reduced to 15 raw sites, all inside `dialect/{oracle,mysql}` or the Oracle-language modules `expr/oracle.rs`, `expr/json.rs`, `planner/rewrite.rs`, `planner/recursive.rs` (capped at 18, 9, 11 and 7 per the guard, which count helper constructors). Those four modules and the `raise::` users remain retained until the Oracle frontend becomes its own crate (G14).
  - Witness `g09_vendor_guard.rs` (the five tests), `g09_diagnostics.rs` `ddl_and_binding_conditions_are_structured_for_both_renderers`, `date_arithmetic_and_month_shift_conditions_are_temporal`, `multi_row_failures_report_the_failing_row_per_session`; the graph check records `DbError::Oracle`/`Mysql` module-external exceptions (module-external 12). Vendor-number accuracy is not claimed (see G09.B).
  - Review 1aa03a0 (1ea9557, b16de7d) REV-G09A, Opus ACCEPT
  - Note (final tree) `expr/{oracle,json}.rs` moved to `trixdb-ir` and the frontends became crates. Later passes had left the guard reading removed paths and added vendor-numbered raises in shared code; e115b7c repairs both without raising a cap. Guard unrun.

## [G10 — Model domains and comparison semantics](../G10.md)

- [x] **G10.A** Checked domain construction
  - Path `Domain::enum_domain` and `from_data_type_and_declared` at DDL and catalog decode; `Domain::normalize_input` zero-fills `BINARY(n)` on every assignment; TEXT and BLOB families are byte-limited.
  - Previous Duplicate `ENUM` members accepted, `BINARY(n)` stored as supplied, family caps unenforced.
  - Witness `trixdb-core` `duplicate_enum_members_are_refused_at_definition`, `binary_n_zero_fills_input_but_never_probes`, `text_and_blob_families_cap_bytes`; unrun.
  - Review 11bfed9 SOURCE crates/trixdb-core/src/domain.rs
- [x] **G10.B** Coercion on every input path
  - Path Assignments go `values::coerce_column` -> `CoercionPlan` -> `Domain::normalize_input`; `normalize_literal` only respells UUID, ENUM, YEAR and boolean literals and derives no domain from declarations; `probe_domain_key` never pads or narrows a probe.
  - Previous Every bound literal re-parsed the declaration and no case covered all assignment paths.
  - Witness `every_assignment_path_enforces_the_declared_bounds`, `trigger_new_and_referential_actions_enforce_domains` in `crates/trixdb/tests/g10_comparison.rs`; unrun.
  - Review 11bfed9 SOURCE crates/trixdb-sql/src/expr/bind.rs normalize_literal
- [x] **G10.C** Matching comparison, hash, uniqueness and key semantics
  - Path Predicates (`BoundExpr` comparison, `BETWEEN`, `IN`, simple `CASE`) use `compare_in_domain` with the column operand domain; `SortExec`, window, ordered aggregate, sibling, direct-plan and DML `ORDER BY` sorts and `MIN`/`MAX` use the column domain; semi-joins key both sides with the inner column domain; merge join is numeric only and compares with `domain_value_cmp`.
  - Previous Order and three-valued comparison came from `Value::cmp_sql`/`cmp_sort`, semi-join keys from expression types.
  - Witness `every_admitted_domain_agrees_across_comparison_order_hash_and_keys`, `semi_join_and_order_by_use_the_column_domain`; unrun. Operands of different families have no shared domain and follow the SQL conversion rules of `compare_sql_values`; PL/SQL values compare with `cmp_sql`; case-insensitive columns are refused by the catalog.
  - Review 11bfed9 SOURCE crates/trixdb-ir/src/expr/coerce.rs compare_in_domain

## [G11 — Version the catalog and upgrades](../G11.md)

- [x] **G11.A** Existing format and version inventory
  - Path `tag_registry` (`upgrade.rs`) lists metadata keys, object kinds, TLV fields, view and sequence fields and the non-TLV `RECORD_LAYOUTS`.
  - Previous No byte fixtures for column tag 7, view, sequence, program-unit or row records; synonym, principal and grant layouts unregistered.
  - Witness `catalog::record_fixtures` (hand-written bytes) and the legacy table bytes in `trixdb-engine/tests/g11_upgrade.rs`; unrun. The bytes follow the current decoders; no store written by an earlier build was captured.
  - Review ecdc444 SOURCE crates/trixdb-catalog/src/upgrade.rs RECORD_LAYOUTS
- [x] **G11.B** Stable encoding and provenance
  - Path Each DDL statement ends in `ddl::refresh_dependency_edges` (from `run_admitted`, and `DROP USER`); edges are read by `USER_/ALL_/DBA_DEPENDENCIES`. Comment, grant and principal records carry versions; `TableStats::definition_version` is checked by `planner/cost.rs`.
  - Previous Edges were maintained per call site and missed later creation and replacement, nothing read them, statistics had no edge and three record kinds no version.
  - Witness `edges_track_replacement_later_creation_and_drop`; unrun. `refresh_dependency_edges` decodes the whole catalog once per DDL statement.
  - Review 392b147 SOURCE crates/trixdb-sql/src/ddl.rs refresh_dependency_edges
- [x] **G11.C** Inspection and copy-based upgrade
  - Path `Database::upgrade_catalog` / `inspect_catalog` -> `trixdb_engine::upgrade_database_directory` -> `upgrade_catalog_copy`: pending marker, verbatim copy, byte comparison, reference checks, row/index/guard rebuild, decoded-content comparison, reopen, then rename into place.
  - Previous No production caller, counts only, no incomplete-copy detection, no fixtures.
  - Witness `legacy_store_is_copied_rebuilt_and_left_untouched`, `upgrade_refuses_inconsistent_sources_and_occupied_destinations`, `upgrade_publishes_a_verified_copy_and_keeps_the_source`; unrun. Opening the source performs the ordinary store recovery of any open. The whole copy is one in-memory transaction: a store too large for memory fails before the destination is published.
  - Review ecdc444 SOURCE crates/trixdb-engine/src/upgrade.rs upgrade_database_directory
- [x] **G11.D** Catalog ownership, persistence and fork consistency
  - Path `Database::memory_template` / `MemoryTemplate::fork` -> `CatalogState::forked`: definition maps shared, statistics, trigger index, definition cache and program-unit compiled slots private.
  - Previous Forks shared the `DefinitionCache`, trigger index and compiled program slots by `Arc`.
  - Witness `forks_compile_their_own_views_triggers_and_routines`; unrun.
  - Review 529d1f8 SOURCE crates/trixdb-catalog/src/catalog.rs forked

## [G12 — Split session state and transaction lifecycle](../G12.md)

- [x] **G12.A** Single owner for each session field
  - Path `Engine::session` -> `LanguageState::from_config`; `ALTER SESSION`, `SET`, `USE` and frame push/unwind mutate that one owner; `ContextFingerprint` and `capture_runtime_frame` read it. `SessionConfig` holds only opening options.
  - Previous Mutable values on `SessionConfig`, a stringly `session_params`, and an unused second `LanguageState` in `trixdb-engine`.
  - Witness A setting written elsewhere would miss the `BindKey`. Display parameters go through the validated registry. `routine_package` has no writer.
  - Review 26c49a7 SOURCE crates/trixdb-sql/src/config.rs LanguageState
- [x] **G12.B** Transaction transitions
  - Path `session/{txn,execute,admission}.rs` -> `TxnState::apply_event`; `repair_pending_statement` leaves `Committing` once the commit answers; `InDoubt`/`Invalidated` are refused at entry.
  - Previous Separate `TxnScope` enum and `invalidated` flag.
  - Witness `txn_state.rs::transition_table_matches_event_machine_for_every_state_and_event` compares the machine with a table. The snapshot is still owned by `Transaction`, not held inside the state (the spec shape is a sketch).
  - Review 938398f SOURCE crates/trixdb-core/src/txn_state.rs apply_event
- [x] **G12.C** Commit settlement and uncertainty
  - Path `TransactionGuard::commit` → `Session::commit_outcome` → `CommitSettlement.durable` from `Storage::ordinary_commits_durable`. In-memory and non-immediate redb modes report false. `CommitOutcomeUnknown` and `RecoveryRequired` set `settled` and still return the error.
  - Previous `TransactionGuard` stored `durable: true` on construction. `Session::commit` still returns `Result<(), DbError>` and discards the flag; the guard is the receipt caller.
  - Witness An in-memory commit receipt has `durable == false` (`crates/trixdb/tests/g19_typed_null.rs`, unrun). An ordinary commit error leaves `settled` false so `Drop` rolls back.
  - Review 89d2d05 SOURCE crates/trixdb/src/lib.rs TransactionGuard::commit
- [x] **G12.D** Pool reset and invalidation
  - Path `Session::reset` (`session/account.rs`): repair, fence check, refuse open streaming cursors, rollback, `TxnEvent::Reset`, rebuild language state, clear caches, currval, temporary rows, output, stats, savepoints, isolation and cancel generation.
  - Previous Reset left mutable language state behind and cleared a host-imposed `read_only`.
  - Witness `crates/trixdb/tests/g12_g17_mutation.rs` two-borrower and open-cursor cases, unrun. There is no package variable state to reset.
  - Review eecf785 SOURCE crates/trixdb-sql/src/session/account.rs reset

## [G13 — Persist executable definition contexts](../G13.md)

- [x] **G13.A** Definition settings and provenance
  - Path `Engine::new_with_options` (reopen) and `upgrade_catalog_copy` -> `assign_missing_owners`; `CREATE USER` -> `assign_definition_owner`, so owner 0 means a schema no user owns. `EffectiveRights::definer(owner, owner_id)` takes the stored id for views, units and triggers and never looks the owner up by name.
  - Previous Records with owner 0 resolved the definer by schema name; trigger frames did not check the stored owner.
  - Witness `a_later_user_takes_over_the_definitions_of_its_schema` (`g13_origin.rs`), unrun. Reopen of a real older store is unexercised.
  - Review 9777e2a SOURCE crates/trixdb-catalog/src/catalog.rs assign_missing_owners
- [x] **G13.B** Stored name resolution and rights
  - Path View bind failure -> `definitions::source_span` (the missing name's token, else the whole stored query) in the origin frame and `ORA-04063` / 1356; check, default and generated bind failures -> `definitions::note_definition`, which adds the definition and a span to `FaultContext::origin` and returns the condition unchanged, so its vendor code holds; `bound_default` keeps each default under table version, caller settings and the typed values of the MySQL variables it reads, with clock and identity reads as runtime slots filled by `instantiate_default`.
  - Previous View frames had no range, other bind failures named nothing (then, on `round3-small`, turned every condition into `InvalidObject`), every default was bound on every statement, and one reading a variable stayed so.
  - Witness `view_failures_point_into_the_stored_query`, `check_and_default_failures_name_the_definition`, `cached_defaults_follow_the_statement`, `a_cached_default_follows_the_variable_it_reads` (`g13_origin.rs`), unrun. DDL that validates its own `CHECK` over existing rows names no definition: the statement is the definition.
  - Review 9777e2a SOURCE crates/trixdb-sql/src/definitions.rs bound_default
- [x] **G13.C** Nested invocation and shared state
  - Path Every host notes the definitions an unhandled failure leaves (`PlsqlHost::note_origin`, bounded by `MAX_DEFINITION_FRAMES`) -> `Session::last_fault_context().origin` -> both renderers append them for any condition; handled failures clear them.
  - Previous The chain was appended only to `Oracle`, `PlsqlCompile` and `InvalidObject` messages.
  - Witness `nested_failures_name_their_definitions` (`g13_origin.rs`), unrun. The embedded `DbError` itself is unchanged; the chain travels in the fault context.
  - Review 07a66ab SOURCE crates/trixdb-sql/src/plsql.rs report_origin

## [G14 — Extract both SQL frontends](../G14.md)

- [x] **G14.A** Real parser and extension inventory
  - Path Inventory, SELECT/DDL/session traces for both languages and the parsed value in section F of [INTEGRATION](INTEGRATION.md); `parse_statement` -> `ParsedStatement` carries source, AST, extension side structures and the lexical parameter layout, with `origin::OriginMap` for parser positions.
  - Previous No written inventory or trace, no origin map.
  - Witness `oracle_lexical_fixtures`, `mysql_lexical_fixtures` (comments, escapes, q-quotes, quoted and backtick names, nested strings, UTF-8 byte spans, repeated and numbered binds), unrun. The origin map is built where a position leaves the parser, not stored; MySQL session commands parse without the frontend passes.
  - Review SOURCE crates/trixdb-sql/src/parser.rs parse_statement
- [x] **G14.B** Frontend dispatch and binding
  - Path `parse_statement` -> `trixdb_dialect_{oracle,mysql}::statement::parse`; `Binder::new` fixes one `Frontend` per compilation and `Frontend::{lower_expression,lower_identifier,lower_ordered_aggregate,lower_query,lower_table_factor,lower_column,lower_constraint,lower_change,split_statements,procedural_entry}` dispatch into the frontend crates over `trixdb-frontend-support` ports (`LowerHost`, `RelationShapes`, `DdlRules`). Builtins, aggregates and window functions resolve to `BuiltinDef` (signature, NULL behavior, evaluation order, effects), consumed by the binder's arity and dispatch, `simplify::fold_call` and the stored-expression determinism check. PL/SQL runs from `trixdb-dialect-oracle/src/plsql.rs` behind `PlsqlHost`.
  - Previous Vendor call forms, JSON, `SYS_CONTEXT`, `DBMS_LOB`, hierarchy and `PRIOR`, `(+)`, `ROWID`, `PIVOT`, DDL lowering, `VALUES()`, PL/SQL, block and `CALL` detection, statement splitting and bind numbering lived in `trixdb-sql` or shared support; `BuiltinDef` held arity only. Those owners are deleted.
  - Witness `simplify::builtin_calls_fold_by_their_declared_properties`, `trixdb_dialect_{oracle,mysql}::{script,binds}` tests, `trixdb_dialect_mysql::table` test, all unrun. There is one procedural grammar (PL/SQL): MySQL stored routines and triggers are read by it, and shared code calls `trixdb_dialect_oracle::plsql` directly. Shared statement execution still calls the frontend `raise` constructors for vendor-only statements. `CREATE INDEX` expressions, sequences and `ALTER TABLE` operation dispatch are executed from the parsed tree in `ddl.rs`, gated by `DialectSemantics`.
  - Review SOURCE crates/trixdb-sql/src/dialect/mod.rs Frontend
- [x] **G14.C** Source fidelity and parameter order
  - Path `parse_statement` keeps `original_sql` and the lexical `BindLayout`, refuses client text spelling a grammar marker (`reject_reserved_markers`) and reports parser positions in the client text (`origin::OriginMap`). DDL stores defaults, checks, generated and index expressions, view and materialized queries cut from the original statement and verified by reading them back (`stored_text`). PL/SQL substitutes variables and adds cursor locator columns by splicing the written statement (`prepare_sql_with_vars`, `add_projection_items`).
  - Previous Stored definitions were `to_string()` of the tree, grammar markers could be typed by a client, parser positions named rewritten text, and PL/SQL re-parsed formatted trees.
  - Witness `stored_text` and `origin` unit tests, `client_text_cannot_spell_a_grammar_marker`, `crates/trixdb/tests/g14_source.rs`; all unrun. Extensions stay side structures keyed by statement or column name; a definition with no source text (engine-built identity defaults) is formatted. Records written by earlier builds keep their formatted text.
  - Review SOURCE crates/trixdb-sql/src/stored_text.rs expression
- [x] **G14.D** Typed virtual relations
  - Path `planner/bind.rs` -> `Frontend::virtual_relation` -> `trixdb-dialect-{oracle,mysql}/src/dictionary.rs` (`VirtualRelation`), with the columns read and the equality and `IN` filters of the selection on `LogicalSysRelScan` -> `Node::Dictionary` -> `sysrel::open`, whose `RelationHost` answers privileges, view and unit validity, trigger headers, check columns and partitions on the statement's cut.
  - Previous Providers in `trixdb-sql/src/sysrel/{oracle,mysql}.rs` reached session, security, definitions and trigger internals and were scanned with no projection and no filter.
  - Witness `crates/trixdb/tests/g14_relations.rs` and `trixdb-catalog` `relation.rs` unit test, unrun. Only literals are pushed (not binds or session values), and nothing is pushed under `ROWNUM` or `CONNECT BY`. `SHOW TABLES` still lists every table of the schema regardless of privileges, as before.
  - Review f47790f, 6e90cdb SOURCE crates/trixdb-sql/src/sysrel/mod.rs open

## [G15 — Finish the typed relational IR](../G15.md)

- [ ] **G15.A** Checked identities, slots and arenas
  - Gap: the one representation is the `LogicalPlan` tree of `BoundExpr` (the partial `trixdb-ir::Plan` arena and its interpreter are deleted); it has boxed nodes, no checked expression/slot/domain/parameter ids and no source spans.
- [ ] **G15.B** Operator coverage from scans through recursion
  - Gap: every family is bound into `LogicalPlan`, but captured subquery bodies still carry parser syntax and there are no per-family verifiers.
- [ ] **G15.C** Property inference and safe rewrites
  - Gap: property inference is key derivation for `DISTINCT` removal and null rejection for outer-join reduction (`d37b4c8`, unrun); no ordering, bound, effect or required-column inference. See `reports/goal-p-arena.md`.

## [G16 — Compile reusable physical programs](../G16.md)

- [ ] **G16.A** Immutable programs and per-call state
  - Gap: `@`/`@@` variables, `CURDATE`, MySQL `USER()`, temporal `+`/`-` over parameters, `FETCH ... PERCENT`, open row limits and other uncacheable shapes are still planned from the AST per execution, and `prepare` probe-plans only those.
- [ ] **G16.B** Compiled access proofs and guards
  - Gap: `SELECT`, `UPDATE` and `DELETE` access is compiled once; `MERGE`, the direct subquery evaluator (`planner/direct.rs::execute_with_outer`) and failed key guards still decide per execution, and there is no bounded specialization for cardinality.
- [ ] **G16.C** Physical fast paths and forceable generic execution
  - Gap: point and index reads are direct plans derived from the bound tree; joins, aggregates, hierarchy and correlated plans are volcano operators built per execution, and there is no general streaming limit operator.
- [ ] **G16.D** Retire old templates and separate planner and executor
  - Gap: `simple_plan.rs` and the arena program are deleted; lowering (`planner/{access_path,compiled,direct}.rs`) is still in `trixdb-sql` because it reads `ReadContext` and builds executor plans.

## [G17 — Unify compiled mutations](../G17.md)

- [x] **G17.A** Stable candidate selection
  - Path `execute_statement` -> `update_tracked`/`delete_tracked` select from a frozen view, dedupe `(partition, key)`, evaluate the predicate once, order and limit, then apply; `merge_tracked` reads its frozen view.
  - Previous The scan predicate was used only for access selection, so residual-failing rows were written.
  - Witness `update_and_delete_apply_the_residual_predicate` in `crates/trixdb/tests/g12_g17_mutation.rs`, unrun. MySQL assigns left to right, Oracle from the old row.
  - Review 938398f SOURCE crates/trixdb-sql/src/dml.rs update_tracked
- [x] **G17.B** Ordered effects, constraints and triggers
  - Path Client `INSERT`/`UPDATE`/`DELETE`/`MERGE` with `RETURNING` (upsert and `INSERT ... SELECT` included) -> `session/execute.rs::run_admitted` returns the stored, trigger-adjusted images as rows -> facade `execute_returning`; TNS `RETURNING ... INTO` is stripped in `parser.rs` and answered as `Reply::Returning` -> Oracle `UPDATE`/`MERGE` check primary and unique keys at statement end (`TableWriter::defer_uniqueness`), MySQL per row.
  - Previous `RETURNING` only as PL/SQL `INTO`; uniqueness row by row in both dialects.
  - Witness `crates/trixdb/tests/g17_returning.rs`, unrun. Limits: `tnswire` frames OUT binds for python-oracledb thin only and refuses other drivers before execution; array execution with `RETURNING` and `INSTEAD OF` views are refused. During a key-changing Oracle `UPDATE`, row triggers that read the updated table do not see the pending rows (Oracle raises ORA-04091).
  - Review 4b801c9 SOURCE crates/trixdb-sql/src/dml.rs store_deferred
- [x] **G17.C** Restart, undo and safe replay
  - Path `insert_tracked` and `merge_tracked` return `DmlCounts` -> `DoneOutput::Write` -> `MutationResult.matched` / `changed`; for MySQL `ON DUPLICATE KEY UPDATE` and `REPLACE` these are the `CLIENT_FOUND_ROWS` and default affected-row values, not row counts; restart and batch undo as before.
  - Previous `INSERT`, `INSERT ALL` and `MERGE` reported no matched or changed counts.
  - Witness `crates/trixdb/tests/g17_restart.rs` (trigger writes undone and sequence values kept across a READ COMMITTED restart; timing based), unrun.
  - Review 90d0b01 SOURCE crates/trixdb-sql/src/dml.rs DmlCounts
- [x] **G17.D** All mutation entry points share the pipeline
  - Path text, prepared, `MERGE`, `INSERT ALL`, upsert, view, trigger-body and referential writes go through `TableWriter`; the array `INSERT` drivers call the same `insert_row_effects_parts` and `verify_written` and are used only for trigger-free targets. Referential actions: `TableWriter::finish` -> `apply_referential_actions`.
  - Previous `constraints::release_children` physical cascades, global trigger refusals and duplicate write sequences are removed.
  - Witness `referential_actions_fire_child_triggers` and `replacing_a_parent_key_does_not_run_on_delete_actions` (`crates/trixdb/tests/g17_mutation_program.rs`), unrun. `any_triggers` remains only to seed `CURRVAL`.
  - Review a25f364 SOURCE crates/trixdb-sql/src/dml.rs apply_referential_actions

## [G18 — Redesign the embedded API](../G18.md)

- [x] **G18.A** Builder and lifecycle contract
  - Path `Database::{builder,open,in_memory}` -> `DatabaseBuilder` validation -> `Engine::*_with_options`; `sync`/`close`/`shutdown` -> `Engine` lifecycle; `session()` refuses after shutdown.
  - Previous Unvalidated builder, `open` bypassing it, no close or shutdown, infallible `session()`.
  - Witness `shutdown_refuses_every_way_of_opening_a_session` (`crates/trixdb/tests/goal_e_api.rs`), unrun. Running listeners are not stopped by `shutdown`; their new logins are refused.
  - Review de497d9 SOURCE crates/trixdb/src/lib.rs DatabaseBuilder
- [x] **G18.B** Session and statement ownership
  - Path `Database::{session,session_with,login,authenticate,session_authenticated,session_verified}` -> `Engine`; `Session::{transaction_status,cancellation}`; compile-time Send/Sync bounds in `lib.rs`.
  - Previous `SessionOptions`, infallible constructors and a second guard scope counter.
  - Witness Compile-fail doctests pin exclusive borrow and non-`Clone` session; unrun.
  - Review de497d9 SOURCE crates/trixdb/src/lib.rs session_verified
- [x] **G18.C** Guarded transactions and savepoints
  - Path `TransactionGuard::begin` -> `Session::begin_guarded_transaction`; while that scope is active `commit`, `rollback`, `START TRANSACTION`, autocommit and implicit-commit DDL are refused from SQL, stored code and the raw API (`refuse_if_guarded`); `SavepointGuard` nests and `release` releases.
  - Previous Only the statement text was classified, so `CALL` of a committing unit ended the scope; `release` did nothing.
  - Witness `crates/trixdb/tests/g18_guard.rs`, unrun. A leaked (`mem::forget`) guard is recovered by `Session::reset`.
  - Review cdb3c41 SOURCE crates/trixdb-sql/src/session/mod.rs refuse_if_guarded

## [G19 — Implement typed parameters and results](../G19.md)

- [x] **G19.A** Typed bind layout and borrowed values
  - Path `execute_prepared_bound` -> `execute_prepared_as` sets `BindLayout::declared` -> `Binder` reads each placeholder under its type (`typed_bind`), so expressions, set operations and `RETURNING` type from it; `Session::prepare_typed` describes under the same types. Such a handle or execution takes no direct plan (`simple_plan_cached`, `prepare_declared`), and a retyped execution no compiled artifact; the clone's mutation program slot starts empty.
  - Previous Only a bind projected unchanged by a single prepared `SELECT` kept its type, patched onto the cursor afterwards.
  - Witness `declared_types_type_expressions_set_operations_and_returning` (`g19_typed_null.rs`), unrun (it does not exercise `RETURNING`). A bind with no declaration has no domain to preserve and describes as character data, which the G19 text allows: it asks a domain of typed NULLs.
  - Review cfff38f SOURCE crates/trixdb-sql/src/session/prepared.rs prepare_declared
- [x] **G19.B** Parameter shapes and retention
  - Path `BindParams` for tuples (to 12), arrays, slices and vectors of one type, `params!`, `params_bound!` and explicit `Param` -> copied once into `BoundParam`.
  - Previous No tuple or typed collection forms.
  - Witness `tuples_arrays_and_slices_bind_positionally`, unrun. Array references are accepted only for `Value`, so `&[]` still infers.
  - Review 49467f3 SOURCE crates/trixdb/src/typed.rs tuple_binds
- [x] **G19.C** Result classification and cardinality
  - Path `typed::{query_one,query_optional,query_scalar,query_optional_scalar}` -> `query_statement_ref` -> `Session::query`/`query_prepared_bound` (row-only preflight), pulling one extra row; `OwnedRowIter` and `LendingCursor::next_ref`.
  - Previous Tuple-returning helpers in `lib.rs`.
  - Witness `query_helpers_distinguish_cardinality_and_absent_from_null` (`goal_e_api.rs`), unrun.
  - Review de497d9 SOURCE crates/trixdb/src/typed.rs query_optional_scalar
- [x] **G19.D** Bounded cursor fetch and row lifetime
  - Path both servers and embedded callers -> `QueryCursor::fetch_bounded` (row and byte limits, deferred pending row, explicit `eof`, hard cap); `execute_many_stream` -> `BatchMode::{Atomic,ChunkCommit}`.
  - Previous A hard-cap failure could drop the deferred row; no streaming batch input.
  - Witness `streaming_batch_has_explicit_atomic_and_chunk_commit_modes` and the `prepared.rs` deferred-row tests, unrun.
  - Review 85ff3fe SOURCE crates/trixdb-sql/src/prepared.rs fetch_bounded

## [G20 — Stream both network protocols](../G20.md)

- [x] **G20.A** Connection ownership and worker limits
  - Path MySQL `serve_with_listener` -> `TrixdbShim` -> `run_worker`/`stream_outcome`; TNS `TrixdbBackend` -> `Workers::admit` -> `spawn_blocking`. Both bound sessions, statements, bytes, fetch, deadlines and workers; `TnsOptions::write_timeout` -> `tnswire` `ServerConfig`.
  - Previous Unbounded blocking helper and no TNS write deadline.
  - Witness `a_peer_that_stops_reading_times_the_write_out` in `tnswire`, unrun. Requires sibling `c484b19`, which includes `98d81f4`.
  - Review de497d9 SOURCE crates/trixdb-server-tns/src/lib.rs write_timeout
- [ ] **G20.B** Byte and row backpressure on both protocols
  - Gap: LOB locators exist only for the compact thin dialect (python-oracledb thin, oracle-rs). ojdbc, ODP.NET and OCI frame LOB columns and the LOB RPC differently, and no source for those layouts is in the repository or the Cargo registry (`oracle-rs` speaks only the compact dialect; vendor drivers are binaries), so writing them would be guesswork; closing this needs captures from a real server and each client. REF CURSOR results also receive LOB values inline; LOB write, trim and temporary LOBs are refused; CLOB offsets count characters, not UTF-16 units; the compact layout was taken from `oracle-rs`, not captured from a server.
  - Landed Oracle `CLOB`/`BLOB` (catalog tag 19) -> `column_meta` types 112/113 when `DescribeCaps::lob_locators` -> `tnswire` `lob.rs` (`LobStore` bounded by bytes, function 0x60 READ / GET_LENGTH / CHUNK_SIZE); an evicted locator reads ORA-22922. Row and byte credit on both protocols as before. Witness `tnswire/src/lob.rs` byte fixtures, `descriptors_and_encoded_values_agree_byte_for_byte`, `oracle_rs_reads_lobs_through_locators_in_chunks`, unrun. Requires sibling `c484b19` (d12f9a1).
- [x] **G20.C** Actual status, cancellation and shutdown settlement
  - Path `insert_tracked` / `merge_tracked` -> `DmlCounts` -> `DoneOutput::Write` -> `TrixdbShim` `ok_response` / `RowWriter::finish_with` -> vendored `opensrv-mysql` (`vendor/opensrv-mysql/PATCHES.md`): warning count, terminator status flags, `CLIENT_FOUND_ROWS`, login/ping/`USE` status. Cancellation and worker settlement as traced under D.
  - Previous `opensrv-mysql` 0.7 wrote zero warnings and empty terminator flags; `INSERT`/`MERGE` reported no matched/changed.
  - Witness `wire.rs::ok_packets_carry_warnings_and_matched_or_changed_rows`, `g12_g17_mutation.rs::insert_and_merge_report_matched_and_changed_rows`, unrun. The column-definition EOF for clients without `CLIENT_DEPRECATE_EOF` still has empty flags. Lockfiles need regeneration for the path dependency.
  - Review fa89347 SOURCE crates/trixdb-server-mysql/src/session.rs ok_response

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

- [x] **F1** Follow a real prepared query and a constrained write from the embedded API. Account for any surviving old owner.
  - Path Prepared read and constrained write traced under A and B of [INTEGRATION](INTEGRATION.md). Point and index reads run `planner/direct.rs` plans derived from the bound tree (`simple_plan.rs` is deleted). Surviving old owners: `trixdb-sql` as the real session/engine owner behind `trixdb-engine`, and the volcano operators.
  - Previous The `6e61bfe` trace through `compile_and_execute_plan` had no SQL caller.
  - Witness Source reading only; every symbol on the trace was located in the final tree.
  - Review bbe9595 SOURCE crates/trixdb-sql/src/planner/direct.rs execute_snapshot
- [x] **F2** Trace a stored definition with a different caller dialect through persistence and execution.
  - Path Oracle `CREATE` of a unit -> `persist_program_unit` -> reopen `Catalog::load` -> MySQL `CALL` / function / trigger -> `RightsContext::enter` with the stored language. See C of [INTEGRATION](INTEGRATION.md).
  - Previous Trigger path assumed the caller dialect.
  - Witness `definition_language.rs` cross-dialect cases, unrun. MySQL prepared-protocol `CALL` is not supported.
  - Review e115b7c SOURCE crates/trixdb-sql/src/rights.rs with_language
- [x] **F3** Trace each wire request through actual authentication, fetch, encoding and worker termination.
  - Path Both protocols traced from authentication through fetch, encoding, cancellation and worker end under D of [INTEGRATION](INTEGRATION.md).
  - Previous Breaks lost before signal install; MySQL refused `CREATE SESSION` only at the first command.
  - Witness Source reading only. `a_user_without_create_session_is_refused_at_the_handshake`, unrun. Protocol gaps are under G20.B and G20.C.
  - Review e115b7c SOURCE crates/trixdb-sql/src/session/mod.rs run_cancellable
- [x] **F4** Reconcile dependency edges, implementation gaps and deferred checks against the final tree.
  - Path Dependency edges read from every `Cargo.toml`, gaps and deferred checks reconciled under E of [INTEGRATION](INTEGRATION.md) and the final state section below.
  - Previous The withdrawn 70/70 claim and per-branch agent reports.
  - Witness The graph checker was not run, so `graph-exceptions.json` counts are unverified against this tree.
  - Review e115b7c SOURCE crates/trixdb-engine/src/lib.rs upgrade_database_catalog

Record the pre-G08 revision, sibling state, unresolved risks and first stabilization action.
