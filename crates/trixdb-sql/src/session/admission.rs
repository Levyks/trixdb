//! The statement admission boundary (G03).
//!
//! Every statement passes the same stages: classify its [`Effects`], admit it
//! against the session restrictions (`Session::admit`, producing a [`Permit`]),
//! take a catalog cut, authorize it against the current grants on that cut
//! (producing an [`Authorized`]) and only then execute. The two tokens have
//! private fields and are built only in this module, so an execution path that
//! skips a stage does not compile.

use trixdb_core::DbError;

use crate::catalog::CatalogState;
use crate::effects::Effects;
use crate::parser::ParsedStatement;
use super::SessionIdentity;

#[cfg(feature = "test-support")]
use std::sync::{Arc, Mutex};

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

/// Per-session event log, installed with `Session::set_admission_recorder`.
/// Absent in production builds: every call site compiles to nothing.
#[cfg(feature = "test-support")]
#[derive(Debug, Default)]
pub struct AdmissionRecorder {
    events: Mutex<Vec<AdmissionEvent>>,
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
pub(super) struct Authorized<'cut> {
    effects: Effects,
    cut: &'cut CatalogState,
    generation: u64,
    read_only: bool,
    txn_read_only: bool,
    /// The stable id of the created user the work runs for; `None` for the
    /// unrestricted owner.
    principal: Option<u64>,
}

impl<'cut> Authorized<'cut> {
    #[inline]
    pub(super) fn effects(&self) -> Effects {
        self.effects
    }

    /// The principal id the work was authorized as; `None` for the owner.
    #[inline]
    pub(super) fn principal(&self) -> Option<u64> {
        self.principal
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

    /// Authorize a nested statement (e.g., from a trigger body or stored
    /// program) inside its parent's transaction and catalog cut.
    /// Nested frames cannot switch off session or transaction read-only
    /// restrictions, and check privileges under `effective_user` when
    /// restricted.
    pub(super) fn authorize_nested(
        parent: &Authorized<'cut>,
        effective_user: &str,
        config: &crate::config::SessionConfig,
        parsed: &ParsedStatement,
    ) -> Result<Self, DbError> {
        let effects = parsed.effects();
        if parent.read_only && effects.refused_by_read_only_session() {
            return Err(read_only_session_error());
        }
        if parent.txn_read_only && effects.refused_by_read_only_transaction() {
            return Err(read_only_transaction_error());
        }
        if let Some(session_principal) = parent.principal {
            let context = crate::config::CreationContext::capture(config);
            // The session's own user is held to its id; a definer or owner the
            // work runs as is known by the name the catalog cut gives it.
            let who = crate::security::Subject {
                name: effective_user,
                id: (effective_user == config.user).then_some(session_principal),
            };
            match &parsed.extension {
                Some(extension) => crate::security::authorize_extension(
                    parent.cut,
                    who,
                    extension,
                    &parsed.original_sql,
                    &context,
                )?,
                None => crate::security::authorize(
                    parent.cut,
                    who,
                    &parsed.statement,
                    &context,
                )?,
            }
        }
        Ok(Self {
            effects,
            cut: parent.cut,
            generation: parent.generation,
            read_only: parent.read_only,
            txn_read_only: parent.txn_read_only,
            principal: parent.principal,
        })
    }
}

pub(super) fn statistics_denied(schema: &str, name: &str) -> DbError {
    DbError::Oracle {
        code: 20000,
        message: format!(
            "Unable to analyze TABLE \"{schema}\".\"{name}\", insufficient privileges or does not exist"
        ),
    }
}

fn read_only_session_error() -> DbError {
    DbError::InsufficientPrivileges("connection is read-only".into())
}

fn read_only_transaction_error() -> DbError {
    DbError::Oracle {
        code: 1456,
        message: "may not perform insert/delete/update operation inside a READ ONLY transaction"
            .into(),
    }
}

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
        DbError::InsufficientPrivileges(format!(
            "user {} no longer exists or is no longer the account this session was opened for",
            self.config.user
        ))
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

    /// What the session's user may do on `cut`. This is the one live lookup
    /// of the session's identity: it fails when the user was dropped, even
    /// when someone created another user with the same name since, because
    /// the principal id must still be the one the session was opened for.
    pub(super) fn live_access<'c>(
        &'c self,
        cut: &'c CatalogState,
    ) -> Result<crate::security::Access<'c>, DbError> {
        self.subject()
            .and_then(|who| crate::security::Access::of_subject(cut, who))
            .ok_or_else(|| {
                DbError::InsufficientPrivileges(format!(
                    "user {} no longer exists",
                    self.config.user
                ))
            })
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

    /// Check the statement against the current grants on `cut` and issue the
    /// token execution requires.
    pub(super) fn authorize<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<Authorized<'cut>, DbError> {
        self.check_privileges(cut, parsed)?;
        self.note(AdmissionEvent::Authorized);
        Ok(Authorized {
            effects: permit.effects,
            cut,
            generation: cut.generation(),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
            principal: self.principal_id(),
        })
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
        if self.restricted() {
            let access = self.live_access(cut)?;
            if let Some(privilege) = privilege
                && !access.has_system(privilege)
            {
                return Err(DbError::InsufficientPrivileges(privilege.to_string()));
            }
        }
        self.note(AdmissionEvent::Authorized);
        Ok(Authorized {
            effects: permit.effects,
            cut,
            generation: cut.generation(),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
            principal: self.principal_id(),
        })
    }

    /// The token for `DBMS_STATS` on `schema`: the owner or `ANALYZE ANY`.
    /// Statistics are published in memory and nothing is written to storage,
    /// so read-only sessions may gather them.
    pub(super) fn authorize_statistics<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        schema: &str,
        name: &str,
    ) -> Result<Authorized<'cut>, DbError> {
        let allowed = !self.restricted() || schema == self.config.user || {
            let live = self.engine.inner.catalog.pin();
            self.live_access(&live)
                .is_ok_and(|access| access.has_system("ANALYZE ANY"))
        };
        if !allowed {
            return Err(statistics_denied(schema, name));
        }
        self.note(AdmissionEvent::Authorized);
        Ok(Authorized {
            effects: permit.effects,
            cut,
            generation: cut.generation(),
            read_only: self.read_only,
            txn_read_only: self.txn_read_only,
            principal: self.principal_id(),
        })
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
        let Some(who) = self.subject() else {
            return Ok(());
        };
        let live = self.engine.inner.catalog.pin();
        let catalog = pinned.with_security_of(&live);
        if parsed.account.is_some() {
            // Which account change the user may make is decided by the account
            // module under the same exclusive schema admission; here only the
            // principal must still exist.
            return self.live_access(&catalog).map(|_| ());
        }
        let context = crate::config::CreationContext::capture(&self.config);
        match &parsed.extension {
            Some(extension) => crate::security::authorize_extension(
                &catalog,
                who,
                extension,
                &parsed.original_sql,
                &context,
            ),
            None => crate::security::authorize(
                &catalog,
                who,
                &parsed.statement,
                &context,
            ),
        }
    }

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. For a restricted user callers reach it only after the
    /// statement was authorized, so a refused statement leaves no trace.
    pub(super) fn register_namespace(&mut self, _permit: &Permit) -> Result<(), DbError> {
        if self.namespace_ensured || self.read_only {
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
        self.namespace_ensured = true;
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

    /// Install the per-session admission recorder (test control, no global
    /// state).
    #[cfg(feature = "test-support")]
    pub fn set_admission_recorder(&mut self, recorder: Arc<AdmissionRecorder>) {
        self.admission_recorder = Some(recorder);
    }
}
