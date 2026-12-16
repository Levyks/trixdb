//! Session transaction lifecycle, autocommit, savepoints, and statement repair.

use std::sync::Arc;

use trixdb_core::DbError;

/// Error for a statement or rollback that arrives after an earlier commit
/// left its outcome unknown. The statement never ran, so its own outcome is
/// not unknown; the session simply cannot be used again.
fn invalidated_session_error(batch_id: Option<u64>) -> DbError {
    DbError::SessionInvalidated {
        batch_id,
        cause: "an earlier commit's outcome is unknown; reopen the session and reconcile".into(),
    }
}

use super::*;

/// What a successful [`Session::commit_outcome`] established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitSettlement {
    /// False for in-memory storage and for relaxed redb durability.
    pub durable: bool,
}

impl Session {
    pub(super) fn merge_additive_partitions(&mut self) {
        let Some(pinned) = self.pinned_catalog.clone() else {
            return;
        };
        let live = self.engine.inner.catalog.pin();
        if let Some(merged) = pinned.merge_additive_partitions(&live) {
            self.pinned_catalog = Some(Arc::new(merged));
        }
    }

    pub(super) fn ensure_txn(&mut self) -> Result<(), DbError> {
        if self.txn.is_none() {
            // Storage snapshot, catalog pin and destructive schema generation
            // are one publication-gate cut (E1): the generation bump is part
            // of the commit completion inside the write section, so reading
            // it inside the same capture means this transaction's snapshot,
            // object definitions and staleness label can never come from
            // different logical moments. A transaction either precedes a DDL
            // publication entirely â€” and is rejected as stale at commit â€” or
            // follows it entirely, writing correct index entries.
            let catalog = self.engine.inner.catalog.clone();
            let generation = self.engine.inner.schema_generation.clone();
            let (txn, (pinned, captured_generation)) =
                self.engine.inner.storage.begin_with(move || {
                    (
                        catalog.pin(),
                        generation.load(std::sync::atomic::Ordering::Acquire),
                    )
                })?;
            self.txn = Some(txn);
            self.pinned_catalog = Some(pinned);
            self.txn_generation = captured_generation;
            self.restore_temp_rows();
        }
        Ok(())
    }

