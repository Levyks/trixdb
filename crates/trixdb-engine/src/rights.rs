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
//! A stored unit's frame also carries the language its text was created in,
//! independent of the rights basis and of the calling session's dialect.
//!
//! The same frame decides where names resolve. While a `Definer(owner)` frame
//! runs, unqualified table, sequence and routine names, sibling package
//! members and `CURRENT_SCHEMA` resolve in the owner's schema; an `AUTHID
//! CURRENT_USER` unit and an anonymous block keep the caller's. That schema is
//! derived from the frame in exactly one place, `EffectiveRights::scoped_config`,
//! so a host that runs nested SQL cannot run it with the rights of one schema
//! and the names of another.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use sqlparser::ast::Statement;
use trixdb_core::{DbError, Dialect};

use crate::LanguageState;
use crate::catalog::CatalogState;
use crate::config::CreationContext;
use crate::parser::ParsedStatement;
use crate::security::{Access, Subject};
use trixdb_frontend_support::classify::Effects;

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
        Self {
            name: name.into(),
            id,
        }
    }

    /// The borrowed form privilege checks take.
    pub(crate) fn as_subject(&self) -> Subject<'_> {
        Subject {
            name: &self.name,
            id: self.id,
        }
    }
}

/// Units nested inside one another, and of those the ones reached through SQL
/// (each of which binds and runs a statement). The interpreter bounds direct
/// calls at the first; a recursion through SQL starts a new interpreter at
/// every level, so only the frame can bound it.
const MAX_UNIT_NESTING: u32 = 64;
const MAX_SQL_NESTING: u32 = 16;

/// The session fields a stored unit's frame decides: how its text parses and
/// where its names resolve. Restored on every exit; nothing else is switched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameScope {
    pub(crate) dialect: Dialect,
    pub(crate) empty_string_as_null: bool,
    pub(crate) schema: String,
}

impl NameScope {
    pub(crate) fn of(config: &LanguageState) -> Self {
        Self {
            dialect: config.dialect,
            empty_string_as_null: config.empty_string_as_null,
            schema: config.schema.clone(),
        }
    }

    pub(crate) fn apply(self, config: &mut LanguageState) {
        config.dialect = self.dialect;
        config.empty_string_as_null = self.empty_string_as_null;
        config.schema = self.schema;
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
    /// Creation language and empty-string rule of the running stored unit.
    language: Option<(Dialect, bool)>,
    /// Stored units entered to reach this frame.
    units: u32,
    /// Stored functions entered from SQL to reach this frame.
    sql_calls: u32,
}

impl EffectiveRights {
    /// The rights of the session's own user.
    pub(crate) fn caller(
        principal: Option<RightsSubject>,
        read_only: bool,
        txn_read_only: bool,
    ) -> Self {
        Self {
            principal,
            basis: RightsBasis::Caller,
            read_only,
            txn_read_only,
            language: None,
            units: 0,
            sql_calls: 0,
        }
    }

    /// The rights of code owned by `owner`, inside the frame these rights
    /// describe. The restrictions carry over unchanged. `owner_id` is the id
    /// stored with the definition, never looked up by name: zero is a schema no
    /// user owns (the embedded owner), and the id of a dropped user fails every
    /// later check.
    pub(crate) fn definer(&self, owner: &str, owner_id: u64) -> Self {
        let principal = (owner_id != 0).then(|| RightsSubject::new(owner, Some(owner_id)));
        Self {
            principal,
            basis: RightsBasis::Definer(owner.to_string()),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
            language: None,
            units: self.units,
            sql_calls: self.sql_calls,
        }
    }

    /// The same rights running text written in the language of `creation`.
    pub(crate) fn with_language(mut self, creation: &CreationContext) -> Self {
        self.language = Some((creation.dialect, creation.empty_string_as_null));
        self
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

    /// The scope the frame these rights describe gives `config`, or `None`
    /// when `config` already has it. This is the one place a frame decides
    /// how stored text parses and where its names resolve.
    pub(crate) fn scope_change(&self, config: &LanguageState) -> Option<NameScope> {
        let mut scope = NameScope::of(config);
        if let Some((dialect, empty_string_as_null)) = self.language {
            scope.dialect = dialect;
            scope.empty_string_as_null = empty_string_as_null;
        }
        if let Some(schema) = self.frame_schema() {
            scope.schema = schema.to_string();
        }
        (scope != NameScope::of(config)).then_some(scope)
    }

    /// `config` as the frame these rights describe sees it. `USER` and the
    /// other session identity fields are not touched.
    pub(crate) fn scoped_config<'a>(&self, config: &'a LanguageState) -> Cow<'a, LanguageState> {
        match self.scope_change(config) {
            Some(scope) => {
                let mut scoped = config.clone();
                scope.apply(&mut scoped);
                Cow::Owned(scoped)
            }
            None => Cow::Borrowed(config),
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
        config: &dyn crate::dialect::BindConfig,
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
        let config = self.scoped_dyn(config);
        let context = CreationContext {
            dialect: config.dialect(),
            schema: config.schema().to_string(),
            empty_string_as_null: config.empty_string_as_null(),
            settings: trixdb_catalog::BindSettings {
                date_format: config.date_format().map(str::to_string),
                timestamp_format: config.timestamp_format().map(str::to_string),
                time_zone_minutes: config.time_zone_minutes(),
                time_zone_region: config.time_zone_region().map(str::to_string),
            },
            owner_id: 0,
        };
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
        for (owner, unit) in trixdb_dialect_oracle::routine::called_units(
            &parsed.statement,
            security,
            context.dialect,
            &context.schema,
            config.routine_package(),
        ) {
            self.check_execute(security, &owner, &unit)?;
        }
        Ok(())
    }

