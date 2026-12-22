// Consolidated integration test binary for trixdb-sql.
#![allow(dead_code)]

#[allow(unused_imports)]
mod support;

#[path = "suites/accounts.rs"]
mod accounts;
#[path = "suites/adaptive_joins.rs"]
mod adaptive_joins;
#[path = "suites/analyze_stats.rs"]
mod analyze_stats;
#[path = "suites/audit_correctness.rs"]
mod audit_correctness;
#[path = "suites/builtin_registry.rs"]
mod builtin_registry;
#[path = "suites/c4_isolation.rs"]
mod c4_isolation;
#[path = "suites/c4_sweep.rs"]
mod c4_sweep;
#[path = "suites/cancel_budget.rs"]
mod cancel_budget;
#[path = "suites/catalog_codec.rs"]
mod catalog_codec;
#[path = "suites/catalog_pinning.rs"]
mod catalog_pinning;
#[path = "suites/comparison_domain.rs"]
mod comparison_domain;
#[path = "suites/compiler_connection.rs"]
mod compiler_connection;
#[path = "suites/concurrency.rs"]
mod concurrency;
#[path = "suites/connect_by.rs"]
mod connect_by;
#[path = "suites/constraint_provenance.rs"]
mod constraint_provenance;
#[path = "suites/core.rs"]
mod core;
#[path = "suites/correctness_regressions.rs"]
mod correctness_regressions;
#[path = "suites/count_sink.rs"]
mod count_sink;
#[path = "suites/creation_context.rs"]
mod creation_context;
#[path = "suites/date_keys.rs"]
mod date_keys;
#[path = "suites/ddl_cancellation.rs"]
mod ddl_cancellation;
#[path = "suites/ddl_dml_race.rs"]
mod ddl_dml_race;
#[path = "suites/ddl_exit_matrix.rs"]
mod ddl_exit_matrix;
#[path = "suites/decode_substr.rs"]
mod decode_substr;
#[path = "suites/definition_language.rs"]
mod definition_language;
#[path = "suites/delete_covering.rs"]
mod delete_covering;
#[path = "suites/derived_tables.rs"]
mod derived_tables;
#[path = "suites/dialect_dispatch.rs"]
mod dialect_dispatch;
#[path = "suites/dialect_matrix.rs"]
mod dialect_matrix;
#[path = "suites/dialect_semantics.rs"]
mod dialect_semantics;
#[path = "suites/dialect_types.rs"]
mod dialect_types;
#[path = "suites/dictionary.rs"]
mod dictionary;
#[path = "suites/distinct_order_by.rs"]
mod distinct_order_by;
#[path = "suites/e4_unified_api.rs"]
mod e4_unified_api;
#[path = "suites/e5_resources.rs"]
mod e5_resources;
#[path = "suites/e9b_grouping.rs"]
mod e9b_grouping;
#[path = "suites/e9d_batch.rs"]
mod e9d_batch;
#[path = "suites/exact_types.rs"]
mod exact_types;
#[path = "suites/exists_cardinality.rs"]
mod exists_cardinality;
#[path = "suites/exists_probe.rs"]
mod exists_probe;
#[path = "suites/fake_frontend.rs"]
mod fake_frontend;
#[path = "suites/foreign_key_waits.rs"]
mod foreign_key_waits;
#[path = "suites/fulltext.rs"]
mod fulltext;
#[path = "suites/fuzz_qualification.rs"]
mod fuzz_qualification;
#[path = "suites/g02_namespace.rs"]
mod g02_namespace;
#[path = "suites/g03_admission.rs"]
mod g03_admission;
#[path = "suites/g04_auth.rs"]
mod g04_auth;
#[path = "suites/g05_validity.rs"]
mod g05_validity;
#[path = "suites/g09_diagnostics.rs"]
mod g09_diagnostics;
#[path = "suites/g09_vendor_guard.rs"]
mod g09_vendor_guard;
#[path = "suites/g10_g16_access.rs"]
mod g10_g16_access;
#[path = "suites/g15_g17_integration.rs"]
mod g15_g17_integration;
#[path = "suites/grouping_sets.rs"]
mod grouping_sets;
#[path = "suites/identifier_policy.rs"]
mod identifier_policy;
#[path = "suites/independent.rs"]
mod independent;
#[path = "suites/input_cells.rs"]
mod input_cells;
#[path = "suites/insert_from_query.rs"]
mod insert_from_query;
#[path = "suites/join_order.rs"]
mod join_order;
#[cfg(feature = "test-support")]
#[path = "suites/key_lists.rs"]
mod key_lists;
#[path = "suites/keyed_merge_subquery.rs"]
mod keyed_merge_subquery;
#[path = "suites/leading_comments.rs"]
mod leading_comments;
#[path = "suites/lock_table.rs"]
mod lock_table;
#[path = "suites/locking_reads.rs"]
mod locking_reads;
#[path = "suites/long_statements.rs"]
mod long_statements;
#[path = "suites/mysql_audit.rs"]
mod mysql_audit;
#[path = "suites/mysql_core.rs"]
mod mysql_core;
#[path = "suites/mysql_ddl.rs"]
mod mysql_ddl;
#[path = "suites/mysql_ddl_gaps.rs"]
mod mysql_ddl_gaps;
#[path = "suites/mysql_events.rs"]
mod mysql_events;
#[path = "suites/mysql_multitable_write.rs"]
mod mysql_multitable_write;
#[path = "suites/mysql_stored.rs"]
mod mysql_stored;
#[path = "suites/mysql_views.rs"]
mod mysql_views;
#[path = "suites/oracle_builtins.rs"]
mod oracle_builtins;
#[path = "suites/oracle_core.rs"]
mod oracle_core;
#[path = "suites/oracle_ddl_ext.rs"]
mod oracle_ddl_ext;
#[path = "suites/oracle_direct_binds.rs"]
mod oracle_direct_binds;
#[path = "suites/oracle_functions.rs"]
mod oracle_functions;
#[path = "suites/oracle_releases.rs"]
mod oracle_releases;
#[path = "suites/oracle_wiring.rs"]
mod oracle_wiring;
#[path = "suites/order_by_nulls.rs"]
mod order_by_nulls;
#[cfg(feature = "test-support")]
#[path = "suites/outer_index_joins.rs"]
mod outer_index_joins;
#[path = "suites/owner_guards.rs"]
mod owner_guards;
#[path = "suites/p1_update.rs"]
mod p1_update;
#[path = "suites/p2_prepared.rs"]
mod p2_prepared;
#[path = "suites/p2_textcache.rs"]
mod p2_textcache;
#[path = "suites/p3_cursor_streaming.rs"]
mod p3_cursor_streaming;
#[path = "suites/p3_distinct.rs"]
mod p3_distinct;
#[path = "suites/p3_fetch_scaling.rs"]
mod p3_fetch_scaling;
#[path = "suites/p3_joins.rs"]
mod p3_joins;
#[path = "suites/p3_ordering.rs"]
mod p3_ordering;
#[path = "suites/p3_scan.rs"]
mod p3_scan;
#[path = "suites/p3_typed_agg.rs"]
mod p3_typed_agg;
#[path = "suites/partition_utils.rs"]
mod partition_utils;
#[path = "suites/plan_rewrites.rs"]
mod plan_rewrites;
#[path = "suites/planner_smoke.rs"]
mod planner_smoke;
#[path = "suites/plsql.rs"]
mod plsql;
#[path = "suites/plsql_ext.rs"]
mod plsql_ext;
#[path = "suites/primary_alias.rs"]
mod primary_alias;
#[path = "suites/query_paths.rs"]
mod query_paths;
#[path = "suites/read_ahead_joins.rs"]
mod read_ahead_joins;
#[path = "suites/read_committed.rs"]
mod read_committed;
#[path = "suites/receipts.rs"]
mod receipts;
#[path = "suites/release_batch_matrix.rs"]
mod release_batch_matrix;
#[path = "suites/release_join_using.rs"]
mod release_join_using;
#[path = "suites/release_numeric.rs"]
mod release_numeric;
#[path = "suites/release_p0.rs"]
mod release_p0;
#[path = "suites/retention.rs"]
mod retention;
#[path = "suites/row_limits.rs"]
mod row_limits;
#[path = "suites/scalar_subquery.rs"]
mod scalar_subquery;
#[path = "suites/scan_forms.rs"]
mod scan_forms;
#[path = "suites/sequence_pseudocolumns.rs"]
mod sequence_pseudocolumns;
#[path = "suites/setops.rs"]
mod setops;
#[path = "suites/spill.rs"]
mod spill;
#[path = "suites/sql_semantics.rs"]
mod sql_semantics;
#[path = "suites/stable_user_ids.rs"]
mod stable_user_ids;
#[path = "suites/statement_undo.rs"]
mod statement_undo;
#[path = "suites/subquery_shortcircuit.rs"]
mod subquery_shortcircuit;
#[path = "suites/syntax_surface.rs"]
mod syntax_surface;
#[path = "suites/sysrel_cross.rs"]
mod sysrel_cross;
#[path = "suites/table_id_bounds.rs"]
mod table_id_bounds;
#[path = "suites/to_char.rs"]
mod to_char;
#[path = "suites/trunc_date_type.rs"]
mod trunc_date_type;
#[path = "suites/txn_state_machine.rs"]
mod txn_state_machine;
#[path = "suites/unique_build.rs"]
mod unique_build;
#[path = "suites/unique_nulls.rs"]
mod unique_nulls;
#[path = "suites/uuids.rs"]
mod uuids;
#[cfg(feature = "test-support")]
#[path = "suites/work_counts.rs"]
mod work_counts;
