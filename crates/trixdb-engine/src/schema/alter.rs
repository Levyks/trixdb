//! `ALTER TABLE`. Operations apply in written order to one working definition,
//! which is persisted once at the end; stored rows follow each operation.

use std::collections::{BTreeSet, HashSet};

use trixdb_catalog::{
    ConstraintProvenance, CreationContext, IndexDef, IndexKind, TableDef, TableExtras,
    allocate_table_rowids, delete_column_comment, delete_sequence_catalog_entry,
    delete_table_comment, persist_column_comment, persist_table, persist_table_comment,
    persist_table_extras, read_column_comment,
};
use trixdb_compiler_port::schema::{
    AlterOperation, AlterTable, ColumnChange, ColumnEdit, ColumnPosition, ColumnRedefinition,
    IndexKey, NewObject, TableColumn, TableConstraint,
};
use trixdb_compiler_port::{DefinitionExpr, DefinitionRole};
use trixdb_core::{ConstraintAction, ConstraintState, DbError, ReferencedTarget, Row, Rule, Value};
use trixdb_executor::seqproj::{
    SequenceCurrval, allocate_for_row_exprs, resolve_dml_sequence_refs,
};
use trixdb_executor::{publish_visible_row, remove_visible_row, rewrite_visible_payload};
use trixdb_ir::expr::{BoundExpr, collect_expr_columns};
use trixdb_rowstore::values::coerce_column;
use trixdb_storage::{Transaction, key_codec};

use super::index::{
    build_index, clear_index, fill_generated, insert_position, next_index_id, remap_slots,
    shift_slots,
};
use super::table::{
    backing_foreign_key_index, column_def, constraint_name, create_identity, define_check,
    define_foreign_key, has_constraint, key_columns, reject_zoned_key, type_family,
    validate_fulltext_columns, validate_mysql_partition_key_columns, validate_spatial_index,
};
use super::{RawRow, SchemaEnv, is_rowid, rowid_slot, stored_rows, visible_column};
use crate::constraints::{referencing, validate_foreign_key_rows};

/// A standalone unique index can be the target of a MySQL foreign key.
/// Both DROP INDEX and ALTER TABLE DROP INDEX must preserve that key.
pub(super) fn ensure_index_not_referenced(
    catalog: &trixdb_catalog::CatalogState,
    table: &TableDef,
    index: &IndexDef,
) -> Result<(), DbError> {
    if !index.unique {
        return Ok(());
    }
    let key: Vec<usize> = index
        .columns
        .iter()
        .map(|column| column.column_idx)
        .collect();
    let referencing = table
        .foreign_keys
        .iter()
        .find(|foreign| {
            foreign.state.enabled
                && foreign.parent_schema == table.schema
                && foreign.parent_table == table.name
                && foreign.parent_columns == key
        })
        .map(|_| table.display_spelling().to_string())
        .or_else(|| {
            referencing(catalog, table)
                .into_iter()
                .find(|(child, foreign)| child.id != table.id && foreign.parent_columns == key)
                .map(|(child, _)| child.display_spelling().to_string())
        });
    if referencing.is_some() {
        return Err(DbError::ReferencedKeyInUse {
            target: ReferencedTarget::Key,
            name: index.name.to_lowercase(),
            referencing,
        });
    }
    Ok(())
}

pub(super) fn alter_table(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    alter: &AlterTable,
) -> Result<(), DbError> {
    if alter.operations.is_empty() {
        return Err(DbError::Syntax("ALTER TABLE requires an operation".into()));
    }
    let target = &alter.table;
    let table = env
        .catalog
        .table(&target.schema, &target.name)
        .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", target.schema, target.name)))?
        .as_ref()
        .clone();
    let extras = env
        .catalog
        .table_extras(table.id)
        .cloned()
        .unwrap_or_default();
    let mut alteration = Alteration { env, table, extras };
    for operation in &alter.operations {
        alteration.apply(txn, operation)?;
    }
    let Alteration { table, extras, .. } = alteration;
    persist_table(txn, &table)?;
    persist_table_extras(txn, &table.schema, table.id, &extras)
}

struct Alteration<'a> {
    env: &'a SchemaEnv<'a>,
    table: TableDef,
    extras: TableExtras,
}

