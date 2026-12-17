//! Engine orchestration for compiler-port owned executable programs.
//!
//! The SQL frontend compiles source into an owned [`Program`]; this module
//! owns runtime admission, transaction and statement frames, cancellation,
//! catalog validity, authorization hand-off, deferred sequence projection and
//! cursor lifetime. The program supplies only resolved physical operations and
//! opens fresh execution state; no source text is parsed or replayed here.

use std::sync::Arc;

use trixdb_compiler_port::{Command, Effects, Program, QueryContext, SessionChange, TxnAction};
use trixdb_core::{DbError, IsolationLevel, StaleReason, TxnEvent, Value};
use trixdb_executor::operators::collect;
use trixdb_ir::PlanRights;
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use crate::cursor::{CursorCancelGuard, QueryCursor};
use crate::engine::Engine;
use trixdb_catalog::{commit_metadata_mutation, delete_namespace_in_txn, ensure_namespace_registered};
use crate::cursor::{BatchFailure, value_cost};
use crate::prepared::{Prepared, PreparedArtifacts, object_version_matches};
use crate::result::{BatchMode, BoundParam, MutationResult, StatementKind};
use crate::result::{ContextFingerprint, Execution, Outcome, SessionStatus};
use crate::session::{Session, SessionCore};
use crate::transaction::TransactionManager;

/// Admission and completion observations from one compiled program execution.
/// Test adapters record them; production adapters may audit them without
/// changing engine policy.
pub trait AdmissionObserver {
    fn denied(&self) {}
    fn admitted(&self) {}
    fn namespace_write(&self) {}
    fn authorized(&self) {}
    fn pre_commit(&self) {}
    fn first_effect(&self) {}
    fn executed(&self) {}
}

impl AdmissionObserver for () {}

/// Authorization hook for engine-applied session changes that change schema
/// definitions, such as MySQL `CREATE DATABASE` / `DROP DATABASE`.
pub trait SessionChangeAuthorization {
    fn authorize_system(
        &self,
        cut: &CatalogState,
        privilege: Option<&str>,
    ) -> Result<(), DbError>;
}

impl SessionChangeAuthorization for () {
    fn authorize_system(
        &self,
        _cut: &CatalogState,
        _privilege: Option<&str>,
    ) -> Result<(), DbError> {
        Err(DbError::Internal(
            "session change requires a system authorization decision".into(),
        ))
    }
}

/// Frontend authorization decision for one compiled program against the
/// statement's pinned catalog cut. The frontend owns the parser-aware rights
/// snapshot; the engine calls this at the point it pins the cut.
pub trait ProgramAuthorization {
    fn authorize(
        &self,
        cut: &CatalogState,
        program: &Program,
    ) -> Result<Arc<dyn PlanRights>, DbError>;
}

/// Frontend hooks for engine-owned compiled program execution. The engine
/// builds the authorization decision and admission observer from the
/// frontend's parser-aware rights snapshot, then owns the entire execution
/// lifecycle on the engine `Session<F>`.
pub trait CompiledProgramFrontend: Sized {
    type Authorization: ProgramAuthorization;
    type Observer: AdmissionObserver;

    fn compiled_program_authorization(&self, session: &Session<Self>) -> Self::Authorization;

    fn compiled_program_observer(&self) -> Self::Observer;

    fn sequence_currval_mut(&mut self) -> &mut trixdb_executor::seqproj::SequenceCurrval;
}

/// One compiled program execution request. The frontend supplies the owned
/// program, bind values and an authorization decision for the pinned cut.
pub struct CompiledProgramRequest<'a, A: ?Sized> {
    pub engine: &'a Engine,
    pub program: &'a Arc<Program>,
    pub args: &'a [Value],
    pub authorization: &'a A,
}

enum ProgramOutput {
    Rows {
        schema: Vec<trixdb_core::ColumnMeta>,
        rows: Vec<trixdb_core::Row>,
    },
    Stream {
        schema: Vec<trixdb_core::ColumnMeta>,
        exec: Box<dyn trixdb_executor::operators::Executor>,
    },
}

