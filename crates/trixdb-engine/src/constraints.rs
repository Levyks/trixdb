//! CHECK and FOREIGN KEY constraint enforcement at the end of each DML
//! statement; CREATE TABLE declaration parsing lives with DDL.
//!
//! Enforcement is statement level, as Oracle's immediate constraints are: a
//! statement writes all of its rows and then verifies the result, so
//! self-referencing inserts and deletes behave correctly. A violation fails
//! the statement, whose frame the session rolls back.
//!
//! This module decides which child rows a removed parent key leaves behind.
//! The referential actions on them are ordinary writes and are applied by the
//! statement's mutation pipeline (`dml.rs`), so they fire the child's triggers.
//!
//! A child insert and a parent delete write no common physical key. Both lock
//! the parent key as such, the child shared and the delete exclusively, and
//! hold it to the end of their transactions: the second waits, then sees by
//! the first one's signal that it must look again.

use std::collections::HashSet;
use std::sync::Arc;
use trixdb_compiler_port::{Compiler, DefinitionNotes};

use trixdb_core::{DbError, ForeignKeyRef, Row, Value};
use trixdb_storage::{
    FrozenReadView, LOGICAL_LOCK, LockMode, LockWait, SIGNAL_PUBLISH, Transaction, key_codec,
};

use crate::catalog::{CatalogState, ForeignKeyDef, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_executor::{LocatedRow, partitions_for_scan, scan_table_rows};
use trixdb_ir::access::AccessPath;
use trixdb_ir::expr::BoundExpr;

/// Signal namespace: a child row referencing this parent key was written.
const CHILD_ADDED: u8 = b'C';
/// Signal namespace: this parent key stopped existing.
const PARENT_REMOVED: u8 = b'P';

/// The foreign key `key` of `child`, with display names taken from the
/// pinned table definitions at the point of detection.
pub fn fk_ref(child: &TableDef, parent: &TableDef, key: &ForeignKeyDef) -> Box<ForeignKeyRef> {
    let names = |table: &TableDef, slots: &[usize]| {
        slots
            .iter()
            .map(|slot| table.columns[*slot].display_spelling().to_string())
            .collect()
    };
    Box::new(ForeignKeyRef {
        constraint: key.display_spelling().to_string(),
        child_schema: child.schema.clone(),
        child_table: child.display_spelling().to_string(),
        child_columns: names(child, &key.columns),
        parent_schema: parent.schema.clone(),
        parent_table: parent.display_spelling().to_string(),
        parent_columns: names(parent, &key.parent_columns),
    })
}

pub type ReferencingKeys = Vec<(Arc<TableDef>, ForeignKeyDef)>;

/// Old images of the rows whose referenced keys a write may have taken away.
/// A deleted key runs the foreign key's `ON DELETE` rule; a key an update
/// replaced may not have children at all.
#[derive(Default)]
pub struct Removed {
    pub deleted: Vec<Vec<Value>>,
    /// Old and new images of updated rows whose old key may have children.
    pub replaced: Vec<(Vec<Value>, Vec<Value>)>,
}

impl Removed {
    pub fn is_empty(&self) -> bool {
        self.deleted.is_empty() && self.replaced.is_empty()
    }
}

/// Tables holding a foreign key that references `parent`, one entry per key.
pub fn referencing(catalog: &CatalogState, parent: &TableDef) -> ReferencingKeys {
    let mut out = Vec::new();
    for table in catalog.tables() {
        for key in &table.foreign_keys {
            if key.state.enabled
                && key.parent_schema == parent.schema
                && key.parent_table == parent.name
            {
                out.push((Arc::clone(table), key.clone()));
            }
        }
    }
    out
}

/// One referenced-key value and its canonical bytes.
type KeyBytes = (Vec<Value>, Vec<u8>);

/// Canonical bytes of one referenced-key value, or `None` when any component
/// is NULL (such a row references nothing).
fn key_bytes(
    parent: &TableDef,
    parent_columns: &[usize],
    row: &[Value],
    columns: &[usize],
) -> Result<Option<KeyBytes>, DbError> {
    let values: Vec<Value> = columns.iter().map(|slot| row[*slot].clone()).collect();
    if values.iter().any(Value::is_null) {
        return Ok(None);
    }
    let values = parent.canonical_slots(parent_columns, &values)?;
    let bytes = key_codec::encode_composite_key(&values, &[]);
    Ok(Some((values, bytes)))
}

fn signal(namespace: u8, parent: &TableDef, bytes: &[u8]) -> Vec<u8> {
    let mut key = vec![namespace];
    key.extend_from_slice(&parent.id.to_be_bytes());
    for slot in &parent.primary_key {
        key.extend_from_slice(&(*slot as u32).to_be_bytes());
    }
    key.extend_from_slice(bytes);
    key
}

/// Hold the parent key `bytes` and publish `does` when this transaction
/// commits. A statement whose snapshot is older than a commit that did
/// `races` is overtaken.
fn hold_parent_key(
    txn: &mut Transaction,
    parent: &TableDef,
    bytes: &[u8],
    mode: LockMode,
    does: u8,
    races: u8,
) -> Result<(), DbError> {
    let wait = LockWait::Wait(txn.lock_wait());
    txn.lock_key(
        (LOGICAL_LOCK, signal(b'F', parent, bytes).into()),
        mode,
        wait,
    )?;
    if txn.signalled(&signal(races, parent, bytes)) {
        txn.mark_overtaken();
        return Err(DbError::SerializationConflict);
    }
    txn.context_mut()
        .conflict_keys
        .push((SIGNAL_PUBLISH, signal(does, parent, bytes).into()));
    Ok(())
}

fn parent_exists(
    txn: &Transaction,
    parent: &TableDef,
    parent_columns: &[usize],
    values: &[Value],
) -> Result<bool, DbError> {
    if parent_columns == parent.primary_key {
        return Ok(txn
            .get(0, &key_codec::row_key(parent.id, values))?
            .is_some());
    }
    let index = parent
        .physical_indexes()
        .find(|index| {
            index.unique
                && index
                    .columns
                    .iter()
                    .map(|column| column.column_idx)
                    .eq(parent_columns.iter().copied())
        })
        .ok_or_else(|| DbError::Internal("foreign key lost its referenced key".into()))?;
    let desc: Vec<bool> = index.columns.iter().map(|column| column.desc).collect();
    let mut start = key_codec::index_prefix(parent.id, index.id);
    start.extend_from_slice(&key_codec::encode_composite_key(values, &desc));
    let end = crate::catalog::prefix_successor(&start)
        .ok_or_else(|| DbError::Internal("key prefix has no successor".into()))?;
    Ok(!txn.scan(0, &start, &end)?.is_empty())
}

pub struct BoundCheck {
    name: String,
    expr: BoundExpr,
}

fn cached_checks(
    catalog: &CatalogState,
    table: &TableDef,
    output: &dyn DefinitionNotes,
    compiler: &dyn Compiler,
) -> Result<Arc<Vec<BoundCheck>>, DbError> {
    if table.checks.is_empty() {
        return Ok(Arc::default());
    }
    let text = table
        .checks
        .iter()
        .map(|check| {
            (
                check.name.clone(),
                check.expr_sql.clone(),
                check.creation.as_ref().unwrap_or(&table.creation).clone(),
            )
        })
        .collect();
    let key = crate::catalog::DefinitionKey::BoundChecks {
        table: table.id,
        version: table.definition_version,
    };
    trixdb_catalog::bound_table_expressions(catalog, key, table, text, || {
        bind_checks(catalog, table, output, compiler)
    })
}

fn bind_checks(
    catalog: &CatalogState,
    table: &TableDef,
    output: &dyn DefinitionNotes,
    compiler: &dyn Compiler,
) -> Result<Vec<BoundCheck>, DbError> {
    table
        .checks
        .iter()
        .filter(|check| check.state.enabled)
        .map(|check| {
            let creation = check.creation.as_ref().unwrap_or(&table.creation);
            let expr = compiler
                .compile_check(catalog, table, check)
                .map_err(|fault| {
                    output.note_definition(
                        format_args!(
                            "check constraint {} on {}",
                            check.name,
                            table.qualified_name()
                        ),
                        &check.expr_sql,
                        creation.dialect,
                        fault.condition,
                    )
                })?;
            Ok(BoundCheck {
                name: check.name.clone(),
                expr,
            })
        })
        .collect()
}

fn evaluate_checks(table: &TableDef, checks: &[BoundCheck], row: &[Value]) -> Result<(), DbError> {
    if checks.is_empty() {
        return Ok(());
    }
    let row = Row::new(row.to_vec());
    for check in checks {
        if check.expr.eval(&row)?.truthy() == Some(false) {
            return Err(DbError::CheckViolation {
                schema: table.schema.clone(),
                table: table.display_spelling().to_string(),
                constraint: check.name.clone(),
            });
        }
    }
    Ok(())
}

/// The constraints of one table bound against one catalog cut.
pub struct TableConstraints {
    checks: Arc<Vec<BoundCheck>>,
    referenced_by: ReferencingKeys,
}

impl TableConstraints {
    pub fn bind(
        catalog: &CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
        compiler: &dyn Compiler,
    ) -> Result<Self, DbError> {
        Ok(Self {
            checks: cached_checks(catalog, table, output, compiler)?,
            referenced_by: referencing(catalog, table),
        })
    }
}

/// Constraint work of one DML statement against one table. CHECK constraints
/// apply as each row is written; referential constraints apply when the
/// statement's writer finishes.
pub struct Statement<'a> {
    catalog: &'a CatalogState,
    table: Arc<TableDef>,
    constraints: Arc<TableConstraints>,
    written: Vec<Vec<Value>>,
    removed: Removed,
}

