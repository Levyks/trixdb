//! Oracle SQL frontend: independent ORA diagnostic rendering, profile,
//! AST parsing with source fidelity, and binding into `trixdb-ir` (G09, G14).

use std::sync::Arc;

use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use trixdb_core::diagnostic::{
    Condition, Diagnostic, Fault, LockReason, Phase, SqlState, Vendor, Violation,
};
use trixdb_core::domain::{CollationId, Domain, Pad};
use trixdb_core::{DataType, Value};
use trixdb_ir::{BoundStatement, ColumnDesc, RelNode, TypedExpr};

/// Oracle frontend version/behavior profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OracleProfile {
    pub release: String,
    pub empty_string_is_null: bool,
    pub nls_date_format: String,
}

impl Default for OracleProfile {
    fn default() -> Self {
        Self {
            release: "19.0.0.0.0".into(),
            empty_string_is_null: true,
            nls_date_format: "DD-MON-RR".into(),
        }
    }
}

/// Parsed Oracle statement preserving original SQL text and AST.
#[derive(Debug, Clone)]
pub struct ParsedOracle {
    pub source: Arc<str>,
    pub ast: Arc<sqlparser::ast::Statement>,
}

/// Parse Oracle SQL directly via `sqlparser::ast` without cross-dialect rewriting.
pub fn parse_oracle(sql: &str) -> Result<ParsedOracle, Fault> {
    let dialect = OracleDialect {};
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
                detail: format!("expected single Oracle statement, got {}", stmts.len()),
            },
            Phase::Parse,
        ));
    }
    Ok(ParsedOracle {
        source: Arc::from(sql),
        ast: Arc::new(stmts.remove(0)),
    })
}

