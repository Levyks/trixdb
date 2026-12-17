//! Engine-owned transaction state, statement repair, scope transitions and
//! savepoint bookkeeping.
//!
//! SQL sessions carry a [`TransactionManager`] and no longer own transaction
//! snapshots, scope epochs, savepoints, undo tokens, commit waiters or pending
//! statistic churn. Commit/publication policy remains in the storage
//! coordinator; this module owns the session-side transaction lifecycle.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use trixdb_catalog::CatalogState;
use trixdb_core::{DbError, IsolationLevel, ScopeId, TxnEvent, TxnState};
use trixdb_storage::{CommitWaiter, StatementFrameToken, Storage, Transaction};

fn invalidated_session_error(batch_id: Option<u64>) -> DbError {
    DbError::SessionInvalidated {
        batch_id,
        cause: "an earlier commit's outcome is unknown; reopen the session and reconcile".into(),
    }
}

/// What a successful commit established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitSettlement {
    /// False for in-memory storage and for relaxed redb durability.
    pub durable: bool,
}

/// Session-owned state of one connection's transaction lifecycle.
pub struct TransactionManager {
    pub txn_scope: TxnState,
    pub scope_seq: u64,
    pub guard_scope: Option<ScopeId>,
    pub txn: Option<Transaction>,
    pub pending_statement_frame: Option<StatementFrameToken>,
    pub poisoned: bool,
    pub ddl_private_txn: bool,
    pub pending_commit: Option<CommitWaiter>,
    pub batch_scope: Option<StatementFrameToken>,
    pub pinned_catalog: Option<Arc<CatalogState>>,
    pub txn_generation: u64,
    pub pending_stat_churn: BTreeMap<u32, u64>,
    pub saved_stat_churn: Option<BTreeMap<u32, u64>>,
    pub stat_savepoints: Vec<(String, BTreeMap<u32, u64>)>,
    pub session_isolation: IsolationLevel,
    pub txn_isolation: Option<IsolationLevel>,
    /// The access mode chosen for this transaction; `None` takes the session's.
    pub txn_read_only: Option<bool>,
    pub session_read_only: bool,
    /// What plain reads of a `REPEATABLE READ` transaction see.
    pub read_view: Option<ReadView>,
}

/// The committed state plain reads of one transaction keep.
#[derive(Clone)]
pub struct ReadView {
    txn: u64,
    pub view: trixdb_storage::FrozenReadView,
    pub catalog: Arc<CatalogState>,
    pub generation: u64,
}

impl TransactionManager {
    pub fn new(session_isolation: IsolationLevel, closed: bool) -> Self {
        Self {
            txn_scope: if closed {
                TxnState::Invalidated {
                    reason: "database has been shut down".into(),
                }
            } else {
                TxnState::Idle
            },
            scope_seq: 0,
            guard_scope: None,
            txn: None,
            pending_statement_frame: None,
            poisoned: false,
            ddl_private_txn: false,
            pending_commit: None,
            batch_scope: None,
            pinned_catalog: None,
            txn_generation: 0,
            pending_stat_churn: BTreeMap::new(),
            saved_stat_churn: None,
            stat_savepoints: Vec::new(),
            session_isolation,
            txn_isolation: None,
            txn_read_only: None,
            session_read_only: false,
            read_view: None,
        }
    }

    /// Whether the transaction may not change data.
    pub fn read_only(&self) -> bool {
        self.txn_read_only.unwrap_or(self.session_read_only)
    }

    /// The view the running transaction has taken, if it has.
    pub fn current_read_view(&self) -> Option<&ReadView> {
        let running = self.txn.as_ref()?.txn_id();
        self.read_view.as_ref().filter(|view| view.txn == running)
    }

    /// Make what the transaction sees now the view of its plain reads.
    pub fn take_read_view(&mut self) {
        if self.current_read_view().is_none()
            && let (Some(txn), Some(catalog)) = (&self.txn, &self.pinned_catalog)
        {
            self.read_view = Some(ReadView {
                txn: txn.txn_id(),
                view: trixdb_storage::FrozenReadView::capture(txn),
                catalog: Arc::clone(catalog),
                generation: self.txn_generation,
            });
        }
    }

