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
//!
//! The same frame decides where names resolve. While a `Definer(owner)` frame
//! runs, unqualified table, sequence and routine names, sibling package
//! members and `CURRENT_SCHEMA` resolve in the owner's schema; an `AUTHID
//! CURRENT_USER` unit and an anonymous block keep the caller's. That schema is
//! derived from the frame in exactly one place, [`EffectiveRights::scoped_config`],
//! so a host that runs nested SQL cannot run it with the rights of one schema
//! and the names of another.

use std::borrow::Cow;
use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::DbError;

use crate::catalog::CatalogState;
use crate::config::CreationContext;
use crate::effects::Effects;
use crate::parser::ParsedStatement;
use crate::security::{Access, PrincipalKind, Subject};
use crate::SessionConfig;

/// Why these rights apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsBasis {
    /// The session's own user (or the embedded owner).
    Caller,
    /// The schema that owns the running unit.
    Definer(String),
}

/// The user whose grants a statement is checked against: the name together
/// with the stable principal id, so a user dropped and created again under the
/// same name is a different subject. The session's own user carries the id the
/// session was opened for; the owner of a stored unit carries the owner's id on
/// the statement's catalog cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RightsSubject {
    pub(crate) name: String,
    pub(crate) id: Option<u64>,
}

impl RightsSubject {
    pub(crate) fn new(name: impl Into<String>, id: Option<u64>) -> Self {
        Self { name: name.into(), id }
    }

    /// The borrowed form privilege checks take.
    pub(crate) fn as_subject(&self) -> Subject<'_> {
        Subject { name: &self.name, id: self.id }
    }
}

/// Whose privileges the next nested statement is checked against, and the
/// session restrictions it inherits. A plain value: it holds no catalog and no
/// borrow, so a later version can store it with a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRights {
    /// The user whose grants are checked; `None` is the trusted embedded
    /// owner, which is not checked.
    pub(crate) principal: Option<RightsSubject>,
    pub(crate) basis: RightsBasis,
    /// The session is read-only.
    pub(crate) read_only: bool,
    /// The open transaction is `READ ONLY`.
    pub(crate) txn_read_only: bool,
}

impl EffectiveRights {
    /// The rights of the session's own user.
    pub(crate) fn caller(principal: Option<RightsSubject>, read_only: bool, txn_read_only: bool) -> Self {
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
            .map(|owner_principal| RightsSubject::new(owner, Some(owner_principal.id)));
        Self {
            principal,
            basis: RightsBasis::Definer(owner.to_string()),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
        }
    }

    /// The schema unqualified names resolve in while these rights run: the
    /// owner's for a definer frame, `None` (the caller's current schema) for
    /// everything else.
    pub(crate) fn frame_schema(&self) -> Option<&str> {
        match &self.basis {
            RightsBasis::Definer(owner) => Some(owner),
            RightsBasis::Caller => None,
        }
    }

    /// `config` as the frame these rights describe sees it: the same session
    /// with the frame's schema as the current schema. `USER` and the other
    /// session identity fields are not touched. This is the one place the
    /// frame decides name resolution.
    pub(crate) fn scoped_config<'a>(&self, config: &'a SessionConfig) -> Cow<'a, SessionConfig> {
        match self.frame_schema() {
            Some(schema) if schema != config.schema => {
                let mut scoped = config.clone();
                scoped.schema = schema.to_string();
                Cow::Owned(scoped)
            }
            _ => Cow::Borrowed(config),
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
        let Some(who) = &self.principal else {
            return Ok(());
        };
        let access = Access::of_subject(security, who.as_subject())
            .ok_or_else(|| no_longer_exists(&who.name))?;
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
        let Some(who) = &self.principal else {
            return Ok(());
        };
        let who = who.as_subject();
        if parsed.account.is_some() {
            // Which account change the user may make is decided by the account
            // module under the same exclusive schema admission; here only the
            // principal must still exist.
            return Access::of_subject(security, who)
                .map(|_| ())
                .ok_or_else(|| no_longer_exists(who.name));
        }
        // Names resolve in the frame's schema, as they do when it runs.
        let config = self.scoped_config(config);
        let config: &SessionConfig = &config;
        let context = CreationContext::capture(config);
        match &parsed.extension {
            Some(extension) => crate::security::authorize_extension(
                security,
                who,
                extension,
                &parsed.original_sql,
                &context,
            )?,
            None => crate::security::authorize(security, who, &parsed.statement, &context)?,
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
    /// The unrestricted embedded owner over `catalog`. Only for a context that
    /// truly is the embedded owner's (the public embedded `delete`, a test
    /// harness without sessions); a statement of a session passes its own
    /// rights, never this.
    pub fn trusted(catalog: Arc<CatalogState>) -> Arc<Self> {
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

/// The rights of the units running now, innermost last: the statement's own
/// first, then the owner of each stored unit called from it. Hosts without a
/// session (a trigger body, a function called from a query) keep their stack
/// here, so the schema they resolve names in always follows the frame.
pub(crate) struct Frames {
    stack: Vec<Arc<RightsContext>>,
}

impl Frames {
    pub(crate) fn new(first: Arc<RightsContext>) -> Self {
        Self { stack: vec![first] }
    }

    pub(crate) fn current(&self) -> &Arc<RightsContext> {
        self.stack.last().expect("a frame is always present")
    }

    /// Enter `unit`: `EXECUTE` is checked against the current frame, then the
    /// unit's own frame is pushed.
    pub(crate) fn enter(&mut self, unit: &crate::plsql::UnitIdentity) -> Result<(), DbError> {
        let next = self.current().enter(unit)?;
        self.stack.push(next);
        Ok(())
    }

    /// Leave the innermost unit. The statement's own frame stays.
    pub(crate) fn leave(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    /// The schema names resolve in now.
    pub(crate) fn schema<'a>(&'a self, session_schema: &'a str) -> &'a str {
        self.current().rights.frame_schema().unwrap_or(session_schema)
    }

    /// The session configuration as the current frame sees it.
    pub(crate) fn config<'a>(&self, session: &'a SessionConfig) -> Cow<'a, SessionConfig> {
        self.current().rights.scoped_config(session)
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