    /// `config` scoped to this frame, as a shared binding configuration.
    pub(crate) fn scoped_dyn(
        &self,
        config: &dyn crate::dialect::BindConfig,
    ) -> Arc<dyn crate::dialect::BindConfig> {
        let (dialect, empty) = match self.language {
            Some((dialect, empty)) => (Some(dialect), Some(empty)),
            None => (None, None),
        };
        config.scoped_config(dialect, empty, self.frame_schema())
    }
}

/// [`EffectiveRights`] with the security view they are checked on.
#[derive(Debug)]
pub struct RightsContext {
    pub(crate) rights: EffectiveRights,
    /// The objects of the statement's catalog cut with the users, roles and
    /// grants current when the statement was authorized.
    pub(crate) security: Arc<CatalogState>,
    /// Where `DBMS_OUTPUT` of functions called from queries goes: the
    /// session's, shared by every context derived from its statements.
    pub(crate) output: Arc<FunctionOutput>,
}

/// `DBMS_OUTPUT` written by stored functions called from SQL, held until the
/// session next reads or merges its buffer. A function may run while a cursor
/// is fetched, after its statement returned.
#[derive(Debug, Default)]
pub struct FunctionOutput(
    Mutex<Vec<trixdb_dialect_oracle::plsql::DbmsOutputBuffer>>,
    /// The definitions the running statement's failure has left so far.
    Mutex<Vec<trixdb_core::DefinitionFrame>>,
);

impl FunctionOutput {
    pub(crate) fn note_origin(&self, frame: trixdb_core::DefinitionFrame) {
        let mut origin = self.1.lock().unwrap_or_else(|e| e.into_inner());
        if origin.len() < trixdb_core::MAX_DEFINITION_FRAMES {
            origin.push(frame);
        }
    }

    /// Forget the frames of a failure that was handled, or of an earlier
    /// statement.
    pub(crate) fn clear_origin(&self) {
        self.1.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    pub(crate) fn origin(&self) -> Vec<trixdb_core::DefinitionFrame> {
        self.1.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn deliver(&self, written: trixdb_dialect_oracle::plsql::DbmsOutputBuffer) {
        if written.is_empty() {
            return;
        }
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(written);
    }

    /// Append everything delivered to `buffer`, under its limits.
    pub(crate) fn drain_into(&self, buffer: &mut trixdb_dialect_oracle::plsql::DbmsOutputBuffer) {
        let pending = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        for written in pending {
            buffer.absorb(written);
        }
    }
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
            output: Arc::default(),
        })
    }

    /// The context of code owned by `owner` run from this one.
    pub(crate) fn definer(&self, owner: &str, owner_id: u64) -> Arc<Self> {
        Arc::new(Self {
            rights: self.rights.definer(owner, owner_id),
            security: Arc::clone(&self.security),
            output: Arc::clone(&self.output),
        })
    }

    /// Verify the owner a view was pinned to is still that principal.
    pub(crate) fn check_view_owner(&self, schema: &str, owner_id: u64) -> Result<(), DbError> {
        if owner_id != 0
            && self
                .security
                .principal(schema)
                .is_none_or(|owner| owner.id != owner_id)
        {
            return Err(no_longer_exists(schema));
        }
        Ok(())
    }

    /// The context of a trigger owned by `owner`: definer rights, in the
    /// language it was created in.
    pub(crate) fn trigger_frame(
        &self,
        owner: &str,
        owner_id: u64,
        creation: &CreationContext,
    ) -> Arc<Self> {
        Arc::new(Self {
            rights: self.rights.definer(owner, owner_id).with_language(creation),
            security: Arc::clone(&self.security),
            output: Arc::clone(&self.output),
        })
    }

    /// The context of a stored function called from SQL.
    pub(crate) fn sql_call(&self) -> Result<Arc<Self>, DbError> {
        if self.rights.sql_calls >= MAX_SQL_NESTING {
            return Err(DbError::Rule(trixdb_core::Rule::RecursionDepth(
                MAX_SQL_NESTING,
            )));
        }
        let mut rights = self.rights.clone();
        rights.sql_calls += 1;
        Ok(Arc::new(Self {
            rights,
            security: Arc::clone(&self.security),
            output: Arc::clone(&self.output),
        }))
    }

