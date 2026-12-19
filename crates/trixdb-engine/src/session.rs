//! The session: identity, settings, transaction state and the public entry
//! points every caller uses.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use trixdb_catalog::{
    BUILTIN_ROLES, CatalogDiff, CatalogState, PrincipalKind, TableDef, TableExtras, TempTableScope,
    ensure_namespace_registered,
};
use trixdb_compiler_port::procedure::OutputBuffer;
use trixdb_compiler_port::{
    Assigned, ProceduralEntry, SessionChange, SessionStatement, SettingScope, Source, Statement,
    StatementAction, TxnAction,
};
use trixdb_core::cancel::{Cancel, CancelHandle};
use trixdb_core::{
    ColumnMeta, DataType, DbError, FaultContext, IdentityFault, IsolationLevel, Phase, Row, Rule,
    ScopeId, TxnEvent, TxnState, Value,
};
use trixdb_executor::seqproj::SequenceCurrval;
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::mysql::Ty;
use trixdb_storage::{Transaction, WriteOp};

use crate::admission::AdmissionEvent;
use crate::config::{LanguageState, SessionConfig};
use crate::cursor::{CursorRegistry, QueryCursor};
use crate::engine::{Engine, WriteAdmissionGuard};
use crate::execution::Call;
use crate::prepared::validate_bind_arguments;
use crate::result::{Execution, Outcome};
use crate::rights::{EffectiveRights, FunctionOutput, NameScope, RightsSubject};
use crate::statement_cache::{CacheStats, ParseLanguage, Resolved, StatementCache};
use crate::transaction::{CommitSettlement, TransactionManager};

/// A handle compiled for SQL text under the bind types it declared.
pub(crate) type TypedHandle = (
    String,
    Vec<Option<trixdb_core::DataType>>,
    crate::prepared::Prepared,
);

/// Top-level rights and what they were built from.
pub(crate) type CachedRights = (RightsInputs, Arc<crate::rights::RightsContext>);

/// What a top-level statement's rights are built from.
/// The live catalog is compared by identity: a grant or revoke publishes a
/// new one without necessarily changing the generation objects are cut at.
#[derive(Debug, Clone)]
pub(crate) struct RightsInputs {
    pub(crate) cut: u64,
    pub(crate) live: Arc<trixdb_catalog::CatalogState>,
    pub(crate) identity: SessionIdentity,
    pub(crate) user: String,
    pub(crate) read_only: bool,
    pub(crate) txn_read_only: bool,
}

/// The identity a session was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIdentity {
    Owner,
    Development,
    Principal(u64),
}

/// A stored unit running inside a session: the rights it runs with and the
/// name scope the session had before it started, restored when it ends.
pub(crate) struct DefinerFrame {
    rights: EffectiveRights,
    outer: NameScope,
    /// Owner and name of the unit.
    unit: (String, String),
}

/// One connection's state. It owns no data: storage, the catalog and the
/// compiler belong to the engine, which every session of a database shares.
pub struct Session {
    pub(crate) engine: Engine,
    config: SessionConfig,
    pub(crate) core: SessionCore,
    pub(crate) txn_manager: TransactionManager,
    /// Statements parsed and compiled in this session.
    pub(crate) statements: RefCell<StatementCache>,
    /// The binding key of the settings the last statement ran under, with the
    /// fingerprint it was built from. Every execution checks its programs
    /// against the key; building it allocates, comparing the fingerprint with
    /// the live settings does not.
    bind_key: RefCell<Option<(crate::result::ContextFingerprint, Arc<trixdb_ir::BindKey>)>>,
    /// The rights of the last top-level statement and what they were built
    /// from; the next statement reuses them while nothing of that changed.
    pub(crate) rights: RefCell<Option<CachedRights>>,
    /// Handles compiled for SQL text run with typed binds (the network
    /// listeners' path), keyed by the text and the declared types, most
    /// recently used first. A handle the catalog or the session's settings
    /// outdated fails validation before any effect and is compiled again.
    pub(crate) typed_handles: RefCell<Vec<TypedHandle>>,
    /// The stored units running inside the current statement, innermost last.
    /// Empty outside stored code. The session's restrictions are not here:
    /// they are read from the session whenever rights are used.
    pub(crate) frames: Vec<DefinerFrame>,
    /// `CURRVAL` per sequence, the last generated id and statement warnings.
    pub(crate) sequences: SequenceCurrval,
    /// Present while a `RETURNING ... INTO` statement of a block runs: the rows
    /// it returns.
    pub(crate) returning: Option<Vec<Row>>,
    /// `DBMS_OUTPUT` lines, kept between blocks until the client reads them.
    pub(crate) output: OutputBuffer,
    /// What functions called from queries wrote, and where a failure came from.
    pub(crate) function_output: Arc<FunctionOutput>,
    pub(crate) batch_counts: Option<Vec<u64>>,
    /// The diagnostics area of the last statement.
    /// Result sets the running call has sent so far.
    pub(crate) results: Vec<QueryCursor>,
    /// Statements prepared by name.
    pub(crate) named: std::collections::HashMap<String, Arc<Statement>>,
    /// The last statement's retry flag, which the next one reuses when no
    /// function service kept it.
    pub(crate) retry: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "test-support")]
    pub(crate) observers: crate::admission::Observers,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(locks) = &self.core.language.named_locks.0 {
            locks.close();
        }
        if let Some(owner) = self.core.table_lock_owner {
            self.engine.inner.storage.release_lock_owner(owner);
        }
        self.engine.release_session();
    }
}