    /// Repair a statement frame left behind by a cancelled execution and
    /// enforce the poisoned-session contract. Runs synchronously at the entry
    /// of every session operation so no partial write can be observed or
    /// committed, regardless of how the previous future was dropped.
    /// Record that a commit of unknown outcome made this session unusable,
    /// keeping the original batch id for reconciliation.
    pub(super) fn mark_invalidated(&mut self, error: &DbError) {
        if self.txn_scope.is_fenced() {
            return;
        }
        match error {
            DbError::CommitOutcomeUnknown { batch_id, .. } => {
                let token = batch_id.unwrap_or(0);
                self.txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitOutcomeUnknown {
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

    pub(super) fn invalidated_batch_id(&self) -> Option<u64> {
        self.txn_scope.in_doubt_batch().flatten()
    }

    /// The refusal of a session fenced by an unknown commit or invalidation.
    fn fenced_session_error(&self) -> Option<DbError> {
        if let Some(batch_id) = self.txn_scope.in_doubt_batch() {
            return Some(invalidated_session_error(batch_id));
        }
        if matches!(self.txn_scope, trixdb_core::TxnState::Invalidated { .. }) {
            return Some(invalidated_session_error(None));
        }
        None
    }

    /// Leave an ordinary scope through the authoritative transition model.
    /// An unknown or invalidated outcome stays put.
    pub(super) fn end_txn_scope(&mut self) {
        let _ = self.txn_scope.apply_event(trixdb_core::TxnEvent::Rollback);
    }

    pub(super) fn enter_implicit_scope(&mut self) {
        self.scope_seq = self.scope_seq.wrapping_add(1);
        let _ = self
            .txn_scope
            .apply_event(trixdb_core::TxnEvent::BeginImplicit {
                scope_id: trixdb_core::ScopeId(self.scope_seq),
                isolation: self.effective_isolation(),
            });
    }

    pub(super) fn enter_explicit_scope(&mut self) -> Result<(), DbError> {
        self.scope_seq = self.scope_seq.wrapping_add(1);
        self.txn_scope
            .apply_event(trixdb_core::TxnEvent::BeginExplicit {
                scope_id: trixdb_core::ScopeId(self.scope_seq),
                isolation: self.effective_isolation(),
                read_only: self.txn_read_only,
            })
            .map(|_| ())
    }

    pub(super) fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        if let Some(error) = self.fenced_session_error() {
            return Err(error);
        }
        if self.poisoned {
            return Err(DbError::SessionPoisoned);
        }
        // A commit accepted before its driving future dropped has its
        // outcome receiver installed here (E2). Settle it before anything
        // else: a committed or rejected outcome is a consistent resolution
        // either way â€” the transaction was consumed at commit entry â€” while
        // an undecidable outcome invalidates the session instead of letting
        // anyone guess. When the outcome is still in flight, settle by
        // waiting: the coordinator resolves every accepted commit exactly
        // once, so this cannot hang outside coordinator shutdown, which
        // itself surfaces as an unknown outcome.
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
                // Leave `Committing` once the accepted commit has an answer.
                Some(Err(_)) => {
                    self.txn_scope
                        .apply_event(trixdb_core::TxnEvent::CommitRolledBack)?;
                }
                _ => {
                    self.txn_scope
                        .apply_event(trixdb_core::TxnEvent::CommitSettled)?;
                }
            }
        }
        // A dropped DDL execute leaves its private transaction behind; the
        // admission guard dropped with the future, so the staged catalog
        // writes can never legitimately publish. Discard the transaction
        // wholesale before any operation â€” including COMMIT â€” can consume it.
        // The completed Oracle precommit is deliberately untouched.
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
        // A dropped execute_many leaves its outer batch scope behind
        // together with the autocommit suppression mode. The inner frame â€”
        // if any â€” is already undone above; the batch frame sits below it in
        // the savepoint stack and undoes every row effect of the batch while
        // preserving work the user committed to the transaction before the
        // batch started. Both undos run here, synchronously, before any
        // subsequent operation â€” including COMMIT and SAVEPOINT â€” can
        // observe or finalize partial batch writes (C).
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

    pub(super) fn start_transaction(
        &mut self,
        modes: &[sqlparser::ast::TransactionMode],
    ) -> Result<(), DbError> {
        if !self.language.semantics().explicit_transactions {
            return Err(DbError::Unsupported(
                "START TRANSACTION is MySQL syntax; Oracle transactions begin implicitly".into(),
            ));
        }
        let supported = modes.iter().all(|mode| {
            matches!(
                mode,
                sqlparser::ast::TransactionMode::AccessMode(
                    sqlparser::ast::TransactionAccessMode::ReadWrite
                )
            )
        });
        if !supported {
            return Err(DbError::Unsupported(
                "transaction characteristics are not supported; the engine provides one read-write snapshot transaction model".into(),
            ));
        }
        self.repair_pending_statement()?;
        self.refuse_if_guarded()?;
        // MySQL semantics: START TRANSACTION implicitly commits any active
        // transaction. The commit finishing the transaction returns the
        // scope to Idle; the explicit scope begins only if that succeeds.
        self.commit()?;
        self.enter_explicit_scope()?;
        Ok(())
    }

    /// MySQL `SET autocommit = 0|1` (D3.6). Switching to 1 commits the
    /// active transaction first and flips the configured flag only when the
    /// commit succeeds; switching to 0 changes the session setting without
    /// opening an eager transaction.
    pub(super) fn apply_autocommit_values(
        &mut self,
        values: &[sqlparser::ast::Expr],
    ) -> Result<(), DbError> {
        if !self.language.semantics().explicit_transactions {
            return Err(DbError::Unsupported(
                "SET autocommit is MySQL syntax".into(),
            ));
        }
        let enabled = match values {
            [sqlparser::ast::Expr::Value(v)] => match &v.value {
                sqlparser::ast::Value::Number(n, _) if n == "1" => true,
                sqlparser::ast::Value::Number(n, _) if n == "0" => false,
                sqlparser::ast::Value::Boolean(b) => *b,
                _ => return Err(DbError::Unsupported("autocommit accepts only 0/1".into())),
            },
            _ => {
                return Err(DbError::Unsupported(
                    "autocommit accepts a single 0/1 value".into(),
                ));
            }
        };
        self.repair_pending_statement()?;
        if enabled {
            // Commit first; the flag flips only if the commit succeeds.
            self.commit()?;
            self.language.autocommit = true;
        } else {
            self.language.autocommit = false;
        }
        Ok(())
    }

    /// Effective autocommit (D3.6): the configured flag suspended by an
    /// explicit START TRANSACTION scope.
    pub(super) fn effective_autocommit(&self) -> bool {
        // The batch scope is an execution mode, not configuration: inner
        // statements of execute_many must never commit mid-batch (C). The
        // mode is repaired away with the batch frame itself if the driving
        // future is dropped, so no operation can observe stale suppression.
        self.language.autocommit
            && !self.txn_scope.is_explicit()
            && self.batch_scope.is_none()
            && self.block_cancel.is_none()
    }

    pub fn commit(&mut self) -> Result<(), DbError> {
        self.commit_outcome().map(|_| ())
    }

    /// Commit and report whether the successful commit is crash-durable.
    /// Memory and relaxed redb modes return `durable: false`. An error,
    /// including an unknown outcome, does not report success.
    pub fn commit_outcome(&mut self) -> Result<CommitSettlement, DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.refuse_if_guarded()?;
        self.txn_isolation = None;
        self.txn_read_only = false;
        let Some(mut txn) = self.txn.take() else {
            // COMMIT with no active transaction still ends any explicit
            // scope: the transaction is over either way (D3.6).
            let _ = self
                .txn_scope
                .apply_event(trixdb_core::TxnEvent::CommitSettled);
            self.pinned_catalog = None;
            if !self.identity_is_live() {
                return Err(self.dead_identity_error());
            }
            return Ok(CommitSettlement {
                durable: self.engine.inner.storage.ordinary_commits_durable(),
            });
        };
        let preserved = self.take_temp_writes(&mut txn);
        self.pinned_catalog = None;
        // The transaction is finished by this commit in every outcome:
        // success settles Committing -> Idle, ordinary failure rolls the
        // scope back to Idle, and an unknown outcome fences InDoubt.
        self.txn_scope
            .apply_event(trixdb_core::TxnEvent::CommitStart {
                commit_token: self.scope_seq,
            })?;
        let commit_result = self.commit_txn_inner(txn);
        match &commit_result {
            Ok(()) => {
                let _ = self
                    .txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitSettled);
                self.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                self.mark_invalidated(error);
            }
            Err(_) => {
                let _ = self
                    .txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitRolledBack);
            }
        }
        commit_result?;
        Ok(CommitSettlement {
            durable: self.engine.inner.storage.ordinary_commits_durable(),
        })
    }

    /// Discard a live private DDL transaction wholesale. Used both by the
    /// DDL failure path and by the drop fence at the next operation entry:
    /// the transaction only ever contains one incomplete statement's writes.
    pub(super) fn discard_ddl_private_txn(&mut self) {
        self.ddl_private_txn = false;
        self.pending_statement_frame = None;
        self.batch_scope = None;
        self.pinned_catalog = None;
        self.pending_stat_churn.clear();
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        self.end_txn_scope();
        self.txn_isolation = None;
        self.txn_read_only = false;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
    }

    /// Commit a private DDL transaction with its owned exclusive schema
    /// admission (E1). The guard is the only proof of exclusion â€” there is
    /// no session boolean â€” and it moves into the completion hook, so even
    /// if the caller's future is dropped after enqueue the exclusion covers
    /// validation through publication exactly. The catalog diff decodes
    /// fallibly before submission, and the generation bump rides the same
    /// publication cut as the diff.
    pub(super) fn commit_ddl_private(
        &mut self,
        mut txn: trixdb_storage::Transaction,
        admission: WriteAdmissionGuard,
        destructive: bool,
    ) -> Result<(), DbError> {
        let preserved = self.take_temp_writes(&mut txn);
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        let catalog = self.engine.inner.catalog.as_ref().clone();
        let schema_generation = self.engine.inner.schema_generation.clone();
        let completion: trixdb_storage::CommitCompletion = Box::new(move || {
            if let Some(diff) = diff {
                catalog.publish_diff(diff);
            }
            if destructive {
                schema_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            // The admission guard drops here â€” inside the publication cut â€”
            // so exclusion covers the entire publish, never just the call.
            drop(admission);
        });
        let waiter = txn.submit_commit(Some(completion))?;
        // Same ownership transfer as the ordinary path: the outcome survives
        // a dropped DDL future in the session, never in the wind (E2).
        self.pending_commit = Some(waiter);
        let result = self
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.pending_commit = None;
        match &result {
            Ok(_) => {
                let _ = self
                    .txn_scope
                    .apply_event(trixdb_core::TxnEvent::DdlPostcommit);
                self.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                self.mark_invalidated(error);
            }
            Err(_) => {
                let _ = self
                    .txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitRolledBack);
            }
        }
        result?;
        Ok(())
    }

    fn commit_txn_inner(&mut self, txn: trixdb_storage::Transaction) -> Result<(), DbError> {
        let pending_churn = std::mem::take(&mut self.pending_stat_churn);
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        let has_work =
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty();
        if !has_work {
            // Read-only transactions carry nothing a schema change could
            // invalidate; their commit is a no-op at the coordinator.
            // The identity is still checked, under shared admission like a
            // writer's, so the answer cannot straddle a DROP USER.
            if self.identity_is_live_under_admission().is_err() {
                txn.rollback();
                return Err(self.dead_identity_error());
            }
            txn.commit()?;
            return Ok(());
        }
        // Shared admission across recheck and publication: DDL cannot slip a
        // destructive schema change between the validation and the apply.
        // The guard moves into the completion hook so cancellation of the
        // caller's future can never shorten the exclusion window (E1
        // ownership rule) â€” it is held by the coordinator until the commit
        // publishes or terminally fails.
        let read_admission = self.engine.inner.schema_admission.read_owned();
        // Decided against the cut this commit is validated under: DROP USER
        // publishes inside exclusive admission, so with the shared guard held
        // the principal is either gone for good or the drop waits for this
        // commit to publish. This check precedes the stale-generation test,
        // which a drop also trips, so the caller sees the identity refusal
        // and never a SerializationConflict for it.
        if !self.identity_is_live() {
            txn.rollback();
            return Err(self.dead_identity_error());
        }
        let current = self
            .engine
            .inner
            .schema_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if current != self.txn_generation {
            // Stale writer: reads and writes were shaped by object definitions
            // a destructive DDL replaced. Discard the buffer; a fresh
            // transaction replays against the live schema.
            txn.rollback();
            return Err(DbError::SerializationConflict);
        }
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        if diff.is_some() {
            // Ordinary commits never carry catalog writes: DDL publishes only
            // through the owned-guard path. Reaching this arm means the write
            // buffer escaped the DDL flow â€” refuse rather than publish
            // without exclusion.
            txn.rollback();
            return Err(DbError::Internal(
                "catalog writes reached the ordinary commit path; transaction discarded".into(),
            ));
        }
        let stats_catalog = if pending_churn.is_empty() {
            None
        } else {
            Some(self.engine.inner.catalog.pin())
        };
        let completion: trixdb_storage::CommitCompletion = Box::new(move || {
            if let Some(catalog) = stats_catalog {
                for (table_id, rows) in pending_churn {
                    catalog.statistics().note_churn(table_id, rows);
                }
            }
            drop(read_admission);
        });
        let waiter = txn.submit_commit(Some(completion))?;
        // Installed before the first post-acceptance await: dropping this
        // future now can never lose the outcome â€” repair settles it (E2).
        self.pending_commit = Some(waiter);
        let result = self
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.pending_commit = None;
        result?;
        Ok(())
    }

    /// [`Session::identity_is_live`] while holding shared schema admission.
    /// Unrestricted owners skip the lock.
    fn identity_is_live_under_admission(&self) -> Result<(), ()> {
        if self.identity == SessionIdentity::Owner {
            return Ok(());
        }
        let _admission = self.engine.inner.schema_admission.read_owned();
        if self.identity_is_live() {
            Ok(())
        } else {
            Err(())
        }
    }

    pub fn rollback(&mut self) -> Result<(), DbError> {
        self.begin_call();
        self.refuse_if_guarded()?;
        self.rollback_scope()
    }

    /// Discard the transaction. Callers that must not be refused by a guard
    /// (a dead identity) use this directly; the guard then finds its scope
    /// gone.
    pub(super) fn rollback_scope(&mut self) -> Result<(), DbError> {
        if let Some(error) = self.fenced_session_error() {
            return Err(error);
        }
        self.pending_statement_frame = None;
        self.poisoned = false;
        self.txn_scope
            .apply_event(trixdb_core::TxnEvent::Rollback)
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
        self.txn_read_only = false;
        if let Some(txn) = self.txn.take() {
            txn.rollback();
        }
        // No catalog reload here (C3): rollback discards only uncommitted
        // write-buffer contents, which were never published, so committed
        // catalog state cannot have changed. Committed DDL and lazy
        // partition creation publish through their own reload paths, and
        // read consistency inside a transaction comes from the pin.
        Ok(())
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        if self.txn_scope.is_idle() {
            self.enter_implicit_scope();
        }
        // The name stack lives on `TxnState`. Storage still holds the undo
        // image, and it is not updated when the name is refused.
        self.txn_scope.push_savepoint(name.to_string())?;
        let stored = name.to_ascii_uppercase();
        self.txn
            .as_mut()
            .expect("transaction ensured")
            .savepoint(stored.clone());
        self.stat_savepoints
            .push((stored, self.pending_stat_churn.clone()));
        Ok(())
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn_scope.rollback_to_savepoint(name)?;
        let result = self
            .txn
            .as_mut()
            .expect("transaction ensured")
            .rollback_to_savepoint(name);
        if let Err(error) = result {
            self.invalidate(format!("savepoint rollback failed: {error}"));
            return Err(error);
        }
        self.restore_stat_savepoint(name, true);
        Ok(())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.release_savepoint_inner(name)
    }

    pub(super) fn release_savepoint_inner(&mut self, name: &str) -> Result<(), DbError> {
        self.txn_scope.release_savepoint(name)?;
        let result = match self.txn.as_mut() {
            Some(txn) => txn.release_savepoint(name),
            None => Err(DbError::SavepointMissing(name.to_string())),
        };
        if let Err(error) = result {
            self.invalidate(format!("savepoint release failed: {error}"));
            return Err(error);
        }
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