impl<'a> Statement<'a> {
    pub fn new(
        catalog: &'a CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
        compiler: &dyn Compiler,
    ) -> Result<Self, DbError> {
        let constraints = Arc::new(TableConstraints::bind(catalog, table, output, compiler)?);
        Ok(Self::bound(catalog, Arc::new(table.clone()), constraints))
    }

    /// A statement over constraints already bound for `catalog`.
    pub fn bound(
        catalog: &'a CatalogState,
        table: Arc<TableDef>,
        constraints: Arc<TableConstraints>,
    ) -> Self {
        Self {
            catalog,
            table,
            constraints,
            written: Vec::new(),
            removed: Removed::default(),
        }
    }

    /// An inserted row or the new image of an updated row.
    pub fn row_written(&mut self, row: &[Value]) -> Result<(), DbError> {
        evaluate_checks(&self.table, &self.constraints.checks, row)?;
        if self.table.foreign_keys.iter().any(|key| key.state.enabled) {
            self.written.push(row.to_vec());
        }
        Ok(())
    }

    /// A deleted row.
    pub fn row_removed(&mut self, row: &[Value]) {
        if !self.constraints.referenced_by.is_empty() {
            self.removed.deleted.push(row.to_vec());
        }
    }

    /// The old and new images of an updated row.
    pub fn row_replaced(&mut self, old: &[Value], new: &[Value]) {
        if !self.constraints.referenced_by.is_empty() {
            self.removed.replaced.push((old.to_vec(), new.to_vec()));
        }
    }

