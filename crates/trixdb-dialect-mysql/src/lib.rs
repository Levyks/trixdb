//! MySQL SQL frontend: semantics, independent MySQL/SQLSTATE diagnostic
//! rendering, declared type spelling, parser with source fidelity, and
//! virtual dictionary metadata (G09, G10, G14, T13).

pub mod aggregates;
pub mod binds;
pub mod command;
pub mod diagnostic;
pub mod dictionary;
pub mod expression;
pub mod functions;
pub mod grammar;
pub mod headings;
mod keywords;
pub mod lexical;
pub mod mysql_type;
pub mod naming;
pub mod partition;
pub mod raise;
pub mod relations;
pub mod script;
pub mod session;
pub mod sqlstate;
pub mod statement;
pub mod stored;
pub mod table;
pub mod table_options;
pub mod transaction;
pub mod types;
pub mod upsert;
pub mod variables;

use trixdb_ir::dialect::DialectSemantics;

pub use diagnostic::{EMITTED_CODES, MysqlProfile, code, diagnose, render, sqlstate};

/// The sqlparser grammar for text written under `modes`.
pub fn grammar_dialect(
    modes: trixdb_ir::mysql::SqlModes,
) -> &'static dyn sqlparser::dialect::Dialect {
    lexical::grammar(modes)
}
pub use mysql_type::*;

/// MySQL dialect semantics value.
pub const SEMANTICS: DialectSemantics = trixdb_ir::dialect::MYSQL_SEMANTICS;
