//! The rights execution runs with, and the checks made against them.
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

use trixdb_catalog::{
    Action, CatalogState, CreationContext, DefinitionLanguage, ObjectClass, ObjectRef,
    PrincipalKind,
};
use trixdb_compiler_port::procedure::{OutputBuffer, UnitIdentity};
use trixdb_compiler_port::{
    AccessPlan, AccessRequirement, BindConfig, Compiler, DefinitionNotes, Effects,
};
use trixdb_core::{DbError, DefinitionFrame, Dialect, IdentityFault, Rule};

use crate::access::{Access, CatalogPrivileges as _, Subject};
use crate::config::LanguageState;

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
    pub name: String,
    pub id: Option<u64>,
}

impl RightsSubject {
    pub fn new(name: impl Into<String>, id: Option<u64>) -> Self {
        Self {
            name: name.into(),
            id,
        }
    }

    /// The borrowed form privilege checks take.
    pub fn as_subject(&self) -> Subject<'_> {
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

/// How deep the owners of views on views are followed.
const MAX_VIEW_NESTING: usize = 32;

/// The session fields a stored unit's frame decides: how its text parses and
/// where its names resolve. Restored on every exit; nothing else is switched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameScope {
    language: DefinitionLanguage,
    schema: String,
}

impl NameScope {
    pub fn of(config: &LanguageState) -> Self {
        Self {
            language: DefinitionLanguage {
                dialect: config.dialect,
                empty_string_as_null: config.empty_string_as_null,
                strict_vendor: config.strict_vendor,
                release: config.release,
                mysql: config.mysql_language(),
            },
            schema: config.schema.clone(),
        }
    }

    pub fn apply(self, config: &mut LanguageState) {
        config.set_definition_language(self.language);
        config.schema = self.schema;
    }
}

/// Whose privileges the next nested statement is checked against, and the
/// session restrictions it inherits. A plain value: it holds no catalog and no
/// borrow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRights {
    /// The user whose grants are checked; `None` is the trusted embedded
    /// owner, which is not checked.
    pub principal: Option<RightsSubject>,
    pub basis: RightsBasis,
    /// The session is read-only.
    pub read_only: bool,
    /// The open transaction is `READ ONLY`.
    pub txn_read_only: bool,
    /// Creation language of the running stored unit.
    language: Option<DefinitionLanguage>,
    /// Stored units entered to reach this frame.
    units: u32,
    /// Stored functions entered from SQL to reach this frame.
    sql_calls: u32,
}

