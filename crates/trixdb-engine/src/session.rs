//! Parser-free session runtime state owned by the engine.

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use std::sync::atomic::Ordering;

use trixdb_core::cancel::{Cancel, CancelHandle};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_catalog::{
    BUILTIN_ROLES, CatalogDiff, PrincipalKind, TempTableScope, ensure_namespace_registered,
};
use trixdb_core::{DbError, IdentityFault, IsolationLevel, Rule, ScopeId, TxnEvent, TxnState, Value};
use trixdb_compiler_port::TxnAction;
use trixdb_storage::{ConflictKey, StatementFrameToken, Transaction, WriteOp};

use crate::config::{LanguageState, SessionConfig};
use crate::engine::{Engine, WriteAdmissionGuard};
use crate::transaction::{CommitSettlement, TransactionManager};
use crate::cursor::{BatchFailure, CursorRegistry, QueryCursor};
use crate::prepared::{Prepared, PreparedArtifacts, StatementRef};
use crate::result::{BoundParam, ContextFingerprint, Execution, MutationResult, Outcome, SessionStatus};

/// The identity a session was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIdentity {
    Owner,
    Development,
    Principal(u64),
}

/// Engine-owned session runtime. `F` is the frontend's opaque compile/plan
/// state; the engine owns Engine/config/SessionCore/TransactionManager and
/// every lifecycle, transaction, prepared and cursor operation. Deref gives
/// the frontend access to its own state without duplicating session fields.
pub struct Session<F = ()> {
    pub engine: Engine,
    pub config: SessionConfig,
    pub core: SessionCore,
    pub txn_manager: TransactionManager,
    pub frontend: F,
    batch_counts: Option<Vec<u64>>,
}

impl<F> Session<F> {
    /// Only receipt-requesting callers pay for per-row storage.
    pub fn record_batch_count(&mut self, affected: u64) {
        if let Some(counts) = &mut self.batch_counts { counts.push(affected); }
    }

    pub fn restart_batch_counts(&mut self) {
        if let Some(counts) = &mut self.batch_counts { counts.clear(); }
    }

    pub fn with_batch_counts<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> (T, Vec<u64>) {
        let previous = self.batch_counts.replace(Vec::new());
        let result = run(self);
        let counts = std::mem::replace(&mut self.batch_counts, previous);
        (result, counts.unwrap_or_default())
    }

    pub fn new(
        engine: Engine,
        config: SessionConfig,
        core: SessionCore,
        txn_manager: TransactionManager,
        frontend: F,
    ) -> Self {
        Self {
            engine,
            config,
            core,
            txn_manager,
            frontend, batch_counts: None,
        }
    }
}

impl<F> Deref for Session<F> {
    type Target = F;

    fn deref(&self) -> &Self::Target {
        &self.frontend
    }
}

impl<F> DerefMut for Session<F> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.frontend
    }
}

impl<F> Drop for Session<F> {
    fn drop(&mut self) {
        self.engine.release_session();
    }
}

/// Parser-free mutable session state. Engine operations, cursors, transactions
/// and cancellation all read or update this state directly; the SQL extension
/// only carries parser-specific caches and definition frames beside it.
pub struct SessionCore {
    pub language: LanguageState,
    pub identity: SessionIdentity,
    /// Zero-based row at which the last statement failed.
    pub last_fault_row: Option<u64>,
    /// Whether this session's schema has been registered in storage.
    pub namespace_ensured: Option<String>,
    /// Session-stable cancellation slot.
    pub cancel_handle: CancelHandle,
    /// Live streaming cursors counted against this session.
    pub cursor_registry: Arc<CursorRegistry>,
    pub instrumentation: Arc<PlanInstrumentation>,
    /// Rows this session holds in `ON COMMIT PRESERVE ROWS` temporary tables.
    pub temp_rows: BTreeMap<ConflictKey, Vec<u8>>,
    /// Set while an anonymous block runs: the token all its statements share.
    pub block_cancel: Option<Cancel>,
    /// The caller's token for the request being run.
    pub request_cancel: Option<Cancel>,
    /// Refuse every statement that would change data or definitions.
    pub read_only: bool,
}

impl SessionCore {
    pub fn new(
        language: LanguageState,
        cursor_registry: Arc<CursorRegistry>,
        instrumentation: Arc<PlanInstrumentation>,
        read_only: bool,
    ) -> Self {
        Self {
            language,
            identity: SessionIdentity::Owner,
            last_fault_row: None,
            namespace_ensured: None,
            cancel_handle: CancelHandle::default(),
            cursor_registry,
            instrumentation,
            temp_rows: BTreeMap::new(),
            block_cancel: None,
            request_cancel: None,
            read_only,
        }
    }
}


/// Rows a session preserves in `ON COMMIT PRESERVE ROWS` temporary tables.
pub type TempRows = BTreeMap<ConflictKey, Vec<u8>>;

/// Clears the session cancellation slot on statement exit, matched by
/// generation. Disarmed when a streaming cursor takes ownership instead.
pub struct CancelSlotGuard(Option<CancelHandle>);

impl CancelSlotGuard {
    pub fn none() -> Self {
        Self(None)
    }

    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.clear();
        }
    }
}

impl SessionCore {
    /// Start a new public operation: the previous statement's fault row must
    /// never survive into the next call.
    pub fn begin_call(&mut self) {
        self.last_fault_row = None;
    }

