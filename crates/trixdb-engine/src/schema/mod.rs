//! Execution of schema commands: catalog writes and the data maintenance they
//! imply, inside the statement's private transaction. Commands arrive with
//! names, types and stored text resolved; this module decides whether the
//! change is legal on the catalog cut and carries it out.

mod alter;
mod index;
mod objects;
mod table;

use std::cell::RefCell;
use std::sync::Arc;

use trixdb_catalog::{CatalogState, CreationContext, TableDef, scan_partitions};
use trixdb_compiler_port::schema::{DropKind, DropObjects, SchemaCommand};
use trixdb_compiler_port::{Compiler, DefinitionExpr, DefinitionRole};
use trixdb_core::cancel::Cancel;
use trixdb_core::{DbError, ObjectKind, PartitionMeta, Value};
use trixdb_ir::expr::BoundExpr;
use trixdb_storage::{LockMode, LockWait, Storage, Transaction, key_codec};

use crate::config::{CreationContextExt as _, LanguageState};

pub use objects::{drop_owned_objects, refresh_dependency_edges};

/// What a schema command runs against.
pub struct SchemaEnv<'a> {
    pub storage: &'a Storage,
    pub catalog: &'a Arc<CatalogState>,
    pub config: &'a LanguageState,
    pub compiler: &'a dyn Compiler,
    pub rights: Arc<crate::rights::RightsContext>,
    pub cancel: &'a Cancel,
    /// Guards a unique index build may hold at once.
    pub unique_build_budget: usize,
    /// The session's temporary tables, which definitions never enter the
    /// shared catalog.
    pub(crate) session_temporaries: &'a Arc<std::sync::Mutex<crate::session::SessionTempTables>>,
}

impl SchemaEnv<'_> {
    /// The statement clock captured at the DDL boundary: MySQL's `SET
    /// timestamp` fixes the value defaults such as CURRENT_TIMESTAMP read.
    pub(crate) fn clock(&self) -> i64 {
        self.config.capture_runtime_frame().clock_micros
    }

    /// What conversions of stored rows read in a MySQL session, which refuses
    /// to lose data under a strict mode.
    pub(crate) fn mysql(&self) -> Option<Arc<trixdb_ir::mysql::Env>> {
        let env = self.config.capture_runtime_frame().env?;
        env.set_strict_write(env.modes.strict());
        Some(env)
    }
}
pub(crate) use objects::move_triggers;

/// The outcome of one schema command.
#[derive(Debug, Default)]
pub struct SchemaReceipt {
    /// Rows a `TRUNCATE` removed.
    pub affected: u64,
    /// Physical partitions that may be unlinked once the command committed,
    /// and never before: a failed commit leaves their catalog entries alive.
    pub dropped_partitions: Vec<u64>,
}

impl SchemaReceipt {
    fn dropped(dropped_partitions: Vec<u64>) -> Self {
        Self {
            affected: 0,
            dropped_partitions,
        }
    }
}

pub fn execute(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    command: &SchemaCommand,
) -> Result<SchemaReceipt, DbError> {
    match command {
        SchemaCommand::CreateTable(create) if create.session_temporary => {
            table::create_session_temporary(txn, env, create)?;
            return Ok(SchemaReceipt::default());
        }
        SchemaCommand::DropObjects(drop) if drop.session_temporary => {
            drop_session_temporary(env, drop)?;
            return Ok(SchemaReceipt::default());
        }
        _ => {}
    }
    reject_persistent_change_of_temporary(env.catalog, command)?;
    let catalog = env.catalog.as_ref();
    claim_tables(txn, &changed_tables(catalog, command))?;
    match command {
        SchemaCommand::AlreadyExists => {}
        SchemaCommand::CreateTable(create) => {
            table::create_table(txn, env, create)?;
        }
        SchemaCommand::CreateView(create) => objects::create_view(txn, env, create)?,
        SchemaCommand::CreateIndex(create) => index::create_index(txn, env, create)?,
        SchemaCommand::CreateSequence(create) => {
            crate::command::execute_create_sequence(txn, env.storage, catalog, env.config, create)?;
        }
        SchemaCommand::CreateSynonym {
            or_replace,
            public,
            name,
            target,
        } => objects::create_synonym(txn, catalog, *or_replace, *public, name, target)?,
        SchemaCommand::CreateProgramUnit(create) => {
            objects::create_program_unit(txn, env, create)?;
        }
        SchemaCommand::AlterTable(alter) => alter::alter_table(txn, env, alter)?,
        SchemaCommand::AlterSequence { target, changes } => {
            objects::alter_sequence(txn, env, target, changes)?;
        }
        SchemaCommand::RenameTables(renames) => {
            crate::command::execute_rename_tables(txn, catalog, renames)?;
        }
        SchemaCommand::Truncate(truncate) => {
            return Ok(SchemaReceipt {
                affected: crate::command::execute_truncate(txn, catalog, truncate)?,
                dropped_partitions: Vec::new(),
            });
        }
        SchemaCommand::DropObjects(drop) => {
            return objects::drop_objects(txn, catalog, env.compiler, drop)
                .map(SchemaReceipt::dropped);
        }
        SchemaCommand::DropPartitions {
            table,
            partitions,
            if_exists,
        } => {
            return objects::drop_partitions(txn, catalog, table, partitions, *if_exists)
                .map(SchemaReceipt::dropped);
        }
        SchemaCommand::DropSynonym {
            public,
            if_exists,
            name,
        } => objects::drop_synonym(txn, catalog, *public, *if_exists, name)?,
        SchemaCommand::DropProgramUnit {
            kind,
            target,
            reordered,
        } => {
            objects::drop_program_unit(txn, catalog, *kind, target)?;
            objects::reorder_units(txn, catalog, &target.schema, *kind, reordered)?;
        }
        SchemaCommand::AlterTrigger { target, disabled } => {
            objects::alter_trigger(txn, catalog, target, *disabled)?;
        }
        SchemaCommand::CommentOnTable { target, comment } => {
            objects::comment_on_table(txn, catalog, target, comment)?;
        }
        SchemaCommand::CommentOnColumn {
            table,
            column,
            comment,
        } => objects::comment_on_column(txn, catalog, table, column, comment)?,
    }
    Ok(SchemaReceipt::default())
}

