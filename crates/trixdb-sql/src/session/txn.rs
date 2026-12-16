//! Session transaction lifecycle, autocommit, savepoints, and statement repair.

use std::sync::Arc;

use trixdb_core::DbError;

use super::*;

/// What a successful [`Session::commit_outcome`] established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitSettlement {
    /// False for in-memory storage and for relaxed redb durability.
    pub durable: bool,
}

impl Session {
    pub(super) fn merge_additive_partitions(&mut self) {
        let Some(pinned) = self.txn_manager.pinned_catalog.clone() else {
            return;
        };
        let live = self.engine.inner.catalog.pin();
        if let Some(merged) = pinned.merge_additive_partitions(&live) {
            self.txn_manager.pinned_catalog = Some(Arc::new(merged));
        }
    }

    pub(super) fn ensure_txn(&mut self) -> Result<(), DbError> {
        let began = self.txn_manager.begin_transaction(
            &self.engine.inner.storage,
            &self.engine.inner.catalog,
            &self.engine.inner.schema_generation,
        )?;
        if began {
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
        self.txn_manager.mark_invalidated(error);
    }





    /// Leave an ordinary scope through the authoritative transition model.
    /// An unknown or invalidated outcome stays put.
    pub(super) fn end_txn_scope(&mut self) {
        self.txn_manager.end_txn_scope();
    }

    pub(super) fn enter_implicit_scope(&mut self) {
        self.txn_manager.enter_implicit_scope();
    }

    pub(super) fn enter_explicit_scope(&mut self) -> Result<(), DbError> {
        self.txn_manager.enter_explicit_scope()
    }

    pub(super) fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        self.txn_manager.repair_pending_statement()
    }

    pub(super) fn start_transaction(
        &mut self,
        modes: &[sqlparser::ast::TransactionMode],
    ) -> Result<(), DbError> {
        if !self.core.language.semantics().explicit_transactions {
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
        if !self.core.language.semantics().explicit_transactions {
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
            self.core.language.autocommit = true;
        } else {
            self.core.language.autocommit = false;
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
        self.core.language.autocommit
            && !self.txn_manager.txn_scope.is_explicit()
            && self.txn_manager.batch_scope.is_none()
            && self.core.block_cancel.is_none()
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
        self.txn_manager.txn_isolation = None;
        self.txn_manager.txn_read_only = false;
        let Some(mut txn) = self.txn_manager.txn.take() else {
            // COMMIT with no active transaction still ends any explicit
            // scope: the transaction is over either way (D3.6).
            let _ = self
                .txn_manager.txn_scope
                .apply_event(trixdb_core::TxnEvent::CommitSettled);
            self.txn_manager.pinned_catalog = None;
            if !self.identity_is_live() {
                return Err(self.dead_identity_error());
            }
            return Ok(CommitSettlement {
                durable: self.engine.inner.storage.ordinary_commits_durable(),
            });
        };
        let preserved = self.take_temp_writes(&mut txn);
        self.txn_manager.pinned_catalog = None;
        // The transaction is finished by this commit in every outcome:
        // success settles Committing -> Idle, ordinary failure rolls the
        // scope back to Idle, and an unknown outcome fences InDoubt.
        self.txn_manager.txn_scope
            .apply_event(trixdb_core::TxnEvent::CommitStart {
                commit_token: self.txn_manager.scope_seq,
            })?;
        let commit_result = self.commit_txn_inner(txn);
        match &commit_result {
            Ok(()) => {
                let _ = self
                    .txn_manager.txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitSettled);
                self.core.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                self.mark_invalidated(&error);
            }
            Err(_) => {
                let _ = self
                    .txn_manager.txn_scope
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
        self.txn_manager.discard_ddl_private_txn();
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
        self.txn_manager.pending_commit = Some(waiter);
        let result = self
            .txn_manager.pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.txn_manager.pending_commit = None;
        match &result {
            Ok(_) => {
                let _ = self
                    .txn_manager.txn_scope
                    .apply_event(trixdb_core::TxnEvent::DdlPostcommit);
                self.core.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                self.mark_invalidated(&error);
            }
            Err(_) => {
                let _ = self
                    .txn_manager.txn_scope
                    .apply_event(trixdb_core::TxnEvent::CommitRolledBack);
            }
        }
        result?;
        Ok(())
    }

    fn commit_txn_inner(&mut self, txn: trixdb_storage::Transaction) -> Result<(), DbError> {
        let pending_churn = std::mem::take(&mut self.txn_manager.pending_stat_churn);
        self.txn_manager.saved_stat_churn = None;
        self.txn_manager.stat_savepoints.clear();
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
        if current != self.txn_manager.txn_generation {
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
        self.txn_manager.pending_commit = Some(waiter);
        let result = self
            .txn_manager.pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        self.txn_manager.pending_commit = None;
        result?;
        Ok(())
    }

    /// [`Session::identity_is_live`] while holding shared schema admission.
    /// Unrestricted owners skip the lock.
    fn identity_is_live_under_admission(&self) -> Result<(), ()> {
        if self.core.identity == SessionIdentity::Owner {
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
        self.txn_manager.rollback_state()
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        self.txn_manager.savepoint(name)
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.ensure_txn()?;
        let result = self.txn_manager.rollback_to_savepoint(name);
        if let Err(error) = result {
            self.invalidate(format!("savepoint rollback failed: {error}"));
            return Err(error);
        }
        Ok(())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.begin_call();
        self.repair_pending_statement()?;
        self.release_savepoint_inner(name)
    }

    pub(super) fn release_savepoint_inner(&mut self, name: &str) -> Result<(), DbError> {
        let result = self.txn_manager.release_savepoint(name);
        if let Err(error) = result {
            self.invalidate(format!("savepoint release failed: {error}"));
            return Err(error);
        }
        Ok(())
    }


}
