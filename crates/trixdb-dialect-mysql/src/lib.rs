//! MySQL SQL frontend: semantics, independent MySQL/SQLSTATE diagnostic
//! rendering, declared type enforcement, parser with source fidelity, and
//! virtual dictionary metadata (G09, G10, G14, T13).

pub mod diagnostic;
pub mod functions;
pub mod mysql_type;
pub mod naming;
pub mod raise;
pub mod relations;

use std::sync::Arc;

use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::{DbError, Dialect};
use trixdb_ir::dialect::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;

pub use diagnostic::{EMITTED_CODES, MysqlProfile, code, diagnose, render, sqlstate};
pub use mysql_type::*;
pub use trixdb_core::sqltext::OriginMap;

/// MySQL dialect semantics value.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::MySql,
    null_ordering_ascending: NullPlacement::First,
    null_ordering_descending: NullPlacement::Last,
    concat: ConcatMode::PropagateNull,
    unique_nulls: UniqueNulls::ExemptAnyNull,
    empty_string_as_null: false,
};

/// Parsed MySQL statement retaining original SQL text, AST, and origin spans (G14.A/C).
#[derive(Debug, Clone)]
pub struct ParsedMySql {
    pub source: Arc<str>,
    pub ast: Arc<sqlparser::ast::Statement>,
    pub spans: OriginMap,
}

/// Parse one MySQL SQL statement directly via `sqlparser::ast` without
/// cross-dialect rewriting (CONTRACT, G14.C).
pub fn parse_mysql_statement(sql: &str) -> Result<ParsedMySql, DbError> {
    let dialect = MySqlDialect {};
    let mut stmts = Parser::parse_sql(&dialect, sql)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    if stmts.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected a single MySQL SQL statement, got {}",
            stmts.len()
        )));
    }
    let mut spans = OriginMap::default();
    spans.record(0, 0, sql.len(), sql.len())?;
    Ok(ParsedMySql {
        source: Arc::from(sql),
        ast: Arc::new(stmts.remove(0)),
        spans,
    })
}

/// MySQL `INFORMATION_SCHEMA` virtual relation metadata provider (G14.D).
pub fn mysql_virtual_relation_names() -> &'static [&'static str] {
    relations::mysql_virtual_relation_names()
}
