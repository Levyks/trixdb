//! Guarded-transaction SQL classification (G18.C).
//!
//! Prevents `Transaction` guards from allowing raw `COMMIT`, `ROLLBACK`,
//! `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`, `ALTER SESSION`, `USE`,
//! or implicit-commit DDL to silently end or mutate the guarded scope.

use trixdb_core::{DbError, Dialect};

/// How a SQL statement interacts with an active transaction guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardSqlClass {
    /// `COMMIT`, `ROLLBACK`, `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`.
    TxControl,
    /// DDL that performs an implicit pre-commit / post-commit (`CREATE`, `ALTER`, `DROP`, `TRUNCATE`).
    ImplicitCommitDdl,
    /// Session-wide state mutation (`ALTER SESSION`, `USE`, `SET AUTOCOMMIT`).
    SessionState,
    /// Ordinary query or DML permitted inside a guarded transaction scope.
    Ordinary,
}

/// Classify a SQL statement before executing it inside a guarded transaction (G18.C).
pub fn classify_for_guard(sql: &str, dialect: Dialect) -> Result<GuardSqlClass, DbError> {
    let modes = trixdb_core::SqlModes::DEFAULT;
    if dialect == Dialect::MySql {
        let text = trixdb_core::sqltext::skip_leading_comments(sql);
        if crate::dialect::mysql::transaction::parse(text)?.is_some() {
            return Ok(GuardSqlClass::TxControl);
        }
        // What a called procedure commits is refused while it runs.
        if crate::stored::client_statement(text, modes)?.is_some() {
            return Ok(GuardSqlClass::Ordinary);
        }
    }
    let parsed = crate::parser::parse_statement(
        sql,
        trixdb_core::Language {
            dialect,
            release: trixdb_core::Release::default(),
            modes,
        },
    )?;
    if parsed.is_tx_control() {
        return Ok(GuardSqlClass::TxControl);
    }
    if parsed.is_session_state() {
        return Ok(GuardSqlClass::SessionState);
    }
    if parsed.account.is_some() || (parsed.is_ddl() && !parsed.is_temporary_ddl()) {
        return Ok(GuardSqlClass::ImplicitCommitDdl);
    }
    Ok(GuardSqlClass::Ordinary)
}

/// Enforce that `sql` is permitted inside a guarded transaction scope.
pub fn enforce_guard_sql(sql: &str, dialect: Dialect) -> Result<(), DbError> {
    match classify_for_guard(sql, dialect)? {
        GuardSqlClass::Ordinary => Ok(()),
        GuardSqlClass::TxControl => Err(DbError::Unsupported(
            "transaction-control SQL is forbidden inside a Transaction guard; use commit(), rollback(), or savepoint()".into(),
        )),
        GuardSqlClass::ImplicitCommitDdl => Err(DbError::Unsupported(
            "implicit-commit DDL is forbidden inside a Transaction guard; commit or drop the guard before running DDL".into(),
        )),
        GuardSqlClass::SessionState => Err(DbError::Unsupported(
            "session-state SQL is forbidden inside a Transaction guard".into(),
        )),
    }
}
