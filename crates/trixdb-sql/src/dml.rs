//! INSERT, UPDATE, and DELETE execution.

use crate::CatalogScope;
use crate::config::CreationContextExt as _;
use sqlparser::ast::{
    AssignmentTarget, Delete, Expr, FromTable, Insert, Merge, MergeAction, MergeClauseKind,
    MergeInsertKind, ObjectName, Query, SelectItem, SetExpr, Statement, TableFactor, TableObject,
    TableWithJoins, Update,
};
use sqlparser::dialect::{Dialect as SqlpDialect, MySqlDialect, OracleDialect};
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;
use trixdb_core::{ColumnMeta, DbError, NotNullColumn, Row, Value};
use trixdb_storage::FrozenReadView;
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{ColumnDef, DefinitionKey, DeleteRule, IdentityGeneration, TableDef, allocate_table_rowids};
use crate::config::LanguageState;
use crate::mutation_program::{ProgramSlot, WriteExprs, WriteProgram};
use crate::expr::{Binder, ScalarSubqueryCapture};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::{Scope, ScopeColumn};
use crate::ident::normalize_ident;
use crate::parser::parse_statement;
use crate::plsql::{TriggerEvent, TriggerTiming};
use crate::planner::{
    ReadContext, analyze_query_column_usage, collect_planned_maybe_deferred, object_name_parts,
    resolve_schema_name,
};
use crate::rowstore::find_or_create_partition;
use trixdb_executor::{partitions_for_scan, scan_table_rows};
use trixdb_ir::access::AccessPath;
use trixdb_planner::access::AccessTemplate;
use trixdb_executor::{
    publish_visible_row as write_row_and_indexes_visible,
    remove_visible_row as delete_row_and_indexes,
};
use crate::values::{coerce_column, localize};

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
    pub(crate) triggers: Option<&'a dyn crate::trigger::TriggerDriver>,
    /// The statement's own slot for the zero-based row a multi-row loop is
    /// processing. `None` for nested trigger statements, whose inner rows are
    /// not rows of the statement the client sent.
    pub(crate) fault_row: Option<&'a std::cell::Cell<Option<u64>>>,
    /// The rights the statement runs with: what stored functions called from
    /// its expressions, subqueries and source queries run under.
    pub(crate) rights: std::sync::Arc<crate::rights::RightsContext>,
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

    /// Head the `RETURNING` columns: the alias, else the expression text.
    fn describe_returning(&self, items: &[SelectItem], exprs: &[BoundExpr]) {
        *self.returning_schema.borrow_mut() = items
            .iter()
            .zip(exprs)
            .map(|(item, expr)| {
                let name = match item {
                    SelectItem::ExprWithAlias { alias, .. } => alias.value.clone(),
                    other => other.to_string(),
                };
                ColumnMeta::new(name.to_ascii_uppercase(), expr.data_type(), true)
            })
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
        trixdb_executor::rewrite_visible_payload(
            txn,
            partition,
            key.to_vec(),
            new_values,
        )?;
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
    triggers: Option<crate::trigger::TableTriggers<'a>>,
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
        output: &crate::rights::FunctionOutput,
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
        Self::compiled(env, CompiledTarget::compile(env.catalog, table, &env.rights.output)?)
    }

    fn compiled(env: &WriteEnv<'a>, target: CompiledTarget) -> Result<Self, DbError> {
        Ok(Self {
            constraints: crate::constraints::Statement::bound(
                env.catalog,
                std::sync::Arc::clone(&target.table),
                std::sync::Arc::clone(&target.constraints),
            ),
            triggers: crate::trigger::TableTriggers::for_table(
                env.triggers,
                env.catalog,
                &target.table,
            )?,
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
    fn store_deferred(
        &mut self,
        txn: &mut Transaction,
        env: &WriteEnv<'_>,
    ) -> Result<(), DbError> {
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
    pub(crate) fn observe_sequences(&self, currval: &mut crate::seqproj::SequenceCurrval) {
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
                if key.columns.iter().any(|slot| old[*slot] != row.values[*slot]) {
                    continue;
                }
                match key.on_delete {
                    DeleteRule::SetNull => writer.set_null(
                        txn,
                        env,
                        row.partition,
                        &row.key,
                        &old,
                        &key.columns,
                    )?,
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
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    row: Vec<ValuesCell>,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<Vec<InputCell>, DbError> {
    let exprs: Vec<BoundExpr> = row
        .iter()
        .filter_map(|cell| match cell {
            ValuesCell::Expr(expr) => Some(expr.clone()),
            ValuesCell::Default => None,
        })
        .collect();
    let materialized =
        crate::seqproj::allocate_for_row_exprs(storage, catalog, &exprs, sequence_currval)?;
    let empty = Row::new(Vec::new());
    let mut values = materialized.iter();
    row.iter()
        .map(|cell| match cell {
            ValuesCell::Default => Ok(InputCell::DefaultKeyword),
            ValuesCell::Expr(_) => {
                let expr = values.next().expect("one materialized per expr");
                Ok(InputCell::Supplied(expr.eval(&empty)?))
            }
        })
        .collect()
}

pub(crate) fn insert_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    insert: &Insert,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    let returned = env.collector(insert.returning.is_some())?;
    let program = InsertProgram::compile(catalog, config, insert, &env.rights.output)?;
    let table = std::sync::Arc::clone(&program.table);
    let target_columns = &program.target_columns;
    let input_rows = insert_input_rows(
        txn,
        storage,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
        sequence_currval,
        env.cancel.clone(),
        env.rights.clone(),
    )?;
    // VALUES expressions evaluate in the row loop, so sequence references
    // allocate once per row, in row order, before that row's triggers (Q2.2).
    // INSERT SELECT rows arrive already evaluated by the deferred projection of
    // their source query.
    let rows: Vec<PendingRow> = match input_rows {
        InsertInputRows::Values(rows) => rows.into_iter().map(PendingRow::Cells).collect(),
        InsertInputRows::Exprs(rows) => rows.into_iter().map(PendingRow::Exprs).collect(),
    };

    let needs_rowid = program.needs_rowid;
    let first_rowid = if needs_rowid && !rows.is_empty() {
        Some(
            allocate_table_rowids(
                storage,
                table.id,
                u64::try_from(rows.len())
                    .map_err(|_| DbError::Internal("insert row count overflow".into()))?,
            )?,
        )
    } else {
        None
    };

    let upsert = crate::upsert::compile(insert, &table, config, inputs)?;
    let returning = match &insert.returning {
        None => Vec::new(),
        Some(items) => {
            let mut binder = Binder::new(binds, config, layout);
            let bound = bind_returning(&mut binder, &table.scope(None), Some(items))?;
            env.describe_returning(items, &bound);
            bound
        }
    };
    let mut writer = TableWriter::new(env, std::sync::Arc::clone(&table))?;
    writer.before_statement(txn, TriggerEvent::Insert, &[])?;
    let mut affected = 0u64;
    // Duplicates `ON DUPLICATE KEY UPDATE` left as they were: found, not changed.
    let mut unchanged = 0u64;
    for (row_number, input) in rows.into_iter().enumerate() {
        // Cooperative cancellation + executor fairness in long batches (G):
        // the loop body is effectively synchronous — its awaits resolve
        // immediately — so without an explicit yield a large batch starves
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
            PendingRow::Exprs(row) => values_row(storage, catalog, row, sequence_currval)?,
        };
        let mut row = program
            .prepare_row(storage, catalog, &input, rowid, sequence_currval)?;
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
                    if matches!(upsert, crate::upsert::Upsert::Ignore) {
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
        output: &crate::rights::FunctionOutput,
    ) -> Result<Self, DbError> {
        if catalog.table_extras(table.id).is_none() {
            return Ok(Self(Default::default()));
        }
        // (slot, expression text, the context it was stored in)
        let stored: Vec<(usize, &str, crate::config::CreationContext)> = table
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
        let bound = crate::definitions::bound_table_expressions(catalog, key, table, text, || {
            let scope = table.scope(None);
            stored
                .iter()
                .map(|(index, sql, creation)| {
                    let config = creation.binding_config();
                    let key = DefinitionKey::Generated {
                        table: table.id,
                        version: table.definition_version,
                        column: *index,
                    };
                    let mut binder =
                        Binder::new(&[], &config, crate::params::BindLayout::empty());
                    let bound = crate::definitions::column_expression(catalog, key, sql, &config)
                        .and_then(|expr| binder.bind(&expr, &scope))
                        .map_err(|error| {
                            crate::definitions::note_definition(
                                output,
                                format_args!(
                                    "generated column {}.{}",
                                    table.qualified_name(),
                                    table.columns[*index].name
                                ),
                                sql,
                                config.dialect,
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
fn check_assignable(
    catalog: &crate::catalog::CatalogState,
    table: &TableDef,
    virtuals: &VirtualColumns,
    column: usize,
) -> Result<(), DbError> {
    if virtuals.contains(column) {
        return Err(DbError::Rule(trixdb_core::Rule::VirtualColumnWrite(trixdb_core::WriteKind::Update)));
    }
    if catalog
        .column_identity(table.id, &table.columns[column].name)
        .is_some_and(|identity| identity.generation == IdentityGeneration::Always)
    {
        return Err(DbError::Rule(trixdb_core::Rule::IdentityAlwaysWrite(trixdb_core::WriteKind::Update)));
    }
    Ok(())
}

impl InsertProgram {
    pub(crate) fn compile(
        catalog: &crate::catalog::CatalogState,
        config: &LanguageState,
        insert: &Insert,
        output: &crate::rights::FunctionOutput,
    ) -> Result<Self, DbError> {
        if insert.overwrite
            || insert.partitioned.is_some()
            || !insert.after_columns.is_empty()
            || insert.output.is_some()
            || !insert.assignments.is_empty()
            || insert.multi_table_insert_type.is_some()
            || !insert.multi_table_into_clauses.is_empty()
            || !insert.multi_table_when_clauses.is_empty()
            || insert.multi_table_else_clause.is_some()
        {
            return Err(DbError::Unsupported(
                "unsupported INSERT form for embedded Oracle v1".into(),
            ));
        }
        let TableObject::TableName(table_name) = &insert.table else {
            return Err(DbError::Unsupported(
                "INSERT into table functions/subqueries is not supported".into(),
            ));
        };
        let parts = object_name_parts(table_name, config)?;
        let (schema, name) = resolve_schema_name(&parts, config);
        let (schema, name) = catalog.resolve_object_name(&schema, &name);
        if catalog.table(&schema, &name).is_none() && catalog.view(&schema, &name).is_some() {
            return Err(DbError::Unsupported(
                "DML through views is not supported".into(),
            ));
        }
        let table = catalog
            .table(&schema, &name)
            .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
        let target_columns = insert_target_columns(&table, insert, config)?;
        let mut program = compile_insert_program_for_columns(
            table,
            target_columns,
            catalog,
            config,
            output,
        )?;
        program.offset_minutes = config.time_zone_minutes;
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
        sequence_currval: &mut crate::seqproj::SequenceCurrval,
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
        sequence_currval: &mut crate::seqproj::SequenceCurrval,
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
                return Err(DbError::Rule(trixdb_core::Rule::VirtualColumnWrite(trixdb_core::WriteKind::Insert)));
            }
            if supplied.is_some() && self.always[index] {
                return Err(DbError::Rule(trixdb_core::Rule::IdentityAlwaysWrite(trixdb_core::WriteKind::Insert)));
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
                        let materialized = crate::seqproj::allocate_for_row_exprs(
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

fn insert_target_columns(
    table: &TableDef,
    insert: &Insert,
    config: &LanguageState,
) -> Result<Vec<usize>, DbError> {
    if insert.columns.is_empty() {
        return Ok(table
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| !column.hidden)
            .map(|(index, _)| index)
            .collect());
    }
    let mut out = Vec::with_capacity(insert.columns.len());
    for object in &insert.columns {
        let parts = object_name_parts(object, config)?;
        let Some(name) = parts.last() else {
            return Err(DbError::Syntax("empty INSERT column name".into()));
        };
        let index = table
            .column_index(name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        if out.contains(&index) {
            return Err(DbError::DuplicateColumn(name.clone()));
        }
        out.push(index);
    }
    Ok(out)
}

/// One cell of an INSERT VALUES row: either the DEFAULT keyword or a bound
/// value expression. Expressions stay unevaluated until the per-row async
/// boundary so sequence references allocate exactly once per row (Q2.2).
pub enum ValuesCell {
    Default,
    Expr(trixdb_ir::expr::BoundExpr),
}

pub enum InsertInputRows {
    Exprs(Vec<Vec<ValuesCell>>),
    Values(Vec<Vec<InputCell>>),
}

#[allow(clippy::too_many_arguments)]
fn insert_input_rows(
    txn: &Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    insert: &Insert,
    width: usize,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
    cancel: trixdb_core::cancel::Cancel,
    rights: std::sync::Arc<crate::rights::RightsContext>,
) -> Result<InsertInputRows, DbError> {
    let Some(source) = &insert.source else {
        if width == 0 {
            return Ok(InsertInputRows::Values(vec![Vec::new()]));
        }
        return Err(DbError::Syntax("INSERT requires a source query".into()));
    };
    match source.body.as_ref() {
        SetExpr::Values(values)
            if source.order_by.is_none()
                && source.limit_clause.is_none()
                && source.fetch.is_none() =>
        {
            let mut binder = Binder::new(binds, config, layout);
            binder.allow_sequence_refs = true;
            let empty_scope = trixdb_ir::Scope::default();
            let mut rows = Vec::with_capacity(values.rows.len());
            for row in &values.rows {
                if row.content.len() != width {
                    return Err(insert_arity_error(row.content.len(), width));
                }
                let mut cells = Vec::with_capacity(width);
                for expr in &row.content {
                    // sqlparser surfaces the DEFAULT keyword as a bare
                    // identifier; in Oracle `DEFAULT` is reserved and can
                    // never be a column reference, so the keyword meaning is
                    // unambiguous in this scope-free position.
                    if let Expr::Identifier(ident) = expr
                        && ident.quote_style.is_none()
                        && ident.value.eq_ignore_ascii_case("DEFAULT")
                    {
                        cells.push(ValuesCell::Default);
                        continue;
                    }
                    cells.push(ValuesCell::Expr(binder.bind(expr, &empty_scope)?));
                }
                rows.push(cells);
            }
            // Resolve sequence catalog identities once per statement, not per
            // row.
            let rows = rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|cell| match cell {
                            ValuesCell::Default => Ok(ValuesCell::Default),
                            ValuesCell::Expr(expr) => Ok(ValuesCell::Expr(
                                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                                    .into_iter()
                                    .next()
                                    .expect("one in one out"),
                            )),
                        })
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            Ok(InsertInputRows::Exprs(rows))
        }
        _ => {
            let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = ReadContext {
                txn,
                frozen: &frozen,
                catalog,
                config,
                binds,
                layout,
                partition_trace: None,
                explain_only: false,
                instr: None,
                view_path: &[],
                cancel,
                subquery_outer: None,
                outer_used_out: None,
                storage: Some(storage.clone()),
                catalog_pin: Some(std::sync::Arc::new(catalog.with_security_of(catalog))),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: rights.clone(),
                slots: None,
            };
            let (schema, rows, deferred) = collect_planned_maybe_deferred(source, &ctx)?;
            if schema.len() != width {
                return Err(insert_arity_error(schema.len(), width));
            }
            let rows = match deferred {
                Some(deferred) => {
                    crate::seqproj::evaluate_deferred_projection(
                        storage,
                        catalog,
                        &deferred,
                        rows,
                        sequence_currval,
                    )?
                }
                None => rows,
            };
            Ok(InsertInputRows::Values(
                rows.into_iter()
                    .map(|row| row.values.into_iter().map(InputCell::Supplied).collect())
                    .collect(),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_default_expr(sql: &str, config: &LanguageState) -> Result<Expr, DbError> {
    let parsed = parse_statement(&format!("SELECT {sql}"), config.dialect)?;
    let Statement::Query(query) = parsed.statement else {
        return Err(DbError::Internal("default did not parse as a query".into()));
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(DbError::Internal("default did not parse as SELECT".into()));
    };
    // A MySQL heading pin wraps the expression in an alias.
    let Some(SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
        select.projection.first()
    else {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    };
    if select.projection.len() != 1 {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    }
    Ok(expr.clone())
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

/// Bind the items of `RETURNING` over the written table.
fn bind_returning(
    binder: &mut Binder<'_>,
    scope: &trixdb_ir::Scope,
    items: Option<&[SelectItem]>,
) -> Result<Vec<BoundExpr>, DbError> {
    items
        .unwrap_or_default()
        .iter()
        .map(|item| match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                binder.bind(expr, scope)
            }
            _ => Err(DbError::Unsupported("RETURNING takes expressions".into())),
        })
        .collect()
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

fn compile_update(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    update: &Update,
    deferred: bool,
    output: &crate::rights::FunctionOutput,
) -> Result<(WriteProgram, bool), DbError> {
    let (table, scope) = single_write_table(&update.table, catalog, config)?;
    let target = CompiledTarget::compile(catalog, std::sync::Arc::new(table), output)?;
    let table = std::sync::Arc::clone(&target.table);
    let mut binder = Binder::new(inputs.values, config, inputs.layout);
    binder.defer_binds = deferred;
    binder.capture_bind_slots = deferred;
    binder.allow_sequence_refs = true;
    binder.allow_scalar_subqueries = true;
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = object_name_parts(object, config)?;
        let name = parts.last().cloned().unwrap_or_default();
        let column_idx = table
            .column_index(&name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        check_assignable(catalog, &table, &target.virtuals, column_idx)?;
        let expr = binder.bind(&assignment.value, &scope)?;
        assignments.push((column_idx, expr));
    }
    binder.allow_sequence_refs = false;
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let (order_keys, limit) =
        bind_order_limit(&mut binder, &scope, &update.order_by, update.limit.as_ref())?;
    binder.allow_scalar_subqueries = false;
    let returning = bind_returning(&mut binder, &scope, update.returning.as_deref())?;
    let captures = std::mem::take(&mut binder.scalar_subqueries);
    // Resolve sequence identities in assignment values once.
    let assignments = assignments
        .into_iter()
        .map(|(column_idx, expr)| {
            Ok::<(usize, trixdb_ir::expr::BoundExpr), DbError>((
                column_idx,
                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out"),
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let reusable = !binder.template_uncacheable;
    let access = compile_write_access(&target.table, predicate.as_ref());
    let exprs = WriteExprs {
        assignments,
        predicate,
        order_keys,
        limit,
        returning,
    };
    Ok((
        WriteProgram {
            target,
            captures,
            exprs,
            access,
        },
        reusable,
    ))
}

fn compile_delete(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    delete: &Delete,
    deferred: bool,
    output: &crate::rights::FunctionOutput,
) -> Result<(WriteProgram, bool), DbError> {
    let tables = match &delete.from {
        FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
    };
    if tables.len() != 1 {
        return Err(DbError::Unsupported(
            "multi-table DELETE is not supported".into(),
        ));
    }
    let (table, scope) = single_write_table(&tables[0], catalog, config)?;
    let target = CompiledTarget::compile(catalog, std::sync::Arc::new(table), output)?;
    let mut binder = Binder::new(inputs.values, config, inputs.layout);
    binder.defer_binds = deferred;
    binder.capture_bind_slots = deferred;
    binder.allow_scalar_subqueries = true;
    let predicate = delete
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let (order_keys, limit) =
        bind_order_limit(&mut binder, &scope, &delete.order_by, delete.limit.as_ref())?;
    binder.allow_scalar_subqueries = false;
    let returning = bind_returning(&mut binder, &scope, delete.returning.as_deref())?;
    let captures = std::mem::take(&mut binder.scalar_subqueries);
    let reusable = !binder.template_uncacheable;
    let access = compile_write_access(&target.table, predicate.as_ref());
    let exprs = WriteExprs {
        assignments: Vec::new(),
        predicate,
        order_keys,
        limit,
        returning,
    };
    Ok((
        WriteProgram {
            target,
            captures,
            exprs,
            access,
        },
        reusable,
    ))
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
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    update: &Update,
    slot: &ProgramSlot,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    if update.from.is_some()
        || update.output.is_some()
        || update.or.is_some()
        || (config.dialect != trixdb_core::Dialect::MySql
            && (!update.order_by.is_empty() || update.limit.is_some()))
    {
        return Err(DbError::Unsupported(
            "unsupported UPDATE form for embedded Oracle v1".into(),
        ));
    }
    let returned = env.collector(update.returning.is_some())?;
    let program = slot.resolve(env.engine_id, catalog, config, |deferred| {
        compile_update(catalog, config, inputs, update, deferred, &env.rights.output)
    })?;
    let exprs = program.instantiate(binds, config, env.slots)?;
    let WriteExprs {
        assignments,
        predicate,
        order_keys,
        returning,
        ..
    } = &*exprs;
    let captures = &program.captures;
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&program.target.table);
    if let Some(items) = &update.returning {
        env.describe_returning(items, returning);
    }
    let mut writer = TableWriter::compiled(env, program.target.clone())?;
    writer.defer_uniqueness(config.dialect == trixdb_core::Dialect::Oracle);

    let changed: Vec<usize> = assignments.iter().map(|(index, _)| *index).collect();

    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(predicate.as_ref(), binds, config, env.slots)?;
    let partitions =
        partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = (!captures.is_empty())
        .then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => Some(DmlSubqueryEval::new(
            captures,
            txn,
            frozen,
            catalog,
            Some(storage),
            config,
            binds,
            layout,
            &env.cancel,
            env.rights.clone(),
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
        let materialized =
            crate::seqproj::allocate_for_row_exprs(storage, catalog, &exprs, sequence_currval)?;
        for ((column_idx, _), expr) in assignments.iter().zip(&materialized) {
            // Oracle evaluates all assignments against the old row (parallel
            // semantics); MySQL single-table UPDATE is left-to-right.
            let source = if config.dialect == trixdb_core::Dialect::MySql {
                &eval_row
            } else {
                &original
            };
            let value = match &mut subq_eval {
                Some(eval) => eval.eval(txn, expr, source)?,
                None => expr.eval(source)?,
            };
            let data_type = &table.columns[*column_idx].data_type;
            let value = localize(value, data_type, config.time_zone_minutes)?;
            let coerced = coerce_column(value, &table.columns[*column_idx])?;
            new_values[*column_idx] = coerced.clone();
            if config.dialect == trixdb_core::Dialect::MySql {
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
    let affected = if config.dialect == trixdb_core::Dialect::MySql {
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
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    delete: &Delete,
    slot: &ProgramSlot,
) -> Result<(u32, DmlCounts), DbError> {
    let catalog = env.catalog;
    let cancel = &env.cancel;
    let binds = inputs.values;
    let layout = inputs.layout;
    if delete.output.is_some()
        || delete.using.is_some()
        || (config.dialect != trixdb_core::Dialect::MySql
            && (!delete.order_by.is_empty() || delete.limit.is_some()))
        || !delete.tables.is_empty()
    {
        return Err(DbError::Unsupported(
            "unsupported DELETE form for embedded Oracle v1".into(),
        ));
    }
    let returned = env.collector(delete.returning.is_some())?;
    let program = slot.resolve(env.engine_id, catalog, config, |deferred| {
        compile_delete(catalog, config, inputs, delete, deferred, &env.rights.output)
    })?;
    let exprs = program.instantiate(binds, config, env.slots)?;
    let WriteExprs {
        predicate,
        order_keys,
        returning,
        ..
    } = &*exprs;
    let captures = &program.captures;
    let row_limit = evaluate_limit(exprs.limit.as_ref())?;
    let table = std::sync::Arc::clone(&program.target.table);
    // Access-path hint only: the scan narrows candidates, it does not filter
    // them, so the full predicate is still evaluated below.
    let access = program.access(predicate.as_ref(), binds, config, env.slots)?;
    let partitions =
        partitions_for_scan(txn, catalog, &table, &access.partition_bounds, None)?;
    // Only subqueries keep a view alive across the writes below: a live view
    // makes the first write copy the transaction's write buffer.
    let frozen = (!captures.is_empty())
        .then(|| std::sync::Arc::new(FrozenReadView::capture(txn)));
    let mut subq_eval = match &frozen {
        None => None,
        Some(frozen) => Some(DmlSubqueryEval::new(
            captures,
            txn,
            frozen,
            catalog,
            Some(env.storage),
            config,
            binds,
            layout,
            cancel,
            env.rights.clone(),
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
        let scanned = scan_table_rows(
            view,
            &table,
            &partitions,
            &access.path,
            None,
            None,
            cancel,
        )?;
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
    if let Some(items) = &delete.returning {
        env.describe_returning(items, returning);
    }
    let mut writer = TableWriter::compiled(env, program.target.clone())?;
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

/// Bind the `ORDER BY` keys and `LIMIT` of a MySQL `UPDATE`/`DELETE`.
#[allow(clippy::type_complexity)]
fn bind_order_limit(
    binder: &mut Binder<'_>,
    scope: &trixdb_ir::Scope,
    order_by: &[sqlparser::ast::OrderByExpr],
    limit: Option<&sqlparser::ast::Expr>,
) -> Result<(Vec<(trixdb_ir::expr::BoundExpr, bool)>, Option<BoundExpr>), DbError> {
    let mut keys = Vec::new();
    for order in order_by {
        keys.push((binder.bind(&order.expr, scope)?, order.options.asc == Some(false)));
    }
    let limit = limit.map(|expr| binder.bind(expr, scope)).transpose()?;
    Ok((keys, limit))
}

/// The row count of a bound `LIMIT`.
fn evaluate_limit(limit: Option<&BoundExpr>) -> Result<Option<u64>, DbError> {
    let Some(expr) = limit else {
        return Ok(None);
    };
    match expr.eval(&Row::new(Vec::new()))? {
        Value::Int64(n) if n >= 0 => Ok(Some(n as u64)),
        _ => Err(DbError::Syntax("LIMIT must be a non-negative integer".into())),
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

fn single_write_table(
    table: &TableWithJoins,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
) -> Result<(TableDef, trixdb_ir::Scope), DbError> {
    if !table.joins.is_empty() {
        return Err(DbError::Unsupported(
            "joined UPDATE/DELETE targets are not supported".into(),
        ));
    }
    let TableFactor::Table { name, alias, .. } = &table.relation else {
        return Err(DbError::Unsupported(
            "UPDATE/DELETE target must be a base table".into(),
        ));
    };
    let parts = object_name_parts(name, config)?;
    let (schema, table_name) = resolve_schema_name(&parts, config);
    let written = table_name.clone();
    let (schema, table_name) = catalog.resolve_object_name(&schema, &table_name);
    if catalog.table(&schema, &table_name).is_none() && catalog.view(&schema, &table_name).is_some()
    {
        return Err(DbError::Unsupported(
            "DML through views is not supported".into(),
        ));
    }
    let table = catalog
        .table(&schema, &table_name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{table_name}")))?;
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, config.dialect))
        .unwrap_or(written);
    Ok((table.as_ref().clone(), table.scope(Some(qualifier))))
}

fn insert_arity_error(found: usize, expected: usize) -> DbError {
    DbError::ColumnCountMismatch { found, expected }
}

fn contains_subquery_marker(expr: &BoundExpr) -> bool {
    match expr {
        BoundExpr::ScalarSubquery { .. } | BoundExpr::ScalarSubqueryEval { .. } => true,
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Outer { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::SequenceRef { .. } => false,
        BoundExpr::AggregateRef(_) => false,
        BoundExpr::Unary { expr, .. }
        | BoundExpr::IsNull { expr, .. }
        | BoundExpr::IsBool { expr, .. }
        | BoundExpr::Cast { expr, .. } => contains_subquery_marker(expr),
        BoundExpr::Binary { left, right, .. } => {
            contains_subquery_marker(left) || contains_subquery_marker(right)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => {
            contains_subquery_marker(expr)
                || contains_subquery_marker(low)
                || contains_subquery_marker(high)
        }
        BoundExpr::InList { expr, list, .. } => {
            contains_subquery_marker(expr) || list.iter().any(contains_subquery_marker)
        }
        BoundExpr::InSubquery { .. } => true,
        BoundExpr::Like { expr, pattern, .. } => {
            contains_subquery_marker(expr) || contains_subquery_marker(pattern)
        }
        BoundExpr::Scalar { args, .. } => args.iter().any(contains_subquery_marker),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            operand.as_deref().is_some_and(contains_subquery_marker)
                || conditions.iter().any(|(c, r)| {
                    contains_subquery_marker(c) || contains_subquery_marker(r)
                })
                || else_result
                    .as_deref()
                    .is_some_and(contains_subquery_marker)
        }
        BoundExpr::Aggregate(spec) => spec.inputs().any(contains_subquery_marker),
    }
}

/// The part of a predicate that can steer an access path before subqueries
/// have run.
pub(crate) fn strip_subquery_conjuncts(expr: &BoundExpr) -> Option<BoundExpr> {
    match expr {
        BoundExpr::Binary {
            left,
            op: trixdb_ir::BinaryOp::And,
            right,
        } => match (
            strip_subquery_conjuncts(left),
            strip_subquery_conjuncts(right),
        ) {
            (Some(l), Some(r)) => Some(BoundExpr::Binary {
                left: Box::new(l),
                op: trixdb_ir::BinaryOp::And,
                right: Box::new(r),
            }),
            (Some(l), None) => Some(l),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        },
        other if contains_subquery_marker(other) => None,
        other => Some(other.clone()),
    }
}

/// Demand-driven subquery evaluator for DML (`UPDATE`/`DELETE`/`MERGE`).
/// Reuses the statement transaction and a pre-mutation frozen read view so
/// subqueries observe statement-start consistency without needing a side txn.
struct DmlSubqueryEval<'a> {
    specs: Vec<std::sync::Arc<crate::subquery_runner::ScalarSubquerySpec>>,
    frozen: &'a std::sync::Arc<FrozenReadView>,
    catalog_pin: std::sync::Arc<crate::catalog::CatalogState>,
    storage: Option<&'a Storage>,
    config: &'a LanguageState,
    binds: &'a [Value],
    layout: &'a crate::params::BindLayout,
    cancel: &'a trixdb_core::cancel::Cancel,
    rights: std::sync::Arc<crate::rights::RightsContext>,
    scalar_cache: Vec<Option<Value>>,
    list_cache: Vec<Option<Vec<Value>>>,
}

impl<'a> DmlSubqueryEval<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        captures: &[ScalarSubqueryCapture],
        probe_txn: &Transaction,
        frozen: &'a std::sync::Arc<FrozenReadView>,
        catalog: &'a crate::catalog::CatalogState,
        storage: Option<&'a Storage>,
        config: &'a LanguageState,
        binds: &'a [Value],
        layout: &'a crate::params::BindLayout,
        cancel: &'a trixdb_core::cancel::Cancel,
        rights: std::sync::Arc<crate::rights::RightsContext>,
    ) -> Result<Self, DbError> {
        let catalog_pin = std::sync::Arc::new(catalog.with_security_of(catalog));
        let mut specs = Vec::with_capacity(captures.len());
        let generation = catalog.generation();
        for capture in captures {
            if let Some(spec) = capture.compiled.spec(generation) {
                specs.push(spec);
                continue;
            }
            let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probe_ctx = ReadContext {
                txn: probe_txn,
                frozen,
                catalog,
                config,
                binds,
                layout,
                partition_trace: None,
                explain_only: true,
                view_path: &[],
                instr: None,
                cancel: cancel.clone(),
                subquery_outer: Some((capture.outer_scope.clone(), None)),
                outer_used_out: Some(used_outer.clone()),
                storage: storage.cloned(),
                catalog_pin: Some(catalog_pin.clone()),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: rights.clone(),
                slots: None,
            };
            let usage = analyze_query_column_usage(&capture.query, config.dialect);
            let probe_logical = crate::planner::bind::bind_query(&capture.query, &probe_ctx, &usage)?;
            // The probe already reported any bind error.
            let program = crate::planner::QueryProgram::compile_body(&capture.query, &probe_ctx, &usage)
                .ok()
                .flatten()
                .map(std::sync::Arc::new);
            let probe_schema = probe_logical.output_schema;
            if !capture.first_row_only && probe_schema.len() != 1 {
                return Err(DbError::SubqueryTooManyColumns {
                    found: probe_schema.len(),
                });
            }
            let data_type = probe_schema[0].data_type.clone();
            let correlated = used_outer.load(std::sync::atomic::Ordering::Relaxed);
            let simple_plan = if capture.list {
                None
            } else {
                program
                    .as_ref()
                    .and_then(|program| program.direct_subquery())
                    .map(std::sync::Arc::new)
            };
            let spec = std::sync::Arc::new(crate::subquery_runner::ScalarSubquerySpec {
                routine: None,
                query: (*capture.query).clone(),
                outer_scope: capture.outer_scope.clone(),
                data_type,
                correlated,
                first_row_only: capture.first_row_only,
                list: capture.list,
                column_usage: usage,
                program,
                simple_plan,
            });
            capture.compiled.keep_spec(generation, &spec);
            specs.push(spec);
        }
        let n = specs.len();
        Ok(Self {
            specs,
            frozen,
            catalog_pin,
            storage,
            config,
            binds,
            layout,
            cancel,
            rights,
            scalar_cache: vec![None; n],
            list_cache: vec![None; n],
        })
    }

    fn eval_scalar(
        &mut self,
        txn: &Transaction,
        slot: usize,
        row: &Row,
    ) -> Result<Value, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.scalar_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let val = if let Some(simple) = &spec.simple_plan
            && simple.catalog_generation == self.catalog_pin.generation()
        {
            let row_limit = Some(if spec.first_row_only { 1 } else { 2 });
            let (_, rows) = crate::planner::direct::execute_with_outer(
                simple,
                txn,
                self.frozen,
                &self.catalog_pin,
                self.config,
                self.binds,
                Some(&row.values[..outer_len]),
                row_limit,
                self.cancel,
            )?;
            match rows.len() {
                0 => Value::Null,
                1 => {
                    if spec.first_row_only {
                        Value::Int64(1)
                    } else {
                        rows.into_iter()
                            .next()
                            .and_then(|r| r.values.into_iter().next())
                            .unwrap_or(Value::Null)
                    }
                }
                _ if spec.first_row_only => Value::Int64(1),
                _ => return Err(DbError::SingleRowSubqueryMultiRow),
            }
        } else {
            let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
            let ctx = ReadContext {
                txn,
                frozen: self.frozen,
                catalog: &self.catalog_pin,
                config: self.config,
                binds: self.binds,
                layout: self.layout,
                partition_trace: None,
                explain_only: false,
                view_path: &[],
                instr: None,
                cancel: self.cancel.clone(),
                subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
                outer_used_out: None,
                storage: self.storage.cloned(),
                catalog_pin: Some(self.catalog_pin.clone()),
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: self.rights.clone(),
                slots: None,
            };
            let planned = spec.open(&ctx)?;
            let mut exec = planned.exec;
            let first = exec.next_row()?;
            if let Some(first_row) = first {
                if spec.first_row_only {
                    Value::Int64(1)
                } else if exec.next_row()?.is_some() {
                    return Err(DbError::SingleRowSubqueryMultiRow);
                } else {
                    first_row.values.into_iter().next().unwrap_or(Value::Null)
                }
            } else {
                Value::Null
            }
        };
        if !self.specs[slot].correlated {
            self.scalar_cache[slot] = Some(val.clone());
        }
        Ok(val)
    }

    fn eval_list(
        &mut self,
        txn: &Transaction,
        slot: usize,
        row: &Row,
    ) -> Result<Vec<Value>, DbError> {
        let spec = &self.specs[slot];
        if !spec.correlated
            && let Some(cached) = &self.list_cache[slot]
        {
            return Ok(cached.clone());
        }
        let outer_len = spec.outer_scope.columns.len().min(row.values.len());
        let outer_values = std::sync::Arc::new(row.values[..outer_len].to_vec());
        let ctx = ReadContext {
            txn,
            frozen: self.frozen,
            catalog: &self.catalog_pin,
            config: self.config,
            binds: self.binds,
            layout: self.layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.cancel.clone(),
            subquery_outer: Some((spec.outer_scope.clone(), Some(outer_values))),
            outer_used_out: None,
            storage: self.storage.cloned(),
            catalog_pin: Some(self.catalog_pin.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: self.rights.clone(),
            slots: None,
        };
        let planned = spec.open(&ctx)?;
        let mut limits = trixdb_executor::operators::OperatorLimits::new(
            self.cancel.clone(),
            self.config.operator_budget_bytes,
        );
        let mut exec = planned.exec;
        let mut values = Vec::new();
        while let Some(r) = exec.next_row()? {
            limits.poll_cancel(values.len() as u64)?;
            limits.charge_workspace(trixdb_executor::operators::estimate_row_bytes(&r), "IN subquery")?;
            values.push(r.values.into_iter().next().unwrap_or(Value::Null));
        }
        if !self.specs[slot].correlated {
            self.list_cache[slot] = Some(values.clone());
        }
        Ok(values)
    }

    fn eval(&mut self, txn: &Transaction, expr: &BoundExpr, row: &Row) -> Result<Value, DbError> {
        if !contains_subquery_marker(expr) {
            return expr.eval(row);
        }
        match expr {
            BoundExpr::ScalarSubquery { slot, .. } => self.eval_scalar(txn, *slot, row),
            BoundExpr::IsNull { expr, negated } => {
                let value = self.eval(txn, expr, row)?;
                Ok(Value::Bool(if *negated {
                    !value.is_null()
                } else {
                    value.is_null()
                }))
            }
            BoundExpr::InSubquery {
                expr: needle_expr,
                list,
                negated,
            } => {
                let BoundExpr::ScalarSubquery { slot, .. } = list.as_ref() else {
                    return Err(DbError::Internal("IN subquery marker expected".into()));
                };
                let candidates = self.eval_list(txn, *slot, row)?;
                if candidates.is_empty() {
                    return Ok(Value::Bool(*negated));
                }
                let needle = self.eval(txn, needle_expr, row)?;
                let mut saw_null = needle.is_null();
                for candidate in &candidates {
                    match trixdb_ir::expr::compare_sql_values(&needle, candidate)? {
                        Some(std::cmp::Ordering::Equal) => return Ok(Value::Bool(!*negated)),
                        None => saw_null = true,
                        _ => {}
                    }
                }
                Ok(if saw_null {
                    Value::Null
                } else {
                    Value::Bool(*negated)
                })
            }
            BoundExpr::Binary {
                left,
                op: trixdb_ir::BinaryOp::And,
                right,
            } => {
                let l = self.eval(txn, left, row)?;
                if l.truthy() == Some(false) {
                    return Ok(Value::Bool(false));
                }
                let r = self.eval(txn, right, row)?;
                match (l.truthy(), r.truthy()) {
                    (Some(true), Some(true)) => Ok(Value::Bool(true)),
                    (Some(false), _) | (_, Some(false)) => Ok(Value::Bool(false)),
                    _ => Ok(Value::Null),
                }
            }
            BoundExpr::Binary {
                left,
                op: trixdb_ir::BinaryOp::Or,
                right,
            } => {
                let l = self.eval(txn, left, row)?;
                if l.truthy() == Some(true) {
                    return Ok(Value::Bool(true));
                }
                let r = self.eval(txn, right, row)?;
                match (l.truthy(), r.truthy()) {
                    (Some(true), _) | (_, Some(true)) => Ok(Value::Bool(true)),
                    (Some(false), Some(false)) => Ok(Value::Bool(false)),
                    _ => Ok(Value::Null),
                }
            }
            BoundExpr::Case {
                operand,
                conditions,
                else_result,
            } => {
                let lhs = operand
                    .as_ref()
                    .map(|op| self.eval(txn, op, row))
                    .transpose()?;
                for (cond, res) in conditions {
                    let matched = match &lhs {
                        Some(l) => {
                            let rhs = self.eval(txn, cond, row)?;
                            trixdb_ir::expr::compare_sql_values(l, &rhs)?
                                == Some(std::cmp::Ordering::Equal)
                        }
                        None => self.eval(txn, cond, row)?.truthy() == Some(true),
                    };
                    if matched {
                        return self.eval(txn, res, row);
                    }
                }
                match else_result {
                    Some(e) => self.eval(txn, e, row),
                    None => Ok(Value::Null),
                }
            }
            other => {
                let rewritten = self.substitute_subqueries(txn, other.clone(), row)?;
                rewritten.eval(row)
            }
        }
    }

    fn substitute_subqueries(
        &mut self,
        txn: &Transaction,
        expr: BoundExpr,
        row: &Row,
    ) -> Result<BoundExpr, DbError> {
        if !contains_subquery_marker(&expr) {
            return Ok(expr);
        }
        match expr {
            BoundExpr::ScalarSubquery { slot, .. } => {
                let val = self.eval_scalar(txn, slot, row)?;
                Ok(BoundExpr::Literal(val))
            }
            BoundExpr::InSubquery {
                expr: needle,
                list,
                negated,
            } => {
                let BoundExpr::ScalarSubquery { slot, .. } = *list else {
                    return Err(DbError::Internal("IN subquery marker expected".into()));
                };
                let needle = self.substitute_subqueries(txn, *needle, row)?;
                let vals = self.eval_list(txn, slot, row)?;
                Ok(BoundExpr::InList {
                    expr: Box::new(needle),
                    list: vals.into_iter().map(BoundExpr::Literal).collect(),
                    negated,
                })
            }
            BoundExpr::Unary { op, expr } => Ok(BoundExpr::Unary {
                op,
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
            }),
            BoundExpr::Binary { left, op, right } => Ok(BoundExpr::Binary {
                left: Box::new(self.substitute_subqueries(txn, *left, row)?),
                op,
                right: Box::new(self.substitute_subqueries(txn, *right, row)?),
            }),
            BoundExpr::IsNull { expr, negated } => Ok(BoundExpr::IsNull {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                negated,
            }),
            BoundExpr::IsBool {
                expr,
                value,
                negated,
            } => Ok(BoundExpr::IsBool {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                value,
                negated,
            }),
            BoundExpr::Between {
                expr,
                negated,
                low,
                high,
            } => Ok(BoundExpr::Between {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                negated,
                low: Box::new(self.substitute_subqueries(txn, *low, row)?),
                high: Box::new(self.substitute_subqueries(txn, *high, row)?),
            }),
            BoundExpr::InList {
                expr,
                list,
                negated,
            } => Ok(BoundExpr::InList {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                list: list
                    .into_iter()
                    .map(|item| self.substitute_subqueries(txn, item, row))
                    .collect::<Result<Vec<_>, _>>()?,
                negated,
            }),
            BoundExpr::Like {
                expr,
                negated,
                pattern,
                case_insensitive,
                escape_char,
            } => Ok(BoundExpr::Like {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                negated,
                pattern: Box::new(self.substitute_subqueries(txn, *pattern, row)?),
                case_insensitive,
                escape_char,
            }),
            BoundExpr::Scalar { func, args } => Ok(BoundExpr::Scalar {
                func,
                args: args
                    .into_iter()
                    .map(|arg| self.substitute_subqueries(txn, arg, row))
                    .collect::<Result<Vec<_>, _>>()?,
            }),
            BoundExpr::Cast { expr, data_type } => Ok(BoundExpr::Cast {
                expr: Box::new(self.substitute_subqueries(txn, *expr, row)?),
                data_type,
            }),
            BoundExpr::Case {
                operand,
                conditions,
                else_result,
            } => Ok(BoundExpr::Case {
                operand: operand
                    .map(|o| self.substitute_subqueries(txn, *o, row).map(Box::new))
                    .transpose()?,
                conditions: conditions
                    .into_iter()
                    .map(|(c, r)| {
                        Ok((
                            self.substitute_subqueries(txn, c, row)?,
                            self.substitute_subqueries(txn, r, row)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, DbError>>()?,
                else_result: else_result
                    .map(|e| self.substitute_subqueries(txn, *e, row).map(Box::new))
                    .transpose()?,
            }),
            other => Ok(other),
        }
    }
}

fn compile_insert_program_for_columns(
    table: std::sync::Arc<TableDef>,
    target_columns: Vec<usize>,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    output: &crate::rights::FunctionOutput,
) -> Result<InsertProgram, DbError> {
    let mut defaults = Vec::with_capacity(table.columns.len());
    // One instant for every default of this program.
    let clock = trixdb_core::datetime::now_micros();
    for (index, column) in table.columns.iter().enumerate() {
        if let Some(default_sql) = &column.default_sql {
            let mut creation_config = column
                .default_creation
                .as_ref()
                .unwrap_or(&table.creation)
                .caller_binding_config(config);
            // An identity default is the engine's own `NEXTVAL` reference.
            if catalog.column_identity(table.id, &column.name).is_some() {
                creation_config.dialect = trixdb_core::Dialect::Oracle;
            }
            let bound = crate::definitions::bound_default(
                catalog,
                &table,
                index,
                default_sql,
                &creation_config,
            )
            .and_then(|template| {
                crate::definitions::instantiate_default(&template, &creation_config, clock)
            })
            .and_then(|bound| {
                crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)
            })
            .map_err(|error| {
                crate::definitions::note_definition(
                    output,
                    format_args!("default of {}.{}", table.qualified_name(), column.name),
                    default_sql,
                    creation_config.dialect,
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
    let auto = table.columns.iter().enumerate().find_map(|(index, column)| {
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

fn resolve_target_columns(
    table: &TableDef,
    column_names: &[ObjectName],
    config: &LanguageState,
) -> Result<Vec<usize>, DbError> {
    if column_names.is_empty() {
        return Ok(table
            .columns
            .iter()
            .enumerate()
            .filter_map(|(idx, col)| (!col.hidden).then_some(idx))
            .collect());
    }
    let mut out = Vec::with_capacity(column_names.len());
    let mut seen = std::collections::HashSet::with_capacity(column_names.len());
    for col_obj in column_names {
        let parts = object_name_parts(col_obj, config)?;
        let col_name = parts.last().cloned().unwrap_or_default();
        let idx = table
            .column_index(&col_name)
            .filter(|i| !table.columns[*i].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        if !seen.insert(idx) {
            return Err(DbError::DuplicateColumn(col_name.clone()));
        }
        out.push(idx);
    }
    Ok(out)
}

fn resolve_table_by_name(
    name: &ObjectName,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
) -> Result<std::sync::Arc<TableDef>, DbError> {
    let parts = object_name_parts(name, config)?;
    let (schema, table_name) = resolve_schema_name(&parts, config);
    let (schema, table_name) = catalog.resolve_object_name(&schema, &table_name);
    if catalog.table(&schema, &table_name).is_none() && catalog.view(&schema, &table_name).is_some()
    {
        return Err(DbError::Unsupported(
            "DML through views is not supported".into(),
        ));
    }
    catalog
        .table(&schema, &table_name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{table_name}")))
}

/// Columns, rows and qualifier of a materialized `MERGE` source.
type MergeSource = (Vec<ColumnMeta>, Vec<Row>, Option<String>);

#[allow(clippy::too_many_arguments)]
fn materialize_merge_source(
    source: &TableFactor,
    txn: &Transaction,
    storage: &Storage,
    frozen: &std::sync::Arc<FrozenReadView>,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
    cancel: &trixdb_core::cancel::Cancel,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
) -> Result<MergeSource, DbError> {
    let dummy_parsed = parse_statement("SELECT * FROM DUAL", config.dialect)?;
    let Statement::Query(mut dummy_query) = dummy_parsed.statement else {
        return Err(DbError::Internal("synthetic MERGE source query failed".into()));
    };
    let SetExpr::Select(select) = dummy_query.body.as_mut() else {
        return Err(DbError::Internal("synthetic MERGE source SELECT failed".into()));
    };
    select.from = vec![TableWithJoins {
        relation: source.clone(),
        joins: Vec::new(),
    }];

    let src_qualifier = match source {
        TableFactor::Table { name, alias, .. } => {
            if let Some(a) = alias {
                Some(normalize_ident(&a.name, config.dialect))
            } else {
                object_name_parts(name, config)
                    .ok()
                    .and_then(|p| p.last().cloned())
            }
        }
        TableFactor::Derived { alias, .. } => alias
            .as_ref()
            .map(|a| normalize_ident(&a.name, config.dialect)),
        _ => None,
    };

    let ctx = ReadContext {
        txn,
        frozen,
        catalog,
        config,
        binds: inputs.values,
        layout: inputs.layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: None,
        catalog_pin: None,
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: std::sync::Arc::clone(rights),
        slots: None,
    };
    let (schema, rows, deferred) = collect_planned_maybe_deferred(&dummy_query, &ctx)?;
    let rows = match deferred {
        Some(deferred) => crate::seqproj::evaluate_deferred_projection(
            storage,
            catalog,
            &deferred,
            rows,
            sequence_currval,
        )?,
        None => rows,
    };
    Ok((schema, rows, src_qualifier))
}

pub(crate) fn merge_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &LanguageState,
    inputs: crate::params::BindInputs<'_>,
    merge: &Merge,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<(u32, DmlCounts), DbError> {
    if merge.clauses.is_empty() {
        return Err(DbError::Syntax("MERGE requires a WHEN clause".into()));
    }
    let returning_items: Option<&[SelectItem]> = match &merge.output {
        None => None,
        Some(sqlparser::ast::OutputClause::Returning { select_items, .. }) => Some(select_items),
        Some(_) => {
            return Err(DbError::Unsupported("MERGE OUTPUT clause is not supported".into()));
        }
    };
    let returned = env.collector(returning_items.is_some())?;
    let TableFactor::Table {
        name: target_name,
        alias: target_alias,
        ..
    } = &merge.table
    else {
        return Err(DbError::Unsupported(
            "MERGE target must be a base table".into(),
        ));
    };
    let table_arc = resolve_table_by_name(target_name, env.catalog, config)?;
    let table = table_arc.as_ref().clone();
    let mut writer = TableWriter::new(env, table_arc.clone())?;
    let target_qualifier = target_alias
        .as_ref()
        .map(|a| normalize_ident(&a.name, config.dialect))
        .unwrap_or_else(|| table.name.clone());
    let target_scope = table.scope(Some(target_qualifier));
    // `RETURNING` reads the written target row only.
    let returning = {
        let mut binder = Binder::new(inputs.values, config, inputs.layout);
        bind_returning(&mut binder, &target_scope, returning_items)?
    };
    if let Some(items) = returning_items {
        env.describe_returning(items, &returning);
    }
    writer.defer_uniqueness(config.dialect == trixdb_core::Dialect::Oracle);

    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let (source_schema, source_rows, source_qualifier) = materialize_merge_source(
        &merge.source,
        txn,
        env.storage,
        &frozen,
        env.catalog,
        config,
        inputs,
        sequence_currval,
        &env.cancel,
        &env.rights,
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
    let combined_scope = target_scope.merge(&source_scope);
    let target_width = target_scope.columns.len();

    let mut binder = Binder::new(inputs.values, config, inputs.layout);
    binder.allow_sequence_refs = true;
    binder.allow_scalar_subqueries = true;
    let on_cond = binder.bind(&merge.on, &combined_scope)?;
    let on_columns: std::collections::HashSet<usize> = {
        let mut columns = std::collections::HashSet::new();
        let _ = sqlparser::ast::visit_expressions(&merge.on, |expr| {
            let parts = match expr {
                Expr::Identifier(ident) => std::slice::from_ref(ident),
                Expr::CompoundIdentifier(parts) => parts.as_slice(),
                _ => return std::ops::ControlFlow::<()>::Continue(()),
            };
            if let Some((column, qualifiers)) = parts.split_last() {
                let qualifier = qualifiers
                    .last()
                    .map(|part| normalize_ident(part, config.dialect));
                if let Ok(index) = combined_scope.resolve(
                    qualifier.as_deref(),
                    &normalize_ident(column, config.dialect),
                ) && index < target_width
                {
                    columns.insert(index);
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        columns
    };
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

    let mut clauses = Vec::with_capacity(merge.clauses.len());
    for clause in &merge.clauses {
        let clause_pred = clause
            .predicate
            .as_ref()
            .map(|p| binder.bind(p, &combined_scope))
            .transpose()?;
        match (&clause.clause_kind, &clause.action) {
            (MergeClauseKind::Matched, MergeAction::Update(upd)) => {
                let mut assignments = Vec::with_capacity(upd.assignments.len());
                for assignment in &upd.assignments {
                    let AssignmentTarget::ColumnName(object) = &assignment.target else {
                        return Err(DbError::Unsupported(
                            "tuple MERGE UPDATE assignments are not supported".into(),
                        ));
                    };
                    let parts = object_name_parts(object, config)?;
                    let col_name = parts.last().cloned().unwrap_or_default();
                    let col_idx = table
                        .column_index(&col_name)
                        .filter(|i| !table.columns[*i].hidden)
                        .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
                    if on_columns.contains(&col_idx) {
                        return Err(DbError::Rule(trixdb_core::Rule::MergeUpdatesJoinColumn(col_name.to_string())));
                    }
                    check_assignable(env.catalog, &table, &writer.target.virtuals, col_idx)?;
                    let expr = binder.bind(&assignment.value, &combined_scope)?;
                    let expr =
                        crate::seqproj::resolve_dml_sequence_refs(vec![expr], env.catalog)?
                            .into_iter()
                            .next()
                            .expect("one in one out");
                    assignments.push((col_idx, expr));
                }
                let update_pred = upd
                    .update_predicate
                    .as_ref()
                    .map(|p| binder.bind(p, &combined_scope))
                    .transpose()?;
                let delete_pred = upd
                    .delete_predicate
                    .as_ref()
                    .map(|p| binder.bind(p, &combined_scope))
                    .transpose()?;
                clauses.push(BoundMergeClause::MatchedUpdate {
                    clause_pred,
                    update_pred,
                    delete_pred,
                    assignments,
                });
            }
            (MergeClauseKind::Matched, MergeAction::Delete { .. }) => {
                clauses.push(BoundMergeClause::MatchedDelete { clause_pred });
            }
            (
                MergeClauseKind::NotMatched | MergeClauseKind::NotMatchedByTarget,
                MergeAction::Insert(ins),
            ) => {
                let target_cols = resolve_target_columns(&table, &ins.columns, config)?;
                let program = compile_insert_program_for_columns(
                    table_arc.clone(),
                    target_cols,
                    env.catalog,
                    config,
                    &env.rights.output,
                )?;
                let MergeInsertKind::Values(values) = &ins.kind else {
                    return Err(DbError::Unsupported(
                        "MERGE INSERT ROW syntax is not supported".into(),
                    ));
                };
                let mut values_rows = Vec::with_capacity(values.rows.len());
                for vrow in &values.rows {
                    if vrow.content.len() != program.target_columns.len() {
                        return Err(insert_arity_error(
                            vrow.content.len(),
                            program.target_columns.len(),
                        ));
                    }
                    let mut cells = Vec::with_capacity(vrow.content.len());
                    for expr in &vrow.content {
                        if let Expr::Identifier(ident) = expr
                            && ident.quote_style.is_none()
                            && ident.value.eq_ignore_ascii_case("DEFAULT")
                        {
                            cells.push(ValuesCell::Default);
                            continue;
                        }
                        let bound = binder.bind(expr, &combined_scope)?;
                        let bound = crate::seqproj::resolve_dml_sequence_refs(
                            vec![bound],
                            env.catalog,
                        )?
                        .into_iter()
                        .next()
                        .expect("one in one out");
                        cells.push(ValuesCell::Expr(bound));
                    }
                    values_rows.push(cells);
                }
                let insert_pred = ins
                    .insert_predicate
                    .as_ref()
                    .map(|p| binder.bind(p, &combined_scope))
                    .transpose()?;
                clauses.push(BoundMergeClause::NotMatchedInsert {
                    clause_pred,
                    insert_pred,
                    program,
                    values_rows,
                });
            }
            _ => {
                return Err(DbError::Unsupported(
                    "unsupported MERGE WHEN clause".into(),
                ));
            }
        }
    }
    binder.allow_sequence_refs = false;
    binder.allow_scalar_subqueries = false;
    let captures = std::mem::take(&mut binder.scalar_subqueries);
    let mut subq_eval = if captures.is_empty() {
        None
    } else {
        Some(DmlSubqueryEval::new(
            &captures,
            txn,
            &frozen,
            env.catalog,
            Some(env.storage),
            config,
            inputs.values,
            inputs.layout,
            &env.cancel,
            env.rights.clone(),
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
    let events: Vec<TriggerEvent> = [TriggerEvent::Insert, TriggerEvent::Update, TriggerEvent::Delete]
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
                    let materialized = crate::seqproj::allocate_for_row_exprs(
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
                            config.time_zone_minutes,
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
                let materialized = crate::seqproj::allocate_for_row_exprs(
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

struct MultiTableIntoAst {
    table: ObjectName,
    columns: Vec<ObjectName>,
    values: Option<Vec<Expr>>,
}

struct MultiTableWhenAst {
    condition: Expr,
    into_clauses: Vec<MultiTableIntoAst>,
}

enum MultiTableInsertAst {
    Unconditional {
        into_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
    Conditional {
        is_first: bool,
        when_clauses: Vec<MultiTableWhenAst>,
        else_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
}

fn parse_multi_table_into_clause(parser: &mut Parser<'_>) -> Result<MultiTableIntoAst, DbError> {
    parser
        .expect_keyword(Keyword::INTO)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let table = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let mut columns = Vec::new();
    if parser.consume_token(&Token::LParen) {
        let idents = parser
            .parse_comma_separated(|p| p.parse_identifier())
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        parser
            .expect_token(&Token::RParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        columns = idents
            .into_iter()
            .map(|ident| ObjectName::from(vec![ident]))
            .collect();
    }
    let values = if parser.parse_keyword(Keyword::VALUES) {
        parser
            .expect_token(&Token::LParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        let exprs = parser
            .parse_comma_separated(Parser::parse_expr)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        parser
            .expect_token(&Token::RParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        Some(exprs)
    } else {
        None
    };
    Ok(MultiTableIntoAst {
        table,
        columns,
        values,
    })
}

fn parse_multi_table_insert_all(
    sql: &str,
    dialect: trixdb_core::Dialect,
) -> Result<Option<(MultiTableInsertAst, crate::params::BindLayout)>, DbError> {
    let scanned = crate::params::scan_statement(sql, dialect)?;
    let mut non_ws = scanned
        .tokens
        .iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_)));
    let Some(first) = non_ws.next() else {
        return Ok(None);
    };
    let Some(second) = non_ws.next() else {
        return Ok(None);
    };
    let is_insert = matches!(&first.token, Token::Word(w) if w.keyword == Keyword::INSERT);
    let is_all_or_first = matches!(
        &second.token,
        Token::Word(w) if w.keyword == Keyword::ALL || w.keyword == Keyword::FIRST
    );
    if !is_insert || !is_all_or_first {
        return Ok(None);
    }

    let dialect_impl: Box<dyn SqlpDialect> = match dialect {
        trixdb_core::Dialect::Oracle => Box::new(OracleDialect {}),
        trixdb_core::Dialect::MySql => Box::new(MySqlDialect {}),
    };
    let mut parser =
        Parser::new(dialect_impl.as_ref()).with_tokens_with_locations(scanned.tokens);
    parser
        .expect_keyword(Keyword::INSERT)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let is_first = if parser.parse_keyword(Keyword::FIRST) {
        true
    } else {
        parser
            .expect_keyword(Keyword::ALL)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        false
    };

    let ast = if parser.peek_keyword(Keyword::WHEN) {
        let mut when_clauses = Vec::new();
        while parser.parse_keyword(Keyword::WHEN) {
            let condition = parser
                .parse_expr()
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            parser
                .expect_keyword(Keyword::THEN)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            let mut into_clauses = Vec::new();
            while parser.peek_keyword(Keyword::INTO) {
                into_clauses.push(parse_multi_table_into_clause(&mut parser)?);
            }
            if into_clauses.is_empty() {
                return Err(DbError::Syntax(
                    "INSERT ALL/FIRST WHEN clause requires at least one INTO clause".into(),
                ));
            }
            when_clauses.push(MultiTableWhenAst {
                condition,
                into_clauses,
            });
        }
        let mut else_clauses = Vec::new();
        if parser.parse_keyword(Keyword::ELSE) {
            while parser.peek_keyword(Keyword::INTO) {
                else_clauses.push(parse_multi_table_into_clause(&mut parser)?);
            }
            if else_clauses.is_empty() {
                return Err(DbError::Syntax(
                    "INSERT ALL/FIRST ELSE clause requires at least one INTO clause".into(),
                ));
            }
        }
        let source = parser
            .parse_query()
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        MultiTableInsertAst::Conditional {
            is_first,
            when_clauses,
            else_clauses,
            source,
        }
    } else {
        if is_first {
            return Err(DbError::Syntax(
                "INSERT FIRST requires at least one WHEN clause".into(),
            ));
        }
        let mut into_clauses = Vec::new();
        while parser.peek_keyword(Keyword::INTO) {
            into_clauses.push(parse_multi_table_into_clause(&mut parser)?);
        }
        if into_clauses.is_empty() {
            return Err(DbError::Syntax(
                "INSERT ALL requires at least one INTO clause".into(),
            ));
        }
        let source = parser
            .parse_query()
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        }
    };

    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(DbError::Syntax(format!(
            "unexpected trailing token in multi-table INSERT: {}",
            parser.peek_token()
        )));
    }
    Ok(Some((ast, scanned.layout)))
}

/// The bind layout of `sql` when it is a multitable insert.
pub(crate) fn scan_insert_all(
    sql: &str,
    dialect: trixdb_core::Dialect,
) -> Result<Option<crate::params::BindLayout>, DbError> {
    Ok(parse_multi_table_insert_all(sql, dialect)?.map(|(_, layout)| layout))
}

/// The tables a multitable insert writes and the relations it reads.
pub(crate) fn insert_all_objects(
    sql: &str,
    dialect: trixdb_core::Dialect,
) -> Result<(Vec<ObjectName>, Vec<ObjectName>), DbError> {
    let Some((ast, _)) = parse_multi_table_insert_all(sql, dialect)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut targets = Vec::new();
    let mut sources = Vec::new();
    let mut read = |name: &ObjectName| {
        sources.push(name.clone());
        std::ops::ControlFlow::<()>::Continue(())
    };
    match &ast {
        MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        } => {
            targets.extend(into_clauses.iter().map(|into| into.table.clone()));
            let _ = sqlparser::ast::visit_relations(source, &mut read);
        }
        MultiTableInsertAst::Conditional {
            when_clauses,
            else_clauses,
            source,
            ..
        } => {
            targets.extend(else_clauses.iter().map(|into| into.table.clone()));
            for when in when_clauses {
                targets.extend(when.into_clauses.iter().map(|into| into.table.clone()));
                let _ = sqlparser::ast::visit_relations(&when.condition, &mut read);
            }
            let _ = sqlparser::ast::visit_relations(source, &mut read);
        }
    }
    Ok((targets, sources))
}

/// Rows written per table id, and in total, by a multitable insert.
type MultiInsertOutcome = (Vec<(u32, u64)>, u64);

struct CompiledMultiInto {
    program: InsertProgram,
    values: Option<Vec<ValuesCell>>,
}

fn compile_multi_into(
    into: &MultiTableIntoAst,
    source_scope: &Scope,
    binder: &mut Binder<'_>,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    output: &crate::rights::FunctionOutput,
) -> Result<CompiledMultiInto, DbError> {
    let table = resolve_table_by_name(&into.table, catalog, config)?;
    let target_cols = resolve_target_columns(&table, &into.columns, config)?;
    let program = compile_insert_program_for_columns(table, target_cols, catalog, config, output)?;
    let values = match &into.values {
        None => {
            if source_scope.columns.len() != program.target_columns.len() {
                return Err(insert_arity_error(
                    source_scope.columns.len(),
                    program.target_columns.len(),
                ));
            }
            None
        }
        Some(exprs) => {
            if exprs.len() != program.target_columns.len() {
                return Err(insert_arity_error(
                    exprs.len(),
                    program.target_columns.len(),
                ));
            }
            let mut cells = Vec::with_capacity(exprs.len());
            for expr in exprs {
                if let Expr::Identifier(ident) = expr
                    && ident.quote_style.is_none()
                    && ident.value.eq_ignore_ascii_case("DEFAULT")
                {
                    cells.push(ValuesCell::Default);
                    continue;
                }
                let bound = binder.bind(expr, source_scope)?;
                let bound = crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out");
                cells.push(ValuesCell::Expr(bound));
            }
            Some(cells)
        }
    };
    Ok(CompiledMultiInto { program, values })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_execute_insert_all(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &LanguageState,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    sql: &str,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<Option<MultiInsertOutcome>, DbError> {
    let Some((ast, scanned_layout)) = parse_multi_table_insert_all(sql, config.dialect)? else {
        return Ok(None);
    };
    let effective_layout = if layout.arity == 0 && !scanned_layout.occurrences.is_empty() {
        &scanned_layout
    } else {
        layout
    };
    if binds.len() < effective_layout.arity {
        return Err(DbError::TypeMismatch(format!(
            "missing bind parameter: expected {}, got {}",
            effective_layout.arity,
            binds.len()
        )));
    }

    let source_query = match &ast {
        MultiTableInsertAst::Unconditional { source, .. }
        | MultiTableInsertAst::Conditional { source, .. } => source,
    };
    let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
    let read_ctx = ReadContext {
        txn,
        frozen: &frozen,
        catalog: env.catalog,
        config,
        binds,
        layout: effective_layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: env.cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: None,
        catalog_pin: None,
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: env.rights.clone(),
        slots: None,
    };
    let (schema, source_rows, deferred) = collect_planned_maybe_deferred(source_query, &read_ctx)?;
    let source_rows = match deferred {
        Some(deferred) => crate::seqproj::evaluate_deferred_projection(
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
    let mut binder = Binder::new(binds, config, effective_layout);
    binder.allow_sequence_refs = true;
    binder.allow_scalar_subqueries = true;

    enum CompiledPlan {
        Unconditional(Vec<CompiledMultiInto>),
        Conditional {
            is_first: bool,
            whens: Vec<(BoundExpr, Vec<CompiledMultiInto>)>,
            elses: Vec<CompiledMultiInto>,
        },
    }

    let plan = match &ast {
        MultiTableInsertAst::Unconditional { into_clauses, .. } => {
            let mut compiled = Vec::with_capacity(into_clauses.len());
            for into in into_clauses {
                compiled.push(compile_multi_into(
                    into,
                    &source_scope,
                    &mut binder,
                    env.catalog,
                    config,
                    &env.rights.output,
                )?);
            }
            CompiledPlan::Unconditional(compiled)
        }
        MultiTableInsertAst::Conditional {
            is_first,
            when_clauses,
            else_clauses,
            ..
        } => {
            let mut whens = Vec::with_capacity(when_clauses.len());
            for w in when_clauses {
                let cond = binder.bind(&w.condition, &source_scope)?;
                let mut compiled = Vec::with_capacity(w.into_clauses.len());
                for into in &w.into_clauses {
                    compiled.push(compile_multi_into(
                        into,
                        &source_scope,
                        &mut binder,
                        env.catalog,
                        config,
                        &env.rights.output,
                    )?);
                }
                whens.push((cond, compiled));
            }
            let mut elses = Vec::with_capacity(else_clauses.len());
            for into in else_clauses {
                elses.push(compile_multi_into(
                    into,
                    &source_scope,
                    &mut binder,
                    env.catalog,
                    config,
                    &env.rights.output,
                )?);
            }
            CompiledPlan::Conditional {
                is_first: *is_first,
                whens,
                elses,
            }
        }
    };
    binder.allow_sequence_refs = false;
    binder.allow_scalar_subqueries = false;
    let captures = std::mem::take(&mut binder.scalar_subqueries);
    let mut subq_eval = if captures.is_empty() {
        None
    } else {
        Some(DmlSubqueryEval::new(
            &captures,
            txn,
            &frozen,
            env.catalog,
            Some(env.storage),
            config,
            binds,
            effective_layout,
            &env.cancel,
            env.rights.clone(),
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

    Ok(Some((counts_by_table.into_iter().collect(), total_affected)))
}

#[allow(clippy::too_many_arguments)]
fn emit_multi_into_row<'a>(
    txn: &mut Transaction,
    env: &WriteEnv<'a>,
    target: &CompiledMultiInto,
    source_row: &Row,
    subq_eval: &mut Option<DmlSubqueryEval<'_>>,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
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
            let materialized = crate::seqproj::allocate_for_row_exprs(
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
    let mut new_row = target.program.prepare_row(
        env.storage,
        env.catalog,
        &input,
        rowid,
        sequence_currval,
    )?;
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