impl EffectiveRights {
    /// The rights of the session's own user.
    pub fn caller(principal: Option<RightsSubject>, read_only: bool, txn_read_only: bool) -> Self {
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
    pub fn definer(&self, owner: &str, owner_id: u64) -> Self {
        Self {
            principal: (owner_id != 0).then(|| RightsSubject::new(owner, Some(owner_id))),
            basis: RightsBasis::Definer(owner.to_string()),
            language: None,
            ..self.clone()
        }
    }

    /// The same rights running text written in the language of `creation`.
    pub fn with_language(mut self, creation: &CreationContext) -> Self {
        self.language = Some(creation.language());
        self
    }

    /// The schema unqualified names resolve in while these rights run: the
    /// owner's for a definer frame, `None` (the caller's current schema) for
    /// everything else.
    pub fn frame_schema(&self) -> Option<&str> {
        match &self.basis {
            RightsBasis::Definer(owner) => Some(owner),
            RightsBasis::Caller => None,
        }
    }

    /// The scope the frame these rights describe gives `config`, or `None`
    /// when `config` already has it. This is the one place a frame decides
    /// how stored text parses and where its names resolve.
    pub fn scope_change(&self, config: &LanguageState) -> Option<NameScope> {
        let mut scope = NameScope::of(config);
        if let Some(language) = self.language {
            scope.language = language;
        }
        if let Some(schema) = self.frame_schema() {
            scope.schema = schema.to_string();
        }
        (scope != NameScope::of(config)).then_some(scope)
    }

    /// `config` as the frame these rights describe sees it. `USER` and the
    /// other session identity fields are not touched.
    pub fn scoped_config<'a>(&self, config: &'a LanguageState) -> Cow<'a, LanguageState> {
        match self.scope_change(config) {
            Some(scope) => {
                let mut scoped = config.clone();
                scope.apply(&mut scoped);
                Cow::Owned(scoped)
            }
            None => Cow::Borrowed(config),
        }
    }

    /// [`Self::scoped_config`] for a host that holds only the binding contract.
    pub fn scoped_dyn(&self, config: &dyn BindConfig) -> Arc<dyn BindConfig> {
        config.scoped_config(self.language, self.frame_schema())
    }

    /// Whether privileges are checked at all.
    #[inline]
    pub fn is_restricted(&self) -> bool {
        self.principal.is_some()
    }

    /// The same rights with the restrictions of the session as they are now.
    pub fn with_restrictions(mut self, read_only: bool, txn_read_only: bool) -> Self {
        self.read_only = read_only;
        self.txn_read_only = txn_read_only;
        self
    }

    /// Refuse a statement with `effects` the session's restrictions forbid.
    pub fn check_restrictions(&self, effects: Effects) -> Result<(), DbError> {
        Self::restrictions(self.read_only, self.txn_read_only, effects)
    }

    /// [`Self::check_restrictions`] for a session's restrictions, which every
    /// rights value of the session carries.
    pub(crate) fn restrictions(
        read_only: bool,
        txn_read_only: bool,
        effects: Effects,
    ) -> Result<(), DbError> {
        if read_only && effects.refused_by_read_only_session() {
            return Err(DbError::InsufficientPrivileges(
                "connection is read-only".into(),
            ));
        }
        if txn_read_only && effects.refused_by_read_only_transaction() {
            return Err(DbError::ReadOnlyTransaction);
        }
        Ok(())
    }

    fn access<'a>(&'a self, security: &'a CatalogState) -> Result<Option<Access<'a>>, DbError> {
        self.principal
            .as_ref()
            .map(|who| {
                Access::of_subject(security, who.as_subject())
                    .ok_or_else(|| principal_gone(&who.name))
            })
            .transpose()
    }

    /// Refuse unless these rights may run the program unit `owner.unit`.
    pub fn check_execute(
        &self,
        security: &CatalogState,
        owner: &str,
        unit: &str,
    ) -> Result<(), DbError> {
        match self.access(security)? {
            Some(access) => require_execute(&access, owner, unit),
            None => Ok(()),
        }
    }

    /// Refuse unless these rights hold the system privilege.
    pub fn check_system(&self, security: &CatalogState, privilege: &str) -> Result<(), DbError> {
        match self.access(security)? {
            Some(access) => require_system(&access, privilege),
            None => Ok(()),
        }
    }

    /// Refuse a statement whose requirements these rights do not meet on
    /// `security`.
    pub fn check_plan(
        &self,
        security: &CatalogState,
        compiler: &dyn Compiler,
        plan: &AccessPlan,
    ) -> Result<(), DbError> {
        let Some(access) = self.access(security)? else {
            return Ok(());
        };
        plan.requirements
            .iter()
            .try_for_each(|requirement| require(&access, compiler, requirement))
    }
}

fn require_system(access: &Access<'_>, privilege: &str) -> Result<(), DbError> {
    if access.has_system(privilege) {
        Ok(())
    } else {
        Err(DbError::InsufficientPrivileges(privilege.to_string()))
    }
}

fn require_execute(access: &Access<'_>, owner: &str, unit: &str) -> Result<(), DbError> {
    if access.may_execute(owner, unit) {
        Ok(())
    } else {
        Err(DbError::InsufficientPrivileges(format!(
            "EXECUTE on {owner}.{unit}"
        )))
    }
}

