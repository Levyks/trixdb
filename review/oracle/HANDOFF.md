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

## Goal 3 Pass 3 (Profiler-Backed Passes A–D, `goal3-pass3.md`)

Executed profiler-backed optimization passes **A–D** (`d01fa17`, `330ad58`, `830d83c`, `bc76cce`, `33a42e5`) using the added `bench/src/bin/profile_hotpaths.rs` (`CountingAlloc` + section timing + `trixdb_storage::profile`), keeping `redb` intact:

- **Pass A (`d01fa17`):** Zero-alloc direct-slice predicate pushdown on `ROW_FORMAT_V2` (`RawV2Row`, `RawCol<T>`, `RawSlicePred` in `key_codec.rs` and `rowstore/scan.rs`).
- **Pass B (`330ad58`):** Zero-copy `KvSnapshot::get_with` (`InMemorySnapshot`, `RedbSnapshot`, `Transaction::get_with`, `FrozenReadView::get_with`), shared `empty_write_buf()`, `Storage::read_snapshot_with` (no `Transaction` or `WriterLease` for read-only autocommit queries), stack `row_key_i64_buf` + `index_key_pk_suffix_slice`, constant `LIMIT`/`FETCH FIRST` + `DirectIndexRangeSpec` + E4 streaming `SimpleIndexExec`, and zero-alloc `eval_simple_cmp_raw`.
- **Pass C (`830d83c`, `33a42e5`):** Partitioned write overlay (`PartitionWriteOverlay = BTreeMap<PartitionId, BTreeMap<Vec<u8>, WriteOp>>`), zero-alloc `Transaction::contains_key`, `Transaction::set_suppress_statement_undo` for fresh non-READ-COMMITTED autocommit batches, `key_codec::encode_row_into` + `WriteScratch`, early return in `enforce_unique_indexes_impl` when a table has no unique indexes, and skipped unused guard-owner encoding.
- **Pass D (`bc76cce`):** Intrusive `JoinHashIndex` (`BucketSpan { head, tail }` + `next_build_row: Vec<u32>` eliminating per-bucket `Vec<usize>` and probe candidate copies), pre-combine 3-valued `eval_split_truth` residual evaluation and `drain` implementations on `HashJoinExec` and `LookupJoinExec`, and `ProjectExec::drain` `RowBuf` reuse.

### Profiled per-op allocation & timing improvements (`profile_hotpaths`, mem / file)
- `point_pk_prepared`: `2.50 µs` (`21` allocs) -> **`1.51 µs` (`12.0` allocs)** mem; `4.40 µs` (`30` allocs) -> **`3.90 µs` (`21.0` allocs)** file.
- `secondary_unique_lookup`: `3.31 µs` (`32` allocs) -> **`1.66 µs` (`19.0` allocs)** mem; `4.46 µs` (`42.9` allocs) -> **`3.24 µs` (`29.9` allocs)** file.
- `secondary_multi_lookup`: `18.43 µs` (`198.9` allocs) -> **`5.86 µs` (`45.0` allocs)** mem; `25.27 µs` (`210` allocs) -> **`8.30 µs` (`56.1` allocs)** file.
- `topk_range_filter`: `64.51 µs` (`683` allocs) -> **`21.99 µs` (`66.0` allocs)** mem; `67.87 µs` (`697` allocs) -> **`27.01 µs` (`77.0` allocs)** file.
- `report_leftjoin_groupby_having`: `8,019.91 µs` (`46,117` allocs) -> **`7,270.27 µs` (`37,397` allocs)** mem; `8,293.30 µs` (`46,803` allocs) -> `8,496.41 µs` (`38,072` allocs) file.
- `insert_batch_1000`: `57,720` allocs (`4,095` reallocs) -> **`47,725` allocs (`89` reallocs)** mem (`47,410` allocs / `80` reallocs file).

