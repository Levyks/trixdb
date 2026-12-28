//! Engine execution of parser-free DDL/statistics commands compiled by the
//! SQL frontend.

use trixdb_catalog::CatalogState;
use trixdb_core::{DbError, PartitionMeta, ReferencedTarget, SequenceFault};
use trixdb_executor::remove_visible_row as delete_row_and_indexes;
use trixdb_storage::key_codec::row_range;
use trixdb_storage::{Transaction, key_codec, row_codec};

use crate::catalog::{
    SequenceDef, allocate_counter_range, ensure_namespace_in_txn, persist_sequence, scan_partitions,
};
use crate::constraints::referencing;
use trixdb_compiler_port::{AnalyzeTable, CreateSequence, TruncateTable};

/// Gather and publish optimizer statistics for one resolved table.
pub fn execute_analyze(
    txn: &mut Transaction,
    catalog: &CatalogState,
    cancel: &trixdb_core::cancel::Cancel,
    command: &AnalyzeTable,
) -> Result<(), DbError> {
    let table = catalog
        .table(&command.schema, &command.name)
        .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", command.schema, command.name)))?;
    let gathered = trixdb_executor::statistics::gather(txn, catalog, &table, cancel)?;
    catalog.statistics().publish(table.id, gathered);
    Ok(())
}

/// The partition a statement names. MySQL keeps a partition's name as written
/// and ignores case when looking for it, so a name that nothing is spelled
/// like exactly may differ in case.
pub(crate) fn named_partition<'p>(
    partitions: &'p [PartitionMeta],
    name: &str,
) -> Option<&'p PartitionMeta> {
    partitions
        .iter()
        .find(|partition| partition.name == name)
        .or_else(|| {
            partitions
                .iter()
                .find(|partition| partition.name.eq_ignore_ascii_case(name))
        })
}

/// Truncate all partitions or the resolved selected partition names of one
/// table, returning the number of deleted rows.
pub fn execute_truncate(
    txn: &mut Transaction,
    catalog: &CatalogState,
    command: &TruncateTable,
) -> Result<u64, DbError> {
    let table = catalog
        .table(&command.schema, &command.name)
        .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", command.schema, command.name)))?;
    let available = if table.partition.is_some() {
        scan_partitions(txn, table.id)?
    } else {
        vec![PartitionMeta::unpartitioned()]
    };
    let selected: Vec<PartitionMeta> = match &command.partitions {
        Some(names) => {
            if table.partition.is_none() {
                return Err(DbError::Unsupported(format!(
                    "TRUNCATE PARTITION requires a partitioned table: {}.{}",
                    command.schema, command.name
                )));
            }
            let mut selected = Vec::new();
            for partition_name in names {
                let Some(partition) = named_partition(&available, partition_name).cloned() else {
                    return Err(DbError::Partition(format!(
                        "partition {partition_name} does not exist on {}",
                        table.qualified_name()
                    )));
                };
                selected.push(partition);
            }
            selected
        }
        None => available,
    };
    if referencing(catalog, &table)
        .iter()
        .any(|(child, _)| child.id != table.id)
    {
        return Err(DbError::ReferencedKeyInUse {
            target: ReferencedTarget::Truncate,
            name: table.display_spelling().to_string(),
            referencing: None,
        });
    }
    let (row_start, row_end) = row_range(table.id);
    let mut affected = 0u64;
    for partition in selected {
        let keys: Vec<(Vec<u8>, Vec<u8>)> = txn
            .scan(partition.id, &row_start, &row_end)?
            .into_iter()
            .collect();
        for (row_key, encoded) in keys {
            let row = row_codec::decode_row(&encoded)?;
            delete_row_and_indexes(txn, &table, partition.id, row_key, &row)?;
            affected += 1;
        }
    }
    catalog.statistics().invalidate(table.id);
    if let Some(extras) = catalog.table_extras(table.id) {
        for (column, identity) in &extras.columns {
            let Some(identity) = &identity.identity else {
                continue;
            };
            if !table.columns.iter().any(|c| &c.name == column) {
                continue;
            }
            if let Some(sequence) =
                catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
            {
                let before = sequence
                    .start
                    .checked_sub(sequence.increment)
                    .ok_or_else(|| DbError::Internal("identity sequence start overflow".into()))?;
                trixdb_catalog::write_sequence_state(txn, sequence.id, before);
            }
        }
    }
    Ok(affected)
}