    /// The context a unit enters: `EXECUTE` is checked against the caller,
    /// then the unit runs with the owner's rights (the caller's under `AUTHID
    /// CURRENT_USER`, which also keeps the caller's name scope), in the
    /// language it was created in.
    pub(crate) fn enter(
        self: &Arc<Self>,
        unit: &trixdb_dialect_oracle::plsql::UnitIdentity,
    ) -> Result<Arc<Self>, DbError> {
        self.rights
            .check_execute(&self.security, &unit.owner, &unit.name)?;
        if self.rights.units >= MAX_UNIT_NESTING {
            return Err(DbError::Rule(trixdb_core::Rule::RecursionDepth(
                MAX_UNIT_NESTING,
            )));
        }
        let mut rights = if unit.invoker_rights() {
            self.rights.clone()
        } else {
            // A user dropped and recreated under the same name is a different
            // principal; the persisted owner id pins the definer.
            if unit.owner_id != 0
                && self
                    .security
                    .principal(&unit.owner)
                    .is_none_or(|owner| owner.id != unit.owner_id)
            {
                return Err(no_longer_exists(&unit.owner));
            }
            self.rights.definer(&unit.owner, unit.owner_id)
        }
        .with_language(&unit.creation);
        rights.units += 1;
        Ok(Arc::new(Self {
            rights,
            security: Arc::clone(&self.security),
            output: Arc::clone(&self.output),
        }))
    }
}

impl trixdb_ir::PlanRights for RightsContext {
    fn definer(&self, owner: &str, owner_id: u64) -> Arc<dyn trixdb_ir::PlanRights> {
        RightsContext::definer(self, owner, owner_id)
    }

    fn check_view_owner(&self, schema: &str, owner_id: u64) -> Result<(), DbError> {
        RightsContext::check_view_owner(self, schema, owner_id)
    }

    fn note_origin(&self, frame: trixdb_core::DefinitionFrame) {
        self.output.note_origin(frame);
    }

    fn as_any_arc(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

/// Present an engine rights context as the planner port without cloning state.
pub(crate) fn as_plan_rights(rights: Arc<RightsContext>) -> Arc<dyn trixdb_ir::PlanRights> {
    rights
}

/// The concrete rights context behind a planner port value.
pub(crate) fn concrete_plan_rights(
    rights: &Arc<dyn trixdb_ir::PlanRights>,
) -> Result<Arc<RightsContext>, DbError> {
    rights
        .clone()
        .as_any_arc()
        .downcast::<RightsContext>()
        .map_err(|_| DbError::Internal("planner rights port is not an engine context".into()))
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
    pub(crate) fn enter(
        &mut self,
        unit: &trixdb_dialect_oracle::plsql::UnitIdentity,
    ) -> Result<(), DbError> {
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
        self.current()
            .rights
            .frame_schema()
            .unwrap_or(session_schema)
    }

    /// The session configuration as the current frame sees it.
    pub(crate) fn config<'a>(&self, session: &'a LanguageState) -> Cow<'a, LanguageState> {
        self.current().rights.scoped_config(session)
    }

    /// The session configuration as the current frame sees it, as a shared
    /// binding configuration for parser-aware execution.
    pub(crate) fn config_dyn(
        &self,
        session: &dyn crate::dialect::BindConfig,
    ) -> Arc<dyn crate::dialect::BindConfig> {
        self.current().rights.scoped_dyn(session)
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
        Some(what) => Err(DbError::Rule(
            trixdb_core::Rule::TransactionControlInTrigger(what.to_string()),
        )),
        None => Ok(()),
    }
}

pub(crate) fn no_longer_exists(user: &str) -> DbError {
    DbError::Identity(trixdb_core::IdentityFault::PrincipalGone {
        user: user.to_string(),
    })
}

pub(crate) fn read_only_session_error() -> DbError {
    DbError::InsufficientPrivileges("connection is read-only".into())
}

pub(crate) fn read_only_transaction_error() -> DbError {
    DbError::ReadOnlyTransaction
}

pub(crate) fn statistics_denied(schema: &str, name: &str) -> DbError {
    DbError::Rule(trixdb_core::Rule::StatisticsUnavailable {
        schema: schema.to_string(),
        name: name.to_string(),
    })
}

impl trixdb_frontend_support::DefinitionNotes for FunctionOutput {
    fn note_definition(
        &self,
        definition: std::fmt::Arguments<'_>,
        sql: &str,
        dialect: trixdb_core::Dialect,
        error: DbError,
    ) -> DbError {
        if !matches!(
            error,
            DbError::Storage(_)
                | DbError::Internal(_)
                | DbError::SerializationConflict
                | DbError::Partition(_)
        ) {
            self.note_origin(trixdb_core::DefinitionFrame {
                definition: definition.to_string(),
                span: Some(crate::dialect::source_span(sql, dialect, &error)),
            });
        }
        error
    }
}
