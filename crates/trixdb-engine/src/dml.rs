//! INSERT, UPDATE, and DELETE execution.

use trixdb_core::{ColumnMeta, DbError, NotNullColumn, Row, Value};
use trixdb_frontend_support::{CatalogScope, DefinitionNotes};
use trixdb_storage::FrozenReadView;
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{
    ColumnDef, DefinitionKey, DeleteRule, IdentityGeneration, TableDef, allocate_table_rowids,
};
use crate::dialect::BindConfig;
use crate::rowstore::find_or_create_partition;
use trixdb_dialect_oracle::plsql::{TriggerEvent, TriggerTiming};
use trixdb_executor::{partitions_for_scan, scan_table_rows};
use trixdb_executor::{
    publish_visible_row as write_row_and_indexes_visible,
    remove_visible_row as delete_row_and_indexes,
};
pub use trixdb_frontend_support::dml::ValuesCell;
pub(crate) use trixdb_frontend_support::dml::WriteExprs;
use trixdb_frontend_support::dml::{
    BoundInsertAllPlan, BoundInsertAllTarget, BoundInsertInputs, BoundInsertTarget,
    BoundMergeClause as LoweredMergeClause, BoundMergeSource, DeletePlanSource,
    InsertAllPlanSource, InsertPlanSource, MergePlanSource, SourceQuery, UpdatePlanSource,
    insert_arity_error,
};
use trixdb_frontend_support::expr_bind::{Binder, ScalarSubqueryCapture};
use trixdb_ir::access::AccessPath;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};
use trixdb_ir::{Scope, ScopeColumn};
use trixdb_planner::access::AccessTemplate;
use trixdb_rowstore::values::{coerce_column, localize};

/// What compiling one UPDATE or DELETE produces before the engine caches it.
pub(crate) struct CompiledWriteProgram {
    pub(crate) target: CompiledTarget,
    pub(crate) captures: Vec<ScalarSubqueryCapture>,
    pub(crate) exprs: WriteExprs,
    /// How candidate rows are read, decided with the program from the
    /// predicate's subquery-free conjuncts.
    pub(crate) access: AccessTemplate,
}

/// The candidate read of one execution. It narrows the rows visited; the whole
/// predicate is still evaluated on each.
pub(crate) struct CandidateAccess {
    pub(crate) path: AccessPath,
    pub(crate) partition_bounds: Vec<(trixdb_ir::CompareOp, i64)>,
}

/// A resolved compiled write program as the executor sees it.
pub(crate) trait DmlWriteProgram: Send + Sync {
    fn target(&self) -> &CompiledTarget;
    fn as_any(&self) -> &dyn std::any::Any;
    fn has_subqueries(&self) -> bool;

    /// The compiled access with this execution's keys.
    fn access(
        &self,
        filled: Option<&BoundExpr>,
        binds: &[Value],
        config: &dyn BindConfig,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<CandidateAccess, DbError>;

    /// The expressions with this execution's parameters and session values.
    fn instantiate<'a>(
        &'a self,
        binds: &[Value],
        config: &dyn BindConfig,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<std::borrow::Cow<'a, WriteExprs>, DbError>;
}

/// Cache port the engine's statement slot implements for UPDATE/DELETE.
pub(crate) trait DmlWriteProgramSlot {
    fn resolve(
        &self,
        engine_id: u64,
        catalog: &crate::catalog::CatalogState,
        config: &dyn BindConfig,
        compile: &mut dyn FnMut(bool) -> Result<(CompiledWriteProgram, bool), DbError>,
    ) -> Result<std::sync::Arc<dyn DmlWriteProgram>, DbError>;
}

/// A bound expression evaluator that also resolves captured subqueries in a
/// DML row loop.
pub(crate) trait DmlSubqueryEval {
    fn eval(&mut self, txn: &Transaction, expr: &BoundExpr, row: &Row) -> Result<Value, DbError>;
}

/// Request to plan one SQL source query for an INSERT/MERGE/INSERT ALL.
pub(crate) struct DmlSourceQuery<'a> {
    pub txn: &'a Transaction,
    pub frozen: &'a std::sync::Arc<FrozenReadView>,
    pub catalog: &'a crate::catalog::CatalogState,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub layout: &'a trixdb_frontend_support::bind::BindLayout,
    pub cancel: trixdb_core::cancel::Cancel,
    pub storage: Option<Storage>,
    pub catalog_pin: Option<std::sync::Arc<crate::catalog::CatalogState>>,
    pub query: &'a SourceQuery,
}

/// Request to open a subquery evaluator bound to one statement's read view.
pub(crate) struct DmlEvaluatorRequest<'a> {
    pub frozen: &'a std::sync::Arc<FrozenReadView>,
    pub catalog: &'a crate::catalog::CatalogState,
    pub storage: Option<&'a Storage>,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub layout: &'a trixdb_frontend_support::bind::BindLayout,
    pub cancel: &'a trixdb_core::cancel::Cancel,
    pub slots: &'a trixdb_ir::RuntimeSlotFrame,
}

/// Materialized rows (and optional deferred projection) of a DML source query.
pub(crate) type DmlSourceRows = (
    Vec<ColumnMeta>,
    Vec<Row>,
    Option<trixdb_executor::DeferredProjection>,
);

/// Engine services the DML pipeline needs without naming engine modules:
/// stored-definition notes, source-query planning and subquery evaluators.
pub(crate) trait DmlSubqueryHost {
    fn notes(&self) -> &dyn DefinitionNotes;

    fn plan_query(&self, request: DmlSourceQuery<'_>) -> Result<DmlSourceRows, DbError>;

    fn open_fresh<'a>(
        &self,
        captures: &[ScalarSubqueryCapture],
        probe_txn: &Transaction,
        request: DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn DmlSubqueryEval + 'a>, DbError>;

    fn open_cached<'a>(
        &self,
        program: &dyn DmlWriteProgram,
        probe_txn: &Transaction,
        request: DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn DmlSubqueryEval + 'a>, DbError>;
}

/// Trigger hooks the engine session supplies to the DML pipeline. The DML
/// owner runs rows through triggers without importing the engine's trigger
/// parser or session state.
pub(crate) trait DmlTriggerHost {
    fn table_triggers<'t>(
        &'t self,
        catalog: &crate::catalog::CatalogState,
        table: &TableDef,
    ) -> Result<Option<Box<dyn DmlTableTriggers + 't>>, DbError>;
}

/// The triggers defined on one table, already resolved for this catalog cut.
pub(crate) trait DmlTableTriggers {
    fn observe_sequences(&self, currval: &mut trixdb_executor::seqproj::SequenceCurrval);

    fn statement(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError>;

    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
        old: Option<&[Value]>,
        new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError>;
}

/// Distinguishes how an INSERT input cell was supplied (Q2.1). The states
/// matter even when the evaluated value is NULL: only omitted columns and the
/// DEFAULT keyword receive the column default; a supplied NULL stays NULL.
#[derive(Debug, Clone)]
pub enum InputCell {
    Omitted,
    DefaultKeyword,
    Supplied(Value),
}

/// Execution environment shared by DML write paths (C3): the storage
/// engine, the transaction-pinned immutable catalog state used to shape all
/// reads and writes, and the live catalog handle used only for post-commit
/// publication of lazily created interval partitions.
pub struct WriteEnv<'a> {
    pub storage: &'a Storage,
    pub catalog: &'a crate::catalog::CatalogState,
    pub live_catalog: &'a crate::catalog::Catalog,
    /// Cooperative cancellation token of the executing statement. DML source
    /// scans (INSERT..SELECT, UPDATE/DELETE driving scans) poll it through
    /// their executors.
    pub cancel: trixdb_core::cancel::Cancel,
    /// When true, DML acquires exclusive row locks and signals
    /// SerializationConflict + `retry_flag` if a locked row changed after `snapshot_seq`.
    pub read_committed: bool,
    pub snapshot_seq: u64,
    pub retry_flag: Option<&'a std::sync::atomic::AtomicBool>,
    /// Runs trigger bodies; `None` where triggers do not apply.
    pub(crate) triggers: Option<&'a dyn DmlTriggerHost>,
    /// The statement's own slot for the zero-based row a multi-row loop is
    /// processing. `None` for nested trigger statements, whose inner rows are
    /// not rows of the statement the client sent.
    pub(crate) fault_row: Option<&'a std::cell::Cell<Option<u64>>>,
    /// Engine-provided execution services: stored-function rights for nested
    /// evaluation, source-query planning and definition notes.
    pub(crate) services: &'a dyn DmlSubqueryHost,
    pub(crate) engine_id: u64,
    /// Session values captured for this statement.
    pub(crate) slots: &'a trixdb_ir::RuntimeSlotFrame,
    /// Collects `RETURNING` rows; `None` when the caller has nowhere to
    /// receive them.
    pub(crate) returning: Option<&'a std::cell::RefCell<Vec<Row>>>,
    /// Descriptors of the collected `RETURNING` columns.
    pub(crate) returning_schema: &'a std::cell::RefCell<Vec<ColumnMeta>>,
}

impl<'a> WriteEnv<'a> {
    /// The stored-definition sink for bind failures in this statement.
    pub(crate) fn notes(&self) -> &dyn DefinitionNotes {
        self.services.notes()
    }

    /// Where the rows of a statement with `RETURNING` go. Refused before any
    /// effect when nothing can receive them.
    fn collector(
        &self,
        requested: bool,
    ) -> Result<Option<&'a std::cell::RefCell<Vec<Row>>>, DbError> {
        match (requested, self.returning) {
            (false, _) => Ok(None),
            (true, Some(rows)) => Ok(Some(rows)),
            (true, None) => Err(DbError::Unsupported(
                "RETURNING is not supported for this statement form".into(),
            )),
        }
    }

    /// Head the `RETURNING` columns from the frontend-computed names.
    fn describe_returning_bound(&self, names: &[String], exprs: &[BoundExpr]) {
        *self.returning_schema.borrow_mut() = names
            .iter()
            .zip(exprs)
            .map(|(name, expr)| ColumnMeta::new(name.clone(), expr.data_type(), true))
            .collect();
    }

    /// Record the zero-based row the loop is processing.
    pub(crate) fn note_row(&self, row: usize) {
        if let Some(slot) = self.fault_row {
            slot.set(Some(row as u64));
        }
    }

    /// The loop is past its rows: later failures are not row failures.
    pub(crate) fn clear_row(&self) {
        if let Some(slot) = self.fault_row {
            slot.set(None);
        }
    }

    /// Whether writes to `table_id` take row locks: only under READ
    /// COMMITTED, and never for the private rows of a temporary table.
    pub(crate) fn row_locks(&self, table_id: u32) -> bool {
        self.read_committed && self.catalog.temporary_scope(table_id).is_none()
    }
}

