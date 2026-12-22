//! INSERT, UPDATE, and DELETE execution.

use trixdb_compiler_port::frame::Frame;
use trixdb_compiler_port::{
    BindConfig, BindInputs, ColumnDefault, Compiler, DefinitionNotes, RowFire,
};
use trixdb_core::{ColumnMeta, DbError, NotNullColumn, Row, Value};
use trixdb_storage::FrozenReadView;
use trixdb_storage::row_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{
    ColumnDef, DefinitionKey, DeleteRule, IdentityGeneration, TableDef, allocate_table_rowids,
};
use crate::rowstore::{find_or_create_partition, row_key_for_pk_values};
use crate::write_program::{
    CompiledInsert, CompiledInsertAll, CompiledJoinTarget, CompiledMerge, CompiledWrite,
    CompiledWriteBody, InsertAllBody, InsertAllPlan, InsertAllTarget, Lowering, MergeBody,
    MergeClause, fill_cells,
};
pub use trixdb_compiler_port::dml::*;
use trixdb_compiler_port::{TriggerEvent, TriggerTiming};
use trixdb_executor::{RowRead, partitions_for_scan, scan_table_rows};
use trixdb_executor::{
    publish_visible_row as write_row_and_indexes_visible,
    remove_visible_row as delete_row_and_indexes,
};
use trixdb_ir::access::AccessPath;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef};
use trixdb_rowstore::values::{coerce_column, localize};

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
    pub for_update: Option<trixdb_executor::ForUpdateRuntime>,
    /// Locks the driving range of a MySQL UPDATE or DELETE.
    pub write_locking: Option<trixdb_executor::ForUpdateRuntime>,
    pub storage: &'a Storage,
    pub catalog: &'a crate::catalog::CatalogState,
    /// The same cut, for operators that outlive the borrow.
    pub catalog_pin: &'a std::sync::Arc<crate::catalog::CatalogState>,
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
    pub triggers: Option<&'a dyn DmlTriggerHost>,
    /// The statement's own slot for the zero-based row a multi-row loop is
    /// processing. `None` for nested trigger statements, whose inner rows are
    /// not rows of the statement the client sent.
    pub fault_row: Option<&'a std::cell::Cell<Option<u64>>>,
    /// Engine-provided execution services: stored-function rights and
    /// definition notes for nested evaluation.
    pub services: &'a dyn DmlSubqueryHost,
    /// Frontend compiler used for stored expressions (defaults, checks,
    /// generated columns) while binding the write target.
    pub compiler: &'a dyn Compiler,
    /// Where the compiled form of the running command is kept.
    pub compiled: &'a trixdb_catalog::CompiledSlot,
    /// Session values captured for this statement.
    pub slots: &'a trixdb_ir::RuntimeSlotFrame,
    /// Collects `RETURNING` rows; `None` when the caller has nowhere to
    /// receive them.
    pub returning: Option<&'a std::cell::RefCell<Vec<Row>>>,
    /// Descriptors of the collected `RETURNING` columns.
    pub returning_schema: &'a std::cell::RefCell<Vec<ColumnMeta>>,
    /// Engine service for MySQL stored functions that may change data.
    pub routine_host: Option<std::sync::Arc<dyn trixdb_compiler_port::QueryRoutineHost>>,
}

