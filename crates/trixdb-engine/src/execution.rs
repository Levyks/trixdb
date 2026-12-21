//! The statement driver: one path from an admitted statement to its outcome.
//!
//! Text, prepared handles, batch rows, blocks and the statements stored code
//! issues all pass the same stages. A statement's effects are admitted against
//! the session's restrictions, a catalog cut is pinned, its privileges are
//! checked on that cut, and only then does its typed command run inside a
//! statement frame. Nothing here reads SQL: the compiler port supplies the
//! statement and, per cut, the program.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use trixdb_catalog::{Action, CatalogState, CompiledSlot, TableDef};
use trixdb_compiler_port::dml::{DmlSubqueryHost, DmlTableTriggers, DmlTriggerHost, Mutation};
use trixdb_compiler_port::{
    AccessRequirement, BindInputs, BindLayout, Command, CompileInput, DefinitionNotes, Effects,
    LockTables, Program, QueryContext, QueryOutput, QueryProgram, SessionLockTables, SnapshotRead,
    Statement, StatementAction, StatementSource,
};
use trixdb_core::cancel::Cancel;
use trixdb_core::{
    ColumnMeta, DataType, DbError, Dialect, IsolationLevel, Row, Rule, StaleReason, TxnEvent, Value,
};
use trixdb_executor::operators::{Executor, collect};
use trixdb_executor::seqproj::SequenceCurrval;
use trixdb_executor::{ForUpdateRuntime, PlannedQuery};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::{ObjectKind, RuntimeSlotFrame, Validity};
use trixdb_storage::{FrozenReadView, LockMode, LockWait, StatementFrameToken, Transaction};

use crate::config::LanguageState;
use crate::cursor::{CursorCancelGuard, QueryCursor};
use crate::engine::{Engine, EngineInner};
use crate::result::{Execution, MutationResult, Outcome, SessionStatus};
use crate::rights::{RightsContext, as_plan_rights};
use crate::schema::SchemaEnv;
use crate::session::{CancelSlotGuard, Session, SessionTableLockEntry};
use crate::statement_cache::StatementCache;
use crate::transaction::ReadView;
use crate::triggers::{NestedState, StatementTriggers};

/// Restarts of one statement or batch that concurrent commits overtook. Each
/// means another transaction committed, so this only bounds a pathological
/// hot row.
pub const MAX_READ_COMMITTED_RESTARTS: usize = 256;

/// Proof that a statement passed the session's restrictions (read-only session,
/// `READ ONLY` transaction). Built only by [`Session::admit`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Permit {
    effects: Effects,
}

/// Proof that a statement passed the privilege check against current grants on
/// one catalog cut. A restart on a new cut needs a new one. Nested work derives
/// its rights from it and never from the live catalog again, so one statement
/// sees one set of grants.
#[derive(Clone)]
pub(crate) struct Authorized {
    generation: u64,
    pub(crate) rights: Arc<RightsContext>,
}

impl Authorized {
    /// Whether the proof was made for `cut`'s generation.
    pub(crate) fn covers(&self, cut: &CatalogState) -> bool {
        self.generation == cut.generation()
    }
}

/// One statement to run.
pub(crate) struct Call<'a> {
    pub statement: &'a Arc<Statement>,
    /// The program a prepared handle holds. It is refused, not replaced, when
    /// the cut it was compiled on is no longer the one the statement sees: the
    /// caller was promised its description.
    pub prepared: Option<&'a Arc<Program>>,
    pub binds: &'a [Value],
    /// The authorization a batch took once for its cut. It covers the first
    /// attempt of each row.
    pub batch: Option<&'a Authorized>,
}

/// What a statement produced, before the session wraps it.
pub(crate) enum Output {
    Point {
        schema: Arc<[ColumnMeta]>,
        row: Option<Row>,
    },
    Rows {
        schema: Arc<[ColumnMeta]>,
        rows: Vec<Row>,
    },
    Stream {
        schema: Arc<[ColumnMeta]>,
        exec: Box<dyn Executor>,
        cancel: Option<CursorCancelGuard>,
    },
    Write {
        affected: u64,
        matched: Option<u64>,
        changed: Option<u64>,
    },
    Command,
}

impl Output {
    pub(crate) fn affected(&self) -> Option<u64> {
        match self {
            Self::Write { affected, .. } => Some(*affected),
            _ => None,
        }
    }
}

/// The environment one statement executes in: its cut, rights, settings and
/// what it shares with the statements nested inside it.
pub(crate) struct StatementEnv<'a> {
    pub engine: &'a Engine,
    pub config: &'a LanguageState,
    /// The catalog cut the statement reads and writes against.
    pub catalog: &'a Arc<CatalogState>,
    pub rights: Arc<RightsContext>,
    pub cancel: Cancel,
    /// Uncommitted table churn of this transaction, visible only to it.
    pub pending_stat_churn: &'a BTreeMap<u32, u64>,
    pub read_committed: bool,
    pub snapshot_seq: u64,
    /// Set when a row lock found the row changed after the snapshot.
    pub retry: Arc<AtomicBool>,
    /// Nesting of trigger bodies that issued DML which fired further triggers.
    pub trigger_depth: Cell<usize>,
    /// Zero-based row the statement's own DML loop was processing when it
    /// failed; fresh for every attempt.
    pub fault_row: Cell<Option<u64>>,
    /// Session values captured once for this statement. Nested statements
    /// receive their own frame.
    pub slots: &'a RuntimeSlotFrame,
    /// Session state that nested executions of this statement add to.
    pub nested: &'a RefCell<NestedState>,
    pub statements: &'a RefCell<StatementCache>,
    pub instr: &'a Arc<PlanInstrumentation>,
    /// The committed state a plain read sees under the transaction's writes.
    pub view: Option<&'a FrozenReadView>,
    /// Session-local temporary table definitions.
    pub session_temporaries: &'a Arc<std::sync::Mutex<crate::session::SessionTempTables>>,
    /// Whether locking reads take gap/next-key interval locks (MySQL
    /// REPEATABLE READ / SERIALIZABLE).
    pub range_locks: bool,
    pub serializable_reads: bool,
}

/// The rights and definition notes nested evaluation of a write uses.
struct WriteServices(Arc<RightsContext>);

impl DmlSubqueryHost for WriteServices {
    fn notes(&self) -> &dyn DefinitionNotes {
        self.0.output.as_ref()
    }

    fn plan_rights(&self) -> Arc<dyn trixdb_ir::PlanRights> {
        as_plan_rights(Arc::clone(&self.0))
    }
}

/// What one dispatched command left for the driver to settle.
#[derive(Default)]
pub(crate) struct Effect {
    /// Rows changed per table, for statistics.
    pub churn: Vec<(u32, u64)>,
    /// Physical partitions to unlink once the command has committed.
    pub dropped_partitions: Vec<u64>,
    /// The count of a write whose output became the rows it returned.
    returned: Option<u64>,
}

