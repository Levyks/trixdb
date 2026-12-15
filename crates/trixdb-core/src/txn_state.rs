//! Transaction scope and the authoritative session state machine (G12.B).
//!
//! Production sessions drive every scope transition through [`TxnState`].
//! The table at the bottom of this file is the written contract; the tests
//! compare [`TxnState::apply_event`] against it for every state/event pair.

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

/// Which cut an active transaction holds for reads.
///
/// `ReadCommitted` refreshes on StatementStart while keeping own writes;
/// `Snapshot` holds the transaction cut. Held cursors are outside this state
/// and keep their own frozen generation, never the session's next cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveCut {
    Statement,
    Transaction,
}

impl ActiveCut {
    pub fn for_isolation(isolation: IsolationLevel) -> Self {
        match isolation {
            IsolationLevel::ReadCommitted => Self::Statement,
            IsolationLevel::Snapshot => Self::Transaction,
        }
    }
}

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
        cut: ActiveCut,
        savepoints: Vec<String>,
    },
    Committing {
        commit_token: u64,
    },
    InDoubt {
        commit_token: u64,
        batch_id: Option<u64>,
    },
    Invalidated {
        reason: String,
    },
}

/// One session transaction event. Transaction-control, statement boundaries
/// and DDL pre/post commit policy all express their effect through this enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxnEvent {
    BeginImplicit {
        scope_id: ScopeId,
        isolation: IsolationLevel,
    },
    BeginExplicit {
        scope_id: ScopeId,
        isolation: IsolationLevel,
        read_only: bool,
    },
    /// Statement boundary: READ COMMITTED refreshes its statement cut and
    /// keeps own writes; snapshot isolation holds its transaction cut.
    StatementStart,
    /// A failed statement undoes only its own row effects/locks/pending
    /// stats/temp; an explicit or implicit caller scope stays active.
    StatementFailed,
    Savepoint(String),
    RollbackToSavepoint(String),
    ReleaseSavepoint(String),
    /// DDL pre-commit policy commits preceding user work before the private
    /// DDL statement transaction opens.
    DdlPrecommit,
    /// DDL post-commit policy settles the private DDL transaction.
    DdlPostcommit,
    CommitStart {
        commit_token: u64,
    },
    CommitSettled,
    CommitRolledBack,
    CommitOutcomeUnknown {
        commit_token: u64,
        batch_id: Option<u64>,
    },
    Rollback,
    Invalidate {
        reason: String,
    },
    Reset,
}

/// Coarse state class used by the data transition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    Idle,
    Implicit,
    Explicit,
    Committing,
    InDoubt,
    Invalidated,
}

/// Coarse event class used by the data transition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    BeginImplicit,
    BeginExplicit,
    StatementStart,
    StatementFailed,
    Savepoint,
    RollbackToSavepoint,
    ReleaseSavepoint,
    DdlPrecommit,
    DdlPostcommit,
    CommitStart,
    CommitSettled,
    CommitRolledBack,
    CommitOutcomeUnknown,
    Rollback,
    Invalidate,
    Reset,
}

/// Observable effect of a transition beyond the resulting state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionEffect {
    None,
    OpenImplicitScope,
    OpenExplicitScope,
    RefreshStatementCut,
    CommitFinished,
    CommitAccepted,
    FenceInDoubt,
    FenceInvalidated,
    ScopeDiscarded,
    SavepointPushed,
    SavepointTruncated,
    ResetToIdle,
}

/// One row of the written transaction transition contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionRow {
    pub from: StateKind,
    pub event: EventKind,
    pub to: StateKind,
    pub effect: TransitionEffect,
    pub allowed: bool,
}

const fn allowed(
    from: StateKind,
    event: EventKind,
    to: StateKind,
    effect: TransitionEffect,
) -> TransitionRow {
    TransitionRow {
        from,
        event,
        to,
        effect,
        allowed: true,
    }
}