/// Physical effects of one inserted row: partition placement, row locking
/// under READ COMMITTED, constraint bookkeeping and row/index publication.
/// [`TableWriter`] adds triggers around this; the compiled batch driver, which
/// runs only for trigger-free tables, calls it directly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_row_effects_parts(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    live_catalog: &crate::catalog::Catalog,
    table: &TableDef,
    row: &[Value],
    read_committed: bool,
    snapshot_seq: u64,
    retry_flag: Option<&std::sync::atomic::AtomicBool>,
    constraints: &mut crate::constraints::Statement<'_>,
    scratch: Option<&mut crate::rowstore::WriteScratch>,
) -> Result<trixdb_core::PartitionId, DbError> {
    let partition = find_or_create_partition(txn, storage, catalog, live_catalog, table, row)?;
    if read_committed
        && catalog.temporary_scope(table.id).is_none()
        && !table.primary_key.is_empty()
    {
        let pk_vals = table.pk_values(row);
        if !pk_vals.iter().any(Value::is_null) {
            let pk_vals = table.canonical_pk(&pk_vals)?;
            let row_key = key_codec::row_key(table.id, &pk_vals);
            acquire_dml_row_lock(
                txn,
                storage,
                partition.id,
                &row_key,
                None,
                snapshot_seq,
                retry_flag,
            )?;
        }
    }
    constraints.row_written(row)?;
    match scratch {
        Some(scratch) => trixdb_executor::publish_visible_row_with_scratch(
            txn,
            catalog,
            table,
            partition.id,
            row,
            scratch,
        )?,
        None => write_row_and_indexes_visible(txn, catalog, table, partition.id, row)?,
    }
    Ok(partition.id)
}

/// Shared delete row effects: physical row/index removal and foreign-key
/// removal bookkeeping. DELETE, MERGE delete, REPLACE and cascades share it.
pub(crate) fn delete_row_effects(
    txn: &mut Transaction,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    key: Vec<u8>,
    values: &[Value],
    constraints: Option<&mut crate::constraints::Statement<'_>>,
) -> Result<(), DbError> {
    delete_row_and_indexes(txn, table, partition, key, values)?;
    if let Some(constraints) = constraints {
        constraints.row_removed(values);
    }
    Ok(())
}

/// Physical effects of one updated row: validate, record the old and new
/// images, then either rewrite the base payload in place or delete and
/// reinsert with indexes and partition routing.
#[allow(clippy::too_many_arguments)]
fn update_row_effects(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    table: &TableDef,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    old_values: &[Value],
    new_values: &[Value],
    in_place: bool,
    constraints: &mut crate::constraints::Statement<'_>,
    deferred: Option<&mut Vec<DeferredImage>>,
) -> Result<(), DbError> {
    validate_not_null(table, new_values)?;
    constraints.row_written(new_values)?;
    constraints.row_replaced(old_values);
    if in_place {
        trixdb_executor::rewrite_visible_payload(txn, partition, key.to_vec(), new_values)?;
        return Ok(());
    }
    if let Some(deferred) = deferred {
        delete_row_and_indexes(txn, table, partition, key.to_vec(), old_values)?;
        deferred.push((
            env.fault_row.and_then(std::cell::Cell::get),
            new_values.to_vec(),
        ));
        return Ok(());
    }
    let target_partition = find_or_create_partition(
        txn,
        env.storage,
        env.catalog,
        env.live_catalog,
        table,
        new_values,
    )?;
    delete_row_and_indexes(txn, table, partition, key.to_vec(), old_values)?;
    write_row_and_indexes_visible(txn, env.catalog, table, target_partition.id, new_values)?;
    Ok(())
}

/// Dependency columns whose change invalidates base-key, partition, secondary
/// index or unique-guard entries beyond the base payload.
fn update_dependency_columns(table: &TableDef) -> std::collections::HashSet<usize> {
    let mut dependencies = std::collections::HashSet::new();
    dependencies.extend(table.primary_key.iter().copied());
    if let Some(partition_column) = table.partition_column_name()
        && let Some(slot) = table.column_index(partition_column)
    {
        dependencies.insert(slot);
    }
    for index in table.physical_indexes() {
        for column in &index.columns {
            dependencies.insert(column.column_idx);
        }
    }
    dependencies
}

/// A replaced row's new image and the statement row that produced it.
type DeferredImage = (Option<u64>, Vec<Value>);

/// The single write pipeline of one statement against one table. Text
/// INSERT/UPDATE/DELETE, prepared execution of those, MERGE, multitable INSERT
/// and MySQL conflict handling all apply rows through it, so triggers, virtual
/// columns, constraints, locks and index maintenance happen in one order.
///
/// Callers select candidate rows before the first write. This type never
/// re-evaluates a predicate over them.
pub(crate) struct TableWriter<'a> {
    table: std::sync::Arc<TableDef>,
    constraints: crate::constraints::Statement<'a>,
    triggers: Option<Box<dyn DmlTableTriggers + 'a>>,
    target: CompiledTarget,
    /// New images awaiting their statement-level uniqueness check.
    deferred: Option<Vec<DeferredImage>>,
}

/// What writing one table takes that binding produces, reusable while the
/// catalog cut it was bound against stands.
#[derive(Clone)]
pub(crate) struct CompiledTarget {
    pub(crate) table: std::sync::Arc<TableDef>,
    constraints: std::sync::Arc<crate::constraints::TableConstraints>,
    virtuals: std::sync::Arc<VirtualColumns>,
    /// Columns whose assignment rules out an in-place payload rewrite.
    dependencies: std::sync::Arc<std::collections::HashSet<usize>>,
}

impl CompiledTarget {
    fn compile(
        catalog: &crate::catalog::CatalogState,
        table: std::sync::Arc<TableDef>,
        output: &dyn DefinitionNotes,
    ) -> Result<Self, DbError> {
        Ok(Self {
            constraints: std::sync::Arc::new(crate::constraints::TableConstraints::bind(
                catalog, &table, output,
            )?),
            virtuals: std::sync::Arc::new(VirtualColumns::compile(catalog, &table, output)?),
            dependencies: std::sync::Arc::new(update_dependency_columns(&table)),
            table,
        })
    }
}

impl<'a> TableWriter<'a> {
    pub(crate) fn new(
        env: &WriteEnv<'a>,
        table: std::sync::Arc<TableDef>,
    ) -> Result<Self, DbError> {
        Self::compiled(
            env,
            CompiledTarget::compile(env.catalog, table, env.notes())?,
        )
    }

    fn compiled(env: &WriteEnv<'a>, target: CompiledTarget) -> Result<Self, DbError> {
        Ok(Self {
            constraints: crate::constraints::Statement::bound(
                env.catalog,
                std::sync::Arc::clone(&target.table),
                std::sync::Arc::clone(&target.constraints),
            ),
            triggers: match env.triggers {
                Some(host) => host.table_triggers(env.catalog, &target.table)?,
                None => None,
            },
            table: std::sync::Arc::clone(&target.table),
            target,
            deferred: None,
        })
    }

    /// Check primary and unique keys when the statement finishes instead of
    /// row by row, as Oracle's immediate constraints do: every replaced image
    /// leaves before any new one is stored.
    pub(crate) fn defer_uniqueness(&mut self, defer: bool) {
        self.deferred = defer.then(Vec::new);
    }

    /// Store the images a deferring statement replaced.
    fn store_deferred(&mut self, txn: &mut Transaction, env: &WriteEnv<'_>) -> Result<(), DbError> {
        let Some(deferred) = self.deferred.as_mut() else {
            return Ok(());
        };
        for (row, values) in std::mem::take(deferred) {
            if let Some(row) = row {
                env.note_row(row as usize);
            }
            let partition = find_or_create_partition(
                txn,
                env.storage,
                env.catalog,
                env.live_catalog,
                &self.table,
                &values,
            )?;
            write_row_and_indexes_visible(txn, env.catalog, &self.table, partition.id, &values)?;
        }
        env.clear_row();
        Ok(())
    }

    pub(crate) fn table(&self) -> &std::sync::Arc<TableDef> {
        &self.table
    }

    /// Call once a row's sequence values are allocated, before its triggers.
    pub(crate) fn observe_sequences(
        &self,
        currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) {
        if let Some(triggers) = &self.triggers {
            triggers.observe_sequences(currval);
        }
    }

    pub(crate) fn before_statement(
        &self,
        txn: &mut Transaction,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError> {
        match &self.triggers {
            Some(triggers) => {
                triggers.statement(txn, &self.table, TriggerTiming::Before, event, changed)
            }
            None => Ok(()),
        }
    }

    pub(crate) fn after_statement(
        &self,
        txn: &mut Transaction,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError> {
        match &self.triggers {
            Some(triggers) => {
                triggers.statement(txn, &self.table, TriggerTiming::After, event, changed)
            }
            None => Ok(()),
        }
    }

    /// Run BEFORE INSERT row triggers over a prepared row and revalidate what
    /// they may have changed.
    pub(crate) fn before_insert(
        &self,
        txn: &mut Transaction,
        row: &mut Vec<Value>,
    ) -> Result<(), DbError> {
        if let Some(triggers) = &self.triggers {
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::Before,
                TriggerEvent::Insert,
                &[],
                None,
                Some(&mut *row),
            )?;
            self.target.virtuals.apply(&self.table, row)?;
            validate_not_null(&self.table, row)?;
        }
        Ok(())
    }

    /// Store a row that passed [`Self::before_insert`] and run AFTER INSERT
    /// row triggers.
    pub(crate) fn insert(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
        row: &[Value],
    ) -> Result<(), DbError> {
        insert_row_effects_parts(
            txn,
            env.storage,
            env.catalog,
            env.live_catalog,
            &self.table,
            row,
            env.read_committed,
            env.snapshot_seq,
            env.retry_flag,
            &mut self.constraints,
            None,
        )?;
        if let Some(triggers) = &self.triggers {
            let mut image = row.to_vec();
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::After,
                TriggerEvent::Insert,
                &[],
                None,
                Some(&mut image),
            )?;
        }
        Ok(())
    }

    /// Lock an already selected row under READ COMMITTED.
    pub(crate) fn lock_existing(
        &self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        values: &[Value],
    ) -> Result<(), DbError> {
        if !env.row_locks(self.table.id) {
            return Ok(());
        }
        acquire_dml_row_lock(
            txn,
            env.storage,
            partition,
            key,
            Some(values),
            env.snapshot_seq,
            env.retry_flag,
        )
    }

    /// The image to mutate for a selected row. A trigger of this statement may
    /// have rewritten or removed it since selection, and applying the selected
    /// image then would leave stale index entries. `None` means the row is gone.
    pub(crate) fn current_image(
        &self,
        txn: &Transaction,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        selected: Vec<Value>,
    ) -> Result<Option<Vec<Value>>, DbError> {
        if self.triggers.is_none() {
            return Ok(Some(selected));
        }
        txn.get(partition, key)?
            .map(|bytes| key_codec::decode_row(&bytes))
            .transpose()
    }

