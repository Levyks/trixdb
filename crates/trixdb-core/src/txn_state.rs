//! Transaction scope and the session state machine production sessions use.

use crate::{DbError, Dialect};

/// How a transaction reads.
///
/// `ReadCommitted`, the Oracle-dialect default, gives every statement a new
/// snapshot that includes the transaction's own writes. `Snapshot`, the
/// MySQL-dialect default, reads one cut for the whole transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationLevel {
    Snapshot,
    ReadCommitted,
}

impl IsolationLevel {
    /// What a session of `dialect` starts with.
    pub fn default_for(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => Self::ReadCommitted,
            Dialect::MySql => Self::Snapshot,
        }
    }
}

/// Implicit autocommit scope versus an explicit `START TRANSACTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Implicit,
    Explicit,
}

/// Monotonic identity of one active transaction scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u64);

/// Session transaction state. Unknown commit outcome and invalidation refuse
/// further work. Ordinary scope changes do not clear those states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxnState {
    Idle,
    Active {
        scope: Scope,
        scope_id: ScopeId,
        isolation: IsolationLevel,
        read_only: bool,
        savepoints: Vec<String>,
    },
    Committing {
        commit_token: u64,
    },
    InDoubt {
        commit_token: u64,
    },
    Invalidated {
        reason: String,
    },
}

impl TxnState {
    pub fn check_usable(&self) -> Result<(), DbError> {
        match self {
            Self::InDoubt { commit_token } => Err(DbError::CommitOutcomeUnknown {
                detail: format!(
                    "commit token {commit_token} outcome is unknown; reconcile before retrying"
                ),
                batch_id: None,
            }),
            Self::Invalidated { reason } => Err(DbError::RecoveryRequired(format!(
                "session invalidated: {reason}"
            ))),
            Self::Committing { .. } => Err(DbError::Internal(
                "session has an unsettled commit in progress".into(),
            )),
            Self::Idle | Self::Active { .. } => Ok(()),
        }
    }

    pub fn begin_explicit(
        &mut self,
        scope_id: ScopeId,
        isolation: IsolationLevel,
        read_only: bool,
    ) -> Result<(), DbError> {
        self.check_usable()?;
        match self {
            Self::Idle => {
                *self = Self::Active {
                    scope: Scope::Explicit,
                    scope_id,
                    isolation,
                    read_only,
                    savepoints: Vec::new(),
                };
                Ok(())
            }
            Self::Active { .. } => Err(DbError::Syntax(
                "cannot begin an explicit transaction while a transaction is already active"
                    .into(),
            )),
            _ => unreachable!("checked by check_usable"),
        }
    }

    pub fn begin_implicit(
        &mut self,
        scope_id: ScopeId,
        isolation: IsolationLevel,
    ) -> Result<(), DbError> {
        self.check_usable()?;
        if matches!(self, Self::Idle) {
            *self = Self::Active {
                scope: Scope::Implicit,
                scope_id,
                isolation,
                read_only: false,
                savepoints: Vec::new(),
            };
        }
        Ok(())
    }

    pub fn push_savepoint(&mut self, name: String) -> Result<(), DbError> {
        self.check_usable()?;
        let name = name.to_ascii_uppercase();
        match self {
            Self::Active { savepoints, .. } => {
                savepoints.push(name);
                Ok(())
            }
            _ => Err(DbError::Syntax("no active transaction for savepoint".into())),
        }
    }

    fn savepoint_index(savepoints: &[String], name: &str) -> Option<usize> {
        savepoints
            .iter()
            .rposition(|sp| sp.eq_ignore_ascii_case(name))
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.check_usable()?;
        match self {
            Self::Active { savepoints, .. } => {
                let pos = Self::savepoint_index(savepoints, name)
                    .ok_or_else(|| DbError::SavepointMissing(name.to_string()))?;
                savepoints.truncate(pos + 1);
                Ok(())
            }
            _ => Err(DbError::SavepointMissing(name.to_string())),
        }
    }

    /// Drop the named savepoint and every savepoint created after it.
    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.check_usable()?;
        match self {
            Self::Active { savepoints, .. } => {
                let pos = Self::savepoint_index(savepoints, name)
                    .ok_or_else(|| DbError::SavepointMissing(name.to_string()))?;
                savepoints.truncate(pos);
                Ok(())
            }
            _ => Err(DbError::SavepointMissing(name.to_string())),
        }
    }

    pub fn start_commit(&mut self, commit_token: u64) -> Result<(), DbError> {
        self.check_usable()?;
        *self = Self::Committing { commit_token };
        Ok(())
    }

    pub fn settle_commit(&mut self) {
        if matches!(self, Self::Committing { .. } | Self::Active { .. }) {
            *self = Self::Idle;
        }
    }

    pub fn mark_in_doubt(&mut self, commit_token: u64) {
        *self = Self::InDoubt { commit_token };
    }

    pub fn settle_rollback(&mut self) {
        if !matches!(self, Self::Invalidated { .. } | Self::InDoubt { .. }) {
            *self = Self::Idle;
        }
    }

    pub fn mark_invalidated(&mut self, reason: impl Into<String>) {
        *self = Self::Invalidated {
            reason: reason.into(),
        };
    }

    pub fn is_recyclable(&self) -> bool {
        matches!(self, Self::Idle | Self::Active { .. })
    }

    pub fn active_scope_id(&self) -> Option<ScopeId> {
        match self {
            Self::Active { scope_id, .. } => Some(*scope_id),
            _ => None,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn is_explicit(&self) -> bool {
        matches!(
            self,
            Self::Active {
                scope: Scope::Explicit,
                ..
            }
        )
    }
}