    #[inline]
    pub fn effective_isolation(&self) -> IsolationLevel {
        self.txn_isolation.unwrap_or(self.session_isolation)
    }

    /// Begin a transaction snapshot and capture the catalog generation in the
    /// same publication gate. Returns `true` when a new transaction was begun.
    pub fn begin_transaction(
        &mut self,
        storage: &Storage,
        catalog: &Arc<trixdb_catalog::Catalog>,
        schema_generation: &Arc<AtomicU64>,
    ) -> Result<bool, DbError> {
        if self.txn.is_some() {
            return Ok(false);
        }
        let catalog = Arc::clone(catalog);
        let generation = Arc::clone(schema_generation);
        let (txn, (pinned, captured_generation)) =
            storage.begin_with(move || (catalog.pin(), generation.load(Ordering::Acquire)))?;
        self.txn = Some(txn);
        self.pinned_catalog = Some(pinned);
        self.txn_generation = captured_generation;
        Ok(true)
    }

    pub fn mark_invalidated(&mut self, error: &DbError) {
        if self.txn_scope.is_fenced() {
            return;
        }
        match error {
            DbError::CommitOutcomeUnknown { batch_id, .. } => {
                let token = batch_id.unwrap_or(0);
                self.txn_scope
                    .apply_event(TxnEvent::CommitOutcomeUnknown {
                        commit_token: token,
                        batch_id: *batch_id,
                    })
                    .expect("non-fenced session accepts an unknown outcome fence");
            }
            other => {
                self.txn_scope.mark_invalidated(other.to_string());
            }
        }
    }

    pub fn invalidated_batch_id(&self) -> Option<u64> {
        self.txn_scope.in_doubt_batch().flatten()
    }

    pub fn fenced_session_error(&self) -> Option<DbError> {
        if let Some(batch_id) = self.txn_scope.in_doubt_batch() {
            return Some(invalidated_session_error(batch_id));
        }
        if matches!(self.txn_scope, TxnState::Invalidated { .. }) {
            return Some(invalidated_session_error(None));
        }
        None
    }

    pub fn end_txn_scope(&mut self) {
        let _ = self.txn_scope.apply_event(TxnEvent::Rollback);
    }

    pub fn enter_implicit_scope(&mut self) {
        self.scope_seq = self.scope_seq.wrapping_add(1);
        let _ = self.txn_scope.apply_event(TxnEvent::BeginImplicit {
            scope_id: ScopeId(self.scope_seq),
            isolation: self.effective_isolation(),
        });
    }

    pub fn enter_explicit_scope(&mut self) -> Result<(), DbError> {
        self.scope_seq = self.scope_seq.wrapping_add(1);
        self.txn_scope
            .apply_event(TxnEvent::BeginExplicit {
                scope_id: ScopeId(self.scope_seq),
                isolation: self.effective_isolation(),
                read_only: self.read_only(),
            })
            .map(|_| ())
    }

