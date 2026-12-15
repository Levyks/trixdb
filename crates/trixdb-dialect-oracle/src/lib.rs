//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod diagnostic;
pub mod naming;
pub mod raise;
pub mod relations;

use std::sync::Arc;

use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use trixdb_core::{DbError, Dialect};
use trixdb_ir::dialect::{ConcatMode, DialectSemantics, UniqueNulls};
use trixdb_ir::NullPlacement;

pub use diagnostic::{OracleProfile, code, diagnose, render, sqlerrm};
pub use trixdb_core::sqltext::OriginMap;

/// Oracle dialect semantics value.
pub const SEMANTICS: DialectSemantics = DialectSemantics {
    dialect: Dialect::Oracle,
    null_ordering_ascending: NullPlacement::Last,
    null_ordering_descending: NullPlacement::First,
    concat: ConcatMode::EmptyIfOneNull,
    unique_nulls: UniqueNulls::ExemptAllNull,
    empty_string_as_null: true,
};

/// Parsed Oracle statement retaining original SQL text, AST, and origin spans (G14.A/C).
#[derive(Debug, Clone)]
pub struct ParsedOracle {
    pub source: Arc<str>,
    pub ast: Arc<sqlparser::ast::Statement>,
    pub spans: OriginMap,
}

/// Parse one Oracle SQL statement directly via `sqlparser::ast` without
/// cross-dialect rewriting (CONTRACT, G14.C).
pub fn parse_oracle_statement(sql: &str) -> Result<ParsedOracle, DbError> {
    let dialect = OracleDialect {};
    let mut stmts = Parser::parse_sql(&dialect, sql)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    if stmts.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected a single Oracle SQL statement, got {}",
            stmts.len()
        )));
    }
    let mut spans = OriginMap::default();
    spans.record(0, 0, sql.len(), sql.len())?;
    Ok(ParsedOracle {
        source: Arc::from(sql),
        ast: Arc::new(stmts.remove(0)),
        spans,
    })
}

/// Oracle virtual dictionary relation metadata provider (G14.D).
pub fn oracle_virtual_relation_names() -> &'static [&'static str] {
    relations::oracle_virtual_relation_names()
}