    /// Apply an update computed from `old`. `assigned` names the columns the
    /// statement assigned. Returns the stored image.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        old: &[Value],
        mut new: Vec<Value>,
        assigned: &[usize],
    ) -> Result<Vec<Value>, DbError> {
        if let Some(triggers) = &self.triggers {
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::Before,
                TriggerEvent::Update,
                assigned,
                Some(old),
                Some(&mut new),
            )?;
        }
        self.target.virtuals.apply(&self.table, &mut new)?;
        // A BEFORE trigger may rewrite any column, so a triggered table never
        // takes the in-place path.
        let in_place = self.triggers.is_none()
            && assigned
                .iter()
                .all(|column| !self.target.dependencies.contains(column))
            && !self
                .target
                .virtuals
                .0
                .iter()
                .any(|(column, _)| self.target.dependencies.contains(column));
        update_row_effects(
            txn,
            env,
            &self.table,
            partition,
            key,
            old,
            &new,
            in_place,
            &mut self.constraints,
            self.deferred.as_mut(),
        )?;
        if let Some(triggers) = &self.triggers {
            let mut image = new.clone();
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::After,
                TriggerEvent::Update,
                assigned,
                Some(old),
                Some(&mut image),
            )?;
        }
        Ok(new)
    }

    pub(crate) fn delete(
        &mut self,
        txn: &mut Transaction,
        partition: trixdb_core::PartitionId,
        key: Vec<u8>,
        old: &[Value],
    ) -> Result<(), DbError> {
        if let Some(triggers) = &self.triggers {
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::Before,
                TriggerEvent::Delete,
                &[],
                Some(old),
                None,
            )?;
        }
        delete_row_effects(
            txn,
            &self.table,
            partition,
            key,
            old,
            Some(&mut self.constraints),
        )?;
        if let Some(triggers) = &self.triggers {
            triggers.row(
                txn,
                &self.table,
                TriggerTiming::After,
                TriggerEvent::Delete,
                &[],
                Some(old),
                None,
            )?;
        }
        Ok(())
    }

    /// Referential checks of the rows applied so far, then the actions on the
    /// children of every parent key they removed.
    pub(crate) fn finish(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'a>,
    ) -> Result<(), DbError> {
        self.store_deferred(txn, env)?;
        self.constraints.verify_written(txn)?;
        let removed = self.constraints.take_removed();
        if removed.is_empty() {
            return Ok(());
        }
        apply_referential_actions(txn, env, std::sync::Arc::clone(&self.table), removed)
    }

    /// `ON DELETE SET NULL` over one child row, as an update of the key columns.
    fn set_null(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        old: &[Value],
        columns: &[usize],
    ) -> Result<(), DbError> {
        let mut new = old.to_vec();
        for slot in columns {
            let column = &self.table.columns[*slot];
            if !column.nullable {
                return Err(DbError::SetNullOnNotNull {
                    table: self.table.qualified_name(),
                    column: column.display_spelling().to_string(),
                });
            }
            new[*slot] = Value::Null;
        }
        self.update(txn, env, partition, key, old, new, columns)?;
        Ok(())
    }
}

/// Referential actions are ordinary writes of the child table: they take row
/// locks, recompute virtual columns, check constraints and fire the child's
/// triggers. The work list is explicit because a self-referencing chain is as
/// long as the data.
fn apply_referential_actions<'a>(
    txn: &mut Transaction,
    env: &WriteEnv<'a>,
    parent: std::sync::Arc<TableDef>,
    removed: crate::constraints::Removed,
) -> Result<(), DbError> {
    let mut pending = vec![(parent, removed)];
    while let Some((parent, removed)) = pending.pop() {
        for (child, key) in crate::constraints::referencing(env.catalog, &parent) {
            env.cancel.check()?;
            let refused = || {
                DbError::ForeignKeyChildExists(crate::constraints::fk_ref(&child, &parent, &key))
            };
            if !removed.replaced.is_empty()
                && !crate::constraints::orphaned_rows(
                    txn,
                    env.catalog,
                    &parent,
                    &child,
                    &key,
                    &removed.replaced,
                    &env.cancel,
                )?
                .is_empty()
            {
                return Err(refused());
            }
            if removed.deleted.is_empty() {
                continue;
            }
            let matches = crate::constraints::orphaned_rows(
                txn,
                env.catalog,
                &parent,
                &child,
                &key,
                &removed.deleted,
                &env.cancel,
            )?;
            if matches.is_empty() {
                continue;
            }
            let (event, changed): (TriggerEvent, &[usize]) = match key.on_delete {
                DeleteRule::NoAction => return Err(refused()),
                DeleteRule::Cascade => (TriggerEvent::Delete, &[]),
                DeleteRule::SetNull => (TriggerEvent::Update, &key.columns),
            };
            let mut writer = TableWriter::new(env, std::sync::Arc::clone(&child))?;
            writer.before_statement(txn, event, changed)?;
            for row in matches {
                env.cancel.check()?;
                writer.lock_existing(txn, env, row.partition, &row.key, &row.values)?;
                let selected = row.values.clone();
                let Some(old) = writer.current_image(txn, row.partition, &row.key, selected)?
                else {
                    continue;
                };
                // A trigger of this action may have re-pointed the row.
                if key
                    .columns
                    .iter()
                    .any(|slot| old[*slot] != row.values[*slot])
                {
                    continue;
                }
                match key.on_delete {
                    DeleteRule::SetNull => {
                        writer.set_null(txn, env, row.partition, &row.key, &old, &key.columns)?
                    }
                    _ => writer.delete(txn, row.partition, row.key, &old)?,
                }
            }
            writer.constraints.verify_written(txn)?;
            let next = writer.constraints.take_removed();
            writer.after_statement(txn, event, changed)?;
            if !next.is_empty() {
                pending.push((std::sync::Arc::clone(&child), next));
            }
        }
    }
    Ok(())
}

pub(crate) fn acquire_dml_row_lock(
    txn: &mut Transaction,
    storage: &Storage,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    expected_values: Option<&[Value]>,
    snapshot_seq: u64,
    retry_flag: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), DbError> {
    let key_owned = key.to_vec();
    txn.lock_key(
        (partition, key_owned.clone()),
        trixdb_storage::LockMode::Exclusive,
        trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(5)),
    )?;
    if storage.current_seq() <= snapshot_seq {
        return Ok(());
    }
    if !txn
        .context()
        .write_buf
        .get(&partition)
        .is_some_and(|p| p.contains_key(key_owned.as_slice()))
    {
        let (latest_seq, latest_bytes) = storage.committed_get(partition, key)?;
        // Without an expected image (an insert), the key conflicts only if it
        // differs from what this transaction's snapshot holds.
        let seen = match expected_values {
            Some(values) => Some(key_codec::encode_row(values)?),
            None => txn.snapshot_raw_get(partition, key)?,
        };
        if latest_seq > snapshot_seq && latest_bytes != seen {
            if let Some(flag) = retry_flag {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            return Err(DbError::SerializationConflict);
        }
    }
    Ok(())
}

/// One source row of an INSERT, not yet or already evaluated.
enum PendingRow {
    Exprs(Vec<ValuesCell>),
    Cells(Vec<InputCell>),
}

/// Evaluate one `VALUES` row, allocating the sequences it references.
fn values_row(
    txn: &Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    row: Vec<ValuesCell>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
) -> Result<Vec<InputCell>, DbError> {
    let exprs: Vec<BoundExpr> = row
        .iter()
        .filter_map(|cell| match cell {
            ValuesCell::Expr(expr) => Some(expr.clone()),
            ValuesCell::Default => None,
        })
        .collect();
    let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
        storage,
        catalog,
        &exprs,
        sequence_currval,
    )?;
    let empty = Row::new(Vec::new());
    let mut values = materialized.iter();
    row.iter()
        .map(|cell| match cell {
            ValuesCell::Default => Ok(InputCell::DefaultKeyword),
            ValuesCell::Expr(_) => {
                let expr = values.next().expect("one materialized per expr");
                let value = match subq_eval {
                    Some(eval) => eval.eval(txn, expr, &empty)?,
                    None => expr.eval(&empty)?,
                };
                Ok(InputCell::Supplied(value))
            }
        })
        .collect()
}