impl StatementEnv<'_> {
    /// Run one compiled command in `txn`.
    pub(crate) fn dispatch(
        &self,
        txn: &mut Transaction,
        program: &Program,
        layout: &BindLayout,
        binds: &[Value],
        sequences: &mut SequenceCurrval,
        effect: &mut Effect,
    ) -> Result<Output, DbError> {
        match &program.command {
            Command::Query(query) => self.query(
                txn,
                query.as_ref(),
                &program.validity,
                layout,
                binds,
                sequences,
            ),
            Command::Mutation(mutation) => self.mutate(
                txn,
                mutation,
                program,
                BindInputs::new(binds, layout),
                sequences,
                effect,
            ),
            Command::Schema(command) => {
                let receipt = crate::schema::execute(txn, &self.schema_env(), command)?;
                effect.dropped_partitions = receipt.dropped_partitions;
                Ok(Output::Write {
                    affected: receipt.affected,
                    matched: None,
                    changed: None,
                })
            }
            Command::Analyze(command) => {
                crate::command::execute_analyze(txn, self.catalog, &self.cancel, command)?;
                Ok(Output::Command)
            }
            Command::LockTables(command) => {
                self.lock_tables(txn, command)?;
                Ok(Output::Command)
            }
            Command::SessionLockTables(_) | Command::UnlockTables => Err(DbError::Internal(
                "session table lock commands run at the session boundary".into(),
            )),
        }
    }

    fn schema_env(&self) -> SchemaEnv<'_> {
        SchemaEnv {
            storage: &self.engine.inner.storage,
            catalog: self.catalog,
            config: self.config,
            compiler: self.engine.inner.compiler.as_ref(),
            rights: Arc::clone(&self.rights),
            cancel: &self.cancel,
            unique_build_budget: self.engine.inner.unique_build_budget,
            session_temporaries: self.session_temporaries,
        }
    }

    /// The execution context of a query program over `txn` as it stands.
    pub(crate) fn query_context<'q>(
        &'q self,
        txn: &'q Transaction,
        frozen: &'q Arc<FrozenReadView>,
        layout: &'q BindLayout,
        binds: &'q [Value],
        for_update: Option<ForUpdateRuntime>,
        routine_host: Option<Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
    ) -> QueryContext<'q> {
        QueryContext {
            txn,
            frozen,
            catalog: self.catalog,
            config: self.config,
            binds,
            layout,
            instr: Some(Arc::clone(self.instr)),
            cancel: self.cancel.clone(),
            storage: Some(self.engine.inner.storage.clone()),
            catalog_pin: Some(Arc::clone(self.catalog)),
            pending_stat_churn: Some(self.pending_stat_churn),
            for_update,
            rights: as_plan_rights(Arc::clone(&self.rights)),
            slots: Some(self.slots),
            routine_host,
        }
    }

    fn query(
        &self,
        txn: &mut Transaction,
        program: &dyn QueryProgram,
        validity: &Validity,
        layout: &BindLayout,
        binds: &[Value],
        sequences: &mut SequenceCurrval,
    ) -> Result<Output, DbError> {
        let routing = program.may_call_mysql_routine().then(|| {
            Arc::new(crate::triggers::StatementFunctionService::new(
                self,
                txn,
                validity,
                sequences.series,
            ))
        });
        let routine_host: Option<Arc<dyn trixdb_compiler_port::QueryRoutineHost>> = routing
            .as_ref()
            .map(|service| Arc::clone(service) as Arc<dyn trixdb_compiler_port::QueryRoutineHost>);
        let result = self.query_result(
            txn,
            program,
            validity,
            layout,
            binds,
            sequences,
            routine_host,
        );
        let Some(service) = routing else {
            return result;
        };
        match result {
            Ok(output) => match output.materialize() {
                Ok(output) => {
                    service.finish(txn, true)?;
                    Ok(output)
                }
                Err(error) => {
                    let _ = service.finish(txn, false);
                    Err(error)
                }
            },
            Err(error) => {
                let _ = service.finish(txn, false);
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn query_result(
        &self,
        txn: &mut Transaction,
        program: &dyn QueryProgram,
        validity: &Validity,
        layout: &BindLayout,
        binds: &[Value],
        sequences: &mut SequenceCurrval,
        routine_host: Option<Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
    ) -> Result<Output, DbError> {
        let explicit_locks = program.row_locks();
        let locks = explicit_locks.or_else(|| self.serializable_reads.then_some(None));
        let Some(mut wait_secs) = locks else {
            let own = FrozenReadView::capture(txn);
            let frozen = Arc::new(match self.view {
                Some(view) => own.over(view),
                None => own,
            });
            let output = program.open(&self.query_context(
                txn,
                &frozen,
                layout,
                binds,
                None,
                routine_host,
            ))?;
            return self.finish_query(output, sequences);
        };
        if explicit_locks.is_none() && self.serializable_reads {
            wait_secs = Some(txn.lock_wait().as_secs());
        }
        // A row lock also announces a writer, so `LOCK TABLE` excludes it.
        for object in validity.objects.iter() {
            if object.kind == ObjectKind::Table
                && let Some(id) = object.object_id
            {
                let wait = wait_secs.map_or(txn.lock_wait(), std::time::Duration::from_secs);
                txn.lock_relation(id, LockMode::WriteIntent, LockWait::Wait(wait))?;
            }
        }
        let handle = txn.lock_handle();
        let own_write_keys = if txn.is_empty() {
            Arc::default()
        } else {
            Arc::new(
                txn.context()
                    .write_buf
                    .iter()
                    .flat_map(|(partition, writes)| {
                        writes.keys().map(move |key| (*partition, key.clone()))
                    })
                    .collect(),
            )
        };
        let for_update = ForUpdateRuntime {
            wait_secs,
            lock_handle: handle.clone(),
            snapshot_seq: self.snapshot_seq,
            storage: self.engine.inner.storage.clone(),
            retry_flag: Arc::clone(&self.retry),
            own_write_keys,
            range_locks: self.range_locks,
            implicit_shared: self.serializable_reads,
            cancel: self.cancel.clone(),
        };
        let frozen = Arc::new(FrozenReadView::capture(txn));
        // Every selected row is locked before the first one is returned.
        let locked = program
            .open(&self.query_context(txn, &frozen, layout, binds, Some(for_update), routine_host))
            .and_then(|output| self.finish_query(output, sequences))
            .and_then(Output::materialize);
        match locked {
            Ok(output) => {
                txn.adopt_locks(&handle);
                Ok(output)
            }
            Err(error) => {
                handle.rollback_acquired();
                Err(error)
            }
        }
    }

    /// A projection that allocates sequence values runs here, over its whole
    /// input; every other plan streams.
    fn finish_query(
        &self,
        output: QueryOutput,
        sequences: &mut SequenceCurrval,
    ) -> Result<Output, DbError> {
        match output {
            QueryOutput::Point { schema, row } => Ok(Output::Point { schema, row }),
            QueryOutput::Rows { schema, rows } => Ok(Output::Rows { schema, rows }),
            QueryOutput::Stream { schema, exec } => Ok(Output::Stream {
                schema,
                exec,
                cancel: None,
            }),
            QueryOutput::Planned(PlannedQuery { exec, deferred }) => match deferred {
                Some(deferred) => {
                    let (_, input) = collect(exec)?;
                    let rows = trixdb_executor::seqproj::evaluate_deferred_projection(
                        &self.engine.inner.storage,
                        self.catalog,
                        &deferred,
                        input,
                        sequences,
                    )?;
                    Ok(Output::Rows {
                        schema: deferred.schema.into(),
                        rows,
                    })
                }
                None => Ok(Output::Stream {
                    schema: Arc::from(exec.schema()),
                    exec,
                    cancel: None,
                }),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mutate(
        &self,
        txn: &mut Transaction,
        mutation: &Mutation,
        program: &Program,
        inputs: BindInputs<'_>,
        sequences: &mut SequenceCurrval,
        effect: &mut Effect,
    ) -> Result<Output, DbError> {
        // The branch shares the transaction's writes, so the statement's
        // first write copies them all: it is forked only when a function may
        // write in it.
        let routing = (self.config.dialect == trixdb_core::Dialect::MySql
            && program.may_call_mysql_routine)
            .then(|| {
                Arc::new(crate::triggers::StatementFunctionService::new(
                    self,
                    txn,
                    &program.validity,
                    sequences.series,
                ))
            });
        let compiled = &program.compiled;
        let routine_host: Option<Arc<dyn trixdb_compiler_port::QueryRoutineHost>> = routing
            .as_ref()
            .map(|service| Arc::clone(service) as Arc<dyn trixdb_compiler_port::QueryRoutineHost>);
        let write_scan = self.range_locks
            && matches!(mutation, Mutation::Update(_) | Mutation::Delete(_));
        let lock_handle = (write_scan || self.serializable_reads).then(|| txn.lock_handle());
        let locking = lock_handle.as_ref().map(|handle| {
            let own_write_keys = txn
                .context()
                .write_buf
                .iter()
                .flat_map(|(partition, writes)| writes.keys().map(|key| (*partition, key.clone())))
                .collect();
            ForUpdateRuntime {
                wait_secs: Some(txn.lock_wait().as_secs()),
                lock_handle: handle.clone(),
                snapshot_seq: self.snapshot_seq,
                storage: self.engine.inner.storage.clone(),
                retry_flag: Arc::clone(&self.retry),
                own_write_keys: Arc::new(own_write_keys),
                range_locks: true,
                implicit_shared: self.serializable_reads,
                cancel: self.cancel.clone(),
            }
        });
        let result = self.mutate_result(
            txn,
            mutation,
            compiled,
            inputs,
            sequences,
            effect,
            routine_host,
            locking,
        );
        if let Some(handle) = &lock_handle {
            if result.is_ok() {
                txn.adopt_locks(handle);
            } else {
                handle.rollback_acquired();
            }
        }
        let Some(service) = routing else {
            return result;
        };
        match result {
            Ok(output) => {
                service.finish(txn, true)?;
                Ok(output)
            }
            Err(error) => {
                let _ = service.finish(txn, false);
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mutate_result(
        &self,
        txn: &mut Transaction,
        mutation: &Mutation,
        compiled: &CompiledSlot,
        inputs: BindInputs<'_>,
        sequences: &mut SequenceCurrval,
        effect: &mut Effect,
        routine_host: Option<Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
        locking: Option<ForUpdateRuntime>,
    ) -> Result<Output, DbError> {
        // What does not fit is an error in a strict mode, for the rows read and
        // for the rows written.
        if let Some(mysql) = &self.slots.env {
            mysql.set_strict_write(mysql.modes.strict());
        }
        let triggers = StatementTriggers { env: self };
        if let Mutation::View(write) = mutation {
            let affected = triggers.replace_view_write(txn, write, inputs)?;
            return Ok(Output::Write {
                affected,
                matched: Some(affected),
                changed: Some(affected),
            });
        }
        // Taken, so that the statements triggers run do not add to it.
        let returned = self.nested.borrow_mut().returning.take().map(RefCell::new);
        let returning_schema = RefCell::new(Vec::new());
        let services = WriteServices(Arc::clone(&self.rights));
        let engine = &self.engine.inner;
        let env = crate::dml::WriteEnv {
            for_update: locking
                .as_ref()
                .filter(|lock| lock.implicit_shared)
                .cloned(),
            write_locking: locking,
            storage: &engine.storage,
            catalog: self.catalog,
            catalog_pin: self.catalog,
            live_catalog: engine.catalog.as_ref(),
            cancel: self.cancel.clone(),
            read_committed: self.read_committed,
            snapshot_seq: self.snapshot_seq,
            retry_flag: Some(self.retry.as_ref()),
            triggers: Some(&triggers),
            // The rows of a statement a trigger issued are not rows of the
            // statement the client sent.
            fault_row: (self.trigger_depth.get() == 0).then_some(&self.fault_row),
            services: &services,
            compiler: engine.compiler.as_ref(),
            compiled,
            slots: self.slots,
            returning: returned.as_ref(),
            returning_schema: &returning_schema,
            routine_host,
        };
        use crate::dml;
        let (churn, counts) = match mutation {
            Mutation::Insert(source) => {
                let (table, counts) = dml::insert_tracked(
                    txn,
                    &env,
                    self.config,
                    inputs,
                    source.as_ref(),
                    sequences,
                )?;
                (vec![(table, counts.affected)], counts)
            }
            Mutation::Update(source) => {
                dml::update_tracked(txn, &env, self.config, inputs, source.as_ref(), sequences)?
            }
            Mutation::Delete(source) => {
                dml::delete_tracked(txn, &env, self.config, inputs, source.as_ref())?
            }
            Mutation::Merge(source) => {
                let (table, counts) =
                    dml::merge_tracked(txn, &env, self.config, inputs, source.as_ref(), sequences)?;
                (vec![(table, counts.affected)], counts)
            }
            Mutation::InsertAll(source) => {
                let (churn, affected) = dml::insert_all_tracked(
                    txn,
                    &env,
                    self.config,
                    inputs,
                    source.as_ref(),
                    sequences,
                )?;
                effect.churn = churn;
                return Ok(Output::Write {
                    affected,
                    matched: Some(affected),
                    changed: Some(affected),
                });
            }
            Mutation::View(_) => unreachable!("handled above"),
        };
        if let Some(rows) = returned {
            let mut nested = self.nested.borrow_mut();
            nested.returning = Some(rows.into_inner());
            nested.returning_schema = returning_schema.into_inner();
        }
        effect.churn.extend(churn);
        Ok(Output::Write {
            affected: counts.affected,
            matched: Some(counts.matched),
            changed: Some(counts.changed),
        })
    }

    /// Every writer of a table takes its write intent first, so one relation
    /// lock excludes them all, over an empty table as over a full one.
    fn lock_tables(&self, txn: &mut Transaction, command: &LockTables) -> Result<(), DbError> {
        let wait = if command.nowait {
            LockWait::NoWait
        } else {
            LockWait::Wait(
                command
                    .wait_seconds
                    .map_or(txn.lock_wait(), std::time::Duration::from_secs),
            )
        };
        let mode = if command.exclusive {
            LockMode::Exclusive
        } else {
            LockMode::Shared
        };
        for target in &command.tables {
            let table = self
                .catalog
                .table(&target.schema, &target.name)
                .ok_or_else(|| {
                    DbError::TableNotFound(format!("{}.{}", target.schema, target.name))
                })?;
            txn.lock_relation(table.id, mode, wait)?;
        }
        Ok(())
    }
}

impl DmlTriggerHost for StatementTriggers<'_, '_> {
    fn table_triggers<'t>(
        &'t self,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Box<dyn DmlTableTriggers + 't>>, DbError> {
        crate::trigger::table_triggers(
            self,
            self.env.engine.inner.compiler.triggers(),
            catalog,
            table,
        )
    }
}

impl Output {
    /// Read a stream to its end.
    pub(crate) fn materialize(self) -> Result<Self, DbError> {
        match self {
            Self::Stream { exec, .. } => {
                let (schema, rows) = collect(exec)?;
                Ok(Self::Rows {
                    schema: schema.into(),
                    rows,
                })
            }
            other => Ok(other),
        }
    }
}

/// The compile request for a statement on one cut.
pub(crate) fn compile_input<'a>(
    engine: &'a Engine,
    catalog: &'a Arc<CatalogState>,
    config: &'a LanguageState,
    statement: &'a Statement,
    rights: &Arc<RightsContext>,
    instr: &'a Arc<PlanInstrumentation>,
) -> CompileInput<'a> {
    CompileInput {
        engine_id: engine.inner.engine_id,
        catalog,
        config,
        layout: &statement.layout,
        storage: &engine.inner.storage,
        rights: as_plan_rights(Arc::clone(rights)),
        instr,
        notes: Default::default(),
    }
}

/// Whether a program compiled earlier serves `config` on `catalog`.
pub(crate) fn is_valid(
    engine: &Engine,
    validity: &Validity,
    bind: &trixdb_ir::BindKey,
    catalog: &CatalogState,
) -> bool {
    validity.matches_with_objects(
        engine.inner.engine_id,
        bind,
        catalog.generation(),
        |object| crate::prepared::object_version_matches(object, catalog),
    )
}

/// The refusal of a prepared program that does not match `catalog`.
pub(crate) fn stale_error(
    validity: &Validity,
    bind: &trixdb_ir::BindKey,
    catalog: &CatalogState,
) -> DbError {
    DbError::StaleStatement(if validity.bind.same_context(bind) {
        StaleReason::CatalogChanged {
            compiled: validity.catalog_generation,
            pinned: catalog.generation(),
        }
    } else {
        StaleReason::ContextChanged
    })
}

/// READ COMMITTED writers hold an exclusive lock on every key they write:
/// rows, but also unique guards and index entries, so that a later statement's
/// newer snapshot cannot hide a competing commit. Returns whether one of the
/// keys written since `token` was already committed by someone else after the
/// snapshot, in which case the statement must run again.
pub(crate) fn lock_new_writes(
    txn: &mut Transaction,
    engine: &EngineInner,
    temporary: &[u32],
    token: StatementFrameToken,
) -> Result<bool, DbError> {
    let keys = txn.statement_new_keys(token);
    if keys.is_empty() {
        return Ok(false);
    }
    // Temporary table rows are private: every key of theirs starts with the
    // table id in partition 0.
    let mut stale = false;
    for key in keys {
        if key.0 == 0
            && temporary
                .iter()
                .any(|table_id| key.1.starts_with(&table_id.to_be_bytes()))
        {
            continue;
        }
        let wait = LockWait::Wait(txn.lock_wait());
        txn.lock_key(key.clone(), LockMode::Exclusive, wait)?;
        if engine.storage.current_seq() > txn.snapshot_seq() {
            let (_, committed) = engine.storage.committed_get(key.0, &key.1)?;
            stale |= committed != txn.snapshot_raw_get(key.0, &key.1)?;
        }
    }
    Ok(stale)
}

/// The result type of a value projected as it was bound. The statement says
/// nothing about it, so the value does: without this, `SELECT :1` would
/// describe a date as text and no encoder could represent it.
fn value_type(value: &Value) -> Option<DataType> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(_) => DataType::Bool,
        Value::Int64(_) => DataType::Int64,
        Value::Float64(_) => DataType::Float64,
        Value::Decimal(_) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        Value::Varchar(_) => DataType::Varchar { max_len: None },
        Value::Timestamp(_) => DataType::timestamp(),
        Value::TimestampTz { .. } => DataType::TimestampTz { precision: 6 },
        Value::Time(_) => DataType::Time { precision: 6 },
        Value::IntervalYm(_) => DataType::IntervalYm { precision: 9 },
        Value::IntervalDs(_) => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        Value::Uuid(_) => DataType::Uuid,
        Value::Bytes(_) => DataType::Bytes,
    })
}

fn retype_bound_columns(program: &dyn QueryProgram, binds: &[Value], output: &mut Output) {
    let (Output::Point { schema, .. }
    | Output::Rows { schema, .. }
    | Output::Stream { schema, .. }) = output
    else {
        return;
    };
    if program.bound_columns().is_empty() {
        return;
    }
    let mut retyped = schema.to_vec();
    for (column, slot) in program.bound_columns() {
        if let Some(data_type) = binds.get(*slot).and_then(value_type)
            && let Some(column) = retyped.get_mut(*column)
        {
            column.data_type = data_type;
        }
    }
    *schema = retyped.into();
}

impl Session {
    /// MySQL `LOCK TABLES`: commit pending work, release the previous set,
    /// then acquire real storage relation locks for the new set. The locks are
    /// owned by the session, so they survive the statements that follow until
    /// `UNLOCK TABLES` or connection close.
    fn lock_session_tables(
        &mut self,
        command: &SessionLockTables,
        cancel: &Cancel,
    ) -> Result<(), DbError> {
        self.txn_manager.repair_pending_statement()?;
        self.core.refuse_if_guarded(&self.txn_manager)?;
        self.commit()?;
        self.core.release_table_locks(&self.engine);
        let cut = self.current_cut();
        let mut resolved: BTreeMap<u32, bool> = BTreeMap::new();
        for target in &command.tables {
            let table = cut.table(&target.schema, &target.name).ok_or_else(|| {
                DbError::TableNotFound(format!("{}.{}", target.schema, target.name))
            })?;
            *resolved.entry(table.id).or_insert(false) |= target.write;
        }
        let owner = self.core.table_lock_owner(&self.engine);
        let wait = self
            .core
            .language
            .lock_wait()
            .unwrap_or(std::time::Duration::from_secs(5));
        let mut acquired: Vec<(u32, SessionTableLockEntry)> = Vec::new();
        for (&table_id, write) in &resolved {
            let mode = if *write {
                LockMode::Exclusive
            } else {
                LockMode::Shared
            };
            if let Err(error) = self.engine.inner.storage.lock_relation_owner(
                owner,
                table_id,
                mode,
                LockWait::Wait(wait),
                cancel,
            ) {
                for (done, _) in &acquired {
                    self.engine
                        .inner
                        .storage
                        .unlock_relation_owner(owner, *done);
                }
                return Err(error);
            }
            acquired.push((table_id, SessionTableLockEntry { write: *write }));
        }
        self.core.table_locks = acquired.into_iter().collect();
        Ok(())
    }

    /// While `LOCK TABLES` is active, every table a statement touches must be
    /// in the locked set, and a write (or locking read) needs a WRITE lock.
    fn check_table_locks(
        &self,
        access: &trixdb_compiler_port::AccessPlan,
        effects: Effects,
        cut: &CatalogState,
    ) -> Result<(), DbError> {
        if self.core.table_locks.is_empty() {
            return Ok(());
        }
        for requirement in &access.requirements {
            let (schema, name, write) = match requirement {
                AccessRequirement::Relation {
                    schema,
                    name,
                    action,
                    ..
                } => (
                    schema,
                    name,
                    *action != Action::Select || effects.locks_rows,
                ),
                AccessRequirement::Definition { schema, name }
                | AccessRequirement::Visible { schema, name } => (schema, name, false),
                _ => continue,
            };
            let (schema, name) = cut.resolve_object_name(schema, name);
            let Some(table) = cut.table(&schema, &name) else {
                continue;
            };
            match self.core.table_locks.get(&table.id) {
                None => return Err(DbError::Rule(Rule::TableNotLocked(name.to_lowercase()))),
                Some(entry) if write && !entry.write => {
                    return Err(DbError::Rule(Rule::TableReadLocked(name.to_lowercase())));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// Plain MySQL reads wait for another session's explicit exclusive table
    /// lock (`LOCK TABLES ... WRITE`), matching InnoDB's table-lock barrier
    /// without adding a relation lock to ordinary MVCC readers.
    fn wait_for_table_reads(
        &self,
        access: &trixdb_compiler_port::AccessPlan,
        cut: &CatalogState,
        cancel: &Cancel,
    ) -> Option<DbError> {
        if self.core.language.dialect != Dialect::MySql {
            return None;
        }
        let storage = &self.engine.inner.storage;
        if !storage.has_exclusive_relation_locks() {
            return None;
        }
        let txn = self.txn_manager.txn.as_ref()?;
        let owners = [Some(txn.txn_id()), self.core.table_lock_owner];
        let skip_buf = owners.map(|owner| owner.unwrap_or_default());
        let skip = &skip_buf[..owners.iter().flatten().count()];
        let wait = LockWait::Wait(
            self.core
                .language
                .lock_wait()
                .unwrap_or_else(|| txn.lock_wait()),
        );
        for requirement in &access.requirements {
            let AccessRequirement::Relation {
                schema,
                name,
                action: Action::Select,
                ..
            } = requirement
            else {
                continue;
            };
            let (schema, name) = cut.resolve_object_name(schema, name);
            let Some(table) = cut.table(&schema, &name) else {
                continue;
            };
            if let Err(error) = storage.wait_relation_readable(table.id, skip, wait, cancel) {
                return Some(error);
            }
        }
        None
    }

    /// Check the session's restrictions for a statement with these effects.
    /// Refusal happens before anything else: no commit, namespace write,
    /// transaction, sequence value, lock or row id.
    pub(crate) fn admit(&self, effects: Effects) -> Result<Permit, DbError> {
        let checked = crate::rights::EffectiveRights::restrictions(
            self.core.read_only,
            self.txn_manager.read_only(),
            effects,
        );
        match checked {
            Ok(()) => {
                self.observe(crate::admission::AdmissionEvent::Admitted);
                Ok(Permit { effects })
            }
            Err(error) => {
                self.observe(crate::admission::AdmissionEvent::Denied);
                Err(error)
            }
        }
    }

    /// The rights the next statement runs with over `cut`: its objects with the
    /// users, roles and grants current now.
    pub(crate) fn rights_on(&self, cut: &Arc<CatalogState>) -> Arc<RightsContext> {
        let live = self.engine.inner.catalog.pin();
        // Inside a stored unit the rights are the frame's; at top level they
        // follow from these inputs alone, so equal inputs reuse them.
        let top_level = self.frames.is_empty();
        let matches = |inputs: &crate::session::RightsInputs| {
            inputs.cut == cut.generation()
                && Arc::ptr_eq(&inputs.live, &live)
                && inputs.identity == self.core.identity
                && inputs.user == self.core.language.user
                && inputs.read_only == self.core.read_only
                && inputs.txn_read_only == self.txn_manager.read_only()
        };
        if top_level
            && let Some((inputs, rights)) = self.rights.borrow().as_ref()
            && matches(inputs)
        {
            return Arc::clone(rights);
        }
        let live_now = Arc::clone(&live);
        let security = if cut.generation() == live.generation() {
            live
        } else {
            Arc::new(cut.with_security_of(&live))
        };
        let inputs = crate::session::RightsInputs {
            cut: cut.generation(),
            live: live_now,
            identity: self.core.identity,
            user: self.core.language.user.clone(),
            read_only: self.core.read_only,
            txn_read_only: self.txn_manager.read_only(),
        };
        let rights = Arc::new(RightsContext {
            rights: self.effective_rights(),
            security,
            output: Arc::clone(&self.function_output),
            permitted: Default::default(),
        });
        if top_level {
            *self.rights.borrow_mut() = Some((inputs, Arc::clone(&rights)));
        }
        rights
    }

    /// Overlay this session's temporary tables on one base catalog cut.
    pub(crate) fn session_cut(&self, base: Arc<CatalogState>) -> Arc<CatalogState> {
        let mut temporaries = self
            .core
            .session_temporaries
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let catalog = &self.engine.inner.catalog;
        temporaries.overlay(base, || catalog.allocate_generation())
    }

    /// The live catalog cut with this session's temporary tables overlaid.
    pub(crate) fn live_cut(&self) -> Arc<CatalogState> {
        self.session_cut(self.engine.inner.catalog.pin())
    }

    /// The catalog cut the next statement sees.
    pub(crate) fn current_cut(&self) -> Arc<CatalogState> {
        let base = self
            .txn_manager
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        self.session_cut(base)
    }

    /// The program of `call` for `cut`, with the proof that it may run there.
    ///
    /// The privilege check comes first and reads only names: what a refused
    /// user learns must not depend on what the objects look like.
    fn authorize(
        &self,
        call: &Call<'_>,
        source: &dyn StatementSource,
        cut: &Arc<CatalogState>,
    ) -> Result<(Authorized, Arc<Program>), DbError> {
        let engine = &self.engine;
        let language = &self.core.language;
        let bind = self.bind_key();
        let bind = &*bind;
        let stats = &self.core.instrumentation.stats;
        let cacheable = !self.core.instrumentation.controls.disable_cache;
        let known = match call.prepared {
            Some(program) if is_valid(engine, &program.validity, bind, cut) => {
                Some(Arc::clone(program))
            }
            Some(program) => {
                stats.count(&stats.program_validation_failures, 1);
                return Err(stale_error(&program.validity, bind, cut));
            }
            None if cacheable => self
                .statements
                .borrow_mut()
                .program(call.statement, |validity| {
                    is_valid(engine, validity, bind, cut)
                }),
            None => None,
        };
        let inherited = call.batch.filter(|batch| batch.covers(cut));
        let authorized = match inherited {
            Some(batch) => batch.clone(),
            None => Authorized {
                generation: cut.generation(),
                rights: self.rights_on(cut),
            },
        };
        let input = compile_input(
            engine,
            cut,
            language,
            call.statement,
            &authorized.rights,
            &self.core.instrumentation,
        );
        // Rights and a program unchanged since they last passed need no check:
        // a grant or revoke makes new rights.
        let passed = known
            .as_ref()
            .is_some_and(|program| authorized.rights.passed(program));
        if inherited.is_none() && authorized.rights.rights.is_restricted() && !passed {
            let resolved;
            let plan = match &known {
                Some(program) => &program.access,
                None => {
                    resolved = source.access(&input)?;
                    &resolved
                }
            };
            authorized.rights.rights.check_plan(
                &authorized.rights.security,
                engine.inner.compiler.as_ref(),
                plan,
            )?;
        }
        let checked = inherited.is_none() && authorized.rights.rights.is_restricted();
        let program = match known {
            Some(program) => program,
            None => {
                let program = Arc::new(source.compile(&input)?);
                stats.count(&stats.program_compiles, 1);
                if cacheable {
                    self.statements
                        .borrow_mut()
                        .store_program(call.statement, &program);
                }
                program
            }
        };
        if checked {
            authorized.rights.pass(&program);
        }
        Ok((authorized, program))
    }

    /// Authorize `call` on the cut the next statement sees, for a batch whose
    /// rows share the proof.
    pub(crate) fn authorize_batch(
        &self,
        statement: &Arc<Statement>,
        program: &Arc<Program>,
    ) -> Result<Authorized, DbError> {
        let cut = self.current_cut();
        let rights = self.rights_on(&cut);
        // Judged before the handle's age: a REVOKE makes every handle stale,
        // and the revoked user must be told it lost access, not that its
        // handle is old.
        if rights.rights.is_restricted() {
            let input = compile_input(
                &self.engine,
                &cut,
                &self.core.language,
                statement,
                &rights,
                &self.core.instrumentation,
            );
            let plan = match &statement.action {
                StatementAction::Compiled(source) => source.access(&input)?,
                _ => program.access.clone(),
            };
            rights.rights.check_plan(
                &rights.security,
                self.engine.inner.compiler.as_ref(),
                &plan,
            )?;
        }
        self.observe(crate::admission::AdmissionEvent::Authorized);
        Ok(Authorized {
            generation: cut.generation(),
            rights,
        })
    }

    /// Run one statement from admission to its outcome.
    pub(crate) fn run(&mut self, call: &Call<'_>) -> Result<Output, DbError> {
        let permit = self.admit(call.statement.class.effects)?;
        self.run_admitted(permit, call)
    }

    pub(crate) fn run_admitted(
        &mut self,
        permit: Permit,
        call: &Call<'_>,
    ) -> Result<Output, DbError> {
        // One cancellation generation per statement. The signal half lives in
        // the session slot for the transport; the token half threads into every
        // executor this statement builds. The slot clears when the boundary
        // exits by any path, so a break can never cancel the wrong generation.
        // A statement inside a block shares the block's generation.
        let in_block = self.core.block_cancel.is_some();
        if !in_block {
            self.core.last_fault_row = None;
            self.function_output.clear_origin();
        }
        let (cancel, slot_guard) = match self.core.block_cancel.clone() {
            Some(cancel) => (cancel, CancelSlotGuard::none()),
            None => self.core.open_statement_cancel()?,
        };
        // The session schema is registered once per database, invisibly to user
        // transactions, so dictionary user ids never renumber when unrelated
        // schemas appear. A restricted user registers only once its statement
        // was authorized, so a refused statement leaves no trace.
        if !self.core.restricted() {
            self.register_namespace()?;
        }
        self.core.refresh_user_id(&self.engine);
        match &call.statement.action {
            StatementAction::Transaction(action) => {
                // COMMIT and a full ROLLBACK apply the identity rule themselves.
                if !matches!(
                    action,
                    trixdb_compiler_port::TxnAction::Commit
                        | trixdb_compiler_port::TxnAction::Rollback
                ) {
                    self.require_live_identity()?;
                }
                self.core
                    .apply_txn_action(&self.engine, &mut self.txn_manager, action.clone())?;
                Ok(Output::Command)
            }
            StatementAction::Account(account) => {
                self.require_live_identity()?;
                self.execute_account(account)?;
                Ok(Output::Command)
            }
            StatementAction::Session(_) | StatementAction::Program(_) => Err(DbError::Internal(
                "session statements do not reach the statement driver".into(),
            )),
            StatementAction::Compiled(source) => {
                self.require_live_identity()?;
                let result = self.run_compiled(permit, call, source.as_ref(), cancel, slot_guard);
                // The statement is over and its generation left the session's
                // slot, so no cancel reaches this token any more; letting it
                // go lets the next statement reuse the flag.
                if let Some(txn) = self.txn_manager.txn.as_mut() {
                    txn.set_cancel(Cancel::never());
                }
                result
            }
        }
    }

    /// An autocommit query outside any transaction, answered straight from the
    /// committed snapshot when its program can. The program found or compiled
    /// on the way is returned for the ordinary path.
    fn read_committed_snapshot(
        &mut self,
        call: &Call<'_>,
        source: &dyn StatementSource,
        cancel: &Cancel,
    ) -> Result<Option<Output>, DbError> {
        let catalog = &self.engine.inner.catalog;
        let (sequence, snapshot, cut) = self
            .engine
            .inner
            .storage
            .read_snapshot_with(|| catalog.pin())?;
        let (_, program) = self.authorize(call, source, &cut)?;
        let Command::Query(query) = &program.command else {
            return Ok(None);
        };
        let read = SnapshotRead {
            snapshot: &snapshot,
            sequence,
            catalog: &cut,
            config: &self.core.language,
            binds: call.binds,
            instr: &self.core.instrumentation,
            cancel,
        };
        let mut output = match query.open_snapshot(&read)? {
            None => return Ok(None),
            Some(QueryOutput::Point { schema, row }) => Output::Point { schema, row },
            Some(QueryOutput::Rows { schema, rows }) => Output::Rows { schema, rows },
            Some(QueryOutput::Stream { schema, exec }) => Output::Stream {
                schema,
                exec,
                cancel: None,
            },
            Some(QueryOutput::Planned(_)) => {
                return Err(DbError::Internal(
                    "a snapshot read produced an unfinished plan".into(),
                ));
            }
        };
        retype_bound_columns(query.as_ref(), call.binds, &mut output);
        // A snapshot query wrote no rows, but `LAST_INSERT_ID(expr)` in its
        // expression tree still changes the session value.
        if let Some(id) = self.core.language.diagnostics.insert_id() {
            self.core.language.last_insert_id = id;
        }
        Ok(Some(output))
    }

    fn run_compiled(
        &mut self,
        permit: Permit,
        call: &Call<'_>,
        source: &dyn StatementSource,
        cancel: Cancel,
        slot_guard: CancelSlotGuard,
    ) -> Result<Output, DbError> {
        let class = &call.statement.class;
        let in_block = self.core.block_cancel.is_some();
        let idle = self.txn_manager.txn.is_none();
        let controls = self.core.instrumentation.controls;
        if class.session_state && !in_block {
            let cut = self.current_cut();
            let (_authorized, program) = self.authorize(call, source, &cut)?;
            match &program.command {
                Command::SessionLockTables(command) => {
                    self.lock_session_tables(command, &cancel)?;
                    self.core.language.row_count = -1;
                    return Ok(Output::Command);
                }
                Command::UnlockTables => {
                    self.core.release_table_locks(&self.engine);
                    self.core.language.row_count = -1;
                    return Ok(Output::Command);
                }
                _ => {}
            }
        }
        if idle
            && class.query
            && !class.effects.locks_rows
            && !class.effects.allocates_sequence
            && !in_block
            && self.core.effective_autocommit(&self.txn_manager)
            && !self.core.restricted()
            && self.core.temp_rows.is_empty()
            && !self.core.has_session_temporary_tables()
            && self.core.table_locks.is_empty()
            && (self.core.language.dialect != Dialect::MySql
                || !self.engine.inner.storage.has_exclusive_relation_locks())
            && !controls.generic_only
            && !controls.force_base_scan
            && (call.prepared.is_some() || !controls.disable_cache)
            && let Some(mut output) = self.read_committed_snapshot(call, source, &cancel)?
        {
            self.core.language.row_count = -1;
            self.attach_cancel(&mut output, &cancel, slot_guard);
            return Ok(output);
        }
        self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
        if idle && self.txn_manager.txn_scope.is_idle() {
            self.core.enter_implicit_scope(&mut self.txn_manager);
        }
        self.txn_manager
            .txn_scope
            .apply_event(TxnEvent::StatementStart)?;

        // DDL commits the work before it, then runs in a transaction of its own
        // under exclusive schema admission: across its snapshot, the build and
        // the publishing commit no row write and no second DDL can commit, so a
        // backfill is complete when it is published. A temporary table is DDL
        // for privileges and trigger rules only: its definition is session state
        // and must leave the running transaction untouched.
        let temporary_ddl = class.temporary_ddl
            || (class.ddl
                && source.temporary_ddl(self.current_cut().as_ref(), &self.core.language));
        let ddl = class.ddl && !temporary_ddl;
        let mut schema_admission = None;
        if ddl {
            self.precommit_before_ddl()?;
            schema_admission = Some(self.engine.inner.schema_admission.clone().write_owned());
            self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
            self.txn_manager.ddl_private_txn = true;
        }
        let read_committed = !class.ddl
            && self
                .core
                .effective_isolation(&self.txn_manager)
                .writes_current_rows();
        // A plain read keeps the view of the transaction's first one.
        let plain_read = class.query
            && !class.effects.locks_rows
            && (self
                .core
                .effective_isolation(&self.txn_manager)
                .keeps_transaction_view()
                || self.core.effective_isolation(&self.txn_manager) == IsolationLevel::Snapshot);
        let viewed = plain_read && self.txn_manager.current_read_view().is_some();
        // A batch reads one cut, taken when it starts.
        if !idle && read_committed && !viewed && self.txn_manager.batch_scope.is_none() {
            self.core
                .refresh_read_committed(&self.engine, &mut self.txn_manager)?;
        }

        let keys = self.sequences.key_mark();
        self.sequences.rewind_keys(keys);
        let warnings_before = self.core.language.diagnostics.total();
        let mut attempt = 0;
        loop {
            let cut = match self.txn_manager.current_read_view() {
                Some(view) if plain_read => self.session_cut(Arc::clone(&view.catalog)),
                _ => self.current_cut(),
            };
            let first = Call {
                batch: call.batch.filter(|_| attempt == 0),
                ..*call
            };
            let (authorized, program) = match self.authorize(&first, source, &cut) {
                Ok(authorized) => {
                    if first.batch.is_none() {
                        self.observe(crate::admission::AdmissionEvent::Authorized);
                    }
                    authorized
                }
                Err(error) => {
                    // Refused before any effect: the transaction this statement
                    // opened is gone again, one that held work is as it was.
                    if ddl {
                        self.txn_manager.discard_ddl_private_txn();
                    } else {
                        self.core
                            .discard_opened_transaction(&mut self.txn_manager, idle);
                    }
                    return Err(error);
                }
            };
            if self.core.restricted() {
                self.register_namespace()?;
            }
            if let Err(error) =
                self.check_table_locks(&program.access, call.statement.class.effects, &cut)
            {
                if class.ddl {
                    self.txn_manager.discard_ddl_private_txn();
                } else {
                    self.core
                        .discard_opened_transaction(&mut self.txn_manager, idle);
                }
                return Err(error);
            }
            if let Some(error) = self.wait_for_table_reads(&program.access, &cut, &cancel) {
                if class.ddl {
                    self.txn_manager.discard_ddl_private_txn();
                } else {
                    self.core
                        .discard_opened_transaction(&mut self.txn_manager, idle);
                }
                return Err(error);
            }
            // Only a read of stored rows takes the view; `SELECT 1` does not.
            if plain_read
                && program
                    .validity
                    .objects
                    .iter()
                    .any(|object| object.kind == ObjectKind::Table)
            {
                self.txn_manager.take_read_view();
            }
            let view = self
                .txn_manager
                .current_read_view()
                .filter(|_| plain_read)
                .cloned();
            if call.batch.is_none() && permit.effects.has_effect() {
                self.observe(crate::admission::AdmissionEvent::FirstEffect);
            }
            let outcome = self.attempt(
                call,
                &authorized,
                &program,
                &cut,
                &cancel,
                read_committed,
                view.as_ref(),
            );
            match outcome {
                Attempt::Done(output, effect, frame) => {
                    return self.settle(
                        call,
                        &program,
                        output,
                        effect,
                        frame,
                        schema_admission.take(),
                        &cancel,
                        slot_guard,
                    );
                }
                Attempt::Overtaken(frame) if attempt < MAX_READ_COMMITTED_RESTARTS => {
                    self.undo_statement(frame)?;
                    self.core
                        .refresh_read_committed(&self.engine, &mut self.txn_manager)?;
                    self.core.language.diagnostics.truncate(warnings_before);
                    self.sequences.rewind_keys(keys);
                    attempt += 1;
                }
                Attempt::Overtaken(frame) => {
                    self.sequences.rewind_keys(keys);
                    return self.fail(DbError::SerializationConflict, ddl, frame);
                }
                Attempt::Failed(error, frame) => {
                    self.sequences.rewind_keys(keys);
                    return self.fail(error, ddl, frame);
                }
            }
        }
    }

    /// One execution of the program in its own statement frame.
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &mut self,
        call: &Call<'_>,
        authorized: &Authorized,
        program: &Arc<Program>,
        cut: &Arc<CatalogState>,
        cancel: &Cancel,
        read_committed: bool,
        view: Option<&ReadView>,
    ) -> Attempt {
        // The statement adds its row churn only once it settles, and nothing
        // changes the pending churn while it runs (the statement reads it
        // through a shared borrow), so a failed attempt has nothing to restore.
        let slots = self.core.language.capture_runtime_frame();
        let lock_wait = self.core.language.lock_wait();
        self.sequences.series = self.core.language.key_series();
        // Outside stored code the client itself receives the rows.
        let client_returning = self.returning.is_none() && call.statement.class.returning;
        // Only trigger bodies read the session's `CURRVAL` through here.
        let compiler = self.engine.inner.compiler.triggers();
        let mut nested = if crate::trigger::any_triggers(cut, compiler) {
            NestedState::seeded(&self.sequences)
        } else {
            NestedState::default()
        };
        nested.returning = (self.returning.is_some() || client_returning).then(Vec::new);
        let nested = RefCell::new(nested);
        // Each attempt starts with a clear flag of its own.
        let retry = if Arc::strong_count(&self.retry) == 1 {
            self.retry.store(false, Ordering::Relaxed);
            Arc::clone(&self.retry)
        } else {
            let fresh = Arc::new(AtomicBool::new(false));
            self.retry = Arc::clone(&fresh);
            fresh
        };
        let instr = self.statement_instrumentation(
            view.map_or(self.txn_manager.txn_generation, |view| view.generation),
        );
        let mut effect = Effect::default();
        let isolation = self.core.effective_isolation(&self.txn_manager);
        let range_locks = self.core.language.dialect == Dialect::MySql
            && matches!(
                isolation,
                IsolationLevel::RepeatableRead | IsolationLevel::Serializable
            );
        let serializable_reads = self.core.language.dialect == Dialect::MySql
            && isolation == IsolationLevel::Serializable
            && !self.core.effective_autocommit(&self.txn_manager);
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        txn.set_cancel(cancel.clone());
        if let Some(wait) = lock_wait {
            txn.set_lock_wait(wait);
        }
        txn.take_overtaken();
        let frame = txn.push_statement_frame();
        self.txn_manager.pending_statement_frame = Some(frame);
        let env = StatementEnv {
            engine: &self.engine,
            config: &self.core.language,
            catalog: cut,
            rights: Arc::clone(&authorized.rights),
            cancel: cancel.clone(),
            pending_stat_churn: &self.txn_manager.pending_stat_churn,
            read_committed,
            snapshot_seq: txn.snapshot_seq(),
            retry: Arc::clone(&retry),
            trigger_depth: Cell::new(0),
            fault_row: Cell::new(None),
            slots: &slots,
            nested: &nested,
            statements: &self.statements,
            instr: &instr,
            view: view.map(|view| &view.view),
            session_temporaries: &self.core.session_temporaries,
            range_locks,
            serializable_reads,
        };
        let mut result = env.dispatch(
            txn,
            program,
            &call.statement.layout,
            call.binds,
            &mut self.sequences,
            &mut effect,
        );
        let failed_row = env.fault_row.take();
        // Output and allocated values stay even when the statement failed.
        let mut nested = nested.into_inner();
        let returned = nested.returning.take().unwrap_or_default();
        let returned_schema = std::mem::take(&mut nested.returning_schema);
        nested.merge_into(&mut self.output, &mut self.sequences);
        self.function_output.drain_into(&mut self.output);
        if self.returning.is_some() {
            self.returning = Some(returned);
        } else if client_returning && let Ok(output) = &mut result {
            effect.returned = output.affected();
            *output = Output::Rows {
                schema: returned_schema.into(),
                rows: returned,
            };
        }
        if read_committed && result.is_ok() {
            let temporary: Vec<u32> = cut
                .temporary_tables()
                .map(|(table_id, _)| table_id)
                .collect();
            match lock_new_writes(txn, &self.engine.inner, &temporary, frame) {
                Ok(false) => {}
                Ok(true) => {
                    retry.store(true, Ordering::Release);
                    result = Err(DbError::SerializationConflict);
                }
                Err(error) => result = Err(error),
            }
        }
        self.txn_manager.pending_statement_frame = None;
        // The row belongs to the attempt that ended the statement: a restart
        // that later succeeds, or a nested statement, leaves none.
        if self.core.block_cancel.is_none() {
            self.core.last_fault_row = if result.is_err() { failed_row } else { None };
        }
        match result {
            Ok(output) => Attempt::Done(output, effect, frame),
            Err(DbError::SerializationConflict)
                if (txn.take_overtaken() || retry.load(Ordering::Acquire)) && read_committed =>
            {
                Attempt::Overtaken(frame)
            }
            Err(error) => Attempt::Failed(error, frame),
        }
    }

    /// The instrumentation the statement runs under. A transaction whose
    /// snapshot predates a schema change reads base rows only: the indexes of
    /// its cut may be gone.
    fn statement_instrumentation(&self, generation: u64) -> Arc<PlanInstrumentation> {
        let current = self.engine.inner.schema_generation.load(Ordering::Acquire);
        if generation == current {
            return Arc::clone(&self.core.instrumentation);
        }
        let mut controls = self.core.instrumentation.controls;
        controls.force_base_scan = true;
        Arc::new(self.core.instrumentation.with_controls(controls))
    }

    /// Make a successful statement's effects the transaction's, or commit them.
    #[allow(clippy::too_many_arguments)]
    fn settle(
        &mut self,
        call: &Call<'_>,
        program: &Program,
        mut output: Output,
        effect: Effect,
        frame: StatementFrameToken,
        schema_admission: Option<crate::engine::WriteAdmissionGuard>,
        cancel: &Cancel,
        slot_guard: CancelSlotGuard,
    ) -> Result<Output, DbError> {
        let batch = call.batch.is_some();
        if !batch {
            self.observe(crate::admission::AdmissionEvent::Executed);
        }
        self.core
            .merge_additive_partitions(&self.engine, &mut self.txn_manager);
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        if let Err(error) = txn.commit_statement_frame(frame) {
            self.txn_manager.poisoned = true;
            return Err(error);
        }
        for (table, rows) in effect.churn {
            if rows > 0 {
                *self
                    .txn_manager
                    .pending_stat_churn
                    .entry(table)
                    .or_default() += rows;
            }
        }
        if let Some(admission) = schema_admission {
            // The statement's catalog writes are complete: derive the
            // dependency edges they leave before they commit.
            let compiler = self.engine.inner.compiler.as_ref();
            if let Err(error) = crate::schema::refresh_dependency_edges(txn, compiler) {
                self.txn_manager.discard_ddl_private_txn();
                return Err(error);
            }
            self.commit_schema_change(admission, true, effect.dropped_partitions)?;
        } else if self.core.effective_autocommit(&self.txn_manager) {
            self.commit()?;
        }
        // A row of a batch publishes nothing: the batch publishes its total
        // once, the same way on every path.
        if !batch {
            self.core.language.row_count = effect
                .returned
                .or(output.affected())
                .map_or(-1, |rows| i64::try_from(rows).unwrap_or(i64::MAX));
            if let Some(id) = self.sequences.generated_id {
                self.core.language.last_insert_id = id;
            }
            if let Some(id) = self.core.language.diagnostics.insert_id() {
                self.core.language.last_insert_id = id;
            }
            for note in &program.notes {
                self.core.language.diagnostics.push(note.clone());
            }
        }
        if let Command::Query(query) = &program.command {
            retype_bound_columns(query.as_ref(), call.binds, &mut output);
        }
        if self.core.block_cancel.is_none() {
            self.attach_cancel(&mut output, cancel, slot_guard);
        }
        Ok(output)
    }

    /// A streaming result keeps its statement's cancellation generation alive
    /// until the cursor ends.
    fn attach_cancel(&self, output: &mut Output, cancel: &Cancel, slot_guard: CancelSlotGuard) {
        if let Output::Stream { cancel: guard, .. } = output
            && let Some(flag) = cancel.flag_arc()
        {
            *guard = Some(CursorCancelGuard::new(
                self.core.cancel_handle.clone(),
                flag,
            ));
            slot_guard.disarm();
        }
    }

    /// Take back one attempt. A statement that cannot be undone leaves a
    /// transaction whose contents are unknown.
    fn undo_statement(&mut self, frame: StatementFrameToken) -> Result<(), DbError> {
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        if let Err(error) = txn.rollback_statement_frame(frame) {
            self.txn_manager.poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    fn fail(
        &mut self,
        error: DbError,
        ddl: bool,
        frame: StatementFrameToken,
    ) -> Result<Output, DbError> {
        self.core.language.row_count = -1;
        let _ = self
            .txn_manager
            .txn_scope
            .apply_event(TxnEvent::StatementFailed);
        let victim = matches!(error, DbError::DeadlockDetected)
            && self.core.language.semantics().deadlock_ends_transaction;
        if ddl {
            self.txn_manager.discard_ddl_private_txn();
        } else if victim || self.core.effective_autocommit(&self.txn_manager) {
            // The rollback is an entry point of its own and clears the row;
            // this failure's row survives it.
            let row = self.core.last_fault_row;
            self.rollback()?;
            self.core.last_fault_row = row;
        } else {
            self.undo_statement(frame)?;
        }
        Err(error)
    }

    /// Commit the work pending before a definition statement runs.
    ///
    /// This is the one place that decides when DDL commits, and every DDL entry
    /// (a catalog definition, an account statement, a MySQL database command)
    /// orders its stages through it: parse and shape validation, then session
    /// restrictions, then this commit, then the privilege check.
    ///
    /// The resulting order is that a syntax error commits nothing, while a
    /// privilege or semantic error has already committed the work before it. It
    /// follows Oracle's documented implicit commit before DDL ("Oracle Database
    /// implicitly commits the current transaction before and after every DDL
    /// statement") and has not been confirmed against a live Oracle run. MySQL
    /// implicitly commits before DDL, also when the statement then fails, as
    /// documented.
    pub(crate) fn precommit_before_ddl(&mut self) -> Result<(), DbError> {
        self.core.refuse_if_guarded(&self.txn_manager)?;
        self.observe(crate::admission::AdmissionEvent::PreCommit);
        self.commit()?;
        self.txn_manager
            .txn_scope
            .apply_event(TxnEvent::DdlPrecommit)?;
        Ok(())
    }

    /// Publish the private DDL transaction under the exclusive admission it was
    /// built with, then unlink what it dropped.
    pub(crate) fn commit_schema_change(
        &mut self,
        admission: crate::engine::WriteAdmissionGuard,
        destructive: bool,
        dropped_partitions: Vec<u64>,
    ) -> Result<(), DbError> {
        let txn = self
            .txn_manager
            .txn
            .take()
            .expect("DDL transaction ensured");
        self.txn_manager.ddl_private_txn = false;
        self.txn_manager.pinned_catalog = None;
        self.txn_manager.end_txn_scope();
        self.txn_manager.txn_isolation = None;
        self.txn_manager.txn_read_only = None;
        self.core.commit_ddl_private(
            &self.engine,
            &mut self.txn_manager,
            txn,
            admission,
            destructive,
        )?;
        for partition in dropped_partitions {
            if let Err(error) = self.engine.inner.storage.mark_partition_dropped(partition) {
                tracing::warn!(
                    partition,
                    %error,
                    "a committed schema change could not unlink a physical partition"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn status(&self) -> SessionStatus {
        SessionStatus {
            // BEGIN enters an explicit scope before storage needs a snapshot.
            // Clients must see the transaction as active during that interval.
            in_transaction: self.txn_manager.txn.is_some()
                || self.txn_manager.txn_scope.is_explicit(),
            autocommit: self.core.effective_autocommit(&self.txn_manager),
            warning_count: u32::try_from(self.core.language.diagnostics.total())
                .unwrap_or(u32::MAX),
        }
    }

    /// Wrap a finished statement's output as the public result.
    pub(crate) fn execution_of(&mut self, statement: &Statement, output: Output) -> Execution {
        let outcome = match output {
            Output::Stream {
                schema,
                exec,
                cancel,
            } => Outcome::Rows(
                QueryCursor::streaming(schema, exec, cancel)
                    .tracked(&self.core.cursor_registry)
                    .owned_by(self.engine.clone()),
            ),
            Output::Point { schema, row } => Outcome::Rows(QueryCursor::from_point(schema, row)),
            Output::Rows { schema, rows } => Outcome::Rows(QueryCursor::from_parts(schema, rows)),
            Output::Write {
                affected,
                matched,
                changed,
            } if statement.class.dml => Outcome::Mutation(MutationResult {
                affected,
                matched,
                changed,
                generated_id: self.sequences.generated_id.take(),
                supplied_id: self.sequences.supplied_id.take(),
            }),
            Output::Write { .. } | Output::Command => Outcome::Command,
        };
        Execution {
            outcome,
            status: self.status(),
        }
    }
}

/// How one attempt of a statement ended. The frame is still open and the churn
/// is what the transaction had recorded before it.
enum Attempt {
    Done(Output, Effect, StatementFrameToken),
    /// A concurrent commit changed a row the statement locked.
    Overtaken(StatementFrameToken),
    Failed(DbError, StatementFrameToken),
}