/// The temporary tables one session created. Their definitions never enter
/// the shared catalog; each statement sees them through a cut overlaid with
/// this state. Table ids are unique across the database so their private rows
/// and guards can be stripped from every commit by id.
#[derive(Default)]
pub(crate) struct SessionTempTables {
    tables: BTreeMap<(String, String), Arc<TableDef>>,
    extras: BTreeMap<u32, Arc<TableExtras>>,
    /// Every id this session ever created, including dropped tables, so a
    /// commit still strips residual writes of a table dropped mid-transaction.
    ids: BTreeSet<u32>,
    epoch: u64,
    cache: Option<SessionTempCache>,
}

struct SessionTempCache {
    base: Arc<CatalogState>,
    epoch: u64,
    cut: Arc<CatalogState>,
}

impl SessionTempTables {
    pub(crate) fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    pub(crate) fn contains(&self, schema: &str, name: &str) -> bool {
        self.tables
            .contains_key(&(schema.to_string(), name.to_string()))
    }

    pub(crate) fn insert(&mut self, table: TableDef, extras: TableExtras) {
        let id = table.id;
        self.ids.insert(id);
        self.tables
            .insert((table.schema.clone(), table.name.clone()), Arc::new(table));
        self.extras.insert(id, Arc::new(extras));
        self.bump();
    }

    pub(crate) fn remove(&mut self, schema: &str, name: &str) -> Option<Arc<TableDef>> {
        let key = (schema.to_string(), name.to_string());
        let table = self.tables.remove(&key)?;
        self.extras.remove(&table.id);
        self.bump();
        Some(table)
    }

    pub(crate) fn clear(&mut self) {
        self.tables.clear();
        self.extras.clear();
        self.ids.clear();
        self.bump();
    }

    fn bump(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.cache = None;
    }

    fn active_scopes(&self) -> BTreeMap<u32, TempTableScope> {
        self.extras
            .iter()
            .map(|(id, extras)| {
                (
                    *id,
                    extras.temporary.unwrap_or(TempTableScope::PreserveRows),
                )
            })
            .collect()
    }

    fn all_ids(&self) -> &BTreeSet<u32> {
        &self.ids
    }

    pub(crate) fn overlay(
        &mut self,
        base: Arc<CatalogState>,
        generation: impl FnOnce() -> u64,
    ) -> Arc<CatalogState> {
        if self.tables.is_empty() {
            return base;
        }
        if let Some(cache) = &self.cache
            && cache.epoch == self.epoch
            && Arc::ptr_eq(&cache.base, &base)
        {
            return Arc::clone(&cache.cut);
        }
        let cut = Arc::new(base.with_session_temporaries(
            Arc::new(self.tables.clone()),
            Arc::new(self.extras.clone()),
            generation(),
        ));
        self.cache = Some(SessionTempCache {
            base,
            epoch: self.epoch,
            cut: Arc::clone(&cut),
        });
        cut
    }
}

/// One table held by this session's active `LOCK TABLES` statement.
#[derive(Debug, Clone)]
pub(crate) struct SessionTableLockEntry {
    pub(crate) write: bool,
}

/// Parser-free mutable session state. Engine operations, cursors, transactions
/// and cancellation all read or update this state directly.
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
    pub temp_rows: BTreeMap<RowKey, Vec<u8>>,
    /// Session-local temporary table definitions overlaid on every catalog cut.
    pub(crate) session_temporaries: Arc<std::sync::Mutex<SessionTempTables>>,
    /// Set while an anonymous block runs: the token all its statements share.
    pub block_cancel: Option<Cancel>,
    /// The statements of the running block end their own transactions, as they
    /// would outside it.
    pub block_commits: bool,
    /// The caller's token for the request being run.
    pub request_cancel: Option<Cancel>,
    /// Refuse every statement that would change data or definitions.
    pub read_only: bool,
    /// The client asked for its connection to end with the transaction.
    pub release_requested: bool,
    /// Session-duration table locks from MySQL `LOCK TABLES`, keyed by table id.
    pub(crate) table_locks: BTreeMap<u32, SessionTableLockEntry>,
    /// Storage lock-table owner id for `table_locks`, allocated lazily.
    pub(crate) table_lock_owner: Option<u64>,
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
            session_temporaries: Arc::new(std::sync::Mutex::new(SessionTempTables::default())),
            block_cancel: None,
            block_commits: false,
            request_cancel: None,
            read_only,
            release_requested: false,
            table_locks: BTreeMap::new(),
            table_lock_owner: None,
        }
    }
}