    /// Every row written since the last call references an existing parent.
    /// An array insert calls this after each of its rows.
    pub fn verify_written(&mut self, txn: &mut Transaction) -> Result<(), DbError> {
        verify_parents(
            txn,
            self.catalog,
            &self.table,
            &std::mem::take(&mut self.written),
        )
    }

    /// The old images recorded since the last call.
    pub fn take_removed(&mut self) -> Removed {
        std::mem::take(&mut self.removed)
    }
}

/// Validate already stored rows against one foreign key without creating
/// commit-time conflict signals. Used by `ALTER TABLE ... ENABLE VALIDATE`.
pub fn validate_foreign_key_rows(
    txn: &Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    key: &ForeignKeyDef,
    rows: &[Vec<Value>],
) -> Result<(), DbError> {
    let parent = catalog
        .table(&key.parent_schema, &key.parent_table)
        .ok_or_else(|| DbError::Internal("foreign key lost its referenced table".into()))?;
    let mut seen = HashSet::new();
    for row in rows {
        let Some((values, bytes)) = key_bytes(&parent, &key.parent_columns, row, &key.columns)?
        else {
            continue;
        };
        if !seen.insert(bytes) {
            continue;
        }
        if !parent_exists(txn, &parent, &key.parent_columns, &values)? {
            return Err(DbError::ForeignKeyParentMissing(fk_ref(
                table, &parent, key,
            )));
        }
    }
    Ok(())
}

