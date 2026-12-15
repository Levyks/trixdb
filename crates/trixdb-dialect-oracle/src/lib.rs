//! Oracle SQL frontend: semantics, independent ORA diagnostic rendering,
//! parser with source-span fidelity, and virtual dictionary metadata (G09, G14, T6/T13).

pub mod diagnostic;
pub mod raise;

use std::sync::Arc;

use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use trixdb_core::{DbError, Dialect, Span};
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

/// Source-span origin mapping for syntax extensions (G14.C).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginMap {
    pub spans: Vec<(usize, Span)>,
}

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
    spans.spans.push((0, Span { start: 0, end: sql.len() }));
    Ok(ParsedOracle {
        source: Arc::from(sql),
        ast: Arc::new(stmts.remove(0)),
        spans,
    })
}

/// Oracle virtual dictionary relation metadata provider (G14.D).
pub fn oracle_virtual_relation_names() -> &'static [&'static str] {
    &[
        "DUAL",
        "USER_TABLES",
        "ALL_TABLES",
        "DBA_TABLES",
        "USER_TAB_COLUMNS",
        "ALL_TAB_COLUMNS",
        "USER_VIEWS",
        "ALL_VIEWS",
        "USER_INDEXES",
        "USER_IND_COLUMNS",
        "USER_CONSTRAINTS",
        "USER_CONS_COLUMNS",
        "USER_SEQUENCES",
        "USER_TRIGGERS",
        "USER_OBJECTS",
        "USER_SOURCE",
        "USER_USERS",
        "ALL_USERS",
        "DBA_USERS",
        "NLS_SESSION_PARAMETERS",
        "V$VERSION",
    ]
}
