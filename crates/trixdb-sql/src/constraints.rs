//! Declared CHECK and FOREIGN KEY constraints: definition at CREATE TABLE and
//! enforcement at the end of each DML statement.
//!
//! Enforcement is statement level, as Oracle's immediate constraints are: a
//! statement writes all of its rows and then verifies the result, so
//! self-referencing inserts and deletes behave correctly. A violation fails
//! the statement, whose frame the session rolls back.
//!
//! A child insert and a parent delete write no common physical key, so their
//! race is carried by commit-time signal keys (see
//! [`trixdb_storage::SIGNAL_CHECK`]).

use crate::CatalogScope;
use crate::config::CreationContextExt as _;
use std::collections::HashSet;
use std::sync::Arc;

use sqlparser::ast::{
    CheckConstraint, Expr, ForeignKeyConstraint, ReferentialAction, visit_expressions,
};
use trixdb_core::{DataType, DbError, ForeignKeyRef, Row, Value};
use trixdb_storage::{FrozenReadView, SIGNAL_CHECK, SIGNAL_PUBLISH, Transaction, key_codec};

use trixdb_core::cancel::Cancel;
use crate::catalog::{CatalogState, CheckDef, DeleteRule, ForeignKeyDef, TableDef};
use crate::config::LanguageState;
use crate::expr::{Binder, BoundExpr};
use crate::ident::normalize_ident;
use crate::planner::{object_name_parts, resolve_schema_name};
use crate::rowstore::{partitions_for_scan, scan_table_rows};
use trixdb_executor::publish_visible_row as write_row_and_indexes_visible;

/// Signal namespace: a child row referencing this parent key was written.
const CHILD_ADDED: u8 = b'C';
/// Signal namespace: this parent key stopped existing.
const PARENT_REMOVED: u8 = b'P';


/// The foreign key `key` of `child`, with display names taken from the
/// pinned table definitions at the point of detection.
fn fk_ref(child: &TableDef, parent: &TableDef, key: &ForeignKeyDef) -> Box<ForeignKeyRef> {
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

/// A constraint as written in CREATE TABLE, before the table definition exists.
pub(crate) enum Declared<'a> {
    Check {
        name: Option<String>,
        /// Set for a column-level constraint, which may only name its column.
        column: Option<usize>,
        check: &'a CheckConstraint,
    },
    ForeignKey {
        name: Option<String>,
        columns: Vec<usize>,
        key: &'a ForeignKeyConstraint,
    },
}

/// Validate the declared constraints and add them to `table`.
pub(crate) fn define(
    table: &mut TableDef,
    declared: Vec<Declared<'_>>,
    catalog: &CatalogState,
    config: &LanguageState,
) -> Result<(), DbError> {
    let mut names: HashSet<String> = table.indexes.iter().map(|i| i.name.clone()).collect();
    for other in catalog.tables().filter(|t| t.schema == table.schema) {
        names.extend(other.checks.iter().map(|c| c.name.clone()));
        names.extend(other.foreign_keys.iter().map(|k| k.name.clone()));
        names.extend(other.indexes.iter().map(|i| i.name.clone()));
    }
    let mut claim = |name: Option<String>, generated: String| {
        let name = name.unwrap_or(generated);
        if names.insert(name.clone())
            || table
                .indexes
                .iter()
                .any(|index| index.name == name && index.constraint.is_none())
        {
            Ok(name)
        } else {
            Err(DbError::ConstraintNameInUse(name.clone()))
        }
    };
    let mut checks = Vec::new();
    let mut foreign_keys = Vec::new();
    for item in declared {
        match item {
            Declared::Check {
                name,
                column,
                check,
            } => {
                if check.enforced == Some(false) {
                    return Err(DbError::Unsupported(
                        "disabled constraints are not supported".into(),
                    ));
                }
                let name = claim(name, format!("SYS_C{}_C{}", table.id, checks.len()))?;
                validate_check(table, column, &check.expr, config)?;
                checks.push(CheckDef {
                    name,
                    expr_sql: check.expr.to_string(),
                    creation: Some(crate::config::CreationContext::capture(config)),
                });
            }
            Declared::ForeignKey { name, columns, key } => {
                let name = claim(name, format!("SYS_C{}_F{}", table.id, foreign_keys.len()))?;
                foreign_keys.push(foreign_key(table, name, columns, key, catalog, config)?);
            }
        }
    }
    table.checks = checks;
    table.foreign_keys = foreign_keys;
    Ok(())
}