/// Every written child row must reference an existing parent key.
fn verify_parents(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
    rows: &[Vec<Value>],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    for key in table.foreign_keys.iter().filter(|key| key.state.enabled) {
        let parent = catalog
            .table(&key.parent_schema, &key.parent_table)
            .ok_or_else(|| DbError::Internal("foreign key lost its referenced table".into()))?;
        let mut seen = HashSet::new();
        for row in rows {
            let Some((values, bytes)) = key_bytes(&parent, &key.parent_columns, row, &key.columns)?
            else {
                continue;
            };
            if !seen.insert(bytes.clone()) {
                continue;
            }
            hold_parent_key(
                txn,
                &parent,
                &bytes,
                LockMode::Shared,
                CHILD_ADDED,
                PARENT_REMOVED,
            )?;
            if !parent_exists(txn, &parent, &key.parent_columns, &values)? {
                return Err(DbError::ForeignKeyParentMissing(fk_ref(
                    table, &parent, key,
                )));
            }
        }
    }
    Ok(())
}

/// The rows of `child` that reference, through `key`, a parent key `rows` held
/// and no longer exists. The key stays locked against new children.
pub fn orphaned_rows(
    txn: &mut Transaction,
    catalog: &CatalogState,
    parent: &TableDef,
    child: &TableDef,
    key: &ForeignKeyDef,
    rows: &[Vec<Value>],
    cancel: &Cancel,
) -> Result<Vec<LocatedRow>, DbError> {
    let mut gone = HashSet::new();
    for row in rows {
        let Some((values, bytes)) =
            key_bytes(parent, &key.parent_columns, row, &key.parent_columns)?
        else {
            continue;
        };
        // The statement may have re-inserted the key or left it unchanged.
        if !parent_exists(txn, parent, &key.parent_columns, &values)? {
            hold_parent_key(
                txn,
                parent,
                &bytes,
                LockMode::Exclusive,
                PARENT_REMOVED,
                CHILD_ADDED,
            )?;
            gone.insert(bytes);
        }
    }
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    let partitions = partitions_for_scan(txn, catalog, child, &[], None)?;
    let located = scan_table_rows(
        &FrozenReadView::capture(txn),
        child,
        &partitions,
        &AccessPath::Full,
        None,
        None,
        cancel,
    )?;
    let mut matches = Vec::new();
    for row in located {
        if let Some((_, bytes)) = key_bytes(parent, &key.parent_columns, &row.values, &key.columns)?
            && gone.contains(&bytes)
        {
            matches.push(row);
        }
    }
    Ok(matches)
}

/// The referenced-key values of a row through `columns` of `parent`,
/// canonicalized in the parent's key domain. `None` when any component is
/// NULL.
pub fn key_values_for(
    parent: &TableDef,
    parent_columns: &[usize],
    columns: &[usize],
    row: &[Value],
) -> Result<Option<Vec<Value>>, DbError> {
    let values: Vec<Value> = columns.iter().map(|slot| row[*slot].clone()).collect();
    if values.iter().any(Value::is_null) {
        return Ok(None);
    }
    parent.canonical_slots(parent_columns, &values).map(Some)
}