### Verified checks (Post-Pass-D, `33a42e5`)
- `cargo test --workspace`: all workspace test targets passed with 0 failures (`trixdb` 44 integration tests + 1 doctest, `trixdb-core` 13, `trixdb-difftest` 5, `trixdb-server-tns` 8+11, `trixdb-sql` 76 unit + 613 integration with 1 ignored `z_ablation::scan_ablation` + 109 `integration_test_support`, `trixdb-storage` 42 unit + 65 default-feature integration tests).
- `cargo test -p trixdb-storage --features fault-injection`: 137 passed, 0 failed (adds `recovery_matrix` 13 passed).
- `cargo test -p trixdb --features "tns,tns-smol"`: 45 integration tests + 1 doctest passed, 0 failed (adds `smol_runtime_serves_oracle_rs_end_to_end`).
- `cargo clippy --workspace --all-targets -- -D warnings`: clean (0 warnings); `cargo clippy --manifest-path bench/Cargo.toml --bin profile_hotpaths --bin sqlite_vs_trixdb -- -D warnings`: clean (0 warnings).
- `../tnswire` `cargo test --workspace`: 98 passed (79 unit, 11 `end_to_end`, 4 `frame_repro`, 3 `typed_session`, 1 doc-test), 0 failed.

### Full 4-run SQLite comparison (`goal3-pass2.md` -> `goal3-pass3.md`, p50 ratio mem / file)
| Workload | `goal3-pass2` | `goal3-pass3` | p50 µs (trix mem / file) |
|---|---:|---:|---:|
| `point_pk_prepared` | 3.58x / 1.23x | **2.37x / 0.91x** | 1.86 / 2.51 |
| `point_pk_text` | 3.71x / 1.32x | **2.49x / 0.96x** | 1.98 / 2.70 |
| `point_pk_literal_text` | 1.85x / 1.18x | **1.49x / 0.96x** | 3.85 / 4.47 |
| `secondary_unique_lookup` | 3.17x / 1.54x | **2.06x / 1.14x** | 2.24 / 3.61 |
| `secondary_multi_lookup` | 5.30x / 3.47x | **2.58x / 1.67x** | 9.61 / 10.06 |
| `topk_range_filter` | 5.59x / 5.00x | **2.23x / 2.21x** | 25.61 / 30.41 |
| `wide_projected_scan` | 4.43x / 5.63x | 4.49x / 6.14x | 1931.40 / 2638.60 |
| `join_selective_topk` | 3.64x / 4.80x | **3.25x / 4.60x** | 385.20 / 516.10 |
| `join_10k_x_2k` | 2.33x / 2.46x | 2.35x / 2.52x | 7111.90 / 7719.40 |
| `report_leftjoin_groupby_having` | 2.39x / 2.65x | **1.96x / 2.24x** | 6899.30 / 7705.50 |
| `exists_semijoin` | 1.15x / 1.52x | 1.17x / 1.64x | 2183.50 / 3044.20 |
| `window_row_number` | 0.99x / 1.02x | **0.94x / 1.01x** | 5332.50 / 5628.10 |
| `window_top3_per_group` | 0.95x / 1.05x | **0.90x / 1.07x** | 5078.60 / 5883.80 |
| `insert_single` | 3.49x / 1.54x | **3.40x / 1.52x** | 18.14 / 1264.11 |
| `insert_single_read_committed` | 4.05x / 1.55x | **3.32x / 1.50x** | 18.87 / 1118.35 |
| `insert_batch_1000` | 6.11x / 7.17x | **5.60x** / 7.95x | 7.60 / 41.61 |
| `update_nonindexed` | 5.34x / 1.43x | **4.42x** / 2.09x | 20.12 / 2054.46 |
| `update_indexed` | 5.83x / 1.76x | **4.72x / 1.50x** | 35.43 / 4035.95 |
| `delete_indexed_range` | 3.59x / 1.26x | 3.75x / 1.66x | 200.55 / 5389.20 |
| `mixed_80_20_t1` | 2.57x / 1.60x | 2.71x / **1.54x** | 4.03 / 269.83 |
| `mixed_80_20_t4` | 2.00x / 0.72x | **1.65x / 0.56x** | 4.23 / 198.21 |
| `mixed_80_20_t8` | 1.48x / 0.29x | 1.50x / 0.30x | 5.27 / 176.29 |

0 failures and 0 mismatches across all 22 workloads x 4 engines.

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
