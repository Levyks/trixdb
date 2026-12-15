//! The statement admission boundary (G03).
//!
//! Every statement passes the same stages: classify its [`Effects`], admit it
//! against the session restrictions (`Session::admit`, producing a [`Permit`]),
//! take a catalog cut, authorize it against the current grants on that cut
//! (producing an [`Authorized`]) and only then execute. The two tokens have
//! private fields and are built only in this module, so an execution path that
//! skips a stage does not compile.

use std::sync::{Arc, OnceLock};

use trixdb_core::DbError;

use crate::catalog::CatalogState;
use crate::effects::Effects;
use crate::parser::ParsedStatement;
use super::SessionIdentity;
use crate::rights::{EffectiveRights, RightsContext, RightsSubject};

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
        config: &crate::config::SessionConfig,
        parsed: &ParsedStatement,
    ) -> Result<Self, DbError> {
        let effects = parsed.effects();
        frame.rights.check_restrictions(effects)?;
        crate::rights::refuse_in_trigger(parsed)?;
        frame.rights.check_statement(&frame.security, parsed, config)?;
        let context = OnceLock::new();
        let _ = context.set(Arc::clone(frame));
        Ok(Self {
            effects,
            cut: parent.cut,
            generation: parent.generation,
            rights: frame.rights.clone(),
            live: Arc::clone(&parent.live),
            context,
        })
    }
}


use crate::rights::{read_only_session_error, read_only_transaction_error};

impl super::Session {
    /// Whether the session is a created user checked against its grants.
    #[inline]
    pub(super) fn restricted(&self) -> bool {
        matches!(self.identity, SessionIdentity::Principal(_))
    }

    /// The identity privilege checks are made for: the user name together
    /// with the stable principal id the session was opened for. `None` for
    /// the unrestricted owner.
    #[inline]
    pub(super) fn subject(&self) -> Option<crate::security::Subject<'_>> {
        self.principal_id().map(|id| crate::security::Subject {
            name: &self.config.user,
            id: Some(id),
        })
    }

    /// The principal id of a [`SessionIdentity::Principal`] session.
    #[inline]
    pub(super) fn principal_id(&self) -> Option<u64> {
        match self.identity {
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
        match self.identity {
            SessionIdentity::Owner => true,
            SessionIdentity::Development => self
                .engine
                .inner
                .catalog
                .pin()
                .grantee_id(&self.config.user)
                .is_none(),
            SessionIdentity::Principal(_) => self.subject().is_some_and(|who| {
                who.principal(&self.engine.inner.catalog.pin()).is_some()
            }),
        }
    }

    /// The refusal of every statement and commit of a dead identity.
    pub(super) fn dead_identity_error(&self) -> DbError {
        crate::rights::no_longer_exists(&self.config.user)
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
        let _ = self.rollback();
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
                self.read_only,
                self.txn_read_only,
            ),
        };
        base.with_restrictions(self.read_only, self.txn_read_only)
    }

    /// A stored unit starts running in this session with `rights`: its SQL is
    /// checked against them and its unqualified names resolve in its persisted
    /// definition context (language, schema, captured settings). Only those
    /// fields and the verified rights change; every exit restores them
    /// (G13.B/C).
    pub(super) fn push_frame(&mut self, rights: EffectiveRights) {
        let outer_schema = self.config.schema.clone();
        let outer_dialect = self.config.dialect;
        let outer_empty_string_as_null = self.config.empty_string_as_null;
        let outer_date_format = self.config.date_format.clone();
        let outer_timestamp_format = self.config.timestamp_format.clone();
        let outer_time_zone_minutes = self.config.time_zone_minutes;
        let outer_time_zone_region = self.config.time_zone_region.clone();
        if let Some(definition) = rights.definition() {
            self.config.dialect = definition.dialect;
            self.config.schema = definition.schema.clone();
            self.config.empty_string_as_null = definition.empty_string_as_null;
            self.config.date_format = definition.settings.date_format.clone();
            self.config.timestamp_format = definition.settings.timestamp_format.clone();
            self.config.time_zone_minutes = definition.settings.time_zone_minutes;
            self.config.time_zone_region = definition.settings.time_zone_region.clone();
        } else if let Some(schema) = rights.frame_schema() {
            self.config.schema = schema.to_string();
        }
        self.definer_frames.push(super::DefinerFrame {
            rights,
            outer_schema,
            outer_dialect,
            outer_empty_string_as_null,
            outer_date_format,
            outer_timestamp_format,
            outer_time_zone_minutes,
            outer_time_zone_region,
        });
    }

    /// The innermost stored unit ended.
    pub(super) fn pop_frame(&mut self) {
        self.unwind_frames(self.definer_frames.len().saturating_sub(1));
    }

    /// Drop every frame above `depth`, whatever way they were left, and give
    /// back the language/name scope the session had before the first of them.
    pub(super) fn unwind_frames(&mut self, depth: usize) {
        if self.definer_frames.len() > depth {
            let frame = &self.definer_frames[depth];
            let outer_schema = frame.outer_schema.clone();
            let outer_dialect = frame.outer_dialect;
            let outer_empty_string_as_null = frame.outer_empty_string_as_null;
            let outer_date_format = frame.outer_date_format.clone();
            let outer_timestamp_format = frame.outer_timestamp_format.clone();
            let outer_time_zone_minutes = frame.outer_time_zone_minutes;
            let outer_time_zone_region = frame.outer_time_zone_region.clone();
            self.definer_frames.truncate(depth);
            self.config.schema = outer_schema;
            self.config.dialect = outer_dialect;
            self.config.empty_string_as_null = outer_empty_string_as_null;
            self.config.date_format = outer_date_format;
            self.config.timestamp_format = outer_timestamp_format;
            self.config.time_zone_minutes = outer_time_zone_minutes;
            self.config.time_zone_region = outer_time_zone_region;
        }
    }

    /// Check the session restrictions for a statement with these effects.
    /// Refusal happens before anything else: no commit, namespace write,
    /// transaction, sequence value, lock or rowid.
    #[inline]
    pub(super) fn admit(&self, effects: Effects) -> Result<Permit, DbError> {
        if self.read_only && effects.refused_by_read_only_session() {
            self.note(AdmissionEvent::Denied);
            return Err(read_only_session_error());
        }
        if self.txn_read_only && effects.refused_by_read_only_transaction() {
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
        Arc::new(RightsContext { rights, security })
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
                .check_statement(&context.security, parsed, &self.config)?;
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
        rights.check_statement(&catalog, parsed, &self.config)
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
        if always || self.txn.is_some() {
            self.note(AdmissionEvent::PreCommit);
            self.commit()?;
        }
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
        self.pending_statement_frame = None;
        self.pinned_catalog = None;
        self.pending_stat_churn.clear();
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        self.end_txn_scope();
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
    }

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. For a restricted user callers reach it only after the
    /// statement was authorized, so a refused statement leaves no trace.
    pub(super) fn register_namespace(&mut self, _permit: &Permit) -> Result<(), DbError> {
        if self.read_only || self.namespace_ensured.as_deref() == Some(self.config.schema.as_str()) {
            return Ok(());
        }
        if self
            .engine
            .catalog()
            .pin()
            .namespace_user_id(&self.config.schema)
            .is_none()
        {
            self.note(AdmissionEvent::NamespaceWrite);
        }
        crate::catalog::ensure_namespace_registered(
            self.engine.storage(),
            self.engine.catalog(),
            &self.config.schema,
        )?;
        self.namespace_ensured = Some(self.config.schema.clone());
        Ok(())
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