impl<'a> WriteEnv<'a> {
    fn lock_scan(
        &self,
        view: &FrozenReadView,
        table: &std::sync::Arc<TableDef>,
        partitions: &[trixdb_core::PartitionMeta],
        path: &AccessPath,
    ) -> Result<(), DbError> {
        let Some(runtime) = &self.write_locking else {
            return Ok(());
        };
        let target = trixdb_executor::operators::LockTarget {
            table: std::sync::Arc::clone(table),
            partitions: partitions.iter().map(|partition| partition.id).collect(),
            primary_key: Vec::new(),
            mode: trixdb_storage::LockMode::Exclusive,
            wait: trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(
                runtime.wait_secs.unwrap_or(5),
            )),
            ranges: trixdb_executor::lock_ranges_for_path(table, path)?,
        };
        trixdb_executor::lock_scan_ranges(view, runtime, &target)
    }

    /// What a MySQL statement's conversions read and report to.
    pub fn mysql(&self) -> Option<&trixdb_ir::mysql::Env> {
        self.slots.env.as_deref()
    }

    /// What lowering the running command binds against.
    fn lowering<'e>(&'e self, config: &'e dyn BindConfig, inputs: BindInputs<'e>) -> Lowering<'e> {
        Lowering {
            catalog: self.catalog,
            config,
            inputs,
            notes: self.notes(),
            compiler: self.compiler,
        }
    }

    /// Open the evaluator of a statement's captured subqueries on `frozen`.
    fn subqueries<'e>(
        &'e self,
        txn: &Transaction,
        plan: &Option<std::sync::Arc<dyn DmlSubqueryPlan>>,
        frozen: &'e std::sync::Arc<FrozenReadView>,
        config: &'e dyn BindConfig,
        inputs: BindInputs<'e>,
    ) -> Result<Option<Box<dyn DmlSubqueryEval + 'e>>, DbError> {
        plan.as_ref()
            .map(|plan| {
                plan.open(
                    txn,
                    DmlEvaluatorRequest {
                        for_update: self.for_update.clone(),
                        frozen,
                        catalog_pin: self.catalog_pin,
                        storage: Some(self.storage),
                        config,
                        binds: inputs.values,
                        layout: inputs.layout,
                        cancel: &self.cancel,
                        slots: self.slots,
                        rights: self.services.plan_rights(),
                        routine_host: self.routine_host.clone(),
                    },
                )
            })
            .transpose()
    }

    /// Run the query a write reads its rows from, on the statement's view.
    fn source_rows(
        &self,
        txn: &Transaction,
        frozen: &std::sync::Arc<FrozenReadView>,
        query: &SourceQuery,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        sequences: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        self.source_rows_with_locking(txn, frozen, query, config, inputs, sequences, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn source_rows_with_locking(
        &self,
        txn: &Transaction,
        frozen: &std::sync::Arc<FrozenReadView>,
        query: &SourceQuery,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        sequences: &mut trixdb_executor::seqproj::SequenceCurrval,
        lock_join: bool,
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        let for_update = if lock_join {
            self.write_locking
                .clone()
                .map(|mut runtime| {
                    runtime.implicit_shared = true;
                    runtime
                })
                .or_else(|| self.for_update.clone())
        } else {
            self.for_update.clone()
        };
        let (schema, rows, deferred) = query.plan(DmlSourceQuery {
            for_update,
            txn,
            frozen,
            catalog: self.catalog,
            config,
            binds: inputs.values,
            layout: inputs.layout,
            cancel: self.cancel.clone(),
            storage: Some(self.storage.clone()),
            catalog_pin: Some(std::sync::Arc::clone(self.catalog_pin)),
            rights: self.services.plan_rights(),
        })?;
        let rows = match deferred {
            Some(deferred) => trixdb_executor::seqproj::evaluate_deferred_projection(
                self.storage,
                self.catalog,
                &deferred,
                rows,
                sequences,
            )?,
            None => rows,
        };
        Ok((schema, rows))
    }

    /// The stored-definition sink for bind failures in this statement.
    pub fn notes(&self) -> &dyn DefinitionNotes {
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
    pub fn note_row(&self, row: usize) {
        if let Some(slot) = self.fault_row {
            slot.set(Some(row as u64));
        }
    }

    /// The loop is past its rows: later failures are not row failures.
    pub fn clear_row(&self) {
        if let Some(slot) = self.fault_row {
            slot.set(None);
        }
    }

    /// Whether writes to `table_id` take row locks: only under READ
    /// COMMITTED, and never for the private rows of a temporary table.
    pub fn row_locks(&self, table_id: u32) -> bool {
        self.read_committed && self.catalog.temporary_scope(table_id).is_none()
    }
}

/// Physical effects of one inserted row: partition placement, row locking
/// under READ COMMITTED, constraint bookkeeping and row/index publication.
/// [`TableWriter`] adds triggers around this; the compiled batch driver, which
/// runs only for trigger-free tables, calls it directly.
#[allow(clippy::too_many_arguments)]
pub fn insert_row_effects_parts(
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
    scratch: &mut crate::rowstore::WriteScratch,
) -> Result<trixdb_core::PartitionId, DbError> {
    let partition = find_or_create_partition(txn, storage, catalog, live_catalog, table, row)?;
    // A missing key is reported after what the row breaks otherwise.
    let keyed = crate::rowstore::encode_row_key_scratch(table, row, scratch);
    if read_committed
        && keyed.is_ok()
        && catalog.temporary_scope(table.id).is_none()
        && !table.primary_key.is_empty()
    {
        acquire_dml_row_lock(
            txn,
            storage,
            partition,
            &scratch.key_buf,
            None,
            snapshot_seq,
            retry_flag,
        )?;
    }
    constraints.row_written(row)?;
    keyed?;
    trixdb_executor::publish_keyed_row(txn, catalog, table, partition, row, scratch)?;
    Ok(partition)
}

/// Shared delete row effects: physical row/index removal and foreign-key
/// removal bookkeeping. DELETE, MERGE delete, REPLACE and cascades share it.
pub fn delete_row_effects(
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
    secondary: Option<&[&trixdb_catalog::IndexDef]>,
    constraints: &mut crate::constraints::Statement<'_>,
    deferred: Option<&mut Vec<DeferredImage>>,
    scratch: &mut crate::rowstore::WriteScratch,
) -> Result<(), DbError> {
    validate_not_null(table, new_values)?;
    // Resolve movement before deleting or deferring the old image. The table's
    // creation dialect controls this policy even through another listener.
    let legacy_interval = matches!(
        table.partition,
        Some(trixdb_core::PartitionSpec::Interval { .. })
    ) && env
        .catalog
        .table_extras(table.id)
        .is_none_or(|extras| !extras.options.contains_key("ROW_MOVEMENT"));
    if secondary.is_none()
        && table.partition.is_some()
        && !legacy_interval
        && !env.catalog.table_extras(table.id).map_or(
            table.creation.dialect != trixdb_core::Dialect::Oracle,
            |extras| extras.allows_row_movement(table.creation.dialect),
        )
    {
        let target = find_or_create_partition(
            txn,
            env.storage,
            env.catalog,
            env.live_catalog,
            table,
            new_values,
        )?;
        if target != partition {
            return Err(DbError::PartitionMoveDisabled);
        }
    }
    constraints.row_written(new_values)?;
    constraints.row_replaced(old_values, new_values);
    if let Some(indexes) = secondary {
        trixdb_rowstore::mutate::replace_secondary_entries(
            txn, table, partition, old_values, new_values, indexes,
        )?;
        trixdb_executor::rewrite_visible_payload(txn, table, partition, key.to_vec(), new_values)?;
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
    write_row_and_indexes_visible(
        txn,
        env.catalog,
        table,
        target_partition,
        new_values,
        scratch,
    )?;
    Ok(())
}

/// Dependency columns whose change invalidates base-key, partition, secondary
/// index or unique-guard entries beyond the base payload.
fn update_dependency_columns(table: &TableDef) -> Vec<usize> {
    let mut dependencies = table.primary_key.clone();
    if let Some(spec) = &table.partition {
        dependencies.extend(spec.key_columns());
    }
    for index in table.physical_indexes() {
        dependencies.extend(index.columns.iter().map(|column| column.column_idx));
    }
    distinct(dependencies)
}

fn distinct(mut columns: Vec<usize>) -> Vec<usize> {
    columns.sort_unstable();
    columns.dedup();
    columns
}

/// Columns that can change row identity, routing, or uniqueness. A change to
/// any of these retains the full replacement path and its guard validation.
fn protected_update_columns(table: &TableDef) -> Vec<usize> {
    let mut columns = table.primary_key.clone();
    if let Some(spec) = &table.partition {
        columns.extend(spec.key_columns());
    }
    for index in table.physical_indexes().filter(|index| index.unique) {
        columns.extend(index.columns.iter().map(|column| column.column_idx));
    }
    distinct(columns)
}

/// Compare stored representations, including the sign of floating-point zero.
/// SQL equality can equate values with different encoded keys or payloads.
fn same_dependency_value(old: &Value, new: &Value) -> bool {
    match (old, new) {
        (Value::Float64(a), Value::Float64(b)) => a.to_bits() == b.to_bits(),
        _ => old == new,
    }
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
pub struct TableWriter<'a> {
    table: std::sync::Arc<TableDef>,
    constraints: crate::constraints::Statement<'a>,
    triggers: Option<Box<dyn DmlTableTriggers + 'a>>,
    target: CompiledTarget,
    /// New images awaiting their statement-level uniqueness check.
    deferred: Option<Vec<DeferredImage>>,
    /// A foreign key action makes the changes.
    cascaded: bool,
    /// Keys and rows are encoded here, kept from row to row.
    scratch: crate::rowstore::WriteScratch,
    /// Inserted rows that wait to be written together.
    held: Option<trixdb_rowstore::mutate::HeldRows>,
}

/// What writing one table takes that binding produces, reusable while the
/// catalog cut it was bound against stands.
#[derive(Clone)]
pub struct CompiledTarget {
    pub table: std::sync::Arc<TableDef>,
    constraints: std::sync::Arc<crate::constraints::TableConstraints>,
    virtuals: std::sync::Arc<VirtualColumns>,
    /// Columns whose assignment rules out an in-place payload rewrite.
    dependencies: std::sync::Arc<[usize]>,
    protected: std::sync::Arc<[usize]>,
    nonunique_indexes: std::sync::Arc<Vec<usize>>,
}

impl CompiledTarget {
    pub fn compile(
        catalog: &crate::catalog::CatalogState,
        table: std::sync::Arc<TableDef>,
        output: &dyn DefinitionNotes,
        compiler: &dyn Compiler,
    ) -> Result<Self, DbError> {
        Ok(Self {
            constraints: std::sync::Arc::new(crate::constraints::TableConstraints::bind(
                catalog, &table, output, compiler,
            )?),
            virtuals: std::sync::Arc::new(VirtualColumns::compile(
                catalog, &table, output, compiler,
            )?),
            dependencies: update_dependency_columns(&table).into(),
            protected: protected_update_columns(&table).into(),
            nonunique_indexes: std::sync::Arc::new(
                table
                    .indexes
                    .iter()
                    .enumerate()
                    .filter(|(_, index)| index.is_physical_secondary() && !index.unique)
                    .map(|(position, _)| position)
                    .collect(),
            ),
            table,
        })
    }
}

impl CompiledTarget {
    /// Constraint work of one statement against this target.
    pub fn statement<'c>(
        &self,
        catalog: &'c crate::catalog::CatalogState,
    ) -> crate::constraints::Statement<'c> {
        crate::constraints::Statement::bound(
            catalog,
            std::sync::Arc::clone(&self.table),
            std::sync::Arc::clone(&self.constraints),
        )
    }
}

impl<'a> TableWriter<'a> {
    pub fn new(env: &WriteEnv<'a>, table: std::sync::Arc<TableDef>) -> Result<Self, DbError> {
        Self::compiled(
            env,
            CompiledTarget::compile(env.catalog, table, env.notes(), env.compiler)?,
        )
    }

    fn compiled(env: &WriteEnv<'a>, target: CompiledTarget) -> Result<Self, DbError> {
        Ok(Self {
            constraints: target.statement(env.catalog),
            triggers: match env.triggers {
                Some(host) => host.table_triggers(env.catalog, &target.table)?,
                None => None,
            },
            table: std::sync::Arc::clone(&target.table),
            target,
            deferred: None,
            cascaded: false,
            scratch: Default::default(),
            held: None,
        })
    }

    /// Write the rows [`Self::insert`] is given together, where that cannot be
    /// told from writing them one by one. Nothing may read the table through
    /// the transaction before [`Self::publish_held`].
    fn hold_inserts(&mut self) {
        if self.triggers.is_none() && trixdb_rowstore::mutate::HeldRows::suits(&self.table) {
            self.held = Some(Default::default());
        }
    }

    fn publish_held(&mut self, txn: &mut Transaction, env: &WriteEnv<'_>) -> Result<(), DbError> {
        match &mut self.held {
            Some(held) => held.publish(txn, &self.table, 0, |row| env.note_row(row)),
            None => Ok(()),
        }
    }

    /// Check primary and unique keys when the statement finishes instead of
    /// row by row, as Oracle's immediate constraints do: every replaced image
    /// leaves before any new one is stored.
    pub fn defer_uniqueness(&mut self, defer: bool) {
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
            write_row_and_indexes_visible(
                txn,
                env.catalog,
                &self.table,
                partition,
                &values,
                &mut self.scratch,
            )?;
        }
        env.clear_row();
        Ok(())
    }

    pub fn table(&self) -> &std::sync::Arc<TableDef> {
        &self.table
    }

    /// Call once a row's sequence values are allocated, before its triggers.
    pub fn observe_sequences(&self, currval: &mut trixdb_executor::seqproj::SequenceCurrval) {
        if let Some(triggers) = &self.triggers {
            triggers.observe_sequences(currval);
        }
    }

    pub fn before_statement(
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

    pub fn after_statement(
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

    /// Run BEFORE INSERT row triggers over a prepared row, then check that its
    /// mandatory columns have values: a trigger may supply them.
    pub fn before_insert(
        &self,
        txn: &mut Transaction,
        row: &mut Vec<Value>,
        generated: Option<usize>,
    ) -> Result<(), DbError> {
        if let Some(triggers) = &self.triggers {
            triggers.row(
                txn,
                &self.table,
                RowFire {
                    timing: TriggerTiming::Before,
                    event: TriggerEvent::Insert,
                    changed: &[],
                    generated,
                    cascaded: self.cascaded,
                },
                None,
                Some(&mut *row),
            )?;
            self.target
                .virtuals
                .apply(&self.table, row, triggers.mysql())?;
        }
        validate_not_null(&self.table, row)
    }

    /// Store a row that passed [`Self::before_insert`] and run AFTER INSERT
    /// row triggers.
    pub fn insert(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
        row: &[Value],
    ) -> Result<(), DbError> {
        if let Some(held) = &mut self.held {
            let keyed =
                crate::rowstore::encode_row_key_scratch(&self.table, row, &mut self.scratch);
            self.constraints.row_written(row)?;
            keyed?;
            return held.push(&self.table, row, &mut self.scratch);
        }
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
            &mut self.scratch,
        )?;
        if let Some(triggers) = &self.triggers {
            let mut image = row.to_vec();
            triggers.row(
                txn,
                &self.table,
                RowFire {
                    timing: TriggerTiming::After,
                    event: TriggerEvent::Insert,
                    changed: &[],
                    generated: None,
                    cascaded: self.cascaded,
                },
                None,
                Some(&mut image),
            )?;
        }
        Ok(())
    }

    /// Lock an already selected row under READ COMMITTED.
    pub fn lock_existing(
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
    pub fn current_image(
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
            .map(|bytes| row_codec::decode_row(&bytes))
            .transpose()
    }

    /// Apply an update computed from `old`. `assigned` names the columns the
    /// statement assigned. Returns the stored image.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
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
                RowFire {
                    timing: TriggerTiming::Before,
                    event: TriggerEvent::Update,
                    changed: assigned,
                    generated: None,
                    cascaded: self.cascaded,
                },
                Some(old),
                Some(&mut new),
            )?;
        }
        self.target
            .virtuals
            .apply(&self.table, &mut new, env.mysql())?;
        // A BEFORE trigger may rewrite any column, so triggered tables retain
        // the full replacement path.
        let dependencies_untouched = assigned
            .iter()
            .all(|column| !self.target.dependencies.contains(column))
            && !self
                .target
                .virtuals
                .0
                .iter()
                .any(|(column, _)| self.target.dependencies.contains(column));
        let secondary = if self.triggers.is_some() {
            None
        } else if dependencies_untouched {
            Some(Vec::new())
        } else if self
            .target
            .protected
            .iter()
            .all(|&column| same_dependency_value(&old[column], &new[column]))
        {
            // Only non-unique secondary entries can differ. The unchanged
            // unique guards, row identity and partition remain valid.
            Some(
                self.target
                    .nonunique_indexes
                    .iter()
                    .filter_map(|&position| {
                        let index = &self.table.indexes[position];
                        index
                            .columns
                            .iter()
                            .any(|column| {
                                !same_dependency_value(
                                    &old[column.column_idx],
                                    &new[column.column_idx],
                                )
                            })
                            .then_some(index)
                    })
                    .collect(),
            )
        } else {
            None
        };
        update_row_effects(
            txn,
            env,
            &self.table,
            partition,
            key,
            old,
            &new,
            secondary.as_deref(),
            &mut self.constraints,
            self.deferred.as_mut(),
            &mut self.scratch,
        )?;
        if let Some(triggers) = &self.triggers {
            let mut image = new.clone();
            triggers.row(
                txn,
                &self.table,
                RowFire {
                    timing: TriggerTiming::After,
                    event: TriggerEvent::Update,
                    changed: assigned,
                    generated: None,
                    cascaded: self.cascaded,
                },
                Some(old),
                Some(&mut image),
            )?;
        }
        Ok(new)
    }

    pub fn delete(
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
                RowFire {
                    timing: TriggerTiming::Before,
                    event: TriggerEvent::Delete,
                    changed: &[],
                    generated: None,
                    cascaded: self.cascaded,
                },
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
                RowFire {
                    timing: TriggerTiming::After,
                    event: TriggerEvent::Delete,
                    changed: &[],
                    generated: None,
                    cascaded: self.cascaded,
                },
                Some(old),
                None,
            )?;
        }
        Ok(())
    }

    /// Referential checks of the rows applied so far, then the actions on the
    /// children of every parent key they removed.
    pub fn finish(&mut self, txn: &mut Transaction, env: &WriteEnv<'a>) -> Result<(), DbError> {
        self.store_deferred(txn, env)?;
        self.publish_held(txn, env)?;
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
            if !removed.replaced.is_empty() {
                let old_parent: Vec<Vec<Value>> = removed
                    .replaced
                    .iter()
                    .map(|(old, _)| old.clone())
                    .collect();
                let matches = crate::constraints::orphaned_rows(
                    txn,
                    env.catalog,
                    &parent,
                    &child,
                    &key,
                    &old_parent,
                    &env.cancel,
                )?;
                if !matches.is_empty() {
                    match key.on_update {
                        DeleteRule::NoAction | DeleteRule::Restrict => {
                            return Err(refused());
                        }
                        DeleteRule::Cascade => {
                            let mut writer = TableWriter::new(env, std::sync::Arc::clone(&child))?;
                            writer.cascaded = true;
                            writer.before_statement(txn, TriggerEvent::Update, &key.columns)?;
                            for row in matches {
                                env.cancel.check()?;
                                writer.lock_existing(
                                    txn,
                                    env,
                                    row.partition,
                                    &row.key,
                                    &row.values,
                                )?;
                                let Some(old) = writer.current_image(
                                    txn,
                                    row.partition,
                                    &row.key,
                                    row.values.clone(),
                                )?
                                else {
                                    continue;
                                };
                                let Some(old_key) = crate::constraints::key_values_for(
                                    &parent,
                                    &key.parent_columns,
                                    &key.columns,
                                    &old,
                                )?
                                else {
                                    continue;
                                };
                                let Some((_, new_parent)) =
                                    removed.replaced.iter().find(|(before, _)| {
                                        crate::constraints::key_values_for(
                                            &parent,
                                            &key.parent_columns,
                                            &key.parent_columns,
                                            before,
                                        )
                                        .ok()
                                        .flatten()
                                        .is_some_and(|values| values == old_key)
                                    })
                                else {
                                    continue;
                                };
                                let mut new = old.clone();
                                for (slot, parent_slot) in
                                    key.columns.iter().zip(&key.parent_columns)
                                {
                                    new[*slot] = new_parent[*parent_slot].clone();
                                }
                                writer.update(
                                    txn,
                                    env,
                                    row.partition,
                                    &row.key,
                                    &old,
                                    new,
                                    &key.columns,
                                )?;
                            }
                            writer.constraints.verify_written(txn)?;
                            writer.after_statement(txn, TriggerEvent::Update, &key.columns)?;
                        }
                        DeleteRule::SetNull => {
                            let mut writer = TableWriter::new(env, std::sync::Arc::clone(&child))?;
                            writer.cascaded = true;
                            writer.before_statement(txn, TriggerEvent::Update, &key.columns)?;
                            for row in matches {
                                env.cancel.check()?;
                                writer.lock_existing(
                                    txn,
                                    env,
                                    row.partition,
                                    &row.key,
                                    &row.values,
                                )?;
                                let Some(old) = writer.current_image(
                                    txn,
                                    row.partition,
                                    &row.key,
                                    row.values.clone(),
                                )?
                                else {
                                    continue;
                                };
                                writer.set_null(
                                    txn,
                                    env,
                                    row.partition,
                                    &row.key,
                                    &old,
                                    &key.columns,
                                )?;
                            }
                            writer.constraints.verify_written(txn)?;
                            writer.after_statement(txn, TriggerEvent::Update, &key.columns)?;
                        }
                    }
                }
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
                DeleteRule::NoAction | DeleteRule::Restrict => return Err(refused()),
                DeleteRule::Cascade => (TriggerEvent::Delete, &[]),
                DeleteRule::SetNull => (TriggerEvent::Update, &key.columns),
            };
            let mut writer = TableWriter::new(env, std::sync::Arc::clone(&child))?;
            writer.cascaded = true;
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

pub fn acquire_dml_row_lock(
    txn: &mut Transaction,
    storage: &Storage,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    expected_values: Option<&[Value]>,
    snapshot_seq: u64,
    retry_flag: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), DbError> {
    let wait = trixdb_storage::LockWait::Wait(txn.lock_wait());
    txn.lock_keys(&[(partition, std::sync::Arc::from(key))], wait)?;
    if storage.current_seq() <= snapshot_seq {
        return Ok(());
    }
    if !txn
        .context()
        .write_buf
        .get(&partition)
        .is_some_and(|p| p.contains_key(key))
    {
        let (latest_seq, latest_bytes) = storage.committed_get(partition, key)?;
        // Without an expected image (an insert), the key conflicts only if it
        // differs from what this transaction's snapshot holds.
        let seen = match expected_values {
            Some(values) => Some(row_codec::encode_row(values)?),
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

/// One `VALUES` row for this execution. A row whose cells are all binds or
/// `DEFAULT` is read straight into input cells; any other row is filled for
/// evaluation in the row loop.
fn pending_values(frame: &Frame<'_>, row: &[ValuesCell]) -> Result<PendingRow, DbError> {
    let mut cells = Vec::with_capacity(row.len());
    for cell in row {
        cells.push(match cell {
            ValuesCell::Default => InputCell::DefaultKeyword,
            ValuesCell::Expr(expr) => match frame.bind_value(expr)? {
                Some(value) => InputCell::Supplied(value),
                None => return fill_cells(frame, row).map(PendingRow::Exprs),
            },
        });
    }
    Ok(PendingRow::Cells(cells))
}

/// Evaluate one row of cells against `source`, allocating the sequences they
/// reference once, in first-use order.
pub fn evaluate_cells(
    txn: &Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    cells: &[ValuesCell],
    source: &Row,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
) -> Result<Vec<InputCell>, DbError> {
    let exprs: Vec<BoundExpr> = cells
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
    let mut values = materialized.iter();
    cells
        .iter()
        .map(|cell| match cell {
            ValuesCell::Default => Ok(InputCell::DefaultKeyword),
            ValuesCell::Expr(_) => {
                let expr = values.next().expect("one materialized per expr");
                evaluate(txn, subq_eval, expr, source).map(InputCell::Supplied)
            }
        })
        .collect()
}

/// Evaluate one expression of a write, through its subqueries when it has any.
fn evaluate(
    txn: &Transaction,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
    expr: &BoundExpr,
    row: &Row,
) -> Result<Value, DbError> {
    match subq_eval {
        Some(eval) => eval.eval(txn, expr, row),
        None => expr.eval(row),
    }
}

/// Whether an optional condition lets the row through.
fn admits(
    txn: &Transaction,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
    condition: &Option<BoundExpr>,
    row: &Row,
) -> Result<bool, DbError> {
    match condition {
        Some(condition) => Ok(evaluate(txn, subq_eval, condition, row)?.truthy() == Some(true)),
        None => Ok(true),
    }
}

/// In a MySQL non-strict write (including `IGNORE`), a supplied NULL for a
/// mandatory column becomes the type's implicit default with a warning.
pub fn relax_mysql_nulls(
    table: &TableDef,
    row: &mut [Value],
    mysql: &trixdb_ir::mysql::Env,
) -> Result<(), DbError> {
    if mysql.strict_write() {
        return Ok(());
    }
    for (index, column) in table.columns.iter().enumerate() {
        if column.nullable || !row.get(index).is_some_and(Value::is_null) {
            continue;
        }
        mysql.warn(
            1048,
            format!("Column '{}' cannot be null", column.display_spelling()),
        )?;
        row[index] = trixdb_ir::mysql::implicit_default(&column.data_type);
    }
    Ok(())
}

/// Row errors MySQL `IGNORE` turns into warnings.
fn ignorable_ignored_row_error(error: &DbError) -> bool {
    matches!(
        error,
        DbError::UniqueViolation(_)
            | DbError::NotNullViolation(_)
            | DbError::OutOfRange { .. }
            | DbError::InvalidNumber { .. }
            | DbError::CheckViolation { .. }
    )
}

/// Record a skipped `IGNORE` row as the MySQL condition the frontend renders.
fn note_ignored_row_error(env: &WriteEnv<'_>, error: &DbError) {
    if let Some(mysql) = env.mysql() {
        let (code, message) = env.compiler.mysql_condition(error);
        mysql.note(trixdb_ir::mysql::Level::Warning, code, message);
    }
}

pub fn insert_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &dyn InsertPlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let returned = env.collector(source.returning_requested())?;
    let lowering = env.lowering(config, inputs);
    let compiled = CompiledInsert::resolve(env.compiled, &lowering, source)?;
    if let Some(mysql) = env.mysql() {
        mysql.set_strict_write(mysql.modes.strict() && !compiled.ignore);
    }
    let frame = Frame::new(inputs.values, config, Some(env.slots));
    let program = compiled.program.for_statement(&lowering)?;
    let table = std::sync::Arc::clone(&program.table);
    let width = program.target_columns.len();
    let (rows, captures): (Vec<PendingRow>, _) = match &compiled.inputs {
        BoundInsertInputs::Missing if width == 0 => (vec![PendingRow::Cells(Vec::new())], None),
        BoundInsertInputs::Missing => {
            return Err(DbError::Syntax("INSERT requires a source query".into()));
        }
        BoundInsertInputs::Values { rows, captures } => (
            rows.iter()
                .map(|row| pending_values(&frame, row))
                .collect::<Result<_, _>>()?,
            captures.clone(),
        ),
        BoundInsertInputs::Query(query) => {
            let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
            let (schema, rows) =
                env.source_rows(txn, &frozen, query, config, inputs, sequence_currval)?;
            if schema.len() != width {
                return Err(insert_arity_error(schema.len(), width));
            }
            let rows = rows
                .into_iter()
                .map(|row| {
                    PendingRow::Cells(row.values.into_iter().map(InputCell::Supplied).collect())
                })
                .collect();
            (rows, None)
        }
    };
    // VALUES expressions evaluate in the row loop, so sequence references
    // allocate once per row, in row order, before that row's triggers (Q2.2).
    // INSERT SELECT rows arrive already evaluated by the deferred projection of
    // their source query.
    let value_frozen = captures
        .is_some()
        .then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut value_subq_eval = match &value_frozen {
        Some(frozen) => env.subqueries(txn, &captures, frozen, config, inputs)?,
        None => None,
    };
    let empty = Row::new(Vec::new());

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

    let upsert = compiled.upsert(&frame)?;
    let row_checks = compiled.checks(&frame)?;
    let returning = match compiled.returning(&frame)? {
        Some(bound) => {
            env.describe_returning_bound(&bound.names, &bound.exprs);
            bound.exprs
        }
        None => Vec::new(),
    };
    let mut writer = TableWriter::compiled(env, compiled.target.clone())?;
    writer.before_statement(txn, TriggerEvent::Insert, &[])?;
    let mut affected = 0u64;
    // Duplicates `ON DUPLICATE KEY UPDATE` left as they were: found, not changed.
    let mut unchanged = 0u64;
    // Each row is prepared in these, kept from row to row.
    let mut assignments = Vec::new();
    let mut row = Vec::new();
    // Query rows are all known, so nothing computed for a later one can tell
    // whether the earlier ones are written yet.
    if matches!(compiled.inputs, BoundInsertInputs::Query(_))
        && upsert.is_none()
        && returned.is_none()
        && program.identity.is_none()
    {
        writer.hold_inserts();
    }
    let write_rows = || -> Result<(), DbError> {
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
            let mut input = match input {
                PendingRow::Cells(cells) => cells,
                PendingRow::Exprs(cells) => evaluate_cells(
                    txn,
                    storage,
                    catalog,
                    &cells,
                    &empty,
                    sequence_currval,
                    &mut value_subq_eval,
                )?,
            };
            program.prepare_row_into(
                storage,
                catalog,
                &mut input,
                rowid,
                sequence_currval,
                &mut assignments,
                &mut row,
                env.mysql(),
                writer.triggers.is_some(),
            )?;
            if let Some(mysql) = env.mysql() {
                relax_mysql_nulls(&table, &mut row, mysql)?;
            }
            writer.observe_sequences(sequence_currval);
            writer.before_insert(txn, &mut row, sequence_currval.generated_column())?;
            check_view_options(&row_checks, &row)?;
            if let Some(upsert) = &upsert {
                let partition =
                    find_or_create_partition(txn, storage, catalog, live_catalog, &table, &row)?;
                let mut updated = None;
                let applied = crate::upsert::apply(
                    upsert,
                    txn,
                    env,
                    &mut writer,
                    partition,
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
                        if matches!(upsert, BoundUpsert::Ignore) {
                            if let Some(mysql) = env.mysql() {
                                mysql.note(
                                    trixdb_ir::mysql::Level::Warning,
                                    1062,
                                    "Duplicate entry",
                                );
                            }
                        } else {
                            unchanged += 1;
                        }
                    }
                    affected += changed;
                    continue;
                }
            }
            writer.insert(txn, env, &row)?;
            program.report_stored(&row, sequence_currval)?;
            if let Some(out) = returned {
                return_row(out, &returning, &row)?;
            }
            affected += 1;
        }
        Ok(())
    };
    if let Err(error) = write_rows() {
        // A duplicate among the rows before the failed one came first.
        writer.publish_held(txn, env)?;
        return Err(error);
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

/// Reject a new row that violates a MySQL view's `WITH CHECK OPTION`.
fn check_view_options(checks: &[ViewRowCheck], row: &[Value]) -> Result<(), DbError> {
    if checks.is_empty() {
        return Ok(());
    }
    let image = Row::new(row.to_vec());
    for check in checks {
        if check.predicate.eval(&image)?.truthy() != Some(true) {
            return Err(DbError::Rule(trixdb_core::Rule::ViewCheckOptionFailed(
                check.view.clone(),
            )));
        }
    }
    Ok(())
}

/// Keep candidate rows visible through every underlying view of a MySQL view.
fn passes_selection_predicates(predicates: &[BoundExpr], row: &Row) -> Result<bool, DbError> {
    for predicate in predicates {
        if predicate.eval(row)?.truthy() != Some(true) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// DML statement counts (G17.C): matched rows versus rows actually changed
/// after coercion, and the frontend-chosen affected count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmlCounts {
    pub affected: u64,
    pub matched: u64,
    pub changed: u64,
}

/// Compiled immutable insert program (E9d): table resolution, target column
/// layout and per-column default expressions compile once per statement or
/// batch under the table's creation context. Per-row work re-evaluates
/// clocks, sequences and values at the row boundary — compile caching never
/// caches their RESULTS, only the immutable programs.
#[derive(Clone)]
pub struct InsertProgram {
    pub table: std::sync::Arc<TableDef>,
    pub target_columns: Vec<usize>,
    defaults: Vec<Option<ColumnDefault>>,
    pub needs_rowid: bool,
    /// Columns whose default also replaces a supplied NULL.
    on_null: Vec<bool>,
    /// `GENERATED ALWAYS AS IDENTITY` columns, which take no supplied value.
    always: Vec<bool>,
    virtuals: VirtualColumns,
    /// The session time zone, for `WITH LOCAL TIME ZONE` columns.
    offset_minutes: i16,
    /// The identity or `AUTO_INCREMENT` column; a table has at most one.
    identity: Option<usize>,
    /// The `AUTO_INCREMENT` column and its sequence.
    auto: Option<(usize, std::sync::Arc<crate::catalog::SequenceDef>)>,
    /// Whether a supplied zero allocates a value (false under
    /// `NO_AUTO_VALUE_ON_ZERO`).
    generate_zero: bool,
}

/// The virtual generated columns of a table, compiled once per statement.
#[derive(Clone)]
struct VirtualColumns(std::sync::Arc<Vec<(usize, trixdb_ir::expr::BoundExpr)>>);

impl VirtualColumns {
    fn compile(
        catalog: &crate::catalog::CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
        compiler: &dyn Compiler,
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
            stored
                .iter()
                .map(|(index, sql, creation)| {
                    let bound = compiler
                        .compile_generated_column(catalog, table, *index, sql, creation)
                        .map_err(|fault| {
                            output.note_definition(
                                format_args!(
                                    "generated column {}.{}",
                                    table.qualified_name(),
                                    table.columns[*index].name
                                ),
                                sql,
                                creation.dialect,
                                fault.condition,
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
    fn apply(
        &self,
        table: &TableDef,
        values: &mut Vec<Value>,
        mysql: Option<&trixdb_ir::mysql::Env>,
    ) -> Result<(), DbError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let row = Row::new(std::mem::take(values));
        let computed: Result<Vec<(usize, Value)>, DbError> = self
            .0
            .iter()
            .map(|(index, expr)| {
                let value = expr.eval(&row)?;
                Ok((*index, coerce_column(value, &table.columns[*index], mysql)?))
            })
            .collect();
        *values = row.values;
        for (index, value) in computed? {
            values[index] = value;
        }
        Ok(())
    }
}

impl InsertProgram {
    pub fn compile(lowering: &Lowering<'_>, target: &BoundInsertTarget) -> Result<Self, DbError> {
        compile_insert_program_for_columns(
            target.table.resolve(lowering.catalog)?,
            target.target_columns.clone(),
            lowering,
        )
    }

    /// The program one statement runs: defaults that read the clock or the
    /// session are bound for it, the others are shared. Without such a
    /// default it is this program itself.
    pub fn for_statement(
        &self,
        lowering: &Lowering<'_>,
    ) -> Result<std::borrow::Cow<'_, Self>, DbError> {
        if !self
            .defaults
            .iter()
            .any(|default| default.as_ref().is_some_and(|default| !default.fixed))
        {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let mut program = self.clone();
        let clock = lowering.config.capture_runtime_frame().clock_micros;
        for (index, default) in program.defaults.iter_mut().enumerate() {
            if default.as_ref().is_some_and(|default| !default.fixed) {
                *default = compile_default(&self.table, index, lowering, clock)?;
            }
        }
        Ok(std::borrow::Cow::Owned(program))
    }

    /// Prepare one physical row, whose mandatory columns are not checked yet,
    /// from input cells using the compiled default
    /// programs: sequences allocate and expressions evaluate at this row's
    /// boundary, exactly as the uncached path did per row.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_row(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &mut [InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        mysql: Option<&trixdb_ir::mysql::Env>,
        before_trigger: bool,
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
            mysql,
            before_trigger,
        )?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    /// The supplied values are moved out of `input`.
    pub fn prepare_row_into(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &mut [InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        assignments: &mut Vec<InputCell>,
        row: &mut Vec<Value>,
        mysql: Option<&trixdb_ir::mysql::Env>,
        before_trigger: bool,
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
        sequence_currval.begin_row();
        assignments.clear();
        assignments.resize(table.columns.len(), InputCell::Omitted);
        for (column_idx, cell) in self.target_columns.iter().zip(input) {
            assignments[*column_idx] = std::mem::replace(cell, InputCell::Omitted);
        }
        // MySQL rejects an explicitly supplied NULL for a mandatory column
        // before reporting an omitted column without a default (1048 before
        // 1364), and only IGNORE turns the NULL into a warning.
        if !before_trigger && mysql.is_some_and(|env| env.strict_write()) {
            for (index, column) in table.columns.iter().enumerate() {
                if column.hidden
                    || column.nullable
                    || self.virtuals.contains(index)
                    || self.on_null[index]
                    || self.auto.as_ref().is_some_and(|(at, _)| *at == index)
                {
                    continue;
                }
                if matches!(
                    assignments.get(index),
                    Some(InputCell::Supplied(Value::Null))
                ) {
                    return Err(DbError::NotNullViolation(NotNullColumn {
                        description: format!("{}.{}", table.qualified_name(), column.name),
                        column: Some(column.display_spelling().to_string()),
                    }));
                }
            }
        }
        row.clear();
        row.resize(table.columns.len(), Value::Null);
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden {
                continue;
            }
            let supplied = match &mut assignments[index] {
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
                Some(_) => {
                    value.is_null() || (self.generate_zero && value.as_i64_lossless() == Some(0))
                }
                None => self.on_null[index] && value.is_null(),
            };
            match supplied.filter(|value| !generates(value)) {
                Some(value) => {
                    let value = std::mem::replace(value, Value::Null);
                    let value = localize(value, &column.data_type, self.offset_minutes)?;
                    row[index] = coerce_column(value, column, mysql)?;
                    if let Some((_, sequence)) = auto
                        && let Some(explicit) = counter_past(&row[index])
                    {
                        crate::catalog::advance_sequence_past(storage, sequence, explicit)?;
                    }
                }
                None => {
                    let mut applied = false;
                    if let Some((_, sequence)) = auto
                        && let Some((increment, offset)) = sequence_currval.series
                    {
                        row[index] = Value::Int64(crate::catalog::next_sequence_value_in_series(
                            storage, sequence, increment, offset,
                        )?);
                        sequence_currval.generated(index);
                        applied = true;
                    } else if let Some(bound) = &self.defaults[index] {
                        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                            storage,
                            catalog,
                            std::slice::from_ref(&bound.expr),
                            sequence_currval,
                        )?;
                        let value = materialized
                            .first()
                            .expect("one in one out")
                            .eval(&Row::new(Vec::new()))?;
                        row[index] = coerce_column(value, column, mysql)?;
                        if self.identity == Some(index) {
                            sequence_currval.generated(index);
                        }
                        applied = true;
                    }
                    if !applied
                        && !before_trigger
                        && !column.nullable
                        && !column.hidden
                        && !self.virtuals.contains(index)
                        && mysql.is_some_and(|env| env.strict_write())
                    {
                        return Err(DbError::Rule(trixdb_core::Rule::ColumnHasNoDefault(
                            column.display_spelling().to_string(),
                        )));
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
        self.virtuals.apply(table, row, mysql)
    }

    /// The prepared row was stored as `row`: report its keys.
    pub fn report_stored(
        &self,
        row: &[Value],
        sequences: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) -> Result<(), DbError> {
        sequences.stored(&self.table, self.identity, self.auto.is_some(), row)
    }
}

/// Where an explicit `AUTO_INCREMENT` value leaves the counter. The counter is
/// signed: an unsigned value above its range exhausts it, so the next
/// generated value is refused instead of starting over below the row.
fn counter_past(value: &Value) -> Option<i64> {
    let explicit = match value {
        Value::Int64(value) => i128::from(*value),
        Value::Decimal(value) => value.to_i128()?,
        _ => return None,
    };
    (explicit > 0).then(|| i64::try_from(explicit).unwrap_or(i64::MAX))
}

pub fn validate_not_null(table: &TableDef, row: &[Value]) -> Result<(), DbError> {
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

/// The rows a single-table UPDATE or DELETE writes, read from the cut the
/// statement started at. Each row is taken once and its predicate evaluated
/// once: applying a row never evaluates a volatile predicate again.
#[allow(clippy::too_many_arguments)]
fn select_candidates(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    table: &std::sync::Arc<TableDef>,
    partitions: &[trixdb_core::PartitionMeta],
    path: &AccessPath,
    frozen: Option<&FrozenReadView>,
    subqueries: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
    exprs: &WriteExprs,
    limit: Option<u64>,
) -> Result<Vec<trixdb_executor::LocatedRow>, DbError> {
    let predicate = exprs.predicate.as_ref();
    let mut rows = {
        let own_view;
        let view = match frozen {
            Some(frozen) => frozen,
            None => {
                own_view = FrozenReadView::capture(txn);
                &own_view
            }
        };
        env.lock_scan(view, table, partitions, path)?;
        // The scan applies a predicate that needs nothing but the row.
        let filter = predicate.filter(|_| subqueries.is_none());
        scan_table_rows(
            view,
            table,
            partitions,
            path,
            RowRead::all(&env.cancel).filter(filter),
        )?
    };
    // Ranges of row keys are disjoint and meet each row once; a secondary
    // index may not.
    if rows.len() > 1 && !path.yields_row_order() {
        let mut seen = std::collections::HashSet::with_capacity(rows.len());
        rows.retain(|row| seen.insert((row.partition, row.key.clone())));
    }
    if subqueries.is_some() || !exprs.selection_predicates.is_empty() {
        let mut kept = Vec::with_capacity(rows.len());
        for mut located in rows {
            let row = Row::new(std::mem::take(&mut located.values));
            let passed = match (predicate, &mut *subqueries) {
                (Some(predicate), Some(eval)) => {
                    eval.eval(txn, predicate, &row)?.truthy() == Some(true)
                }
                _ => true,
            };
            if passed && passes_selection_predicates(&exprs.selection_predicates, &row)? {
                located.values = row.values;
                kept.push(located);
            }
        }
        rows = kept;
    }
    if exprs.order_keys.is_empty() && limit.is_none() {
        return Ok(rows);
    }
    order_and_limit(
        rows,
        |located| Row::new(located.values.clone()),
        |expr, row| match &mut *subqueries {
            Some(eval) => eval.eval(txn, expr, row),
            None => expr.eval(row),
        },
        None,
        &exprs.order_keys,
        limit,
    )
}

pub fn update_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &dyn UpdatePlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(Vec<(u32, u64)>, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let binds = inputs.values;
    let returned = env.collector(source.returning_requested())?;
    let program = CompiledWrite::update(env.compiled, &env.lowering(config, inputs), source)?;
    if let Some(mysql) = env.mysql() {
        mysql.set_strict_write(mysql.modes.strict() && !program.ignore);
    }
    let frame = Frame::new(binds, config, Some(env.slots));
    if let CompiledWriteBody::Join { source, .. } = &program.body {
        let targets = program.instantiate_join(&frame)?;
        return update_join_tracked(
            txn,
            env,
            config,
            inputs,
            &program,
            source,
            targets,
            sequence_currval,
        );
    }
    let CompiledWriteBody::Single {
        target,
        access: access_template,
        ..
    } = &program.body
    else {
        unreachable!("join writes returned above");
    };
    let exprs = program.instantiate(&frame)?;
    let WriteExprs {
        assignments,
        predicate,
        returning,
        returning_names,
        row_checks,
        ..
    } = &*exprs;
    let has_subqueries = program.captures.is_some();
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&target.table);
    if let Some(names) = returning_names {
        env.describe_returning_bound(names, returning);
    }
    let mut writer = TableWriter::compiled(env, target.clone())?;
    writer.defer_uniqueness(config.semantics().deferred_uniqueness);

    let changed: Vec<usize> = assignments.iter().map(|(index, _)| *index).collect();

    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(target, access_template, predicate.as_ref(), &frame)?;
    let partitions = partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = has_subqueries.then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => env.subqueries(txn, &program.captures, frozen, config, inputs)?,
    };
    let rows = select_candidates(
        txn,
        env,
        &table,
        &partitions,
        &access.path,
        frozen.as_deref(),
        &mut subq_eval,
        &exprs,
        row_limit,
    )?;
    writer.before_statement(txn, TriggerEvent::Update, &changed)?;
    // Oracle evaluates every assignment against the old row; MySQL evaluates
    // them left to right, each seeing the ones before it.
    let sequential = config.semantics().sequential_assignment;
    let assigned: Vec<BoundExpr> = assignments.iter().map(|(_, expr)| expr.clone()).collect();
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
        let original = Row::new(old_values);
        let mut updated = original.clone();
        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
            storage,
            catalog,
            &assigned,
            sequence_currval,
        )?;
        for (column_idx, expr) in changed.iter().zip(&*materialized) {
            let source = if sequential { &updated } else { &original };
            let value = match &mut subq_eval {
                Some(eval) => eval.eval(txn, expr, source)?,
                None => expr.eval(source)?,
            };
            let data_type = &table.columns[*column_idx].data_type;
            let value = localize(value, data_type, config.time_zone_minutes())?;
            updated.values[*column_idx] =
                coerce_column(value, &table.columns[*column_idx], env.mysql())?;
        }
        let old_values = original.values;
        let mut new_values = updated.values;
        if new_values != old_values
            && let Some(mysql) = env.mysql()
        {
            let now = mysql.to_local(mysql.clock);
            for (idx, column) in table.columns.iter().enumerate() {
                if changed.contains(&idx) {
                    continue;
                }
                let updating = catalog
                    .column_extras(table.id, &column.name)
                    .is_some_and(|extra| extra.on_update_now);
                if !updating {
                    continue;
                }
                let value = localize(
                    Value::Timestamp(now),
                    &column.data_type,
                    config.time_zone_minutes(),
                )?;
                new_values[idx] = coerce_column(value, column, Some(mysql))?;
            }
        }
        if let Some(mysql) = env.mysql() {
            relax_mysql_nulls(&table, &mut new_values, mysql)?;
        }
        check_view_options(row_checks, &new_values)?;
        writer.observe_sequences(sequence_currval);
        let row_frame = program.ignore.then(|| txn.push_statement_frame());
        let updated = writer.update(
            txn,
            env,
            located.partition,
            &located.key,
            &old_values,
            new_values,
            &changed,
        );
        let stored = match updated {
            Ok(stored) => {
                if let Some(token) = row_frame {
                    txn.commit_statement_frame(token)?;
                }
                stored
            }
            Err(error) => {
                if let Some(token) = row_frame {
                    txn.rollback_statement_frame(token)?;
                }
                if program.ignore && ignorable_ignored_row_error(&error) {
                    note_ignored_row_error(env, &error);
                    continue;
                }
                return Err(error);
            }
        };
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
    let counts = DmlCounts {
        affected,
        matched,
        changed: changed_rows,
    };
    Ok((vec![(table.id, counts.affected)], counts))
}

pub fn delete_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &dyn DeletePlanSource,
) -> Result<(Vec<(u32, u64)>, DmlCounts), DbError> {
    let catalog = env.catalog;
    let cancel = &env.cancel;
    let binds = inputs.values;
    let returned = env.collector(source.returning_requested())?;
    let program = CompiledWrite::delete(env.compiled, &env.lowering(config, inputs), source)?;
    let frame = Frame::new(binds, config, Some(env.slots));
    if let CompiledWriteBody::Join { source, .. } = &program.body {
        let targets = program.instantiate_join(&frame)?;
        return delete_join_tracked(txn, env, config, inputs, source, targets);
    }
    let CompiledWriteBody::Single {
        target,
        access: access_template,
        ..
    } = &program.body
    else {
        unreachable!("join deletes returned above");
    };
    let exprs = program.instantiate(&frame)?;
    let WriteExprs {
        predicate,
        returning,
        returning_names,
        ..
    } = &*exprs;
    let has_subqueries = program.captures.is_some();
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&target.table);
    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(target, access_template, predicate.as_ref(), &frame)?;
    let partitions = partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = has_subqueries.then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => env.subqueries(txn, &program.captures, frozen, config, inputs)?,
    };
    let rows = select_candidates(
        txn,
        env,
        &table,
        &partitions,
        &access.path,
        frozen.as_deref(),
        &mut subq_eval,
        &exprs,
        row_limit,
    )?;
    if let Some(names) = returning_names {
        env.describe_returning_bound(names, returning);
    }
    let mut writer = TableWriter::compiled(env, target.clone())?;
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
    let counts = DmlCounts {
        affected,
        matched: affected,
        changed: affected,
    };
    Ok((vec![(writer.table().id, counts.affected)], counts))
}

/// The target table's physical column values inside one joined source row.
fn extract_join_target_row(
    row: &Row,
    columns: &[usize],
    width: usize,
) -> Result<Vec<Value>, DbError> {
    let mut values = Vec::with_capacity(width);
    for &position in columns {
        values.push(
            row.values
                .get(position)
                .cloned()
                .ok_or_else(|| DbError::Internal("joined row is narrower than its scope".into()))?,
        );
    }
    Ok(values)
}

/// Replace a target table's physical columns inside one joined source row.
fn set_join_target_columns(
    row: &mut [Value],
    columns: &[usize],
    values: &[Value],
) -> Result<(), DbError> {
    if values.len() != columns.len() {
        return Err(DbError::Internal("target image width mismatch".into()));
    }
    for (&position, value) in columns.iter().zip(values) {
        let slot = row
            .get_mut(position)
            .ok_or_else(|| DbError::Internal("joined row is narrower than its scope".into()))?;
        *slot = value.clone();
    }
    Ok(())
}

/// A null-extended outer-join row has no target row.
fn join_row_identity(table: &TableDef, row: &[Value]) -> Result<Option<Vec<u8>>, DbError> {
    let pk = table.pk_values(row);
    if pk.iter().any(Value::is_null) {
        return Ok(None);
    }
    row_key_for_pk_values(table, &pk).map(Some)
}

/// The partition of an existing row, from the row's partition column.
fn existing_row_partition(
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    table: &TableDef,
    row: &[Value],
) -> Result<Option<trixdb_core::PartitionId>, DbError> {
    let Some(spec) = &table.partition else {
        return Ok(Some(0));
    };
    let parts = crate::catalog::scan_partitions_visible(txn, catalog, table.id)?;
    match spec {
        trixdb_core::PartitionSpec::Interval { column_idx, .. } => {
            let Some(value) = row.get(*column_idx) else {
                return Ok(None);
            };
            let timestamp = trixdb_core::uuid_v7::interval_micros(value)?;
            Ok(
                trixdb_core::PartitionMeta::containing_timestamp(&parts, timestamp)
                    .map(|part| part.id),
            )
        }
        trixdb_core::PartitionSpec::Fixed { .. } => {
            let parts = table.partition_comparison_bounds(&parts)?;
            let row = table.partition_comparison_row(row)?;
            Ok(spec
                .route_sorted_fixed_key(&spec.key_values(&row)?, &parts)?
                .map(|partition| partition.id))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update_join_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    program: &CompiledWrite,
    source: &SourceQuery,
    targets: Vec<CompiledJoinTarget>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(Vec<(u32, u64)>, DmlCounts), DbError> {
    let catalog = env.catalog;
    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let (_headings, mut rows) =
        env.source_rows_with_locking(txn, &frozen, source, config, inputs, sequence_currval, true)?;
    let mut subq_eval = env.subqueries(txn, &program.captures, &frozen, config, inputs)?;
    let mut churn = Vec::with_capacity(targets.len());
    let mut total = DmlCounts {
        affected: 0,
        matched: 0,
        changed: 0,
    };
    for target_plan in targets {
        let CompiledJoinTarget {
            target,
            columns,
            assignments,
        } = target_plan;
        let table = std::sync::Arc::clone(&target.table);
        let changed: Vec<usize> = assignments.iter().map(|(index, _)| *index).collect();
        let mut writer = TableWriter::compiled(env, target)?;
        writer.defer_uniqueness(config.semantics().deferred_uniqueness);
        writer.before_statement(txn, TriggerEvent::Update, &changed)?;
        let mut processed: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
        let mut consumed = vec![false; rows.len()];
        let mut matched = 0u64;
        let mut changed_rows = 0u64;
        for row_index in 0..rows.len() {
            if consumed[row_index] {
                continue;
            }
            env.note_row(row_index);
            if row_index.is_multiple_of(256) {
                env.cancel.check()?;
                if row_index != 0 {
                    std::thread::yield_now();
                }
            }
            let extracted =
                extract_join_target_row(&rows[row_index], &columns, table.columns.len())?;
            let Some(identity) = join_row_identity(&table, &extracted)? else {
                consumed[row_index] = true;
                continue;
            };
            if !processed.insert(identity.clone()) {
                consumed[row_index] = true;
                continue;
            }
            let Some(partition) = existing_row_partition(txn, catalog, &table, &extracted)? else {
                consumed[row_index] = true;
                continue;
            };
            writer.lock_existing(txn, env, partition, &identity, &extracted)?;
            let Some(old_values) = writer.current_image(txn, partition, &identity, extracted)?
            else {
                consumed[row_index] = true;
                continue;
            };
            let mut eval_values = rows[row_index].values.clone();
            set_join_target_columns(&mut eval_values, &columns, &old_values)?;
            let mut eval_row = Row::new(eval_values);
            let mut new_values = old_values.clone();
            let exprs: Vec<BoundExpr> = assignments.iter().map(|(_, expr)| expr.clone()).collect();
            let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
                env.storage,
                catalog,
                &exprs,
                sequence_currval,
            )?;
            for ((column_idx, _), expr) in assignments.iter().zip(&*materialized) {
                let value = match &mut subq_eval {
                    Some(eval) => eval.eval(txn, expr, &eval_row)?,
                    None => expr.eval(&eval_row)?,
                };
                let data_type = &table.columns[*column_idx].data_type;
                let value = localize(value, data_type, config.time_zone_minutes())?;
                let coerced = coerce_column(value, &table.columns[*column_idx], env.mysql())?;
                new_values[*column_idx] = coerced.clone();
                eval_row.values[columns[*column_idx]] = coerced;
            }
            if new_values != old_values
                && let Some(mysql) = env.mysql()
            {
                let now = mysql.to_local(mysql.clock);
                for (idx, column) in table.columns.iter().enumerate() {
                    if changed.contains(&idx) {
                        continue;
                    }
                    let updating = catalog
                        .column_extras(table.id, &column.name)
                        .is_some_and(|extra| extra.on_update_now);
                    if !updating {
                        continue;
                    }
                    let value = localize(
                        Value::Timestamp(now),
                        &column.data_type,
                        config.time_zone_minutes(),
                    )?;
                    new_values[idx] = coerce_column(value, column, Some(mysql))?;
                }
            }
            if let Some(mysql) = env.mysql() {
                relax_mysql_nulls(&table, &mut new_values, mysql)?;
            }
            writer.observe_sequences(sequence_currval);
            // Every source row carrying this target identity, including
            // duplicate join matches, is consumed and sees the new image.
            let mut matching_rows = Vec::new();
            for (other_index, row) in rows.iter().enumerate() {
                let current = extract_join_target_row(row, &columns, table.columns.len())?;
                if join_row_identity(&table, &current)? == Some(identity.clone()) {
                    matching_rows.push(other_index);
                }
            }
            let row_frame = program.ignore.then(|| txn.push_statement_frame());
            let updated = writer.update(
                txn,
                env,
                partition,
                &identity,
                &old_values,
                new_values,
                &changed,
            );
            let stored = match updated {
                Ok(stored) => {
                    if let Some(token) = row_frame {
                        txn.commit_statement_frame(token)?;
                    }
                    stored
                }
                Err(error) => {
                    if let Some(token) = row_frame {
                        txn.rollback_statement_frame(token)?;
                    }
                    consumed[row_index] = true;
                    if program.ignore && ignorable_ignored_row_error(&error) {
                        note_ignored_row_error(env, &error);
                        continue;
                    }
                    return Err(error);
                }
            };
            // The joined source rows are one statement-start image: later
            // targets and duplicate join matches observe this row's new
            // values, while this target updates each identity once.
            for duplicate_index in matching_rows {
                consumed[duplicate_index] = true;
                set_join_target_columns(&mut rows[duplicate_index].values, &columns, &stored)?;
            }
            matched += 1;
            if stored != old_values {
                changed_rows += 1;
            }
        }
        env.clear_row();
        writer.finish(txn, env)?;
        writer.after_statement(txn, TriggerEvent::Update, &changed)?;
        let affected = if config.semantics().counts_changed_rows {
            changed_rows
        } else {
            matched
        };
        total.affected += affected;
        total.matched += matched;
        total.changed += changed_rows;
        churn.push((table.id, affected));
    }
    Ok((churn, total))
}

fn delete_join_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &SourceQuery,
    targets: Vec<CompiledJoinTarget>,
) -> Result<(Vec<(u32, u64)>, DmlCounts), DbError> {
    let catalog = env.catalog;
    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let mut sequences = trixdb_executor::seqproj::SequenceCurrval::new();
    let (_headings, rows) =
        env.source_rows_with_locking(txn, &frozen, source, config, inputs, &mut sequences, true)?;
    let mut churn = Vec::with_capacity(targets.len());
    let mut total = 0u64;
    for target_plan in targets {
        let CompiledJoinTarget {
            target, columns, ..
        } = target_plan;
        let table = std::sync::Arc::clone(&target.table);
        let mut writer = TableWriter::compiled(env, target)?;
        writer.defer_uniqueness(config.semantics().deferred_uniqueness);
        writer.before_statement(txn, TriggerEvent::Delete, &[])?;
        let mut processed: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
        let mut affected = 0u64;
        for (row_index, row) in rows.iter().enumerate() {
            env.note_row(row_index);
            if row_index.is_multiple_of(256) {
                env.cancel.check()?;
            }
            let extracted = extract_join_target_row(row, &columns, table.columns.len())?;
            let Some(identity) = join_row_identity(&table, &extracted)? else {
                continue;
            };
            if !processed.insert(identity.clone()) {
                continue;
            }
            let Some(partition) = existing_row_partition(txn, catalog, &table, &extracted)? else {
                continue;
            };
            writer.lock_existing(txn, env, partition, &identity, &extracted)?;
            let Some(old_values) = writer.current_image(txn, partition, &identity, extracted)?
            else {
                continue;
            };
            writer.delete(txn, partition, identity, &old_values)?;
            affected += 1;
        }
        env.clear_row();
        writer.finish(txn, env)?;
        writer.after_statement(txn, TriggerEvent::Delete, &[])?;
        total += affected;
        churn.push((table.id, affected));
    }
    Ok((
        churn,
        DmlCounts {
            affected: total,
            matched: total,
            changed: total,
        },
    ))
}

/// The row count of a bound `LIMIT`.
fn evaluate_limit(limit: Option<&BoundExpr>) -> Result<Option<u64>, DbError> {
    let Some(expr) = limit else {
        return Ok(None);
    };
    trixdb_ir::spec::row_count(&expr.eval(&Row::new(Vec::new()))?, "LIMIT").map(Some)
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

pub fn contains_subquery_marker<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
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
pub fn strip_subquery_conjuncts<'a>(expr: impl Into<ExprRef<'a>>) -> Option<BoundExpr> {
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

/// The default of one column, bound for a statement at `clock`.
fn compile_default(
    table: &TableDef,
    index: usize,
    lowering: &Lowering<'_>,
    clock: i64,
) -> Result<Option<ColumnDefault>, DbError> {
    let column = &table.columns[index];
    let Some(default_sql) = &column.default_sql else {
        return Ok(None);
    };
    let creation = column.default_creation.as_ref().unwrap_or(&table.creation);
    lowering
        .compiler
        .compile_column_default(
            lowering.catalog,
            table,
            index,
            default_sql,
            creation,
            lowering.config,
            clock,
        )
        .map_err(|fault| fault.condition)
        .and_then(|default| {
            let mut resolved = trixdb_executor::seqproj::resolve_dml_sequence_refs(
                vec![default.expr],
                lowering.catalog,
            )?;
            Ok(Some(ColumnDefault {
                expr: resolved.remove(0),
                fixed: default.fixed,
            }))
        })
        .map_err(|error| {
            lowering.notes.note_definition(
                format_args!("default of {}.{}", table.qualified_name(), column.name),
                default_sql,
                creation.dialect,
                error,
            )
        })
}

fn compile_insert_program_for_columns(
    table: std::sync::Arc<TableDef>,
    target_columns: Vec<usize>,
    lowering: &Lowering<'_>,
) -> Result<InsertProgram, DbError> {
    let catalog = lowering.catalog;
    // One instant for every default of this program.
    let clock = lowering.config.capture_runtime_frame().clock_micros;
    let defaults = (0..table.columns.len())
        .map(|index| compile_default(&table, index, lowering, clock))
        .collect::<Result<_, _>>()?;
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
    let virtuals = VirtualColumns::compile(catalog, &table, lowering.notes, lowering.compiler)?;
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
        identity: table
            .columns
            .iter()
            .position(|column| identity(column).is_some()),
        auto,
        generate_zero: lowering.config.dialect() != trixdb_core::Dialect::MySql
            || !lowering
                .config
                .mysql()
                .modes
                .has(trixdb_core::SqlModes::NO_AUTO_VALUE_ON_ZERO),
        offset_minutes: lowering.config.time_zone_minutes(),
        table,
        target_columns,
        defaults,
        needs_rowid,
        on_null,
        always,
        virtuals,
    })
}

/// For each source row, the key access its values give the ON condition on
/// the target, or `None` when some source row selects no key range and the
/// whole target has to be read. Only columns whose keys compare as their
/// values do are used: blank-padded text compares by its declared type, which
/// a literal would not carry.
fn merge_target_keys(
    on: &BoundExpr,
    table: &trixdb_catalog::TableDef,
    sources: &[&[Value]],
) -> Option<Vec<AccessPath>> {
    let width = table.columns.len();
    let mut columns = Vec::new();
    trixdb_ir::expr::collect_expr_columns(on.as_ref(), &mut columns);
    let exact = |column: &trixdb_catalog::ColumnDef| {
        let declared = column.declared.trim_start().as_bytes();
        let starts = |prefix: &str| {
            declared
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        };
        matches!(
            column.data_type,
            trixdb_core::DataType::Int64
                | trixdb_core::DataType::Decimal { .. }
                | trixdb_core::DataType::Varchar { .. }
                | trixdb_core::DataType::Date
                | trixdb_core::DataType::Timestamp { .. }
        ) && !starts("CHAR")
            && !starts("NCHAR")
    };
    if columns
        .iter()
        .filter(|column| **column < width)
        .any(|column| !exact(&table.columns[*column]))
    {
        return None;
    }
    fn with_source(
        expr: ExprRef<'_>,
        width: usize,
        source: &[Value],
    ) -> Result<BoundExpr, DbError> {
        if let ExprKind::Column { index, .. } = expr.node()
            && *index >= width
        {
            return Ok(BoundExpr::literal(
                source.get(*index - width).cloned().unwrap_or(Value::Null),
            ));
        }
        trixdb_ir::expr::map_bound_children(expr, |child| with_source(child, width, source))
    }
    // A comparison operand without columns has one value for this source row:
    // evaluated here, it is the literal key access needs. One that fails to
    // evaluate stays as it is, and its row reads the whole target.
    fn evaluated(expr: BoundExpr) -> BoundExpr {
        let ExprKind::Binary { left, op, right } = expr.node() else {
            return expr;
        };
        let operand = |side: ExprRef<'_>| {
            let mut columns = Vec::new();
            trixdb_ir::expr::collect_expr_columns(side, &mut columns);
            if !columns.is_empty() || matches!(side.node(), ExprKind::Literal(_)) {
                return side.to_expr();
            }
            match side.eval(&Row::new(Vec::new())) {
                Ok(value) => BoundExpr::literal(value),
                Err(_) => side.to_expr(),
            }
        };
        match op {
            trixdb_ir::BinaryOp::And => {
                BoundExpr::binary(evaluated(left.to_expr()), *op, evaluated(right.to_expr()))
            }
            op if op.comparison().is_some() => {
                BoundExpr::binary(operand(left), *op, operand(right))
            }
            _ => expr,
        }
    }
    // Comparisons joined by AND whose operands are a target column or read no
    // target column: such an operand is its value for the source row, which
    // is what folding and evaluating the filled condition would make of it.
    fn reads_target(expr: ExprRef<'_>, width: usize) -> bool {
        matches!(expr.node(), ExprKind::Column { index, .. } if *index < width)
            || expr
                .try_for_each_child(|child| {
                    if reads_target(child, width) {
                        Err(())
                    } else {
                        Ok(())
                    }
                })
                .is_err()
    }
    fn keyable(expr: ExprRef<'_>, width: usize) -> bool {
        let operand = |side: ExprRef<'_>| {
            matches!(side.node(), ExprKind::Column { index, .. } if *index < width)
                || !reads_target(side, width)
        };
        match expr.node() {
            ExprKind::Binary {
                left,
                op: trixdb_ir::BinaryOp::And,
                right,
            } => keyable(left, width) && keyable(right, width),
            ExprKind::Binary { left, op, right } if op.comparison().is_some() => {
                operand(left) && operand(right)
            }
            _ => false,
        }
    }
    fn keyed(expr: ExprRef<'_>, width: usize, row: &Row) -> Result<BoundExpr, DbError> {
        match expr.node() {
            ExprKind::Binary { left, op, right } => Ok(BoundExpr::binary(
                keyed(left, width, row)?,
                *op,
                keyed(right, width, row)?,
            )),
            ExprKind::Column { index, .. } if *index < width => Ok(expr.to_expr()),
            _ => expr.eval(row).map(BoundExpr::literal),
        }
    }
    let keyable = keyable(on.as_ref(), width);
    sources
        .iter()
        .map(|source| {
            let predicate = if keyable {
                let mut values = vec![Value::Null; width + source.len()];
                values[width..].clone_from_slice(source);
                keyed(on.as_ref(), width, &Row::new(values)).ok()?
            } else {
                evaluated(trixdb_ir::expr::fold_constants(
                    with_source(on.as_ref(), width, source).ok()?,
                ))
            };
            let path = trixdb_planner::access::choose_access(table, Some(&predicate), false);
            (!matches!(path, AccessPath::Full)).then_some(path)
        })
        .collect()
}

pub fn merge_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &dyn MergePlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let returned = env.collector(source.returning_requested())?;
    let lowering = env.lowering(config, inputs);
    let compiled = CompiledMerge::resolve(env.compiled, &lowering, source)?;
    let frame = Frame::new(inputs.values, config, Some(env.slots));
    let table = std::sync::Arc::clone(&compiled.target.table);
    let mut writer = TableWriter::compiled(env, compiled.target.clone())?;
    let returning = match compiled.returning(&frame)? {
        Some(bound) => {
            env.describe_returning_bound(&bound.names, &bound.exprs);
            bound.exprs
        }
        None => Vec::new(),
    };
    writer.defer_uniqueness(config.semantics().deferred_uniqueness);

    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let (headings, source_rows) = env.source_rows(
        txn,
        &frozen,
        &compiled.source.query,
        config,
        inputs,
        sequence_currval,
    )?;
    let target_width = table.columns.len();
    let MergeBody {
        on: on_cond,
        clauses,
        captures,
    } = compiled.body(&lowering, source, &headings, &frame)?;
    let mut subq_eval = env.subqueries(txn, &captures, &frozen, config, inputs)?;

    // Target rows as of statement start, and the source rows each one
    // matches through the ON condition.
    let partitions = partitions_for_scan(txn, env.catalog, &table, &[], None)?;
    let source_values: Vec<&[Value]> = source_rows
        .iter()
        .map(|row| row.values.as_slice())
        .collect();
    let keyed = if captures.is_none() {
        merge_target_keys(&on_cond, &table, &source_values)
    } else {
        None
    };
    let target_rows = match &keyed {
        // Only the rows each source row's keys select.
        Some(paths) => {
            let mut found: Vec<trixdb_executor::LocatedRow> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for path in paths {
                for row in scan_table_rows(
                    &frozen,
                    &table,
                    &partitions,
                    path,
                    RowRead::all(&env.cancel),
                )? {
                    if seen.insert((row.partition, row.key.clone())) {
                        found.push(row);
                    }
                }
            }
            // In the order a scan of the whole table visits them.
            let rank = |partition| partitions.iter().position(|meta| meta.id == partition);
            found.sort_by(|a, b| (rank(a.partition), &a.key).cmp(&(rank(b.partition), &b.key)));
            found
        }
        None => scan_table_rows(
            &frozen,
            &table,
            &partitions,
            &AccessPath::Full,
            RowRead::all(&env.cancel),
        )?,
    };

    // Join target_rows and source_rows via ON condition. A keyed read is only
    // a superset: the condition itself still decides every pair.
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
            if evaluate(txn, &mut subq_eval, &on_cond, &combined_row)?.truthy() == Some(true) {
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
            MergeClause::Update {
                assignments,
                delete,
                ..
            } => {
                events.push(TriggerEvent::Update);
                if delete.is_some() {
                    events.push(TriggerEvent::Delete);
                }
                assigned_columns.extend(assignments.iter().map(|(column, _)| *column));
            }
            MergeClause::Delete { .. } => events.push(TriggerEvent::Delete),
            MergeClause::Insert { .. } => events.push(TriggerEvent::Insert),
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
                    MergeClause::Update {
                        clause,
                        update,
                        delete,
                        assignments,
                    } => {
                        if !admits(txn, &mut subq_eval, clause, &combined_row)?
                            || !admits(txn, &mut subq_eval, update, &combined_row)?
                        {
                            continue;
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
                        for ((col_idx, _), expr) in assignments.iter().zip(&*materialized) {
                            let val = evaluate(txn, &mut subq_eval, expr, &combined_row)?;
                            let val = localize(
                                val,
                                &table.columns[*col_idx].data_type,
                                config.time_zone_minutes(),
                            )?;
                            new_values[*col_idx] =
                                coerce_column(val, &table.columns[*col_idx], env.mysql())?;
                        }

                        writer
                            .target
                            .virtuals
                            .apply(&table, &mut new_values, env.mysql())?;

                        // Check Oracle's UPDATE ... DELETE WHERE <pred> against updated target values.
                        let should_delete = delete.is_some() && {
                            let mut post = Vec::with_capacity(target_width + s_row.values.len());
                            post.extend_from_slice(&new_values);
                            post.extend_from_slice(&s_row.values);
                            admits(txn, &mut subq_eval, delete, &Row::new(post))?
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
                    MergeClause::Delete { clause } => {
                        if !admits(txn, &mut subq_eval, clause, &combined_row)? {
                            continue;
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
                    MergeClause::Insert { .. } => {}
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
            let MergeClause::Insert {
                clause: condition,
                insert,
                program,
                rows,
            } = clause
            else {
                continue;
            };
            if !admits(txn, &mut subq_eval, condition, &combined_row)?
                || !admits(txn, &mut subq_eval, insert, &combined_row)?
            {
                continue;
            }
            for cells in rows {
                let mut input = evaluate_cells(
                    txn,
                    env.storage,
                    env.catalog,
                    cells,
                    &combined_row,
                    sequence_currval,
                    &mut subq_eval,
                )?;
                let rowid = if program.needs_rowid {
                    Some(allocate_table_rowids(env.storage, table.id, 1)?)
                } else {
                    None
                };
                let mut new_row = program.prepare_row(
                    env.storage,
                    env.catalog,
                    &mut input,
                    rowid,
                    sequence_currval,
                    env.mysql(),
                    writer.triggers.is_some(),
                )?;
                writer.observe_sequences(sequence_currval);
                writer.before_insert(txn, &mut new_row, sequence_currval.generated_column())?;
                writer.insert(txn, env, &new_row)?;
                program.report_stored(&new_row, sequence_currval)?;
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

pub fn insert_all_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &dyn BindConfig,
    inputs: BindInputs<'_>,
    source: &dyn InsertAllPlanSource,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<MultiInsertOutcome, DbError> {
    let compiled = CompiledInsertAll::resolve(env.compiled)?;
    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let (headings, source_rows) = env.source_rows(
        txn,
        &frozen,
        source.source_query(),
        config,
        inputs,
        sequence_currval,
    )?;
    let frame = Frame::new(inputs.values, config, Some(env.slots));
    let InsertAllBody { plan, captures } =
        compiled.body(&env.lowering(config, inputs), source, &headings, &frame)?;
    let mut subq_eval = env.subqueries(txn, &captures, &frozen, config, inputs)?;

    // One writer per distinct target, opened in clause order before the
    // first source row so statement triggers fire once per table.
    let targets: Vec<&InsertAllTarget> = match &plan {
        InsertAllPlan::Unconditional(targets) => targets.iter().collect(),
        InsertAllPlan::Conditional { whens, elses, .. } => whens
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
            InsertAllPlan::Unconditional(targets) => {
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
            InsertAllPlan::Conditional {
                is_first,
                whens,
                elses,
            } => {
                let mut matched_any = false;
                for (cond, targets) in whens {
                    if evaluate(txn, &mut subq_eval, cond, source_row)?.truthy() == Some(true) {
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

    Ok((counts_by_table.into_iter().collect(), total_affected))
}

#[allow(clippy::too_many_arguments)]
fn emit_multi_into_row<'a>(
    txn: &mut Transaction,
    env: &WriteEnv<'a>,
    target: &InsertAllTarget,
    source_row: &Row,
    subq_eval: &mut Option<Box<dyn DmlSubqueryEval + '_>>,
    sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    writers: &mut std::collections::BTreeMap<u32, TableWriter<'a>>,
    counts_by_table: &mut std::collections::BTreeMap<u32, u64>,
    total_affected: &mut u64,
) -> Result<(), DbError> {
    let table = &target.program.table;
    let mut input = match &target.values {
        None => source_row
            .values
            .iter()
            .cloned()
            .map(InputCell::Supplied)
            .collect(),
        Some(cells) => evaluate_cells(
            txn,
            env.storage,
            env.catalog,
            cells,
            source_row,
            sequence_currval,
            subq_eval,
        )?,
    };
    let rowid = if target.program.needs_rowid {
        Some(allocate_table_rowids(env.storage, table.id, 1)?)
    } else {
        None
    };
    let writer = writers
        .get_mut(&table.id)
        .expect("opened before the first row");
    let mut new_row = target.program.prepare_row(
        env.storage,
        env.catalog,
        &mut input,
        rowid,
        sequence_currval,
        env.mysql(),
        writer.triggers.is_some(),
    )?;
    writer.observe_sequences(sequence_currval);
    writer.before_insert(txn, &mut new_row, sequence_currval.generated_column())?;
    writer.insert(txn, env, &new_row)?;
    target.program.report_stored(&new_row, sequence_currval)?;
    *counts_by_table.entry(table.id).or_insert(0) += 1;
    *total_affected += 1;
    Ok(())
}