    pub fn config(&self) -> &LanguageState {
        &self.language
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    pub fn cancellation(&self) -> CancelHandle {
        self.cancel_handle.clone()
    }

    /// Open the cancellation generation of one statement and publish its
    /// signal in the session slot. A caller-owned request token wins over a
    /// fresh statement token so a break signalled before entry is preserved.
    pub fn open_statement_cancel(
        &mut self,
    ) -> Result<(Cancel, CancelSlotGuard), DbError> {
        let request = self.request_cancel.as_ref().and_then(|cancel| {
            Some((cancel.clone(), cancel.signal()?))
        });
        let (cancel, signal) = match request {
            Some((cancel, signal)) => {
                cancel.check()?;
                (cancel, signal)
            }
            None => Cancel::new(),
        };
        self.cancel_handle.install(signal);
        Ok((cancel, CancelSlotGuard(Some(self.cancel_handle.clone()))))
    }

    pub fn business_autocommit(&self) -> bool {
        self.language.autocommit
    }

    pub fn set_autocommit(&mut self, enabled: bool) {
        self.language.autocommit = enabled;
    }

    #[cfg(feature = "test-support")]
    pub fn set_plan_controls(&mut self, controls: trixdb_ir::controls::PlanControls) {
        let Some(instr) = std::sync::Arc::get_mut(&mut self.instrumentation) else {
            panic!(
                "cannot replace plan controls while a streaming cursor shares the instrumentation; drop the cursor first"
            );
        };
        instr.controls = controls;
    }

    #[cfg(feature = "test-support")]
    pub fn plan_controls(&self) -> trixdb_ir::controls::PlanControls {
        self.instrumentation.controls
    }

    #[cfg(feature = "test-support")]
    pub fn plan_stats(&self) -> trixdb_ir::controls::PlanStatsSnapshot {
        self.instrumentation.stats.snapshot()
    }

    #[cfg(feature = "test-support")]
    pub fn reset_plan_stats(&mut self) {
        self.instrumentation.stats.reset();
    }

    pub fn refresh_user_id(&mut self, engine: &Engine) {
        self.language.user_id = match self.identity {
            SessionIdentity::Principal(id) => id,
            _ => engine
                .inner
                .catalog
                .pin()
                .namespace_user_id(&self.language.user)
                .unwrap_or(0),
        };
    }

    /// Whether the session is a created user checked against its grants.
    #[inline]
    pub fn restricted(&self) -> bool {
        matches!(self.identity, SessionIdentity::Principal(_))
    }

    /// The stable principal id of a principal session.
    #[inline]
    pub fn principal_id(&self) -> Option<u64> {
        match self.identity {
            SessionIdentity::Principal(id) => Some(id),
            _ => None,
        }
    }

    /// Whether the session's identity still is what it was opened for on the
    /// committed catalog: a principal session needs that very principal (a
    /// same-name recreate is another one), a development session needs its
    /// name to still be unregistered. The embedded owner is always live.
    pub fn identity_is_live(&self, engine: &Engine) -> bool {
        match self.identity {
            SessionIdentity::Owner => true,
            SessionIdentity::Development => {
                let catalog = engine.inner.catalog.pin();
                let name = self.language.user.as_str();
                name != "PUBLIC"
                    && !BUILTIN_ROLES.iter().any(|(role, _)| *role == name)
                    && catalog.principal(name).is_none()
            }
            SessionIdentity::Principal(id) => engine
                .inner
                .catalog
                .pin()
                .principal(&self.language.user)
                .is_some_and(|principal| {
                    principal.kind == PrincipalKind::User && principal.id == id
                }),
        }
    }

    /// The refusal of every statement and commit of a dead identity.
    pub fn dead_identity_error(&self) -> DbError {
        DbError::Identity(IdentityFault::PrincipalGone {
            user: self.language.user.clone(),
        })
    }

    /// [`Self::identity_is_live`] while holding shared schema admission.
    /// Unrestricted owners skip the lock.
    pub fn identity_is_live_under_admission(&self, engine: &Engine) -> bool {
        if self.identity == SessionIdentity::Owner {
            return true;
        }
        let _admission = engine.inner.schema_admission.read_owned();
        self.identity_is_live(engine)
    }

    /// The one rule for a session whose identity is no longer live: a full
    /// `ROLLBACK` is the only thing it can do; a commit, and any other
    /// statement of any kind, rolls the open transaction back and is refused.
    pub fn require_live_identity(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        if self.identity_is_live(engine) {
            return Ok(());
        }
        let _ = txn_manager.rollback_state();
        Err(self.dead_identity_error())
    }

    /// Make the rows this session preserved visible to a new transaction.
    pub fn restore_temp_rows(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) {
        if self.temp_rows.is_empty() {
            return;
        }
        let catalog = engine.inner.catalog.pin();
        let tables: BTreeMap<u32, TempTableScope> = catalog.temporary_tables().collect();
        let table_set: std::collections::BTreeSet<u32> = tables.keys().copied().collect();
        self.temp_rows.retain(|(_, key), _| {
            key.first_chunk::<4>()
                .is_some_and(|id| table_set.contains(&u32::from_be_bytes(*id)))
        });
        if let Some(txn) = txn_manager.txn.as_mut() {
            for ((partition, key), value) in &self.temp_rows {
                txn.put(*partition, key.clone(), value.clone());
            }
        }
    }

    /// Remove every temporary table write from `txn` before it commits and
    /// return the rows the session preserves if the commit succeeds.
    pub fn take_temp_writes(
        &self,
        engine: &Engine,
        txn_manager: &TransactionManager,
        txn: &mut Transaction,
    ) -> TempRows {
        let mut preserved = self.temp_rows.clone();
        let mut tables: BTreeMap<u32, TempTableScope> =
            engine.inner.catalog.pin().temporary_tables().collect();
        if let Some(pinned) = &txn_manager.pinned_catalog {
            tables.extend(pinned.temporary_tables());
        }
        for (table_id, scope) in tables {
            let start_key = table_id.to_be_bytes().to_vec();
            let end_key = (table_id + 1).to_be_bytes().to_vec();
            let start: ConflictKey = (0, start_key.clone());
            let end: ConflictKey = (0, end_key.clone());
            let context = txn.context_mut();
            let keys: Vec<Vec<u8>> = context
                .write_buf
                .get(&0)
                .map(|part| part.range(start_key..end_key).map(|(key, _)| key.clone()).collect())
                .unwrap_or_default();
            if !keys.is_empty() {
                let overlay = std::sync::Arc::make_mut(&mut context.write_buf);
                for key in keys {
                    let Some(write) = overlay.get_mut(&0).and_then(|part| part.remove(&key)) else {
                        continue;
                    };
                    match write {
                        WriteOp::Put(value) if scope == TempTableScope::PreserveRows => {
                            preserved.insert((0, key), value);
                        }
                        _ => {
                            preserved.remove(&(0, key));
                        }
                    }
                }
                if overlay.get(&0).is_some_and(|part| part.is_empty()) {
                    overlay.remove(&0);
                }
            }
            context
                .conflict_keys
                .retain(|key| *key < start || *key >= end);
        }
        preserved
    }

    /// Return a pooled session's parser-free runtime state to its opening
    /// configuration. Refuses active streaming cursors and shared
    /// instrumentation before mutation, rolls back any active scope, and
    /// resets language, identity, cancellation, transaction and instrumentation
    /// state. Frontend-owned caches and definition buffers are cleared by the
    /// composing caller after this succeeds.
    pub fn reset(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        config: &SessionConfig,
    ) -> Result<(), DbError> {
        txn_manager.repair_pending_statement()?;
        txn_manager.txn_scope.check_usable()?;
        if self.cursor_registry.active() > 0 {
            return Err(DbError::Unsupported(
                "cannot reset a session while a streaming cursor is open; close it first"
                    .into(),
            ));
        }
        if Arc::strong_count(&self.instrumentation) != 1 {
            return Err(DbError::Unsupported(
                "cannot reset a session while a cursor shares its instrumentation".into(),
            ));
        }
        txn_manager.guard_scope = None;
        self.rollback(engine, txn_manager)?;
        txn_manager
            .txn_scope
            .apply_event(TxnEvent::Reset)?;
        self.language = LanguageState::from_config(config);
        self.refresh_user_id(engine);
        self.block_cancel = None;
        self.last_fault_row = None;
        self.cancel_handle.reset_generation();
        let instrumentation = Arc::get_mut(&mut self.instrumentation)
            .expect("strong count checked before state mutation");
        instrumentation.controls = trixdb_ir::controls::PlanControls::default();
        instrumentation.stats.reset();
        self.namespace_ensured = None;
        txn_manager.pending_stat_churn.clear();
        txn_manager.saved_stat_churn = None;
        txn_manager.stat_savepoints.clear();
        txn_manager.session_isolation = self.language.semantics().default_isolation;
        txn_manager.txn_isolation = None;
        txn_manager.txn_read_only = false;
        self.temp_rows.clear();
        txn_manager.txn_generation = 0;
        txn_manager.scope_seq = 0;
        txn_manager.ddl_private_txn = false;
        txn_manager.batch_scope = None;
        txn_manager.pending_statement_frame = None;
        txn_manager.poisoned = false;
        Ok(())
    }

    pub fn merge_additive_partitions(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) {
        let Some(pinned) = txn_manager.pinned_catalog.clone() else {
            return;
        };
        let live = engine.inner.catalog.pin();
        if let Some(merged) = pinned.merge_additive_partitions(&live) {
            txn_manager.pinned_catalog = Some(Arc::new(merged));
        }
    }

    pub fn ensure_txn(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        let began = txn_manager.begin_transaction(
            &engine.inner.storage,
            &engine.inner.catalog,
            &engine.inner.schema_generation,
        )?;
        if began {
            self.restore_temp_rows(engine, txn_manager);
        }
        Ok(())
    }

    pub fn mark_invalidated(&mut self, txn_manager: &mut TransactionManager, error: &DbError) {
        txn_manager.mark_invalidated(error);
    }

    pub fn end_txn_scope(&mut self, txn_manager: &mut TransactionManager) {
        txn_manager.end_txn_scope();
    }

    pub fn enter_implicit_scope(&mut self, txn_manager: &mut TransactionManager) {
        txn_manager.enter_implicit_scope();
    }

    pub fn enter_explicit_scope(
        &mut self,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        txn_manager.enter_explicit_scope()
    }

    pub fn repair_pending_statement(
        &mut self,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        txn_manager.repair_pending_statement()
    }

    /// Effective autocommit: the configured flag suspended by an explicit
    /// scope, a running batch or an anonymous block.
    pub fn effective_autocommit(
        &self,
        txn_manager: &TransactionManager,
    ) -> bool {
        self.language.autocommit
            && !txn_manager.txn_scope.is_explicit()
            && txn_manager.batch_scope.is_none()
            && self.block_cancel.is_none()
    }

    pub fn effective_isolation(&self, txn_manager: &TransactionManager) -> IsolationLevel {
        txn_manager.txn_isolation.unwrap_or(txn_manager.session_isolation)
    }

    /// Whether the active scope belongs to a transaction guard.
    pub fn guarded(&self, txn_manager: &TransactionManager) -> bool {
        txn_manager.guard_scope.is_some()
            && self.active_scope_id(txn_manager) == txn_manager.guard_scope
    }

    /// Refuse an attempt to end a guarded scope other than through its guard.
    pub fn refuse_if_guarded(&self, txn_manager: &TransactionManager) -> Result<(), DbError> {
        if self.guarded(txn_manager) {
            return Err(DbError::Unsupported(
                "the transaction is owned by a Transaction guard; COMMIT, ROLLBACK and \
                 implicit-commit statements are refused until the guard settles it"
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn active_scope_id(&self, txn_manager: &TransactionManager) -> Option<ScopeId> {
        match txn_manager.txn_scope {
            TxnState::Active { scope_id, .. } => Some(scope_id),
            _ => None,
        }
    }

    pub fn begin_explicit_transaction(
        &mut self,
        txn_manager: &mut TransactionManager,
    ) -> Result<ScopeId, DbError> {
        self.begin_call();
        txn_manager.repair_pending_statement()?;
        if !txn_manager.txn_scope.is_idle() || txn_manager.txn.is_some() {
            return Err(DbError::Unsupported(
                "cannot begin a Transaction guard while a transaction is already active".into(),
            ));
        }
        self.enter_explicit_scope(txn_manager)?;
        self.active_scope_id(txn_manager)
            .ok_or_else(|| DbError::Internal("explicit scope did not become active".into()))
    }

    pub fn begin_guarded_transaction(
        &mut self,
        txn_manager: &mut TransactionManager,
    ) -> Result<ScopeId, DbError> {
        let scope = self.begin_explicit_transaction(txn_manager)?;
        txn_manager.guard_scope = Some(scope);
        Ok(scope)
    }

    pub fn commit_guarded(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        scope: ScopeId,
    ) -> Result<CommitSettlement, DbError> {
        txn_manager.repair_pending_statement()?;
        if self.active_scope_id(txn_manager) != Some(scope) {
            return Err(DbError::Internal(
                "the guarded transaction scope is no longer active".into(),
            ));
        }
        txn_manager.guard_scope = None;
        let outcome = self.commit_outcome(engine, txn_manager);
        if outcome.is_err() && txn_manager.txn.is_some() {
            txn_manager.guard_scope = Some(scope);
        }
        outcome
    }

    pub fn rollback_guarded(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        scope: ScopeId,
    ) -> Result<(), DbError> {
        if txn_manager.guard_scope == Some(scope) {
            txn_manager.guard_scope = None;
        }
        if self
            .active_scope_id(txn_manager)
            .is_some_and(|active| active != scope)
        {
            return Ok(());
        }
        let result = self.rollback(engine, txn_manager);
        if let Err(error) = &result {
            self.invalidate(txn_manager, format!("guarded rollback failed: {error}"));
        }
        result
    }

    pub fn invalidate(&mut self, txn_manager: &mut TransactionManager, reason: impl Into<String>) {
        txn_manager.txn_scope.mark_invalidated(reason);
    }

    /// Apply one parser-free transaction command produced by the compiler
    /// frontend. This is the single runtime dispatch for COMMIT, ROLLBACK,
    /// savepoints, START TRANSACTION, SET TRANSACTION and SET autocommit.
    pub fn apply_txn_action(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        action: TxnAction,
    ) -> Result<(), DbError> {
        match action {
            TxnAction::Commit => self.commit(engine, txn_manager),
            TxnAction::Rollback => self.rollback(engine, txn_manager),
            TxnAction::RollbackToSavepoint(name) => {
                self.rollback_to_savepoint(engine, txn_manager, &name)
            }
            TxnAction::Savepoint(name) => self.savepoint(engine, txn_manager, &name),
            TxnAction::ReleaseSavepoint(name) => {
                self.release_savepoint(txn_manager, &name)
            }
            TxnAction::Begin {
                read_only,
                isolation,
            } => {
                let semantics = self.language.semantics();
                if !semantics.explicit_transactions {
                    return Err(DbError::Unsupported(
                        "START TRANSACTION is MySQL syntax; Oracle transactions begin implicitly"
                            .into(),
                    ));
                }
                if read_only || isolation.is_some() {
                    return Err(DbError::Unsupported(
                        "transaction characteristics are not supported; the engine provides one read-write snapshot transaction model"
                            .into(),
                    ));
                }
                txn_manager.repair_pending_statement()?;
                self.refuse_if_guarded(txn_manager)?;
                self.commit(engine, txn_manager)?;
                self.enter_explicit_scope(txn_manager)
            }
            TxnAction::SetTransaction {
                read_only,
                isolation,
            } => {
                if txn_manager.txn.is_some() {
                    return Err(DbError::Rule(Rule::SetTransactionNotFirst));
                }
                let semantics = self.language.semantics();
                if read_only && !semantics.strict_transaction_modes {
                    return Err(DbError::Unsupported(
                        "SET TRANSACTION characteristic is not supported".into(),
                    ));
                }
                if let Some(isolation) = isolation {
                    match isolation {
                        IsolationLevel::ReadCommitted => {}
                        IsolationLevel::Snapshot if semantics.strict_transaction_modes => {}
                        other => {
                            return Err(DbError::Unsupported(format!(
                                "SET TRANSACTION ISOLATION LEVEL {other:?} is not supported"
                            )));
                        }
                    }
                    txn_manager.txn_isolation = Some(isolation);
                }
                if read_only {
                    txn_manager.txn_isolation = Some(IsolationLevel::Snapshot);
                    txn_manager.txn_read_only = true;
                }
                Ok(())
            }
            TxnAction::SetAutocommit(enabled) => {
                if !self.language.semantics().explicit_transactions {
                    return Err(DbError::Unsupported(
                        "SET autocommit is MySQL syntax".into(),
                    ));
                }
                txn_manager.repair_pending_statement()?;
                if enabled {
                    self.commit(engine, txn_manager)?;
                    self.language.autocommit = true;
                } else {
                    self.language.autocommit = false;
                }
                Ok(())
            }
        }
    }

    pub fn commit(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        self.commit_outcome(engine, txn_manager).map(|_| ())
    }

    /// Commit and report whether the successful commit is crash-durable.
    pub fn commit_outcome(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<CommitSettlement, DbError> {
        self.begin_call();
        txn_manager.repair_pending_statement()?;
        self.refuse_if_guarded(txn_manager)?;
        txn_manager.txn_isolation = None;
        txn_manager.txn_read_only = false;
        let Some(mut txn) = txn_manager.txn.take() else {
            let _ = txn_manager
                .txn_scope
                .apply_event(TxnEvent::CommitSettled);
            txn_manager.pinned_catalog = None;
            if !self.identity_is_live(engine) {
                return Err(self.dead_identity_error());
            }
            return Ok(CommitSettlement {
                durable: engine.inner.storage.ordinary_commits_durable(),
            });
        };
        let preserved = self.take_temp_writes(engine, txn_manager, &mut txn);
        txn_manager.pinned_catalog = None;
        txn_manager.txn_scope.apply_event(TxnEvent::CommitStart {
            commit_token: txn_manager.scope_seq,
        })?;
        let commit_result = self.commit_txn_inner(engine, txn_manager, txn);
        match &commit_result {
            Ok(()) => {
                let _ = txn_manager
                    .txn_scope
                    .apply_event(TxnEvent::CommitSettled);
                self.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                txn_manager.mark_invalidated(error);
            }
            Err(_) => {
                let _ = txn_manager
                    .txn_scope
                    .apply_event(TxnEvent::CommitRolledBack);
            }
        }
        commit_result?;
        Ok(CommitSettlement {
            durable: engine.inner.storage.ordinary_commits_durable(),
        })
    }

    fn commit_txn_inner(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        txn: Transaction,
    ) -> Result<(), DbError> {
        let pending_churn = std::mem::take(&mut txn_manager.pending_stat_churn);
        txn_manager.saved_stat_churn = None;
        txn_manager.stat_savepoints.clear();
        let has_work =
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty();
        if !has_work {
            if !self.identity_is_live_under_admission(engine) {
                txn.rollback();
                return Err(self.dead_identity_error());
            }
            txn.commit()?;
            return Ok(());
        }
        let read_admission = engine.inner.schema_admission.read_owned();
        if !self.identity_is_live(engine) {
            txn.rollback();
            return Err(self.dead_identity_error());
        }
        let current = engine.inner.schema_generation.load(Ordering::Acquire);
        if current != txn_manager.txn_generation {
            txn.rollback();
            return Err(DbError::SerializationConflict);
        }
        let diff = CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        if diff.is_some() {
            txn.rollback();
            return Err(DbError::Internal(
                "catalog writes reached the ordinary commit path; transaction discarded".into(),
            ));
        }
        let stats_catalog = if pending_churn.is_empty() {
            None
        } else {
            Some(engine.inner.catalog.pin())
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
        txn_manager.pending_commit = Some(waiter);
        let result = txn_manager
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        txn_manager.pending_commit = None;
        result?;
        Ok(())
    }

    /// Commit a private DDL transaction with its owned exclusive schema
    /// admission. The guard moves into the publication hook so exclusion
    /// covers validation through publication exactly.
    pub fn commit_ddl_private(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        mut txn: Transaction,
        admission: WriteAdmissionGuard,
        destructive: bool,
    ) -> Result<(), DbError> {
        let preserved = self.take_temp_writes(engine, txn_manager, &mut txn);
        let diff = CatalogDiff::from_write_buf(&txn.context().write_buf)?;
        let catalog = engine.inner.catalog.as_ref().clone();
        let schema_generation = engine.inner.schema_generation.clone();
        let completion: trixdb_storage::CommitCompletion = Box::new(move || {
            if let Some(diff) = diff {
                catalog.publish_diff(diff);
            }
            if destructive {
                schema_generation.fetch_add(1, Ordering::AcqRel);
            }
            drop(admission);
        });
        let waiter = txn.submit_commit(Some(completion))?;
        txn_manager.pending_commit = Some(waiter);
        let result = txn_manager
            .pending_commit
            .as_mut()
            .expect("waiter installed")
            .wait();
        txn_manager.pending_commit = None;
        match &result {
            Ok(_) => {
                let _ = txn_manager
                    .txn_scope
                    .apply_event(TxnEvent::DdlPostcommit);
                self.temp_rows = preserved;
            }
            Err(error)
                if matches!(
                    error,
                    DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                ) =>
            {
                txn_manager.mark_invalidated(error);
            }
            Err(_) => {
                let _ = txn_manager
                    .txn_scope
                    .apply_event(TxnEvent::CommitRolledBack);
            }
        }
        result?;
        Ok(())
    }

    pub fn rollback(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        let _ = engine;
        self.begin_call();
        self.refuse_if_guarded(txn_manager)?;
        self.rollback_scope(txn_manager)
    }

    pub fn rollback_scope(&mut self, txn_manager: &mut TransactionManager) -> Result<(), DbError> {
        txn_manager.rollback_state()
    }

    pub fn savepoint(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        name: &str,
    ) -> Result<(), DbError> {
        self.begin_call();
        txn_manager.repair_pending_statement()?;
        self.ensure_txn(engine, txn_manager)?;
        txn_manager.savepoint(name)
    }

    pub fn rollback_to_savepoint(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        name: &str,
    ) -> Result<(), DbError> {
        self.begin_call();
        txn_manager.repair_pending_statement()?;
        self.ensure_txn(engine, txn_manager)?;
        let result = txn_manager.rollback_to_savepoint(name);
        if let Err(error) = result {
            self.invalidate(txn_manager, format!("savepoint rollback failed: {error}"));
            return Err(error);
        }
        Ok(())
    }

    pub fn release_savepoint(
        &mut self,
        txn_manager: &mut TransactionManager,
        name: &str,
    ) -> Result<(), DbError> {
        self.begin_call();
        txn_manager.repair_pending_statement()?;
        self.release_savepoint_inner(txn_manager, name)
    }

    pub fn release_savepoint_inner(
        &mut self,
        txn_manager: &mut TransactionManager,
        name: &str,
    ) -> Result<(), DbError> {
        let result = txn_manager.release_savepoint(name);
        if let Err(error) = result {
            self.invalidate(txn_manager, format!("savepoint release failed: {error}"));
            return Err(error);
        }
        Ok(())
    }

    /// A statement was refused after it had opened the transaction it would
    /// have run in. Remove that transaction again without touching settings
    /// chosen before the statement or a transaction that was already open.
    pub fn discard_opened_transaction(
        &mut self,
        txn_manager: &mut TransactionManager,
        was_idle: bool,
    ) {
        if !was_idle {
            return;
        }
        txn_manager.pending_statement_frame = None;
        txn_manager.pinned_catalog = None;
        txn_manager.pending_stat_churn.clear();
        txn_manager.saved_stat_churn = None;
        txn_manager.stat_savepoints.clear();
        if !self.guarded(txn_manager) {
            txn_manager.end_txn_scope();
        }
        if let Some(txn) = txn_manager.txn.take() {
            txn.rollback();
        }
    }

    /// Register the session's namespace in storage, once. Never in a
    /// read-only session.
    pub fn register_namespace(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        let _ = txn_manager;
        if self.read_only
            || self.namespace_ensured.as_deref() == Some(self.language.schema.as_str())
        {
            return Ok(());
        }
        ensure_namespace_registered(
            &engine.inner.storage,
            &engine.inner.catalog,
            &self.language.schema,
        )?;
        self.namespace_ensured = Some(self.language.schema.clone());
        self.refresh_user_id(engine);
        Ok(())
    }

    /// Statement frame token helper for engine-owned prepared execution.
    pub fn start_statement_frame(
        &self,
        txn_manager: &mut TransactionManager,
    ) -> Option<StatementFrameToken> {
        txn_manager
            .txn
            .as_mut()
            .map(|txn| txn.push_statement_frame())
    }
}

impl<F> Session<F> {
    pub fn config(&self) -> &LanguageState {
        self.core.config()
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.core.set_read_only(read_only);
    }

    /// Run one client request under the caller's own cancellation token.
    pub fn run_cancellable<T>(
        &mut self,
        cancel: &Cancel,
        work: impl FnOnce(&mut Session<F>) -> T,
    ) -> T {
        struct Restore<'a, F> {
            session: &'a mut Session<F>,
            outer: Option<Cancel>,
        }
        impl<F> Drop for Restore<'_, F> {
            fn drop(&mut self) {
                self.session.core.request_cancel = self.outer.take();
            }
        }
        let outer = self.core.request_cancel.replace(cancel.clone());
        let scope = Restore {
            session: self,
            outer,
        };
        work(&mut *scope.session)
    }

    pub fn cancellation(&self) -> CancelHandle {
        self.core.cancellation()
    }

    #[cfg(feature = "test-support")]
    pub fn set_plan_controls(&mut self, controls: trixdb_ir::controls::PlanControls) {
        self.core.set_plan_controls(controls);
    }

    #[cfg(feature = "test-support")]
    pub fn plan_controls(&self) -> trixdb_ir::controls::PlanControls {
        self.core.plan_controls()
    }

    #[cfg(feature = "test-support")]
    pub fn plan_stats(&self) -> trixdb_ir::controls::PlanStatsSnapshot {
        self.core.plan_stats()
    }

    #[cfg(feature = "test-support")]
    pub fn reset_plan_stats(&mut self) {
        self.core.reset_plan_stats();
    }

    pub fn isolation_level(&self) -> IsolationLevel {
        self.core.effective_isolation(&self.txn_manager)
    }

    pub fn in_transaction(&self) -> bool {
        self.txn_manager.txn.is_some()
    }

    pub fn transaction_status(&self) -> TxnState {
        self.txn_manager.txn_scope.clone()
    }

    pub fn transaction_state(&self) -> &TxnState {
        &self.txn_manager.txn_scope
    }

    pub fn active_scope_id(&self) -> Option<ScopeId> {
        self.core.active_scope_id(&self.txn_manager)
    }

    pub fn begin_explicit_transaction(&mut self) -> Result<ScopeId, DbError> {
        self.core
            .begin_explicit_transaction(&mut self.txn_manager)
    }

    pub fn begin_guarded_transaction(&mut self) -> Result<ScopeId, DbError> {
        self.core
            .begin_guarded_transaction(&mut self.txn_manager)
    }

    pub fn commit_guarded(&mut self, scope: ScopeId) -> Result<CommitSettlement, DbError> {
        self.core
            .commit_guarded(&self.engine, &mut self.txn_manager, scope)
    }

    pub fn rollback_guarded(&mut self, scope: ScopeId) -> Result<(), DbError> {
        self.core
            .rollback_guarded(&self.engine, &mut self.txn_manager, scope)
    }

    pub fn invalidate(&mut self, reason: impl Into<String>) {
        self.core.invalidate(&mut self.txn_manager, reason);
    }

    pub fn autocommit(&self) -> bool {
        self.core.business_autocommit()
    }

    pub fn set_autocommit(&mut self, enabled: bool) {
        self.core.set_autocommit(enabled);
    }

    pub fn commit(&mut self) -> Result<(), DbError> {
        self.core.commit(&self.engine, &mut self.txn_manager)
    }

    pub fn commit_outcome(&mut self) -> Result<CommitSettlement, DbError> {
        self.core
            .commit_outcome(&self.engine, &mut self.txn_manager)
    }

    pub fn rollback(&mut self) -> Result<(), DbError> {
        self.core.rollback(&self.engine, &mut self.txn_manager)
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .savepoint(&self.engine, &mut self.txn_manager, name)
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .rollback_to_savepoint(&self.engine, &mut self.txn_manager, name)
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .release_savepoint(&mut self.txn_manager, name)
    }

    /// The checks every prepared execution shares, single or batched: the
    /// handle belongs to this engine, was compiled under this session's
    /// context and matches the catalog generation the transaction (or the next
    /// one) pins. A failing handle fails before any side effect.
    pub fn validate_handle<T: PreparedArtifacts>(
        &self,
        stmt: &Prepared<T>,
    ) -> Result<(), DbError> {
        self.validate_handle_identity(stmt)?;
        self.validate_handle_generation(stmt)
    }

    /// Whose handle it is: this engine, compiled under this session context.
    pub fn validate_handle_identity<T: PreparedArtifacts>(
        &self,
        stmt: &Prepared<T>,
    ) -> Result<(), DbError> {
        let bind = ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if let Err(error) = stmt.validate_identity(&self.engine, &bind) {
            self.core
                .instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            return Err(error);
        }
        Ok(())
    }

    /// Whether a compiled artifact's validity proof still matches `cut`.
    pub fn validity_matches_cut(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &trixdb_catalog::CatalogState,
    ) -> bool {
        let bind = ContextFingerprint::from_config(&self.core.language).to_bind_key();
        validity.matches_with_objects(
            self.engine.inner.engine_id,
            &bind,
            cut.generation(),
            |object| crate::prepared::object_version_matches(object, cut),
        )
    }

    /// Typed stale-handle error for a proof that no longer matches `cut`.
    pub fn stale_validity_error(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &trixdb_catalog::CatalogState,
    ) -> Option<DbError> {
        if self.validity_matches_cut(validity, cut) {
            return None;
        }
        let bind = ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if !validity.bind.same_context(&bind) {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::ContextChanged,
            ))
        } else {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::CatalogChanged {
                    compiled: validity.catalog_generation,
                    pinned: cut.generation(),
                },
            ))
        }
    }

    /// Whether the catalog the handle was compiled against is still the one the
    /// transaction (or the next one after an RC refresh) pins, and every
    /// recorded object dependency still matches that pinned cut (G05.B).
    pub fn validate_handle_generation<T: PreparedArtifacts>(
        &self,
        stmt: &Prepared<T>,
    ) -> Result<(), DbError> {
        let cut = if self.txn_manager.txn.is_some()
            && self.core.effective_isolation(&self.txn_manager) == IsolationLevel::ReadCommitted
            && self.txn_manager.batch_scope.is_none()
        {
            self.engine.inner.catalog.pin()
        } else {
            self.txn_manager
                .pinned_catalog
                .clone()
                .unwrap_or_else(|| self.engine.inner.catalog.pin())
        };
        let bind = ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if let Err(error) = stmt.validate_cut(&bind, self.engine.inner.engine_id, &cut) {
            self.core
                .instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            return Err(error);
        }
        Ok(())
    }

    pub fn user(&self) -> &str {
        &self.core.language.user
    }

    pub fn current_schema(&self) -> &str {
        &self.core.language.schema
    }
}

/// Source-language entry points supplied by the frontend for the engine session.
pub trait SessionFrontend: crate::program::PreparedBatchFrontend {
    fn last_fault_context(session: &Session<Self>) -> trixdb_core::FaultContext;

