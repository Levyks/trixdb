# Compatibility case index

This is a static routing index from the stopped checkout, not a new ledger or a test report. It maps **124 ledger entries and 65 additional Oracle probes** to the original case sources and a goal that owns the investigation. Repeated IDs across releases represent separate observations. G06 re-establishes evidence before G32–G39 use these lists. Keep new probes even when the inherited ledger predates them.

For each row record exact server build, driver, actual targets run, phase of first divergence, typed diff, engine regression test, final disposition and evidence path. Scope fixes to a version when servers disagree. An entry with `@tns` is specific to that target. Pass only the name before `@` to the harness filter. Keep a case open until it has a verified resolution, a documented product limit or a target-specific harness diagnosis backed by an independent driver.

Source links use handoff line numbers. Search by case ID if the file has moved. The MySQL file name is historical. Re-run its entries independently against MySQL 8.4 and MariaDB.

## Oracle Free handoff (9)

[Original ledger](../../crates/trixdb-difftest/expected-failures.oracle-23.txt)

| Source case | Primary goal | Evidence to capture |
|---|---|---|
| [`data_dictionary::v_version_banner`](../../crates/trixdb-difftest/corpus/data_dictionary.sql#L82) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`binds::date_bind_roundtrip`](../../crates/trixdb-difftest/corpus/binds.sql#L63) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::months_between_shape`](../../crates/trixdb-difftest/corpus/oracle_dates.sql#L53) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`transactions_concurrency::read_only_transaction_rejects_writes`](../../crates/trixdb-difftest/corpus/transactions_concurrency.sql#L48) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_nvl_decode::nanvl_replaces_nan`](../../crates/trixdb-difftest/corpus/oracle_nvl_decode.sql#L109) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_day_to_second_result_column@tns`](../../crates/trixdb-difftest/corpus/intervals.sql#L71) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_year_to_month_result_column@tns`](../../crates/trixdb-difftest/corpus/intervals.sql#L78) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`intervals::negative_interval_result_column@tns`](../../crates/trixdb-difftest/corpus/intervals.sql#L85) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dialect::parenthesised_union@tns`](../../crates/trixdb-difftest/corpus/oracle_dialect.sql#L117) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |

## Oracle 11g historical ledger (36)

[Original ledger](../../crates/trixdb-difftest/expected-failures.oracle-11.txt)

| Source case | Primary goal | Evidence to capture |
|---|---|---|
| [`ansi_setops::except`](../../crates/trixdb-difftest/corpus/ansi_setops.sql#L28) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`binds::date_bind_roundtrip`](../../crates/trixdb-difftest/corpus/binds.sql#L63) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`cte::with_referenced_twice`](../../crates/trixdb-difftest/corpus/cte.sql#L70) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`data_dictionary::all_triggers_reports_timing_event_action_type`](../../crates/trixdb-difftest/corpus/data_dictionary.sql#L168) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`data_dictionary::v_version_banner`](../../crates/trixdb-difftest/corpus/data_dictionary.sql#L82) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`intervals::interval_day_to_second_result_column`](../../crates/trixdb-difftest/corpus/intervals.sql#L71) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`intervals::interval_year_to_month_result_column`](../../crates/trixdb-difftest/corpus/intervals.sql#L78) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`intervals::negative_interval_result_column`](../../crates/trixdb-difftest/corpus/intervals.sql#L85) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::date_literal_roundtrip`](../../crates/trixdb-difftest/corpus/oracle_dates.sql#L120) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::date_plus_integer`](../../crates/trixdb-difftest/corpus/oracle_dates.sql#L80) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::months_between_shape`](../../crates/trixdb-difftest/corpus/oracle_dates.sql#L53) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_dates::sysdate_returns_a_value`](../../crates/trixdb-difftest/corpus/oracle_dates.sql#L108) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_ddl::default_on_null`](../../crates/trixdb-difftest/corpus/oracle_ddl.sql#L111) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_dialect::fetch_first_rows_only`](../../crates/trixdb-difftest/corpus/oracle_dialect.sql#L81) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_dialect::parenthesised_union`](../../crates/trixdb-difftest/corpus/oracle_dialect.sql#L117) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_nvl_decode::nanvl_replaces_nan`](../../crates/trixdb-difftest/corpus/oracle_nvl_decode.sql#L109) | [G32](G32.md) | Descriptor, exact cells, driver and fetch phase |
| [`oracle_strings::listagg_distinct`](../../crates/trixdb-difftest/corpus/oracle_strings.sql#L215) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`pagination::fetch_first_rows_only`](../../crates/trixdb-difftest/corpus/pagination.sql#L83) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`pagination::fetch_first_with_ties`](../../crates/trixdb-difftest/corpus/pagination.sql#L101) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`pagination::offset_fetch`](../../crates/trixdb-difftest/corpus/pagination.sql#L92) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::nq_quote`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L46) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_angle`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L25) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_braces`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L18) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_bracket_pairs_angle`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L118) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_brackets`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L11) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_custom_delimiter`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L39) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_nested_braces`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L111) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_parens`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L32) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`quoting_identifiers::q_quote_uppercase_Q`](../../crates/trixdb-difftest/corpus/quoting_identifiers.sql#L104) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`sequences::identity_by_default`](../../crates/trixdb-difftest/corpus/sequences.sql#L66) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`sequences::identity_column_autofills`](../../crates/trixdb-difftest/corpus/sequences.sql#L55) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`transactions_concurrency::read_only_transaction_rejects_writes`](../../crates/trixdb-difftest/corpus/transactions_concurrency.sql#L48) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`translator_review::comment_with_apostrophe`](../../crates/trixdb-difftest/corpus/translator_review.sql#L20) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`translator_review::desc_nulls_first_with_fetch`](../../crates/trixdb-difftest/corpus/translator_review.sql#L93) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`types::dbms_lob_substr`](../../crates/trixdb-difftest/corpus/types.sql#L278) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`triggers::before_update_trigger_with_when_clause`](../../crates/trixdb-difftest/corpus/triggers.sql#L24) | [G36](G36.md) | Trigger event log, NEW image and rollback |

## Interrupted Oracle feature probes (65)

These cases include both previous passes and failures.

| Source case | Primary goal | Evidence to capture |
|---|---|---|
| [`oracle_features::json_value_scalar_path`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L3) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_returning_number`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L9) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_default_on_empty`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L15) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_default_on_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L21) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_error_on_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L27) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_multiple_values_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L31) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_error_on_empty`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L36) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_null_on_empty_default`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L41) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_array_element`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L47) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_object`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L53) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_array`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L59) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_wrapper`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L65) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_conditional_wrapper_on_array`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L71) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_with_conditional_wrapper_on_scalar`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L77) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_scalar_without_wrapper`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L83) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_error_on_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L89) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_empty_array_on_empty`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L94) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_query_wildcard_with_wrapper`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L100) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_present`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L106) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_absent`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L112) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_filter`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L118) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_filter_no_match`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L124) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_error_on_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L130) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_exists_true_on_error`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L135) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::json_value_from_column`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L141) | [G33](G33.md) | Source spans, headings, values and diagnostics |
| [`oracle_features::lock_nowait_conflict`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L153) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::lock_nowait_other_row_is_free`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L163) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::lock_wait_timeout`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L174) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::lock_skip_locked`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L183) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::lock_table_nowait_conflict`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L196) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::lock_table_free`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L205) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_allows_violation`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L213) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_validate_rejects_existing_violation`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L222) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_novalidate_checks_new_rows`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L230) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_novalidate_keeps_old_rows`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L239) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_status_in_dictionary`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L249) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_novalidate_status_in_dictionary`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L258) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_created_disabled`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L267) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_primary_key_allows_duplicates`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L275) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_primary_key_rejects_duplicates`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L285) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_disable_foreign_key_allows_orphans`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L294) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_enable_foreign_key_rejects_orphans`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L304) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::constraint_drop_by_name`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L313) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_self_join`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L324) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_join_through_view`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L334) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_delete_by_subquery`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L344) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_update_by_value`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L353) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_text_length`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L361) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_roundtrip_through_char`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L369) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_in_group_by_subquery_join`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L378) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::rowid_distinct_per_row`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L388) | [G34](G34.md) | Schema state, row identity and transaction history |
| [`oracle_features::stored_function_in_insert_values`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L399) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_update_set_and_where`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L408) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_delete_where`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L420) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_insert_select`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L429) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_in_merge`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L442) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::stored_function_with_dml_in_dml_is_rejected`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L452) | [G35](G35.md) | Function resolution, nested effects and rights |
| [`oracle_features::trigger_mutating_table_is_ora_04091`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L461) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_merge_insert_and_update`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L469) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_insert_all`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L482) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_fires_for_cascaded_delete`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L492) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::instead_of_update_trigger_on_view`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L506) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::instead_of_delete_trigger_on_view`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L517) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_dbms_output_does_not_fail_dml`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L530) | [G36](G36.md) | Trigger event log, NEW image and rollback |
| [`oracle_features::trigger_before_row_modifies_new_in_merge`](../../crates/trixdb-difftest/corpus/oracle_features.sql#L537) | [G36](G36.md) | Trigger event log, NEW image and rollback |

## MariaDB results in the historical MySQL ledger (79)

[Original ledger](../../crates/trixdb-difftest/expected-failures.mysql-8.txt)

| Source case | Primary goal | Evidence to capture |
|---|---|---|
| [`datetime::add_months_edge`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L118) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::date_add_sub`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L28) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::date_add_units`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L33) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::date_fn_on_datetime`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L98) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::date_literals`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L3) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::datetime_fraction`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L108) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::extract_fn`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L93) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::get_format`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L128) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::invalid_date`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L113) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::makedate_maketime`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L68) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::now_shape`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L133) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::period_fns`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L123) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::quarter_week`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L23) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::str_to_date`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L58) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::time_arith`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L73) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::time_to_sec`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L78) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::timestampadd`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L48) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`datetime::unix_timestamp`](../../crates/trixdb-difftest/corpus/mysql/datetime.sql#L88) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`ddl::check_constraint`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L112) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::create_or_replace_view`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L144) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::create_table_as_select`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L43) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::create_table_if_not_exists`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L9) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::create_table_like`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L37) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::create_view`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L138) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::drop_missing`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L32) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::drop_referenced_table`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L185) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::rename_table`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L73) | [G38](G38.md) | Counts, constraints, data and index state |
| [`ddl::temporary_table`](../../crates/trixdb-difftest/corpus/mysql/ddl.sql#L158) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::delete_limit`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L88) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::fk_restrict_delete`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L53) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::fk_violation`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L48) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::insert_set_syntax`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L18) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::insert_wrong_column_count`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L103) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::replace_into`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L28) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::row_count_after_update`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L186) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::update_join`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L78) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::update_no_change_count`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L63) | [G38](G38.md) | Counts, constraints, data and index state |
| [`dml::update_order_limit`](../../crates/trixdb-difftest/corpus/mysql/dml.sql#L68) | [G38](G38.md) | Counts, constraints, data and index state |
| [`functions::ascii_char`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L73) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::bit_ops`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L138) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::cast_signed`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L98) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::coalesce_ifnull`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L83) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::comparison_types`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L148) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::convert_fn`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L113) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::division_by_zero`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L123) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::format_hex`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L78) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::implicit_string_to_number`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L118) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::integer_division_zero`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L128) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::interval_fn`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L193) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::json_object_array`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L208) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::json_valid_type`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L213) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::length_char_length`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L33) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::md5_sha`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L163) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::mod_zero`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L133) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::quote_fn`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L183) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`functions::regexp`](../../crates/trixdb-difftest/corpus/mysql/functions.sql#L198) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`meta::create_database`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L107) | [G38](G38.md) | Counts, constraints, data and index state |
| [`meta::describe`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L23) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::information_schema_columns`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L38) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::information_schema_key_usage`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L43) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::information_schema_schemata`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L48) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::select_database`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L3) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`meta::show_columns`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L18) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::show_tables`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L13) | [G39](G39.md) | Metadata, spelling and grant visibility |
| [`meta::system_var_unknown`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L73) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`meta::use_database`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L96) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`meta::user_variable_expr`](../../crates/trixdb-difftest/corpus/mysql/meta.sql#L84) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::comments`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L148) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::cte`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L108) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::like_case_insensitive`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L188) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::literal_arithmetic`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L3) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::string_literals`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L8) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`select::union_all`](../../crates/trixdb-difftest/corpus/mysql/select.sql#L98) | [G37](G37.md) | Session mode, returned types, values and warnings |
| [`types::blob_roundtrip`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L69) | [G38](G38.md) | Counts, constraints, data and index state |
| [`types::decimal_overflow`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L43) | [G38](G38.md) | Counts, constraints, data and index state |
| [`types::enum_invalid`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L90) | [G38](G38.md) | Counts, constraints, data and index state |
| [`types::tinyint_overflow`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L17) | [G38](G38.md) | Counts, constraints, data and index state |
| [`types::unsigned_negative`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L23) | [G38](G38.md) | Counts, constraints, data and index state |
| [`types::varchar_too_long`](../../crates/trixdb-difftest/corpus/mysql/types.sql#L49) | [G38](G38.md) | Counts, constraints, data and index state |
