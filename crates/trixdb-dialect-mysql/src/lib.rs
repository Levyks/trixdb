//! MySQL SQL frontend: semantics, independent MySQL/SQLSTATE diagnostic
//! rendering, declared type spelling, parser with source fidelity, and
//! virtual dictionary metadata (G09, G10, G14, T13).

pub mod binds;
pub mod command;
pub mod diagnostic;
pub mod dictionary;
pub mod frontend_ops;
pub mod functions;
pub mod grammar;
pub mod headings;
pub mod lower;
pub mod mysql_type;
pub mod naming;
pub mod raise;
pub mod relations;
pub mod script;
pub mod session;
pub mod statement;
pub mod stored;
pub mod table;
pub mod transaction;
pub mod types;
pub mod variables;

use trixdb_ir::dialect::DialectSemantics;

pub use diagnostic::{EMITTED_CODES, MysqlProfile, code, diagnose, render, sqlstate};

/// The sqlparser grammar for MySQL source text.
pub fn grammar_dialect() -> &'static dyn sqlparser::dialect::Dialect {
    &sqlparser::dialect::MySqlDialect {}
}
pub use mysql_type::*;

/// MySQL dialect semantics value.
pub const SEMANTICS: DialectSemantics = trixdb_ir::dialect::MYSQL_SEMANTICS;
