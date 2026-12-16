//! The statement admission boundary (G03).
//!
//! Every statement passes the same stages: classify its [`Effects`], admit it
//! against the session restrictions (`Session::admit`, producing a [`Permit`]),
//! take a catalog cut, authorize it against the current grants on that cut
//! (producing an [`Authorized`]) and only then execute. The two tokens have
//! private fields and are built only in this module, so an execution path that
//! skips a stage does not compile.

use crate::security::CatalogPrivileges as _;
use std::sync::{Arc, OnceLock};

use trixdb_core::DbError;

use super::SessionIdentity;
use crate::catalog::CatalogState;
use crate::parser::ParsedStatement;
use crate::rights::{EffectiveRights, NameScope, RightsContext, RightsSubject};
use trixdb_frontend_support::classify::Effects;

#[cfg(feature = "test-support")]
use std::sync::Mutex;

/// What the admission boundary observed for one session (test control).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionEvent {
    /// The statement passed the session restrictions.
    Admitted,
    /// The statement was refused by a session restriction.
    Denied,
    /// The statement passed the privilege check against a catalog cut.
    Authorized,
    /// The session's namespace was registered in storage.
    NamespaceWrite,
    /// Pending work was committed because a DDL statement is about to run.
    PreCommit,
    /// A statement or batch is about to touch data or definitions.
    FirstEffect,
    /// A statement or batch ran to completion.
    Executed,
}

/// Which execution path ran the rows of a prepared batch (test control).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchPath {
    /// The compiled insert program with precompiled input cells.
    CompiledCells,
    /// The compiled insert program, binding each row's expressions (rows with
    /// a sequence reference).
    CompiledProgram,
    /// One ordinary statement execution per row.
    PerStatement,
}

/// Per-session event log, installed with `Session::set_admission_recorder`.
/// Absent in production builds: every call site compiles to nothing.
#[cfg(feature = "test-support")]
#[derive(Debug, Default)]
pub struct AdmissionRecorder {
    events: Mutex<Vec<AdmissionEvent>>,
    paths: Mutex<[u64; 3]>,
}

#[cfg(feature = "test-support")]
impl AdmissionRecorder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(super) fn push(&self, event: AdmissionEvent) {
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(event);
    }

    /// The events recorded so far, in order.
    pub fn events(&self) -> Vec<AdmissionEvent> {
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Return the events recorded so far and start a new log.
    pub fn take(&self) -> Vec<AdmissionEvent> {
        std::mem::take(
            &mut *self
                .events
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    pub(super) fn push_rows(&self, path: BatchPath, rows: u64) {
        self.paths.lock().unwrap_or_else(|error| error.into_inner())[path as usize] += rows;
    }

    /// How many rows of batches this session ran on `path`.
    pub fn rows_on(&self, path: BatchPath) -> u64 {
        self.paths.lock().unwrap_or_else(|error| error.into_inner())[path as usize]
    }

    pub fn count(&self, event: AdmissionEvent) -> usize {
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|seen| **seen == event)
            .count()
    }
}

/// Proof that a statement passed the session restrictions (read-only session,
/// `READ ONLY` transaction). Built only by [`Session::admit`]; it holds no
/// borrow of the session.
#[derive(Debug, Clone, Copy)]
pub(super) struct Permit {
    effects: Effects,
}

/// Proof that a statement passed the privilege check against current grants on
/// one catalog cut. Built only from a [`Permit`] (or from a parent token for
/// nested work) and the cut it was checked on; execution requires one. A
/// restart on a new cut needs a new token.
///
/// The token also carries what it was checked with: the [`EffectiveRights`]
/// and, through [`Authorized::context`], the one security view (this cut's
/// objects with the users and grants that were current at authorization) every
/// nested check of the same statement reads.
pub(super) struct Authorized<'cut> {
    effects: Effects,
    cut: &'cut CatalogState,
    generation: u64,
    rights: EffectiveRights,
    /// The live catalog the grants were read from, taken once.
    live: Arc<CatalogState>,
    context: OnceLock<Arc<RightsContext>>,
    /// The session's sink for `DBMS_OUTPUT` of functions.
    output: Arc<crate::rights::FunctionOutput>,
}

