//! The rights nested execution runs with (G03).
//!
//! A statement the client sends runs with the client's rights. Code that runs
//! inside it does not necessarily: a stored procedure, function, package
//! member or trigger runs with the rights of the schema that owns it
//! (definer rights; triggers always), unless the unit says `AUTHID
//! CURRENT_USER`. One [`EffectiveRights`] value names whose privileges apply
//! to the next nested statement, and a [`RightsContext`] pairs it with the one
//! security view (current users, roles and grants over the statement's
//! objects) every nested check of the same statement reads, so a revoke is
//! seen consistently and never half way through a statement.
//!
//! What a nested frame can never do is shed a restriction of the session it
//! runs in: `read_only` and `txn_read_only` are copied into every derived
//! value and nothing here clears them. `USER` and `SESSION_USER` are not part
//! of this value; they stay the caller.
//!
//! A schema without a principal record is the trusted embedded owner: its code
//! runs unrestricted, as it did before rights existed.

use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::DbError;

use crate::catalog::CatalogState;
use crate::config::CreationContext;
use crate::effects::Effects;
use crate::parser::ParsedStatement;
use crate::security::{Access, PrincipalKind};
use crate::SessionConfig;

/// Why these rights apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsBasis {
    /// The session's own user (or the embedded owner).
    Caller,
    /// The schema that owns the running unit.
    Definer(String),
}

/// Whose privileges the next nested statement is checked against, and the
/// session restrictions it inherits. A plain value: it holds no catalog and no
/// borrow, so a later version can store it with a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRights {
    /// The user whose grants are checked; `None` is the trusted embedded
    /// owner, which is not checked.
    pub(crate) principal: Option<String>,
    pub(crate) basis: RightsBasis,
    /// The session is read-only.
    pub(crate) read_only: bool,
    /// The open transaction is `READ ONLY`.
    pub(crate) txn_read_only: bool,
}

impl EffectiveRights {
    /// The rights of the session's own user.
    pub(crate) fn caller(principal: Option<String>, read_only: bool, txn_read_only: bool) -> Self {
        Self {
            principal,
            basis: RightsBasis::Caller,
            read_only,
            txn_read_only,
        }
    }

    /// The rights of code owned by `owner`, inside the frame these rights
    /// describe. The restrictions carry over unchanged.
    pub(crate) fn definer(&self, owner: &str, security: &CatalogState) -> Self {
        let principal = security
            .principal(owner)
            .filter(|principal| principal.kind == PrincipalKind::User)
            .map(|_| owner.to_string());
        Self {
            principal,
            basis: RightsBasis::Definer(owner.to_string()),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
        }
    }

    /// Whether privileges are checked at all.
    #[inline]
    pub(crate) fn is_restricted(&self) -> bool {
        self.principal.is_some()
    }

    /// The same rights with the restrictions of the session as they are now.
    pub(crate) fn with_restrictions(mut self, read_only: bool, txn_read_only: bool) -> Self {
        self.read_only = read_only;
        self.txn_read_only = txn_read_only;
        self
    }

    /// Refuse a statement with `effects` the inherited restrictions forbid.
    pub(crate) fn check_restrictions(&self, effects: Effects) -> Result<(), DbError> {
        if self.read_only && effects.refused_by_read_only_session() {
            return Err(read_only_session_error());
        }
        if self.txn_read_only && effects.refused_by_read_only_transaction() {
            return Err(read_only_transaction_error());
        }
        Ok(())
    }

    /// Refuse unless these rights may run the program unit `owner.unit`.
    pub(crate) fn check_execute(
        &self,
        security: &CatalogState,
        owner: &str,
        unit: &str,
    ) -> Result<(), DbError> {
        let Some(user) = &self.principal else {
            return Ok(());
        };
        let access = Access::of(security, user).ok_or_else(|| no_longer_exists(user))?;
        if access.may_execute(owner, unit) {
            Ok(())
        } else {
            Err(DbError::InsufficientPrivileges(format!(
                "EXECUTE on {owner}.{unit}"
            )))
        }
    }

