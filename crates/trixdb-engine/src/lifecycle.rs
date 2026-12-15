//! Explicit session state split, transaction lifecycle state machine, and
//! deterministic pool reset contract (G12).

use std::collections::BTreeMap;

use trixdb_core::{DbError, Dialect, FaultContext, Value};
use trixdb_sql::IsolationLevel;

/// Immutable opening options retained for deterministic pool reset (G12.A/D).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub dialect: Dialect,
    pub schema: String,
    pub user: String,
    pub empty_string_as_null: bool,
    pub autocommit: bool,
    pub read_only: bool,
    pub operator_budget_bytes: u64,
}

impl OpenOptions {
    pub fn oracle(schema: impl Into<String>) -> Self {
        let schema = schema.into();
        Self {
            dialect: Dialect::Oracle,
            user: schema.clone(),
            schema,
            empty_string_as_null: true,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
        }
    }

    pub fn mysql(schema: impl Into<String>) -> Self {
        let schema = schema.into();
        Self {
            dialect: Dialect::MySql,
            user: schema.clone(),
            schema,
            empty_string_as_null: false,
            autocommit: true,
            read_only: false,
            operator_budget_bytes: 1 << 30,
        }
    }
}

/// Mutable per-session language and display settings kept separate from public
/// construction options (G12.A).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LanguageState {
    pub schema: String,
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub user_variables: BTreeMap<String, Value>,
    pub display_params: BTreeMap<String, String>,
}

impl LanguageState {
    pub fn from_open(open: &OpenOptions) -> Self {
        Self {
            schema: open.schema.clone(),
            ..Self::default()
        }
    }
}

/// Previous-statement observable counters and fault context (G12.A, D12).
#[derive(Debug, Clone, Default)]
pub struct LastResult {
    pub last_insert_id: u64,
    pub row_count: i64,
    pub warning_count: u32,
    pub last_fault: Option<FaultContext>,
}

/// Explicit transaction scope distinguishing implicit autocommit vs explicit BEGIN (G12.B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Implicit,
    Explicit,
}

/// Monotonic scope identity issued to an active guarded transaction (G18.C).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u64);

/// Explicit session transaction state machine (G12.B/C/D).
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
    /// Post-commit durable outcome is unknown: refuses all further statements
    /// and prevents pool recycling until reconciled (G12.C).
    InDoubt {
        commit_token: u64,
    },
    /// Permanently invalidated (dropped principal or failed rollback cleanup):
    /// refuses all work and cannot be recycled (G12.C/D).
    Invalidated {
        reason: String,
    },
}

impl TxnState {
    /// Ensure session is eligible for a new statement; refuses `InDoubt` and `Invalidated`.
    pub fn check_usable(&self) -> Result<(), DbError> {
        match self {
            Self::InDoubt { commit_token } => Err(DbError::CommitOutcomeUnknown {
                detail: format!("commit token {commit_token} outcome is unknown; reconcile before retrying"),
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

    /// Transition `Idle` -> `Active` (explicit transaction scope).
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
                "cannot begin an explicit transaction while a transaction is already active".into(),
            )),
            _ => unreachable!("checked by check_usable"),
        }
    }

    /// Transition `Idle` -> `Active` (implicit statement scope).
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

    /// Push a named savepoint onto an active transaction.
    pub fn push_savepoint(&mut self, name: String) -> Result<(), DbError> {
        self.check_usable()?;
        match self {
            Self::Active { savepoints, .. } => {
                savepoints.push(name);
                Ok(())
            }
            _ => Err(DbError::Syntax("no active transaction for savepoint".into())),
        }
    }

    /// Roll back savepoint stack to `name`.
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.check_usable()?;
        match self {
            Self::Active { savepoints, .. } => {
                let pos = savepoints.iter().rposition(|sp| sp == name).ok_or_else(|| {
                    DbError::Rule(trixdb_core::Rule::SavepointNotFound(name.to_string()))
                })?;
                savepoints.truncate(pos + 1);
                Ok(())
            }
            _ => Err(DbError::Rule(trixdb_core::Rule::SavepointNotFound(
                name.to_string(),
            ))),
        }
    }

    /// Enter committing phase once before physical durability settlement.
    pub fn start_commit(&mut self, commit_token: u64) -> Result<(), DbError> {
        self.check_usable()?;
        *self = Self::Committing { commit_token };
        Ok(())
    }

    /// Settle a durable commit cleanly back to `Idle`.
    pub fn settle_commit(&mut self) {
        if matches!(self, Self::Committing { .. } | Self::Active { .. }) {
            *self = Self::Idle;
        }
    }

    /// Mark post-commit ambiguity: session refuses further work and cannot be recycled.
    pub fn mark_in_doubt(&mut self, commit_token: u64) {
        *self = Self::InDoubt { commit_token };
    }

    /// Settle rollback back to `Idle` (unless permanently invalidated).
    pub fn settle_rollback(&mut self) {
        if !matches!(self, Self::Invalidated { .. } | Self::InDoubt { .. }) {
            *self = Self::Idle;
        }
    }

    /// Permanently invalidate the session (e.g. failed cleanup or dropped principal).
    pub fn mark_invalidated(&mut self, reason: impl Into<String>) {
        *self = Self::Invalidated {
            reason: reason.into(),
        };
    }

    /// Whether a connection pool may recycle this session (G12.C/D).
    pub fn is_recyclable(&self) -> bool {
        matches!(self, Self::Idle | Self::Active { .. })
    }

    /// Active explicit scope id, if any.
    pub fn active_scope_id(&self) -> Option<ScopeId> {
        match self {
            Self::Active { scope_id, .. } => Some(*scope_id),
            _ => None,
        }
    }
}
