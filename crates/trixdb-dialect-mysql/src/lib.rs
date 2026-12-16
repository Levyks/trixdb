//! MySQL SQL frontend: semantics, independent MySQL/SQLSTATE diagnostic
//! rendering, declared type spelling, parser with source fidelity, and
//! virtual dictionary metadata (G09, G10, G14, T13).

pub mod diagnostic;
pub mod dictionary;
pub mod grammar;
pub mod headings;
pub mod functions;
pub mod mysql_type;
pub mod naming;
pub mod raise;
pub mod relations;
pub mod types;

use trixdb_core::Dialect;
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
};
