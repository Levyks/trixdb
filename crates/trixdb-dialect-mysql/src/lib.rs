//! MySQL SQL frontend: semantics, independent MySQL/SQLSTATE diagnostic
//! rendering, declared type spelling, parser with source fidelity, and
//! virtual dictionary metadata (G09, G10, G14, T13).

pub mod binds;
pub mod diagnostic;
pub mod dictionary;
pub mod grammar;
pub mod headings;
pub mod functions;
pub mod mysql_type;
pub mod naming;
pub mod raise;
pub mod relations;
pub mod script;
pub mod types;
pub mod statement;
pub mod session;
pub mod variables;

use trixdb_core::{Dialect, IsolationLevel};
use trixdb_ir::dialect::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;

pub use diagnostic::{EMITTED_CODES, MysqlProfile, code, diagnose, render, sqlstate};
pub use mysql_type::*;

/// MySQL dialect semantics value.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::MySql,
    null_ordering_ascending: NullPlacement::First,
    null_ordering_descending: NullPlacement::Last,
    concat: ConcatMode::PropagateNull,
    unique_nulls: UniqueNulls::ExemptAnyNull,
    empty_string_as_null: false,
    default_isolation: IsolationLevel::Snapshot,
    date_values_are_date: false,
    temporal_day_arithmetic: false,
    concat_operator: false,
    json_arrow_operators: true,
    extended_operators: true,
    at_time_zone: false,
    variables: true,
    sequences: false,
    connect_by: false,
    implicit_dual: false,
    rowid_pseudocolumn: false,
    outer_join_operator: false,
    natural_join_key_unqualified: false,
    star_keeps_spelling: true,
    source_text_headings: false,
    keeps_declared_types: true,
    upper_cases_view_columns: false,
    folds_inferred_names: true,
    auto_increment: true,
    ordered_dml: true,
    sequential_assignment: true,
    counts_changed_rows: true,
    deferred_uniqueness: false,
    upsert_syntax: true,
    oracle_ddl: false,
    session_commands: true,
    explicit_transactions: true,
    strict_transaction_modes: false,
    numbered_binds: false,
    backslash_escapes: true,
    vendor_call_forms: true,
};