    /// Refuse a statement these rights may not run: its privileges on every
    /// object it names, and `EXECUTE` on every stored function it calls.
    pub(crate) fn check_statement(
        &self,
        security: &CatalogState,
        parsed: &ParsedStatement,
        config: &SessionConfig,
    ) -> Result<(), DbError> {
        let Some(user) = &self.principal else {
            return Ok(());
        };
        if parsed.account.is_some() {
            // Which account change the user may make is decided by the account
            // module under the same exclusive schema admission; here only the
            // principal must still exist.
            return Access::of(security, user)
                .map(|_| ())
                .ok_or_else(|| no_longer_exists(user));
        }
        let context = CreationContext::capture(config);
        match &parsed.extension {
            Some(extension) => crate::security::authorize_extension(
                security,
                user,
                extension,
                &parsed.original_sql,
                &context,
            )?,
            None => crate::security::authorize(security, user, &parsed.statement, &context)?,
        }
        for (owner, unit) in crate::routine::called_units(
            &parsed.statement,
            security,
            context.dialect,
            &context.schema,
            config.routine_package.as_deref(),
        ) {
            self.check_execute(security, &owner, &unit)?;
        }
        Ok(())
    }
}

/// [`EffectiveRights`] with the security view they are checked on.
#[derive(Debug)]
pub struct RightsContext {
    pub(crate) rights: EffectiveRights,
    /// The objects of the statement's catalog cut with the users, roles and
    /// grants current when the statement was authorized.
    pub(crate) security: Arc<CatalogState>,
}

impl RightsContext {
    /// The unrestricted owner over `catalog`: what an execution context with
    /// no session behind it (a describe probe, a stored expression) runs with.
    pub(crate) fn trusted(catalog: Arc<CatalogState>) -> Arc<Self> {
        Arc::new(Self {
            rights: EffectiveRights::caller(None, false, false),
            security: catalog,
        })
    }

    /// The context of code owned by `owner` run from this one.
    pub(crate) fn definer(&self, owner: &str) -> Arc<Self> {
        Arc::new(Self {
            rights: self.rights.definer(owner, &self.security),
            security: Arc::clone(&self.security),
        })
    }

    /// The context a unit enters: the owner's, or the caller's under
    /// `AUTHID CURRENT_USER`, after `EXECUTE` was checked against the caller.
    pub(crate) fn enter(
        self: &Arc<Self>,
        unit: &crate::plsql::UnitIdentity,
    ) -> Result<Arc<Self>, DbError> {
        self.rights
            .check_execute(&self.security, &unit.owner, &unit.name)?;
        Ok(if unit.invoker_rights {
            Arc::clone(self)
        } else {
            self.definer(&unit.owner)
        })
    }
}

/// Refuse a statement that cannot run inside a trigger: transaction control
/// and everything that commits. Nothing has run when this answers.
///
/// Vendor evidence: Oracle reports ORA-04092 for `COMMIT` and `ROLLBACK` in a
/// trigger and for the implicit commit of DDL. No live reference run has
/// confirmed the wording for `SAVEPOINT`, `SET TRANSACTION` or DDL here; the
/// refusal itself (before any effect) is the part this engine guarantees.
pub(crate) fn refuse_in_trigger(parsed: &ParsedStatement) -> Result<(), DbError> {
    let what = match &parsed.statement {
        _ if parsed.account.is_some() => Some("COMMIT"),
        Statement::Commit { .. } => Some("COMMIT"),
        Statement::Rollback { .. } => Some("ROLLBACK"),
        Statement::Savepoint { .. } | Statement::ReleaseSavepoint { .. } => Some("SET SAVEPOINT"),
        Statement::StartTransaction { .. } | Statement::Set(_) => Some("SET TRANSACTION"),
        _ if parsed.is_ddl()
            || matches!(
                parsed.statement,
                Statement::CreateDatabase { .. } | Statement::CreateSchema { .. }
            ) =>
        {
            Some("COMMIT")
        }
        _ => None,
    };
    match what {
        Some(what) => Err(DbError::Oracle {
            code: 4092,
            message: format!("cannot {what} in a trigger"),
        }),
        None => Ok(()),
    }
}

pub(crate) fn no_longer_exists(user: &str) -> DbError {
    DbError::InsufficientPrivileges(format!("user {user} no longer exists"))
}

pub(crate) fn read_only_session_error() -> DbError {
    DbError::InsufficientPrivileges("connection is read-only".into())
}

pub(crate) fn read_only_transaction_error() -> DbError {
    DbError::Oracle {
        code: 1456,
        message: "may not perform insert/delete/update operation inside a READ ONLY transaction"
            .into(),
    }
}

pub(crate) fn statistics_denied(schema: &str, name: &str) -> DbError {
    DbError::Oracle {
        code: 20000,
        message: format!(
            "Unable to analyze TABLE \"{schema}\".\"{name}\", insufficient privileges or does not exist"
        ),
    }
}