fn require(
    access: &Access<'_>,
    compiler: &dyn Compiler,
    requirement: &AccessRequirement,
) -> Result<(), DbError> {
    let catalog = access.catalog();
    let missing = |schema: &str, name: &str| DbError::TableNotFound(format!("{schema}.{name}"));
    let owned = |schema: &str| schema == access.user();
    match requirement {
        AccessRequirement::Relation {
            schema,
            name,
            action,
            allow_invisible,
        } => {
            let Some(object) = catalog.relation_ref(schema, name) else {
                return Ok(());
            };
            match require_object(access, compiler, &object, *action) {
                Err(DbError::TableNotFound(_)) if *allow_invisible => Ok(()),
                other => other,
            }
        }
        AccessRequirement::Sequence { schema, name } => match catalog.sequence_ref(schema, name) {
            Some(object) => require_object(access, compiler, &object, Action::Select),
            None => Ok(()),
        },
        AccessRequirement::Execute { owner, unit } => require_execute(access, owner, unit),
        AccessRequirement::Visible { schema, name } => match catalog.relation_ref(schema, name) {
            Some(object) if access.sees(&object) => Ok(()),
            _ => Err(missing(schema, name)),
        },
        AccessRequirement::Definition { schema, name } => {
            match catalog.relation_ref(schema, name) {
                Some(object) => require_object(access, compiler, &object, Action::Select),
                None => Err(missing(schema, name)),
            }
        }
        AccessRequirement::System(privilege) => require_system(access, privilege),
        AccessRequirement::Owner { schema, any } => {
            if owned(schema) {
                Ok(())
            } else {
                require_system(access, any)
            }
        }
        AccessRequirement::Create { schema, own, any } => {
            if owned(schema) && access.has_system(own) {
                Ok(())
            } else {
                require_system(access, any)
            }
        }
        AccessRequirement::CreateOwn { schema, own, any } => {
            require_system(access, if owned(schema) { own } else { any })
        }
        AccessRequirement::CreateUnit {
            schema,
            own,
            any,
            table_schema,
        } => {
            // The own-schema privilege covers a unit in the user's own schema,
            // and a trigger only when its table is there too.
            if owned(schema) && table_schema.as_deref().is_none_or(owned) {
                return require_system(access, own);
            }
            require_system(access, any)?;
            // A unit runs with the rights of its owner's principal. A schema
            // without one is the unrestricted embedded owner: a restricted
            // creator may not hand it code to run. A DBA is already
            // unrestricted, so it may define code in such a schema.
            if access.is_dba() {
                return Ok(());
            }
            match catalog.principal(schema) {
                Some(principal) if principal.kind == PrincipalKind::User => Ok(()),
                _ => Err(DbError::UnknownPrincipal(schema.clone())),
            }
        }
        AccessRequirement::Statistics { schema, name } => {
            if owned(schema) || access.has_system("ANALYZE ANY") {
                Ok(())
            } else {
                Err(statistics_denied(schema, name))
            }
        }
        AccessRequirement::Refused(what) => Err(DbError::InsufficientPrivileges(what.clone())),
    }
}

/// `action` on one object, including the rule that a view's owner has to be
/// able to pass on what the view reads (definer rights) or that the caller also
/// holds the privilege on the base objects (invoker rights).
fn require_object(
    access: &Access<'_>,
    compiler: &dyn Compiler,
    object: &ObjectRef,
    action: Action,
) -> Result<(), DbError> {
    require_object_at(access, compiler, object, action, 0)
}

fn require_object_at(
    access: &Access<'_>,
    compiler: &dyn Compiler,
    object: &ObjectRef,
    action: Action,
    depth: usize,
) -> Result<(), DbError> {
    access.require_without_view_owner(object, action)?;
    if object.class != ObjectClass::View {
        return Ok(());
    }
    let Some(definition) = access
        .catalog()
        .view(&object.owner, &object.name)
        .filter(|_| depth <= MAX_VIEW_NESTING)
    else {
        return if depth > MAX_VIEW_NESTING {
            Err(DbError::InsufficientPrivileges(format!(
                "view {}.{}",
                object.owner, object.name
            )))
        } else {
            Ok(())
        };
    };
    match definition.rights {
        trixdb_catalog::RightsPolicy::CurrentUser => {
            let used = compiler
                .view_access(access.catalog(), &definition)
                .map_err(|fault| fault.condition)?;
            for (schema, name) in &used.relations {
                let Some(base) = access.catalog().relation_ref(schema, name) else {
                    continue;
                };
                require_object_at(access, compiler, &base, action, depth + 1)?;
            }
            if used
                .units
                .iter()
                .any(|(unit_owner, unit)| !access.may_execute(unit_owner, unit))
            {
                return Err(DbError::InsufficientPrivileges(format!(
                    "view {}.{}",
                    object.owner, object.name
                )));
            }
            Ok(())
        }
        trixdb_catalog::RightsPolicy::Definer => {
            let mysql = definition.creation.dialect == Dialect::MySql;
            if object.owner != access.user()
                || definition.definer_name() != access.user()
                || (mysql && action != Action::Select)
            {
                require_view_owner(access.catalog(), compiler, object, action, depth)?;
            }
            Ok(())
        }
    }
}