fn validate_check(
    table: &TableDef,
    column: Option<usize>,
    expr: &Expr,
    config: &LanguageState,
) -> Result<(), DbError> {
    let mut failure = None;
    let _ = visit_expressions(expr, |node| {
        let text = node.to_string().to_ascii_uppercase();
        match node {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckSubquery));
            }
            Expr::Function(_) | Expr::Identifier(_) => {
                let head = text.split('(').next().unwrap_or_default();
                if matches!(
                    head,
                    "SYSDATE"
                        | "SYSTIMESTAMP"
                        | "CURRENT_DATE"
                        | "CURRENT_TIMESTAMP"
                        | "LOCALTIMESTAMP"
                        | "USER"
                ) {
                    failure = Some(DbError::Rule(trixdb_core::Rule::CheckSystemVariable));
                }
            }
            _ => {}
        }
        if let (Some(column), Expr::Identifier(ident)) = (column, node) {
            let referenced = normalize_ident(ident, config.dialect);
            if table
                .column_index(&referenced)
                .is_some_and(|slot| slot != column)
            {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckOtherColumn));
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let mut binder = Binder::new(&[], config, crate::params::BindLayout::empty());
    binder.bind(expr, &table.scope(None))?;
    Ok(())
}

fn family(data_type: &DataType) -> u8 {
    match data_type {
        DataType::Decimal { .. } | DataType::Int64 => 0,
        DataType::Float64 => 1,
        DataType::Varchar { .. } => 2,
        DataType::Timestamp { .. }
        | DataType::TimestampTz { .. }
        | DataType::Date
        | DataType::DateOnly => 3,
        DataType::Bytes => 4,
        DataType::Bool => 5,
        DataType::Json => 9,
        DataType::Uuid => 10,
        DataType::Unsigned { .. } => 0,
        DataType::Enum { .. } => 2,
        DataType::TimestampLtz { .. } => 3,
        DataType::Time { .. } => 6,
        DataType::IntervalYm { .. } => 7,
        DataType::IntervalDs { .. } => 8,
    }
}

fn foreign_key(
    table: &TableDef,
    name: String,
    columns: Vec<usize>,
    key: &ForeignKeyConstraint,
    catalog: &CatalogState,
    config: &LanguageState,
) -> Result<ForeignKeyDef, DbError> {
    if key.on_update.is_some() || key.match_kind.is_some() || key.characteristics.is_some() {
        return Err(DbError::Unsupported(
            "ON UPDATE, MATCH and deferrable foreign keys are not supported".into(),
        ));
    }
    let on_delete = match key.on_delete {
        None | Some(ReferentialAction::NoAction) => DeleteRule::NoAction,
        Some(ReferentialAction::Cascade) => DeleteRule::Cascade,
        Some(ReferentialAction::SetNull) => DeleteRule::SetNull,
        Some(_) => return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyAction)),
    };
    let parts = object_name_parts(&key.foreign_table, config)?;
    let (schema, parent_name) = resolve_schema_name(&parts, config);
    let existing: Option<Arc<TableDef>> = catalog.table(&schema, &parent_name);
    let parent: &TableDef = if schema == table.schema && parent_name == table.name {
        table
    } else {
        existing
            .as_deref()
            .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{parent_name}")))?
    };
    if parent.partition.is_some() {
        return Err(DbError::Unsupported(
            "foreign keys that reference partitioned tables are not supported".into(),
        ));
    }
    let referenced = if key.referred_columns.is_empty() {
        if parent
            .primary_key
            .iter()
            .any(|slot| parent.columns[*slot].hidden)
            || parent.primary_key.is_empty()
        {
            return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyParentWithoutKey));
        }
        parent.primary_key.clone()
    } else {
        key.referred_columns
            .iter()
            .map(|ident| {
                let column = normalize_ident(ident, config.dialect);
                parent
                    .column_index(&column)
                    .ok_or(DbError::ColumnNotFound(column))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    if referenced.len() != columns.len() {
        return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyColumnCount));
    }
    // Store both column lists in the order of the referenced key.
    let key_order = std::iter::once(parent.primary_key.clone())
        .chain(
            parent
                .physical_indexes()
                .filter(|index| index.unique && index.constraint.is_some())
                .map(|index| index.columns.iter().map(|c| c.column_idx).collect()),
        )
        .find(|slots: &Vec<usize>| {
            slots.len() == referenced.len() && slots.iter().all(|slot| referenced.contains(slot))
        })
        .ok_or_else(|| DbError::Rule(trixdb_core::Rule::ForeignKeyNoMatchingKey))?;
    let columns: Vec<usize> = key_order
        .iter()
        .map(|slot| columns[referenced.iter().position(|r| r == slot).expect("checked")])
        .collect();
    for (child, parent_slot) in columns.iter().zip(&key_order) {
        if family(&table.columns[*child].data_type) != family(&parent.columns[*parent_slot].data_type)
        {
            return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyTypeMismatch));
        }
    }
    Ok(ForeignKeyDef {
        name,
        columns,
        parent_schema: schema,
        parent_table: parent_name,
        parent_columns: key_order,
        on_delete,
    })
}