impl<'cut> Authorized<'cut> {
    #[inline]
    pub(super) fn effects(&self) -> Effects {
        self.effects
    }

    /// The rights the statement was authorized with.
    #[inline]
    pub(super) fn rights(&self) -> &EffectiveRights {
        &self.rights
    }

    /// The catalog cut the statement was authorized on.
    #[inline]
    pub(super) fn cut(&self) -> &'cut CatalogState {
        self.cut
    }

    /// Whether the token was issued for `cut`'s generation.
    #[inline]
    pub(super) fn covers(&self, cut: &CatalogState) -> bool {
        self.generation == cut.generation()
    }

    /// The rights with the security view they were checked on. Nested work
    /// (trigger bodies, stored functions, views) derives from this and never
    /// from the live catalog again, so one statement sees one set of grants.
    pub(super) fn context(&self) -> Arc<RightsContext> {
        Arc::clone(self.context.get_or_init(|| {
            // The cut already holds the live grants when no catalog change was
            // published since it was taken; otherwise the cut's objects are
            // paired with the live security maps, which are shared, not copied.
            let security = if self.cut.generation() == self.live.generation() {
                Arc::clone(&self.live)
            } else {
                Arc::new(self.cut.with_security_of(&self.live))
            };
            Arc::new(RightsContext {
                rights: self.rights.clone(),
                security,
                output: Arc::clone(&self.output),
            })
        }))
    }

    /// Authorize a nested statement (a trigger body's, or SQL a stored unit
    /// issues) inside its parent's transaction and catalog cut, under the
    /// rights `frame` describes.
    ///
    /// The restrictions of the session are inherited by `frame` and cannot be
    /// dropped here. Nothing that commits runs in a trigger, and nothing that
    /// is refused by a restriction or a privilege has run when this answers.
    pub(super) fn authorize_nested(
        parent: &Authorized<'cut>,
        frame: &Arc<RightsContext>,
        config: &crate::config::LanguageState,
        parsed: &ParsedStatement,
    ) -> Result<Self, DbError> {
        let effects = parsed.effects();
        frame.rights.check_restrictions(effects)?;
        crate::rights::refuse_in_trigger(parsed)?;
        frame
            .rights
            .check_statement(&frame.security, parsed, config)?;
        let context = OnceLock::new();
        let _ = context.set(Arc::clone(frame));
        Ok(Self {
            effects,
            cut: parent.cut,
            generation: parent.generation,
            rights: frame.rights.clone(),
            live: Arc::clone(&parent.live),
            context,
            output: Arc::clone(&frame.output),
        })
    }
}

use crate::rights::{read_only_session_error, read_only_transaction_error};

impl super::Session {
    /// Whether the session is a created user checked against its grants.
    #[inline]
    pub(super) fn restricted(&self) -> bool {
        matches!(self.core.identity, SessionIdentity::Principal(_))
    }