/// Rows a session preserves in `ON COMMIT PRESERVE ROWS` temporary tables.
/// A stored row's partition and key, owned.
pub type RowKey = (trixdb_core::PartitionId, Vec<u8>);
pub type TempRows = BTreeMap<RowKey, Vec<u8>>;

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
    pub fn open_statement_cancel(&mut self) -> Result<(Cancel, CancelSlotGuard), DbError> {
        let request = self
            .request_cancel
            .as_ref()
            .and_then(|cancel| Some((cancel.clone(), cancel.signal()?)));
        let (cancel, signal) = match request {
            Some((cancel, signal)) => {
                cancel.check()?;
                (cancel, signal)
            }
            None => self.cancel_handle.next_statement(),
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
    pub fn reset_plan_stats(&self) {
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

    /// Whether this session holds any session-local temporary table.
    pub(crate) fn has_session_temporary_tables(&self) -> bool {
        !self
            .session_temporaries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Make the rows this session preserved visible to a new transaction.
    pub fn restore_temp_rows(&mut self, engine: &Engine, txn_manager: &mut TransactionManager) {
        if self.temp_rows.is_empty() {
            return;
        }
        let catalog = engine.inner.catalog.pin();
        let mut tables: BTreeMap<u32, TempTableScope> = catalog.temporary_tables().collect();
        tables.extend(
            self.session_temporaries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active_scopes(),
        );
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

    /// Release every session-duration table lock held by this connection.
    pub(crate) fn release_table_locks(&mut self, engine: &Engine) {
        if let Some(owner) = self.table_lock_owner {
            engine.inner.storage.release_lock_owner(owner);
        }
        self.table_locks.clear();
    }

    /// The storage lock-table owner id of this session's table locks.
    pub(crate) fn table_lock_owner(&mut self, engine: &Engine) -> u64 {
        if let Some(owner) = self.table_lock_owner {
            return owner;
        }
        let owner = engine.inner.storage.new_session_lock_owner();
        self.table_lock_owner = Some(owner);
        owner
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
        let temporaries = self
            .session_temporaries
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        tables.extend(temporaries.active_scopes());
        for id in temporaries.all_ids() {
            tables.entry(*id).or_insert(TempTableScope::DeleteRows);
        }
        let preserve_ids: std::collections::BTreeSet<u32> = tables
            .iter()
            .filter(|(_, scope)| **scope == TempTableScope::PreserveRows)
            .map(|(id, _)| *id)
            .collect();
        preserved.retain(|(_, key), _| {
            key.first_chunk::<4>()
                .is_some_and(|id| preserve_ids.contains(&u32::from_be_bytes(*id)))
        });
        for (table_id, scope) in tables {
            let start_key = table_id.to_be_bytes().to_vec();
            let end_key = (table_id + 1).to_be_bytes().to_vec();
            let start: RowKey = (0, start_key.clone());
            let end: RowKey = (0, end_key.clone());
            let context = txn.context_mut();
            let keys: Vec<Vec<u8>> = context
                .write_buf
                .get(&0)
                .map(|part| {
                    part.range(start_key..end_key)
                        .map(|(key, _)| key.clone())
                        .collect()
                })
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
            context.conflict_keys.retain(|(partition, key)| {
                (*partition, &key[..]) < (start.0, &start.1[..])
                    || (*partition, &key[..]) >= (end.0, &end.1[..])
            });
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
                "cannot reset a session while a streaming cursor is open; close it first".into(),
            ));
        }
        if Arc::strong_count(&self.instrumentation) != 1 {
            return Err(DbError::Unsupported(
                "cannot reset a session while a cursor shares its instrumentation".into(),
            ));
        }
        txn_manager.guard_scope = None;
        self.rollback(engine, txn_manager)?;
        self.release_table_locks(engine);
        txn_manager.txn_scope.apply_event(TxnEvent::Reset)?;
        let connection_id = self.language.connection_id;
        self.language = LanguageState::from_config(config);
        self.language.connection_id = connection_id;
        let isolation = self.language.inherit(&engine.inner.globals);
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
        txn_manager.session_isolation =
            isolation.unwrap_or_else(|| self.language.semantics().default_isolation);
        txn_manager.txn_isolation = None;
        txn_manager.txn_read_only = None;
        txn_manager.session_read_only = false;
        txn_manager.read_view = None;
        self.release_requested = false;
        self.temp_rows.clear();
        self.session_temporaries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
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
        if let Some(txn) = txn_manager.txn.as_mut() {
            txn.set_session_lock_owner(self.table_lock_owner);
        }
        Ok(())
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

    /// Effective autocommit: the configured flag suspended by an explicit
    /// scope, a running batch or an anonymous block.
    pub fn effective_autocommit(&self, txn_manager: &TransactionManager) -> bool {
        self.language.autocommit
            && !txn_manager.txn_scope.is_explicit()
            && txn_manager.batch_scope.is_none()
            && (self.block_cancel.is_none() || self.block_commits)
    }

    pub fn effective_isolation(&self, txn_manager: &TransactionManager) -> IsolationLevel {
        txn_manager
            .txn_isolation
            .unwrap_or(txn_manager.session_isolation)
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
            // Under autocommit the statement is a transaction of its own, which
            // ends with the savepoint in it.
            TxnAction::Savepoint(_)
                if self.language.semantics().explicit_transactions
                    && self.language.autocommit
                    && txn_manager.txn_scope.is_idle() =>
            {
                Ok(())
            }
            TxnAction::Savepoint(name) => self.savepoint(engine, txn_manager, &name),
            TxnAction::ReleaseSavepoint(name) => self.release_savepoint(txn_manager, &name),
            TxnAction::Chain { commit } => {
                let (isolation, read_only) = (txn_manager.txn_isolation, txn_manager.txn_read_only);
                if commit {
                    self.commit(engine, txn_manager)?;
                } else {
                    self.rollback(engine, txn_manager)?;
                }
                txn_manager.txn_isolation = isolation;
                txn_manager.txn_read_only = read_only;
                self.enter_explicit_scope(txn_manager)
            }
            TxnAction::Release { commit } => {
                if commit {
                    self.commit(engine, txn_manager)?;
                } else {
                    self.rollback(engine, txn_manager)?;
                }
                self.release_requested = true;
                Ok(())
            }
            TxnAction::Begin {
                read_only,
                isolation,
                consistent_snapshot,
            } => {
                if !self.language.semantics().explicit_transactions {
                    return Err(DbError::Unsupported(
                        "START TRANSACTION is MySQL syntax; Oracle transactions begin implicitly"
                            .into(),
                    ));
                }
                txn_manager.repair_pending_statement()?;
                self.refuse_if_guarded(txn_manager)?;
                // MySQL's `START TRANSACTION` implicitly releases LOCK TABLES.
                self.release_table_locks(engine);
                // `SET TRANSACTION` before this statement was about the
                // transaction it starts, not about the one it ends.
                let chosen = if txn_manager.txn.is_none() && txn_manager.txn_scope.is_idle() {
                    (txn_manager.txn_isolation, txn_manager.txn_read_only)
                } else {
                    (None, None)
                };
                self.commit(engine, txn_manager)?;
                txn_manager.txn_isolation = isolation.or(chosen.0);
                txn_manager.txn_read_only = read_only.or(chosen.1);
                self.enter_explicit_scope(txn_manager)?;
                if consistent_snapshot
                    && txn_manager.effective_isolation() == IsolationLevel::RepeatableRead
                {
                    self.ensure_txn(engine, txn_manager)?;
                    txn_manager.take_read_view();
                }
                Ok(())
            }
            TxnAction::SetTransaction {
                scope,
                read_only,
                isolation,
            } => {
                let semantics = self.language.semantics();
                if scope == SettingScope::NextTransaction {
                    // A `START TRANSACTION` that has run nothing is in progress
                    // too.
                    if txn_manager.txn.is_some() || txn_manager.txn_scope.is_explicit() {
                        return Err(DbError::Rule(Rule::SetTransactionNotFirst));
                    }
                    if isolation.is_some() {
                        txn_manager.txn_isolation = isolation;
                    }
                    if read_only.is_some() {
                        txn_manager.txn_read_only = read_only;
                    }
                    // Oracle's READ ONLY reads one cut.
                    if read_only == Some(true) && semantics.strict_transaction_modes {
                        txn_manager.txn_isolation = Some(IsolationLevel::Snapshot);
                    }
                    return Ok(());
                }
                if scope == SettingScope::Global {
                    return Err(DbError::Unsupported(
                        "SET GLOBAL TRANSACTION: transaction defaults belong to each session"
                            .into(),
                    ));
                }
                if let Some(isolation) = isolation {
                    txn_manager.session_isolation = isolation;
                    self.language.variables.record(
                        "transaction_isolation",
                        Value::Varchar(
                            match isolation {
                                IsolationLevel::ReadUncommitted => "READ-UNCOMMITTED",
                                IsolationLevel::ReadCommitted => "READ-COMMITTED",
                                IsolationLevel::RepeatableRead => "REPEATABLE-READ",
                                IsolationLevel::Serializable => "SERIALIZABLE",
                                IsolationLevel::Snapshot => "SERIALIZABLE",
                            }
                            .into(),
                        ),
                    );
                }
                if let Some(read_only) = read_only {
                    txn_manager.session_read_only = read_only;
                    self.language
                        .variables
                        .record("transaction_read_only", Value::Int64(i64::from(read_only)));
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
                // Turning it on ends the open transaction; saying it again does not.
                if enabled && !self.language.autocommit {
                    self.commit(engine, txn_manager)?;
                    self.language.autocommit = true;
                } else {
                    self.language.autocommit = enabled;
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
        txn_manager.txn_read_only = None;
        let Some(mut txn) = txn_manager.txn.take() else {
            let _ = txn_manager.txn_scope.apply_event(TxnEvent::CommitSettled);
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
                let _ = txn_manager.txn_scope.apply_event(TxnEvent::CommitSettled);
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
                let _ = txn_manager.txn_scope.apply_event(TxnEvent::DdlPostcommit);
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
        // Naming a savepoint that does not exist undoes nothing and leaves the
        // transaction as it is.
        if !txn_manager.has_savepoint(name) {
            return Err(DbError::SavepointMissing(name.to_string()));
        }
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
        if !txn_manager.has_savepoint(name) {
            return Err(DbError::SavepointMissing(name.to_string()));
        }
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

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. Returns whether the database did not know it yet.
    pub fn register_namespace(&mut self, engine: &Engine) -> Result<bool, DbError> {
        let schema = &self.language.schema;
        if self.read_only || self.namespace_ensured.as_ref() == Some(schema) {
            return Ok(false);
        }
        let missing = engine
            .inner
            .catalog
            .pin()
            .namespace_user_id(schema)
            .is_none();
        ensure_namespace_registered(&engine.inner.storage, &engine.inner.catalog, schema)?;
        self.namespace_ensured = Some(schema.clone());
        self.refresh_user_id(engine);
        Ok(missing)
    }
}

/// Read access and settings.
impl Session {
    /// The binding key of this session's current settings.
    pub(crate) fn bind_key(&self) -> Arc<trixdb_ir::BindKey> {
        let mut cache = self.bind_key.borrow_mut();
        if let Some((fingerprint, key)) = cache.as_ref()
            && fingerprint.matches(&self.core.language)
        {
            return Arc::clone(key);
        }
        let fingerprint = crate::result::ContextFingerprint::from_config(&self.core.language);
        let key = Arc::new(fingerprint.to_bind_key());
        *cache = Some((fingerprint, Arc::clone(&key)));
        key
    }

    pub(crate) fn open(
        engine: &Engine,
        config: SessionConfig,
        identity: SessionIdentity,
        closed: bool,
    ) -> Self {
        engine.register_session();
        let mut language = LanguageState::from_config(&config);
        let isolation = language.inherit(&engine.inner.globals);
        language.connection_id = engine
            .inner
            .connections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let isolation = isolation.unwrap_or_else(|| language.semantics().default_isolation);
        let mut core = SessionCore::new(
            language,
            CursorRegistry::new(),
            Arc::new(PlanInstrumentation::new()),
            config.read_only,
        );
        core.language.named_locks = engine.inner.named_locks.session(
            core.language.connection_id,
            core.cancel_handle.clone(),
        );
        core.identity = identity;
        core.refresh_user_id(engine);
        Self {
            function_output: FunctionOutput::new(Arc::clone(&engine.inner.compiler)),
            retry: Arc::default(),
            engine: engine.clone(),
            config,
            core,
            txn_manager: TransactionManager::new(isolation, closed),
            statements: RefCell::default(),
            bind_key: RefCell::default(),
            rights: RefCell::default(),
            typed_handles: RefCell::default(),
            frames: Vec::new(),
            sequences: SequenceCurrval::new(),
            returning: None,
            output: OutputBuffer::new(),
            batch_counts: None,
            results: Vec::new(),
            named: Default::default(),
            #[cfg(feature = "test-support")]
            observers: crate::admission::Observers::default(),
        }
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn config(&self) -> &LanguageState {
        &self.core.language
    }

    /// What a MySQL connection brings: its number and the collation its client
    /// named, which counts as `SET NAMES`.
    pub fn set_connection(&mut self, id: u64, collation: Option<trixdb_core::CollationId>) {
        let language = &mut self.core.language;
        language.connection_id = id;
        if let Some(locks) = &language.named_locks.0 {
            locks.set_connection_id(id);
        }
        if let Some(collation) = collation {
            // An unknown one leaves the server's default, as MySQL does.
            let _ = language.variables.set_names(
                Some(collation.charset().name()),
                Some(collation.name()),
                &language.diagnostics,
            );
        }
    }

    pub fn identity(&self) -> SessionIdentity {
        self.core.identity
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.core.read_only = read_only;
    }

    pub fn is_read_only(&self) -> bool {
        self.core.read_only
    }

    /// Run one client request under the caller's own cancellation token.
    pub fn run_cancellable<T>(
        &mut self,
        cancel: &Cancel,
        work: impl FnOnce(&mut Session) -> T,
    ) -> T {
        struct Restore<'a> {
            session: &'a mut Session,
            outer: Option<Cancel>,
        }
        impl Drop for Restore<'_> {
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

    /// What this session's statement cache holds.
    pub fn statement_cache_stats(&self) -> CacheStats {
        self.statements.borrow().stats()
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

    pub fn user(&self) -> &str {
        &self.core.language.user
    }

    pub fn current_schema(&self) -> &str {
        &self.core.language.schema
    }

    /// Where the most recent statement failed, as far as its own multi-row loop
    /// knew: the phase, the zero-based row and the stored definitions the
    /// failure left. Valid until the next statement starts; a server reads it
    /// while it still holds the session and hands it to a renderer together
    /// with the error.
    pub fn last_fault_context(&self) -> FaultContext {
        let mut context = FaultContext::in_phase(Phase::Execute);
        context.row = self.core.last_fault_row;
        context.origin = self.function_output.origin();
        context
    }

    /// The buffered `DBMS_OUTPUT` of this session.
    pub fn program_output(&mut self) -> &mut OutputBuffer {
        self.function_output.drain_into(&mut self.output);
        &mut self.output
    }
}

/// Transaction control.
impl Session {
    pub fn begin_explicit_transaction(&mut self) -> Result<ScopeId, DbError> {
        self.core.begin_explicit_transaction(&mut self.txn_manager)
    }

    pub fn begin_guarded_transaction(&mut self) -> Result<ScopeId, DbError> {
        self.core.begin_guarded_transaction(&mut self.txn_manager)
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
        self.core.release_savepoint(&mut self.txn_manager, name)
    }

    /// Return a pooled session to its opening state, rolling back an active
    /// transaction. Any open cursor retains its own snapshot.
    pub fn reset(&mut self) -> Result<(), DbError> {
        let locks = self.core.language.named_locks.clone();
        self.core
            .reset(&self.engine, &mut self.txn_manager, &self.config)?;
        if let Some(locks) = locks.0 {
            locks.close();
        }
        self.core.language.named_locks = self.engine.inner.named_locks.session(
            self.core.language.connection_id,
            self.core.cancel_handle.clone(),
        );
        self.frames.clear();
        self.clear_statements();
        self.sequences = SequenceCurrval::new();
        self.returning = None;
        self.output = OutputBuffer::new();
        self.function_output = FunctionOutput::new(Arc::clone(&self.engine.inner.compiler));
        self.batch_counts = None;
        self.results.clear();
        self.named.clear();
        Ok(())
    }
}

/// What the stages of execution share.
impl Session {
    /// Entry of every public statement-running call: whatever it returns must
    /// not carry the previous failure. A statement inside a block keeps the
    /// definition frames: its failure may still travel outward.
    pub(crate) fn begin_request(&mut self) {
        self.core.begin_call();
        if self.core.block_cancel.is_none() {
            self.function_output.clear_origin();
        }
    }

    /// Begin a diagnostics area, unless `sql` only asks for the last one.
    fn parse_clears_diagnostics(&mut self, sql: &str) {
        let mut words = trixdb_core::sqltext::skip_leading_comments(sql)
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| !word.is_empty());
        let first = words.next().unwrap_or_default();
        // `GET DIAGNOSTICS` reads the area, `RESIGNAL` adds to it.
        let reads = ["GET", "RESIGNAL"]
            .iter()
            .any(|word| first.eq_ignore_ascii_case(word))
            || first.eq_ignore_ascii_case("SHOW")
                && words.take(2).any(|word| {
                    ["WARNINGS", "ERRORS"]
                        .iter()
                        .any(|w| word.eq_ignore_ascii_case(w))
                });
        if !reads {
            self.start_diagnostics();
        }
    }

    pub(crate) fn start_diagnostics(&mut self) {
        // The statements of a block or trigger add to their caller's.
        if self.core.block_cancel.is_none() {
            self.core.language.clear_diagnostics();
        }
    }

    /// List a MySQL statement's failure among its conditions.
    pub(crate) fn note_failure<T>(&self, result: &Result<T, DbError>) {
        let language = &self.core.language;
        if let Err(error) = result
            && language.dialect == trixdb_core::Dialect::MySql
        {
            let condition = trixdb_ir::mysql::Condition {
                level: trixdb_ir::mysql::Level::Error,
                error: error.clone(),
            };
            // A stored program has listed what ended it itself.
            if language.diagnostics.entries().last() != Some(&condition) {
                language.diagnostics.push(condition);
            }
        }
    }

    pub(crate) fn clear_statements(&mut self) {
        self.statements = RefCell::default();
    }

    /// Whose privileges the next statement is checked against: the rights of
    /// the innermost running stored unit, or the session's own user. The
    /// restrictions are always the session's current ones, so no frame can run
    /// without them.
    pub(crate) fn effective_rights(&self) -> EffectiveRights {
        let (read_only, txn_read_only) = (self.core.read_only, self.txn_manager.read_only());
        match self.frames.last() {
            Some(frame) => frame
                .rights
                .clone()
                .with_restrictions(read_only, txn_read_only),
            None => EffectiveRights::caller(
                match self.core.identity {
                    SessionIdentity::Principal(id) => {
                        Some(RightsSubject::new(&self.core.language.user, Some(id)))
                    }
                    _ => None,
                },
                read_only,
                txn_read_only,
            ),
        }
    }

    /// A stored unit starts running with `rights`: its SQL is checked against
    /// them, parses in the language the unit was created in and resolves names
    /// in the frame's schema.
    pub(crate) fn push_frame(&mut self, rights: EffectiveRights, unit: (String, String)) {
        let outer = NameScope::of(&self.core.language);
        if let Some(scope) = rights.scope_change(&self.core.language) {
            scope.apply(&mut self.core.language);
        }
        self.frames.push(DefinerFrame {
            rights,
            outer,
            unit,
        });
    }

    /// How many calls of the unit are running.
    pub(crate) fn unit_depth(&self, owner: &str, name: &str) -> usize {
        self.frames
            .iter()
            .filter(|frame| frame.unit.0 == owner && frame.unit.1 == name)
            .count()
    }

    /// Drop every frame above `depth`, whatever way they were left, and give
    /// back the scope the session had before the first of them.
    pub(crate) fn unwind_frames(&mut self, depth: usize) {
        if let Some(frame) = self.frames.get(depth) {
            let outer = frame.outer.clone();
            self.frames.truncate(depth);
            outer.apply(&mut self.core.language);
        }
    }

    pub(crate) fn require_live_identity(&mut self) -> Result<(), DbError> {
        self.core
            .require_live_identity(&self.engine, &mut self.txn_manager)
    }

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session.
    pub(crate) fn register_namespace(&mut self) -> Result<(), DbError> {
        if self.core.register_namespace(&self.engine)? {
            self.observe(AdmissionEvent::NamespaceWrite);
        }
        Ok(())
    }

    /// Parse `sql`, or find the statement it parsed to before.
    pub(crate) fn parse_cached(&mut self, sql: &str) -> Result<Arc<Statement>, DbError> {
        let cached = !self.core.instrumentation.controls.disable_cache;
        let language = ParseLanguage::of(&self.core.language);
        if cached
            && let Some(known) = self.statements.borrow_mut().resolve(sql, language)
            && known.literals.is_none()
        {
            let stats = &self.core.instrumentation.stats;
            stats.count(&stats.parse_cache_hits, 1);
            return Ok(known.statement);
        }
        let statement = self.parse(sql)?;
        // Account statements can carry a password; keep no copy of their text.
        if cached && !matches!(statement.action, StatementAction::Account(_)) {
            self.statements
                .borrow_mut()
                .store(sql, language, &statement);
        }
        Ok(statement)
    }

    fn parse(&self, sql: &str) -> Result<Arc<Statement>, DbError> {
        self.engine
            .inner
            .compiler
            .parse(&Source {
                text: sql,
                language: self.core.language.source_language(),
            })
            .map_err(|fault| fault.condition)
    }

    /// The statement and binds of a text execution. A simple query whose
    /// literals can be binds shares one statement with every other spelling of
    /// them.
    fn resolve_text(&mut self, sql: &str, binds: &[Value]) -> Result<Resolved, DbError> {
        if !self.core.instrumentation.controls.disable_cache {
            let language = ParseLanguage::of(&self.core.language);
            let known = self.statements.borrow_mut().resolve(sql, language);
            if let Some(known) = known {
                let stats = &self.core.instrumentation.stats;
                stats.count(&stats.parse_cache_hits, 1);
                return Ok(known);
            }
            if binds.is_empty()
                && let Some(normalized) = self.engine.inner.compiler.normalize(
                    &Source {
                        text: sql,
                        language: self.core.language.source_language(),
                    },
                    self.core.language.empty_string_as_null,
                )
            {
                let statement = self.parse_cached(&normalized.text)?;
                let literals: Arc<[Value]> = Arc::from(normalized.binds);
                self.statements.borrow_mut().store_alias(
                    sql,
                    language,
                    &normalized.text,
                    Arc::clone(&literals),
                );
                return Ok(Resolved {
                    statement,
                    literals: Some(literals),
                });
            }
        }
        Ok(Resolved {
            statement: self.parse_cached(sql)?,
            literals: None,
        })
    }
}

/// Text execution.
impl Session {
    pub fn execute(&mut self, sql: &str, binds: &[Value]) -> Result<Execution, DbError> {
        self.begin_request();
        let result = self.execute_text(sql, binds);
        self.note_failure(&result);
        result
    }

    fn execute_text(&mut self, sql: &str, binds: &[Value]) -> Result<Execution, DbError> {
        // Blocks and calls leave for the procedural runtime before any SQL
        // parsing; the detection is the frontend's and lexical. A stored unit
        // keeps its own language: a caller of another one only names it.
        let entry = self.engine.inner.compiler.procedural_entry(&Source {
            text: sql,
            language: self.core.language.source_language(),
        });
        self.parse_clears_diagnostics(sql);
        if let Some(ProceduralEntry { block, callee }) = entry {
            return self.execute_block(&block, binds, callee.as_deref());
        }
        let Resolved {
            statement,
            literals,
        } = self.resolve_text(sql, binds)?;
        self.execute_statement(&statement, literals.as_deref(), binds)
    }

    /// Execute one row-producing statement and return its cursor directly. The
    /// kind is checked before any execution: a mutation or command passed here
    /// fails without touching data, consuming sequences or opening a
    /// transaction. The cursor is lazy exactly as `execute` cursors are.
    pub fn query(&mut self, sql: &str, binds: &[Value]) -> Result<QueryCursor, DbError> {
        self.begin_request();
        let result = self.query_text(sql, binds);
        self.note_failure(&result);
        result
    }

    fn query_text(&mut self, sql: &str, binds: &[Value]) -> Result<QueryCursor, DbError> {
        self.parse_clears_diagnostics(sql);
        let Resolved {
            statement,
            literals,
        } = self.resolve_text(sql, binds)?;
        let returns_rows = statement.class.query
            || matches!(
                statement.action,
                StatementAction::Session(SessionStatement::ShowDatabases { .. })
            );
        if !returns_rows {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing statement; {} statements must use execute()",
                statement.family
            )));
        }
        match self
            .execute_statement(&statement, literals.as_deref(), binds)?
            .outcome
        {
            Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::Internal("a query produced no rows".into())),
        }
    }

    pub(crate) fn execute_statement(
        &mut self,
        statement: &Arc<Statement>,
        literals: Option<&[Value]>,
        binds: &[Value],
    ) -> Result<Execution, DbError> {
        // Checked before any effect, including a sequence value and the
        // implicit commit of DDL. A text whose literals became binds had no
        // placeholder of its own.
        let arity = literals.map_or(statement.layout.arity, |_| 0);
        validate_bind_arguments(arity, binds)?;
        self.txn_manager.repair_pending_statement()?;
        if let StatementAction::Session(session) = &statement.action {
            return self.execute_session_statement(session);
        }
        if let StatementAction::Program(program) = &statement.action {
            return self.execute_program(statement, program, binds);
        }
        let output = self.run(&Call {
            statement,
            prepared: None,
            binds: literals.unwrap_or(binds),
            batch: None,
        })?;
        Ok(self.execution_of(statement, output))
    }

    /// The rows of `SHOW WARNINGS` and `SHOW ERRORS`.
    fn show_conditions(
        &self,
        errors: bool,
        count: bool,
        skip: u64,
        limit: Option<u64>,
    ) -> (Vec<ColumnMeta>, Vec<Row>) {
        use trixdb_core::CollationId;
        use trixdb_ir::mysql::Level;
        let diagnostics = &self.core.language.diagnostics;
        if count {
            let (name, total) = if errors {
                ("@@session.error_count", diagnostics.errors())
            } else {
                ("@@session.warning_count", diagnostics.total())
            };
            return (
                vec![ColumnMeta::new(name, DataType::Int64, false)],
                vec![Row::new(vec![Value::Int64(total as i64)])],
            );
        }
        let text = |len| DataType::Collated {
            max_len: Some(len),
            collation: CollationId::UTF8MB4_0900_AI_CI,
        };
        let schema = vec![
            ColumnMeta::new("Level", text(7), false),
            ColumnMeta::new("Code", DataType::Unsigned { bits: 32 }, false),
            ColumnMeta::new("Message", text(512), false),
        ];
        let rows = diagnostics
            .entries()
            .into_iter()
            .filter(|condition| !errors || condition.level == Level::Error)
            .skip(skip as usize)
            .take(limit.map_or(usize::MAX, |limit| limit as usize))
            .map(|condition| {
                let (code, message) = self.engine.inner.compiler.mysql_condition(&condition.error);
                Row::new(vec![
                    Value::Varchar(condition.level.name().to_string()),
                    Value::Int64(i64::from(code)),
                    Value::Varchar(message),
                ])
            })
            .collect();
        (schema, rows)
    }

    /// The value and type of the one cell `query` returns.
    fn only_cell(&mut self, query: &Arc<Statement>) -> Result<(Value, Ty), DbError> {
        let Outcome::Rows(mut cursor) = self.execute_statement(query, None, &[])?.outcome else {
            return Err(DbError::Internal("a SET value returned no rows".into()));
        };
        let ty = cursor
            .columns()
            .first()
            .map_or(Ty::NULL, |column| Ty::of_column(&column.data_type, ""));
        let value = cursor
            .next_row()?
            .and_then(|row| row.values.into_iter().next())
            .unwrap_or(Value::Null);
        Ok((value, ty))
    }

    /// Statements that read or change session state rather than data.
    fn execute_session_statement(
        &mut self,
        statement: &SessionStatement,
    ) -> Result<Execution, DbError> {
        // These run outside the statement driver's identity gate.
        self.require_live_identity()?;
        match statement {
            SessionStatement::Change(change) => self.change_session(change.clone())?,
            SessionStatement::Assign(assignments) => {
                // Every value is computed before the first is assigned.
                let mut values = Vec::with_capacity(assignments.len());
                for (target, assigned) in assignments {
                    let value = match assigned {
                        Assigned::Default => None,
                        Assigned::Literal(value) => Some((value.clone(), Ty::of_value(value))),
                        Assigned::Query(query) => Some(self.only_cell(query)?),
                    };
                    values.push((target.clone(), value));
                }
                self.change_session(SessionChange::Assign(values))?;
            }
            SessionStatement::ShowConditions {
                errors,
                count,
                skip,
                limit,
            } => {
                let (schema, rows) = self.show_conditions(*errors, *count, *skip, *limit);
                return Ok(Execution {
                    outcome: Outcome::Rows(QueryCursor::from_parts(schema, rows)),
                    status: self.status(),
                });
            }
            SessionStatement::Do(queries) => {
                for query in queries {
                    let _ = self.only_cell(query)?;
                }
            }
            SessionStatement::ShowDatabases { pattern } => {
                let matches = pattern.as_ref().map(|pattern| {
                    BoundExpr::like(
                        BoundExpr::column(0, DataType::Varchar { max_len: None }, String::new()),
                        false,
                        BoundExpr::literal(Value::Varchar(pattern.clone())),
                        true,
                        Some('\\'),
                    )
                });
                let mut rows = Vec::new();
                for name in self.core.mysql_database_names(&self.engine) {
                    let row = Row::new(vec![Value::Varchar(name)]);
                    if let Some(matches) = &matches
                        && matches.eval(&row)? != Value::Bool(true)
                    {
                        continue;
                    }
                    rows.push(row);
                }
                let label = match &pattern {
                    Some(pattern) => format!("Database ({pattern})"),
                    None => "Database".to_string(),
                };
                let schema = vec![ColumnMeta::new(
                    label,
                    DataType::Varchar { max_len: None },
                    false,
                )];
                return Ok(Execution {
                    outcome: Outcome::Rows(QueryCursor::from_parts(schema, rows)),
                    status: self.status(),
                });
            }
        }
        Ok(Execution {
            outcome: Outcome::Command,
            status: self.status(),
        })
    }
}