pub(crate) fn insert_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
    source: &dyn InsertPlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    let returned = env.collector(source.returning_requested())?;
    let target = source.lower_target(catalog, config)?;
    let program = InsertProgram::compile_target(catalog, config, &target, env.notes())?;
    let table = std::sync::Arc::clone(&program.table);
    let target_columns = &program.target_columns;
    let width = target_columns.len();
    let bound_inputs = source.lower_inputs(catalog, config, inputs, width)?;
    let (rows, value_captures): (Vec<PendingRow>, Vec<ScalarSubqueryCapture>) = match bound_inputs {
        BoundInsertInputs::Missing => {
            if width == 0 {
                (vec![PendingRow::Cells(Vec::new())], Vec::new())
            } else {
                return Err(DbError::Syntax("INSERT requires a source query".into()));
            }
        }
        BoundInsertInputs::Values { rows, captures } => {
            (rows.into_iter().map(PendingRow::Exprs).collect(), captures)
        }
        BoundInsertInputs::Query(query) => {
            let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
            let (schema, source_rows, deferred) = env.services.plan_query(DmlSourceQuery {
                txn,
                frozen: &frozen,
                catalog,
                config,
                binds,
                layout,
                cancel: env.cancel.clone(),
                storage: Some(storage.clone()),
                catalog_pin: Some(std::sync::Arc::new(catalog.with_security_of(catalog))),
                query: query.as_ref(),
            })?;
            if schema.len() != width {
                return Err(insert_arity_error(schema.len(), width));
            }
            let rows = match deferred {
                Some(deferred) => trixdb_executor::seqproj::evaluate_deferred_projection(
                    storage,
                    catalog,
                    &deferred,
                    source_rows,
                    sequence_currval,
                )?,
                None => source_rows,
            };
            (
                rows.into_iter()
                    .map(|row| {
                        PendingRow::Cells(row.values.into_iter().map(InputCell::Supplied).collect())
                    })
                    .collect(),
                Vec::new(),
            )
        }
    };
    // VALUES expressions evaluate in the row loop, so sequence references
    // allocate once per row, in row order, before that row's triggers (Q2.2).
    // INSERT SELECT rows arrive already evaluated by the deferred projection of
    // their source query.
    let value_frozen =
        (!value_captures.is_empty()).then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut value_subq_eval = match &value_frozen {
        None => None,
        Some(frozen) => Some(env.services.open_fresh(
            &value_captures,
            txn,
            DmlEvaluatorRequest {
                frozen,
                catalog,
                storage: Some(storage),
                config,
                binds,
                layout,
                cancel: &env.cancel,
                slots: env.slots,
            },
        )?),
    };

    let needs_rowid = program.needs_rowid;
    let first_rowid = if needs_rowid && !rows.is_empty() {
        Some(allocate_table_rowids(
            storage,
            table.id,
            u64::try_from(rows.len())
                .map_err(|_| DbError::Internal("insert row count overflow".into()))?,
        )?)
    } else {
        None
    };

    let upsert = source.lower_upsert(catalog, config, inputs, &table)?;
    let returning = match source.lower_returning(&table, config, inputs)? {
        Some(bound) => {
            env.describe_returning_bound(&bound.names, &bound.exprs);
            bound.exprs
        }
        None => Vec::new(),
    };
    let mut writer = TableWriter::new(env, std::sync::Arc::clone(&table))?;
    writer.before_statement(txn, TriggerEvent::Insert, &[])?;
    let mut affected = 0u64;
    // Duplicates `ON DUPLICATE KEY UPDATE` left as they were: found, not changed.
    let mut unchanged = 0u64;
    for (row_number, input) in rows.into_iter().enumerate() {
        // Cooperative cancellation + executor fairness in long batches (G):
        // the loop body is effectively synchronous - its awaits resolve
        // immediately - so without an explicit yield a large batch starves
        // the wire task racing a client break on the same connection.
        env.note_row(row_number);
        if row_number % 256 == 0 {
            env.cancel.check()?;
            if row_number != 0 {
                std::thread::yield_now();
            }
        }
        let rowid = match first_rowid {
            Some(first) => {
                let offset = i64::try_from(row_number)
                    .map_err(|_| DbError::Internal("rowid counter overflow".into()))?;
                Some(
                    first
                        .checked_add(offset)
                        .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))?,
                )
            }
            None => None,
        };
        let input = match input {
            PendingRow::Cells(cells) => cells,
            PendingRow::Exprs(row) => values_row(
                txn,
                storage,
                catalog,
                row,
                sequence_currval,
                &mut value_subq_eval,
            )?,
        };
        let mut row = program.prepare_row(storage, catalog, &input, rowid, sequence_currval)?;
        writer.observe_sequences(sequence_currval);
        writer.before_insert(txn, &mut row)?;
        if let Some(upsert) = &upsert {
            let partition =
                find_or_create_partition(txn, storage, catalog, live_catalog, &table, &row)?;
            let mut updated = None;
            let applied = crate::upsert::apply(
                upsert,
                txn,
                env,
                &mut writer,
                partition.id,
                &row,
                &mut affected,
                &mut updated,
            )?;
            if let (Some(out), Some(image)) = (returned, &updated) {
                return_row(out, &returning, image)?;
            }
            if let Some(changed) = applied {
                // INSERT IGNORE skipping a conflicting row is a warning.
                if changed == 0 {
                    if matches!(upsert, trixdb_frontend_support::dml::BoundUpsert::Ignore) {
                        sequence_currval.warnings = sequence_currval.warnings.saturating_add(1);
                    } else {
                        unchanged += 1;
                    }
                }
                affected += changed;
                continue;
            }
        }
        writer.insert(txn, env, &row)?;
        if let Some(out) = returned {
            return_row(out, &returning, &row)?;
        }
        affected += 1;
    }
    // Deferred checks and statement triggers are not row failures.
    env.clear_row();
    writer.finish(txn, env)?;
    writer.after_statement(txn, TriggerEvent::Insert, &[])?;
    Ok((
        table.id,
        DmlCounts {
            affected,
            matched: affected + unchanged,
            changed: affected,
        },
    ))
}

/// DML statement counts (G17.C): matched rows versus rows actually changed
/// after coercion, and the frontend-chosen affected count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DmlCounts {
    pub affected: u64,
    pub matched: u64,
    pub changed: u64,
}

/// Compiled immutable insert program (E9d): table resolution, target column
/// layout and per-column default expressions compile once per statement or
/// batch under the table's creation context. Per-row work re-evaluates
/// clocks, sequences and values at the row boundary — compile caching never
/// caches their RESULTS, only the immutable programs.
pub(crate) struct InsertProgram {
    pub(crate) table: std::sync::Arc<TableDef>,
    pub(crate) target_columns: Vec<usize>,
    defaults: Vec<Option<trixdb_ir::expr::BoundExpr>>,
    pub(crate) needs_rowid: bool,
    /// Columns whose default also replaces a supplied NULL.
    on_null: Vec<bool>,
    /// `GENERATED ALWAYS AS IDENTITY` columns, which take no supplied value.
    always: Vec<bool>,
    virtuals: VirtualColumns,
    /// The session time zone, for `WITH LOCAL TIME ZONE` columns.
    offset_minutes: i16,
    /// The `AUTO_INCREMENT` column and its sequence.
    auto: Option<(usize, std::sync::Arc<crate::catalog::SequenceDef>)>,
}

/// The virtual generated columns of a table, compiled once per statement.
struct VirtualColumns(std::sync::Arc<Vec<(usize, trixdb_ir::expr::BoundExpr)>>);

impl VirtualColumns {
    fn compile(
        catalog: &crate::catalog::CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
    ) -> Result<Self, DbError> {
        if catalog.table_extras(table.id).is_none() {
            return Ok(Self(Default::default()));
        }
        // (slot, expression text, the context it was stored in)
        let stored: Vec<(usize, &str, trixdb_catalog::CreationContext)> = table
            .columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| {
                let sql = catalog.column_generated_expr(table.id, &column.name)?;
                let creation = catalog
                    .table_extras(table.id)
                    .and_then(|extras| extras.columns.get(&column.name))
                    .and_then(|extras| extras.generated_creation.as_ref())
                    .unwrap_or(&table.creation);
                Some((index, sql, creation.clone()))
            })
            .collect();
        if stored.is_empty() {
            return Ok(Self(Default::default()));
        }
        let text = stored
            .iter()
            .map(|(index, sql, creation)| (index.to_string(), sql.to_string(), creation.clone()))
            .collect();
        let key = DefinitionKey::BoundGenerated {
            table: table.id,
            version: table.definition_version,
        };
        let bound = trixdb_catalog::bound_table_expressions(catalog, key, table, text, || {
            let scope = table.scope(None);
            stored
                .iter()
                .map(|(index, sql, creation)| {
                    let binding = crate::dialect::creation_binding(creation);
                    let key = DefinitionKey::Generated {
                        table: table.id,
                        version: table.definition_version,
                        column: *index,
                    };
                    let mut binder = Binder::new(
                        &[],
                        &binding,
                        trixdb_frontend_support::bind::BindLayout::empty(),
                    );
                    let bound = binding
                        .frontend()
                        .cached_expression(catalog, key, sql)
                        .and_then(|expr| binder.bind(&expr, &scope))
                        .map_err(|error| {
                            output.note_definition(
                                format_args!(
                                    "generated column {}.{}",
                                    table.qualified_name(),
                                    table.columns[*index].name
                                ),
                                sql,
                                binding.dialect(),
                                error,
                            )
                        })?;
                    Ok((*index, bound))
                })
                .collect::<Result<Vec<_>, DbError>>()
        })?;
        Ok(Self(bound))
    }

    fn contains(&self, column: usize) -> bool {
        self.0.iter().any(|(index, _)| *index == column)
    }

    /// Recompute every virtual column of `values` from its other columns.
    fn apply(&self, table: &TableDef, values: &mut Vec<Value>) -> Result<(), DbError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let row = Row::new(std::mem::take(values));
        let computed: Result<Vec<(usize, Value)>, DbError> = self
            .0
            .iter()
            .map(|(index, expr)| {
                let value = expr.eval(&row)?;
                Ok((*index, coerce_column(value, &table.columns[*index])?))
            })
            .collect();
        *values = row.values;
        for (index, value) in computed? {
            values[index] = value;
        }
        Ok(())
    }
}

/// Oracle refuses assignments to virtual and `ALWAYS` identity columns.
impl InsertProgram {
    pub(crate) fn compile_target(
        catalog: &crate::catalog::CatalogState,
        config: &dyn BindConfig,
        target: &BoundInsertTarget,
        output: &dyn DefinitionNotes,
    ) -> Result<Self, DbError> {
        let table = target.table.resolve(catalog)?;
        let mut program = compile_insert_program_for_columns(
            table,
            target.target_columns.clone(),
            catalog,
            config,
            output,
        )?;
        program.offset_minutes = config.time_zone_minutes();
        Ok(program)
    }

    /// Prepare one physical row from input cells using the compiled default
    /// programs: sequences allocate and expressions evaluate at this row's
    /// boundary, exactly as the uncached path did per row.
    pub(crate) fn prepare_row(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &[InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) -> Result<Vec<Value>, DbError> {
        let mut assign_buf = Vec::new();
        let mut row = Vec::new();
        self.prepare_row_into(
            storage,
            catalog,
            input,
            rowid,
            sequence_currval,
            &mut assign_buf,
            &mut row,
        )?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_row_into(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &[InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        assignments: &mut Vec<InputCell>,
        row: &mut Vec<Value>,
    ) -> Result<(), DbError> {
        let table = &self.table;
        if input.len() != self.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT input has {} values but target expects {}",
                input.len(),
                self.target_columns.len()
            )));
        }
        // Build the assignment map once: every non-hidden column is either
        // supplied or omitted. Defaults apply only to omitted columns and the
        // DEFAULT keyword — never to a supplied NULL (Q2.1).
        assignments.clear();
        assignments.resize(table.columns.len(), InputCell::Omitted);
        for (column_idx, cell) in self.target_columns.iter().zip(input) {
            assignments[*column_idx] = cell.clone();
        }
        row.clear();
        row.resize(table.columns.len(), Value::Null);
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden {
                continue;
            }
            let supplied = match &assignments[index] {
                InputCell::Supplied(value) => Some(value),
                InputCell::Omitted | InputCell::DefaultKeyword => None,
            };
            if supplied.is_some() && self.virtuals.contains(index) {
                return Err(DbError::Rule(trixdb_core::Rule::VirtualColumnWrite(
                    trixdb_core::WriteKind::Insert,
                )));
            }
            if supplied.is_some() && self.always[index] {
                return Err(DbError::Rule(trixdb_core::Rule::IdentityAlwaysWrite(
                    trixdb_core::WriteKind::Insert,
                )));
            }
            let auto = self.auto.as_ref().filter(|(at, _)| *at == index);
            let generates = |value: &Value| match auto {
                Some(_) => value.is_null() || value.as_i64_lossless() == Some(0),
                None => self.on_null[index] && value.is_null(),
            };
            match supplied.filter(|value| !generates(value)) {
                Some(value) => {
                    let value = localize(value.clone(), &column.data_type, self.offset_minutes)?;
                    row[index] = coerce_column(value, column)?;
                    if let Some((_, sequence)) = auto
                        && let Some(explicit) = row[index].as_i64_lossless()
                        && explicit > 0
                    {
                        crate::catalog::advance_sequence_past(storage, sequence, explicit)?;
                    }
                }
                None => {
                    if let Some(bound) = &self.defaults[index] {
                        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                            storage,
                            catalog,
                            std::slice::from_ref(bound),
                            sequence_currval,
                        )?;
                        let value = materialized
                            .first()
                            .expect("one in one out")
                            .eval(&Row::new(Vec::new()))?;
                        row[index] = coerce_column(value, column)?;
                        if auto.is_some() && sequence_currval.generated_id.is_none() {
                            sequence_currval.generated_id = row[index]
                                .as_i64_lossless()
                                .and_then(|id| u64::try_from(id).ok());
                        }
                    }
                }
            }
        }
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden && column.name == "_ROWID" {
                row[index] = Value::Int64(rowid.ok_or_else(|| {
                    DbError::Internal("missing preallocated hidden rowid".into())
                })?);
            }
        }
        self.virtuals.apply(table, row)?;
        validate_not_null(table, row)?;
        Ok(())
    }
}