impl Alteration<'_> {
    fn apply(&mut self, txn: &mut Transaction, operation: &AlterOperation) -> Result<(), DbError> {
        match operation {
            AlterOperation::AddColumn {
                column,
                constraints,
                if_not_exists,
                position,
                implicit_default,
            } => {
                if visible_column(&self.table, &column.name).is_ok() {
                    if *if_not_exists {
                        return Ok(());
                    }
                    return Err(DbError::ColumnAlreadyExists(column.name.clone()));
                }
                self.add_column(txn, column, position.as_ref(), *implicit_default)?;
                constraints
                    .iter()
                    .try_for_each(|constraint| self.add_constraint(txn, constraint))
            }
            AlterOperation::RedefineColumn(redefinition) => self.redefine_column(txn, redefinition),
            AlterOperation::RestartKeys(next) => self.restart_keys(txn, *next),
            AlterOperation::DropIndex(name) => self.drop_index(txn, name),
            AlterOperation::AddConstraint(constraint) => self.add_constraint(txn, constraint),
            AlterOperation::DropColumns {
                names,
                if_exists,
                cascade,
            } => self.drop_columns(txn, names, *if_exists, *cascade),
            AlterOperation::SetUnused { names, cascade } => self.set_unused(txn, names, *cascade),
            AlterOperation::DropConstraint {
                name,
                if_exists,
                cascade,
            } => self.drop_constraint(txn, name, *if_exists, *cascade),
            AlterOperation::DropPrimaryKey { cascade } => {
                let name = self
                    .table
                    .indexes
                    .iter()
                    .find(|index| index.constraint == Some(ConstraintProvenance::PrimaryKey))
                    .map(|index| index.name.clone())
                    .ok_or(DbError::ConstraintMissing {
                        name: None,
                        action: ConstraintAction::Drop,
                    })?;
                self.drop_constraint(txn, &name, false, *cascade)
            }
            AlterOperation::SetConstraintState { name, state } => {
                self.set_constraint_state(txn, name, *state)
            }
            AlterOperation::ValidateConstraint(name) => {
                // Validation checks stored rows; it does not turn on a
                // constraint that is disabled.
                if self.constraint_state(name)?.enabled {
                    self.set_constraint_state(txn, name, ConstraintState::ENABLED_VALIDATED)?;
                }
                Ok(())
            }
            AlterOperation::ModifyColumn(change) => self.modify_column(txn, change),
            AlterOperation::RenameColumn { from, to, spelling } => {
                self.rename_column(txn, from, to, spelling)
            }
            AlterOperation::RenameTable(name) => self.rename_table(txn, name),
            AlterOperation::RenameIndex { from, to } => {
                let table = &mut self.table;
                let index = table
                    .indexes
                    .iter_mut()
                    .find(|index| index.name == *from)
                    .ok_or_else(|| DbError::DropTargetMissing {
                        kind: trixdb_core::ObjectKind::Index,
                        name: from.clone(),
                    })?;
                index.name.clone_from(&to.key);
                index.spelling.clone_from(&to.spelling);
                Ok(())
            }
            AlterOperation::SetIndexVisible { name, visible } => {
                let index = self
                    .table
                    .indexes
                    .iter_mut()
                    .find(|index| index.name == *name)
                    .ok_or_else(|| DbError::DropTargetMissing {
                        kind: trixdb_core::ObjectKind::Index,
                        name: name.clone(),
                    })?;
                index.attributes.invisible = !*visible;
                Ok(())
            }
            AlterOperation::SetColumnVisible { name, visible } => {
                let slot = super::visible_column(&self.table, name)?;
                self.table.columns[slot].invisible = !*visible;
                Ok(())
            }
            AlterOperation::SetOptions(options) => {
                self.extras.options = options.recorded.clone();
                if let Some(comment) = &options.comment {
                    persist_table_comment(txn, &self.table.schema, &self.table.name, comment)?;
                }
                if let Some(next) = options.next_key {
                    self.restart_keys(txn, next)?;
                }
                Ok(())
            }
        }
    }

    /// The slot a column at `position` gets, counted without the column `moving`.
    fn slot_at(
        &self,
        position: Option<&ColumnPosition>,
        moving: Option<usize>,
    ) -> Result<usize, DbError> {
        let end = insert_position(&self.table) - usize::from(moving.is_some());
        Ok(match position {
            None => end,
            Some(ColumnPosition::First) => 0,
            Some(ColumnPosition::After(name)) => {
                let slot = visible_column(&self.table, name)?;
                slot + usize::from(moving.is_none_or(|from| from > slot))
            }
        })
    }

    /// Put the column in `from` at `to`, in the definition and in every row.
    fn move_column(
        &mut self,
        txn: &mut Transaction,
        from: usize,
        to: usize,
    ) -> Result<(), DbError> {
        if from == to {
            return Ok(());
        }
        let old = self.table.clone();
        let column = self.table.columns.remove(from);
        self.table.columns.insert(to, column);
        let moved = |slot: usize| {
            if slot == from {
                to
            } else {
                let closed = slot - usize::from(slot > from);
                closed + usize::from(closed >= to)
            }
        };
        remap_slots(&mut self.table, moved);
        let map: Vec<Option<usize>> = (0..old.columns.len())
            .map(|slot| Some(moved(slot)))
            .collect();
        self.remap_references(txn, &old, &map, false)?;
        for (partition, key, mut values) in stored_rows(txn, &old)? {
            let value = values.remove(from);
            values.insert(to, value);
            rewrite_visible_payload(txn, &self.table, partition, key, &values)?;
        }
        Ok(())
    }

    fn redefine_column(
        &mut self,
        txn: &mut Transaction,
        redefinition: &ColumnRedefinition,
    ) -> Result<(), DbError> {
        let change = &redefinition.change;
        let slot = visible_column(&self.table, &change.name)?;
        let extras = self.extras.columns.get(&change.name);
        if extras.is_some_and(|extras| extras.generated_expr_sql.is_some()) {
            return Err(DbError::Unsupported("redefining a generated column".into()));
        }
        let identity = extras.is_some_and(|extras| extras.identity.is_some());
        if identity != redefinition.auto_increment {
            return Err(DbError::Unsupported(
                "adding or removing AUTO_INCREMENT on an existing column".into(),
            ));
        }
        if let Some(data_type) = &change.data_type {
            self.change_type(
                txn,
                slot,
                data_type.clone(),
                change.declared_type.clone(),
                true,
            )?;
        }
        let says = |edit: fn(&ColumnEdit) -> bool| change.edits.iter().any(edit);
        let key = self.table.primary_key.contains(&slot);
        let mut edits = Vec::new();
        if says(|edit| matches!(edit, ColumnEdit::NotNull)) {
            edits.push(ColumnEdit::NotNull);
        } else if !key || says(|edit| matches!(edit, ColumnEdit::Null)) {
            // A key column stays mandatory unless the statement insists.
            edits.push(ColumnEdit::Null);
        }
        if !identity {
            edits.push(
                change
                    .edits
                    .iter()
                    .find(|edit| matches!(edit, ColumnEdit::Default(_)))
                    .cloned()
                    .unwrap_or(ColumnEdit::DropDefault),
            );
        }
        self.modify_column(
            txn,
            &ColumnChange {
                name: change.name.clone(),
                data_type: None,
                declared_type: None,
                edits,
                default_on_null: false,
                options: None,
            },
        )?;
        if redefinition.position.is_some() {
            let to = self.slot_at(redefinition.position.as_ref(), Some(slot))?;
            self.move_column(txn, slot, to)?;
        }
        match &redefinition.rename {
            Some((name, spelling)) => self.rename_column(txn, &change.name, name, spelling),
            None => Ok(()),
        }
    }

    fn restart_keys(&self, txn: &mut Transaction, next: i64) -> Result<(), DbError> {
        let Some((slot, identity)) =
            self.table
                .columns
                .iter()
                .enumerate()
                .find_map(|(slot, column)| {
                    let extras = self.extras.columns.get(&column.name)?;
                    Some((slot, extras.identity.as_ref()?))
                })
        else {
            // A table without such a column accepts the option and ignores it.
            return Ok(());
        };
        let largest = stored_rows(txn, &self.table)?
            .iter()
            .filter_map(|(_, _, values)| values.get(slot)?.as_i64_lossless())
            .max()
            .unwrap_or(0);
        let sequence = self
            .env
            .catalog
            .sequence(&identity.sequence_schema, &identity.sequence_name)
            .ok_or_else(|| DbError::Internal("identity without its sequence".into()))?;
        trixdb_catalog::write_sequence_state(txn, sequence.id, largest.max(next - 1));
        Ok(())
    }

    fn drop_index(&mut self, txn: &mut Transaction, name: &str) -> Result<(), DbError> {
        let at = self
            .table
            .indexes
            .iter()
            .position(|index| index.name == name)
            .ok_or_else(|| DbError::DropTargetMissing {
                kind: trixdb_core::ObjectKind::Index,
                name: name.to_lowercase(),
            })?;
        let index = self.table.indexes[at].clone();
        let covers = |index: &IndexDef, columns: &[usize]| {
            index.columns.len() >= columns.len()
                && index
                    .columns
                    .iter()
                    .zip(columns)
                    .all(|(column, slot)| column.column_idx == *slot)
        };
        // A foreign key keeps an index that starts with its columns.
        let needed = self.table.foreign_keys.iter().any(|key| {
            covers(&index, &key.columns)
                && !self.table.primary_key.starts_with(&key.columns)
                && !self
                    .table
                    .indexes
                    .iter()
                    .enumerate()
                    .any(|(other, index)| other != at && covers(index, &key.columns))
        });
        if needed {
            return Err(DbError::ReferencedKeyInUse {
                target: ReferencedTarget::Key,
                name: name.to_lowercase(),
                referencing: None,
            });
        }
        if index.constraint.is_some() {
            return self.drop_constraint(txn, name, false, false);
        }
        ensure_index_not_referenced(self.env.catalog, &self.table, &index)?;
        clear_index(txn, &self.table, &index)?;
        self.table.indexes.remove(at);
        Ok(())
    }

    fn add_column(
        &mut self,
        txn: &mut Transaction,
        column: &TableColumn,
        position: Option<&ColumnPosition>,
        implicit_default: bool,
    ) -> Result<(), DbError> {
        let env = self.env;
        let creation = env.creation();
        let mut def = column_def(column, &creation)?;
        let has_rows = !stored_rows(txn, &self.table)?.is_empty();
        if !column.nullable
            && column.default.is_none()
            && column.identity.is_none()
            && column.generated.is_none()
            && has_rows
            && !(implicit_default && zero_value(&def.data_type).is_some())
        {
            return Err(DbError::Rule(Rule::MandatoryColumnNeedsEmptyTable));
        }
        let at = self.slot_at(position, None)?;
        if let Some(identity) = &column.identity {
            let (identity, default) = create_identity(
                txn,
                env.storage,
                identity,
                &self.table.schema,
                self.table.id,
                at,
            )?;
            def.default_sql = Some(default);
            def.default_creation = Some(creation.clone());
            self.extras
                .columns
                .entry(column.name.clone())
                .or_default()
                .identity = Some(identity);
        }
        if column.default_on_null {
            self.extras
                .columns
                .entry(column.name.clone())
                .or_default()
                .default_on_null = true;
        }
        if let Some(sql) = &column.generated {
            env.bind_row(&self.table, sql, &creation)?;
            let extras = self.extras.columns.entry(column.name.clone()).or_default();
            extras.generated_expr_sql = Some(sql.clone());
            extras.generated_creation = Some(creation.clone());
        }
        let old = self.table.clone();
        shift_slots(&mut self.table, at);
        self.table.columns.insert(at, def);
        if position.is_some() {
            let map: Vec<Option<usize>> = (0..old.columns.len())
                .map(|slot| Some(slot + usize::from(slot >= at)))
                .collect();
            self.remap_references(txn, &old, &map, false)?;
        }
        if column.default.is_some() {
            env.check_default(&self.table, at)?;
        }
        if !has_rows {
            return Ok(());
        }
        match &column.generated {
            Some(sql) => fill_generated(txn, env, &self.table, at, sql, &creation),
            None => self.fill_default(txn, at, column.identity.is_some(), &creation),
        }
    }

    /// Give the rows stored before a column existed its default. The default is
    /// bound once, so every row sees one statement clock; a sequence it reads
    /// still advances per row.
    fn fill_default(
        &self,
        txn: &mut Transaction,
        slot: usize,
        identity: bool,
        creation: &CreationContext,
    ) -> Result<(), DbError> {
        let env = self.env;
        let column = &self.table.columns[slot];
        let bound = match &column.default_sql {
            Some(sql) => {
                let bound = env
                    .compiler
                    .bind_definition(DefinitionExpr {
                        table: &self.table,
                        sql,
                        creation: column.default_creation.as_ref().unwrap_or(creation),
                        role: DefinitionRole::Default {
                            caller: env.config,
                            clock: env.clock(),
                            identity,
                        },
                    })
                    .map_err(|fault| fault.condition)?;
                Some(self.resolve_sequences(txn, bound)?)
            }
            None => None,
        };
        let mut currval = SequenceCurrval::new();
        let empty = Row::new(Vec::new());
        let mysql = env.mysql();
        for (partition, key, mut values) in stored_rows(txn, &self.table)? {
            let value = match &bound {
                Some(DefaultSource::Expression(expr)) => {
                    allocate_for_row_exprs(env.storage, env.catalog, expr, &mut currval)?[0]
                        .eval(&empty)?
                }
                Some(DefaultSource::NewIdentity(sequence)) => {
                    Value::Int64(trixdb_catalog::next_sequence_value_in_txn(txn, sequence)?)
                }
                None if !column.nullable => zero_value(&column.data_type).unwrap_or(Value::Null),
                None => Value::Null,
            };
            values.insert(slot, coerce_column(value, column, mysql.as_deref())?);
            rewrite_visible_payload(txn, &self.table, partition, key, &values)?;
        }
        Ok(())
    }

    fn resolve_sequences(
        &self,
        txn: &Transaction,
        bound: BoundExpr,
    ) -> Result<DefaultSource, DbError> {
        use trixdb_ir::expr::ExprKind;
        // The backing sequence of an identity added by this statement is in
        // the transaction, not yet in the catalog cut.
        if let ExprKind::SequenceRef { schema, name, .. } = bound.node()
            && self.env.catalog.sequence(schema, name).is_none()
        {
            let state = trixdb_catalog::Catalog::read_state(txn)?;
            let sequence = state
                .sequence(schema, name)
                .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
            return Ok(DefaultSource::NewIdentity(sequence));
        }
        Ok(DefaultSource::Expression(resolve_dml_sequence_refs(
            vec![bound],
            self.env.catalog,
        )?))
    }

    fn add_constraint(
        &mut self,
        txn: &mut Transaction,
        constraint: &TableConstraint,
    ) -> Result<(), DbError> {
        let env = self.env;
        let nulls = env.config.semantics().unique_nulls;
        let index =
            |table: &TableDef, name, spelling: String, key: &[usize], kind, constraint, state| {
                IndexDef {
                    id: next_index_id(table),
                    name,
                    columns: key_columns(key),
                    unique: true,
                    kind,
                    nulls,
                    spelling,
                    constraint: Some(constraint),
                    state,
                    attributes: Default::default(),
                    key_index: None,
                }
            };
        match constraint {
            TableConstraint::PrimaryKey {
                name,
                columns,
                state,
            } => {
                if self
                    .table
                    .indexes
                    .iter()
                    .any(|index| index.constraint == Some(ConstraintProvenance::PrimaryKey))
                {
                    return Err(DbError::PrimaryKeyExists);
                }
                let state = *state;
                let spelling = name
                    .as_ref()
                    .map(|label| label.spelling.clone())
                    .unwrap_or_default();
                let key = self.key_slots(columns)?;
                reject_zoned_key(&self.table.columns, key.iter().copied())?;
                let name = self.key_name(name, |table| format!("SYS_C{}_PK", table.id))?;
                validate_mysql_partition_key_columns(&self.table, &key, &name)?;
                if !state.enabled {
                    let index = index(
                        &self.table,
                        name,
                        spelling,
                        &key,
                        IndexKind::Secondary,
                        ConstraintProvenance::PrimaryKey,
                        state,
                    );
                    self.table.indexes.push(index);
                    return Ok(());
                }
                let rows = stored_rows(txn, &self.table)?;
                self.refuse_nulls(&rows, &key)?;
                let old = self.table.clone();
                self.require_key_columns(&key);
                self.table.primary_key.clone_from(&key);
                let index = index(
                    &self.table,
                    name,
                    spelling,
                    &key,
                    IndexKind::PrimaryAlias,
                    ConstraintProvenance::PrimaryKey,
                    state,
                );
                self.table.indexes.push(index);
                self.rewrite_rows(txn, &old, rows)
            }
            TableConstraint::Unique {
                name,
                columns,
                state,
            } => {
                let state = *state;
                let spelling = name
                    .as_ref()
                    .map(|label| label.spelling.clone())
                    .unwrap_or_default();
                let key = self.key_slots(columns)?;
                reject_zoned_key(&self.table.columns, key.iter().copied())?;
                let name = self.key_name(name, |table| {
                    format!("SYS_C{}_U{}", table.id, table.indexes.len())
                })?;
                validate_mysql_partition_key_columns(&self.table, &key, &name)?;
                let index = index(
                    &self.table,
                    name,
                    spelling,
                    &key,
                    IndexKind::Secondary,
                    ConstraintProvenance::Unique,
                    state,
                );
                let guarded = state.enabled && state.validated;
                self.build(txn, &index, guarded)?;
                self.table.indexes.push(index);
                Ok(())
            }
            TableConstraint::Check {
                name,
                column,
                sql,
                state,
            } => {
                let check = define_check(env, &self.table, name, column.as_deref(), sql, *state)?;
                if check.state.enabled && check.state.validated {
                    self.validate_check(txn, &check.name, sql)?;
                }
                self.table.checks.push(check);
                Ok(())
            }
            TableConstraint::ForeignKey { .. } => {
                let key = define_foreign_key(
                    env.catalog,
                    env.config.semantics().dialect,
                    &self.table,
                    constraint,
                )?;
                if key.state.enabled && key.state.validated {
                    let rows = row_values(stored_rows(txn, &self.table)?);
                    self.validate_foreign_key(txn, &key, &rows)?;
                }
                backing_foreign_key_index(
                    &mut self.table,
                    env.config.semantics().dialect,
                    &key,
                    env.config.semantics().unique_nulls,
                );
                self.table.foreign_keys.push(key);
                Ok(())
            }
            TableConstraint::Index(spec) if spec.kind == IndexKind::Fulltext => {
                self.add_fulltext_index(spec)
            }
            TableConstraint::Index(spec) if spec.attributes.spatial => {
                validate_spatial_index(&self.table.columns, spec)?;
                let (IndexKey::Column { name, .. }, _) = &spec.keys[0] else {
                    return Err(DbError::Unsupported(
                        "expression keys in a table index require a standalone CREATE INDEX".into(),
                    ));
                };
                let slot = visible_column(&self.table, name)?;
                let (name, spelling) = match &spec.name {
                    Some(label) => (label.key.clone(), label.spelling.clone()),
                    None => (name.clone(), String::new()),
                };
                if self.table.indexes.iter().any(|index| index.name == name)
                    || env.catalog.find_index(&self.table.schema, &name).is_some()
                {
                    return Err(DbError::IndexAlreadyExists(format!(
                        "{}.{}",
                        self.table.schema, name
                    )));
                }
                let index = IndexDef {
                    id: next_index_id(&self.table),
                    name,
                    columns: key_columns(&[slot]),
                    unique: false,
                    kind: IndexKind::Secondary,
                    nulls,
                    spelling,
                    constraint: None,
                    state: ConstraintState::ENABLED_VALIDATED,
                    attributes: spec.attributes.clone(),
                    key_index: None,
                };
                self.build(txn, &index, false)?;
                self.table.indexes.push(index);
                Ok(())
            }
            TableConstraint::Index(spec) if spec.unique && spec.kind == IndexKind::Secondary => {
                let mut columns = Vec::with_capacity(spec.keys.len());
                for (key, desc) in &spec.keys {
                    let IndexKey::Column { name, prefix } = key else {
                        return Err(DbError::Unsupported(
                            "expression keys in ALTER TABLE require a standalone CREATE INDEX"
                                .into(),
                        ));
                    };
                    if prefix.is_some() {
                        return Err(DbError::Unsupported(
                            "prefix lengths are not supported in ALTER TABLE unique indexes".into(),
                        ));
                    }
                    columns.push(trixdb_catalog::IndexColumnDef {
                        column_idx: visible_column(&self.table, name)?,
                        desc: *desc,
                        prefix: *prefix,
                    });
                }
                reject_zoned_key(
                    &self.table.columns,
                    columns.iter().map(|column| column.column_idx),
                )?;
                let fallback = columns
                    .first()
                    .map(|column| self.table.columns[column.column_idx].name.clone())
                    .ok_or_else(|| DbError::Syntax("unique index requires columns".into()))?;
                let name = spec
                    .name
                    .as_ref()
                    .map_or(fallback, |label| label.key.clone());
                if self.table.indexes.iter().any(|index| index.name == name)
                    || self
                        .env
                        .catalog
                        .find_index(&self.table.schema, &name)
                        .is_some()
                {
                    return Err(DbError::IndexAlreadyExists(format!(
                        "{}.{}",
                        self.table.schema, name
                    )));
                }
                validate_mysql_partition_key_columns(
                    &self.table,
                    &columns
                        .iter()
                        .map(|column| column.column_idx)
                        .collect::<Vec<_>>(),
                    &name,
                )?;
                let index = IndexDef {
                    id: next_index_id(&self.table),
                    name,
                    columns,
                    unique: true,
                    kind: IndexKind::Secondary,
                    nulls,
                    spelling: spec
                        .name
                        .as_ref()
                        .map(|label| label.spelling.clone())
                        .unwrap_or_default(),
                    constraint: spec
                        .declared_constraint
                        .then_some(ConstraintProvenance::Unique),
                    state: ConstraintState::ENABLED_VALIDATED,
                    attributes: spec.attributes.clone(),
                    key_index: None,
                };
                self.build(txn, &index, true)?;
                self.table.indexes.push(index);
                Ok(())
            }
            TableConstraint::Index(_) => Err(DbError::Unsupported(
                "index constraints are not supported in ALTER TABLE".into(),
            )),
        }
    }

    fn add_fulltext_index(
        &mut self,
        spec: &trixdb_compiler_port::schema::NewIndex,
    ) -> Result<(), DbError> {
        if spec.unique {
            return Err(DbError::Unsupported(
                "FULLTEXT indexes cannot be unique".into(),
            ));
        }
        let mut columns = Vec::with_capacity(spec.keys.len());
        for (key, desc) in &spec.keys {
            let trixdb_compiler_port::schema::IndexKey::Column { name, prefix } = key else {
                return Err(DbError::Unsupported(
                    "expression keys are not supported in FULLTEXT indexes".into(),
                ));
            };
            let slot = super::visible_column(&self.table, name)?;
            columns.push(trixdb_catalog::IndexColumnDef {
                column_idx: slot,
                desc: *desc,
                prefix: *prefix,
            });
        }
        validate_fulltext_columns(&self.table.columns, &columns)?;
        let fallback = spec
            .keys
            .first()
            .and_then(|(key, _)| match key {
                trixdb_compiler_port::schema::IndexKey::Column { name, .. } => Some(name.clone()),
                trixdb_compiler_port::schema::IndexKey::Expression { .. } => None,
            })
            .unwrap_or_else(|| format!("IX_{}_{}", self.table.id, self.table.indexes.len()));
        let spelling = spec
            .name
            .as_ref()
            .map(|label| label.spelling.clone())
            .unwrap_or_default();
        let name = spec
            .name
            .as_ref()
            .map(|label| label.key.clone())
            .unwrap_or(fallback);
        if self.table.indexes.iter().any(|index| index.name == name) {
            return Err(DbError::IndexAlreadyExists(format!(
                "{}.{}",
                self.table.schema, name
            )));
        }
        self.table.indexes.push(IndexDef {
            id: next_index_id(&self.table),
            name,
            columns,
            unique: false,
            kind: IndexKind::Fulltext,
            nulls: self.env.config.semantics().unique_nulls,
            spelling,
            constraint: None,
            state: ConstraintState::ENABLED_VALIDATED,
            attributes: spec.attributes.clone(),
            key_index: None,
        });
        Ok(())
    }

    fn key_slots(&self, columns: &[String]) -> Result<Vec<usize>, DbError> {
        columns
            .iter()
            .map(|column| visible_column(&self.table, column))
            .collect()
    }

    /// The name of a new key constraint, which is also its index's name.
    fn key_name(
        &self,
        name: &Option<trixdb_catalog::Label>,
        generated: impl FnOnce(&TableDef) -> String,
    ) -> Result<String, DbError> {
        if let Some(name) = name
            && self
                .table
                .indexes
                .iter()
                .any(|index| index.name == name.key)
        {
            return Err(DbError::ConstraintNameInUse(name.key.clone()));
        }
        constraint_name(self.env.catalog, &self.table, name, || {
            generated(&self.table)
        })
    }

    fn build(&self, txn: &mut Transaction, index: &IndexDef, guarded: bool) -> Result<(), DbError> {
        build_index(
            txn,
            &self.table,
            index,
            guarded,
            self.env.cancel,
            self.env.unique_build_budget,
        )
    }

    fn refuse_nulls(&self, rows: &[RawRow], key: &[usize]) -> Result<(), DbError> {
        for (_, _, values) in rows {
            for slot in key {
                if values.get(*slot).is_none_or(Value::is_null) {
                    return Err(DbError::ColumnHasNulls {
                        column: self.table.columns.get(*slot).map(|c| c.name.clone()),
                    });
                }
            }
        }
        Ok(())
    }

    /// Replace every stored row and index entry written under `old` by the
    /// working definition's form of `rows`.
    fn rewrite_rows(
        &self,
        txn: &mut Transaction,
        old: &TableDef,
        rows: Vec<RawRow>,
    ) -> Result<(), DbError> {
        remove_rows(txn, old, &rows)?;
        self.write_rows(txn, rows)
    }

    fn write_rows(&self, txn: &mut Transaction, rows: Vec<RawRow>) -> Result<(), DbError> {
        let mut scratch = crate::rowstore::WriteScratch::default();
        for (partition, _, values) in rows {
            publish_visible_row(
                txn,
                self.env.catalog,
                &self.table,
                partition,
                &values,
                &mut scratch,
            )?;
        }
        Ok(())
    }

    /// Give rows a fresh hidden row id as their physical key.
    fn assign_rowids(&self, rows: &mut [RawRow], slot: usize) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        let first = allocate_table_rowids(self.env.storage, self.table.id, rows.len() as u64)?;
        for (offset, (_, _, values)) in rows.iter_mut().enumerate() {
            let rowid = first
                .checked_add(offset as i64)
                .map(Value::Int64)
                .ok_or_else(|| DbError::Internal("row id overflow".into()))?;
            if slot < values.len() {
                values[slot] = rowid;
            } else {
                values.push(rowid);
            }
        }
        Ok(())
    }

    fn validate_check(&self, txn: &Transaction, name: &str, sql: &str) -> Result<(), DbError> {
        let creation = self
            .table
            .checks
            .iter()
            .find(|check| check.name == name)
            .and_then(|check| check.creation.clone())
            .unwrap_or_else(|| self.env.creation());
        let bound = self.env.bind_row(&self.table, sql, &creation)?;
        for (_, _, values) in stored_rows(txn, &self.table)? {
            if bound.eval(&Row::new(values))?.truthy() == Some(false) {
                return Err(DbError::CheckViolation {
                    schema: self.table.schema.clone(),
                    table: self.table.display_spelling().to_string(),
                    constraint: name.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Check stored rows against a foreign key. A self-reference resolves in
    /// the working definition, whose rows are the ones being checked.
    fn validate_foreign_key(
        &self,
        txn: &Transaction,
        key: &trixdb_catalog::ForeignKeyDef,
        rows: &[Vec<Value>],
    ) -> Result<(), DbError> {
        validate_foreign_key_rows(txn, self.env.catalog, &self.table, key, rows)
    }

    fn constraint_state(&self, name: &str) -> Result<ConstraintState, DbError> {
        let table = &self.table;
        table
            .indexes
            .iter()
            .find(|index| index.constraint.is_some() && index.name == name)
            .map(|index| index.state)
            .or_else(|| {
                table
                    .checks
                    .iter()
                    .find(|c| c.name == name)
                    .map(|c| c.state)
            })
            .or_else(|| {
                table
                    .foreign_keys
                    .iter()
                    .find(|key| key.name == name)
                    .map(|key| key.state)
            })
            .ok_or_else(|| DbError::ConstraintMissing {
                name: Some(name.to_string()),
                action: ConstraintAction::Validate,
            })
    }

    fn set_constraint_state(
        &mut self,
        txn: &mut Transaction,
        name: &str,
        state: ConstraintState,
    ) -> Result<(), DbError> {
        self.constraint_state(name)?;
        let checked = state.enabled && state.validated;
        if let Some(at) = self
            .table
            .indexes
            .iter()
            .position(|index| index.constraint.is_some() && index.name == name)
        {
            return if self.table.indexes[at].constraint == Some(ConstraintProvenance::PrimaryKey) {
                self.set_primary_key_state(txn, at, state)
            } else {
                if checked {
                    let index = self.table.indexes[at].clone();
                    clear_index(txn, &self.table, &index)?;
                    self.build(txn, &index, true).map_err(enable_violation)?;
                }
                self.table.indexes[at].state = if state.enabled {
                    state
                } else {
                    ConstraintState::DISABLED
                };
                Ok(())
            };
        }
        if let Some(at) = self
            .table
            .checks
            .iter()
            .position(|check| check.name == name)
        {
            if checked {
                let sql = self.table.checks[at].expr_sql.clone();
                self.validate_check(txn, name, &sql)
                    .map_err(|error| match error {
                        DbError::CheckViolation { .. } => DbError::Rule(Rule::EnableCheckViolation),
                        other => other,
                    })?;
            }
            self.table.checks[at].state = state;
            return Ok(());
        }
        if let Some(at) = self
            .table
            .foreign_keys
            .iter()
            .position(|key| key.name == name)
        {
            if checked {
                let rows = row_values(stored_rows(txn, &self.table)?);
                let key = self.table.foreign_keys[at].clone();
                self.validate_foreign_key(txn, &key, &rows)
                    .map_err(|error| match error {
                        DbError::ForeignKeyParentMissing(_) => {
                            DbError::Rule(Rule::EnableForeignKeyViolation)
                        }
                        other => other,
                    })?;
            }
            self.table.foreign_keys[at].state = state;
        }
        Ok(())
    }

    /// An enforced primary key is the physical row key; a disabled one leaves
    /// the rows keyed by a hidden row id.
    fn set_primary_key_state(
        &mut self,
        txn: &mut Transaction,
        at: usize,
        state: ConstraintState,
    ) -> Result<(), DbError> {
        if !state.enabled {
            if self.table.indexes[at].kind == IndexKind::PrimaryAlias {
                let old = self.table.clone();
                let mut rows = stored_rows(txn, &old)?;
                remove_rows(txn, &old, &rows)?;
                self.table.indexes[at].kind = IndexKind::Secondary;
                self.release_key_columns();
                let slot = rowid_slot(&mut self.table);
                self.table.primary_key = vec![slot];
                self.assign_rowids(&mut rows, slot)?;
                self.write_rows(txn, rows)?;
            }
            self.table.indexes[at].state = ConstraintState::DISABLED;
            return Ok(());
        }
        let key: Vec<usize> = self.table.indexes[at]
            .columns
            .iter()
            .map(|column| column.column_idx)
            .collect();
        if state.validated {
            let mut rows = stored_rows(txn, &self.table)?;
            self.refuse_nulls(&rows, &key)?;
            self.refuse_duplicates(&self.table.indexes[at], &rows)?;
            let hidden = match self.table.primary_key.as_slice() {
                [slot] if is_rowid(&self.table.columns[*slot]) => Some(*slot),
                _ => None,
            };
            if let Some(slot) = hidden {
                let old = self.table.clone();
                remove_rows(txn, &old, &rows)?;
                if slot + 1 == self.table.columns.len() {
                    self.table.columns.pop();
                    for (_, _, values) in &mut rows {
                        values.truncate(slot);
                    }
                }
                self.require_key_columns(&key);
                self.table.primary_key = key;
                self.table.indexes[at].kind = IndexKind::PrimaryAlias;
                self.table.indexes[at].state = state;
                return self.write_rows(txn, rows);
            }
        }
        self.table.indexes[at].state = state;
        Ok(())
    }

    fn refuse_duplicates(&self, index: &IndexDef, rows: &[RawRow]) -> Result<(), DbError> {
        let mut seen = HashSet::new();
        for (_, _, row) in rows {
            let values = self.table.index_values(index, row);
            if !index.nulls.guard_required(&values) {
                continue;
            }
            let key = self.table.canonical_index(index, &values)?;
            if !seen.insert(key_codec::encode_composite_key(&key, &[])) {
                return Err(DbError::Rule(Rule::EnableUniqueViolation));
            }
        }
        Ok(())
    }

    /// Remove the foreign keys of other tables that `affected` selects, or
    /// refuse without `cascade`.
    fn release_references(
        &self,
        txn: &mut Transaction,
        cascade: bool,
        affected: impl Fn(&trixdb_catalog::ForeignKeyDef) -> Option<(ReferencedTarget, String)>,
    ) -> Result<(), DbError> {
        let mut released: BTreeSet<u32> = BTreeSet::new();
        for (child, key) in referencing(self.env.catalog, &self.table) {
            if child.id == self.table.id {
                continue;
            }
            let Some((target, name)) = affected(&key) else {
                continue;
            };
            if !cascade {
                return Err(DbError::ReferencedKeyInUse {
                    target,
                    name,
                    referencing: Some(child.display_spelling().to_string()),
                });
            }
            if !released.insert(child.id) {
                continue;
            }
            // One write per child: several of its keys may be affected.
            let mut updated = child.as_ref().clone();
            updated.foreign_keys.retain(|key| {
                !(key.parent_schema == self.table.schema
                    && key.parent_table == self.table.name
                    && affected(key).is_some())
            });
            persist_table(txn, &updated)?;
        }
        Ok(())
    }

    fn drop_constraint(
        &mut self,
        txn: &mut Transaction,
        name: &str,
        if_exists: bool,
        cascade: bool,
    ) -> Result<(), DbError> {
        if !has_constraint(&self.table, name) {
            if if_exists {
                return Ok(());
            }
            return Err(DbError::ConstraintMissing {
                name: Some(name.to_string()),
                action: ConstraintAction::Drop,
            });
        }
        let Some(at) = self
            .table
            .indexes
            .iter()
            .position(|index| index.constraint.is_some() && index.name == name)
        else {
            self.table.checks.retain(|check| check.name != name);
            self.table.foreign_keys.retain(|key| key.name != name);
            return Ok(());
        };
        let index = self.table.indexes[at].clone();
        let key: Vec<usize> = index
            .columns
            .iter()
            .map(|column| column.column_idx)
            .collect();
        self.release_references(txn, cascade, |foreign| {
            (foreign.parent_columns == key).then(|| (ReferencedTarget::Key, name.to_string()))
        })?;
        if index.constraint != Some(ConstraintProvenance::PrimaryKey) {
            clear_index(txn, &self.table, &index)?;
            self.table.indexes.remove(at);
            return Ok(());
        }
        let old = self.table.clone();
        let mut rows = stored_rows(txn, &old)?;
        remove_rows(txn, &old, &rows)?;
        self.table.indexes.remove(at);
        if index.kind == IndexKind::PrimaryAlias {
            self.release_key_columns();
            let slot = rowid_slot(&mut self.table);
            self.table.primary_key = vec![slot];
            self.assign_rowids(&mut rows, slot)?;
        }
        self.write_rows(txn, rows)
    }

    /// What the stored text of constraints and generated columns reads, so a
    /// column is never pulled out from under an expression.
    fn refuse_generated_readers(&self, slots: &HashSet<usize>) -> Result<(), DbError> {
        for (name, extras) in &self.extras.columns {
            let Some(sql) = &extras.generated_expr_sql else {
                continue;
            };
            let Some(own) = self.table.column_index(name) else {
                continue;
            };
            if slots.contains(&own) {
                continue;
            }
            let creation = extras
                .generated_creation
                .as_ref()
                .unwrap_or(&self.table.creation);
            let read = self.columns_read(sql, creation)?;
            if let Some(slot) = read.iter().find(|slot| slots.contains(slot)) {
                return Err(DbError::Unsupported(format!(
                    "column {} is read by the generated column {name}",
                    self.table.columns[*slot].name
                )));
            }
        }
        Ok(())
    }

    fn columns_read(
        &self,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<HashSet<usize>, DbError> {
        let mut read = Vec::new();
        collect_expr_columns(&self.env.bind_row(&self.table, sql, creation)?, &mut read);
        Ok(read.into_iter().collect())
    }

    /// Checks that read any of `slots`, with whether they also read others.
    fn checks_reading(&self, slots: &HashSet<usize>) -> Result<Vec<(String, bool)>, DbError> {
        let mut found = Vec::new();
        for check in &self.table.checks {
            let creation = check.creation.as_ref().unwrap_or(&self.table.creation);
            let read = self.columns_read(&check.expr_sql, creation)?;
            if !read.is_disjoint(slots) {
                found.push((check.name.clone(), !read.is_subset(slots)));
            }
        }
        Ok(found)
    }

    fn refuse_dropping_all(&self, slots: &HashSet<usize>) -> Result<(), DbError> {
        let remaining = self
            .table
            .columns
            .iter()
            .enumerate()
            .any(|(slot, column)| !column.hidden && !slots.contains(&slot));
        if remaining {
            Ok(())
        } else {
            Err(DbError::CannotDropAllColumns)
        }
    }

    /// Forget the comment, extras and identity sequence of a column.
    fn forget_column(&mut self, txn: &mut Transaction, name: &str) {
        delete_column_comment(txn, &self.table.schema, &self.table.name, name);
        if let Some(extras) = self.extras.columns.remove(name)
            && let Some(identity) = extras.identity
            && let Some(sequence) = self
                .env
                .catalog
                .sequence(&identity.sequence_schema, &identity.sequence_name)
        {
            delete_sequence_catalog_entry(txn, &sequence);
        }
    }

    fn drop_columns(
        &mut self,
        txn: &mut Transaction,
        names: &[String],
        if_exists: bool,
        cascade: bool,
    ) -> Result<(), DbError> {
        let mut slots = HashSet::new();
        for name in names {
            match visible_column(&self.table, name) {
                Ok(slot) => {
                    slots.insert(slot);
                }
                Err(_) if if_exists => {}
                Err(error) => return Err(error),
            }
        }
        if slots.is_empty() {
            return Ok(());
        }
        self.refuse_dropping_all(&slots)?;
        if self
            .table
            .partition
            .as_ref()
            .is_some_and(|spec| spec.key_columns().iter().any(|slot| slots.contains(slot)))
        {
            return Err(DbError::Partition(
                "cannot drop partitioning key column".into(),
            ));
        }
        self.refuse_generated_readers(&slots)?;
        let checks = self.checks_reading(&slots)?;
        let spans = |key: &mut dyn Iterator<Item = usize>| {
            let key: Vec<usize> = key.collect();
            key.len() > 1 && key.iter().any(|slot| slots.contains(slot))
        };
        if !cascade
            && (spans(&mut self.table.primary_key.iter().copied())
                || self
                    .table
                    .indexes
                    .iter()
                    .any(|index| spans(&mut index.columns.iter().map(|c| c.column_idx)))
                || self
                    .table
                    .foreign_keys
                    .iter()
                    .any(|key| spans(&mut key.columns.iter().copied()))
                || checks.iter().any(|(_, reads_others)| *reads_others))
        {
            return Err(DbError::Rule(Rule::ColumnInMultiColumnConstraint));
        }
        self.release_references(txn, cascade, |key| {
            key.parent_columns
                .iter()
                .find(|slot| slots.contains(slot))
                .map(|slot| {
                    (
                        ReferencedTarget::Column,
                        self.table.columns[*slot].name.clone(),
                    )
                })
        })?;

        let old = self.table.clone();
        let mut rows = stored_rows(txn, &old)?;
        remove_rows(txn, &old, &rows)?;
        let dropped_names: Vec<String> = slots
            .iter()
            .map(|slot| old.columns[*slot].name.clone())
            .collect();
        for name in &dropped_names {
            self.forget_column(txn, name);
        }
        self.table
            .indexes
            .retain(|index| !index.columns.iter().any(|c| slots.contains(&c.column_idx)));
        self.table
            .foreign_keys
            .retain(|key| !key.columns.iter().any(|slot| slots.contains(slot)));
        self.table
            .checks
            .retain(|check| !checks.iter().any(|(name, _)| *name == check.name));

        let mut moved: Vec<Option<usize>> = Vec::with_capacity(old.columns.len());
        let mut kept = 0;
        for slot in 0..old.columns.len() {
            moved.push((!slots.contains(&slot)).then(|| {
                kept += 1;
                kept - 1
            }));
        }
        let mut slot = 0;
        self.table.columns.retain(|_| {
            slot += 1;
            moved[slot - 1].is_some()
        });
        let keeps = |slot: usize| moved[slot].expect("dependents of dropped columns are gone");
        for index in &mut self.table.indexes {
            for column in &mut index.columns {
                column.column_idx = keeps(column.column_idx);
            }
        }
        for key in &mut self.table.foreign_keys {
            for slot in &mut key.columns {
                *slot = keeps(*slot);
            }
            if key.parent_schema == old.schema && key.parent_table == old.name {
                for slot in &mut key.parent_columns {
                    *slot = keeps(*slot);
                }
            }
        }
        if let Some(spec) = &mut self.table.partition {
            spec.remap_columns(&keeps);
        }
        self.remap_references(txn, &old, &moved, cascade)?;

        for (_, _, values) in &mut rows {
            let mut slot = 0;
            values.retain(|_| {
                slot += 1;
                moved[slot - 1].is_some()
            });
        }
        if old.primary_key.iter().any(|slot| slots.contains(slot)) {
            let slot = rowid_slot(&mut self.table);
            self.table.primary_key = vec![slot];
            self.assign_rowids(&mut rows, slot)?;
        } else {
            self.table.primary_key = old.primary_key.iter().map(|slot| keeps(*slot)).collect();
        }
        self.write_rows(txn, rows)
    }

    /// Follow moved columns in the foreign keys other tables keep on this one.
    fn remap_references(
        &self,
        txn: &mut Transaction,
        old: &TableDef,
        moved: &[Option<usize>],
        cascaded: bool,
    ) -> Result<(), DbError> {
        let mut done = BTreeSet::new();
        for (child, _) in referencing(self.env.catalog, old) {
            if child.id == old.id || !done.insert(child.id) {
                continue;
            }
            let ours = |key: &trixdb_catalog::ForeignKeyDef| {
                key.parent_schema == old.schema && key.parent_table == old.name
            };
            let mut updated = child.as_ref().clone();
            if cascaded {
                updated.foreign_keys.retain(|key| {
                    !ours(key) || key.parent_columns.iter().all(|slot| moved[*slot].is_some())
                });
            }
            for key in updated.foreign_keys.iter_mut().filter(|key| ours(key)) {
                for slot in &mut key.parent_columns {
                    *slot = moved[*slot].expect("references to dropped columns were released");
                }
            }
            if updated.foreign_keys != child.foreign_keys {
                persist_table(txn, &updated)?;
            }
        }
        Ok(())
    }

    /// Hide columns without rewriting the rows that hold them.
    fn set_unused(
        &mut self,
        txn: &mut Transaction,
        names: &[String],
        cascade: bool,
    ) -> Result<(), DbError> {
        let slots = names
            .iter()
            .map(|name| visible_column(&self.table, name))
            .collect::<Result<HashSet<_>, _>>()?;
        self.refuse_dropping_all(&slots)?;
        self.refuse_generated_readers(&slots)?;
        if self
            .table
            .primary_key
            .iter()
            .any(|slot| slots.contains(slot))
        {
            return Err(DbError::Rule(Rule::UnusedPrimaryKeyColumn));
        }
        if self
            .table
            .partition
            .as_ref()
            .is_some_and(|spec| spec.key_columns().iter().any(|slot| slots.contains(slot)))
        {
            return Err(DbError::Partition(
                "cannot set unused partitioning key column".into(),
            ));
        }
        let checks = self.checks_reading(&slots)?;
        if !cascade && checks.iter().any(|(_, reads_others)| *reads_others) {
            return Err(DbError::Rule(Rule::ColumnInMultiColumnConstraint));
        }
        self.release_references(txn, cascade, |key| {
            key.parent_columns
                .iter()
                .find(|slot| slots.contains(slot))
                .map(|slot| {
                    (
                        ReferencedTarget::Column,
                        self.table.columns[*slot].name.clone(),
                    )
                })
        })?;
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.table.indexes)
            .into_iter()
            .partition(|index| index.columns.iter().any(|c| slots.contains(&c.column_idx)));
        self.table.indexes = kept;
        for index in &gone {
            clear_index(txn, &self.table, index)?;
        }
        self.table
            .foreign_keys
            .retain(|key| !key.columns.iter().any(|slot| slots.contains(slot)));
        self.table
            .checks
            .retain(|check| !checks.iter().any(|(name, _)| *name == check.name));
        for slot in slots {
            let name = self.table.columns[slot].name.clone();
            self.forget_column(txn, &name);
            let unused = format!("SYS_C{}_UNUSED_{slot}", self.table.id);
            let column = &mut self.table.columns[slot];
            column.hidden = true;
            column.nullable = true;
            column.default_sql = None;
            column.default_creation = None;
            column.spelling.clear();
            column.name = unused;
        }
        Ok(())
    }

    fn require_key_columns(&mut self, key: &[usize]) {
        for slot in key {
            self.table.columns[*slot].require_for_key();
        }
    }

    /// The table loses its primary key, and with it what only the key required.
    fn release_key_columns(&mut self) {
        let declares = self.env.config.semantics().key_declares_not_null;
        for slot in &self.table.primary_key {
            self.table.columns[*slot].release_from_key(declares);
        }
    }

    fn modify_column(
        &mut self,
        txn: &mut Transaction,
        change: &ColumnChange,
    ) -> Result<(), DbError> {
        let slot = visible_column(&self.table, &change.name)?;
        if let Some(data_type) = &change.data_type {
            self.change_type(
                txn,
                slot,
                data_type.clone(),
                change.declared_type.clone(),
                false,
            )?;
        }
        for edit in &change.edits {
            match edit {
                ColumnEdit::NotNull => {
                    if stored_rows(txn, &self.table)?
                        .iter()
                        .any(|(_, _, values)| values.get(slot).is_none_or(Value::is_null))
                    {
                        return Err(DbError::Rule(Rule::ConstraintNullValues));
                    }
                    self.table.columns[slot].nullable = false;
                    self.table.columns[slot].not_null_from_key = false;
                }
                ColumnEdit::Null => {
                    if self.table.primary_key.contains(&slot) {
                        return Err(DbError::Rule(Rule::PrimaryKeyColumnNull(
                            change.name.clone(),
                        )));
                    }
                    self.table.columns[slot].nullable = true;
                }
                ColumnEdit::Default(sql) => {
                    let creation = self.env.creation();
                    let column = &mut self.table.columns[slot];
                    column.default_sql = Some(sql.clone());
                    column.default_creation = Some(creation);
                    self.env.check_default(&self.table, slot)?;
                }
                ColumnEdit::DropDefault => {
                    let column = &mut self.table.columns[slot];
                    column.default_sql = None;
                    column.default_creation = None;
                    if let Some(extras) = self.extras.columns.get_mut(&change.name) {
                        extras.default_on_null = false;
                    }
                }
            }
        }
        if change.default_on_null {
            self.extras
                .columns
                .entry(change.name.clone())
                .or_default()
                .default_on_null = true;
        }
        if let Some(options) = &change.options {
            self.table.columns[slot].invisible = options.invisible;
            let extra = self.extras.columns.entry(change.name.clone()).or_default();
            extra.stored = options.stored;
            extra.on_update_now = options.on_update_now;
            if let Some(comment) = &options.comment {
                persist_column_comment(
                    txn,
                    &self.table.schema,
                    &self.table.name,
                    &change.name,
                    comment,
                )?;
            }
        }
        Ok(())
    }

    /// Change a column's type or its declared width. Every stored value has to
    /// satisfy the new declaration before anything is written.
    fn change_type(
        &mut self,
        txn: &mut Transaction,
        slot: usize,
        data_type: trixdb_core::DataType,
        declared: Option<String>,
        converts: bool,
    ) -> Result<(), DbError> {
        let current = &self.table.columns[slot];
        let same_type = data_type == current.data_type;
        // Outside MySQL a changed type has no declaration: the old text no
        // longer describes the column.
        let declared = declared.unwrap_or_else(|| {
            if same_type {
                current.declared.clone()
            } else {
                String::new()
            }
        });
        if same_type && declared == current.declared {
            return Ok(());
        }
        if self
            .table
            .partition
            .as_ref()
            .is_some_and(|spec| spec.contains_column(slot))
        {
            return Err(DbError::Unsupported(
                "cannot modify data type of partitioning column".into(),
            ));
        }
        let mut rows = stored_rows(txn, &self.table)?;
        if !converts
            && !rows.is_empty()
            && type_family(&current.data_type) != type_family(&data_type)
        {
            return Err(DbError::Rule(Rule::ModifyTypeNeedsEmptyColumn));
        }
        let mut target = current.clone();
        target.declared = declared;
        target.set_data_type(data_type)?;
        let mut changed = false;
        let mysql = self.env.mysql();
        for (_, _, values) in &mut rows {
            let value = coerce_column(values[slot].clone(), &target, mysql.as_deref())?;
            changed |= value != values[slot];
            values[slot] = value;
        }
        let keyed = self.table.primary_key.contains(&slot)
            || self
                .table
                .indexes
                .iter()
                .any(|index| index.columns.iter().any(|c| c.column_idx == slot));
        let old = self.table.clone();
        self.table.columns[slot] = target;
        if keyed {
            // The key encoding follows the type, not only the value.
            let stored = stored_rows(txn, &old)?;
            remove_rows(txn, &old, &stored)?;
            self.write_rows(txn, rows)?;
        } else if changed {
            for (partition, key, values) in rows {
                rewrite_visible_payload(txn, &self.table, partition, key, &values)?;
            }
        }
        Ok(())
    }

    fn rename_column(
        &mut self,
        txn: &mut Transaction,
        from: &str,
        to: &str,
        spelling: &str,
    ) -> Result<(), DbError> {
        let slot = visible_column(&self.table, from)?;
        if from == to {
            self.table.columns[slot].spelling = spelling.to_string();
            return Ok(());
        }
        if self.table.column_index(to).is_some() {
            return Err(DbError::ColumnAlreadyExists(to.to_string()));
        }
        // Stored expressions name their columns in text, which a rename would
        // silently break.
        let slots = HashSet::from([slot]);
        self.refuse_generated_readers(&slots)?;
        if let Some((check, _)) = self.checks_reading(&slots)?.first() {
            return Err(DbError::Unsupported(format!(
                "column {from} is read by the check constraint {check}"
            )));
        }
        let column = &mut self.table.columns[slot];
        column.name = to.to_string();
        column.spelling = spelling.to_string();
        if let Some(extras) = self.extras.columns.remove(from) {
            self.extras.columns.insert(to.to_string(), extras);
        }
        let (schema, table) = (&self.table.schema, &self.table.name);
        if let Some(comment) = read_column_comment(txn, schema, table, from)? {
            delete_column_comment(txn, schema, table, from);
            persist_column_comment(txn, schema, table, to, &comment)?;
        }
        Ok(())
    }

    fn rename_table(&mut self, txn: &mut Transaction, to: &NewObject) -> Result<(), DbError> {
        let catalog = self.env.catalog;
        if to.schema != self.table.schema {
            return Err(DbError::Rule(Rule::RenameAcrossSchemas));
        }
        if to.name == self.table.name {
            self.table.spelling.clone_from(&to.spelling);
            return Ok(());
        }
        let schema = self.table.schema.clone();
        if catalog.table(&schema, &to.name).is_some() || catalog.view(&schema, &to.name).is_some() {
            return Err(DbError::TableAlreadyExists(format!(
                "object {schema}.{} already exists",
                to.name
            )));
        }
        let from = std::mem::replace(&mut self.table.name, to.name.clone());
        self.table.spelling.clone_from(&to.spelling);
        for existing in catalog.tables() {
            let renamed = |keys: &mut [trixdb_catalog::ForeignKeyDef]| {
                let mut changed = false;
                for key in keys {
                    if key.parent_schema == schema && key.parent_table == from {
                        key.parent_table.clone_from(&to.name);
                        changed = true;
                    }
                }
                changed
            };
            if existing.id == self.table.id {
                renamed(&mut self.table.foreign_keys);
                continue;
            }
            let mut updated = existing.as_ref().clone();
            if renamed(&mut updated.foreign_keys) {
                persist_table(txn, &updated)?;
            }
        }
        super::objects::move_triggers(txn, catalog, |table| {
            (table.0 == schema && table.1 == from).then(|| (schema.clone(), to.name.clone()))
        })?;
        if let Some(comment) = catalog.table_comment(&schema, &from) {
            delete_table_comment(txn, &schema, &from);
            persist_table_comment(txn, &schema, &to.name, comment)?;
        }
        for column in self.table.columns.iter().filter(|column| !column.hidden) {
            if let Some(comment) = read_column_comment(txn, &schema, &from, &column.name)? {
                delete_column_comment(txn, &schema, &from, &column.name);
                persist_column_comment(txn, &schema, &to.name, &column.name, &comment)?;
            }
        }
        txn.delete(0, key_codec::meta_name_index_key(&schema, &from));
        Ok(())
    }
}

/// Where the default of an added column takes its values.
enum DefaultSource {
    Expression(Vec<BoundExpr>),
    NewIdentity(std::sync::Arc<trixdb_catalog::SequenceDef>),
}

/// What MySQL stores in old rows for a mandatory column without a default.
/// `None` for a type whose zero value strict mode refuses.
fn zero_value(data_type: &trixdb_core::DataType) -> Option<Value> {
    let value = trixdb_ir::mysql::implicit_default(data_type);
    (!matches!(value, Value::Timestamp(_))).then_some(value)
}

fn remove_rows(txn: &mut Transaction, table: &TableDef, rows: &[RawRow]) -> Result<(), DbError> {
    for (partition, key, values) in rows {
        remove_visible_row(txn, table, *partition, key.clone(), values)?;
    }
    Ok(())
}

fn row_values(rows: Vec<RawRow>) -> Vec<Vec<Value>> {
    rows.into_iter().map(|(_, _, values)| values).collect()
}

fn enable_violation(error: DbError) -> DbError {
    match error {
        DbError::UniqueViolation(_) => DbError::Rule(Rule::EnableUniqueViolation),
        other => other,
    }
}