fn drop_session_temporary(env: &SchemaEnv<'_>, drop: &DropObjects) -> Result<(), DbError> {
    let mut temporaries = env.session_temporaries.lock().unwrap_or_else(|e| e.into_inner());
    for target in &drop.targets {
        if !temporaries.contains(&target.schema, &target.name) {
            if drop.if_exists {
                continue;
            }
            return Err(DbError::DropTargetMissing {
                kind: ObjectKind::Table,
                name: format!("{}.{}", target.schema, target.name),
            });
        }
    }
    for target in &drop.targets {
        temporaries.remove(&target.schema, &target.name);
    }
    Ok(())
}

/// Persistent catalog changes must never address a session-local temporary
/// table: its id has no catalog record and its name can shadow a permanent
/// table. Operations on temporary tables are either handled above or refused.
fn reject_persistent_change_of_temporary(
    catalog: &CatalogState,
    command: &SchemaCommand,
) -> Result<(), DbError> {
    let is_temporary = |schema: &str, name: &str| {
        catalog
            .table(schema, name)
            .is_some_and(|table| catalog.is_session_temporary(table.id))
    };
    let refused = |what: &str| {
        Err(DbError::Unsupported(format!(
            "{what} on a temporary table is not supported"
        )))
    };
    match command {
        SchemaCommand::CreateTable(_) => Ok(()),
        SchemaCommand::CreateIndex(create) => {
            if is_temporary(&create.table.schema, &create.table.name) {
                return refused("CREATE INDEX");
            }
            Ok(())
        }
        SchemaCommand::AlterTable(alter) => {
            if is_temporary(&alter.table.schema, &alter.table.name) {
                return refused("ALTER TABLE");
            }
            Ok(())
        }
        SchemaCommand::Truncate(truncate) => {
            if is_temporary(&truncate.schema, &truncate.name) {
                return refused("TRUNCATE");
            }
            Ok(())
        }
        SchemaCommand::DropPartitions { table, .. } => {
            if is_temporary(&table.schema, &table.name) {
                return refused("DROP PARTITION");
            }
            Ok(())
        }
        SchemaCommand::RenameTables(renames) => {
            if renames
                .iter()
                .any(|rename| is_temporary(&rename.old_schema, &rename.old_name))
            {
                return refused("RENAME TABLE");
            }
            Ok(())
        }
        SchemaCommand::CommentOnTable { target, .. } => {
            if is_temporary(&target.schema, &target.name) {
                return refused("COMMENT ON TABLE");
            }
            Ok(())
        }
        SchemaCommand::CommentOnColumn { table, .. } => {
            if is_temporary(&table.schema, &table.name) {
                return refused("COMMENT ON COLUMN");
            }
            Ok(())
        }
        SchemaCommand::DropObjects(drop) => {
            if drop.targets.iter().any(|target| match drop.kind {
                DropKind::Table | DropKind::MaterializedView => {
                    is_temporary(&target.schema, &target.name)
                }
                DropKind::Index => catalog
                    .table(&target.schema, &target.name)
                    .is_some_and(|table| catalog.is_session_temporary(table.id)),
                DropKind::View | DropKind::Sequence => false,
            }) {
                return Err(DbError::Unsupported(
                    "DROP TABLE mixing temporary and permanent tables is not supported".into(),
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The existing tables a command changes or removes.
fn changed_tables(catalog: &CatalogState, command: &SchemaCommand) -> Vec<u32> {
    let id = |schema: &str, name: &str| catalog.table(schema, name).map(|table| table.id);
    match command {
        SchemaCommand::CreateIndex(create) => {
            Vec::from_iter(id(&create.table.schema, &create.table.name))
        }
        SchemaCommand::AlterTable(alter) => {
            Vec::from_iter(id(&alter.table.schema, &alter.table.name))
        }
        SchemaCommand::DropPartitions { table, .. } => {
            Vec::from_iter(id(&table.schema, &table.name))
        }
        SchemaCommand::Truncate(truncate) => Vec::from_iter(id(&truncate.schema, &truncate.name)),
        SchemaCommand::RenameTables(renames) => renames
            .iter()
            .filter_map(|rename| id(&rename.old_schema, &rename.old_name))
            .collect(),
        SchemaCommand::DropObjects(drop) => drop
            .targets
            .iter()
            .filter_map(|target| match drop.kind {
                DropKind::Table | DropKind::MaterializedView => id(&target.schema, &target.name),
                DropKind::Index => catalog
                    .find_index(&target.schema, &target.name)
                    .map(|(table, _)| table.id),
                DropKind::View | DropKind::Sequence => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Refuse to change a table another transaction locked with `LOCK TABLE`.
/// Nothing waits: the command holds exclusive schema admission, which the
/// owner of the lock needs to finish.
fn claim_tables(txn: &mut Transaction, tables: &[u32]) -> Result<(), DbError> {
    for table in tables {
        txn.lock_relation(*table, LockMode::WriteIntent, LockWait::NoWait)?;
    }
    Ok(())
}

impl SchemaEnv<'_> {
    fn creation(&self) -> CreationContext {
        CreationContext::capture(self.config)
    }

    /// Bind an expression over the rows of `table`.
    fn bind_row(
        &self,
        table: &TableDef,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<BoundExpr, DbError> {
        self.compiler
            .bind_definition(DefinitionExpr {
                table,
                sql,
                creation,
                role: DefinitionRole::Row,
            })
            .map_err(|fault| fault.condition)
    }

    /// Bind the default of a column as its inserts will, so that one that can
    /// never be evaluated is refused with its definition.
    fn check_default(&self, table: &TableDef, slot: usize) -> Result<(), DbError> {
        let column = &table.columns[slot];
        let Some(sql) = &column.default_sql else {
            return Ok(());
        };
        let bound = self
            .compiler
            .bind_definition(DefinitionExpr {
                table,
                sql,
                creation: column.default_creation.as_ref().unwrap_or(&table.creation),
                role: DefinitionRole::Default {
                    caller: self.config,
                    clock: self.clock(),
                    identity: false,
                },
            })
            .map_err(|fault| fault.condition)?;
        trixdb_executor::seqproj::resolve_dml_sequence_refs(vec![bound], self.catalog).map(drop)
    }
}

/// The stored partitions of `table`; a plain table is one partition.
fn table_partitions(txn: &Transaction, table: &TableDef) -> Result<Vec<PartitionMeta>, DbError> {
    if table.partition.is_some() {
        scan_partitions(txn, table.id)
    } else {
        Ok(vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }])
    }
}

/// Partition id, row key and decoded cells of one stored row.
type RawRow = (u64, Vec<u8>, Vec<Value>);

fn stored_rows(txn: &Transaction, table: &TableDef) -> Result<Vec<RawRow>, DbError> {
    let (start, end) = key_codec::table_range(table.id);
    let mut out = Vec::new();
    for partition in table_partitions(txn, table)? {
        for (key, encoded) in txn.scan(partition.id, &start, &end)? {
            out.push((partition.id, key, key_codec::decode_row(&encoded)?));
        }
    }
    Ok(out)
}

/// The slot of the hidden row id, appended when the table has none.
fn rowid_slot(table: &mut TableDef) -> usize {
    if let Some(slot) = table.columns.iter().position(is_rowid) {
        return slot;
    }
    table
        .columns
        .push(trixdb_catalog::ColumnDef::hidden_rowid());
    table.columns.len() - 1
}

fn is_rowid(column: &trixdb_catalog::ColumnDef) -> bool {
    column.hidden && column.name == "_ROWID"
}

/// The slot of the visible column `name`.
fn visible_column(table: &TableDef, name: &str) -> Result<usize, DbError> {
    table
        .column_index(name)
        .filter(|slot| !table.columns[*slot].hidden)
        .ok_or_else(|| DbError::ColumnNotFound(name.to_string()))
}