pub(crate) fn validate_not_null(table: &TableDef, row: &[Value]) -> Result<(), DbError> {
    for (index, column) in table.columns.iter().enumerate() {
        if !column.nullable && row.get(index).is_none_or(Value::is_null) {
            return Err(DbError::NotNullViolation(NotNullColumn {
                description: format!("{}.{}", table.qualified_name(), column.name),
                column: Some(column.display_spelling().to_string()),
            }));
        }
    }
    Ok(())
}

/// Project one stored image into the `RETURNING` collector.
fn return_row(
    out: &std::cell::RefCell<Vec<Row>>,
    items: &[BoundExpr],
    image: &[Value],
) -> Result<(), DbError> {
    let row = Row::new(image.to_vec());
    let values = items
        .iter()
        .map(|expr| expr.eval(&row))
        .collect::<Result<Vec<_>, _>>()?;
    out.borrow_mut().push(Row::new(values));
    Ok(())
}

/// The candidate access of an `UPDATE` or `DELETE`. Subquery conjuncts cannot
/// select keys: they run only once rows are read.
fn compile_write_access(table: &TableDef, predicate: Option<&BoundExpr>) -> AccessTemplate {
    let predicate = predicate.and_then(strip_subquery_conjuncts);
    AccessTemplate::compile(table, predicate.as_ref(), false)
}

pub(crate) fn update_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
    source: &dyn UpdatePlanSource,
    slot: &dyn DmlWriteProgramSlot,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    let returned = env.collector(source.validate(config)?)?;
    let program = slot.resolve(env.engine_id, catalog, config, &mut |deferred| {
        let (plan, reusable) = source.lower(catalog, config, inputs, deferred)?;
        let table = plan.table.resolve(catalog)?;
        let target = CompiledTarget::compile(catalog, table, env.notes())?;
        let access = compile_write_access(&target.table, plan.exprs.predicate.as_ref());
        Ok((
            CompiledWriteProgram {
                target,
                captures: plan.captures,
                exprs: plan.exprs,
                access,
            },
            reusable,
        ))
    })?;
    let exprs = program.instantiate(binds, config, env.slots)?;
    let WriteExprs {
        assignments,
        predicate,
        order_keys,
        returning,
        returning_names,
        ..
    } = &*exprs;
    let has_subqueries = program.has_subqueries();
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&program.target().table);
    if let Some(names) = returning_names {
        env.describe_returning_bound(names, returning);
    }
    let mut writer = TableWriter::compiled(env, program.target().clone())?;
    writer.defer_uniqueness(config.semantics().deferred_uniqueness);

    let changed: Vec<usize> = assignments.iter().map(|(index, _)| *index).collect();

    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(predicate.as_ref(), binds, config, env.slots)?;
    let partitions = partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = has_subqueries.then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => Some(env.services.open_cached(
            program.as_ref(),
            txn,
            DmlEvaluatorRequest {
                frozen,
                catalog,
                storage: Some(storage),
                config,
                binds,
                layout,
                cancel: &env.cancel,
                slots: env.slots,
            },
        )?),
    };
    // Candidate selection from the statement-start frozen overlay. Each
    // identity is selected once; the predicate is evaluated once per scanned
    // row, never again while applying the already selected candidate.
    let mut candidates = Vec::new();
    let mut seen_identities = std::collections::HashSet::new();
    {
        let own_view;
        let view: &FrozenReadView = match &frozen {
            Some(frozen) => frozen,
            None => {
                own_view = FrozenReadView::capture(txn);
                &own_view
            }
        };
        let scanned = scan_table_rows(
            view,
            &table,
            &partitions,
            &access.path,
            None,
            None,
            &env.cancel,
        )?;
        for located in scanned {
            if !seen_identities.insert((located.partition, located.key.clone())) {
                continue;
            }
            if let Some(predicate) = predicate {
                let original = Row::new(located.values.clone());
                let passed = match &mut subq_eval {
                    Some(eval) => eval.eval(txn, predicate, &original)?,
                    None => predicate.eval(&original)?,
                };
                if passed.truthy() != Some(true) {
                    continue;
                }
            }
            candidates.push(located);
        }
    }
    let rows = if order_keys.is_empty() && row_limit.is_none() {
        candidates
    } else {
        order_and_limit(
            candidates,
            |located| Row::new(located.values.clone()),
            |expr, row| match &mut subq_eval {
                Some(eval) => eval.eval(txn, expr, row),
                None => expr.eval(row),
            },
            None,
            order_keys,
            row_limit,
        )?
    };
    writer.before_statement(txn, TriggerEvent::Update, &changed)?;
    let mut matched = 0u64;
    let mut changed_rows = 0u64;
    for (visited, located) in rows.into_iter().enumerate() {
        env.note_row(visited);
        // Same cooperative contract as the insert loop (G): long updates
        // must observe client breaks and must not starve the wire task.
        if visited.is_multiple_of(256) {
            env.cancel.check()?;
            if visited != 0 {
                std::thread::yield_now();
            }
        }
        writer.lock_existing(txn, env, located.partition, &located.key, &located.values)?;
        let Some(old_values) =
            writer.current_image(txn, located.partition, &located.key, located.values)?
        else {
            continue;
        };
        let original = Row::new(old_values.clone());
        let mut new_values = old_values.clone();
        let mut eval_row = original.clone();
        let exprs: Vec<trixdb_ir::expr::BoundExpr> =
            assignments.iter().map(|(_, expr)| expr.clone()).collect();
        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
            storage,
            catalog,
            &exprs,
            sequence_currval,
        )?;
        for ((column_idx, _), expr) in assignments.iter().zip(&materialized) {
            // Oracle evaluates all assignments against the old row (parallel
            // semantics); MySQL single-table UPDATE is left-to-right.
            let source = if config.semantics().sequential_assignment {
                &eval_row
            } else {
                &original
            };
            let value = match &mut subq_eval {
                Some(eval) => eval.eval(txn, expr, source)?,
                None => expr.eval(source)?,
            };
            let data_type = &table.columns[*column_idx].data_type;
            let value = localize(value, data_type, config.time_zone_minutes())?;
            let coerced = coerce_column(value, &table.columns[*column_idx])?;
            new_values[*column_idx] = coerced.clone();
            if config.semantics().sequential_assignment {
                eval_row.values[*column_idx] = coerced;
            }
        }
        writer.observe_sequences(sequence_currval);
        let stored = writer.update(
            txn,
            env,
            located.partition,
            &located.key,
            &old_values,
            new_values,
            &changed,
        )?;
        if let Some(out) = returned {
            return_row(out, returning, &stored)?;
        }
        matched += 1;
        if stored != old_values {
            changed_rows += 1;
        }
    }
    env.clear_row();
    writer.finish(txn, env)?;
    writer.after_statement(txn, TriggerEvent::Update, &changed)?;
    // MySQL reports rows actually changed, Oracle rows matched.
    let affected = if config.semantics().counts_changed_rows {
        changed_rows
    } else {
        matched
    };
    Ok((
        table.id,
        DmlCounts {
            affected,
            matched,
            changed: changed_rows,
        },
    ))
}

pub(crate) fn delete_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
    source: &dyn DeletePlanSource,
    slot: &dyn DmlWriteProgramSlot,
) -> Result<(u32, DmlCounts), DbError> {
    let catalog = env.catalog;
    let cancel = &env.cancel;
    let binds = inputs.values;
    let layout = inputs.layout;
    let returned = env.collector(source.validate(config)?)?;
    let program = slot.resolve(env.engine_id, catalog, config, &mut |deferred| {
        let (plan, reusable) = source.lower(catalog, config, inputs, deferred)?;
        let table = plan.table.resolve(catalog)?;
        let target = CompiledTarget::compile(catalog, table, env.notes())?;
        let access = compile_write_access(&target.table, plan.exprs.predicate.as_ref());
        Ok((
            CompiledWriteProgram {
                target,
                captures: plan.captures,
                exprs: plan.exprs,
                access,
            },
            reusable,
        ))
    })?;
    let exprs = program.instantiate(binds, config, env.slots)?;
    let WriteExprs {
        predicate,
        order_keys,
        returning,
        returning_names,
        ..
    } = &*exprs;
    let has_subqueries = program.has_subqueries();
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&program.target().table);
    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(predicate.as_ref(), binds, config, env.slots)?;
    let partitions = partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = has_subqueries.then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => Some(env.services.open_cached(
            program.as_ref(),
            txn,
            DmlEvaluatorRequest {
                frozen,
                catalog,
                storage: Some(env.storage),
                config,
                binds,
                layout,
                cancel,
                slots: env.slots,
            },
        )?),
    };
    // Candidate selection from the statement-start frozen overlay, once per
    // identity and once per predicate evaluation; applying never re-evaluates
    // a volatile predicate.
    let mut candidates = Vec::new();
    let mut seen_identities = std::collections::HashSet::new();
    {
        let own_view;
        let view: &FrozenReadView = match &frozen {
            Some(frozen) => frozen,
            None => {
                own_view = FrozenReadView::capture(txn);
                &own_view
            }
        };
        let scanned = scan_table_rows(view, &table, &partitions, &access.path, None, None, cancel)?;
        for located in scanned {
            if !seen_identities.insert((located.partition, located.key.clone())) {
                continue;
            }
            if let Some(predicate) = predicate {
                let row = Row::new(located.values.clone());
                let passed = match &mut subq_eval {
                    Some(eval) => eval.eval(txn, predicate, &row)?,
                    None => predicate.eval(&row)?,
                };
                if passed.truthy() != Some(true) {
                    continue;
                }
            }
            candidates.push(located);
        }
    }
    let rows = if order_keys.is_empty() && row_limit.is_none() {
        candidates
    } else {
        order_and_limit(
            candidates,
            |located| Row::new(located.values.clone()),
            |expr, row| match &mut subq_eval {
                Some(eval) => eval.eval(txn, expr, row),
                None => expr.eval(row),
            },
            None,
            order_keys,
            row_limit,
        )?
    };
    if let Some(names) = returning_names {
        env.describe_returning_bound(names, returning);
    }
    let mut writer = TableWriter::compiled(env, program.target().clone())?;
    writer.before_statement(txn, TriggerEvent::Delete, &[])?;
    let mut affected = 0u64;
    for (visited, located) in rows.into_iter().enumerate() {
        env.note_row(visited);
        // Cancellation polling at the write cadence; this function is
        // synchronous so executor fairness comes from the driving scan -
        // the loop itself can still abort promptly on a break.
        if visited.is_multiple_of(256) {
            cancel.check()?;
        }
        writer.lock_existing(txn, env, located.partition, &located.key, &located.values)?;
        let Some(old_values) =
            writer.current_image(txn, located.partition, &located.key, located.values)?
        else {
            continue;
        };
        writer.delete(txn, located.partition, located.key, &old_values)?;
        if let Some(out) = returned {
            return_row(out, returning, &old_values)?;
        }
        affected += 1;
    }
    env.clear_row();
    writer.finish(txn, env)?;
    writer.after_statement(txn, TriggerEvent::Delete, &[])?;
    Ok((
        writer.table().id,
        DmlCounts {
            affected,
            matched: affected,
            changed: affected,
        },
    ))
}

