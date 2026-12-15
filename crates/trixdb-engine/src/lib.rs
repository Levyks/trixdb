//! Session state machine, explicit transaction lifecycle, closed frontend
//! dispatch, and nested definition invocation (G12, G13, G14).

use trixdb_catalog::Definition;
use trixdb_core::diagnostic::{CommitToken, Condition, Diagnostic, Fault, Phase};
use trixdb_dialect_mysql::MySqlProfile;
use trixdb_dialect_oracle::OracleProfile;

/// Closed SQL frontend dispatch (G14): no dynamic per-row dialect callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frontend {
    Oracle(OracleProfile),
    MySql(MySqlProfile),
}

impl Frontend {
    /// Render a semantic [`Fault`] into this frontend's independent [`Diagnostic`] (G09).
    pub fn render_fault(&self, fault: &Fault) -> Diagnostic {
        match self {
            Frontend::Oracle(_) => trixdb_dialect_oracle::render_diagnostic(fault),
            Frontend::MySql(_) => trixdb_dialect_mysql::render_diagnostic(fault),
        }
    }
}

/// Transaction scope distinguishing autocommit/implicit vs explicit BEGIN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnScope {
    Implicit,
    Explicit,
}

/// Reason a session was permanently invalidated and cannot be recycled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidatedReason {
    DroppedPrincipal,
    FatalCleanupFailure(String),
    Closed,
}

/// Explicit session transaction state machine (G12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxnState {
    Idle,
    Active {
        scope: TxnScope,
        read_only: bool,
        savepoints: Vec<String>,
    },
    Committing,
    /// Post-commit ambiguity: refuses further work until explicitly reconciled.
    InDoubt(CommitToken),
    /// Permanently invalidated: cannot be recycled by a connection pool.
    Invalidated(InvalidatedReason),
}

impl TxnState {
    pub fn begin_explicit(&mut self, read_only: bool) -> Result<(), Fault> {
        match self {
            TxnState::Idle => {
                *self = TxnState::Active {
                    scope: TxnScope::Explicit,
                    read_only,
                    savepoints: Vec::new(),
                };
                Ok(())
            }
            TxnState::InDoubt(token) => Err(Fault::new(
                Condition::CommitUnknown(*token),
                Phase::Execute,
            )),
            TxnState::Invalidated(reason) => Err(Fault::new(
                Condition::Internal {
                    detail: format!("session invalidated: {reason:?}"),
                },
                Phase::Execute,
            )),
            TxnState::Active { .. } | TxnState::Committing => Err(Fault::new(
                Condition::Syntax {
                    detail: "transaction already active".into(),
                },
                Phase::Execute,
            )),
        }
    }

    pub fn mark_in_doubt(&mut self, token: CommitToken) {
        *self = TxnState::InDoubt(token);
    }

    pub fn settle_commit(&mut self) {
        *self = TxnState::Idle;
    }

    pub fn settle_rollback(&mut self) {
        if !matches!(self, TxnState::Invalidated(_)) {
            *self = TxnState::Idle;
        }
    }

    pub fn is_recyclable(&self) -> bool {
        !matches!(self, TxnState::InDoubt(_) | TxnState::Invalidated(_))
    }
}

/// Immutable initial options used to deterministically reset pooled sessions (G12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub frontend: Frontend,
    pub schema: String,
    pub read_only: bool,
}

/// Nested execution invocation frame for stored definitions (G13).
/// Retains parent snapshot/cancellation while switching language and rights.
#[derive(Debug)]
pub struct Invocation<'a> {
    pub definition: &'a Definition,
    pub caller_user: &'a str,
    pub effective_user: &'a str,
    pub depth: u32,
}