/// Render a semantic [`Fault`] into an Oracle [`Diagnostic`] (G09).
/// Never reverse-maps MySQL error codes.
pub fn render_diagnostic(fault: &Fault) -> Diagnostic {
    let (code, state, text) = match &fault.condition {
        Condition::Constraint {
            kind: Violation::Unique | Violation::PrimaryKey,
            object_name,
            ..
        } => (
            1,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "ORA-00001: unique constraint ({}) violated",
                object_name.as_deref().unwrap_or("UNKNOWN")
            ),
        ),
        Condition::Constraint {
            kind: Violation::NotNull,
            object_name,
            column_name,
            ..
        } => (
            1400,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "ORA-01400: cannot insert NULL into ({}.{})",
                object_name.as_deref().unwrap_or("UNKNOWN"),
                column_name.as_deref().unwrap_or("UNKNOWN")
            ),
        ),
        Condition::Constraint {
            kind: Violation::Check,
            object_name,
            ..
        } => (
            2290,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "ORA-02290: check constraint ({}) violated",
                object_name.as_deref().unwrap_or("UNKNOWN")
            ),
        ),
        Condition::Constraint {
            kind: Violation::ForeignKeyMissingParent,
            object_name,
            ..
        } => (
            2291,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "ORA-02291: integrity constraint ({}) violated - parent key not found",
                object_name.as_deref().unwrap_or("UNKNOWN")
            ),
        ),
        Condition::Constraint {
            kind: Violation::ForeignKeyReferencedParent,
            object_name,
            ..
        } => (
            2292,
            Some(SqlState::from_bytes(*b"23000")),
            format!(
                "ORA-02292: integrity constraint ({}) violated - child record found",
                object_name.as_deref().unwrap_or("UNKNOWN")
            ),
        ),
        Condition::Length {
            actual,
            limit,
            column,
            ..
        } => (
            12899,
            Some(SqlState::from_bytes(*b"22001")),
            format!(
                "ORA-12899: value too large for column {} (actual: {}, maximum: {})",
                column.as_deref().unwrap_or("UNKNOWN"),
                actual,
                limit
            ),
        ),
        Condition::Range { detail, .. } | Condition::NumericOverflow { detail } => (
            1438,
            Some(SqlState::from_bytes(*b"22003")),
            format!("ORA-01438: value larger than specified precision allowed: {detail}"),
        ),
        Condition::DivisionByZero => (
            1476,
            Some(SqlState::from_bytes(*b"22012")),
            "ORA-01476: divisor is equal to zero".into(),
        ),
        Condition::InvalidConversion { detail, .. } => (
            1722,
            Some(SqlState::from_bytes(*b"22018")),
            format!("ORA-01722: invalid number ({detail})"),
        ),
        Condition::ObjectNotFound { name, .. } => (
            942,
            Some(SqlState::from_bytes(*b"42000")),
            format!("ORA-00942: table or view does not exist: {name}"),
        ),
        Condition::ObjectAlreadyExists { name, .. } => (
            955,
            Some(SqlState::from_bytes(*b"42000")),
            format!("ORA-00955: name is already used by an existing object: {name}"),
        ),
        Condition::InsufficientPrivileges { action } => (
            1031,
            Some(SqlState::from_bytes(*b"42000")),
            format!("ORA-01031: insufficient privileges ({action})"),
        ),
        Condition::ReadOnlySession => (
            1031,
            Some(SqlState::from_bytes(*b"42000")),
            "ORA-01031: insufficient privileges (connection is read-only)".into(),
        ),
        Condition::ReadOnlyTransaction => (
            1456,
            Some(SqlState::from_bytes(*b"25006")),
            "ORA-01456: may not perform insert/delete/update operation inside a READ ONLY transaction".into(),
        ),
        Condition::LockConflict(LockReason::Nowait) => (
            54,
            Some(SqlState::from_bytes(*b"61000")),
            "ORA-00054: resource busy and acquire with NOWAIT specified or timeout expired".into(),
        ),
        Condition::LockConflict(LockReason::Timeout) => (
            30006,
            Some(SqlState::from_bytes(*b"61000")),
            "ORA-30006: resource busy; acquire with WAIT timeout expired".into(),
        ),
        Condition::LockConflict(LockReason::Deadlock) => (
            60,
            Some(SqlState::from_bytes(*b"61000")),
            "ORA-00060: deadlock detected while waiting for resource".into(),
        ),
        Condition::Cancelled => (
            1013,
            Some(SqlState::from_bytes(*b"72000")),
            "ORA-01013: user requested cancel of current operation".into(),
        ),
        Condition::Syntax { detail } => (
            900,
            Some(SqlState::from_bytes(*b"42000")),
            format!("ORA-00900: invalid SQL statement: {detail}"),
        ),
        other => (
            600,
            Some(SqlState::from_bytes(*b"HY000")),
            format!("ORA-00600: internal error: {other:?}"),
        ),
    };
    Diagnostic {
        vendor: Vendor::Oracle,
        code,
        state,
        text,
    }
}

/// Bind a literal expression under Oracle rules (empty string -> NULL when enabled).
pub fn bind_oracle_string_literal(s: &str, profile: &OracleProfile) -> TypedExpr {
    if profile.empty_string_is_null && s.is_empty() {
        TypedExpr::Literal(Value::Null)
    } else {
        TypedExpr::Literal(Value::String(s.to_string()))
    }
}

/// Minimal Oracle DUAL query binder into `trixdb-ir::BoundStatement`.
pub fn bind_dual_constant(name: &str, expr: TypedExpr) -> BoundStatement {
    let col = ColumnDesc {
        name: name.to_uppercase(),
        data_type: DataType::Varchar,
        domain: Domain::Text {
            limit: None,
            unit: trixdb_core::diagnostic::LengthUnit::Chars,
            padding: Pad::None,
            collation: CollationId::Binary,
        },
        nullable: true,
    };
    BoundStatement::Query {
        root: RelNode::Values {
            rows: vec![vec![expr]],
            schema: vec![col.clone()],
        },
        output: vec![col],
    }
}