/// The row count of a bound `LIMIT`.
fn evaluate_limit(limit: Option<&BoundExpr>) -> Result<Option<u64>, DbError> {
    let Some(expr) = limit else {
        return Ok(None);
    };
    match expr.eval(&Row::new(Vec::new()))? {
        Value::Int64(n) if n >= 0 => Ok(Some(n as u64)),
        _ => Err(DbError::Syntax(
            "LIMIT must be a non-negative integer".into(),
        )),
    }
}

/// Keep the rows that pass `predicate`, ordered by `order` (MySQL sorts NULL
/// lowest), and at most `limit` of them.
fn order_and_limit<T>(
    rows: Vec<T>,
    row_of: impl Fn(&T) -> Row,
    mut eval: impl FnMut(&trixdb_ir::expr::BoundExpr, &Row) -> Result<Value, DbError>,
    predicate: Option<&trixdb_ir::expr::BoundExpr>,
    order: &[(trixdb_ir::expr::BoundExpr, bool)],
    limit: Option<u64>,
) -> Result<Vec<T>, DbError> {
    let mut keyed = Vec::new();
    for item in rows {
        let row = row_of(&item);
        if let Some(predicate) = predicate
            && eval(predicate, &row)?.truthy() != Some(true)
        {
            continue;
        }
        let keys = order
            .iter()
            .map(|(expr, _)| eval(expr, &row))
            .collect::<Result<Vec<_>, _>>()?;
        keyed.push((keys, item));
    }
    let domains: Vec<_> = order
        .iter()
        .map(|(expr, _)| trixdb_executor::operators::sort_domain(&expr.data_type()))
        .collect();
    keyed.sort_by(|a, b| {
        for (at, (_, descending)) in order.iter().enumerate() {
            let ordering = trixdb_executor::operators::compare_keys_for_sort(
                domains[at].as_ref(),
                &a.0[at],
                &b.0[at],
                *descending,
                !*descending,
            );
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
        }
        std::cmp::Ordering::Equal
    });
    if let Some(limit) = limit {
        keyed.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    Ok(keyed.into_iter().map(|(_, item)| item).collect())
}

pub(crate) fn contains_subquery_marker<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    match expr.into().node() {
        ExprKind::ScalarSubquery { .. } | ExprKind::ScalarSubqueryEval { .. } => true,
        ExprKind::Literal(_)
        | ExprKind::BindSlot { .. }
        | ExprKind::RuntimeSlot { .. }
        | ExprKind::Outer { .. }
        | ExprKind::Column { .. }
        | ExprKind::SequenceRef { .. } => false,
        ExprKind::AggregateRef(_) => false,
        ExprKind::Unary { expr, .. }
        | ExprKind::IsNull { expr, .. }
        | ExprKind::IsBool { expr, .. }
        | ExprKind::Cast { expr, .. } => contains_subquery_marker(expr),
        ExprKind::Binary { left, right, .. } => {
            contains_subquery_marker(left) || contains_subquery_marker(right)
        }
        ExprKind::Between {
            expr, low, high, ..
        } => {
            contains_subquery_marker(expr)
                || contains_subquery_marker(low)
                || contains_subquery_marker(high)
        }
        ExprKind::InList { expr, list, .. } => {
            contains_subquery_marker(expr) || list.iter().any(contains_subquery_marker)
        }
        ExprKind::InSubquery { .. } => true,
        ExprKind::Like { expr, pattern, .. } => {
            contains_subquery_marker(expr) || contains_subquery_marker(pattern)
        }
        ExprKind::Scalar { args, .. } => args.iter().any(contains_subquery_marker),
        ExprKind::Case {
            operand,
            conditions,
            else_result,
        } => {
            operand.is_some_and(contains_subquery_marker)
                || conditions
                    .iter()
                    .any(|(c, r)| contains_subquery_marker(c) || contains_subquery_marker(r))
                || else_result.is_some_and(contains_subquery_marker)
        }
        ExprKind::Aggregate(spec) => spec.inputs().any(contains_subquery_marker),
    }
}

/// The part of a predicate that can steer an access path before subqueries
/// have run.
pub(crate) fn strip_subquery_conjuncts<'a>(expr: impl Into<ExprRef<'a>>) -> Option<BoundExpr> {
    let expr = expr.into();
    match expr.node() {
        ExprKind::Binary {
            left,
            op: trixdb_ir::BinaryOp::And,
            right,
        } => match (
            strip_subquery_conjuncts(left),
            strip_subquery_conjuncts(right),
        ) {
            (Some(l), Some(r)) => Some(BoundExpr::binary(l, trixdb_ir::BinaryOp::And, r)),
            (Some(l), None) => Some(l),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        },
        _ if contains_subquery_marker(expr) => None,
        _ => Some(expr.to_expr()),
    }
}

fn compile_insert_program_for_columns(
    table: std::sync::Arc<TableDef>,
    target_columns: Vec<usize>,
    catalog: &crate::catalog::CatalogState,
    config: &dyn BindConfig,
    output: &dyn DefinitionNotes,
) -> Result<InsertProgram, DbError> {
    let mut defaults = Vec::with_capacity(table.columns.len());
    // One instant for every default of this program.
    let clock = trixdb_core::datetime::now_micros();
    for (index, column) in table.columns.iter().enumerate() {
        if let Some(default_sql) = &column.default_sql {
            let creation = column.default_creation.as_ref().unwrap_or(&table.creation);
            let mut creation_config = config.caller_binding(creation);
            // An identity default is the engine's own `NEXTVAL` reference.
            if catalog.column_identity(table.id, &column.name).is_some() {
                creation_config = creation_config.with_dialect(trixdb_core::Dialect::Oracle);
            }
            let bound = crate::expr::bound_default(
                catalog,
                &table,
                index,
                default_sql,
                creation_config.as_ref(),
            )
            .and_then(|template| {
                crate::expr::instantiate_default(
                    &template,
                    creation_config.as_ref(),
                    clock,
                    &|| creation_config.capture_runtime_frame(),
                )
            })
            .and_then(|bound| {
                trixdb_executor::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)
            })
            .map_err(|error| {
                output.note_definition(
                    format_args!("default of {}.{}", table.qualified_name(), column.name),
                    default_sql,
                    creation_config.dialect(),
                    error,
                )
            })?
            .into_iter()
            .next()
            .expect("one in one out");
            defaults.push(Some(bound));
        } else {
            defaults.push(None);
        }
    }
    let needs_rowid = table
        .columns
        .iter()
        .any(|column| column.hidden && column.name == "_ROWID");
    let identity = |column: &ColumnDef| {
        catalog
            .column_identity(table.id, &column.name)
            .map(|identity| identity.generation)
    };
    let on_null = table
        .columns
        .iter()
        .map(|column| {
            catalog.column_default_on_null(table.id, &column.name)
                || identity(column) == Some(IdentityGeneration::ByDefaultOnNull)
        })
        .collect();
    let always = table
        .columns
        .iter()
        .map(|column| identity(column) == Some(IdentityGeneration::Always))
        .collect();
    let virtuals = VirtualColumns::compile(catalog, &table, output)?;
    let auto = table
        .columns
        .iter()
        .enumerate()
        .find_map(|(index, column)| {
            let identity = catalog
                .column_identity(table.id, &column.name)
                .filter(|identity| identity.generation == IdentityGeneration::AutoIncrement)?;
            let sequence = catalog.sequence(&identity.sequence_schema, &identity.sequence_name)?;
            Some((index, sequence))
        });
    Ok(InsertProgram {
        auto,
        offset_minutes: 0,
        table,
        target_columns,
        defaults,
        needs_rowid,
        on_null,
        always,
        virtuals,
    })
}

/// Columns, rows and qualifier of a materialized `MERGE` source.
type MergeSource = (Vec<ColumnMeta>, Vec<Row>, Option<String>);

#[allow(clippy::too_many_arguments)]
fn materialize_merge_source(
    source: &BoundMergeSource,
    txn: &Transaction,
    storage: &Storage,
    frozen: &std::sync::Arc<FrozenReadView>,
    catalog: &crate::catalog::CatalogState,
    config: &dyn BindConfig,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    cancel: &trixdb_core::cancel::Cancel,
    services: &dyn DmlSubqueryHost,
) -> Result<MergeSource, DbError> {
    let (schema, rows, deferred) = services.plan_query(DmlSourceQuery {
        txn,
        frozen,
        catalog,
        config,
        binds: inputs.values,
        layout: inputs.layout,
        cancel: cancel.clone(),
        storage: None,
        catalog_pin: None,
        query: &source.query,
    })?;
    let rows = match deferred {
        Some(deferred) => trixdb_executor::seqproj::evaluate_deferred_projection(
            storage,
            catalog,
            &deferred,
            rows,
            sequence_currval,
        )?,
        None => rows,
    };
    Ok((schema, rows, source.qualifier.clone()))
}