const fn refused(from: StateKind, event: EventKind) -> TransitionRow {
    TransitionRow {
        from,
        event,
        to: from,
        effect: TransitionEffect::None,
        allowed: false,
    }
}

impl TxnState {
    pub fn kind(&self) -> StateKind {
        match self {
            Self::Idle => StateKind::Idle,
            Self::Active {
                scope: Scope::Implicit,
                ..
            } => StateKind::Implicit,
            Self::Active {
                scope: Scope::Explicit,
                ..
            } => StateKind::Explicit,
            Self::Committing { .. } => StateKind::Committing,
            Self::InDoubt { .. } => StateKind::InDoubt,
            Self::Invalidated { .. } => StateKind::Invalidated,
        }
    }

    pub fn check_usable(&self) -> Result<(), DbError> {
        match self {
            Self::InDoubt {
                commit_token,
                batch_id,
            } => Err(DbError::CommitOutcomeUnknown {
                detail: format!(
                    "commit token {commit_token} outcome is unknown; reconcile before retrying"
                ),
                batch_id: *batch_id,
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
        self.apply_event(TxnEvent::BeginExplicit {
            scope_id,
            isolation,
            read_only,
        })
        .map(|_| ())
    }

    pub fn begin_implicit(
        &mut self,
        scope_id: ScopeId,
        isolation: IsolationLevel,
    ) -> Result<(), DbError> {
        self.apply_event(TxnEvent::BeginImplicit {
            scope_id,
            isolation,
        })
        .map(|_| ())
    }

    pub fn push_savepoint(&mut self, name: String) -> Result<(), DbError> {
        self.apply_event(TxnEvent::Savepoint(name)).map(|_| ())
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.apply_event(TxnEvent::RollbackToSavepoint(name.to_string()))
            .map(|_| ())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.apply_event(TxnEvent::ReleaseSavepoint(name.to_string()))
            .map(|_| ())
    }

    pub fn start_commit(&mut self, commit_token: u64) -> Result<(), DbError> {
        self.apply_event(TxnEvent::CommitStart { commit_token })
            .map(|_| ())
    }

    pub fn settle_commit(&mut self) {
        if matches!(self, Self::Committing { .. } | Self::Active { .. }) {
            let _ = self.apply_event(TxnEvent::CommitSettled);
        }
    }

    pub fn mark_in_doubt(&mut self, commit_token: u64) {
        self.mark_in_doubt_with(commit_token, None);
    }

    pub fn mark_in_doubt_with(&mut self, commit_token: u64, batch_id: Option<u64>) {
        let _ = self.apply_event(TxnEvent::CommitOutcomeUnknown {
            commit_token,
            batch_id,
        });
    }

    pub fn settle_rollback(&mut self) {
        if !matches!(self, Self::Invalidated { .. } | Self::InDoubt { .. }) {
            let _ = self.apply_event(TxnEvent::Rollback);
        }
    }

    pub fn mark_invalidated(&mut self, reason: impl Into<String>) {
        let _ = self.apply_event(TxnEvent::Invalidate {
            reason: reason.into(),
        });
    }

    /// The batch id of an unknown commit outcome, when one was recorded.
    pub fn in_doubt_batch(&self) -> Option<Option<u64>> {
        match self {
            Self::InDoubt { batch_id, .. } => Some(*batch_id),
            _ => None,
        }
    }

    /// Whether the session can never be recycled or continued.
    pub fn is_fenced(&self) -> bool {
        matches!(self, Self::InDoubt { .. } | Self::Invalidated { .. })
    }

    /// Whether a failed statement or rollback may clear it.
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

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn is_committing(&self) -> bool {
        matches!(self, Self::Committing { .. })
    }

    pub fn active_cut(&self) -> Option<ActiveCut> {
        match self {
            Self::Active { cut, .. } => Some(*cut),
            _ => None,
        }
    }

    pub fn isolation(&self) -> Option<IsolationLevel> {
        match self {
            Self::Active { isolation, .. } => Some(*isolation),
            _ => None,
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::Active { read_only: true, .. })
    }

    pub fn savepoints(&self) -> &[String] {
        match self {
            Self::Active { savepoints, .. } => savepoints,
            _ => &[],
        }
    }

    /// Apply one event. This is the only place production state transitions
    /// are decided; `transition_table()` documents the accepted cases.
    pub fn apply_event(&mut self, event: TxnEvent) -> Result<TransitionEffect, DbError> {
        if matches!(self, Self::InDoubt { .. } | Self::Invalidated { .. }) {
            return Err(self.check_usable().expect_err("fenced state"));
        }
        match &event {
            TxnEvent::CommitOutcomeUnknown {
                commit_token,
                batch_id,
            } => {
                let (commit_token, batch_id) = (*commit_token, *batch_id);
                *self = Self::InDoubt {
                    commit_token,
                    batch_id,
                };
                return Ok(TransitionEffect::FenceInDoubt);
            }
            TxnEvent::Invalidate { reason } => {
                let reason = reason.clone();
                *self = Self::Invalidated { reason };
                return Ok(TransitionEffect::FenceInvalidated);
            }
            _ => {}
        }
        if matches!(self, Self::Committing { .. })
            && !matches!(
                event,
                TxnEvent::CommitSettled | TxnEvent::CommitRolledBack | TxnEvent::Rollback
            )
        {
            return Err(self.check_usable().expect_err("unsettled commit"));
        }
        match event {
            TxnEvent::BeginImplicit {
                scope_id,
                isolation,
            } => {
                if matches!(self, Self::Idle) {
                    *self = Self::Active {
                        scope: Scope::Implicit,
                        scope_id,
                        isolation,
                        read_only: false,
                        cut: ActiveCut::for_isolation(isolation),
                        savepoints: Vec::new(),
                    };
                    Ok(TransitionEffect::OpenImplicitScope)
                } else {
                    // Joining the active scope is the implicit statement rule.
                    Ok(TransitionEffect::None)
                }
            }
            TxnEvent::BeginExplicit {
                scope_id,
                isolation,
                read_only,
            } => match self {
                Self::Idle => {
                    *self = Self::Active {
                        scope: Scope::Explicit,
                        scope_id,
                        isolation,
                        read_only,
                        cut: ActiveCut::for_isolation(isolation),
                        savepoints: Vec::new(),
                    };
                    Ok(TransitionEffect::OpenExplicitScope)
                }
                Self::Active { .. } => Err(DbError::Syntax(
                    "cannot begin an explicit transaction while a transaction is already active"
                        .into(),
                )),
                _ => unreachable!("fenced states handled above"),
            },
            TxnEvent::StatementStart => Ok(match self {
                Self::Active {
                    isolation: IsolationLevel::ReadCommitted,
                    cut,
                    ..
                } => {
                    *cut = ActiveCut::Statement;
                    TransitionEffect::RefreshStatementCut
                }
                _ => TransitionEffect::None,
            }),
            TxnEvent::StatementFailed => Ok(TransitionEffect::None),
            TxnEvent::Savepoint(name) => match self {
                Self::Active { savepoints, .. } => {
                    savepoints.push(name.to_ascii_uppercase());
                    Ok(TransitionEffect::SavepointPushed)
                }
                _ => Err(DbError::Syntax("no active transaction for savepoint".into())),
            },
            TxnEvent::RollbackToSavepoint(name) => match self {
                Self::Active { savepoints, .. } => {
                    let pos = Self::savepoint_index(savepoints, &name)
                        .ok_or_else(|| DbError::SavepointMissing(name.clone()))?;
                    savepoints.truncate(pos + 1);
                    Ok(TransitionEffect::SavepointTruncated)
                }
                _ => Err(DbError::SavepointMissing(name)),
            },
            TxnEvent::ReleaseSavepoint(name) => match self {
                Self::Active { savepoints, .. } => {
                    let pos = Self::savepoint_index(savepoints, &name)
                        .ok_or_else(|| DbError::SavepointMissing(name.clone()))?;
                    savepoints.truncate(pos);
                    Ok(TransitionEffect::SavepointTruncated)
                }
                _ => Err(DbError::SavepointMissing(name)),
            },
            TxnEvent::DdlPrecommit => {
                // Oracle/MySQL implicit pre-DDL commit finishes active work.
                if matches!(self, Self::Active { .. } | Self::Idle) {
                    *self = Self::Idle;
                    Ok(TransitionEffect::CommitFinished)
                } else {
                    unreachable!("fenced states handled above")
                }
            }
            TxnEvent::DdlPostcommit => {
                if matches!(self, Self::Active { .. } | Self::Idle) {
                    *self = Self::Idle;
                    Ok(TransitionEffect::CommitFinished)
                } else {
                    unreachable!("fenced states handled above")
                }
            }
            TxnEvent::CommitStart { commit_token } => {
                if matches!(self, Self::Active { .. }) {
                    *self = Self::Committing { commit_token };
                    Ok(TransitionEffect::CommitAccepted)
                } else {
                    // COMMIT with no active transaction still ends Idle scope.
                    Ok(TransitionEffect::None)
                }
            }
            TxnEvent::CommitSettled => {
                if matches!(self, Self::Committing { .. } | Self::Active { .. }) {
                    *self = Self::Idle;
                    Ok(TransitionEffect::CommitFinished)
                } else {
                    Ok(TransitionEffect::None)
                }
            }
            TxnEvent::CommitRolledBack => {
                *self = Self::Idle;
                Ok(TransitionEffect::ScopeDiscarded)
            }
            TxnEvent::Rollback => {
                if matches!(self, Self::Idle | Self::Active { .. } | Self::Committing { .. }) {
                    *self = Self::Idle;
                }
                Ok(TransitionEffect::ScopeDiscarded)
            }
            TxnEvent::Reset => {
                *self = Self::Idle;
                Ok(TransitionEffect::ResetToIdle)
            }
            TxnEvent::CommitOutcomeUnknown { .. } | TxnEvent::Invalidate { .. } => {
                unreachable!("handled before fenced-state check")
            }
        }
    }

    fn savepoint_index(savepoints: &[String], name: &str) -> Option<usize> {
        savepoints
            .iter()
            .rposition(|sp| sp.eq_ignore_ascii_case(name))
    }
}

/// The written transition contract (G12.B). Tests check every state against
/// every event using this table as the independent model.
pub fn transition_table() -> Vec<TransitionRow> {
    use EventKind::*;
    use StateKind::*;
    use TransitionEffect::*;
    let mut table = Vec::new();
    for state in [Idle, Implicit, Explicit] {
        for event in [StatementStart, StatementFailed, Rollback, Reset] {
            let to = if event == Reset { Idle } else { state };
            let effect = match (state, event) {
                (Implicit, StatementStart) | (Explicit, StatementStart) => RefreshStatementCut,
                (_, Rollback) => ScopeDiscarded,
                (_, Reset) => ResetToIdle,
                _ => None,
            };
            table.push(allowed(state, event, to, effect));
        }
    }
    table.push(allowed(
        Idle,
        BeginImplicit,
        Implicit,
        OpenImplicitScope,
    ));
    table.push(allowed(Idle, BeginExplicit, Explicit, OpenExplicitScope));
    table.push(refused(Implicit, BeginExplicit));
    table.push(refused(Explicit, BeginExplicit));
    for state in [Implicit, Explicit] {
        table.push(allowed(state, Savepoint, state, SavepointPushed));
        table.push(allowed(
            state,
            RollbackToSavepoint,
            state,
            SavepointTruncated,
        ));
        table.push(allowed(state, ReleaseSavepoint, state, SavepointTruncated));
        table.push(allowed(state, CommitStart, Committing, CommitAccepted));
        table.push(allowed(state, DdlPrecommit, Idle, CommitFinished));
        table.push(allowed(state, DdlPostcommit, Idle, CommitFinished));
        table.push(allowed(
            state,
            CommitOutcomeUnknown,
            InDoubt,
            FenceInDoubt,
        ));
        table.push(allowed(state, Invalidate, Invalidated, FenceInvalidated));
    }
    for event in [Savepoint, RollbackToSavepoint, ReleaseSavepoint] {
        table.push(refused(Idle, event));
    }
    table.push(allowed(Idle, DdlPrecommit, Idle, CommitFinished));
    table.push(allowed(Idle, DdlPostcommit, Idle, CommitFinished));
    // The implicit case is an implicit-scope join, modelled as a no-op.
    table.push(allowed(Explicit, BeginImplicit, Explicit, None));
    table.push(allowed(Implicit, BeginImplicit, Implicit, None));
    table.push(allowed(Idle, CommitStart, Idle, None));
    table.push(allowed(Idle, CommitSettled, Idle, None));
    table.push(allowed(Idle, CommitRolledBack, Idle, ScopeDiscarded));
    table.push(allowed(Idle, CommitOutcomeUnknown, InDoubt, FenceInDoubt));
    table.push(allowed(Idle, Invalidate, Invalidated, FenceInvalidated));
    for from in [Committing] {
        table.push(allowed(from, CommitSettled, Idle, CommitFinished));
        table.push(allowed(from, CommitRolledBack, Idle, ScopeDiscarded));
        table.push(allowed(from, Rollback, Idle, ScopeDiscarded));
        table.push(allowed(from, CommitOutcomeUnknown, InDoubt, FenceInDoubt));
        table.push(allowed(from, Invalidate, Invalidated, FenceInvalidated));
        for event in [
            BeginImplicit,
            BeginExplicit,
            StatementStart,
            StatementFailed,
            Savepoint,
            RollbackToSavepoint,
            ReleaseSavepoint,
            CommitStart,
            DdlPrecommit,
            DdlPostcommit,
            Reset,
        ] {
            table.push(refused(from, event));
        }
    }
    for from in [InDoubt, Invalidated] {
        for event in all_event_kinds() {
            table.push(refused(from, event));
        }
    }
    table
}

fn all_event_kinds() -> [EventKind; 16] {
    use EventKind::*;
    [
        BeginImplicit,
        BeginExplicit,
        StatementStart,
        StatementFailed,
        Savepoint,
        RollbackToSavepoint,
        ReleaseSavepoint,
        DdlPrecommit,
        DdlPostcommit,
        CommitStart,
        CommitSettled,
        CommitRolledBack,
        CommitOutcomeUnknown,
        Rollback,
        Invalidate,
        Reset,
    ]
}

impl TxnEvent {
    pub fn kind(&self) -> EventKind {
        match self {
            Self::BeginImplicit { .. } => EventKind::BeginImplicit,
            Self::BeginExplicit { .. } => EventKind::BeginExplicit,
            Self::StatementStart => EventKind::StatementStart,
            Self::StatementFailed => EventKind::StatementFailed,
            Self::Savepoint(_) => EventKind::Savepoint,
            Self::RollbackToSavepoint(_) => EventKind::RollbackToSavepoint,
            Self::ReleaseSavepoint(_) => EventKind::ReleaseSavepoint,
            Self::DdlPrecommit => EventKind::DdlPrecommit,
            Self::DdlPostcommit => EventKind::DdlPostcommit,
            Self::CommitStart { .. } => EventKind::CommitStart,
            Self::CommitSettled => EventKind::CommitSettled,
            Self::CommitRolledBack => EventKind::CommitRolledBack,
            Self::CommitOutcomeUnknown { .. } => EventKind::CommitOutcomeUnknown,
            Self::Rollback => EventKind::Rollback,
            Self::Invalidate { .. } => EventKind::Invalidate,
            Self::Reset => EventKind::Reset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state(kind: StateKind) -> TxnState {
        match kind {
            StateKind::Idle => TxnState::Idle,
            StateKind::Implicit => TxnState::Active {
                scope: Scope::Implicit,
                scope_id: ScopeId(1),
                isolation: IsolationLevel::ReadCommitted,
                read_only: false,
                cut: ActiveCut::Statement,
                savepoints: vec!["SP".into()],
            },
            StateKind::Explicit => TxnState::Active {
                scope: Scope::Explicit,
                scope_id: ScopeId(2),
                isolation: IsolationLevel::ReadCommitted,
                read_only: false,
                cut: ActiveCut::Statement,
                savepoints: vec!["SP".into()],
            },
            StateKind::Committing => TxnState::Committing { commit_token: 9 },
            StateKind::InDoubt => TxnState::InDoubt {
                commit_token: 9,
                batch_id: Some(3),
            },
            StateKind::Invalidated => TxnState::Invalidated {
                reason: "unknown".into(),
            },
        }
    }

    fn sample_event(kind: EventKind) -> TxnEvent {
        match kind {
            EventKind::BeginImplicit => TxnEvent::BeginImplicit {
                scope_id: ScopeId(3),
                isolation: IsolationLevel::ReadCommitted,
            },
            EventKind::BeginExplicit => TxnEvent::BeginExplicit {
                scope_id: ScopeId(4),
                isolation: IsolationLevel::Snapshot,
                read_only: false,
            },
            EventKind::StatementStart => TxnEvent::StatementStart,
            EventKind::StatementFailed => TxnEvent::StatementFailed,
            EventKind::Savepoint => TxnEvent::Savepoint("S".into()),
            EventKind::RollbackToSavepoint => TxnEvent::RollbackToSavepoint("SP".into()),
            EventKind::ReleaseSavepoint => TxnEvent::ReleaseSavepoint("SP".into()),
            EventKind::DdlPrecommit => TxnEvent::DdlPrecommit,
            EventKind::DdlPostcommit => TxnEvent::DdlPostcommit,
            EventKind::CommitStart => TxnEvent::CommitStart { commit_token: 10 },
            EventKind::CommitSettled => TxnEvent::CommitSettled,
            EventKind::CommitRolledBack => TxnEvent::CommitRolledBack,
            EventKind::CommitOutcomeUnknown => TxnEvent::CommitOutcomeUnknown {
                commit_token: 11,
                batch_id: None,
            },
            EventKind::Rollback => TxnEvent::Rollback,
            EventKind::Invalidate => TxnEvent::Invalidate {
                reason: "fenced".into(),
            },
            EventKind::Reset => TxnEvent::Reset,
        }
    }

    #[test]
    fn transition_table_matches_event_machine_for_every_state_and_event() {
        let table = transition_table();
        for from in [
            StateKind::Idle,
            StateKind::Implicit,
            StateKind::Explicit,
            StateKind::Committing,
            StateKind::InDoubt,
            StateKind::Invalidated,
        ] {
            for event in all_event_kinds() {
                let row = table
                    .iter()
                    .find(|row| row.from == from && row.event == event)
                    .unwrap_or_else(|| panic!("table missing {from:?}/{event:?}"));
                let mut state = sample_state(from);
                let result = state.apply_event(sample_event(event));
                match (row.allowed, result) {
                    (true, Ok(effect)) => {
                        assert_eq!(state.kind(), row.to, "{from:?} --{event:?}--> state");
                        assert_eq!(effect, row.effect, "{from:?} --{event:?}--> effect");
                    }
                    (false, Err(_)) => assert_eq!(state, sample_state(from)),
                    (expected, actual) => {
                        panic!("{from:?} --{event:?}--> expected allowed={expected}, got {actual:?}")
                    }
                }
            }
        }
    }
}
