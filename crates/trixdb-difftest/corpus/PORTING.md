# Corpus port accounting

Source cases: 729. Ported: 682. Excluded: 47.
Teardowns are dropped: every case gets a fresh database.
Translation-only goldens (`translate/*.txt`) are DbSaci string rewrites and are not ported.
Expected failures on TrixDB are in `../expected-failures.txt`.

## Excluded

| Case | Reason |
|---|---|
| `ansi_aggregates::group_by_expression` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `ansi_aggregates::string_agg_ordered` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `ansi_select::boolean_comparison_scalar` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `binds::placeholder_inside_string_literal_is_not_a_bind` | bind-count/framing probe, not server semantics |
| `binds::surplus_bind_values_are_ignored` | bind-count/framing probe, not server semantics |
| `data_dictionary::all_tables_has_owner` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::all_mview_logs_is_queryable_and_empty` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::all_mview_comments_is_queryable_and_empty` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::all_object_tables_is_queryable_and_empty` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::all_ind_expressions_is_queryable_and_empty` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::ide_introspection_stub_views_all_resolve_empty` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `data_dictionary::product_component_version_has_a_row` | DbSaci facade/content expectation; real Oracle contents differ (analysis §6) |
| `dml::insert_multi_row_values` | multi-row VALUES is 23ai only |
| `dml::update_with_returning_clause` | proxy-specific RETURNING result shape |
| `dml::insert_with_returning_clause` | proxy-specific RETURNING result shape |
| `error_codes::error_message_has_no_sqlstate_prefix` | proxy error formatting |
| `error_codes::statement_timeout_is_user_cancel` | pg_sleep |
| `oracle_ddl::global_temporary_table_redeclare_is_idempotent` | DbSaci policy; native Oracle raises |
| `oracle_dialect::session_survives_a_statement_error` | premise is false on real Oracle |
| `oracle_dialect::large_result_set_streams_back` | scale probe over generate_series |
| `result_streaming::*` (11 cases) | wire prefetch/scale probes over generate_series; not SQL semantics |
| `schemas::another_schema_is_visible_in_all_tables` | needs a second database user; owned by lane 1 (P3 identities) |
| `schemas::cross_schema_qualified_read` | needs a second database user; owned by lane 1 (P3 identities) |
| `schemas::public_is_the_search_path_fallback_unqualified` | PostgreSQL search_path |
| `schemas::public_reachable_when_explicitly_qualified` | PostgreSQL public schema |
| `schemas::alter_session_current_schema_redirects_unqualified_names` | needs a second database user; owned by lane 1 (P3 identities) |
| `time_zones::sys_context_sessiontimezone` | invalid USERENV parameter on Oracle |
| `time_zones::raw_timestamptz_carries_session_offset_region` | client wire encoding probe |
| `time_zones::raw_timestamptz_carries_session_offset_fixed` | client wire encoding probe |
| `types::big_integer` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `types::text` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `types::empty_string_reads_back_as_null` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `types::null_text` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `types::bytea_type` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `types::boolean_result_maps_to_number_one_zero` | PostgreSQL type, function or boolean projection; invalid Oracle before 23ai |
| `unimplemented::sys_refcursor_is_ora_3001` | asserts a DbSaci gap for a supported Oracle feature |
| `unimplemented::pipelined_function_is_ora_3001` | asserts a DbSaci gap for a supported Oracle feature |

## Changed from source

| Case | Change |
|---|---|
| `cte::recursive_with_hierarchy` | `-- setup: INSERT INTO cte_tree VALUES (1, NULL), (2, 1), (3, 2), (4, 2)` -> `-- setup: INSERT INTO cte_tree VALUES (1, NULL) / -- setup: INSERT INTO cte_tree VALUES (2, 1) / -- setup: INSERT INTO cte_tree VALUES (3, 2) / -- setup: INSERT INTO cte_tree VALUES (4, 2)` |
| `error_codes::invalid_regular_expression` | observed on XE 11.2 |
| `hierarchical::connect_by_iscycle_with_nocycle` | `-- setup: INSERT INTO emp_tree VALUES (91,'Loop A',92),(92,'Loop B',91)` -> `-- setup: INSERT INTO emp_tree VALUES (91,'Loop A',92) / -- setup: INSERT INTO emp_tree VALUES (92,'Loop B',91)` |
| `intervals::numtoyminterval_months` | month arithmetic on an interval does not clamp on Oracle |
| `merge_upsert::merge_update_reports_rowcount` | `-- setup: TRUNCATE mtgt` -> `-- setup: TRUNCATE TABLE mtgt` |
| `merge_upsert::merge_updates_the_row` | `-- setup: TRUNCATE mtgt` -> `-- setup: TRUNCATE TABLE mtgt` |
| `merge_upsert::merge_inserts_when_not_matched` | `-- setup: TRUNCATE mtgt` -> `-- setup: TRUNCATE TABLE mtgt` |
| `merge_upsert::merge_both_branches` | `-- setup: TRUNCATE mtgt` -> `-- setup: TRUNCATE TABLE mtgt` |
| `merge_upsert::merge_both_branches` | `-- setup: CREATE TABLE IF NOT EXISTS msrc2 (id INT, val TEXT)` -> `-- setup: CREATE TABLE msrc2 (id NUMBER(10), val VARCHAR2(50))` |
| `merge_upsert::merge_both_branches` | `-- setup: TRUNCATE msrc2` -> `-- setup: TRUNCATE TABLE msrc2` |
| `merge_upsert::merge_both_branches` | `-- setup: INSERT INTO msrc2 VALUES (1, 'upd'), (3, 'ins')` -> `-- setup: INSERT INTO msrc2 VALUES (1, 'upd') / -- setup: INSERT INTO msrc2 VALUES (3, 'ins')` |
| `merge_upsert::merge_matched_delete_clause` | `-- setup: TRUNCATE mtgt` -> `-- setup: TRUNCATE TABLE mtgt` |
| `merge_upsert::merge_matched_delete_clause` | `-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'keep'), (2, 'drop')` -> `-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'keep') / -- setup: INSERT INTO mtgt (id, val) VALUES (2, 'drop')` |
| `multi_table_insert::insert_all_unconditional` | `-- setup: TRUNCATE mti_a` -> `-- setup: TRUNCATE TABLE mti_a` |
| `multi_table_insert::insert_all_two_rows_land` | `-- setup: TRUNCATE mti_a` -> `-- setup: TRUNCATE TABLE mti_a` |
| `multi_table_insert::insert_all_into_two_tables` | `-- setup: TRUNCATE mti_a` -> `-- setup: TRUNCATE TABLE mti_a` |
| `multi_table_insert::insert_all_into_two_tables` | `-- setup: TRUNCATE mti_b` -> `-- setup: TRUNCATE TABLE mti_b` |
| `multi_table_insert::insert_first_conditional` | `-- setup: TRUNCATE mti_a` -> `-- setup: TRUNCATE TABLE mti_a` |
| `multi_table_insert::insert_first_conditional` | `-- setup: TRUNCATE mti_b` -> `-- setup: TRUNCATE TABLE mti_b` |
| `multi_table_insert::insert_first_conditional` | `-- setup: INSERT FIRST WHEN id <= 2 THEN INTO mti_a (id, v) VALUES (id, v) ELSE INTO mti_b (id, v) VALUES (id, v) SELECT g AS id, 'r' AS v FROM generate_series(1,4) g` -> `-- setup: INSERT FIRST WHEN id <= 2 THEN INTO mti_a (id, v) VALUES (id, v) ELSE INTO mti_b (id, v) VALUES (id, v) SELECT LEVEL AS id, 'r' AS v FROM dual CONNECT BY LEVEL <= 4` |
| `multi_table_insert::insert_all_from_select` | `-- setup: TRUNCATE mti_a` -> `-- setup: TRUNCATE TABLE mti_a` |
| `numeric_semantics::sum_of_cents_stays_exact` | `-- setup: INSERT INTO cents (amt) VALUES (0.01), (0.02), (0.03), (0.09)` -> `-- setup: INSERT INTO cents (amt) VALUES (0.01) / -- setup: INSERT INTO cents (amt) VALUES (0.02) / -- setup: INSERT INTO cents (amt) VALUES (0.03) / -- setup: INSERT INTO cents (amt) VALUES (0.09)` |
| `oracle_ddl::varchar2_length_enforced` | numeric code |
| `oracle_ddl::materialized_view_build_and_refresh` | PostgreSQL syntax |
| `oracle_ddl::unique_function_based_index` | numeric code |
| `oracle_nvl_decode::nanvl_replaces_nan` | NaN only exists in BINARY_DOUBLE |
| `plsql::block_cursor_where_current_of` | `-- setup: INSERT INTO plq_wco VALUES (1, 'a'), (2, 'b'), (3, 'c')` -> `-- setup: INSERT INTO plq_wco VALUES (1, 'a') / -- setup: INSERT INTO plq_wco VALUES (2, 'b') / -- setup: INSERT INTO plq_wco VALUES (3, 'c')` |
| `pseudocolumns_session::alter_session_current_schema_changes_userenv` | PostgreSQL schema |
| `pseudocolumns_session::alter_session_current_schema_changes_userenv` | PostgreSQL schema |
| `schemas::get_ddl_resolves_in_the_user_schema` | GET_DDL quotes both names |
| `sequences::currval_before_nextval_errors` | `-- error: currval` -> `-- error: ORA-08002` |
| `transactions_concurrency::read_only_transaction_rejects_writes` | `-- error: ORA-` -> `-- error: ORA-01456` |
| `types::dbms_lob_getlength` | ORA-22849 on the cast form |
| `types::dbms_lob_substr` | ORA-22849 on the cast form |
| `types::dbms_lob_instr` | ORA-22849 on the cast form |
