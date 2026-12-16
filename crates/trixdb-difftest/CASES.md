# Compatibility comparison inputs

Pass this file to `trixdb-difftest --coverage` to compare the live corpus with a stable set of case identifiers and source positions. Keep the section counts and case links machine-readable. Positions identify the reference inputs. Search by ID when the live source moves.

An `@target` suffix narrows the observation to that path. Use the unsuffixed ID for filtering. Presence here implies neither failure nor support. Check the current ledgers and compare independently on each [product profile](../../ROADMAP.md#compatibility).

## Oracle Free (9)

[Failure ledger](expected-failures.oracle-23.txt)

| Source case | Area | Evidence to capture |
|---|---|---|
| [`data_dictionary::v_version_banner`](corpus/data_dictionary.sql#L82) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`binds::date_bind_roundtrip`](corpus/binds.sql#L63) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::months_between_shape`](corpus/oracle_dates.sql#L53) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`transactions_concurrency::read_only_transaction_rejects_writes`](corpus/transactions_concurrency.sql#L48) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_nvl_decode::nanvl_replaces_nan`](corpus/oracle_nvl_decode.sql#L109) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_day_to_second_result_column@tns`](corpus/intervals.sql#L71) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_year_to_month_result_column@tns`](corpus/intervals.sql#L78) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`intervals::negative_interval_result_column@tns`](corpus/intervals.sql#L85) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dialect::parenthesised_union@tns`](corpus/oracle_dialect.sql#L117) | Types and drivers | Descriptor, exact cells, driver and fetch phase |

## Oracle 11g (36)

[Failure ledger](expected-failures.oracle-11.txt)

| Source case | Area | Evidence to capture |
|---|---|---|
| [`ansi_setops::except`](corpus/ansi_setops.sql#L28) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`binds::date_bind_roundtrip`](corpus/binds.sql#L63) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`cte::with_referenced_twice`](corpus/cte.sql#L70) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`data_dictionary::all_triggers_reports_timing_event_action_type`](corpus/data_dictionary.sql#L168) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`data_dictionary::v_version_banner`](corpus/data_dictionary.sql#L82) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`intervals::interval_day_to_second_result_column`](corpus/intervals.sql#L71) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_year_to_month_result_column`](corpus/intervals.sql#L78) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`intervals::negative_interval_result_column`](corpus/intervals.sql#L85) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::date_literal_roundtrip`](corpus/oracle_dates.sql#L122) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::date_plus_integer`](corpus/oracle_dates.sql#L80) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::months_between_shape`](corpus/oracle_dates.sql#L53) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::sysdate_returns_a_value`](corpus/oracle_dates.sql#L108) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_ddl::default_on_null`](corpus/oracle_ddl.sql#L113) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_dialect::fetch_first_rows_only`](corpus/oracle_dialect.sql#L81) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_dialect::parenthesised_union`](corpus/oracle_dialect.sql#L117) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_nvl_decode::nanvl_replaces_nan`](corpus/oracle_nvl_decode.sql#L109) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_strings::listagg_distinct`](corpus/oracle_strings.sql#L215) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`pagination::fetch_first_rows_only`](corpus/pagination.sql#L83) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`pagination::fetch_first_with_ties`](corpus/pagination.sql#L101) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`pagination::offset_fetch`](corpus/pagination.sql#L92) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::nq_quote`](corpus/quoting_identifiers.sql#L46) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_angle`](corpus/quoting_identifiers.sql#L25) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_braces`](corpus/quoting_identifiers.sql#L18) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_bracket_pairs_angle`](corpus/quoting_identifiers.sql#L118) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_brackets`](corpus/quoting_identifiers.sql#L11) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_custom_delimiter`](corpus/quoting_identifiers.sql#L39) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_nested_braces`](corpus/quoting_identifiers.sql#L111) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_parens`](corpus/quoting_identifiers.sql#L32) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_uppercase_Q`](corpus/quoting_identifiers.sql#L104) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`sequences::identity_by_default`](corpus/sequences.sql#L66) | Locks and constraints | Schema state, row identity and transaction history |
| [`sequences::identity_column_autofills`](corpus/sequences.sql#L55) | Locks and constraints | Schema state, row identity and transaction history |
| [`transactions_concurrency::read_only_transaction_rejects_writes`](corpus/transactions_concurrency.sql#L48) | Locks and constraints | Schema state, row identity and transaction history |
| [`translator_review::comment_with_apostrophe`](corpus/translator_review.sql#L20) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`translator_review::desc_nulls_first_with_fetch`](corpus/translator_review.sql#L93) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`types::dbms_lob_substr`](corpus/types.sql#L278) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`triggers::before_update_trigger_with_when_clause`](corpus/triggers.sql#L24) | Triggers | Trigger event log, NEW image and rollback |

## Oracle feature probes (65)

| Source case | Area | Evidence to capture |
|---|---|---|
| [`oracle_features::json_value_scalar_path`](corpus/oracle_features.sql#L3) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_returning_number`](corpus/oracle_features.sql#L9) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_default_on_empty`](corpus/oracle_features.sql#L15) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_default_on_error`](corpus/oracle_features.sql#L21) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_error_on_error`](corpus/oracle_features.sql#L27) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_multiple_values_error`](corpus/oracle_features.sql#L31) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_error_on_empty`](corpus/oracle_features.sql#L36) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_null_on_empty_default`](corpus/oracle_features.sql#L41) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_array_element`](corpus/oracle_features.sql#L47) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_object`](corpus/oracle_features.sql#L53) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_array`](corpus/oracle_features.sql#L59) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_wrapper`](corpus/oracle_features.sql#L65) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_conditional_wrapper_on_array`](corpus/oracle_features.sql#L71) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_conditional_wrapper_on_scalar`](corpus/oracle_features.sql#L77) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_scalar_without_wrapper`](corpus/oracle_features.sql#L83) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_error_on_error`](corpus/oracle_features.sql#L89) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_empty_array_on_empty`](corpus/oracle_features.sql#L94) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_wildcard_with_wrapper`](corpus/oracle_features.sql#L100) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_present`](corpus/oracle_features.sql#L106) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_absent`](corpus/oracle_features.sql#L112) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_filter`](corpus/oracle_features.sql#L118) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_filter_no_match`](corpus/oracle_features.sql#L124) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_error_on_error`](corpus/oracle_features.sql#L130) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_true_on_error`](corpus/oracle_features.sql#L135) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_from_column`](corpus/oracle_features.sql#L141) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_features::lock_nowait_conflict`](corpus/oracle_features.sql#L153) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::lock_nowait_other_row_is_free`](corpus/oracle_features.sql#L163) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::lock_wait_timeout`](corpus/oracle_features.sql#L174) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::lock_skip_locked`](corpus/oracle_features.sql#L183) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::lock_table_nowait_conflict`](corpus/oracle_features.sql#L196) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::lock_table_free`](corpus/oracle_features.sql#L205) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_allows_violation`](corpus/oracle_features.sql#L213) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_validate_rejects_existing_violation`](corpus/oracle_features.sql#L222) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_novalidate_checks_new_rows`](corpus/oracle_features.sql#L230) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_novalidate_keeps_old_rows`](corpus/oracle_features.sql#L239) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_status_in_dictionary`](corpus/oracle_features.sql#L249) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_novalidate_status_in_dictionary`](corpus/oracle_features.sql#L258) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_created_disabled`](corpus/oracle_features.sql#L267) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_primary_key_allows_duplicates`](corpus/oracle_features.sql#L275) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_primary_key_rejects_duplicates`](corpus/oracle_features.sql#L285) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_foreign_key_allows_orphans`](corpus/oracle_features.sql#L294) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_foreign_key_rejects_orphans`](corpus/oracle_features.sql#L304) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::constraint_drop_by_name`](corpus/oracle_features.sql#L313) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_self_join`](corpus/oracle_features.sql#L324) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_join_through_view`](corpus/oracle_features.sql#L334) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_delete_by_subquery`](corpus/oracle_features.sql#L344) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_update_by_value`](corpus/oracle_features.sql#L353) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_text_length`](corpus/oracle_features.sql#L361) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_roundtrip_through_char`](corpus/oracle_features.sql#L369) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_in_group_by_subquery_join`](corpus/oracle_features.sql#L378) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::rowid_distinct_per_row`](corpus/oracle_features.sql#L388) | Locks and constraints | Schema state, row identity and transaction history |
| [`oracle_features::stored_function_in_insert_values`](corpus/oracle_features.sql#L399) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_update_set_and_where`](corpus/oracle_features.sql#L408) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_delete_where`](corpus/oracle_features.sql#L420) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_insert_select`](corpus/oracle_features.sql#L429) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_merge`](corpus/oracle_features.sql#L442) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_with_dml_in_dml_is_rejected`](corpus/oracle_features.sql#L452) | Stored programs | Function resolution, nested effects and rights |
| [`oracle_features::trigger_mutating_table_is_ora_04091`](corpus/oracle_features.sql#L461) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_merge_insert_and_update`](corpus/oracle_features.sql#L469) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_insert_all`](corpus/oracle_features.sql#L482) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_cascaded_delete`](corpus/oracle_features.sql#L492) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::instead_of_update_trigger_on_view`](corpus/oracle_features.sql#L506) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::instead_of_delete_trigger_on_view`](corpus/oracle_features.sql#L517) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_dbms_output_does_not_fail_dml`](corpus/oracle_features.sql#L530) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_before_row_modifies_new_in_merge`](corpus/oracle_features.sql#L537) | Triggers | Trigger event log, NEW image and rollback |

## Oracle Wave 1 probes (45)

Authored from the pinned 11g/23 reference manuals; reference execution and
artifacts are tracked per profile in `inventory/oracle.json`. These are
probe inputs, not reference observations.

| Source case | Area | Evidence to capture |
|---|---|---|
| [`oracle_probes::typed_date_bind_projection`](corpus/oracle_probes.sql#L8) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::typed_date_bind_equality`](corpus/oracle_probes.sql#L15) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::typed_date_bind_null_projection`](corpus/oracle_probes.sql#L22) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::typed_date_bind_to_char_default_format`](corpus/oracle_probes.sql#L29) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::date_literal_leap_day_boundary`](corpus/oracle_probes.sql#L36) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::date_literal_invalid_day`](corpus/oracle_probes.sql#L42) | Values and sessions | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::heading_arithmetic_source_text`](corpus/oracle_probes.sql#L49) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_quoted_alias_case`](corpus/oracle_probes.sql#L55) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_named_bind_spelling`](corpus/oracle_probes.sql#L61) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_q_quote_literal`](corpus/oracle_probes.sql#L68) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_comment_expression`](corpus/oracle_probes.sql#L74) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_dbms_lob_substr_spelling`](corpus/oracle_probes.sql#L80) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_keep_dense_rank_spelling`](corpus/oracle_probes.sql#L86) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_parenthesised_union_columns`](corpus/oracle_probes.sql#L95) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::heading_interval_cast_spelling`](corpus/oracle_probes.sql#L102) | SQL and metadata | Source spans, headings, values and diagnostics |
| [`oracle_probes::interval_month_arithmetic_distinguishes_day`](corpus/oracle_probes.sql#L110) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_month_end_boundary_invalid`](corpus/oracle_probes.sql#L116) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_fractional_second_numtodsinterval`](corpus/oracle_probes.sql#L121) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_negative_year_month`](corpus/oracle_probes.sql#L127) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_leading_precision_boundary`](corpus/oracle_probes.sql#L133) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_leading_precision_invalid`](corpus/oracle_probes.sql#L139) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::interval_extract_day_field`](corpus/oracle_probes.sql#L144) | Types and drivers | Descriptor, exact cells, driver and fetch phase |
| [`oracle_probes::trigger_statement_level_fires_once_for_multirow`](corpus/oracle_probes.sql#L152) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_update_of_column_mask_skips_other_column`](corpus/oracle_probes.sql#L162) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_when_false_skips_row`](corpus/oracle_probes.sql#L174) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_created_disabled_does_not_fire`](corpus/oracle_probes.sql#L184) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_alter_disable_skips_rows`](corpus/oracle_probes.sql#L194) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_failure_rolls_back_log_row`](corpus/oracle_probes.sql#L206) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_before_update_old_new_pair`](corpus/oracle_probes.sql#L216) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_instead_of_insert_on_view_redirects`](corpus/oracle_probes.sql#L227) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_statement_trigger_reads_table_allowed`](corpus/oracle_probes.sql#L237) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::trigger_compound_insert_probe`](corpus/oracle_probes.sql#L247) | Triggers | Trigger event log, NEW image and rollback |
| [`oracle_probes::json_object_constructor`](corpus/oracle_probes.sql#L259) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::json_array_constructor`](corpus/oracle_probes.sql#L265) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::json_table_basic`](corpus/oracle_probes.sql#L271) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::json_value_default_expression`](corpus/oracle_probes.sql#L277) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::nls_numeric_characters_affects_to_char`](corpus/oracle_probes.sql#L283) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::deferrable_constraint_metadata`](corpus/oracle_probes.sql#L290) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::invisible_column_omitted_from_wildcard`](corpus/oracle_probes.sql#L297) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::forall_bulk_insert_probe`](corpus/oracle_probes.sql#L305) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::bulk_collect_probe`](corpus/oracle_probes.sql#L318) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::package_variable_probe`](corpus/oracle_probes.sql#L334) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::xmltable_probe`](corpus/oracle_probes.sql#L342) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::object_type_catalog_probe`](corpus/oracle_probes.sql#L348) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
| [`oracle_probes::collection_type_catalog_probe`](corpus/oracle_probes.sql#L355) | SQL and metadata | Authored Oracle expectation; reference evidence in inventory |
## MariaDB cases (out of scope; retained reference inputs only) (79)

[Failure ledger](expected-failures.mysql-8.txt)

| Source case | Area | Evidence to capture |
|---|---|---|
| [`datetime::add_months_edge`](./corpus/mysql/datetime.sql#L118) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_add_sub`](./corpus/mysql/datetime.sql#L28) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_add_units`](./corpus/mysql/datetime.sql#L33) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_fn_on_datetime`](./corpus/mysql/datetime.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_literals`](./corpus/mysql/datetime.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::datetime_fraction`](./corpus/mysql/datetime.sql#L108) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::extract_fn`](./corpus/mysql/datetime.sql#L93) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::get_format`](./corpus/mysql/datetime.sql#L128) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::invalid_date`](./corpus/mysql/datetime.sql#L113) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::makedate_maketime`](./corpus/mysql/datetime.sql#L68) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::now_shape`](./corpus/mysql/datetime.sql#L133) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::period_fns`](./corpus/mysql/datetime.sql#L123) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::quarter_week`](./corpus/mysql/datetime.sql#L23) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::str_to_date`](./corpus/mysql/datetime.sql#L58) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::time_arith`](./corpus/mysql/datetime.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::time_to_sec`](./corpus/mysql/datetime.sql#L78) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::timestampadd`](./corpus/mysql/datetime.sql#L48) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::unix_timestamp`](./corpus/mysql/datetime.sql#L88) | Values and sessions | Session mode, returned types, values and warnings |
| [`ddl::check_constraint`](./corpus/mysql/ddl.sql#L112) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_or_replace_view`](./corpus/mysql/ddl.sql#L144) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_as_select`](./corpus/mysql/ddl.sql#L43) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_if_not_exists`](./corpus/mysql/ddl.sql#L9) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_like`](./corpus/mysql/ddl.sql#L37) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_view`](./corpus/mysql/ddl.sql#L138) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_missing`](./corpus/mysql/ddl.sql#L32) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_referenced_table`](./corpus/mysql/ddl.sql#L185) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::rename_table`](./corpus/mysql/ddl.sql#L73) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::temporary_table`](./corpus/mysql/ddl.sql#L158) | Schema and writes | Counts, constraints, data and index state |
| [`dml::delete_limit`](./corpus/mysql/dml.sql#L88) | Schema and writes | Counts, constraints, data and index state |
| [`dml::fk_restrict_delete`](./corpus/mysql/dml.sql#L53) | Schema and writes | Counts, constraints, data and index state |
| [`dml::fk_violation`](./corpus/mysql/dml.sql#L48) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_set_syntax`](./corpus/mysql/dml.sql#L18) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_wrong_column_count`](./corpus/mysql/dml.sql#L103) | Schema and writes | Counts, constraints, data and index state |
| [`dml::replace_into`](./corpus/mysql/dml.sql#L28) | Schema and writes | Counts, constraints, data and index state |
| [`dml::row_count_after_update`](./corpus/mysql/dml.sql#L186) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_join`](./corpus/mysql/dml.sql#L78) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_no_change_count`](./corpus/mysql/dml.sql#L63) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_order_limit`](./corpus/mysql/dml.sql#L68) | Schema and writes | Counts, constraints, data and index state |
| [`functions::ascii_char`](./corpus/mysql/functions.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::bit_ops`](./corpus/mysql/functions.sql#L138) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::cast_signed`](./corpus/mysql/functions.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::coalesce_ifnull`](./corpus/mysql/functions.sql#L83) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::comparison_types`](./corpus/mysql/functions.sql#L148) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::convert_fn`](./corpus/mysql/functions.sql#L113) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::division_by_zero`](./corpus/mysql/functions.sql#L123) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::format_hex`](./corpus/mysql/functions.sql#L78) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::implicit_string_to_number`](./corpus/mysql/functions.sql#L118) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::integer_division_zero`](./corpus/mysql/functions.sql#L128) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::interval_fn`](./corpus/mysql/functions.sql#L193) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::json_object_array`](./corpus/mysql/functions.sql#L208) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::json_valid_type`](./corpus/mysql/functions.sql#L213) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::length_char_length`](./corpus/mysql/functions.sql#L33) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::md5_sha`](./corpus/mysql/functions.sql#L163) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::mod_zero`](./corpus/mysql/functions.sql#L133) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::quote_fn`](./corpus/mysql/functions.sql#L183) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::regexp`](./corpus/mysql/functions.sql#L198) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::create_database`](./corpus/mysql/meta.sql#L107) | Schema and writes | Counts, constraints, data and index state |
| [`meta::describe`](./corpus/mysql/meta.sql#L23) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_columns`](./corpus/mysql/meta.sql#L38) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_key_usage`](./corpus/mysql/meta.sql#L43) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_schemata`](./corpus/mysql/meta.sql#L48) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::select_database`](./corpus/mysql/meta.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::show_columns`](./corpus/mysql/meta.sql#L18) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::show_tables`](./corpus/mysql/meta.sql#L13) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::system_var_unknown`](./corpus/mysql/meta.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::use_database`](./corpus/mysql/meta.sql#L96) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::user_variable_expr`](./corpus/mysql/meta.sql#L84) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::comments`](./corpus/mysql/select.sql#L148) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::cte`](./corpus/mysql/select.sql#L108) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::like_case_insensitive`](./corpus/mysql/select.sql#L188) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::literal_arithmetic`](./corpus/mysql/select.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::string_literals`](./corpus/mysql/select.sql#L8) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::union_all`](./corpus/mysql/select.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`types::blob_roundtrip`](./corpus/mysql/types.sql#L69) | Schema and writes | Counts, constraints, data and index state |
| [`types::decimal_overflow`](./corpus/mysql/types.sql#L43) | Schema and writes | Counts, constraints, data and index state |
| [`types::enum_invalid`](./corpus/mysql/types.sql#L90) | Schema and writes | Counts, constraints, data and index state |
| [`types::tinyint_overflow`](./corpus/mysql/types.sql#L17) | Schema and writes | Counts, constraints, data and index state |
| [`types::unsigned_negative`](./corpus/mysql/types.sql#L23) | Schema and writes | Counts, constraints, data and index state |
| [`types::varchar_too_long`](./corpus/mysql/types.sql#L49) | Schema and writes | Counts, constraints, data and index state |

## MySQL 8.4 seed corpus (142)

Historical and baseline seed cases outside the retained MariaDB-derived ledger. Positions identify the reference inputs.

| Source case | Area | Evidence to capture |
|---|---|---|

| [`datetime::date_parts`](./corpus/mysql/datetime.sql#L8) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::time_parts`](./corpus/mysql/datetime.sql#L13) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::dayofweek_fns`](./corpus/mysql/datetime.sql#L18) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::datediff`](./corpus/mysql/datetime.sql#L38) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::timestampdiff`](./corpus/mysql/datetime.sql#L43) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_format`](./corpus/mysql/datetime.sql#L53) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::last_day`](./corpus/mysql/datetime.sql#L63) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::to_days`](./corpus/mysql/datetime.sql#L83) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_compare`](./corpus/mysql/datetime.sql#L103) | Values and sessions | Session mode, returned types, values and warnings |
| [`ddl::create_table_basic`](./corpus/mysql/ddl.sql#L3) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_existing_table`](./corpus/mysql/ddl.sql#L16) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_table`](./corpus/mysql/ddl.sql#L21) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_if_exists`](./corpus/mysql/ddl.sql#L27) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::alter_add_column`](./corpus/mysql/ddl.sql#L49) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::alter_drop_column`](./corpus/mysql/ddl.sql#L55) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::alter_rename_column`](./corpus/mysql/ddl.sql#L61) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::alter_modify_column`](./corpus/mysql/ddl.sql#L67) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_index`](./corpus/mysql/ddl.sql#L79) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::unique_index_violation`](./corpus/mysql/ddl.sql#L85) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_index`](./corpus/mysql/ddl.sql#L91) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::composite_primary_key`](./corpus/mysql/ddl.sql#L98) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::composite_pk_duplicate`](./corpus/mysql/ddl.sql#L105) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::foreign_key_cascade`](./corpus/mysql/ddl.sql#L118) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::foreign_key_set_null`](./corpus/mysql/ddl.sql#L128) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_view`](./corpus/mysql/ddl.sql#L151) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::generated_column`](./corpus/mysql/ddl.sql#L165) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::table_options`](./corpus/mysql/ddl.sql#L172) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::column_comment_unsigned`](./corpus/mysql/ddl.sql#L178) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_reports_rows`](./corpus/mysql/dml.sql#L3) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_column_list`](./corpus/mysql/dml.sql#L8) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_select`](./corpus/mysql/dml.sql#L13) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_ignore_duplicate`](./corpus/mysql/dml.sql#L23) | Schema and writes | Counts, constraints, data and index state |
| [`dml::on_duplicate_key_update`](./corpus/mysql/dml.sql#L33) | Schema and writes | Counts, constraints, data and index state |
| [`dml::duplicate_key_error`](./corpus/mysql/dml.sql#L38) | Schema and writes | Counts, constraints, data and index state |
| [`dml::not_null_error`](./corpus/mysql/dml.sql#L43) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_rows`](./corpus/mysql/dml.sql#L58) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_expression`](./corpus/mysql/dml.sql#L73) | Schema and writes | Counts, constraints, data and index state |
| [`dml::delete_rows`](./corpus/mysql/dml.sql#L83) | Schema and writes | Counts, constraints, data and index state |
| [`dml::delete_all`](./corpus/mysql/dml.sql#L93) | Schema and writes | Counts, constraints, data and index state |
| [`dml::truncate_table`](./corpus/mysql/dml.sql#L98) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_unknown_column`](./corpus/mysql/dml.sql#L108) | Schema and writes | Counts, constraints, data and index state |
| [`dml::select_unknown_table`](./corpus/mysql/dml.sql#L113) | Schema and writes | Counts, constraints, data and index state |
| [`dml::select_unknown_column`](./corpus/mysql/dml.sql#L118) | Schema and writes | Counts, constraints, data and index state |
| [`dml::syntax_error`](./corpus/mysql/dml.sql#L123) | Schema and writes | Counts, constraints, data and index state |
| [`dml::rollback_discards`](./corpus/mysql/dml.sql#L128) | Schema and writes | Counts, constraints, data and index state |
| [`dml::commit_keeps`](./corpus/mysql/dml.sql#L136) | Schema and writes | Counts, constraints, data and index state |
| [`dml::savepoint_rollback`](./corpus/mysql/dml.sql#L144) | Schema and writes | Counts, constraints, data and index state |
| [`dml::autocommit_off_then_rollback`](./corpus/mysql/dml.sql#L155) | Schema and writes | Counts, constraints, data and index state |
| [`dml::auto_increment`](./corpus/mysql/dml.sql#L163) | Schema and writes | Counts, constraints, data and index state |
| [`dml::last_insert_id`](./corpus/mysql/dml.sql#L171) | Schema and writes | Counts, constraints, data and index state |
| [`dml::auto_increment_explicit`](./corpus/mysql/dml.sql#L178) | Schema and writes | Counts, constraints, data and index state |
| [`dml::select_for_update`](./corpus/mysql/dml.sql#L192) | Schema and writes | Counts, constraints, data and index state |
| [`dml::multi_row_insert_atomic`](./corpus/mysql/dml.sql#L197) | Schema and writes | Counts, constraints, data and index state |
| [`dml::strict_mode_string_to_int`](./corpus/mysql/dml.sql#L202) | Schema and writes | Counts, constraints, data and index state |
| [`functions::abs_sign`](./corpus/mysql/functions.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::round_trunc`](./corpus/mysql/functions.sql#L8) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::ceil_floor`](./corpus/mysql/functions.sql#L13) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::mod_power`](./corpus/mysql/functions.sql#L18) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::greatest_least`](./corpus/mysql/functions.sql#L23) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::concat`](./corpus/mysql/functions.sql#L28) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::upper_lower`](./corpus/mysql/functions.sql#L38) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::substr`](./corpus/mysql/functions.sql#L43) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::left_right`](./corpus/mysql/functions.sql#L48) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::trim`](./corpus/mysql/functions.sql#L53) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::pad`](./corpus/mysql/functions.sql#L58) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::replace_instr`](./corpus/mysql/functions.sql#L63) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::reverse_repeat`](./corpus/mysql/functions.sql#L68) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::if_function`](./corpus/mysql/functions.sql#L88) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::elt_field`](./corpus/mysql/functions.sql#L93) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::cast_char_decimal`](./corpus/mysql/functions.sql#L103) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::cast_date`](./corpus/mysql/functions.sql#L108) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::logical_ops`](./corpus/mysql/functions.sql#L143) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::math_funcs`](./corpus/mysql/functions.sql#L153) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::trig`](./corpus/mysql/functions.sql#L158) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::lpad_null`](./corpus/mysql/functions.sql#L168) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::insert_fn`](./corpus/mysql/functions.sql#L173) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::strcmp`](./corpus/mysql/functions.sql#L178) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::is_true`](./corpus/mysql/functions.sql#L188) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::json_extract`](./corpus/mysql/functions.sql#L203) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::select_version_prefix`](./corpus/mysql/meta.sql#L8) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::show_create_table_prefix`](./corpus/mysql/meta.sql#L28) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_tables`](./corpus/mysql/meta.sql#L33) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::select_user_fn`](./corpus/mysql/meta.sql#L53) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::connection_id`](./corpus/mysql/meta.sql#L58) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::system_var_autocommit`](./corpus/mysql/meta.sql#L63) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::system_var_sql_mode_has_strict`](./corpus/mysql/meta.sql#L68) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::user_variable`](./corpus/mysql/meta.sql#L78) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::set_names`](./corpus/mysql/meta.sql#L90) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::use_unknown_database`](./corpus/mysql/meta.sql#L102) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::session_set_sql_mode`](./corpus/mysql/meta.sql#L113) | Metadata and routines | Metadata, spelling and grant visibility |
| [`select::where_and_order`](./corpus/mysql/select.sql#L13) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::limit_offset`](./corpus/mysql/select.sql#L18) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::limit_comma`](./corpus/mysql/select.sql#L23) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::distinct`](./corpus/mysql/select.sql#L28) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::group_by_having`](./corpus/mysql/select.sql#L33) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::group_by_null_group`](./corpus/mysql/select.sql#L38) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::order_by_null_first`](./corpus/mysql/select.sql#L43) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::order_by_null_desc`](./corpus/mysql/select.sql#L48) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::inner_join`](./corpus/mysql/select.sql#L53) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::left_join`](./corpus/mysql/select.sql#L58) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::right_join`](./corpus/mysql/select.sql#L63) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::cross_join`](./corpus/mysql/select.sql#L68) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::join_using`](./corpus/mysql/select.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::subquery_in`](./corpus/mysql/select.sql#L78) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::subquery_exists`](./corpus/mysql/select.sql#L83) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::scalar_subquery`](./corpus/mysql/select.sql#L88) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::derived_table`](./corpus/mysql/select.sql#L93) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::union_distinct`](./corpus/mysql/select.sql#L103) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::recursive_cte`](./corpus/mysql/select.sql#L113) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::case_expression`](./corpus/mysql/select.sql#L118) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::case_simple`](./corpus/mysql/select.sql#L123) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::select_without_from`](./corpus/mysql/select.sql#L128) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::from_dual`](./corpus/mysql/select.sql#L133) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::column_alias_order`](./corpus/mysql/select.sql#L138) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::backtick_identifiers`](./corpus/mysql/select.sql#L143) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::window_row_number`](./corpus/mysql/select.sql#L153) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::window_rank_partition`](./corpus/mysql/select.sql#L158) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::window_sum_running`](./corpus/mysql/select.sql#L163) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::window_lag`](./corpus/mysql/select.sql#L168) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::in_list`](./corpus/mysql/select.sql#L173) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::between`](./corpus/mysql/select.sql#L178) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::like`](./corpus/mysql/select.sql#L183) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::is_null`](./corpus/mysql/select.sql#L193) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::null_safe_equal`](./corpus/mysql/select.sql#L198) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::limit_zero`](./corpus/mysql/select.sql#L203) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::order_by_expression`](./corpus/mysql/select.sql#L208) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::count_distinct`](./corpus/mysql/select.sql#L213) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::aggregate_empty`](./corpus/mysql/select.sql#L218) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::group_concat`](./corpus/mysql/select.sql#L223) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::avg_sum_min_max`](./corpus/mysql/select.sql#L228) | Values and sessions | Session mode, returned types, values and warnings |
| [`types::int_widths`](./corpus/mysql/types.sql#L3) | Schema and writes | Counts, constraints, data and index state |
| [`types::tinyint_range`](./corpus/mysql/types.sql#L10) | Schema and writes | Counts, constraints, data and index state |
| [`types::unsigned_max`](./corpus/mysql/types.sql#L29) | Schema and writes | Counts, constraints, data and index state |
| [`types::decimal_scale`](./corpus/mysql/types.sql#L36) | Schema and writes | Counts, constraints, data and index state |
| [`types::char_padding`](./corpus/mysql/types.sql#L55) | Schema and writes | Counts, constraints, data and index state |
| [`types::text_roundtrip`](./corpus/mysql/types.sql#L62) | Schema and writes | Counts, constraints, data and index state |
| [`types::bool_alias`](./corpus/mysql/types.sql#L76) | Schema and writes | Counts, constraints, data and index state |
| [`types::enum_column`](./corpus/mysql/types.sql#L83) | Schema and writes | Counts, constraints, data and index state |
| [`types::date_column`](./corpus/mysql/types.sql#L96) | Schema and writes | Counts, constraints, data and index state |
| [`types::time_column`](./corpus/mysql/types.sql#L103) | Schema and writes | Counts, constraints, data and index state |
| [`types::double_float`](./corpus/mysql/types.sql#L110) | Schema and writes | Counts, constraints, data and index state |
| [`types::default_values`](./corpus/mysql/types.sql#L117) | Schema and writes | Counts, constraints, data and index state |

## MySQL 8.4 capability probes (469)

Versioned MySQL 8.4 discriminators covering modes, charset, collation, transaction visibility, native routines, DDL, JSON, spatial, full-text, bulk load, metadata, types, temporal, SELECT and writes. No authored goldens: the pinned reference profile decides.

| Source case | Area | Evidence to capture |
|---|---|---|

| [`charset::default_charset_variables`](./corpus/mysql/charset.sql#L3) | Character sets | Session mode, returned types, values and warnings |
| [`charset::default_collation_variables`](./corpus/mysql/charset.sql#L8) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_utf8mb4_vars`](./corpus/mysql/charset.sql#L13) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_latin1_vars`](./corpus/mysql/charset.sql#L19) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_latin1_collate_vars`](./corpus/mysql/charset.sql#L25) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_utf8mb4_0900_as_cs_vars`](./corpus/mysql/charset.sql#L31) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_binary_vars`](./corpus/mysql/charset.sql#L37) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_default_resets`](./corpus/mysql/charset.sql#L43) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_character_set_latin1_vars`](./corpus/mysql/charset.sql#L50) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_character_set_default_resets`](./corpus/mysql/charset.sql#L56) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_invalid_charset`](./corpus/mysql/charset.sql#L63) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_invalid_collation`](./corpus/mysql/charset.sql#L68) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_utf8_alias`](./corpus/mysql/charset.sql#L73) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_utf8mb3_alias`](./corpus/mysql/charset.sql#L79) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_collation_connection_variable`](./corpus/mysql/charset.sql#L85) | Character sets | Session mode, returned types, values and warnings |
| [`charset::introducer_utf8mb4_literal`](./corpus/mysql/charset.sql#L91) | Character sets | Session mode, returned types, values and warnings |
| [`charset::introducer_utf8mb4_multibyte`](./corpus/mysql/charset.sql#L96) | Character sets | Session mode, returned types, values and warnings |
| [`charset::introducer_latin1_hex_bytes`](./corpus/mysql/charset.sql#L101) | Character sets | Session mode, returned types, values and warnings |
| [`charset::introducer_binary_hex_bytes`](./corpus/mysql/charset.sql#L106) | Character sets | Session mode, returned types, values and warnings |
| [`charset::charset_convert_latin1_to_utf8mb4`](./corpus/mysql/charset.sql#L111) | Character sets | Session mode, returned types, values and warnings |
| [`charset::charset_convert_utf8mb4_to_latin1`](./corpus/mysql/charset.sql#L116) | Character sets | Session mode, returned types, values and warnings |
| [`charset::charset_incompatible_introducer_collation`](./corpus/mysql/charset.sql#L121) | Character sets | Session mode, returned types, values and warnings |
| [`charset::charset_null_and_literal_metadata`](./corpus/mysql/charset.sql#L126) | Character sets | Session mode, returned types, values and warnings |
| [`charset::table_charset_default_information_schema`](./corpus/mysql/charset.sql#L131) | Character sets | Session mode, returned types, values and warnings |
| [`charset::column_charset_collation_information_schema`](./corpus/mysql/charset.sql#L137) | Character sets | Session mode, returned types, values and warnings |
| [`charset::set_names_then_literal`](./corpus/mysql/charset.sql#L143) | Character sets | Session mode, returned types, values and warnings |
| [`collation::collation_0900_ai_ci_basics`](./corpus/mysql/collation.sql#L3) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_0900_as_cs_basics`](./corpus/mysql/collation.sql#L8) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_0900_as_ci_basics`](./corpus/mysql/collation.sql#L13) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_0900_bin_basics`](./corpus/mysql/collation.sql#L18) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_general_ci_weights`](./corpus/mysql/collation.sql#L23) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_unicode_ci_weights`](./corpus/mysql/collation.sql#L28) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_utf8mb4_bin_padding`](./corpus/mysql/collation.sql#L33) | Collations | Session mode, returned types, values and warnings |
| [`collation::binary_collation_bytes`](./corpus/mysql/collation.sql#L38) | Collations | Session mode, returned types, values and warnings |
| [`collation::trailing_space_padding_modes`](./corpus/mysql/collation.sql#L43) | Collations | Session mode, returned types, values and warnings |
| [`collation::accent_case_join_cardinality`](./corpus/mysql/collation.sql#L48) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_distinct_group_concat`](./corpus/mysql/collation.sql#L55) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_like_weights`](./corpus/mysql/collation.sql#L62) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_emoji_and_lengths`](./corpus/mysql/collation.sql#L67) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_composed_decomposed_accent`](./corpus/mysql/collation.sql#L72) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_turkish_dotted_i`](./corpus/mysql/collation.sql#L77) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_sharp_s_expansion`](./corpus/mysql/collation.sql#L82) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_explicit_precedence`](./corpus/mysql/collation.sql#L87) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_illegal_mix`](./corpus/mysql/collation.sql#L92) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_invalid_name`](./corpus/mysql/collation.sql#L97) | Collations | Session mode, returned types, values and warnings |
| [`collation::unique_index_ai_ci_collision`](./corpus/mysql/collation.sql#L102) | Collations | Session mode, returned types, values and warnings |
| [`collation::unique_index_bin_allows_case`](./corpus/mysql/collation.sql#L109) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_order_group_concat`](./corpus/mysql/collation.sql#L116) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_prefix_index_lookup`](./corpus/mysql/collation.sql#L123) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_hash_join`](./corpus/mysql/collation.sql#L130) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_cast_character_set`](./corpus/mysql/collation.sql#L135) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_like_escape`](./corpus/mysql/collation.sql#L140) | Collations | Session mode, returned types, values and warnings |
| [`collation::collation_column_metadata`](./corpus/mysql/collation.sql#L145) | Collations | Session mode, returned types, values and warnings |
| [`datetime_more::datetime_fsp_rounding`](./corpus/mysql/datetime_more.sql#L3) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::timestamp_fsp_roundtrip`](./corpus/mysql/datetime_more.sql#L10) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::time_extended_hours_and_fraction`](./corpus/mysql/datetime_more.sql#L17) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::time_out_of_range_rejected`](./corpus/mysql/datetime_more.sql#L24) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::leap_boundary_arithmetic`](./corpus/mysql/datetime_more.sql#L30) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::week_modes`](./corpus/mysql/datetime_more.sql#L35) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::date_format_extra_elements`](./corpus/mysql/datetime_more.sql#L40) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::str_to_date_formats`](./corpus/mysql/datetime_more.sql#L45) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::timestampadd_units`](./corpus/mysql/datetime_more.sql#L50) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::timestampdiff_units_negative`](./corpus/mysql/datetime_more.sql#L55) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::default_current_timestamp_column`](./corpus/mysql/datetime_more.sql#L60) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::time_zone_session_offset`](./corpus/mysql/datetime_more.sql#L67) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::convert_tz_function`](./corpus/mysql/datetime_more.sql#L73) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::convert_tz_named_zone`](./corpus/mysql/datetime_more.sql#L78) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::now_precision_argument`](./corpus/mysql/datetime_more.sql#L83) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::curtime_curdate_functions`](./corpus/mysql/datetime_more.sql#L88) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::date_interval_operator_addition`](./corpus/mysql/datetime_more.sql#L93) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::last_day_leap_year`](./corpus/mysql/datetime_more.sql#L98) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::maketime_extended`](./corpus/mysql/datetime_more.sql#L103) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::timestamp_boundaries`](./corpus/mysql/datetime_more.sql#L108) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::date_part_on_time_string`](./corpus/mysql/datetime_more.sql#L113) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::extract_composite_units`](./corpus/mysql/datetime_more.sql#L118) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_int_roundtrip`](./corpus/mysql/datetime_more.sql#L123) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_null_and_int`](./corpus/mysql/datetime_more.sql#L130) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_bytes_hex`](./corpus/mysql/datetime_more.sql#L137) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_date_and_datetime`](./corpus/mysql/datetime_more.sql#L144) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_float_decimal_compare`](./corpus/mysql/datetime_more.sql#L151) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`datetime_more::bind_string_collation_compare`](./corpus/mysql/datetime_more.sql#L159) | Temporal values and binds | Descriptor, exact cells, driver and fetch phase |
| [`ddl_advanced::create_table_like_copies_schema_and_indexes`](./corpus/mysql/ddl_advanced.sql#L3) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_table_like_only`](./corpus/mysql/ddl_advanced.sql#L12) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::temporary_table_shadows_permanent`](./corpus/mysql/ddl_advanced.sql#L17) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_table_as_select_empty`](./corpus/mysql/ddl_advanced.sql#L26) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_table_as_select_aliases`](./corpus/mysql/ddl_advanced.sql#L32) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_add_column_first`](./corpus/mysql/ddl_advanced.sql#L38) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_add_column_after`](./corpus/mysql/ddl_advanced.sql#L44) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_change_column_rename_and_type`](./corpus/mysql/ddl_advanced.sql#L50) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_multi_action`](./corpus/mysql/ddl_advanced.sql#L56) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_multi_action_failure_atomic`](./corpus/mysql/ddl_advanced.sql#L62) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_modify_not_null_rejects_existing_null`](./corpus/mysql/ddl_advanced.sql#L68) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::alter_default_current_timestamp`](./corpus/mysql/ddl_advanced.sql#L75) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::column_default_expression`](./corpus/mysql/ddl_advanced.sql#L81) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::column_on_update_current_timestamp`](./corpus/mysql/ddl_advanced.sql#L88) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::generated_stored_column`](./corpus/mysql/ddl_advanced.sql#L96) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::generated_virtual_column`](./corpus/mysql/ddl_advanced.sql#L103) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::generated_column_direct_write_rejected`](./corpus/mysql/ddl_advanced.sql#L110) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::expression_index_create`](./corpus/mysql/ddl_advanced.sql#L116) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::check_constraint_named_drop`](./corpus/mysql/ddl_advanced.sql#L123) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::check_constraint_violation`](./corpus/mysql/ddl_advanced.sql#L130) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::foreign_key_on_update_cascade`](./corpus/mysql/ddl_advanced.sql#L136) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::foreign_key_on_update_set_null`](./corpus/mysql/ddl_advanced.sql#L146) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::foreign_key_drop_required_index`](./corpus/mysql/ddl_advanced.sql#L156) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::truncate_referenced_parent_rejected`](./corpus/mysql/ddl_advanced.sql#L163) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_index_prefix_descending`](./corpus/mysql/ddl_advanced.sql#L170) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_index_invisible_metadata`](./corpus/mysql/ddl_advanced.sql#L177) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::create_index_duplicate_name`](./corpus/mysql/ddl_advanced.sql#L183) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::rename_table_atomic_swap`](./corpus/mysql/ddl_advanced.sql#L190) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::truncate_resets_auto_increment`](./corpus/mysql/ddl_advanced.sql#L200) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::partition_range_query`](./corpus/mysql/ddl_advanced.sql#L209) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::partition_range_metadata`](./corpus/mysql/ddl_advanced.sql#L216) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::partition_list_metadata`](./corpus/mysql/ddl_advanced.sql#L222) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::partition_hash_metadata`](./corpus/mysql/ddl_advanced.sql#L228) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_algorithm_merge`](./corpus/mysql/ddl_advanced.sql#L234) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_definer_current_user`](./corpus/mysql/ddl_advanced.sql#L240) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_sql_security_invoker`](./corpus/mysql/ddl_advanced.sql#L246) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_with_check_option_rejects`](./corpus/mysql/ddl_advanced.sql#L252) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_updatable_insert`](./corpus/mysql/ddl_advanced.sql#L258) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_invalidated_by_dropped_base`](./corpus/mysql/ddl_advanced.sql#L264) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::view_cross_database_reference`](./corpus/mysql/ddl_advanced.sql#L272) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::schema_create_and_drop_empty`](./corpus/mysql/ddl_advanced.sql#L279) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::schema_drop_nonempty_refused`](./corpus/mysql/ddl_advanced.sql#L285) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::schema_drop_missing`](./corpus/mysql/ddl_advanced.sql#L292) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::schema_create_existing`](./corpus/mysql/ddl_advanced.sql#L297) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::schema_show_databases_like`](./corpus/mysql/ddl_advanced.sql#L303) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::show_create_table_ddl`](./corpus/mysql/ddl_advanced.sql#L308) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::show_create_table_missing`](./corpus/mysql/ddl_advanced.sql#L314) | Schema and writes | Counts, constraints, data and index state |
| [`ddl_advanced::sequence_ddl_not_mysql_syntax`](./corpus/mysql/ddl_advanced.sql#L319) | Schema and writes | Counts, constraints, data and index state |
| [`fulltext::fulltext_natural_language_query`](./corpus/mysql/fulltext.sql#L3) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_boolean_mode_operators`](./corpus/mysql/fulltext.sql#L10) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_query_expansion`](./corpus/mysql/fulltext.sql#L17) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_relevance_ordering`](./corpus/mysql/fulltext.sql#L24) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_phrase_search`](./corpus/mysql/fulltext.sql#L31) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_boolean_prefix_wildcard`](./corpus/mysql/fulltext.sql#L38) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_short_token_query`](./corpus/mysql/fulltext.sql#L45) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_invalid_column_error`](./corpus/mysql/fulltext.sql#L52) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_created_by_alter_table`](./corpus/mysql/fulltext.sql#L57) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_index_metadata`](./corpus/mysql/fulltext.sql#L65) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_drop_index`](./corpus/mysql/fulltext.sql#L71) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`fulltext::fulltext_varchar_column`](./corpus/mysql/fulltext.sql#L78) | Full-text indexes and search | Descriptor, exact cells, driver and fetch phase |
| [`json::json_valid_and_type`](./corpus/mysql/json.sql#L3) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_invalid_column_assignment`](./corpus/mysql/json.sql#L8) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_duplicate_keys_last_wins`](./corpus/mysql/json.sql#L14) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_object_normalization_order`](./corpus/mysql/json.sql#L19) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_arrays_and_scalars`](./corpus/mysql/json.sql#L24) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_null_missing_sql_null`](./corpus/mysql/json.sql#L29) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_unquote_escapes`](./corpus/mysql/json.sql#L34) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_arrow_operators_table`](./corpus/mysql/json.sql#L39) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_extract_multiple_paths`](./corpus/mysql/json.sql#L46) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_path_wildcards`](./corpus/mysql/json.sql#L51) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_path_missing_returns_null`](./corpus/mysql/json.sql#L56) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_path_invalid`](./corpus/mysql/json.sql#L61) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_object_array_constructors`](./corpus/mysql/json.sql#L66) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_object_duplicate_key_constructor`](./corpus/mysql/json.sql#L71) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_contains`](./corpus/mysql/json.sql#L76) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_contains_path`](./corpus/mysql/json.sql#L81) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_search`](./corpus/mysql/json.sql#L86) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_set_insert_replace_remove`](./corpus/mysql/json.sql#L91) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_merge_patch_preserve`](./corpus/mysql/json.sql#L96) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_keys_length_depth`](./corpus/mysql/json.sql#L101) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_quote`](./corpus/mysql/json.sql#L106) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_arrayagg_objectagg`](./corpus/mysql/json.sql#L111) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_table_basic`](./corpus/mysql/json.sql#L118) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_table_error_on_empty`](./corpus/mysql/json.sql#L123) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_cast_invalid_errors`](./corpus/mysql/json.sql#L128) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_column_roundtrip`](./corpus/mysql/json.sql#L133) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_generated_column`](./corpus/mysql/json.sql#L140) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_generated_column_index`](./corpus/mysql/json.sql#L147) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_arrow_precedence_in_where`](./corpus/mysql/json.sql#L154) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_valid_on_column`](./corpus/mysql/json.sql#L161) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`json::json_string_input_escaping`](./corpus/mysql/json.sql#L168) | JSON functions and values | Descriptor, exact cells, driver and fetch phase |
| [`lexical::backtick_doubled_identifier`](./corpus/mysql/lexical.sql#L3) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::backtick_reserved_words`](./corpus/mysql/lexical.sql#L10) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::hex_literals_and_bit_literals`](./corpus/mysql/lexical.sql#L17) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::charset_introducers`](./corpus/mysql/lexical.sql#L22) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::escaped_nul_and_backslash`](./corpus/mysql/lexical.sql#L27) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::doubled_quote_strings`](./corpus/mysql/lexical.sql#L32) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::executable_version_comment`](./corpus/mysql/lexical.sql#L37) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::optimizer_hint_comment`](./corpus/mysql/lexical.sql#L42) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::hash_comment_trailing`](./corpus/mysql/lexical.sql#L47) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::dash_comment_requires_whitespace`](./corpus/mysql/lexical.sql#L52) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::comment_markers_inside_strings`](./corpus/mysql/lexical.sql#L57) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::semicolon_inside_string`](./corpus/mysql/lexical.sql#L62) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::unicode_identifier_backtick`](./corpus/mysql/lexical.sql#L67) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::unicode_literal_lengths`](./corpus/mysql/lexical.sql#L74) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::bit_literal_odd_bits_length`](./corpus/mysql/lexical.sql#L79) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::question_mark_in_strings_not_bind_marker`](./corpus/mysql/lexical.sql#L84) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::question_mark_in_comment_not_bind_marker`](./corpus/mysql/lexical.sql#L90) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::dollar_and_hash_in_identifiers`](./corpus/mysql/lexical.sql#L95) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::at_variables_lexing_unset`](./corpus/mysql/lexical.sql#L102) | Lexical forms | Session mode, returned types, values and warnings |
| [`lexical::multi_line_statement_with_comments`](./corpus/mysql/lexical.sql#L107) | Lexical forms | Session mode, returned types, values and warnings |
| [`load_data::load_data_infile_missing_file`](./corpus/mysql/load_data.sql#L3) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_infile_fields_options`](./corpus/mysql/load_data.sql#L8) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_infile_replace`](./corpus/mysql/load_data.sql#L13) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_infile_ignore`](./corpus/mysql/load_data.sql#L18) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_infile_character_set`](./corpus/mysql/load_data.sql#L23) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_infile_escaped_by`](./corpus/mysql/load_data.sql#L28) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::load_data_xml_missing_file`](./corpus/mysql/load_data.sql#L33) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`load_data::select_into_outfile_rejected`](./corpus/mysql/load_data.sql#L38) | Bulk load and files | Descriptor, exact cells, driver and fetch phase |
| [`metadata_advanced::show_full_tables`](./corpus/mysql/metadata_advanced.sql#L3) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_tables_like`](./corpus/mysql/metadata_advanced.sql#L8) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_tables_where`](./corpus/mysql/metadata_advanced.sql#L13) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_columns_like`](./corpus/mysql/metadata_advanced.sql#L18) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_full_columns`](./corpus/mysql/metadata_advanced.sql#L23) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::describe_table`](./corpus/mysql/metadata_advanced.sql#L28) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::explain_table_alias`](./corpus/mysql/metadata_advanced.sql#L33) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_index`](./corpus/mysql/metadata_advanced.sql#L38) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_create_database`](./corpus/mysql/metadata_advanced.sql#L43) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_create_view`](./corpus/mysql/metadata_advanced.sql#L48) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_warnings_after_cast_warning`](./corpus/mysql/metadata_advanced.sql#L54) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_warnings_limit`](./corpus/mysql/metadata_advanced.sql#L60) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_errors_after_error`](./corpus/mysql/metadata_advanced.sql#L66) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_variables_like_version`](./corpus/mysql/metadata_advanced.sql#L72) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_status_like_uptime`](./corpus/mysql/metadata_advanced.sql#L77) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_grants_current_user`](./corpus/mysql/metadata_advanced.sql#L82) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_character_set_like`](./corpus/mysql/metadata_advanced.sql#L87) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_collation_like`](./corpus/mysql/metadata_advanced.sql#L92) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_engines`](./corpus/mysql/metadata_advanced.sql#L97) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_table_status`](./corpus/mysql/metadata_advanced.sql#L102) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::show_procedure_status_any`](./corpus/mysql/metadata_advanced.sql#L107) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_tables_engine_rows`](./corpus/mysql/metadata_advanced.sql#L112) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_columns_default_extra`](./corpus/mysql/metadata_advanced.sql#L117) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_statistics_columns`](./corpus/mysql/metadata_advanced.sql#L122) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_table_constraints`](./corpus/mysql/metadata_advanced.sql#L127) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_key_column_usage_fk`](./corpus/mysql/metadata_advanced.sql#L132) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_views_columns`](./corpus/mysql/metadata_advanced.sql#L137) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_schemata_defaults`](./corpus/mysql/metadata_advanced.sql#L143) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::information_schema_tables_approximate_rows`](./corpus/mysql/metadata_advanced.sql#L148) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::performance_schema_setup_actors`](./corpus/mysql/metadata_advanced.sql#L154) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::sys_schema_version`](./corpus/mysql/metadata_advanced.sql#L159) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::explain_select_text`](./corpus/mysql/metadata_advanced.sql#L164) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::explain_select_json`](./corpus/mysql/metadata_advanced.sql#L169) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::explain_analyze_select`](./corpus/mysql/metadata_advanced.sql#L174) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::explain_update`](./corpus/mysql/metadata_advanced.sql#L179) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::analyze_table_basic`](./corpus/mysql/metadata_advanced.sql#L184) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::optimize_table_basic`](./corpus/mysql/metadata_advanced.sql#L190) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::check_table_basic`](./corpus/mysql/metadata_advanced.sql#L196) | Metadata and routines | Metadata, spelling and grant visibility |
| [`metadata_advanced::repair_table_basic`](./corpus/mysql/metadata_advanced.sql#L202) | Metadata and routines | Metadata, spelling and grant visibility |
| [`modes::ansi_quotes_default_double_quoted_string`](./corpus/mysql/modes.sql#L3) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::ansi_quotes_enabled_double_quoted_identifier_errors`](./corpus/mysql/modes.sql#L8) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::ansi_quotes_enabled_resolves_column`](./corpus/mysql/modes.sql#L14) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_backslash_escapes_literal_length`](./corpus/mysql/modes.sql#L22) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::backslash_escapes_default_literal_length`](./corpus/mysql/modes.sql#L28) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_backslash_escapes_invalid_quote_escape`](./corpus/mysql/modes.sql#L33) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::pipes_as_concat_default_or`](./corpus/mysql/modes.sql#L39) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::pipes_as_concat_enabled_concat`](./corpus/mysql/modes.sql#L44) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::high_not_precedence_default`](./corpus/mysql/modes.sql#L50) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::high_not_precedence_enabled`](./corpus/mysql/modes.sql#L55) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::ignore_space_default_function_call`](./corpus/mysql/modes.sql#L61) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::ignore_space_enabled_function_call`](./corpus/mysql/modes.sql#L66) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::only_full_group_by_default_rejects`](./corpus/mysql/modes.sql#L72) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::only_full_group_by_disabled`](./corpus/mysql/modes.sql#L79) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::strict_mode_varchar_truncation_enabled`](./corpus/mysql/modes.sql#L87) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::strict_mode_varchar_truncation_disabled`](./corpus/mysql/modes.sql#L93) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::strict_mode_tinyint_range_enabled`](./corpus/mysql/modes.sql#L100) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::strict_mode_tinyint_range_disabled`](./corpus/mysql/modes.sql#L106) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_zero_date_disabled_accepts_zero`](./corpus/mysql/modes.sql#L113) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_zero_date_default_rejects_zero`](./corpus/mysql/modes.sql#L120) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_zero_in_date_disabled_accepts_partial`](./corpus/mysql/modes.sql#L126) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_zero_in_date_default_rejects_partial`](./corpus/mysql/modes.sql#L133) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::division_by_zero_select_default`](./corpus/mysql/modes.sql#L139) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::division_by_zero_select_disabled`](./corpus/mysql/modes.sql#L144) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::division_by_zero_insert_enabled`](./corpus/mysql/modes.sql#L150) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::division_by_zero_insert_disabled`](./corpus/mysql/modes.sql#L156) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_unsigned_subtraction_default`](./corpus/mysql/modes.sql#L163) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_unsigned_subtraction_enabled`](./corpus/mysql/modes.sql#L168) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_auto_value_on_zero_default`](./corpus/mysql/modes.sql#L174) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::no_auto_value_on_zero_enabled`](./corpus/mysql/modes.sql#L181) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::invalid_sql_mode_rejected`](./corpus/mysql/modes.sql#L189) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::sql_mode_readback_composite`](./corpus/mysql/modes.sql#L194) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::sql_mode_empty_readback`](./corpus/mysql/modes.sql#L200) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::mode_change_does_not_rewrite_stored_default`](./corpus/mysql/modes.sql#L206) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::mode_change_restores_default_quotes`](./corpus/mysql/modes.sql#L215) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::sql_mode_combined_ansi_no_backslash`](./corpus/mysql/modes.sql#L224) | SQL modes | Session mode, returned types, values and warnings |
| [`modes::sql_mode_invalid_keeps_previous_assignment`](./corpus/mysql/modes.sql#L232) | SQL modes | Session mode, returned types, values and warnings |
| [`prepared_session::sql_prepare_execute_using_user_variable`](./corpus/mysql/prepared_session.sql#L3) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::sql_prepare_bad_sql`](./corpus/mysql/prepared_session.sql#L12) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::sql_deallocate_missing`](./corpus/mysql/prepared_session.sql#L17) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::sql_execute_undefined_variable`](./corpus/mysql/prepared_session.sql#L22) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::do_statement_expression`](./corpus/mysql/prepared_session.sql#L28) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_user_variable_multiple_assignments`](./corpus/mysql/prepared_session.sql#L33) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_user_variable_expression_chain`](./corpus/mysql/prepared_session.sql#L39) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_system_variable_unknown_name`](./corpus/mysql/prepared_session.sql#L45) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_system_variable_readonly_rejected`](./corpus/mysql/prepared_session.sql#L50) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_system_variable_global_autocommit_read`](./corpus/mysql/prepared_session.sql#L55) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_variable_expression_evaluation`](./corpus/mysql/prepared_session.sql#L60) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_variable_null_assignment`](./corpus/mysql/prepared_session.sql#L66) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::set_variable_same_name_case_insensitive`](./corpus/mysql/prepared_session.sql#L72) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::user_variable_typed_value_roundtrip`](./corpus/mysql/prepared_session.sql#L78) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::use_extra_database_then_select`](./corpus/mysql/prepared_session.sql#L84) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::use_information_schema`](./corpus/mysql/prepared_session.sql#L91) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::session_reset_not_mysql_statement`](./corpus/mysql/prepared_session.sql#L97) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::change_user_sql_form`](./corpus/mysql/prepared_session.sql#L102) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::create_role_mysql_syntax`](./corpus/mysql/prepared_session.sql#L107) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::show_warnings_after_unknown_table`](./corpus/mysql/prepared_session.sql#L112) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::prepared_statement_reuse_after_mode_change`](./corpus/mysql/prepared_session.sql#L118) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::user_variable_scope_is_session`](./corpus/mysql/prepared_session.sql#L126) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::merge_statement_not_mysql_syntax`](./corpus/mysql/prepared_session.sql#L132) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`prepared_session::kill_unknown_connection_id`](./corpus/mysql/prepared_session.sql#L137) | Sessions and prepared SQL | Session mode, returned types, values and warnings |
| [`routines::create_procedure_select_resultset`](./corpus/mysql/routines.sql#L3) | Stored programs | Function resolution, nested effects and rights |
| [`routines::create_procedure_begin_end`](./corpus/mysql/routines.sql#L9) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_in_out_inout`](./corpus/mysql/routines.sql#L15) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_local_variables_loops`](./corpus/mysql/routines.sql#L24) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_while_repeat_iterate`](./corpus/mysql/routines.sql#L32) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_cursor_fetch_loop`](./corpus/mysql/routines.sql#L40) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_exit_handler_sqlexception`](./corpus/mysql/routines.sql#L50) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_signal_sqlstate`](./corpus/mysql/routines.sql#L58) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_resignal_handler`](./corpus/mysql/routines.sql#L64) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_get_diagnostics`](./corpus/mysql/routines.sql#L71) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_prepare_dynamic_sql`](./corpus/mysql/routines.sql#L81) | Stored programs | Function resolution, nested effects and rights |
| [`routines::procedure_drop_after_create`](./corpus/mysql/routines.sql#L87) | Stored programs | Function resolution, nested effects and rights |
| [`routines::call_missing_procedure`](./corpus/mysql/routines.sql#L94) | Stored programs | Function resolution, nested effects and rights |
| [`routines::create_function_deterministic_scalar`](./corpus/mysql/routines.sql#L99) | Stored programs | Function resolution, nested effects and rights |
| [`routines::function_used_in_select_table`](./corpus/mysql/routines.sql#L105) | Stored programs | Function resolution, nested effects and rights |
| [`routines::function_reads_sql`](./corpus/mysql/routines.sql#L111) | Stored programs | Function resolution, nested effects and rights |
| [`routines::function_in_insert_values`](./corpus/mysql/routines.sql#L117) | Stored programs | Function resolution, nested effects and rights |
| [`routines::function_drop_missing`](./corpus/mysql/routines.sql#L123) | Stored programs | Function resolution, nested effects and rights |
| [`routines::show_create_procedure`](./corpus/mysql/routines.sql#L128) | Stored programs | Function resolution, nested effects and rights |
| [`routines::show_procedure_status`](./corpus/mysql/routines.sql#L134) | Stored programs | Function resolution, nested effects and rights |
| [`routines::trigger_before_insert_rewrites_new`](./corpus/mysql/routines.sql#L140) | Stored programs | Function resolution, nested effects and rights |
| [`routines::trigger_after_insert_logs`](./corpus/mysql/routines.sql#L146) | Stored programs | Function resolution, nested effects and rights |
| [`routines::trigger_before_update_old_new`](./corpus/mysql/routines.sql#L153) | Stored programs | Function resolution, nested effects and rights |
| [`routines::trigger_after_delete_logs`](./corpus/mysql/routines.sql#L159) | Stored programs | Function resolution, nested effects and rights |
| [`routines::trigger_drop_missing`](./corpus/mysql/routines.sql#L166) | Stored programs | Function resolution, nested effects and rights |
| [`routines::show_triggers`](./corpus/mysql/routines.sql#L171) | Stored programs | Function resolution, nested effects and rights |
| [`routines::create_event_one_time`](./corpus/mysql/routines.sql#L177) | Stored programs | Function resolution, nested effects and rights |
| [`routines::show_events`](./corpus/mysql/routines.sql#L183) | Stored programs | Function resolution, nested effects and rights |
| [`select_advanced::wildcard_qualified_star`](./corpus/mysql/select_advanced.sql#L3) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::lateral_derived_table`](./corpus/mysql/select_advanced.sql#L8) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::natural_join_derived`](./corpus/mysql/select_advanced.sql#L13) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::straight_join_hint`](./corpus/mysql/select_advanced.sql#L18) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::join_using_qualified`](./corpus/mysql/select_advanced.sql#L23) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::quantified_any_subquery`](./corpus/mysql/select_advanced.sql#L28) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::row_constructor_comparison`](./corpus/mysql/select_advanced.sql#L33) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::cte_recursive_bounded`](./corpus/mysql/select_advanced.sql#L38) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::intersect_and_except`](./corpus/mysql/select_advanced.sql#L43) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::except_distinct`](./corpus/mysql/select_advanced.sql#L48) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::parenthesized_union_order_limit`](./corpus/mysql/select_advanced.sql#L53) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::limit_bound_parameters`](./corpus/mysql/select_advanced.sql#L58) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::select_without_from_where_false`](./corpus/mysql/select_advanced.sql#L65) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::select_without_from_where_true`](./corpus/mysql/select_advanced.sql#L70) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::dual_star_rejected`](./corpus/mysql/select_advanced.sql#L75) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::distinct_order_by_unselected_expression`](./corpus/mysql/select_advanced.sql#L80) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::window_named_frame`](./corpus/mysql/select_advanced.sql#L85) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::window_range_peers`](./corpus/mysql/select_advanced.sql#L90) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::window_empty_frame`](./corpus/mysql/select_advanced.sql#L95) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::grouping_sets_rollup`](./corpus/mysql/select_advanced.sql#L100) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::grouping_function`](./corpus/mysql/select_advanced.sql#L105) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::group_concat_max_len_truncation`](./corpus/mysql/select_advanced.sql#L110) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::group_concat_distinct`](./corpus/mysql/select_advanced.sql#L116) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::in_with_null_semantics`](./corpus/mysql/select_advanced.sql#L121) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::not_in_with_null_semantics`](./corpus/mysql/select_advanced.sql#L126) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::case_expression_dead_branch`](./corpus/mysql/select_advanced.sql#L131) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::if_expression_dead_branch`](./corpus/mysql/select_advanced.sql#L136) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::between_null_boundaries`](./corpus/mysql/select_advanced.sql#L141) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::regexp_functions_flags`](./corpus/mysql/select_advanced.sql#L146) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::cast_convert_mixed`](./corpus/mysql/select_advanced.sql#L151) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::duplicate_alias_labels`](./corpus/mysql/select_advanced.sql#L156) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::cte_column_list`](./corpus/mysql/select_advanced.sql#L161) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::having_without_group_by`](./corpus/mysql/select_advanced.sql#L166) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::order_by_ordinal_and_alias`](./corpus/mysql/select_advanced.sql#L171) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::count_expression_null_semantics`](./corpus/mysql/select_advanced.sql#L176) | SQL and metadata | Session mode, returned types, values and warnings |
| [`select_advanced::avg_decimal_scale`](./corpus/mysql/select_advanced.sql#L181) | SQL and metadata | Session mode, returned types, values and warnings |
| [`spatial::spatial_point_roundtrip`](./corpus/mysql/spatial.sql#L3) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_linestring_length`](./corpus/mysql/spatial.sql#L10) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_polygon_area`](./corpus/mysql/spatial.sql#L15) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_srid_roundtrip`](./corpus/mysql/spatial.sql#L20) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_distance`](./corpus/mysql/spatial.sql#L25) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_predicates_intersects_contains`](./corpus/mysql/spatial.sql#L30) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_invalid_wkt_rejected`](./corpus/mysql/spatial.sql#L35) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_mixed_srid_error`](./corpus/mysql/spatial.sql#L40) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_index_create_and_query`](./corpus/mysql/spatial.sql#L45) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_geometry_type_column`](./corpus/mysql/spatial.sql#L52) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_as_geojson`](./corpus/mysql/spatial.sql#L58) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_geometrycollection_count`](./corpus/mysql/spatial.sql#L63) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_buffer`](./corpus/mysql/spatial.sql#L68) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`spatial::spatial_invalid_coordinate_range`](./corpus/mysql/spatial.sql#L73) | Spatial types and functions | Descriptor, exact cells, driver and fetch phase |
| [`transactions_visibility::uncommitted_write_visible_in_own_txn`](./corpus/mysql/transactions_visibility.sql#L3) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::uncommitted_write_invisible_to_independent_session`](./corpus/mysql/transactions_visibility.sql#L10) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::repeatable_read_consistent_snapshot_after_concurrent_insert`](./corpus/mysql/transactions_visibility.sql#L17) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::read_committed_sees_concurrent_insert`](./corpus/mysql/transactions_visibility.sql#L25) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::repeatable_read_for_update_current_read`](./corpus/mysql/transactions_visibility.sql#L34) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::repeatable_read_update_current_read`](./corpus/mysql/transactions_visibility.sql#L42) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::repeatable_read_ignores_concurrent_update`](./corpus/mysql/transactions_visibility.sql#L50) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::read_committed_sees_concurrent_update`](./corpus/mysql/transactions_visibility.sql#L58) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::repeatable_read_ignores_concurrent_delete`](./corpus/mysql/transactions_visibility.sql#L67) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::read_committed_sees_concurrent_delete`](./corpus/mysql/transactions_visibility.sql#L75) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::set_transaction_read_uncommitted`](./corpus/mysql/transactions_visibility.sql#L84) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::set_transaction_serializable`](./corpus/mysql/transactions_visibility.sql#L90) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::set_transaction_repeatable_read`](./corpus/mysql/transactions_visibility.sql#L96) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::start_transaction_read_only_rejects_write`](./corpus/mysql/transactions_visibility.sql#L102) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::start_transaction_read_only_allows_read`](./corpus/mysql/transactions_visibility.sql#L109) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::start_transaction_read_write`](./corpus/mysql/transactions_visibility.sql#L116) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::start_transaction_consistent_snapshot`](./corpus/mysql/transactions_visibility.sql#L122) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::savepoint_release_then_rollback`](./corpus/mysql/transactions_visibility.sql#L128) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::savepoint_rollback_to_missing`](./corpus/mysql/transactions_visibility.sql#L139) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::savepoint_outside_transaction_autocommit`](./corpus/mysql/transactions_visibility.sql#L145) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::autocommit_zero_keeps_own_changes`](./corpus/mysql/transactions_visibility.sql#L151) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::autocommit_one_commits_pending_work`](./corpus/mysql/transactions_visibility.sql#L158) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::autocommit_scoped_session_semantics`](./corpus/mysql/transactions_visibility.sql#L166) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::autocommit_reassign_same_value`](./corpus/mysql/transactions_visibility.sql#L174) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::autocommit_invalid_value_rejected`](./corpus/mysql/transactions_visibility.sql#L181) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::ddl_implicitly_commits_pending_work`](./corpus/mysql/transactions_visibility.sql#L186) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::temporary_table_ddl_does_not_commit`](./corpus/mysql/transactions_visibility.sql#L195) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::lock_tables_read`](./corpus/mysql/transactions_visibility.sql#L204) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::unlock_tables_noop`](./corpus/mysql/transactions_visibility.sql#L209) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::xa_rollback_unknown_xid`](./corpus/mysql/transactions_visibility.sql#L214) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::for_update_nowait_basic`](./corpus/mysql/transactions_visibility.sql#L219) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::for_update_skip_locked_basic`](./corpus/mysql/transactions_visibility.sql#L224) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::for_share_basic`](./corpus/mysql/transactions_visibility.sql#L229) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::for_update_missing_row`](./corpus/mysql/transactions_visibility.sql#L234) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::transaction_control_rollback_no_active_txn`](./corpus/mysql/transactions_visibility.sql#L239) | Transactions and locks | Schema state, row identity and transaction history |
| [`transactions_visibility::transaction_control_commit_no_active_txn`](./corpus/mysql/transactions_visibility.sql#L244) | Transactions and locks | Schema state, row identity and transaction history |
| [`types_more::bit_type_roundtrip`](./corpus/mysql/types_more.sql#L3) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::bit_type_default_length`](./corpus/mysql/types_more.sql#L10) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::set_type_roundtrip`](./corpus/mysql/types_more.sql#L17) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::set_type_invalid_member`](./corpus/mysql/types_more.sql#L24) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::enum_ordinal_and_name`](./corpus/mysql/types_more.sql#L30) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::enum_case_insensitive_value`](./corpus/mysql/types_more.sql#L37) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::binary_padding_zero_bytes`](./corpus/mysql/types_more.sql#L44) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::varbinary_embedded_bytes`](./corpus/mysql/types_more.sql#L51) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::char_trailing_spaces_retrieval`](./corpus/mysql/types_more.sql#L58) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::varchar_embedded_nul`](./corpus/mysql/types_more.sql#L65) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::lob_family_roundtrip`](./corpus/mysql/types_more.sql#L72) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::text_invalid_utf8_rejected`](./corpus/mysql/types_more.sql#L79) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::year_type_values`](./corpus/mysql/types_more.sql#L85) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::year_out_of_range`](./corpus/mysql/types_more.sql#L92) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::decimal_rounding_half`](./corpus/mysql/types_more.sql#L98) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::decimal_invalid_scale_ddl`](./corpus/mysql/types_more.sql#L105) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::unsigned_extrema_and_overflow`](./corpus/mysql/types_more.sql#L110) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::insert_ignore_clamps_range`](./corpus/mysql/types_more.sql#L117) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::multi_row_insert_partial_error_atomic`](./corpus/mysql/types_more.sql#L124) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::multi_row_insert_ignore_keeps_valid`](./corpus/mysql/types_more.sql#L130) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::decimal_scale_descriptor`](./corpus/mysql/types_more.sql#L136) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::boolean_column_type_metadata`](./corpus/mysql/types_more.sql#L143) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::enum_empty_member`](./corpus/mysql/types_more.sql#L149) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::uuid_column_type_rejected`](./corpus/mysql/types_more.sql#L156) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::floating_exponent_literal`](./corpus/mysql/types_more.sql#L161) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::implicit_string_conversion_arithmetic`](./corpus/mysql/types_more.sql#L166) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::shift_and_bitwise_operations`](./corpus/mysql/types_more.sql#L171) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`types_more::division_modulo_edges`](./corpus/mysql/types_more.sql#L176) | Types and domains | Descriptor, exact cells, driver and fetch phase |
| [`writes_advanced::insert_default_keyword`](./corpus/mysql/writes_advanced.sql#L3) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_default_values_empty`](./corpus/mysql/writes_advanced.sql#L9) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_set_multiple_columns`](./corpus/mysql/writes_advanced.sql#L15) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_select_self`](./corpus/mysql/writes_advanced.sql#L20) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_row_alias_upsert`](./corpus/mysql/writes_advanced.sql#L25) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::upsert_multiple_unique_conflicts`](./corpus/mysql/writes_advanced.sql#L32) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::replace_multiple_unique_conflicts`](./corpus/mysql/writes_advanced.sql#L39) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_ignore_multiple_warnings`](./corpus/mysql/writes_advanced.sql#L46) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::upsert_unchanged_affected_rows`](./corpus/mysql/writes_advanced.sql#L52) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::upsert_changed_affected_rows`](./corpus/mysql/writes_advanced.sql#L59) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::update_assignment_order_left_to_right`](./corpus/mysql/writes_advanced.sql#L66) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::update_self_reference_concatenation`](./corpus/mysql/writes_advanced.sql#L72) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::update_ignore_duplicate_key`](./corpus/mysql/writes_advanced.sql#L78) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::update_late_failure_atomic`](./corpus/mysql/writes_advanced.sql#L85) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::delete_multi_table_join`](./corpus/mysql/writes_advanced.sql#L92) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::auto_increment_increment_offset`](./corpus/mysql/writes_advanced.sql#L98) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::auto_increment_rollback_does_not_reuse`](./corpus/mysql/writes_advanced.sql#L107) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::auto_increment_failed_insert_consumes_value`](./corpus/mysql/writes_advanced.sql#L116) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::auto_increment_alter_reset`](./corpus/mysql/writes_advanced.sql#L124) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::last_insert_id_expr_sets_session`](./corpus/mysql/writes_advanced.sql#L132) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_returning_not_mysql_syntax`](./corpus/mysql/writes_advanced.sql#L138) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::insert_set_empty_rejected`](./corpus/mysql/writes_advanced.sql#L143) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::replace_into_default_values`](./corpus/mysql/writes_advanced.sql#L148) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::update_join_with_limit`](./corpus/mysql/writes_advanced.sql#L155) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::delete_with_subquery_self_reference`](./corpus/mysql/writes_advanced.sql#L161) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::replace_missing_row_inserts`](./corpus/mysql/writes_advanced.sql#L167) | Writes and counts | Session mode, returned types, values and warnings |
| [`writes_advanced::on_duplicate_key_update_self_table`](./corpus/mysql/writes_advanced.sql#L173) | Writes and counts | Session mode, returned types, values and warnings |