/// A view runs with its owner's rights. An owner that is a created user must
/// still be able to pass those rights on: `SELECT` on every base object, plus
/// `EXECUTE` on every stored function the view calls. A MySQL updatable view
/// additionally needs the matching write privilege on its base tables for
/// `INSERT`/`UPDATE`/`DELETE`; Oracle writes only run through `INSTEAD OF`
/// triggers, whose owner performs the base writes.
fn require_view_owner(
    catalog: &CatalogState,
    compiler: &dyn Compiler,
    view: &ObjectRef,
    action: Action,
    depth: usize,
) -> Result<(), DbError> {
    let denied = || DbError::InsufficientPrivileges(format!("view {}.{}", view.owner, view.name));
    let definition = catalog
        .view(&view.owner, &view.name)
        .filter(|_| depth <= MAX_VIEW_NESTING)
        .ok_or_else(denied)?;
    let owner_name = definition.definer_name();
    let Some(owner) = Access::of(catalog, owner_name) else {
        return Ok(());
    };
    let used = compiler
        .view_access(catalog, &definition)
        .map_err(|fault| fault.condition)?;
    let mysql = definition.creation.dialect == Dialect::MySql;
    let required = if mysql { action } else { Action::Select };
    for (schema, name) in &used.relations {
        let Some(base) = catalog.relation_ref(schema, name) else {
            continue;
        };
        let allowed = if mysql {
            owner.may(&base, required)
        } else {
            owner.may_grant(&base, Action::Select)
        };
        if !allowed {
            return Err(denied());
        }
        if base.class == ObjectClass::View {
            require_view_owner(catalog, compiler, &base, required, depth + 1)?;
        }
    }
    if used
        .units
        .iter()
        .any(|(unit_owner, unit)| !owner.may_execute(unit_owner, unit))
    {
        return Err(denied());
    }
    Ok(())
}

/// [`EffectiveRights`] with the security view they are checked on.
pub struct RightsContext {
    pub rights: EffectiveRights,
    /// The objects of the statement's catalog cut with the users, roles and
    /// grants current when the statement was authorized.
    pub security: Arc<CatalogState>,
    /// Where `DBMS_OUTPUT` of functions called from queries goes: the
    /// session's, shared by every context derived from its statements.
    pub output: Arc<FunctionOutput>,
    /// The program these rights last passed, so a statement run again with
    /// them is not checked again. Held weakly: a dropped program's address
    /// is never mistaken for a new one while this is held.
    pub(crate) permitted: std::sync::Mutex<std::sync::Weak<trixdb_compiler_port::Program>>,
}

impl std::fmt::Debug for RightsContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RightsContext")
            .field("rights", &self.rights)
            .field("generation", &self.security.generation())
            .finish_non_exhaustive()
    }
}

/// Where the failure of a stored definition points in its text.
type SpanOf = Arc<dyn Compiler>;

/// What stored code leaves behind for the session: `DBMS_OUTPUT` written by
/// functions called from SQL, held until the session next reads or merges its
/// buffer, and the definitions the running failure has left so far. A function
/// may run while a cursor is fetched, after its statement returned.
#[derive(Default)]
pub struct FunctionOutput {
    written: Mutex<Vec<OutputBuffer>>,
    origin: Mutex<Vec<DefinitionFrame>>,
    /// The functions running now whose language forbids recursion.
    running: Mutex<Vec<(String, String)>>,
    /// Reads positions in stored text; absent where no session is behind the
    /// context.
    compiler: Option<SpanOf>,
}

impl FunctionOutput {
    pub fn new(compiler: Arc<dyn Compiler>) -> Arc<Self> {
        Arc::new(Self {
            compiler: Some(compiler),
            ..Self::default()
        })
    }