/// Create one Oracle sequence from a resolved compiler command. Returns
/// `None` when `IF NOT EXISTS` found an existing sequence.
pub fn execute_create_sequence(
    txn: &mut Transaction,
    storage: &trixdb_storage::Storage,
    catalog: &CatalogState,
    config: &crate::config::LanguageState,
    command: &CreateSequence,
) -> Result<Option<SequenceDef>, DbError> {
    if !config.semantics().sequences {
        return Err(DbError::Unsupported(
            "sequences are Oracle-only syntax in this project subset".into(),
        ));
    }
    if command.temporary || command.has_owned_by || command.has_data_type {
        return Err(DbError::Unsupported(
            "temporary/typed/owned sequences are not supported".into(),
        ));
    }
    if catalog.sequence(&command.schema, &command.name).is_some() {
        if command.if_not_exists {
            return Ok(None);
        }
        return Err(DbError::TableAlreadyExists(format!(
            "sequence {}.{}",
            command.schema, command.name
        )));
    }
    Ok(Some(persist_sequence_command(txn, storage, command)?))
}

/// Create the internal backing sequence of an identity column. It bypasses
/// the user-facing profile/flag surface but shares validation, allocation and
/// persistence with [`execute_create_sequence`].
pub fn execute_create_identity_sequence(
    txn: &mut Transaction,
    storage: &trixdb_storage::Storage,
    command: &CreateSequence,
) -> Result<SequenceDef, DbError> {
    persist_sequence_command(txn, storage, command)
}

fn persist_sequence_command(
    txn: &mut Transaction,
    storage: &trixdb_storage::Storage,
    command: &CreateSequence,
) -> Result<SequenceDef, DbError> {
    let start = command.start;
    let increment = command.increment;
    let mut min_value = command.min_value;
    let mut max_value = command.max_value;
    let cycle = command.cycle;
    if increment == 0 {
        return Err(DbError::Sequence {
            name: format!("{}.{}", command.schema, command.name),
            fault: SequenceFault::IncrementZero,
        });
    }
    if increment > 0 {
        min_value = min_value.or(Some(1));
        max_value = max_value.or(Some(i64::MAX));
    } else {
        max_value = max_value.or(Some(-1));
        min_value = min_value.or(Some(i64::MIN + 1));
    }
    if let (Some(min), Some(max)) = (min_value, max_value)
        && min > max
    {
        return Err(DbError::Sequence {
            name: format!("{}.{}", command.schema, command.name),
            fault: SequenceFault::MinExceedsMax,
        });
    }
    let id = u32::try_from(allocate_counter_range(storage, "SEQUENCE_ID", 1, 1)?)
        .map_err(|_| DbError::Internal("sequence id overflow".into()))?;
    let sequence = SequenceDef {
        id,
        schema: command.schema.clone(),
        name: command.name.clone(),
        start,
        increment,
        min_value,
        max_value,
        cycle,
        definition_version: 0,
    };
    ensure_namespace_in_txn(txn, &sequence.schema)?;
    persist_sequence(txn, &sequence)?;
    Ok(sequence)
}