pub(crate) fn merge_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
    source: &dyn MergePlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let returned = env.collector(source.validate()?)?;
    let bound_table = source.lower_target(env.catalog, config)?;
    let table_arc = bound_table.resolve(env.catalog)?;
    let table = table_arc.as_ref().clone();
    let mut writer = TableWriter::new(env, table_arc.clone())?;
    let target_scope = table.scope(Some(bound_table.qualifier.clone()));
    let returning = match source.lower_returning(&table, &target_scope, config, inputs)? {
        Some(bound) => {
            env.describe_returning_bound(&bound.names, &bound.exprs);
            bound.exprs
        }
        None => Vec::new(),
    };
    writer.defer_uniqueness(config.semantics().deferred_uniqueness);

    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let bound_source = source.lower_source(config)?;
    let (source_schema, source_rows, source_qualifier) = materialize_merge_source(
        &bound_source,
        txn,
        env.storage,
        &frozen,
        env.catalog,
        config,
        inputs,
        sequence_currval,
        &env.cancel,
        env.services,
    )?;
    let source_scope = Scope {
        columns: source_schema
            .iter()
            .map(|c| {
                ScopeColumn::new(
                    c.name.clone(),
                    source_qualifier.clone(),
                    c.data_type.clone(),
                    false,
                )
            })
            .collect(),
    };
    let target_width = target_scope.columns.len();
    let body = source.lower_body(
        env.catalog,
        &table,
        &target_scope,
        &source_scope,
        config,
        inputs,
    )?;
    let trixdb_frontend_support::dml::BoundMergeBody {
        on_cond,
        clauses: lowered_clauses,
        captures,
    } = body;
    enum BoundMergeClause {
        MatchedUpdate {
            clause_pred: Option<BoundExpr>,
            update_pred: Option<BoundExpr>,
            delete_pred: Option<BoundExpr>,
            assignments: Vec<(usize, BoundExpr)>,
        },
        MatchedDelete {
            clause_pred: Option<BoundExpr>,
        },
        NotMatchedInsert {
            clause_pred: Option<BoundExpr>,
            insert_pred: Option<BoundExpr>,
            program: InsertProgram,
            values_rows: Vec<Vec<ValuesCell>>,
        },
    }
    let mut clauses = Vec::with_capacity(lowered_clauses.len());
    for clause in lowered_clauses {
        match clause {
            LoweredMergeClause::MatchedUpdate {
                clause_pred,
                update_pred,
                delete_pred,
                assignments,
            } => clauses.push(BoundMergeClause::MatchedUpdate {
                clause_pred,
                update_pred,
                delete_pred,
                assignments,
            }),
            LoweredMergeClause::MatchedDelete { clause_pred } => {
                clauses.push(BoundMergeClause::MatchedDelete { clause_pred });
            }
            LoweredMergeClause::NotMatchedInsert {
                clause_pred,
                insert_pred,
                target,
                values_rows,
            } => {
                let program =
                    InsertProgram::compile_target(env.catalog, config, &target, env.notes())?;
                clauses.push(BoundMergeClause::NotMatchedInsert {
                    clause_pred,
                    insert_pred,
                    program,
                    values_rows,
                });
            }
        }
    }
    let mut subq_eval = if captures.is_empty() {
        None
    } else {
        Some(env.services.open_fresh(
            &captures,
            txn,
            DmlEvaluatorRequest {
                frozen: &frozen,
                catalog: env.catalog,
                storage: Some(env.storage),
                config,
                binds: inputs.values,
                layout: inputs.layout,
                cancel: &env.cancel,
                slots: env.slots,
            },
        )?)
    };

    // Snapshot target rows at statement start.
    let partitions = partitions_for_scan(txn, env.catalog, &table, &[], None)?;
    let target_rows = scan_table_rows(
        &frozen,
        &table,
        &partitions,
        &AccessPath::Full,
        None,
        None,
        &env.cancel,
    )?;

    // Join target_rows and source_rows via ON condition.
    let mut target_matches: Vec<Vec<usize>> = vec![Vec::new(); target_rows.len()];
    let mut source_matched = vec![false; source_rows.len()];
    for (t_idx, t_loc) in target_rows.iter().enumerate() {
        for (s_idx, s_row) in source_rows.iter().enumerate() {
            if (t_idx * source_rows.len() + s_idx).is_multiple_of(256) {
                env.cancel.check()?;
            }
            let mut combined = Vec::with_capacity(target_width + s_row.values.len());
            combined.extend_from_slice(&t_loc.values);
            combined.extend_from_slice(&s_row.values);
            let combined_row = Row::new(combined);
            let matched = match &mut subq_eval {
                Some(eval) => eval.eval(txn, &on_cond, &combined_row)?,
                None => on_cond.eval(&combined_row)?,
            };
            if matched.truthy() == Some(true) {
                target_matches[t_idx].push(s_idx);
                source_matched[s_idx] = true;
            }
        }
    }

    let mut affected = 0u64;
    // Matched rows an `UPDATE` wrote with the values they already had.
    let mut unchanged = 0u64;
    let mut events = Vec::new();
    let mut assigned_columns = Vec::new();
    for clause in &clauses {
        match clause {
            BoundMergeClause::MatchedUpdate {
                assignments,
                delete_pred,
                ..
            } => {
                events.push(TriggerEvent::Update);
                if delete_pred.is_some() {
                    events.push(TriggerEvent::Delete);
                }
                assigned_columns.extend(assignments.iter().map(|(column, _)| *column));
            }
            BoundMergeClause::MatchedDelete { .. } => events.push(TriggerEvent::Delete),
            BoundMergeClause::NotMatchedInsert { .. } => events.push(TriggerEvent::Insert),
        }
    }
    let events: Vec<TriggerEvent> = [
        TriggerEvent::Insert,
        TriggerEvent::Update,
        TriggerEvent::Delete,
    ]
    .into_iter()
    .filter(|event| events.contains(event))
    .collect();
    for event in &events {
        writer.before_statement(txn, *event, &assigned_columns)?;
    }

    // Execute WHEN MATCHED clauses.
    let unstable = || DbError::Rule(trixdb_core::Rule::MergeUnstableRows);
    for (t_idx, matched_sources) in target_matches.iter().enumerate() {
        // A target row may be changed by one source row only.
        let mut changed = false;
        for &s_idx in matched_sources {
            env.cancel.check()?;
            let t_loc = &target_rows[t_idx];
            let s_row = &source_rows[s_idx];
            let Some(old_values) =
                writer.current_image(txn, t_loc.partition, &t_loc.key, t_loc.values.clone())?
            else {
                continue;
            };
            let mut combined = Vec::with_capacity(target_width + s_row.values.len());
            combined.extend_from_slice(&old_values);
            combined.extend_from_slice(&s_row.values);
            let combined_row = Row::new(combined);

            for clause in &clauses {
                match clause {
                    BoundMergeClause::MatchedUpdate {
                        clause_pred,
                        update_pred,
                        delete_pred,
                        assignments,
                    } => {
                        if let Some(p) = clause_pred {
                            let v = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, p, &combined_row)?,
                                None => p.eval(&combined_row)?,
                            };
                            if v.truthy() != Some(true) {
                                continue;
                            }
                        }
                        if let Some(p) = update_pred {
                            let v = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, p, &combined_row)?,
                                None => p.eval(&combined_row)?,
                            };
                            if v.truthy() != Some(true) {
                                continue;
                            }
                        }
                        if std::mem::replace(&mut changed, true) {
                            return Err(unstable());
                        }
                        writer.lock_existing(
                            txn,
                            env,
                            t_loc.partition,
                            &t_loc.key,
                            &t_loc.values,
                        )?;
                        let mut new_values = old_values.clone();
                        let exprs: Vec<BoundExpr> =
                            assignments.iter().map(|(_, e)| e.clone()).collect();
                        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                            env.storage,
                            env.catalog,
                            &exprs,
                            sequence_currval,
                        )?;
                        for ((col_idx, _), expr) in assignments.iter().zip(&materialized) {
                            let val = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, expr, &combined_row)?,
                                None => expr.eval(&combined_row)?,
                            };
                            let val = localize(
                                val,
                                &table.columns[*col_idx].data_type,
                                config.time_zone_minutes(),
                            )?;
                            new_values[*col_idx] = coerce_column(val, &table.columns[*col_idx])?;
                        }

                        writer.target.virtuals.apply(&table, &mut new_values)?;

                        // Check Oracle's UPDATE ... DELETE WHERE <pred> against updated target values.
                        let should_delete = if let Some(dp) = delete_pred {
                            let mut post_combined =
                                Vec::with_capacity(target_width + s_row.values.len());
                            post_combined.extend_from_slice(&new_values);
                            post_combined.extend_from_slice(&s_row.values);
                            let post_row = Row::new(post_combined);
                            let v = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, dp, &post_row)?,
                                None => dp.eval(&post_row)?,
                            };
                            v.truthy() == Some(true)
                        } else {
                            false
                        };

                        writer.observe_sequences(sequence_currval);
                        if should_delete {
                            writer.delete(txn, t_loc.partition, t_loc.key.clone(), &old_values)?;
                            if let Some(out) = returned {
                                return_row(out, &returning, &old_values)?;
                            }
                        } else {
                            let assigned: Vec<usize> =
                                assignments.iter().map(|(column, _)| *column).collect();
                            let stored = writer.update(
                                txn,
                                env,
                                t_loc.partition,
                                &t_loc.key,
                                &old_values,
                                new_values,
                                &assigned,
                            )?;
                            if let Some(out) = returned {
                                return_row(out, &returning, &stored)?;
                            }
                            if stored == old_values {
                                unchanged += 1;
                            }
                        }
                        affected += 1;
                        break;
                    }
                    BoundMergeClause::MatchedDelete { clause_pred } => {
                        if let Some(p) = clause_pred {
                            let v = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, p, &combined_row)?,
                                None => p.eval(&combined_row)?,
                            };
                            if v.truthy() != Some(true) {
                                continue;
                            }
                        }
                        if std::mem::replace(&mut changed, true) {
                            return Err(unstable());
                        }
                        writer.lock_existing(
                            txn,
                            env,
                            t_loc.partition,
                            &t_loc.key,
                            &t_loc.values,
                        )?;
                        writer.delete(txn, t_loc.partition, t_loc.key.clone(), &old_values)?;
                        if let Some(out) = returned {
                            return_row(out, &returning, &old_values)?;
                        }
                        affected += 1;
                        break;
                    }
                    BoundMergeClause::NotMatchedInsert { .. } => {}
                }
            }
        }
    }

    // Execute WHEN NOT MATCHED clauses.
    let null_target = vec![Value::Null; target_width];
    for (s_idx, s_row) in source_rows.iter().enumerate() {
        if source_matched[s_idx] {
            continue;
        }
        if s_idx.is_multiple_of(256) {
            env.cancel.check()?;
        }
        let mut combined = Vec::with_capacity(target_width + s_row.values.len());
        combined.extend_from_slice(&null_target);
        combined.extend_from_slice(&s_row.values);
        let combined_row = Row::new(combined);

        for clause in &clauses {
            let BoundMergeClause::NotMatchedInsert {
                clause_pred,
                insert_pred,
                program,
                values_rows,
            } = clause
            else {
                continue;
            };
            if let Some(p) = clause_pred {
                let v = match &mut subq_eval {
                    Some(eval) => eval.eval(txn, p, &combined_row)?,
                    None => p.eval(&combined_row)?,
                };
                if v.truthy() != Some(true) {
                    continue;
                }
            }
            if let Some(p) = insert_pred {
                let v = match &mut subq_eval {
                    Some(eval) => eval.eval(txn, p, &combined_row)?,
                    None => p.eval(&combined_row)?,
                };
                if v.truthy() != Some(true) {
                    continue;
                }
            }
            for vrow in values_rows {
                let exprs: Vec<BoundExpr> = vrow
                    .iter()
                    .filter_map(|cell| match cell {
                        ValuesCell::Expr(e) => Some(e.clone()),
                        ValuesCell::Default => None,
                    })
                    .collect();
                let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                    env.storage,
                    env.catalog,
                    &exprs,
                    sequence_currval,
                )?;
                let mut expr_iter = materialized.iter();
                let mut input = Vec::with_capacity(vrow.len());
                for cell in vrow {
                    match cell {
                        ValuesCell::Default => input.push(InputCell::DefaultKeyword),
                        ValuesCell::Expr(_) => {
                            let e = expr_iter.next().expect("one materialized per expr");
                            let val = match &mut subq_eval {
                                Some(eval) => eval.eval(txn, e, &combined_row)?,
                                None => e.eval(&combined_row)?,
                            };
                            input.push(InputCell::Supplied(val));
                        }
                    }
                }
                let rowid = if program.needs_rowid {
                    Some(allocate_table_rowids(env.storage, table.id, 1)?)
                } else {
                    None
                };
                let mut new_row = program.prepare_row(
                    env.storage,
                    env.catalog,
                    &input,
                    rowid,
                    sequence_currval,
                )?;
                writer.observe_sequences(sequence_currval);
                writer.before_insert(txn, &mut new_row)?;
                writer.insert(txn, env, &new_row)?;
                if let Some(out) = returned {
                    return_row(out, &returning, &new_row)?;
                }
                affected += 1;
            }
            break;
        }
    }

    writer.finish(txn, env)?;
    for event in &events {
        writer.after_statement(txn, *event, &assigned_columns)?;
    }
    Ok((
        table.id,
        DmlCounts {
            affected,
            matched: affected,
            changed: affected - unchanged,
        },
    ))
}