    /// The identity privilege checks are made for: the user name together
    /// with the stable principal id the session was opened for. `None` for
    /// the unrestricted owner.
    #[inline]
    pub(super) fn subject(&self) -> Option<crate::security::Subject<'_>> {
        self.principal_id().map(|id| crate::security::Subject {
            name: &self.core.language.user,
            id: Some(id),
        })
    }

    /// The principal id of a [`SessionIdentity::Principal`] session.
    #[inline]
    pub(super) fn principal_id(&self) -> Option<u64> {
        match self.core.identity {
            SessionIdentity::Principal(id) => Some(id),
            _ => None,
        }
    }

    /// Whether the session's identity still is what it was opened for on the
    /// committed catalog: a principal session needs that very principal (a
    /// same-name recreate is another one), a development session needs its
    /// name to still be unregistered. The embedded owner is always live and
    /// costs one comparison.
    pub(super) fn identity_is_live(&self) -> bool {
        match self.core.identity {
            SessionIdentity::Owner => true,
            SessionIdentity::Development => self
                .engine
                .inner
                .catalog
                .pin()
                .grantee_id(&self.core.language.user)
                .is_none(),
            SessionIdentity::Principal(_) => self
                .subject()
                .is_some_and(|who| who.principal(&self.engine.inner.catalog.pin()).is_some()),
        }
    }

    /// The refusal of every statement and commit of a dead identity.
    pub(super) fn dead_identity_error(&self) -> DbError {
        crate::rights::no_longer_exists(&self.core.language.user)
    }

    /// The one rule for a session whose identity is no longer live: a full
    /// `ROLLBACK` is the only thing it can do; a commit, and any other
    /// statement of any kind (including session-control statements and
    /// blocks that run no SQL), rolls the open transaction back - releasing
    /// its locks - and is refused with [`Session::dead_identity_error`].
    /// Open cursors keep the snapshot they froze and can still be fetched.
    pub(super) fn require_live_identity(&mut self) -> Result<(), DbError> {
        if self.identity_is_live() {
            return Ok(());
        }
        let _ = self.rollback_scope();
        Err(self.dead_identity_error())
    }

    /// Whose privileges the next statement of this session is checked
    /// against: the rights of the innermost running stored unit, or the
    /// session's own user. The restrictions are always the session's current
    /// ones, so no frame can run without them.
    pub(super) fn effective_rights(&self) -> EffectiveRights {
        let base = match self.definer_frames.last() {
            Some(frame) => frame.rights.clone(),
            None => EffectiveRights::caller(
                self.subject()
                    .map(|who| RightsSubject::new(who.name, who.id)),
                self.core.read_only,
                self.txn_manager.txn_read_only,
            ),
        };
        base.with_restrictions(self.core.read_only, self.txn_manager.txn_read_only)
    }

    /// A stored unit starts running in this session with `rights`: its SQL is
    /// checked against them, parses in the language the unit was created in
    /// and resolves names in the frame's schema. Only those fields and the
    /// rights change; every exit restores them (G13.B/C).
    pub(super) fn push_frame(&mut self, rights: EffectiveRights) {
        let outer = NameScope::of(&self.core.language);
        if let Some(scope) = rights.scope_change(&self.core.language) {
            scope.apply(&mut self.core.language);
        }
        self.definer_frames
            .push(super::DefinerFrame { rights, outer });
    }

    /// The innermost stored unit ended.
    pub(super) fn pop_frame(&mut self) {
        self.unwind_frames(self.definer_frames.len().saturating_sub(1));
    }

    /// Drop every frame above `depth`, whatever way they were left, and give
    /// back the scope the session had before the first of them.
    pub(super) fn unwind_frames(&mut self, depth: usize) {
        if self.definer_frames.len() > depth {
            let outer = self.definer_frames[depth].outer.clone();
            self.definer_frames.truncate(depth);
            outer.apply(&mut self.core.language);
        }
    }

    /// Check the session restrictions for a statement with these effects.
    /// Refusal happens before anything else: no commit, namespace write,
    /// transaction, sequence value, lock or rowid.
    #[inline]
    pub(super) fn admit(&self, effects: Effects) -> Result<Permit, DbError> {
        if self.core.read_only && effects.refused_by_read_only_session() {
            self.note(AdmissionEvent::Denied);
            return Err(read_only_session_error());
        }
        if self.txn_manager.txn_read_only && effects.refused_by_read_only_transaction() {
            self.note(AdmissionEvent::Denied);
            return Err(read_only_transaction_error());
        }
        self.note(AdmissionEvent::Admitted);
        Ok(Permit { effects })
    }

    /// The rights this session's next statement runs with, paired with the
    /// security view over `cut` (its objects with the users and grants current
    /// now). For work that has no [`Authorized`] token of its own: a describe
    /// probe, the entry of a stored unit.
    pub(super) fn rights_context(&self, cut: &CatalogState) -> Arc<RightsContext> {
        let rights = self.effective_rights();
        let live = self.engine.inner.catalog.pin();
        let security = if cut.generation() == live.generation() {
            live
        } else {
            Arc::new(cut.with_security_of(&live))
        };
        Arc::new(RightsContext {
            rights,
            security,
            output: Arc::clone(&self.function_output),
        })
    }

    /// The token for work that passed `rights` on `cut`.
    fn issue<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        rights: EffectiveRights,
    ) -> Authorized<'cut> {
        Authorized {
            effects: permit.effects,
            cut,
            generation: cut.generation(),
            rights,
            live: self.engine.inner.catalog.pin(),
            context: OnceLock::new(),
            output: Arc::clone(&self.function_output),
        }
    }

    /// Check the statement against the current grants on `cut` and issue the
    /// token execution requires. The grants are read once, into the token's
    /// security view, and every nested check of this statement reuses it.
    pub(super) fn authorize<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<Authorized<'cut>, DbError> {
        let token = self.issue(permit, cut, self.effective_rights());
        if token.rights.is_restricted() {
            let context = token.context();
            token
                .rights
                .check_statement(&context.security, parsed, &self.core.language)?;
        }
        self.note(AdmissionEvent::Authorized);
        Ok(token)
    }

    /// Check a resolved access plan against current grants on `pinned`
    /// without issuing an execution token. Used to refuse a restricted
    /// preparation before planning describes any object.
    pub(super) fn check_program_access_plan(
        &self,
        pinned: &CatalogState,
        plan: &trixdb_compiler_port::AccessPlan,
    ) -> Result<(), DbError> {
        let rights = self.effective_rights();
        let Some(subject) = rights.principal.as_ref() else {
            return Ok(());
        };
        let live = self.engine.inner.catalog.pin();
        let security = Arc::new(pinned.with_security_of(&live));
        let access = crate::security::Access::of_subject(&security, subject.as_subject())
            .ok_or_else(|| crate::rights::no_longer_exists(&subject.name))?;
        for target in &plan.relations {
            let action = match target.action {
                trixdb_compiler_port::AccessAction::Select => crate::security::Action::Select,
                trixdb_compiler_port::AccessAction::Insert => crate::security::Action::Insert,
                trixdb_compiler_port::AccessAction::Update => crate::security::Action::Update,
                trixdb_compiler_port::AccessAction::Delete => crate::security::Action::Delete,
                trixdb_compiler_port::AccessAction::Execute => {
                    return Err(DbError::InsufficientPrivileges(format!(
                        "EXECUTE on {}.{}",
                        target.schema, target.name
                    )));
                }
            };
            if let Some(object) = security.relation_ref(&target.schema, &target.name) {
                access.require(&object, action)?;
            }
        }
        for target in &plan.sequences {
            if let Some(object) = security.sequence_ref(&target.schema, &target.name) {
                access.require(&object, crate::security::Action::Select)?;
            }
        }
        for target in &plan.units {
            rights.check_execute(&security, &target.schema, &target.name)?;
        }
        Ok(())
    }

    /// Authorize a compiler-produced program from its resolved access plan
    /// against current grants on `cut`. Reauthorizes every invocation.
    pub(super) fn authorize_program<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        program: &trixdb_compiler_port::Program,
    ) -> Result<Authorized<'cut>, DbError> {
        let token = self.issue(permit, cut, self.effective_rights());
        if token.rights.is_restricted() {
            let context = token.context();
            let Some(subject) = token.rights.principal.as_ref() else {
                self.note(AdmissionEvent::Authorized);
                return Ok(token);
            };
            let access = crate::security::Access::of_subject(
                &context.security,
                subject.as_subject(),
            )
            .ok_or_else(|| crate::rights::no_longer_exists(&subject.name))?;
            for target in &program.access.relations {
                let action = match target.action {
                    trixdb_compiler_port::AccessAction::Select => crate::security::Action::Select,
                    trixdb_compiler_port::AccessAction::Insert => crate::security::Action::Insert,
                    trixdb_compiler_port::AccessAction::Update => crate::security::Action::Update,
                    trixdb_compiler_port::AccessAction::Delete => crate::security::Action::Delete,
                    trixdb_compiler_port::AccessAction::Execute => {
                        return Err(DbError::InsufficientPrivileges(format!(
                            "EXECUTE on {}.{}",
                            target.schema, target.name
                        )));
                    }
                };
                if let Some(object) = context.security.relation_ref(&target.schema, &target.name) {
                    access.require(&object, action)?;
                }
            }
            for target in &program.access.sequences {
                if let Some(object) = context.security.sequence_ref(&target.schema, &target.name) {
                    access.require(&object, crate::security::Action::Select)?;
                }
            }
            for target in &program.access.units {
                token.rights.check_execute(&context.security, &target.schema, &target.name)?;
            }
        }
        self.note(AdmissionEvent::Authorized);
        Ok(token)
    }

    /// The token for work whose privileges are system privileges (namespace
    /// DDL, where a schema is a user) or, with `None`, only the existence of the
    /// session's principal (account DDL, which checks each statement itself
    /// against the same cut). Grants are those of `cut`, which callers take
    /// fresh under exclusive schema admission.
    pub(super) fn authorize_system<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        privilege: Option<&str>,
    ) -> Result<Authorized<'cut>, DbError> {
        let rights = self.effective_rights();
        if let Some(who) = &rights.principal {
            let access = crate::security::Access::of_subject(cut, who.as_subject())
                .ok_or_else(|| crate::rights::no_longer_exists(&who.name))?;
            if let Some(privilege) = privilege
                && !access.has_system(privilege)
            {
                return Err(DbError::InsufficientPrivileges(privilege.to_string()));
            }
        }
        self.note(AdmissionEvent::Authorized);
        Ok(self.issue(permit, cut, rights))
    }

    /// The token for gathering statistics on `schema.name`: the owner or
    /// `ANALYZE ANY`. `ANALYZE` and `DBMS_STATS.GATHER_TABLE_STATS` are the
    /// same operation and both come here. Statistics are published in memory
    /// and nothing is written to storage, so neither is refused by a read-only
    /// session or `READ ONLY` transaction, and neither commits.
    pub(super) fn authorize_statistics<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        schema: &str,
        name: &str,
    ) -> Result<Authorized<'cut>, DbError> {
        let rights = self.effective_rights();
        let allowed = match &rights.principal {
            None => true,
            Some(who) => {
                schema == who.name || {
                    let live = self.engine.inner.catalog.pin();
                    crate::security::Access::of_subject(&live, who.as_subject())
                        .is_some_and(|access| access.has_system("ANALYZE ANY"))
                }
            }
        };
        if !allowed {
            return Err(crate::rights::statistics_denied(schema, name));
        }
        self.note(AdmissionEvent::Authorized);
        Ok(self.issue(permit, cut, rights))
    }

    /// Refuse a statement a restricted user may not run. Objects are those of
    /// `pinned`; grants are the committed ones, so a revoke applies at once.
    /// This is the privilege check alone: it issues no token, so describing a
    /// statement (which reveals columns) can use it without being able to
    /// execute.
    pub(super) fn check_privileges(
        &self,
        pinned: &CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<(), DbError> {
        let rights = self.effective_rights();
        if !rights.is_restricted() {
            return Ok(());
        };
        let live = self.engine.inner.catalog.pin();
        let catalog = pinned.with_security_of(&live);
        rights.check_statement(&catalog, parsed, &self.core.language)
    }

    /// Commit the work pending before a definition statement runs.
    ///
    /// This is the one place that decides when DDL commits, and every DDL
    /// entry (a catalog definition, an account statement, a MySQL database
    /// command) orders its stages through it: parse and shape validation, then
    /// session restrictions, then this commit, then the privilege check.
    ///
    /// The resulting order is a syntax error commits nothing, while a privilege
    /// or semantic error has already committed the work before it. It follows
    /// Oracle's documented implicit commit before DDL ("Oracle Database
    /// implicitly commits the current transaction before and after every DDL
    /// statement") and has not been confirmed against a live Oracle run: that
    /// run is outstanding and the order stays provisional until it is made
    /// (the behavior is pinned by
    /// `ddl_refused_for_privilege_still_precommits_in_oracle`).
    /// MySQL implicitly commits before DDL, also when the statement then
    /// fails, as documented.
    pub(super) fn precommit_before_ddl(&mut self, always: bool) -> Result<(), DbError> {
        self.refuse_if_guarded()?;
        if always || self.txn_manager.txn.is_some() {
            self.note(AdmissionEvent::PreCommit);
            self.commit()?;
        }
        // DDL pre-commit policy is recorded through the same transition
        // model (Idle -> Idle, CommitFinished).
        self.txn_manager.txn_scope
            .apply_event(trixdb_core::TxnEvent::DdlPrecommit)?;
        Ok(())
    }

    /// A statement was refused after it had opened the transaction it would
    /// have run in. Remove that transaction again: `SET TRANSACTION` must be
    /// legal next, and nothing was written to it. Settings of the transaction
    /// that were chosen before the statement (`SET TRANSACTION READ ONLY`,
    /// isolation) are kept. A transaction that was open before the statement
    /// is not touched.
    pub(super) fn discard_opened_transaction(&mut self, was_idle: bool) {
        if !was_idle {
            return;
        }
        self.txn_manager.pending_statement_frame = None;
        self.txn_manager.pinned_catalog = None;
        self.txn_manager.pending_stat_churn.clear();
        self.txn_manager.saved_stat_churn = None;
        self.txn_manager.stat_savepoints.clear();
        // A guarded scope was opened by the guard, not by this statement.
        if !self.guarded() {
            self.end_txn_scope();
        }
        if let Some(txn) = self.txn_manager.txn.take() {
            txn.rollback();
        }
    }

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. For a restricted user callers reach it only after the
    /// statement was authorized, so a refused statement leaves no trace.
    pub(super) fn register_namespace(&mut self, _permit: &Permit) -> Result<(), DbError> {
        if self.core.read_only
            || self.core.namespace_ensured.as_deref() == Some(self.core.language.schema.as_str())
        {
            return Ok(());
        }
        if self
            .engine
            .catalog()
            .pin()
            .namespace_user_id(&self.core.language.schema)
            .is_none()
        {
            self.note(AdmissionEvent::NamespaceWrite);
        }
        crate::catalog::ensure_namespace_registered(
            self.engine.storage(),
            self.engine.catalog(),
            &self.core.language.schema,
        )?;
        self.core.namespace_ensured = Some(self.core.language.schema.clone());
        self.refresh_user_id();
        Ok(())
    }

    /// Resolve `UID` for the statement about to run. A principal session keeps
    /// the id it was opened for; other sessions read the id the catalog
    /// registered for their user name, which never changes while it exists.
    pub(crate) fn refresh_user_id(&mut self) {
        self.core.language.user_id = match self.principal_id() {
            Some(id) => id,
            None => self
                .engine
                .inner
                .catalog
                .pin()
                .namespace_user_id(&self.core.language.user)
                .unwrap_or(0),
        };
    }
}

impl super::Session {
    /// Record an admission event (test control, per session).
    #[cfg(feature = "test-support")]
    #[inline]
    pub(super) fn note(&self, event: AdmissionEvent) {
        if let Some(recorder) = &self.admission_recorder {
            recorder.push(event);
        }
    }

    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    pub(super) fn note(&self, _event: AdmissionEvent) {}

    /// Record that `rows` rows of a batch ran on `path` (test control).
    #[cfg(feature = "test-support")]
    #[inline]
    pub(super) fn note_rows(&self, path: BatchPath, rows: u64) {
        if let Some(recorder) = &self.admission_recorder {
            recorder.push_rows(path, rows);
        }
    }

    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    pub(super) fn note_rows(&self, _path: BatchPath, _rows: u64) {}

    /// Install the per-session admission recorder (test control, no global
    /// state).
    #[cfg(feature = "test-support")]
    pub fn set_admission_recorder(&mut self, recorder: Arc<AdmissionRecorder>) {
        self.admission_recorder = Some(recorder);
    }
}
