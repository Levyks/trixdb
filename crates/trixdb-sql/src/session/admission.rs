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
use crate::parser::ParsedStatement;
use crate::rights::{EffectiveRights, RightsContext};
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
pub(crate) struct Permit {
    pub(super) effects: Effects,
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
pub(crate) struct Authorized<'cut> {
    pub(super) effects: Effects,
    pub(super) cut: &'cut CatalogState,
    pub(super) generation: u64,
    pub(super) rights: EffectiveRights,
    /// The live catalog the grants were read from, taken once.
    pub(super) live: Arc<CatalogState>,
    pub(super) context: OnceLock<Arc<RightsContext>>,
    /// The session's sink for `DBMS_OUTPUT` of functions.
    pub(super) output: Arc<crate::rights::FunctionOutput>,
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





