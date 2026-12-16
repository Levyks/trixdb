//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod account;
pub mod ddl;
pub mod binds;
pub mod diagnostic;
pub mod dictionary;
pub mod functions;
pub mod grammar;
pub mod json_clause;
pub mod partition;
pub mod headings;
pub mod naming;
pub mod parameters;
pub mod raise;
pub mod relations;
pub mod script;
pub mod types;
pub mod insert_all;
pub mod statement;

use trixdb_core::{Dialect, IsolationLevel};
use trixdb_ir::dialect::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;

pub use diagnostic::{OracleProfile, code, diagnose, render, sqlerrm};

/// Oracle dialect semantics value.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::Oracle,
    null_ordering_ascending: NullPlacement::Last,
    null_ordering_descending: NullPlacement::First,
    concat: ConcatMode::EmptyIfOneNull,
    unique_nulls: UniqueNulls::ExemptAllNull,
    empty_string_as_null: true,
    default_isolation: IsolationLevel::ReadCommitted,
    date_values_are_date: true,
    temporal_day_arithmetic: true,
    concat_operator: true,
    json_arrow_operators: false,
    extended_operators: false,
    at_time_zone: true,
    variables: false,
    sequences: true,
    connect_by: true,
    implicit_dual: true,
    rowid_pseudocolumn: true,
    outer_join_operator: true,
    natural_join_key_unqualified: true,
    star_keeps_spelling: false,
    source_text_headings: true,
    keeps_declared_types: false,
    upper_cases_view_columns: true,
    folds_inferred_names: false,
    auto_increment: false,
    ordered_dml: false,
    sequential_assignment: false,
    counts_changed_rows: false,
    deferred_uniqueness: true,
    upsert_syntax: false,
    oracle_ddl: true,
    session_commands: false,
    explicit_transactions: false,
    strict_transaction_modes: true,
    numbered_binds: true,
    backslash_escapes: false,
    vendor_call_forms: false,
};
