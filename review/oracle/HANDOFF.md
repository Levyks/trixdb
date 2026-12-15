# Handoff: Goals 2 and 3, 2026-12-15

All work is on `master` in `trixdb`. Nothing is pushed. Neither goal meets its
spec's exit criteria, and the architecture ceiling was not reached.

"Before" below means commit `92152d2`, the point where this session took over
from the Gemini session (its uncommitted work, committed as it stood).

## Verification of the final code

| Check | Before | Now |
|---|---|---|
| SQL integration tests (today's suite) | 578 passed, 33 failed, 1 ignored, 1 does not compile | 612 passed, 0 failed, 1 ignored |
| Workspace tests, all features | not run in this form | 1016 passed, 0 failed, 1 ignored |
| `../tnswire` tests | not run | 102 passed, 0 failed |
| Clippy, `-D warnings` | not run (test build had warnings) | clean |
| Comparison corpus, no Oracle (682 cases) | 511 | 643 |
| Comparison corpus, Oracle 23 | never run | 622 |
| Comparison corpus, Oracle XE 11g | never run | 613 |
| 500 generated queries against Oracle 23 | never run | 500 match |

Driver smoke (oracle-rs on tokio and smol, python-oracledb, ODP.NET, ojdbc11,
ojdbc8) passed. The ojdbc8 run is from before the Goal 3 merge; the others are
part of the workspace tests above.

## What was done

**Goal 2 (Oracle behaviour and types)**
- DDL, DML and PL/SQL blocks from the unfinished Gemini work are wired in.
- Oracle sessions default to READ COMMITTED; MySQL and SERIALIZABLE keep
  snapshot reads.
- JSON, UUID, unsigned integers, ENUM, `TIMESTAMP WITH LOCAL TIME ZONE`.
- `ON DUPLICATE KEY UPDATE`, `REPLACE INTO`, `INSERT IGNORE`, `AUTO_INCREMENT`,
  `LAST_INSERT_ID`.
- Hierarchical queries, `PIVOT`/`UNPIVOT`, recursive `WITH`, ordered-set
  aggregates, `FETCH FIRST ... WITH TIES`, synonyms, comments, temporary tables.
- The comparison runner now talks to a real Oracle through a JDBC bridge.

**Goal 3 (speed)**
- Filtering during the scan; unread columns are not decoded.
- Index order used for `ORDER BY`; only the top rows are kept when sorting.
- Key lookups in joins; filters pushed below joins; `EXISTS`/`IN` as hash
  semi-joins.
- Less copying in transactions and in-memory deletes; less parsing work.
- Fixed: `EXISTS` failed through prepared statements.
- Fixed after the merge: views, subqueries and `WITH` over a lookup join
  returned NULL for the joined table's columns.

## Speed against SQLite

Times slower than SQLite (p50), in memory / on file. Below 1.0 is faster.
"Now" is `goal3-merged.md`; results matched SQLite in every workload.

| Workload | Before | Now |
|---|---|---|
| Range filter, top 25 | 617 / 589 | 5.8 / 5.4 |
| Join, filter, top 50 | 166 / 212 | 4.1 / 5.1 |
| Join 10k x 2k | 8.2 / 8.7 | 2.2 / 2.3 |
| Wide-table scan | 9.4 / 10.6 | 5.4 / 6.6 |
| Literal-text key lookup | 10.9 / 6.2 | 8.1 / 4.6 |
| `EXISTS`, prepared | failed | 1.2 / 1.6 |
| Window functions | 1.2 / 1.3 | 0.95 / 1.0 |
| Report (left join, group by) | 3.6 / 4.1 | 3.0 / 3.2 |
| Delete by indexed range | 7.6 / 2.8 | 4.3 / 2.5 |
| Prepared key lookup | 4.9 / 1.6 | 5.1 / 1.8 |
| Secondary index, several rows | 6.4 / 4.1 | 6.7 / 4.1 |
| Batch insert, 1000 rows | 5.6 / 7.3 | 7.0 / 7.6 |
| Single insert | 3.1 / 1.6 | 3.3 / 1.5 |
| Update, non-indexed | 3.6 / 1.5 | 4.7 / 1.4 |
| Mixed 80/20, 8 threads | 1.3 / 0.29 | 1.7 / 0.25 |

How to read the last rows: a ratio moves when SQLite's own time moves. TrixDB's
absolute time for the non-indexed update and the 8-thread mix did not rise.
Batch insert in memory may really be slower (8.8 us a row before, 9.4 and 11.6
in two runs now); it has not been investigated.

## Goal 3 Pass 2 (Ideas 1–5, `goal3-pass2.md`)

Implemented Ideas 1–5 across storage, planner, execution, and statement caching:
1. Lock check `current_seq()` short-circuit (`dml.rs`, `upsert.rs`, `filter.rs`, `session/execute.rs`), `row_and_index_keys` stack slice reuse, and pre-compiled `BatchInsertCell` in `drive_insert_batch`.
2. `DirectPointSpec` (`txn.get` / `scan_visit` bypass of `LazyScan` for unique PK/secondary lookups) in `simple_plan.rs` + bind-independent `LogicalQuery` template caching (`BoundExpr::BindSlot`, `CompiledQueryTemplate`, `instantiate_logical_query`).
3. Offset-indexed `ROW_FORMAT_V2` in `trixdb-storage/src/key_codec.rs` (backwards-compatible with `ROW_FORMAT_V1`) + O(1) projected column jumps + `decode_row_v2_complement_into` for filtered scans.
4. Zero-dependency `FxHasher`/`FxHashMap`/`FxHashSet` in `executor/mod.rs`, single-`String` specializations in `HashAggregateExec` and `HashJoinExec`, single-`Int64` specialization in `HashJoinExec`, and O(1) hash-bucket dedup in `DistinctExec` and `SetOpExec`.
5. Conservative literal-normalized statement cache (`try_normalize_literals` + separate `norm_entries` LRU map preserving exact-SQL `TextCache` LRU eviction semantics).

### Verified checks (Post-Pass-5, 2026-12-15)
- `cargo test -p trixdb-core`: 13 passed, 0 failed.
- `cargo test -p trixdb-storage --features fault-injection`: 137 passed, 0 failed (unit 42, format_marker 8, frozen_read_view 5, inline_commit 7, key_codec_property 12, memory_tree 12, recovery_matrix 13, redb_kv 9, scan_visit 7, scan_visit_reverse 5, storage_matrix 5, txn 12).
- `cargo test -p trixdb-sql --features test-support`: 76 unit passed, 613 integration passed (1 ignored: `z_ablation::scan_ablation`), 109 `integration_test_support` passed, 0 failed.
- `cargo test -p trixdb-server-tns`: 8 unit + 11 backend passed, 0 failed.
- `cargo test -p trixdb --features "tns,tns-smol"`: 46 passed (including `network_oracle_rs`, `network_smol_oracle_rs`, `network_jdbc`, `network_dotnet_odp`, `network_python_oracledb`), 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean (0 warnings).
- `../tnswire` `cargo test`: 98 passed (79 unit, 11 `end_to_end`, 4 `frame_repro`, 3 `typed_session`, 1 doc-test), 0 failed.

### Full 4-run SQLite comparison (`goal3-merged.md` -> `goal3-pass2.md`, p50 ratio mem / file)
| Workload | Before (`goal3-merged`) | After (`goal3-pass2`) |
|---|---:|---:|
| `point_pk_literal_text` | 8.11x / 4.64x | **1.85x / 1.18x** |
| `point_pk_prepared` | 5.07x / 1.76x | **3.58x / 1.23x** |
| `point_pk_text` | 5.04x / 1.53x | **3.71x / 1.32x** |
| `secondary_unique_lookup` | 4.67x / 2.01x | **3.17x / 1.54x** |
| `secondary_multi_lookup` | 6.70x / 4.11x | **5.30x / 3.47x** |
| `topk_range_filter` | 5.75x / 5.42x | **5.59x / 5.00x** |
| `wide_projected_scan` | 5.43x / 6.55x | **4.43x / 5.63x** |
| `join_selective_topk` | 4.08x / 5.06x | **3.64x / 4.80x** |
| `join_10k_x_2k` | 2.21x / 2.30x | 2.33x / 2.46x |
| `report_leftjoin_groupby_having` | 2.99x / 3.22x | **2.39x / 2.65x** |
| `exists_semijoin` | 1.23x / 1.55x | **1.15x / 1.52x** |
| `window_row_number` | 0.94x / 1.03x | 0.99x / 1.02x |
| `window_top3_per_group` | 0.95x / 1.04x | 0.95x / 1.05x |
| `insert_batch_1000` | 7.05x / 7.58x | **6.11x / 7.17x** |
| `delete_indexed_range` | 4.26x / 2.54x | **3.59x / 1.26x** |
| `mixed_80_20_t4` | 1.97x / 0.38x | 2.00x / 0.72x |
| `mixed_80_20_t8` | 1.66x / 0.25x | **1.48x** / 0.29x |

## New tests (32)

| Suite | Test | Before | Now |
|---|---|---|---|
| dialect_types | mysql_json_paths_and_operators | fail | pass |
| dialect_types | oracle_json_value_query_exists | fail | pass |
| dialect_types | uuid_unsigned_and_enum_columns | fail | pass |
| dialect_types | auto_increment_and_last_insert_id | fail | pass |
| dialect_types | on_duplicate_key_update_and_replace | fail | pass |
| dialect_types | timestamp_with_local_time_zone_follows_the_session | fail | pass |
| oracle_functions | hierarchy_paths_roots_leaves_and_sibling_order | fail | pass |
| oracle_functions | ordered_set_aggregates | fail | pass |
| oracle_functions | intervals_lobs_quotes_and_zones | fail | pass |
| oracle_functions | recursive_with_walks_a_hierarchy_and_reports_cycles | fail | pass |
| oracle_functions | fetch_first_with_ties_and_percent | fail | pass |
| oracle_functions | pivot_and_unpivot | fail | pass |
| oracle_functions | mysql_date_uuid_and_group_concat_functions | fail | pass |
| oracle_wiring | temporary_rows_are_private_and_follow_on_commit | fail | pass |
| oracle_wiring | synonyms_resolve_and_appear_in_the_dictionary | fail | pass |
| oracle_wiring | comments_appear_in_the_dictionary | fail | pass |
| oracle_wiring | identity_and_virtual_columns_refuse_supplied_values | fail | pass |
| oracle_wiring | merge_and_insert_all_run_through_the_session | fail | pass |
| oracle_wiring | a_failing_block_undoes_only_its_own_work | pass | pass |
| oracle_wiring | read_only_sessions_refuse_writes_inside_blocks | does not compile | pass |
| read_committed | an_open_cursor_keeps_its_snapshot_across_later_statements | fail | pass |
| read_committed | a_concurrent_unique_value_is_refused_not_duplicated | fail | pass |
| read_committed | a_parent_removed_after_the_child_was_checked_still_fails_the_commit | fail | pass |
| query_paths | top_n_and_ordered_index_scans_match_a_full_sort | pass | pass |
| query_paths | ordering_over_partitions_and_contradictory_ranges | pass | pass |
| query_paths | unique_lookup_joins_match_a_nested_loop | pass | pass |
| query_paths | pushed_down_join_filters_match_filtering_after_the_join | pass | pass |
| query_paths | semi_joins_match_per_row_evaluation | pass | pass |
| query_paths | prepared_statements_run_subqueries | fail | pass |
| query_paths | joins_inside_views_and_subqueries_keep_their_columns | fail | pass |
| key_codec | reused_slot_decode_matches_fresh_decode_across_rows | does not compile | pass |
| key_codec | skipped_columns_are_still_validated | pass | pass |

The `query_paths` tests that passed before are guards: they check that the new
fast paths give the same answers as the plain ones. The `key_codec` "before"
results are against `d621887`, not `92152d2`.

## Existing tests that changed

These changes alter what is expected, so check them if you disagree with the
behaviour.

- **Default isolation is now READ COMMITTED for Oracle.** Tests that rely on
  snapshot reads now ask for SERIALIZABLE first (`c4_isolation`,
  `catalog_pinning`, `fake_frontend`, `p1_update`, `embedded`), and the
  default-isolation tests expect the new default (`c4_isolation`,
  `read_committed`).
- **Features that were refused now work, so "expect an error" became "expect
  the result":** `SET TRANSACTION READ ONLY`, SERIALIZABLE,
  `DEFAULT ON NULL`, `CREATE TABLE AS SELECT`, PL/SQL arithmetic and `IF`.
- **Error codes are now Oracle's:** ORA-00979 and ORA-01438.
- **`SELECT 1, X FROM DUAL`** became `SELECT 1, DUMMY FROM DUAL`.
- **Comparison corpus:** expectations Oracle contradicted now hold Oracle's
  answer (time zone offsets, trigger `before_row`, ORA-01841, ORA-25155,
  `CONNECT BY` and storage clause order, `TEXT` columns in setups). TrixDB still
  accepts the `NATURAL JOIN` case that Oracle rejects.
- **Test code only:** a new struct field in `planner_smoke`, and a more
  expensive query in the TNS cancellation test (same assertions).

## What is missing or unverified

**Features**
- Stored functions, procedures, packages and triggers.
- `ROWID`, `UID`, materialized views, function-based indexes, `DISABLE`
  constraint state, named time zones, `LATERAL`, `KEEP (DENSE_RANK ...)`,
  `GET_DDL`, some `ALTER SESSION` settings.
- `DATE` literals, `SYSDATE` and date arithmetic are reported to clients as
  `TIMESTAMP`.
- Writers wait at most 5 s for a lock; Oracle waits without limit.

**Not verified**
- MySQL features against a real MySQL or MariaDB server.
- Anything without a corpus case, including JSON functions, local timestamps,
  lock waits and write conflicts between concurrent sessions.
- Memory use and allocations.

**Speed work not done**
- No plan caching; small lookups spend most of their time planning.
- Point lookups, batch insert, secondary multi-row lookups.
- Join and aggregate keys still allocate per row.
- The first write while a read view is open probably copies the whole
  transaction write buffer (not measured).
- Semi-joins need one inner table and equality correlation; correlated `NOT IN`
  runs row by row.
- Goal 3 items P8.3-P8.6, P8.8-P8.11, P8.13 and P8.14 are not done; P8.1, P8.2,
  P8.7 and P8.12 are partial.

**Loose ends**
- Two tests have failed once each and passed on rerun:
  `concurrent_cancel_interrupts_insert_batch` (timing) and
  `reinsert_before_sweep_uses_membership_not_bytes` (cause unknown).
- `cargo fmt --check` is not clean; nothing was reformatted.
- The merged branch `goal3-optimize` still exists and can be deleted.

## Rerun it

From `trixdb`:

```powershell
python -B review/roadmap/check.py root 1800 test --workspace --all-features
```

```powershell
python -B review/roadmap/check.py bench 1800 run --release --bin sqlite_vs_trixdb
```
