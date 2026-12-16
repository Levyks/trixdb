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
| [`datetime::add_months_edge`](corpus/mysql/datetime.sql#L118) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_add_sub`](corpus/mysql/datetime.sql#L28) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_add_units`](corpus/mysql/datetime.sql#L33) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_fn_on_datetime`](corpus/mysql/datetime.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::date_literals`](corpus/mysql/datetime.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::datetime_fraction`](corpus/mysql/datetime.sql#L108) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::extract_fn`](corpus/mysql/datetime.sql#L93) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::get_format`](corpus/mysql/datetime.sql#L128) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::invalid_date`](corpus/mysql/datetime.sql#L113) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::makedate_maketime`](corpus/mysql/datetime.sql#L68) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::now_shape`](corpus/mysql/datetime.sql#L133) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::period_fns`](corpus/mysql/datetime.sql#L123) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::quarter_week`](corpus/mysql/datetime.sql#L23) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::str_to_date`](corpus/mysql/datetime.sql#L58) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::time_arith`](corpus/mysql/datetime.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::time_to_sec`](corpus/mysql/datetime.sql#L78) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::timestampadd`](corpus/mysql/datetime.sql#L48) | Values and sessions | Session mode, returned types, values and warnings |
| [`datetime::unix_timestamp`](corpus/mysql/datetime.sql#L88) | Values and sessions | Session mode, returned types, values and warnings |
| [`ddl::check_constraint`](corpus/mysql/ddl.sql#L112) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_or_replace_view`](corpus/mysql/ddl.sql#L144) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_as_select`](corpus/mysql/ddl.sql#L43) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_if_not_exists`](corpus/mysql/ddl.sql#L9) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_table_like`](corpus/mysql/ddl.sql#L37) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::create_view`](corpus/mysql/ddl.sql#L138) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_missing`](corpus/mysql/ddl.sql#L32) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::drop_referenced_table`](corpus/mysql/ddl.sql#L185) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::rename_table`](corpus/mysql/ddl.sql#L73) | Schema and writes | Counts, constraints, data and index state |
| [`ddl::temporary_table`](corpus/mysql/ddl.sql#L158) | Schema and writes | Counts, constraints, data and index state |
| [`dml::delete_limit`](corpus/mysql/dml.sql#L88) | Schema and writes | Counts, constraints, data and index state |
| [`dml::fk_restrict_delete`](corpus/mysql/dml.sql#L53) | Schema and writes | Counts, constraints, data and index state |
| [`dml::fk_violation`](corpus/mysql/dml.sql#L48) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_set_syntax`](corpus/mysql/dml.sql#L18) | Schema and writes | Counts, constraints, data and index state |
| [`dml::insert_wrong_column_count`](corpus/mysql/dml.sql#L103) | Schema and writes | Counts, constraints, data and index state |
| [`dml::replace_into`](corpus/mysql/dml.sql#L28) | Schema and writes | Counts, constraints, data and index state |
| [`dml::row_count_after_update`](corpus/mysql/dml.sql#L186) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_join`](corpus/mysql/dml.sql#L78) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_no_change_count`](corpus/mysql/dml.sql#L63) | Schema and writes | Counts, constraints, data and index state |
| [`dml::update_order_limit`](corpus/mysql/dml.sql#L68) | Schema and writes | Counts, constraints, data and index state |
| [`functions::ascii_char`](corpus/mysql/functions.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::bit_ops`](corpus/mysql/functions.sql#L138) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::cast_signed`](corpus/mysql/functions.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::coalesce_ifnull`](corpus/mysql/functions.sql#L83) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::comparison_types`](corpus/mysql/functions.sql#L148) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::convert_fn`](corpus/mysql/functions.sql#L113) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::division_by_zero`](corpus/mysql/functions.sql#L123) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::format_hex`](corpus/mysql/functions.sql#L78) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::implicit_string_to_number`](corpus/mysql/functions.sql#L118) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::integer_division_zero`](corpus/mysql/functions.sql#L128) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::interval_fn`](corpus/mysql/functions.sql#L193) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::json_object_array`](corpus/mysql/functions.sql#L208) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::json_valid_type`](corpus/mysql/functions.sql#L213) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::length_char_length`](corpus/mysql/functions.sql#L33) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::md5_sha`](corpus/mysql/functions.sql#L163) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::mod_zero`](corpus/mysql/functions.sql#L133) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::quote_fn`](corpus/mysql/functions.sql#L183) | Values and sessions | Session mode, returned types, values and warnings |
| [`functions::regexp`](corpus/mysql/functions.sql#L198) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::create_database`](corpus/mysql/meta.sql#L107) | Schema and writes | Counts, constraints, data and index state |
| [`meta::describe`](corpus/mysql/meta.sql#L23) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_columns`](corpus/mysql/meta.sql#L38) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_key_usage`](corpus/mysql/meta.sql#L43) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::information_schema_schemata`](corpus/mysql/meta.sql#L48) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::select_database`](corpus/mysql/meta.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::show_columns`](corpus/mysql/meta.sql#L18) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::show_tables`](corpus/mysql/meta.sql#L13) | Metadata and routines | Metadata, spelling and grant visibility |
| [`meta::system_var_unknown`](corpus/mysql/meta.sql#L73) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::use_database`](corpus/mysql/meta.sql#L96) | Values and sessions | Session mode, returned types, values and warnings |
| [`meta::user_variable_expr`](corpus/mysql/meta.sql#L84) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::comments`](corpus/mysql/select.sql#L148) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::cte`](corpus/mysql/select.sql#L108) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::like_case_insensitive`](corpus/mysql/select.sql#L188) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::literal_arithmetic`](corpus/mysql/select.sql#L3) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::string_literals`](corpus/mysql/select.sql#L8) | Values and sessions | Session mode, returned types, values and warnings |
| [`select::union_all`](corpus/mysql/select.sql#L98) | Values and sessions | Session mode, returned types, values and warnings |
| [`types::blob_roundtrip`](corpus/mysql/types.sql#L69) | Schema and writes | Counts, constraints, data and index state |
| [`types::decimal_overflow`](corpus/mysql/types.sql#L43) | Schema and writes | Counts, constraints, data and index state |
| [`types::enum_invalid`](corpus/mysql/types.sql#L90) | Schema and writes | Counts, constraints, data and index state |
| [`types::tinyint_overflow`](corpus/mysql/types.sql#L17) | Schema and writes | Counts, constraints, data and index state |
| [`types::unsigned_negative`](corpus/mysql/types.sql#L23) | Schema and writes | Counts, constraints, data and index state |
| [`types::varchar_too_long`](corpus/mysql/types.sql#L49) | Schema and writes | Counts, constraints, data and index state |