impl SessionCore {
    /// Refresh a READ COMMITTED statement snapshot and pinned catalog cut.
    pub fn refresh_read_committed(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        let catalog = Arc::clone(&engine.inner.catalog);
        let generation = Arc::clone(&engine.inner.schema_generation);
        let (_, (new_pinned, new_gen)) = txn_manager
            .txn
            .as_mut()
            .expect("transaction ensured")
            .refresh_snapshot_with(&engine.inner.storage, move || {
                (
                    catalog.pin(),
                    generation.load(std::sync::atomic::Ordering::Acquire),
                )
            })?;
        txn_manager.pinned_catalog = Some(new_pinned);
        // Writes already buffered were shaped by the old definitions: keep
        // their generation so a schema change still rejects them at commit.
        let written = txn_manager.txn.as_ref().is_some_and(|txn| {
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty()
        });
        if !written {
            txn_manager.txn_generation = new_gen;
        }
        Ok(())
    }

    /// Execute one compiler-port owned program against this session's pinned
    /// state. It owns admission, transaction/statement frames, autocommit,
    /// deferred projection, cursor lifetime and failure settlement; the
    /// frontend supplies only the compiled program and authorization decision.
    pub fn execute_compiled_program<A, O>(
        &mut self,
        txn_manager: &mut TransactionManager,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        request: CompiledProgramRequest<'_, A>,
        observer: &O,
    ) -> Result<Execution, DbError>
    where
        A: ProgramAuthorization + ?Sized,
        O: AdmissionObserver + ?Sized,
    {
        let CompiledProgramRequest {
            engine,
            program,
            args,
            authorization,
        } = request;
        self.repair_pending_statement(txn_manager)?;
        let query_program = match &program.command {
            Command::Query(program) => Arc::clone(program),
            Command::Analyze(_) | Command::Truncate(_) | Command::CreateSequence(_) => {
                return Err(DbError::Unsupported(
                    "compiled program execution expects a query command".into(),
                ));
            }
        };
        // Session restrictions are admitted before any transaction or effect.
        if self.read_only && program.effects.refused_by_read_only_session() {
            observer.denied();
            return Err(DbError::InsufficientPrivileges(
                "connection is read-only".into(),
            ));
        }
        if txn_manager.txn_read_only && program.effects.refused_by_read_only_transaction() {
            observer.denied();
            return Err(DbError::ReadOnlyTransaction);
        }
        observer.admitted();
        if !self.restricted() {
            self.register_namespace_observed(engine, txn_manager, observer)?;
        }
        self.refresh_user_id(engine);
        self.require_live_identity(engine, txn_manager)?;
        let (cancel, slot_guard) = self.open_statement_cancel()?;
        let scope_was_idle = txn_manager.txn.is_none();
        self.ensure_txn(engine, txn_manager)?;
        if scope_was_idle && txn_manager.txn_scope.is_idle() {
            self.enter_implicit_scope(txn_manager);
        }
        txn_manager
            .txn_scope
            .apply_event(TxnEvent::StatementStart)?;
        let is_read_committed =
            self.effective_isolation(txn_manager) == IsolationLevel::ReadCommitted;
        if !scope_was_idle && is_read_committed && txn_manager.batch_scope.is_none() {
            self.refresh_read_committed(engine, txn_manager)?;
        }
        let pinned = txn_manager
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| engine.inner.catalog.pin());
        if let Some(error) = stale_program_validity_error(&self.language, engine, &program.validity, &pinned) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.program_validation_failures, 1);
            self.discard_opened_transaction(txn_manager, scope_was_idle);
            return Err(error);
        }
        let plan_rights = match authorization.authorize(&pinned, program) {
            Ok(rights) => rights,
            Err(error) => {
                self.discard_opened_transaction(txn_manager, scope_was_idle);
                return Err(error);
            }
        };
        observer.authorized();
        if self.restricted() {
            self.register_namespace_observed(engine, txn_manager, observer)?;
        }
        let frame_token = txn_manager
            .txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        txn_manager.pending_statement_frame = Some(frame_token);
        observer.first_effect();
        sequence_currval.generated_id = None;
        sequence_currval.warnings = 0;
        self.language.warning_count = 0;
        let statement_slots = self.language.capture_runtime_frame();
        let result = {
            let txn = txn_manager.txn.as_mut().expect("transaction ensured");
            let snapshot_seq = txn.snapshot_seq();
            let lock_handle = txn.lock_handle();
            let own_write_keys = if txn.is_empty() {
                Arc::new(std::collections::HashSet::new())
            } else {
                Arc::new(
                    txn.context()
                        .write_buf
                        .iter()
                        .flat_map(|(pid, map)| map.keys().map(move |key| (*pid, key.clone())))
                        .collect(),
                )
            };
            let retry_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let for_update = Some(trixdb_executor::ForUpdateRuntime {
                wait_secs: None,
                lock_handle,
                snapshot_seq,
                storage: engine.inner.storage.clone(),
                retry_flag,
                own_write_keys,
            });
            let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = QueryContext {
                txn,
                frozen: &frozen,
                catalog: &pinned,
                config: &self.language,
                binds: args,
                layout: &program.layout,
                instr: Some(Arc::clone(&self.instrumentation)),
                cancel: cancel.clone(),
                storage: Some(engine.inner.storage.clone()),
                catalog_pin: Some(Arc::clone(&pinned)),
                pending_stat_churn: Some(&txn_manager.pending_stat_churn),
                for_update,
                rights: plan_rights,
                slots: Some(&statement_slots),
            };
            query_program.open(&ctx)
        };
        let result = result.and_then(|planned| {
            let trixdb_executor::PlannedQuery { exec, deferred } = planned;
            if let Some(deferred) = deferred {
                let (_, input_rows) = collect(exec)?;
                let rows = trixdb_executor::seqproj::evaluate_deferred_projection(
                    &engine.inner.storage,
                    &pinned,
                    &deferred,
                    input_rows,
                    sequence_currval,
                )?;
                Ok(ProgramOutput::Rows {
                    schema: deferred.schema.clone(),
                    rows,
                })
            } else {
                let schema = exec.schema().to_vec();
                Ok(ProgramOutput::Stream { exec, schema })
            }
        });
        let txn = txn_manager.txn.as_mut().expect("transaction ensured");
        match result {
            Ok(output) => {
                txn.commit_statement_frame(frame_token)?;
                txn_manager.pending_statement_frame = None;
                if self.effective_autocommit(txn_manager) {
                    self.commit(engine, txn_manager)?;
                }
                observer.executed();
                self.merge_additive_partitions(engine, txn_manager);
                self.language.row_count = -1;
                self.language.warning_count = sequence_currval.warnings;
                let status = SessionStatus {
                    in_transaction: txn_manager.txn.is_some(),
                    autocommit: self.effective_autocommit(txn_manager),
                    warning_count: self.language.warning_count,
                };
                let outcome = match output {
                    ProgramOutput::Stream { exec, schema } => {
                        let mut cursor_cancel = None;
                        if let Some(flag) = cancel.flag_arc() {
                            cursor_cancel = Some(CursorCancelGuard::new(
                                self.cancel_handle.clone(),
                                flag,
                            ));
                            slot_guard.disarm();
                        }
                        Outcome::Rows(
                            QueryCursor::streaming(schema, exec, cursor_cancel)
                                .tracked(&self.cursor_registry)
                                .owned_by(engine.clone()),
                        )
                    }
                    ProgramOutput::Rows { schema, rows } => {
                        Outcome::Rows(QueryCursor::from_parts(schema, rows))
                    }
                };
                Ok(Execution { outcome, status })
            }
            Err(error) => {
                let _ = txn_manager
                    .txn_scope
                    .apply_event(TxnEvent::StatementFailed);
                txn_manager.pending_statement_frame = None;
                if self.effective_autocommit(txn_manager) {
                    self.rollback(engine, txn_manager)?;
                } else if let Some(txn) = txn_manager.txn.as_mut()
                    && let Err(undo) = txn.rollback_statement_frame(frame_token)
                {
                    txn_manager.poisoned = true;
                    return Err(undo);
                }
                Err(error)
            }
        }
    }

    /// Apply one parser-free session change produced by the frontend. Local
    /// settings mutate engine-owned language/transaction state directly;
    /// MySQL database DDL takes exclusive schema admission, authorizes on the
    /// fresh cut and publishes/deletes the namespace atomically.
    pub fn apply_session_change<A, O>(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        change: SessionChange,
        authorization: &A,
        observer: &O,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,
        O: AdmissionObserver + ?Sized,
    {
        match change {
            SessionChange::SetCurrentSchema(schema) => {
                if schema != "SYS"
                    && engine
                        .inner
                        .catalog
                        .pin()
                        .namespace_user_id(&schema)
                        .is_none()
                {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.language.schema = schema.clone();
                self.namespace_ensured = Some(schema);
                Ok(())
            }
            SessionChange::SetDateFormat(format) => {
                self.language.date_format = format;
                Ok(())
            }
            SessionChange::SetTimestampFormat(format) => {
                self.language.timestamp_format = format;
                Ok(())
            }
            SessionChange::SetDisplayParameter { name, value } => {
                self.language.set_display_parameter(&name, &value)
            }
            SessionChange::SetTimeZone { minutes, region } => {
                self.language.time_zone_minutes = minutes;
                self.language.time_zone_region = region;
                Ok(())
            }
            SessionChange::SetIsolation(isolation) => {
                txn_manager.session_isolation = isolation;
                Ok(())
            }
            SessionChange::SetAutocommit(enabled) => {
                self.apply_txn_action(engine, txn_manager, TxnAction::SetAutocommit(enabled))
            }
            SessionChange::SetUserVariable { name, value } => {
                self.language.set_user_variable(&name, value);
                Ok(())
            }
            SessionChange::SetSystemVariable { name, value } => {
                self.language.set_system_variable(&name, value);
                Ok(())
            }
            SessionChange::SetNames => {
                for name in [
                    "CHARACTER_SET_CLIENT",
                    "CHARACTER_SET_CONNECTION",
                    "CHARACTER_SET_RESULTS",
                ] {
                    self.language
                        .set_system_variable(name, Value::Varchar("utf8mb4".into()));
                }
                Ok(())
            }
            SessionChange::UseSchema(schema) => {
                if !self.mysql_database_exists(engine, &schema) {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.language.schema = schema;
                self.namespace_ensured = None;
                Ok(())
            }
            SessionChange::CreateDatabase {
                name,
                if_not_exists,
            } => self.create_database_change(
                engine,
                txn_manager,
                name,
                if_not_exists,
                authorization,
                observer,
            ),
            SessionChange::DropDatabase { name, if_exists } => self.drop_database_change(
                engine,
                txn_manager,
                name,
                if_exists,
                authorization,
                observer,
            ),
        }
    }

    fn prepare_namespace_ddl<O: AdmissionObserver + ?Sized>(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        observer: &O,
    ) -> Result<(), DbError> {
        let effects = Effects::schema();
        if self.read_only && effects.refused_by_read_only_session() {
            observer.denied();
            return Err(DbError::InsufficientPrivileges(
                "connection is read-only".into(),
            ));
        }
        if txn_manager.txn_read_only && effects.refused_by_read_only_transaction() {
            observer.denied();
            return Err(DbError::ReadOnlyTransaction);
        }
        observer.admitted();
        self.refuse_if_guarded(txn_manager)?;
        if txn_manager.txn.is_some() {
            observer.pre_commit();
            self.commit(engine, txn_manager)?;
        }
        txn_manager
            .txn_scope
            .apply_event(TxnEvent::DdlPrecommit)?;
        Ok(())
    }

    fn create_database_change<A, O>(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        schema: String,
        if_not_exists: bool,
        authorization: &A,
        observer: &O,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,
        O: AdmissionObserver + ?Sized,
    {
        self.prepare_namespace_ddl(engine, txn_manager, observer)?;
        let admission = engine.inner.schema_admission.clone().write_owned();
        let live = engine.inner.catalog.pin();
        authorization.authorize_system(&live, Some("CREATE USER"))?;
        observer.authorized();
        if self.mysql_database_exists(engine, &schema) {
            if if_not_exists {
                return Ok(());
            }
            return Err(DbError::DatabaseExists(schema.to_lowercase()));
        }
        observer.first_effect();
        observer.namespace_write();
        ensure_namespace_registered(&engine.inner.storage, &engine.inner.catalog, &schema)?;
        drop(admission);
        observer.executed();
        Ok(())
    }

    fn drop_database_change<A, O>(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        schema: String,
        if_exists: bool,
        authorization: &A,
        observer: &O,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,
        O: AdmissionObserver + ?Sized,
    {
        self.prepare_namespace_ddl(engine, txn_manager, observer)?;
        let admission = engine.inner.schema_admission.clone().write_owned();
        let live = engine.inner.catalog.pin();
        authorization.authorize_system(&live, Some("DROP USER"))?;
        observer.authorized();
        if !self.mysql_database_exists(engine, &schema)
            || schema.eq_ignore_ascii_case("information_schema")
        {
            if if_exists {
                return Ok(());
            }
            return Err(DbError::DatabaseMissing(schema.to_lowercase()));
        }
        let holds_objects = live.views().any(|view| view.schema == schema)
            || live.tables().any(|table| table.schema == schema);
        if holds_objects {
            return Err(DbError::DatabaseNotEmpty(schema.to_lowercase()));
        }
        if self.language.schema == schema {
            self.language.schema = "DEFAULT".into();
            self.namespace_ensured = None;
        }
        observer.first_effect();
        commit_metadata_mutation(
            &engine.inner.storage,
            Some(&engine.inner.catalog),
            |txn| {
                delete_namespace_in_txn(txn, &schema);
                Ok(())
            },
        )?;
        drop(admission);
        observer.executed();
        Ok(())
    }

    /// MySQL database names as `SHOW DATABASES` reports them.
    pub fn mysql_database_names(&self, engine: &Engine) -> Vec<String> {
        let mut names: Vec<String> = vec!["information_schema".into()];
        let state = engine.inner.catalog.pin();
        for (schema, _) in state.namespaces() {
            let shown = schema.to_lowercase();
            if !names.contains(&shown) {
                names.push(shown);
            }
        }
        names.retain(|name| name != "default");
        let current = self.language.schema.to_lowercase();
        if current != "default" && !names.contains(&current) {
            names.push(current);
        }
        names.sort();
        names
    }

    pub fn mysql_database_exists(&self, engine: &Engine, schema: &str) -> bool {
        schema.eq_ignore_ascii_case("DEFAULT") || schema.eq_ignore_ascii_case("information_schema")
            || schema.eq_ignore_ascii_case(&self.language.schema)
            || self
                .mysql_database_names(engine)
                .iter()
                .any(|name| name.eq_ignore_ascii_case(schema))
    }

    fn register_namespace_observed<O: AdmissionObserver + ?Sized>(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        observer: &O,
    ) -> Result<(), DbError> {
        if self.read_only
            || self.namespace_ensured.as_deref() == Some(self.language.schema.as_str())
        {
            return Ok(());
        }
        let needs_write = engine
            .inner
            .catalog
            .pin()
            .namespace_user_id(&self.language.schema)
            .is_none();
        self.register_namespace(engine, txn_manager)?;
        if needs_write {
            observer.namespace_write();
        }
        Ok(())
    }
}

impl<F: CompiledProgramFrontend> Session<F> {
    /// Execute one compiler-port owned program against this session's pinned
    /// state. The engine owns admission, transaction/statement frames,
    /// autocommit, deferred projection, cursor lifetime and failure settlement;
    /// the frontend supplies only the compiled program and authorization
    /// decision through its frontend hooks.
    pub fn execute_compiled_program(
        &mut self,
        program: &Arc<Program>,
        args: &[Value],
    ) -> Result<Execution, DbError> {
        self.core
            .repair_pending_statement(&mut self.txn_manager)?;
        let authorization = self.frontend.compiled_program_authorization(self);
        let observer = self.frontend.compiled_program_observer();
        let request = CompiledProgramRequest {
            engine: &self.engine,
            program,
            args,
            authorization: &authorization,
        };
        self.core.execute_compiled_program(
            &mut self.txn_manager,
            self.frontend.sequence_currval_mut(),
            request,
            &observer,
        )
    }
}

/// Stale-program refusal for a compiler-port validity proof that no longer
/// matches the pinned catalog cut.
pub fn stale_program_validity_error(
    language: &crate::config::LanguageState,
    engine: &Engine,
    validity: &trixdb_ir::Validity,
    cut: &CatalogState,
) -> Option<DbError> {
    let bind = ContextFingerprint::from_config(language).to_bind_key();
    let matches = validity.matches_with_objects(
        engine.inner.engine_id,
        &bind,
        cut.generation(),
        |object| object_version_matches(object, cut),
    );
    if matches {
        return None;
    }
    if !validity.bind.same_context(&bind) {
        Some(DbError::StaleStatement(StaleReason::ContextChanged))
    } else {
        Some(DbError::StaleStatement(StaleReason::CatalogChanged {
            compiled: validity.catalog_generation,
            pinned: cut.generation(),
        }))
    }
}

/// Frontend hooks for engine-orchestrated prepared mutation batches. The
/// engine owns atomic buffering, byte ceilings, chunk-commit boundaries,
/// transaction checks/commits/rollbacks and global failure indices; the
/// frontend supplies only its prepared handle artifact type and execution of
/// one mutation chunk.
pub trait PreparedBatchFrontend: Sized {
    type Artifacts: PreparedArtifacts;

    fn execute_many_prepared(
        session: &mut Session<Self>,
        stmt: &Prepared<Self::Artifacts>,
        rows: &[Vec<Value>],
    ) -> Result<MutationResult, BatchFailure>;

    fn admit_bound_row(
        stmt: &Prepared<Self::Artifacts>,
        row: &[BoundParam],
    ) -> Result<Vec<Value>, DbError>;
}

impl<F: PreparedBatchFrontend> Session<F> {
    /// Execute one mutation shape over a streaming input iterator. The engine
    /// owns atomic buffering/byte-limit enforcement and chunk-commit scope
    /// boundaries; the frontend executes each prepared chunk.
    pub fn execute_many_stream<I>(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        rows: I,
        mode: BatchMode,
    ) -> Result<MutationResult, BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<Value>, DbError>>,
    {
        match mode {
            BatchMode::Atomic { max_bytes } => {
                let mut all = Vec::new();
                let mut buffered = 0usize;
                for (index, item) in rows.into_iter().enumerate() {
                    let row = item.map_err(|error| BatchFailure::new(index, error))?;
                    let cost = row
                        .iter()
                        .map(value_cost)
                        .fold(std::mem::size_of::<Vec<Value>>(), usize::saturating_add);
                    buffered = buffered.saturating_add(cost);
                    if buffered > max_bytes {
                        return Err(BatchFailure::new(
                            index,
                            DbError::ResourceExceeded(format!(
                                "atomic batch input exceeds its {max_bytes} byte ceiling"
                            )),
                        ));
                    }
                    all.push(row);
                }
                F::execute_many_prepared(self, stmt, &all)
            }
            BatchMode::ChunkCommit { max_rows } => {
                let mut iter = rows.into_iter().peekable();
                if iter.peek().is_none() {
                    return F::execute_many_prepared(self, stmt, &[]);
                }
                if self.in_transaction() || !self.txn_manager.txn_scope.is_idle() {
                    return Err(BatchFailure::new(
                        0,
                        DbError::Unsupported(
                            "chunk-commit batch requires no active transaction; commit or roll back first".into(),
                        ),
                    ));
                }
                if !matches!(stmt.describe().kind, StatementKind::Mutation) {
                    return F::execute_many_prepared(self, stmt, &[]);
                }
                let mut next_index = 0usize;
                let mut affected_total = 0u64;
                let mut counts_total: Option<(u64, u64)> = None;
                let mut first_generated: Option<u64> = None;
                loop {
                    let chunk_start = next_index;
                    let failed = |row, error| BatchFailure {
                        row,
                        error,
                        committed_rows: chunk_start,
                    };
                    let mut chunk: Vec<Vec<Value>> = Vec::new();
                    while chunk.len() < max_rows.get() {
                        match iter.next() {
                            Some(Ok(row)) => {
                                chunk.push(row);
                                next_index += 1;
                            }
                            Some(Err(error)) => return Err(failed(next_index, error)),
                            None => break,
                        }
                    }
                    if chunk.is_empty() {
                        break;
                    }
                    let result = match F::execute_many_prepared(self, stmt, &chunk) {
                        Ok(result) => result,
                        Err(failure) => {
                            let _ = self.rollback();
                            return Err(failed(failure.row + chunk_start, failure.error));
                        }
                    };
                    if (self.in_transaction() || !self.txn_manager.txn_scope.is_idle())
                        && let Err(error) = self.commit()
                    {
                        return Err(failed(next_index.saturating_sub(1), error));
                    }
                    affected_total = affected_total.saturating_add(result.affected);
                    if let Some((matched, changed)) = result.matched.zip(result.changed) {
                        let total = counts_total.get_or_insert((0, 0));
                        total.0 = total.0.saturating_add(matched);
                        total.1 = total.1.saturating_add(changed);
                    }
                    if first_generated.is_none() {
                        first_generated = result.generated_id;
                    }
                }
                Ok(MutationResult {
                    affected: affected_total,
                    matched: counts_total.map(|counts| counts.0),
                    changed: counts_total.map(|counts| counts.1),
                    generated_id: first_generated,
                    outputs: Vec::new(),
                })
            }
        }
    }

    /// Streaming typed batch input: each row carries explicit bind metadata,
    /// is validated by the frontend against the prepared description, and then
    /// follows the engine-owned atomic or chunk-commit streaming path.
    pub fn execute_many_bound_stream<I>(
        &mut self,
        stmt: &Prepared<F::Artifacts>,
        rows: I,
        mode: BatchMode,
    ) -> Result<MutationResult, BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<BoundParam>, DbError>>,
    {
        let mapped = rows.into_iter().map(move |item| match item {
            Err(error) => Err(error),
            Ok(row) => F::admit_bound_row(stmt, &row),
        });
        self.execute_many_stream(stmt, mapped, mode)
    }
}

pub const MAX_READ_COMMITTED_RESTARTS: usize = 256;

pub fn lock_new_writes(
    txn: &mut Transaction,
    engine: &crate::engine::EngineInner,
    token: trixdb_storage::StatementFrameToken,
) -> Result<bool, DbError> {
    let keys = txn.statement_new_keys(token);
    if keys.is_empty() {
        return Ok(false);
    }
    // Temporary table rows are private: every key of theirs starts with the
    // table id in partition 0.
    let temporary: Vec<u32> = engine
        .catalog
        .pin()
        .temporary_tables()
        .map(|(table_id, _)| table_id)
        .collect();
    let mut stale = false;
    for key in keys {
        if key.0 == 0
            && temporary
                .iter()
                .any(|table_id| key.1.starts_with(&table_id.to_be_bytes()))
        {
            continue;
        }
        txn.lock_key(
            key.clone(),
            trixdb_storage::LockMode::Exclusive,
            trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(5)),
        )?;
        if engine.storage.current_seq() > txn.snapshot_seq() {
            let (_, committed) = engine.storage.committed_get(key.0, &key.1)?;
            stale |= committed != txn.snapshot_raw_get(key.0, &key.1)?;
        }
    }
    Ok(stale)
}

impl<F: CompiledProgramFrontend> Session<F> {
    /// Run an admitted prepared mutation batch in one engine statement frame.
    pub fn execute_atomic_batch<P>(
        &mut self,
        restarts: usize,
        admit: impl Fn(&mut Self) -> Result<P, DbError>,
        run: impl Fn(&mut Self, &CatalogState, &P) -> Result<MutationResult, BatchFailure>,
    ) -> Result<MutationResult, BatchFailure> {
        let autocommit = self.autocommit();
        let currval = self.frontend.sequence_currval_mut();
        currval.generated_id = None;
        currval.warnings = 0;
        let observer = self.frontend.compiled_program_observer();
        let fail = |error| BatchFailure::new(0, error);
        let permit = admit(self).map_err(fail)?;
        let read_committed = self.isolation_level() == IsolationLevel::ReadCommitted;
        let had_txn = self.txn_manager.txn.is_some();
        self.core.ensure_txn(&self.engine, &mut self.txn_manager).map_err(fail)?;
        if had_txn && read_committed {
            self.core.refresh_read_committed(&self.engine, &mut self.txn_manager).map_err(fail)?;
        }
        if self.txn_manager.txn_scope.is_idle() {
            self.core.enter_implicit_scope(&mut self.txn_manager);
        }
        let suppress_batch_undo =
            !had_txn && autocommit && !read_committed && self.core.temp_rows.is_empty();
        if suppress_batch_undo {
            self.txn_manager.txn
                .as_mut()
                .expect("transaction ensured")
                .set_suppress_statement_undo(true);
        }
        let batch_frame = self
            .txn_manager.txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        self.txn_manager.pending_statement_frame = None;
        self.txn_manager.batch_scope = Some(batch_frame);
        let saved_batch_churn = self.txn_manager.pending_stat_churn.clone();
        self.txn_manager.saved_stat_churn = Some(saved_batch_churn.clone());
        let pinned = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let (result, mut failure) = match run(self, &pinned, &permit) {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error)),
        };
        self.txn_manager.batch_scope = None;
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        txn.set_suppress_statement_undo(false);
        if read_committed && failure.is_none() {
            match lock_new_writes(txn, &self.engine.inner, batch_frame) {
                Ok(false) => {}
                Ok(true) if restarts < MAX_READ_COMMITTED_RESTARTS => {
                    if let Err(error) = txn.rollback_statement_frame(batch_frame) {
                        self.txn_manager.poisoned = true;
                        return Err(fail(error));
                    }
                    self.txn_manager.pending_stat_churn =
                        self.txn_manager.saved_stat_churn.take().unwrap_or(saved_batch_churn);
                    self.core.discard_opened_transaction(&mut self.txn_manager, !had_txn);
                    self.restart_batch_counts();
                    return self.execute_atomic_batch(restarts + 1, admit, run);
                }
                Ok(true) => failure = Some(fail(DbError::SerializationConflict)),
                Err(error) => failure = Some(fail(error)),
            }
        }
        match failure {
            Some(mut failure) => {
                if !suppress_batch_undo
                    && let Err(undo_error) = txn.rollback_statement_frame(batch_frame)
                {
                    self.txn_manager.poisoned = true;
                    failure.error = undo_error;
                    return Err(failure);
                }
                self.txn_manager.pending_stat_churn = self.txn_manager.saved_stat_churn.take().unwrap_or(saved_batch_churn);
                // Rolling back the batch frame leaves the transaction empty; one
                // this batch opened has no reason to exist, whether or not
                // autocommit is on. A transaction that was open before the
                // batch keeps its work.
                self.core.discard_opened_transaction(&mut self.txn_manager, !had_txn);
                Err(failure)
            }
            None => {
                if let Err(error) = txn.commit_statement_frame(batch_frame) {
                    self.txn_manager.poisoned = true;
                    return Err(BatchFailure::new(0, error));
                }
                self.txn_manager.saved_stat_churn = None;
                let result = result.expect("successful batch has a mutation result");
                observer.executed();
                self.core.language.row_count = i64::try_from(result.affected).unwrap_or(i64::MAX);
                self.core.language.warning_count = self.frontend.sequence_currval_mut().warnings;
                if let Some(id) = result.generated_id {
                    self.core.language.last_insert_id = id;
                }
                if autocommit && let Err(error) = self.commit() {
                    return Err(BatchFailure::new(0, error));
                }
                Ok(result)
            }
        }
    }
}