type ReferencingKeys = Vec<(Arc<TableDef>, ForeignKeyDef)>;
/// A table and the old images of its rows that a referential action changed.
type Released = Option<(TableDef, Vec<Vec<Value>>)>;

/// Tables holding a foreign key that references `parent`, one entry per key.
pub(crate) fn referencing(
    catalog: &CatalogState,
    parent: &TableDef,
) -> ReferencingKeys {
    let mut out = Vec::new();
    for table in catalog.tables() {
        for key in &table.foreign_keys {
            if key.parent_schema == parent.schema && key.parent_table == parent.name {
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

struct BoundCheck {
    name: String,
    expr: BoundExpr,
}

fn bind_checks(table: &TableDef) -> Result<Vec<BoundCheck>, DbError> {
    if table.checks.is_empty() {
        return Ok(Vec::new());
    }
    table
        .checks
        .iter()
        .map(|check| {
            let config = check
                .creation
                .as_ref()
                .unwrap_or(&table.creation)
                .binding_config();
            let expr = crate::dml::parse_default_expr(&check.expr_sql, &config)?;
            let mut binder = Binder::new(&[], &config, crate::params::BindLayout::empty());
            Ok(BoundCheck {
                name: check.name.clone(),
                expr: binder.bind(&expr, &table.scope(None))?,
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
        if check.expr.eval(&row, None)?.truthy() == Some(false) {
            return Err(DbError::CheckViolation {
                schema: table.schema.clone(),
                table: table.display_spelling().to_string(),
                constraint: check.name.clone(),
            });
        }
    }
    Ok(())
}

/// Constraint work of one DML statement against one table. CHECK constraints
/// apply as each row is written; referential constraints apply in
/// [`Statement::finish`].
pub(crate) struct Statement<'a> {
    catalog: &'a CatalogState,
    table: TableDef,
    checks: Vec<BoundCheck>,
    referenced_by: Vec<(Arc<TableDef>, ForeignKeyDef)>,
    written: Vec<Vec<Value>>,
    removed: Vec<Vec<Value>>,
}

impl<'a> Statement<'a> {
    pub(crate) fn new(catalog: &'a CatalogState, table: &TableDef) -> Result<Self, DbError> {
        Ok(Self {
            catalog,
            checks: bind_checks(table)?,
            referenced_by: referencing(catalog, table),
            table: table.clone(),
            written: Vec::new(),
            removed: Vec::new(),
        })
    }

    /// An inserted row or the new image of an updated row.
    pub(crate) fn row_written(&mut self, row: &[Value]) -> Result<(), DbError> {
        evaluate_checks(&self.table, &self.checks, row)?;
        if !self.table.foreign_keys.is_empty() {
            self.written.push(row.to_vec());
        }
        Ok(())
    }

    /// A deleted row or the old image of an updated row.
    pub(crate) fn row_removed(&mut self, row: &[Value]) {
        if !self.referenced_by.is_empty() {
            self.removed.push(row.to_vec());
        }
    }

    /// Apply the referential constraints to the rows recorded so far and
    /// reset, so an array insert can finish each of its rows.
    pub(crate) fn finish(
        &mut self,
        txn: &mut Transaction,
        cancel: &Cancel,
    ) -> Result<(), DbError> {
        verify_parents(txn, self.catalog, &self.table, &std::mem::take(&mut self.written))?;
        if self.removed.is_empty() {
            return Ok(());
        }
        // Removed parent keys, including those removed by cascades.
        let mut pending = vec![(self.table.clone(), std::mem::take(&mut self.removed))];
        while let Some((parent, rows)) = pending.pop() {
            if rows.is_empty() {
                continue;
            }
            for (child, key) in referencing(self.catalog, &parent) {
                cancel.check()?;
                if let Some(next) =
                    release_children(txn, self.catalog, &parent, &child, &key, &rows, cancel)?
                {
                    pending.push(next);
                }
            }
        }
        Ok(())
    }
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
    for key in &table.foreign_keys {
        let parent = catalog
            .table(&key.parent_schema, &key.parent_table)
            .ok_or_else(|| DbError::Internal("foreign key lost its referenced table".into()))?;
        let mut seen = HashSet::new();
        for row in rows {
            let Some((values, bytes)) =
                key_bytes(&parent, &key.parent_columns, row, &key.columns)?
            else {
                continue;
            };
            if !seen.insert(bytes.clone()) {
                continue;
            }
            if !parent_exists(txn, &parent, &key.parent_columns, &values)? {
                return Err(DbError::ForeignKeyParentMissing(fk_ref(table, &parent, key)));
            }
            let conflicts = &mut txn.context_mut().conflict_keys;
            conflicts.push((SIGNAL_CHECK, signal(PARENT_REMOVED, &parent, &bytes)));
            conflicts.push((SIGNAL_PUBLISH, signal(CHILD_ADDED, &parent, &bytes)));
        }
    }
    Ok(())
}

/// Apply one foreign key to the parent keys that `rows` no longer provide.
/// Returns the child rows that were themselves removed or re-keyed.
fn release_children(
    txn: &mut Transaction,
    catalog: &CatalogState,
    parent: &TableDef,
    child: &TableDef,
    key: &ForeignKeyDef,
    rows: &[Vec<Value>],
    cancel: &Cancel,
) -> Result<Released, DbError> {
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
        return Ok(None);
    }
    let partitions = partitions_for_scan(txn, catalog, child, None)?;
    let located = scan_table_rows(
        &FrozenReadView::capture(txn),
        child,
        &partitions,
        None,
        cancel,
    )?;
    let mut matches = Vec::new();
    for row in located {
        if let Some((_, bytes)) =
            key_bytes(parent, &key.parent_columns, &row.values, &key.columns)?
            && gone.contains(&bytes)
        {
            matches.push(row);
        }
    }
    if matches.is_empty() {
        return Ok(None);
    }
    let mut removed = Vec::with_capacity(matches.len());
    match key.on_delete {
        DeleteRule::NoAction => {
            return Err(DbError::ForeignKeyChildExists(fk_ref(child, parent, key)));
        }
        DeleteRule::Cascade => {
            for row in matches {
                crate::dml::delete_row_effects(
                    txn,
                    child,
                    row.partition,
                    row.key,
                    &row.values,
                    None,
                )?;
                removed.push(row.values);
            }
        }
        DeleteRule::SetNull => {
            let checks = bind_checks(child)?;
            for row in matches {
                let mut values = row.values.clone();
                for slot in &key.columns {
                    if !child.columns[*slot].nullable {
                        return Err(DbError::SetNullOnNotNull {
                            table: child.qualified_name(),
                            column: child.columns[*slot].display_spelling().to_string(),
                        });
                    }
                    values[*slot] = Value::Null;
                }
                crate::dml::recompute_virtual_columns(catalog, child, &mut values)?;
                evaluate_checks(child, &checks, &values)?;
                crate::dml::delete_row_effects(
                    txn,
                    child,
                    row.partition,
                    row.key,
                    &row.values,
                    None,
                )?;
                write_row_and_indexes_visible(txn, catalog, child, row.partition, &values)?;
                removed.push(row.values);
            }
        }
    }
    Ok(Some((child.clone(), removed)))
}
