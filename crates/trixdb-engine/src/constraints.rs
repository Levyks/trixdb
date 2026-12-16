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
//! A child insert and a parent delete write no common physical key, so their
//! race is carried by commit-time signal keys (see
//! [`trixdb_storage::SIGNAL_CHECK`]).

use std::collections::HashSet;
use std::sync::Arc;
use trixdb_frontend_support::{CatalogScope, DefinitionNotes};

use trixdb_core::{DbError, ForeignKeyRef, Row, Value};
use trixdb_storage::{FrozenReadView, SIGNAL_CHECK, SIGNAL_PUBLISH, Transaction, key_codec};

use crate::catalog::{CatalogState, ForeignKeyDef, TableDef};
use crate::dialect::BindConfig;
use crate::expr::Binder;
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
pub(crate) fn fk_ref(
    child: &TableDef,
    parent: &TableDef,
    key: &ForeignKeyDef,
) -> Box<ForeignKeyRef> {
    let names = |table: &TableDef, slots: &[usize]| {
        slots
            .iter()
            .map(|slot| table.columns[*slot].display_spelling().to_string())
            .collect()
    };
    Box::new(ForeignKeyRef {
        constraint: key.name.clone(),
        child_schema: child.schema.clone(),
        child_table: child.display_spelling().to_string(),
        child_columns: names(child, &key.columns),
        parent_schema: parent.schema.clone(),
        parent_table: parent.display_spelling().to_string(),
        parent_columns: names(parent, &key.parent_columns),
    })
}

pub(crate) type ReferencingKeys = Vec<(Arc<TableDef>, ForeignKeyDef)>;

/// Old images of the rows whose referenced keys a write may have taken away.
/// A deleted key runs the foreign key's `ON DELETE` rule; a key an update
/// replaced may not have children at all.
#[derive(Default)]
pub(crate) struct Removed {
    pub(crate) deleted: Vec<Vec<Value>>,
    pub(crate) replaced: Vec<Vec<Value>>,
}

impl Removed {
    pub(crate) fn is_empty(&self) -> bool {
        self.deleted.is_empty() && self.replaced.is_empty()
    }
}

/// Tables holding a foreign key that references `parent`, one entry per key.
pub(crate) fn referencing(catalog: &CatalogState, parent: &TableDef) -> ReferencingKeys {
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

pub(crate) struct BoundCheck {
    name: String,
    expr: BoundExpr,
}

fn cached_checks(
    catalog: &CatalogState,
    table: &TableDef,
    output: &dyn DefinitionNotes,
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
        bind_checks(table, output)
    })
}

fn bind_checks(table: &TableDef, output: &dyn DefinitionNotes) -> Result<Vec<BoundCheck>, DbError> {
    table
        .checks
        .iter()
        .filter(|check| check.state.enabled)
        .map(|check| {
            let creation = check.creation.as_ref().unwrap_or(&table.creation);
            let binding = crate::dialect::creation_binding(creation);
            let config: &dyn BindConfig = &binding;
            let mut binder = Binder::new(
                &[],
                config,
                trixdb_frontend_support::bind::BindLayout::empty(),
            );
            let expr = config
                .frontend()
                .parse_scalar_expression(&check.expr_sql)
                .and_then(|expr| binder.bind(&expr, &table.scope(None)))
                .map_err(|error| {
                    output.note_definition(
                        format_args!(
                            "check constraint {} on {}",
                            check.name,
                            table.qualified_name()
                        ),
                        &check.expr_sql,
                        config.dialect(),
                        error,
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
pub(crate) struct TableConstraints {
    checks: Arc<Vec<BoundCheck>>,
    referenced_by: ReferencingKeys,
}

impl TableConstraints {
    pub(crate) fn bind(
        catalog: &CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
    ) -> Result<Self, DbError> {
        Ok(Self {
            checks: cached_checks(catalog, table, output)?,
            referenced_by: referencing(catalog, table),
        })
    }
}

/// Constraint work of one DML statement against one table. CHECK constraints
/// apply as each row is written; referential constraints apply when the
/// statement's writer finishes.
pub(crate) struct Statement<'a> {
    catalog: &'a CatalogState,
    table: Arc<TableDef>,
    constraints: Arc<TableConstraints>,
    written: Vec<Vec<Value>>,
    removed: Removed,
}

impl<'a> Statement<'a> {
    pub(crate) fn new(
        catalog: &'a CatalogState,
        table: &TableDef,
        output: &dyn DefinitionNotes,
    ) -> Result<Self, DbError> {
        let constraints = Arc::new(TableConstraints::bind(catalog, table, output)?);
        Ok(Self::bound(catalog, Arc::new(table.clone()), constraints))
    }

    /// A statement over constraints already bound for `catalog`.
    pub(crate) fn bound(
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
    pub(crate) fn row_written(&mut self, row: &[Value]) -> Result<(), DbError> {
        evaluate_checks(&self.table, &self.constraints.checks, row)?;
        if self.table.foreign_keys.iter().any(|key| key.state.enabled) {
            self.written.push(row.to_vec());
        }
        Ok(())
    }

    /// A deleted row.
    pub(crate) fn row_removed(&mut self, row: &[Value]) {
        if !self.constraints.referenced_by.is_empty() {
            self.removed.deleted.push(row.to_vec());
        }
    }

    /// The old image of an updated row.
    pub(crate) fn row_replaced(&mut self, row: &[Value]) {
        if !self.constraints.referenced_by.is_empty() {
            self.removed.replaced.push(row.to_vec());
        }
    }

    /// Every row written since the last call references an existing parent.
    /// An array insert calls this after each of its rows.
    pub(crate) fn verify_written(&mut self, txn: &mut Transaction) -> Result<(), DbError> {
        verify_parents(
            txn,
            self.catalog,
            &self.table,
            &std::mem::take(&mut self.written),
        )
    }

    /// The old images recorded since the last call.
    pub(crate) fn take_removed(&mut self) -> Removed {
        std::mem::take(&mut self.removed)
    }
}

/// Validate already stored rows against one foreign key without creating
/// commit-time conflict signals. Used by `ALTER TABLE ... ENABLE VALIDATE`.
pub(crate) fn validate_foreign_key_rows(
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
            if !parent_exists(txn, &parent, &key.parent_columns, &values)? {
                return Err(DbError::ForeignKeyParentMissing(fk_ref(
                    table, &parent, key,
                )));
            }
            let conflicts = &mut txn.context_mut().conflict_keys;
            conflicts.push((SIGNAL_CHECK, signal(PARENT_REMOVED, &parent, &bytes)));
            conflicts.push((SIGNAL_PUBLISH, signal(CHILD_ADDED, &parent, &bytes)));
        }
    }
    Ok(())
}

/// The rows of `child` that reference, through `key`, a parent key `rows` held
/// and no longer exists. Registers the commit-time signals that make a
/// concurrent child insert conflict with the removal.
pub(crate) fn orphaned_rows(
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
            let conflicts = &mut txn.context_mut().conflict_keys;
            conflicts.push((SIGNAL_CHECK, signal(CHILD_ADDED, parent, &bytes)));
            conflicts.push((SIGNAL_PUBLISH, signal(PARENT_REMOVED, parent, &bytes)));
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