pub fn execute_rename_tables(
    txn: &mut Transaction,
    catalog: &CatalogState,
    renames: &[trixdb_compiler_port::RenameTable],
) -> Result<(), DbError> {
    use std::collections::{HashMap, HashSet};
    use trixdb_catalog::{
        TableDef, delete_column_comment, delete_table_comment, persist_column_comment,
        persist_table, persist_table_comment,
    };
    if renames.is_empty() {
        return Err(DbError::Syntax(
            "RENAME TABLE requires at least one table".into(),
        ));
    }
    struct Pending {
        initial_schema: String,
        initial_name: String,
        current_schema: String,
        current_name: String,
        spelling: String,
        table: TableDef,
        table_comment: Option<String>,
        column_comments: Vec<(String, String)>,
        dirty: bool,
    }
    // MySQL applies the list in order to the namespace as it evolves: a target
    // must be free at that point, and an earlier target can be the source of a
    // later entry (the temporary-name swap). A source moved away in this
    // statement is gone even when its original key is free again.
    let mut placed: HashMap<(String, String), usize> = HashMap::new();
    let mut vacated: HashSet<(String, String)> = HashSet::new();
    let mut pending: Vec<Pending> = Vec::with_capacity(renames.len());
    for entry in renames {
        let (mut old_schema, mut old_name) = (entry.old_schema.clone(), entry.old_name.clone());
        let old_key = (old_schema.clone(), old_name.clone());
        if !placed.contains_key(&old_key) && !vacated.contains(&old_key) {
            (old_schema, old_name) = catalog.resolve_object_name(&old_schema, &old_name);
        }
        let source_key = (old_schema.clone(), old_name.clone());
        let index = if let Some(&index) = placed.get(&source_key) {
            index
        } else {
            if vacated.contains(&source_key) {
                return Err(DbError::TableNotFound(format!("{old_schema}.{old_name}")));
            }
            let source = catalog
                .table(&old_schema, &old_name)
                .ok_or_else(|| DbError::TableNotFound(format!("{old_schema}.{old_name}")))?;
            let table_comment = catalog
                .table_comment(&old_schema, &old_name)
                .map(str::to_string);
            let column_comments = source
                .columns
                .iter()
                .filter(|column| !column.hidden)
                .filter_map(|column| {
                    catalog
                        .column_comment(&old_schema, &old_name, &column.name)
                        .map(|text| (column.name.clone(), text.to_string()))
                })
                .collect();
            let index = pending.len();
            pending.push(Pending {
                initial_schema: old_schema.clone(),
                initial_name: old_name.clone(),
                current_schema: old_schema,
                current_name: old_name,
                spelling: source.spelling.clone(),
                table: source.as_ref().clone(),
                table_comment,
                column_comments,
                dirty: false,
            });
            index
        };
        let (new_schema, new_name) =
            catalog.resolve_object_name(&entry.new_schema, &entry.new_name);
        if catalog.namespace_user_id(&new_schema).is_none() {
            return Err(DbError::UnknownSchema(new_schema));
        }
        let target = (new_schema.clone(), new_name.clone());
        let occupied = placed.contains_key(&target)
            || (!vacated.contains(&target)
                && (catalog.table(&target.0, &target.1).is_some()
                    || catalog.view(&target.0, &target.1).is_some()));
        if occupied {
            let shown = if new_schema == pending[index].current_schema {
                new_name.to_lowercase()
            } else {
                format!("{}.{}", new_schema.to_lowercase(), new_name.to_lowercase())
            };
            return Err(DbError::Rule(trixdb_core::Rule::RenameTargetExists(shown)));
        }
        let previous = (
            pending[index].current_schema.clone(),
            pending[index].current_name.clone(),
        );
        placed.remove(&previous);
        vacated.insert(previous);
        placed.insert(target.clone(), index);
        vacated.remove(&target);
        pending[index].current_schema = new_schema;
        pending[index].current_name = new_name;
        pending[index].spelling.clone_from(&entry.spelling);
    }

    let mapping: HashMap<(String, String), (String, String)> = pending
        .iter()
        .filter(|rename| {
            rename.initial_schema != rename.current_schema
                || rename.initial_name != rename.current_name
        })
        .map(|rename| {
            (
                (rename.initial_schema.clone(), rename.initial_name.clone()),
                (rename.current_schema.clone(), rename.current_name.clone()),
            )
        })
        .collect();

    crate::schema::move_triggers(txn, catalog, |table| mapping.get(table).cloned())?;

    // Rewrite foreign-key parent names. Renamed tables are updated in place
    // below; other tables that reference them are persisted here.
    for existing in catalog.tables() {
        let mut updated = existing.as_ref().clone();
        let mut changed = false;
        for fk in &mut updated.foreign_keys {
            if let Some((schema, table)) =
                mapping.get(&(fk.parent_schema.clone(), fk.parent_table.clone()))
            {
                fk.parent_schema = schema.clone();
                fk.parent_table = table.clone();
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        if let Some(rename) = pending.iter_mut().find(|r| r.table.id == updated.id) {
            rename.table = updated;
            rename.dirty = true;
        } else {
            persist_table(txn, &updated)?;
        }
    }

    // Delete all old names/comments before writing targets so swaps never
    // erase a newly published comment or name index.
    for rename in &pending {
        if rename.initial_schema == rename.current_schema
            && rename.initial_name == rename.current_name
        {
            continue;
        }
        if rename.table_comment.is_some() {
            delete_table_comment(txn, &rename.initial_schema, &rename.initial_name);
        }
        for (column, _) in &rename.column_comments {
            delete_column_comment(txn, &rename.initial_schema, &rename.initial_name, column);
        }
        txn.delete(
            0,
            key_codec::meta_name_index_key(&rename.initial_schema, &rename.initial_name),
        );
    }

    for rename in &mut pending {
        let moved = rename.initial_schema != rename.current_schema
            || rename.initial_name != rename.current_name;
        if !moved && !rename.dirty {
            continue;
        }
        if moved {
            rename.table.schema = rename.current_schema.clone();
            rename.table.name = rename.current_name.clone();
            rename.table.spelling = rename.spelling.clone();
        }
        persist_table(txn, &rename.table)?;
        if moved {
            if let Some(comment) = &rename.table_comment {
                persist_table_comment(txn, &rename.current_schema, &rename.current_name, comment)?;
            }
            for (column, comment) in &rename.column_comments {
                persist_column_comment(
                    txn,
                    &rename.current_schema,
                    &rename.current_name,
                    column,
                    comment,
                )?;
            }
        }
    }
    Ok(())
}