    /// Settle an accepted or dropped commit, discard incomplete frames and
    /// restore pre-statement bookkeeping. Runs before every session operation.
    pub fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        if let Some(error) = self.fenced_session_error() {
            return Err(error);
        }
        if self.poisoned {
            return Err(DbError::SessionPoisoned);
        }
        if self.pending_commit.is_some() {
            let settled = match self.pending_commit.as_mut() {
                Some(waiter) => match waiter.try_settle() {
                    Some(outcome) => Some(outcome),
                    None => Some(waiter.wait()),
                },
                None => None,
            };
            self.pending_commit = None;
            match settled {
                Some(Err(error))
                    if matches!(
                        error,
                        DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                    ) =>
                {
                    self.mark_invalidated(&error);
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: self.invalidated_batch_id(),
                        detail: "session is invalidated because a commit outcome is unknown; close it instead of retrying".into(),
                    });
                }
                Some(Err(_)) => {
                    self.txn_scope.apply_event(TxnEvent::CommitRolledBack)?;
                }
                _ => {
                    self.txn_scope.apply_event(TxnEvent::CommitSettled)?;
                }
            }
        }
        if self.ddl_private_txn {
            self.discard_ddl_private_txn();
        }
        if let Some(token) = self.pending_statement_frame.take()
            && let Some(txn) = self.txn.as_mut()
            && let Err(error) = txn.rollback_statement_frame(token)
        {
            self.poisoned = true;
            return Err(error);
        }
        if let Some(batch_frame) = self.batch_scope.take()
            && let Some(txn) = self.txn.as_mut()
            && let Err(error) = txn.rollback_statement_frame(batch_frame)
        {
            self.poisoned = true;
            return Err(error);
        }
        if let Some(saved) = self.saved_stat_churn.take() {
            self.pending_stat_churn = saved;
        }
        Ok(())
    }

    pub fn discard_ddl_private_txn(&mut self) {
        self.ddl_private_txn = false;
        self.pending_statement_frame = None;
        self.batch_scope = None;
        self.pinned_catalog = None;
        self.pending_stat_churn.clear();
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        self.end_txn_scope();
        self.txn_isolation = None;
        self.txn_read_only = None;
        self.read_view = None;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
    }

    pub fn rollback_state(&mut self) -> Result<(), DbError> {
        if let Some(error) = self.fenced_session_error() {
            return Err(error);
        }
        self.pending_statement_frame = None;
        self.poisoned = false;
        self.txn_scope
            .apply_event(TxnEvent::Rollback)
            .map_err(|error| match error {
                DbError::CommitOutcomeUnknown { batch_id, .. } => {
                    invalidated_session_error(batch_id)
                }
                other => other,
            })?;
        self.pinned_catalog = None;
        self.pending_stat_churn.clear();
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        self.ddl_private_txn = false;
        self.batch_scope = None;
        self.txn_isolation = None;
        self.txn_read_only = None;
        self.read_view = None;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
        Ok(())
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        if self.txn.is_none() {
            return Err(DbError::Internal(
                "savepoint requested without an active transaction".into(),
            ));
        }
        if self.txn_scope.is_idle() {
            self.enter_implicit_scope();
        }
        self.txn_scope.push_savepoint(name.to_string())?;
        let stored = name.to_ascii_uppercase();
        self.txn
            .as_mut()
            .expect("transaction present")
            .savepoint(stored.clone());
        self.stat_savepoints
            .push((stored, self.pending_stat_churn.clone()));
        Ok(())
    }

    pub fn has_savepoint(&self, name: &str) -> bool {
        self.stat_savepoints
            .iter()
            .any(|(known, _)| known.eq_ignore_ascii_case(name))
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.txn_scope.rollback_to_savepoint(name)?;
        let result = self
            .txn
            .as_mut()
            .ok_or_else(|| DbError::SavepointMissing(name.to_string()))?
            .rollback_to_savepoint(name);
        result?;
        self.restore_stat_savepoint(name, true);
        Ok(())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.txn_scope.release_savepoint(name)?;
        let result = match self.txn.as_mut() {
            Some(txn) => txn.release_savepoint(name),
            None => Err(DbError::SavepointMissing(name.to_string())),
        };
        result?;
        self.restore_stat_savepoint(name, false);
        Ok(())
    }

    fn restore_stat_savepoint(&mut self, name: &str, keep_named: bool) {
        let Some(pos) = self
            .stat_savepoints
            .iter()
            .rposition(|(n, _)| n.eq_ignore_ascii_case(name))
        else {
            return;
        };
        if keep_named {
            self.pending_stat_churn = self.stat_savepoints[pos].1.clone();
            self.stat_savepoints.truncate(pos + 1);
        } else {
            self.stat_savepoints.truncate(pos);
        }
    }
}