    fn reset_frontend(&mut self);

    fn execute(
        session: &mut Session<Self>,
        sql: &str,
        binds: &[Value],
    ) -> Result<Execution, DbError>;

    fn query(
        session: &mut Session<Self>,
        sql: &str,
        binds: &[Value],
    ) -> Result<QueryCursor, DbError>;

    fn execute_prepared(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        args: &[Value],
    ) -> Result<Execution, DbError>;

    fn execute_prepared_typed(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        args: &[trixdb_core::OwnedBind],
    ) -> Result<Execution, DbError>;

    fn execute_many(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        rows: &[Vec<Value>],
    ) -> Result<MutationResult, BatchFailure>;

    fn prepare(session: &mut Session<Self>, sql: &str) -> Result<Prepared<Self::Artifacts>, DbError>;

    fn prepare_typed(
        session: &mut Session<Self>,
        sql: &str,
        params: &[BoundParam],
    ) -> Result<Prepared<Self::Artifacts>, DbError>;

    fn execute_prepared_bound(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        params: &[BoundParam],
    ) -> Result<Execution, DbError>;

    fn query_prepared_bound(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError>;

    fn execute_statement_ref(
        session: &mut Session<Self>,
        statement: StatementRef<'_, Self::Artifacts>,
        params: &[BoundParam],
    ) -> Result<Execution, DbError>;

    fn query_statement_ref(
        session: &mut Session<Self>,
        statement: StatementRef<'_, Self::Artifacts>,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError>;
}

impl<F: SessionFrontend> Session<F> {
    pub fn last_fault_context(&self) -> trixdb_core::FaultContext {
        F::last_fault_context(self)
    }

    /// Return a pooled session to its opening state, rolling back an active
    /// transaction. Any open cursor retains its own snapshot.
    pub fn reset(&mut self) -> Result<(), DbError> {
        self.core.reset(&self.engine, &mut self.txn_manager, &self.config)?;
        self.frontend.reset_frontend();
        Ok(())
    }

    pub fn execute(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<Execution, DbError> {
        F::execute(self, sql, binds)
    }

    /// Execute one row-producing statement and return its cursor directly
    /// (E4): the convenience surface for the dominant embedded case. Kinds
    /// are validated against the parsed statement BEFORE any execution â€”
    /// a mutation or command passed here fails without touching data,
    /// consuming sequences or opening transaction state beyond the parse
    /// preamble. The cursor is lazy exactly as `execute` cursors are.
    pub fn query(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<QueryCursor, DbError> {
        F::query(self, sql, binds)
    }

    /// Execute a prepared handle with argument values (P2). Engine identity,
    /// context fingerprint and schema generation are validated before any
    /// data access; a stale handle fails before any side effect and must be
    /// re-prepared and re-described.
    pub fn execute_prepared(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        args: &[Value],
    ) -> Result<Execution, DbError> {
        F::execute_prepared(self, stmt, args)
    }

    /// Execute a prepared handle with owned binds. A NULL keeps the domain
    /// the caller supplied and is checked against the handle's parameter
    /// metadata before any side effect. The value stored for the cell is
    /// still [`Value::Null`].
    pub fn execute_prepared_typed(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        args: &[trixdb_core::OwnedBind],
    ) -> Result<Execution, DbError> {
        F::execute_prepared_typed(self, stmt, args)
    }

    /// Execute one mutation shape for many argument rows atomically (P2):
    /// one statement undo scope across the batch, one commit on complete
    /// success in autocommit mode, no partial application. On the first
    /// failure the original error is returned with the zero-based row index
    /// and every batch effect is undone; independent sequence allocations
    /// persist, matching ordinary statement atomicity.
    ///
    /// The batch is admitted once against the session restrictions (read-only
    /// session, `READ ONLY` transaction) and authorized once per catalog cut,
    /// before a transaction is opened or any sequence value, rowid or lock is
    /// taken; its rows reuse that authorization on the compiled path and on
    /// the per-row path alike.
    ///
    /// An empty batch validates the handle and returns zero affected rows. It
    /// is not admitted and has no effect: no transaction, namespace write or
    /// sequence value, and no privilege check.
    pub fn execute_many(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        rows: &[Vec<Value>],
    ) -> Result<MutationResult, BatchFailure> {
        F::execute_many(self, stmt, rows)
    }

    pub fn prepare(&mut self, sql: &str) -> Result<Prepared<F::Artifacts>, DbError> {
        F::prepare(self, sql)
    }

    /// Prepare with the bind types the caller will declare, given as sample
    /// parameters (their values are not read). The description then types
    /// every column computed from a bind, including a bind projected as it is,
    /// which has no type of its own.
    pub fn prepare_typed(
        &mut self,
        sql: &str,
        params: &[BoundParam],
    ) -> Result<Prepared<F::Artifacts>, DbError> {
        F::prepare_typed(self, sql, params)
    }

    /// Execute a prepared handle with explicit bind metadata. Typed NULL
    /// domains and declared bind types are validated against the compiler's
    /// parameter description, and each value must be exactly representable in
    /// its declared type, before the ordinary prepared path runs.
    pub fn execute_prepared_bound(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        params: &[BoundParam],
    ) -> Result<Execution, DbError> {
        F::execute_prepared_bound(self, stmt, params)
    }

    /// Execute a prepared row query after row-only preflight, returning its
    /// cursor directly. A mutation or command handle is refused before any
    /// execution side effect.
    pub fn query_prepared_bound(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError> {
        F::query_prepared_bound(self, stmt, params)
    }

    /// Execute a [`crate::prepared::StatementRef`] with explicit bind metadata.
    /// Prepared handles retain full typed validation; raw SQL with typed
    /// metadata is validated through a prepared descriptor when the statement
    /// is preparable.
    pub fn execute_statement_ref(
        &mut self,
        statement: StatementRef<'_, F::Artifacts>,
        params: &[BoundParam],
    ) -> Result<Execution, DbError> {
        F::execute_statement_ref(self, statement, params)
    }

    /// Execute a [`crate::prepared::StatementRef`] as a row-only query with
    /// preflight classification and explicit bind metadata validation.
    pub fn query_statement_ref(
        &mut self,
        statement: StatementRef<'_, F::Artifacts>,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError> {
        F::query_statement_ref(self, statement, params)
    }
}

impl<F> Session<F> {
    /// Run an interpreted block with a single cancellation scope and savepoint.
    pub fn execute_procedural_block<T>(
        &mut self,
        clear_origin: impl FnOnce(&mut F),
        run: impl FnOnce(&mut Self, Cancel) -> Result<T, DbError>,
        convert_output: impl FnOnce(T) -> Result<Vec<trixdb_compiler_port::PlsqlOutBind<QueryCursor>>, DbError>,
    ) -> Result<Execution, DbError> {
        const BLOCK_SAVEPOINT: &str = "TRIXDB$BLOCK";
        self.core.repair_pending_statement(&mut self.txn_manager)?;
        // A block that runs no SQL reaches no privilege check; the identity
        // rule refuses it here.
        self.core.require_live_identity(&self.engine, &mut self.txn_manager)?;
        // One cancellation generation covers the whole block; a block run by
        // EXECUTE IMMEDIATE shares its caller's.
        let outer = self.core.block_cancel.clone();
        if outer.is_none() {
            clear_origin(&mut self.frontend);
        }
        let (cancel, slot_guard) = match &outer {
            Some(cancel) => (cancel.clone(), CancelSlotGuard::none()),
            None => self.core.open_statement_cancel()?,
        };
        // A guarded scope must survive a failing block, so the block savepoint
        // is taken even when the guard has run no statement yet.
        if self.core.guarded(&self.txn_manager) {
            self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
        }
        let started_in = self.txn_manager.txn.as_ref().map(|txn| txn.txn_id());
        if started_in.is_some() {
            self.savepoint(BLOCK_SAVEPOINT)?;
        }
        self.core.block_cancel = Some(cancel.clone());
        let result = run(self, cancel.clone());
        self.core.block_cancel = outer;
        let out_binds = match result {
            Ok(out_binds) => {
                if started_in.is_some() {
                    self.core.release_savepoint_inner(&mut self.txn_manager, BLOCK_SAVEPOINT)?;
                }
                out_binds
            }
            Err(error) => {
                match started_in {
                    Some(_) if self.rollback_to_savepoint(BLOCK_SAVEPOINT).is_ok() => {
                        if let Err(release_error) = self.core.release_savepoint_inner(&mut self.txn_manager, BLOCK_SAVEPOINT) {
                            self.invalidate(format!(
                                "block savepoint release failed: {release_error}"
                            ));
                            return Err(release_error);
                        }
                    }
                    // The block rolled back to an earlier savepoint: the
                    // transaction is the caller's and stays.
                    Some(id) if self.txn_manager.txn.as_ref().is_some_and(|txn| txn.txn_id() == id) => {}
                    // What is left is the block's own work, also after it
                    // committed or rolled back.
                    _ => self.rollback()?,
                }
                return Err(error);
            }
        };
        if self.core.block_cancel.is_none() && self.autocommit() {
            self.commit()?;
        }
        // A returned cursor keeps the block's cancellation generation while
        // the client fetches from it.
        let mut slot_guard = Some(slot_guard);
        let mut out_binds = convert_output(out_binds)?;
        for bind in &mut out_binds {
            if let trixdb_compiler_port::VarValue::Cursor(cursor) = &mut bind.value
                && self.core.block_cancel.is_none()
                && let Some(flag) = cancel.flag_arc()
                && let Some(guard) = slot_guard.take()
            {
                cursor.attach_cancel(crate::cursor::CursorCancelGuard::new(
                    self.core.cancel_handle.clone(),
                    flag,
                ));
                guard.disarm();
            }
        }
        Ok(Execution {
            outcome: Outcome::Plsql(out_binds),
            status: SessionStatus {
                in_transaction: self.txn_manager.txn.is_some(),
                autocommit: self.autocommit(),
                warning_count: self.core.language.warning_count,
            },
        })
    }
}