/// Rows written per table id, and in total, by a multitable insert.
type MultiInsertOutcome = (Vec<(u32, u64)>, u64);

struct CompiledMultiInto {
    program: InsertProgram,
    values: Option<Vec<ValuesCell>>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_execute_insert_all(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    binds: &[Value],
    layout: &trixdb_frontend_support::bind::BindLayout,
    source: Option<&dyn InsertAllPlanSource>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<Option<MultiInsertOutcome>, DbError> {
    let Some(source) = source else {
        return Ok(None);
    };
    let effective_layout = source.effective_layout(layout);
    if binds.len() < effective_layout.arity {
        return Err(DbError::TypeMismatch(format!(
            "missing bind parameter: expected {}, got {}",
            effective_layout.arity,
            binds.len()
        )));
    }

    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let source_query = source.source_query();
    let (schema, source_rows, deferred) = env.services.plan_query(DmlSourceQuery {
        txn,
        frozen: &frozen,
        catalog: env.catalog,
        config,
        binds,
        layout: effective_layout,
        cancel: env.cancel.clone(),
        storage: None,
        catalog_pin: None,
        query: source_query,
    })?;
    let source_rows = match deferred {
        Some(deferred) => trixdb_executor::seqproj::evaluate_deferred_projection(
            env.storage,
            env.catalog,
            &deferred,
            source_rows,
            sequence_currval,
        )?,
        None => source_rows,
    };

    let source_scope = Scope {
        columns: schema
            .iter()
            .map(|c| ScopeColumn::new(c.name.clone(), None, c.data_type.clone(), false))
            .collect(),
    };
    let lowered = source.lower_plan(env.catalog, config, binds, effective_layout, &source_scope)?;
    let trixdb_frontend_support::dml::BoundInsertAllLowered {
        plan: bound_plan,
        captures,
    } = lowered;

    enum CompiledPlan {
        Unconditional(Vec<CompiledMultiInto>),
        Conditional {
            is_first: bool,
            whens: Vec<(BoundExpr, Vec<CompiledMultiInto>)>,
            elses: Vec<CompiledMultiInto>,
        },
    }
    let compile_target = |target: BoundInsertAllTarget| -> Result<CompiledMultiInto, DbError> {
        let BoundInsertAllTarget {
            table,
            target_columns,
            values,
        } = target;
        let program = InsertProgram::compile_target(
            env.catalog,
            config,
            &BoundInsertTarget {
                table,
                target_columns,
            },
            env.notes(),
        )?;
        Ok(CompiledMultiInto { program, values })
    };
    let plan = match bound_plan {
        BoundInsertAllPlan::Unconditional(clauses) => CompiledPlan::Unconditional(
            clauses
                .into_iter()
                .map(&compile_target)
                .collect::<Result<Vec<_>, DbError>>()?,
        ),
        BoundInsertAllPlan::Conditional {
            is_first,
            whens,
            elses,
        } => {
            let mut compiled_whens = Vec::with_capacity(whens.len());
            for (cond, clauses) in whens {
                compiled_whens.push((
                    cond,
                    clauses
                        .into_iter()
                        .map(&compile_target)
                        .collect::<Result<Vec<_>, DbError>>()?,
                ));
            }
            let compiled_elses = elses
                .into_iter()
                .map(&compile_target)
                .collect::<Result<Vec<_>, DbError>>()?;
            CompiledPlan::Conditional {
                is_first,
                whens: compiled_whens,
                elses: compiled_elses,
            }
        }
    };
    let mut subq_eval = if captures.is_empty() {
        None
    } else {
        Some(env.services.open_fresh(
            &captures,
            txn,
            DmlEvaluatorRequest {
                frozen: &frozen,
                catalog: env.catalog,
                storage: Some(env.storage),
                config,
                binds,
                layout: effective_layout,
                cancel: &env.cancel,
                slots: env.slots,
            },
        )?)
    };

    // One writer per distinct target, opened in clause order before the
    // first source row so statement triggers fire once per table.
    let targets: Vec<&CompiledMultiInto> = match &plan {
        CompiledPlan::Unconditional(targets) => targets.iter().collect(),
        CompiledPlan::Conditional { whens, elses, .. } => whens
            .iter()
            .flat_map(|(_, targets)| targets.iter())
            .chain(elses.iter())
            .collect(),
    };
    let mut writers: std::collections::BTreeMap<u32, TableWriter<'_>> =
        std::collections::BTreeMap::new();
    for target in targets {
        let table = &target.program.table;
        if let std::collections::btree_map::Entry::Vacant(slot) = writers.entry(table.id) {
            let writer = slot.insert(TableWriter::new(env, std::sync::Arc::clone(table))?);
            writer.before_statement(txn, TriggerEvent::Insert, &[])?;
        }
    }
    let mut counts_by_table: std::collections::BTreeMap<u32, u64> =
        std::collections::BTreeMap::new();
    let mut total_affected = 0u64;

    for (idx, source_row) in source_rows.iter().enumerate() {
        if idx.is_multiple_of(256) {
            env.cancel.check()?;
        }
        match &plan {
            CompiledPlan::Unconditional(targets) => {
                for target in targets {
                    emit_multi_into_row(
                        txn,
                        env,
                        target,
                        source_row,
                        &mut subq_eval,
                        sequence_currval,
                        &mut writers,
                        &mut counts_by_table,
                        &mut total_affected,
                    )?;
                }
            }
            CompiledPlan::Conditional {
                is_first,
                whens,
                elses,
            } => {
                let mut matched_any = false;
                for (cond, targets) in whens {
                    let v = match &mut subq_eval {
                        Some(eval) => eval.eval(txn, cond, source_row)?,
                        None => cond.eval(source_row)?,
                    };
                    if v.truthy() == Some(true) {
                        for target in targets {
                            emit_multi_into_row(
                                txn,
                                env,
                                target,
                                source_row,
                                &mut subq_eval,
                                sequence_currval,
                                &mut writers,
                                &mut counts_by_table,
                                &mut total_affected,
                            )?;
                        }
                        matched_any = true;
                        if *is_first {
                            break;
                        }
                    }
                }
                if !matched_any {
                    for target in elses {
                        emit_multi_into_row(
                            txn,
                            env,
                            target,
                            source_row,
                            &mut subq_eval,
                            sequence_currval,
                            &mut writers,
                            &mut counts_by_table,
                            &mut total_affected,
                        )?;
                    }
                }
            }
        }
    }

    for writer in writers.values_mut() {
        writer.finish(txn, env)?;
    }
    for writer in writers.values() {
        writer.after_statement(txn, TriggerEvent::Insert, &[])?;
    }

    Ok(Some((
        counts_by_table.into_iter().collect(),
        total_affected,
    )))
}

#[allow(clippy::too_many_arguments)]
fn emit_multi_into_row<'a>(
    txn: &mut Transaction,
    env: &WriteEnv<'a>,
    target: &CompiledMultiInto,
    source_row: &Row,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    writers: &mut std::collections::BTreeMap<u32, TableWriter<'a>>,
    counts_by_table: &mut std::collections::BTreeMap<u32, u64>,
    total_affected: &mut u64,
) -> Result<(), DbError> {
    let table = &target.program.table;
    let input = match &target.values {
        None => source_row
            .values
            .iter()
            .cloned()
            .map(InputCell::Supplied)
            .collect(),
        Some(cells) => {
            let exprs: Vec<BoundExpr> = cells
                .iter()
                .filter_map(|c| match c {
                    ValuesCell::Expr(e) => Some(e.clone()),
                    ValuesCell::Default => None,
                })
                .collect();
            let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                env.storage,
                env.catalog,
                &exprs,
                sequence_currval,
            )?;
            let mut expr_iter = materialized.iter();
            let mut out = Vec::with_capacity(cells.len());
            for cell in cells {
                match cell {
                    ValuesCell::Default => out.push(InputCell::DefaultKeyword),
                    ValuesCell::Expr(_) => {
                        let e = expr_iter.next().expect("one materialized per expr");
                        let val = match subq_eval {
                            Some(eval) => eval.eval(txn, e, source_row)?,
                            None => e.eval(source_row)?,
                        };
                        out.push(InputCell::Supplied(val));
                    }
                }
            }
            out
        }
    };
    let rowid = if target.program.needs_rowid {
        Some(allocate_table_rowids(env.storage, table.id, 1)?)
    } else {
        None
    };
    let mut new_row =
        target
            .program
            .prepare_row(env.storage, env.catalog, &input, rowid, sequence_currval)?;
    let writer = writers
        .get_mut(&table.id)
        .expect("opened before the first row");
    writer.observe_sequences(sequence_currval);
    writer.before_insert(txn, &mut new_row)?;
    writer.insert(txn, env, &new_row)?;
    *counts_by_table.entry(table.id).or_insert(0) += 1;
    *total_affected += 1;
    Ok(())
}
