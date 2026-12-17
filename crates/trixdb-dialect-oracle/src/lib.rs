//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod account;
pub mod binds;
pub mod builtins;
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
mod release;
pub mod rowid;
pub mod script;
pub mod set_order;
pub mod statement;
pub mod table;
pub mod types;
pub mod typing;

use trixdb_ir::dialect::DialectSemantics;

pub use diagnostic::{OracleProfile, code, diagnose, render, sqlerrm};

/// The sqlparser grammar for Oracle source text.
pub fn grammar_dialect() -> &'static dyn sqlparser::dialect::Dialect {
    &sqlparser::dialect::OracleDialect {}
}

/// Oracle dialect semantics value.
pub const SEMANTICS: DialectSemantics = trixdb_ir::dialect::ORACLE_SEMANTICS;
