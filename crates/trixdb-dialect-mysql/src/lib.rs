//! MySQL SQL frontend: independent MySQL error/SQLSTATE rendering, profile,
//! AST parsing with source fidelity, and binding into `trixdb-ir` (G09, G14).

use std::sync::Arc;

use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::diagnostic::{
    Condition, Diagnostic, Fault, LockReason, Phase, SqlState, Vendor, Violation,
};
use trixdb_core::Value;
use trixdb_ir::TypedExpr;

/// MySQL frontend version/behavior profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MySqlProfile {
    pub version: String,
    pub strict_trans_tables: bool,
    pub ansi_quotes: bool,
}

impl Default for MySqlProfile {
    fn default() -> Self {
        Self {
            version: "8.4.0".into(),
            strict_trans_tables: true,
            ansi_quotes: false,
        }
    }
}

/// Parsed MySQL statement preserving original SQL text and AST.
#[derive(Debug, Clone)]
pub struct ParsedMySql {
    pub source: Arc<str>,
    pub ast: Arc<sqlparser::ast::Statement>,
}

/// Parse MySQL SQL directly via `sqlparser::ast` without cross-dialect rewriting.
pub fn parse_mysql(sql: &str) -> Result<ParsedMySql, Fault> {
    let dialect = MySqlDialect {};
    let mut stmts = Parser::parse_sql(&dialect, sql).map_err(|e| {
        Fault::new(
            Condition::Syntax {
                detail: e.to_string(),
            },
            Phase::Parse,
        )
    })?;
    if stmts.len() != 1 {
        return Err(Fault::new(
            Condition::Syntax {
                detail: format!("expected single MySQL statement, got {}", stmts.len()),
            },
            Phase::Parse,
        ));
    }
    Ok(ParsedMySql {
        source: Arc::from(sql),
        ast: Arc::new(stmts.remove(0)),
    })
}

/// Render a semantic [`Fault`] into a MySQL [`Diagnostic`] (G09).
/// Never reverse-maps Oracle ORA codes.
pub fn render_diagnostic(fault: &Fault) -> Diagnostic {
    let (code, state, text) = match &fault.condition {
        Condition::Constraint {
            kind: Violation::Unique | Violation::PrimaryKey,
            object_name,
            ..
        } => (
            1062,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "Duplicate entry for key '{}'",
                object_name.as_deref().unwrap_or("PRIMARY")
            ),
        ),
        Condition::Constraint {
            kind: Violation::NotNull,
            column_name,
            ..
        } => (
            1048,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "Column '{}' cannot be null",
                column_name.as_deref().unwrap_or("unknown")
            ),
        ),
        Condition::Constraint {
            kind: Violation::Check,
            object_name,
            ..
        } => (
            3819,
            Some(SqlState::from_bytes(*b"HY000")),
            format!(
                "Check constraint '{}' is violated.",
                object_name.as_deref().unwrap_or("unknown")
            ),
        ),
        Condition::Constraint {
            kind: Violation::ForeignKeyMissingParent,
            object_name,
            ..
        } => (
            1452,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "Cannot add or update a child row: a foreign key constraint fails ({})",
                object_name.as_deref().unwrap_or("unknown")
            ),
        ),
        Condition::Constraint {
            kind: Violation::ForeignKeyReferencedParent,
            object_name,
            ..
        } => (
            1451,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "Cannot delete or update a parent row: a foreign key constraint fails ({})",
                object_name.as_deref().unwrap_or("unknown")
            ),
        ),
        Condition::Length { column, .. } => (
            1406,
            Some(SqlState::from_bytes(*b"22001")),
            format!(
                "Data too long for column '{}'",
                column.as_deref().unwrap_or("unknown")
            ),
        ),
        Condition::Range { detail, .. } | Condition::NumericOverflow { detail } => (
            1264,
            Some(SqlState::from_bytes(*b"22003")),
            format!("Out of range value: {detail}"),
        ),
        Condition::DivisionByZero => (
            1365,
            Some(SqlState::from_bytes(*b"22012")),
            "Division by 0".into(),
        ),
        Condition::InvalidConversion { detail, .. } => (
            1292,
            Some(SqlState::from_bytes(*b"22007")),
            format!("Truncated incorrect value: {detail}"),
        ),
        Condition::ObjectNotFound { name, .. } => (
            1146,
            Some(SqlState::from_bytes(*b"42S02")),
            format!("Table '{name}' doesn't exist"),
        ),
        Condition::ObjectAlreadyExists { name, .. } => (
            1050,
            Some(SqlState::from_bytes(*b"42S01")),
            format!("Table '{name}' already exists"),
        ),
        Condition::InsufficientPrivileges { action } => (
            1142,
            Some(SqlState::from_bytes(*b"42000")),
            format!("Access denied for operation: {action}"),
        ),
        Condition::ReadOnlySession => (
            1290,
            Some(SqlState::from_bytes(*b"HY000")),
            "The server is running with the --read-only option so it cannot execute this statement".into(),
        ),
        Condition::ReadOnlyTransaction => (
            1792,
            Some(SqlState::from_bytes(*b"25006")),
            "Cannot execute statement in a READ ONLY transaction.".into(),
        ),
        Condition::LockConflict(LockReason::Nowait) => (
            3572,
            Some(SqlState::from_bytes(*b"HY000")),
            "Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set.".into(),
        ),
        Condition::LockConflict(LockReason::Timeout) => (
            1205,
            Some(SqlState::from_bytes(*b"HY000")),
            "Lock wait timeout exceeded; try restarting transaction".into(),
        ),
        Condition::LockConflict(LockReason::Deadlock) => (
            1213,
            Some(SqlState::from_bytes(*b"40001")),
            "Deadlock found when trying to get lock; try restarting transaction".into(),
        ),
        Condition::Cancelled => (
            1317,
            Some(SqlState::from_bytes(*b"70100")),
            "Query execution was interrupted".into(),
        ),
        Condition::Syntax { detail } => (
            1064,
            Some(SqlState::from_bytes(*b"42000")),
            format!("You have an error in your SQL syntax: {detail}"),
        ),
        other => (
            1105,
            Some(SqlState::from_bytes(*b"HY000")),
            format!("Unknown error: {other:?}"),
        ),
    };
    Diagnostic {
        vendor: Vendor::MySql,
        code,
        state,
        text,
    }
}

/// Bind a literal string under MySQL rules (empty string stays `""`, never NULL).
pub fn bind_mysql_string_literal(s: &str) -> TypedExpr {
    TypedExpr::Literal(Value::String(s.to_string()))
}
