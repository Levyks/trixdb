//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod account;
pub mod ddl;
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
pub mod types;

use trixdb_core::Dialect;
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
};
