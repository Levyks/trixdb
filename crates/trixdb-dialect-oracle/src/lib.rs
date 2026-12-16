//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod account;
pub mod binds;
pub mod ddl;
pub mod diagnostic;
pub mod dictionary;
pub mod frontend_ops;
pub mod functions;
pub mod grammar;
pub mod headings;
pub mod insert_all;
pub mod json_clause;
pub mod lower;
pub mod naming;
pub mod outer_join;
pub mod parameters;
pub mod partition;
pub mod pivot;
pub mod plsql;
pub mod raise;
pub mod relations;
pub mod routine;
pub mod rowid;
pub mod script;
pub mod statement;
pub mod table;
pub mod types;

use trixdb_core::{Dialect, IsolationLevel, UniqueNulls};
use trixdb_ir::NullPlacement;
use trixdb_ir::dialect::DialectSemantics;

pub use diagnostic::{OracleProfile, code, diagnose, render, sqlerrm};

/// The sqlparser grammar for Oracle source text.
pub fn grammar_dialect() -> &'static dyn sqlparser::dialect::Dialect {
    &sqlparser::dialect::OracleDialect {}
}

/// Oracle dialect semantics value.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::Oracle,
    null_ordering_ascending: NullPlacement::Last,
    null_ordering_descending: NullPlacement::First,
    unique_nulls: UniqueNulls::ExemptAllNull,
    empty_string_as_null: true,
    default_isolation: IsolationLevel::ReadCommitted,
    date_values_are_date: true,
    variables: false,
    sequences: true,
    connect_by: true,
    implicit_dual: true,
    natural_join_key_unqualified: true,
    star_keeps_spelling: false,
    source_text_headings: true,
    upper_cases_view_columns: true,
    folds_inferred_names: false,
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
};