    /// Run `call` as the one activation of the unit.
    pub fn once<T>(
        &self,
        unit: &UnitIdentity,
        call: impl FnOnce() -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        struct Running<'a>(&'a Mutex<Vec<(String, String)>>);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
            }
        }
        let name = (unit.owner.clone(), unit.name.clone());
        {
            let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if running.contains(&name) {
                return Err(DbError::Rule(Rule::RecursiveFunction));
            }
            running.push(name);
        }
        let _running = Running(&self.running);
        call()
    }

    pub fn note_origin(&self, frame: DefinitionFrame) {
        let mut origin = self.origin.lock().unwrap_or_else(|e| e.into_inner());
        if origin.len() < trixdb_core::MAX_DEFINITION_FRAMES {
            origin.push(frame);
        }
    }

    /// Forget the frames of a failure that was handled, or of an earlier
    /// statement.
    pub fn clear_origin(&self) {
        self.origin
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn origin(&self) -> Vec<DefinitionFrame> {
        self.origin
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn deliver(&self, written: OutputBuffer) {
        if !written.is_empty() {
            self.written
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(written);
        }
    }

    /// Append everything delivered to `buffer`, under its limits.
    pub fn drain_into(&self, buffer: &mut OutputBuffer) {
        let pending = std::mem::take(&mut *self.written.lock().unwrap_or_else(|e| e.into_inner()));
        for written in pending {
            buffer.absorb(written);
        }
    }
}

impl DefinitionNotes for FunctionOutput {
    fn note_definition(
        &self,
        definition: std::fmt::Arguments<'_>,
        sql: &str,
        dialect: Dialect,
        error: DbError,
    ) -> DbError {
        if !matches!(
            error,
            DbError::Storage(_)
                | DbError::Internal(_)
                | DbError::SerializationConflict
                | DbError::Partition(_)
        ) {
            self.note_origin(DefinitionFrame {
                definition: definition.to_string(),
                span: self
                    .compiler
                    .as_ref()
                    .map(|compiler| compiler.source_span(sql, dialect, &error)),
            });
        }
        error
    }
}

impl RightsContext {
    /// Whether these rights already passed `program`'s checks.
    pub(crate) fn passed(&self, program: &Arc<trixdb_compiler_port::Program>) -> bool {
        let permitted = self.permitted.lock().unwrap_or_else(|e| e.into_inner());
        std::ptr::eq(permitted.as_ptr(), Arc::as_ptr(program))
    }

    pub(crate) fn pass(&self, program: &Arc<trixdb_compiler_port::Program>) {
        *self.permitted.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(program);
    }

    /// The unrestricted embedded owner over `catalog`. Only for a context that
    /// truly is the embedded owner's (a test harness without sessions); a
    /// statement of a session passes its own rights, never this.
    pub fn trusted(catalog: Arc<CatalogState>) -> Arc<Self> {
        Arc::new(Self {
            rights: EffectiveRights::caller(None, false, false),
            security: catalog,
            output: Arc::default(),
            permitted: Default::default(),
        })
    }

    fn with_rights(&self, rights: EffectiveRights) -> Arc<Self> {
        Arc::new(Self {
            rights,
            security: Arc::clone(&self.security),
            output: Arc::clone(&self.output),
            permitted: Default::default(),
        })
    }

    /// The context of code owned by `owner` run from this one.
    pub fn definer(&self, owner: &str, owner_id: u64) -> Arc<Self> {
        self.with_rights(self.rights.definer(owner, owner_id))
    }

    /// Verify the owner a definition was pinned to is still that principal. A
    /// user dropped and recreated under the same name is a different one.
    pub fn check_owner(&self, schema: &str, owner_id: u64) -> Result<(), DbError> {
        if owner_id != 0
            && self
                .security
                .principal(schema)
                .is_none_or(|owner| owner.id != owner_id)
        {
            return Err(principal_gone(schema));
        }
        Ok(())
    }

    /// The context of a trigger owned by `owner`: definer rights, in the
    /// language it was created in.
    pub fn trigger_frame(
        &self,
        owner: &str,
        owner_id: u64,
        creation: &CreationContext,
    ) -> Arc<Self> {
        self.with_rights(self.rights.definer(owner, owner_id).with_language(creation))
    }

    /// The context of a stored function called from SQL.
    pub fn sql_call(&self) -> Result<Arc<Self>, DbError> {
        if self.rights.sql_calls >= MAX_SQL_NESTING {
            return Err(DbError::Rule(Rule::RecursionDepth(MAX_SQL_NESTING)));
        }
        let mut rights = self.rights.clone();
        rights.sql_calls += 1;
        Ok(self.with_rights(rights))
    }

    /// The context a unit enters: `EXECUTE` is checked against the caller,
    /// then the unit runs with the owner's rights (the caller's under `AUTHID
    /// CURRENT_USER`, which also keeps the caller's name scope), in the
    /// language it was created in.
    pub fn enter(&self, unit: &UnitIdentity) -> Result<Arc<Self>, DbError> {
        self.rights
            .check_execute(&self.security, &unit.owner, &unit.name)?;
        if self.rights.units >= MAX_UNIT_NESTING {
            return Err(DbError::Rule(Rule::RecursionDepth(MAX_UNIT_NESTING)));
        }
        let mut rights = if unit.invoker_rights() {
            self.rights.clone()
        } else {
            self.check_owner(&unit.owner, unit.owner_id)?;
            self.rights.definer(&unit.owner, unit.owner_id)
        }
        .with_language(&unit.creation);
        rights.units += 1;
        Ok(self.with_rights(rights))
    }
}

impl trixdb_ir::PlanRights for RightsContext {
    fn definer(&self, owner: &str, owner_id: u64) -> Arc<dyn trixdb_ir::PlanRights> {
        RightsContext::definer(self, owner, owner_id)
    }

    fn check_view_owner(&self, schema: &str, owner_id: u64) -> Result<(), DbError> {
        self.check_owner(schema, owner_id)
    }

    fn note_origin(&self, frame: DefinitionFrame) {
        self.output.note_origin(frame);
    }

    fn as_any_arc(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

/// Present an engine rights context as the planner port without cloning state.
pub fn as_plan_rights(rights: Arc<RightsContext>) -> Arc<dyn trixdb_ir::PlanRights> {
    rights
}

/// The concrete rights context behind a planner port value.
pub fn concrete_plan_rights(
    rights: &Arc<dyn trixdb_ir::PlanRights>,
) -> Result<Arc<RightsContext>, DbError> {
    Arc::clone(rights)
        .as_any_arc()
        .downcast::<RightsContext>()
        .map_err(|_| DbError::Internal("planner rights port is not an engine context".into()))
}

/// The rights of the units running now, innermost last: the statement's own
/// first, then the owner of each stored unit called from it. Hosts without a
/// session (a trigger body, a function called from a query) keep their stack
/// here, so the schema they resolve names in always follows the frame.
pub struct Frames {
    stack: Vec<Arc<RightsContext>>,
    /// Owner and name of each entered unit.
    units: Vec<(String, String)>,
}

impl Frames {
    pub fn new(first: Arc<RightsContext>) -> Self {
        Self {
            stack: vec![first],
            units: Vec::new(),
        }
    }

    pub fn current(&self) -> &Arc<RightsContext> {
        self.stack.last().expect("a frame is always present")
    }

    /// Enter `unit`: `EXECUTE` is checked against the current frame, then the
    /// unit's own frame is pushed.
    pub fn enter(&mut self, unit: &UnitIdentity) -> Result<(), DbError> {
        let next = self.current().enter(unit)?;
        self.stack.push(next);
        self.units.push((unit.owner.clone(), unit.name.clone()));
        Ok(())
    }

    /// How many calls of `unit` are running.
    pub fn depth(&self, unit: &UnitIdentity) -> usize {
        self.units
            .iter()
            .filter(|(owner, name)| *owner == unit.owner && *name == unit.name)
            .count()
    }

    /// Leave the innermost unit. The statement's own frame stays.
    pub fn leave(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
            self.units.pop();
        }
    }

    /// The schema names resolve in now.
    pub fn schema<'a>(&'a self, session_schema: &'a str) -> &'a str {
        self.current()
            .rights
            .frame_schema()
            .unwrap_or(session_schema)
    }

    /// The session configuration as the current frame sees it.
    pub fn config<'a>(&self, session: &'a LanguageState) -> Cow<'a, LanguageState> {
        self.current().rights.scoped_config(session)
    }

    /// [`Self::config`] for a host that holds only the binding contract.
    pub fn config_dyn(&self, session: &dyn BindConfig) -> Arc<dyn BindConfig> {
        self.current().rights.scoped_dyn(session)
    }
}

pub fn principal_gone(user: &str) -> DbError {
    DbError::Identity(IdentityFault::PrincipalGone {
        user: user.to_string(),
    })
}

pub fn statistics_denied(schema: &str, name: &str) -> DbError {
    DbError::Rule(Rule::StatisticsUnavailable {
        schema: schema.to_string(),
        name: name.to_string(),
    })
}
