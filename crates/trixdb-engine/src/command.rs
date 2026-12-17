//! Engine execution of parser-free DDL/statistics commands compiled by the
//! SQL frontend.

use trixdb_catalog::CatalogState;
use trixdb_core::{DbError, PartitionMeta, ReferencedTarget, SequenceFault};
use trixdb_storage::key_codec::table_range;
use trixdb_storage::{Transaction, key_codec};
use trixdb_executor::remove_visible_row as delete_row_and_indexes;

use crate::catalog::{
    allocate_counter_range, ensure_namespace_in_txn, persist_sequence, scan_partitions, SequenceDef,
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
        vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }]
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
                let Some(partition) = available
                    .iter()
                    .find(|partition| partition.name == *partition_name)
                    .cloned()
                else {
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
    let (row_start, row_end) = table_range(table.id);
    let mut affected = 0u64;
    for partition in selected {
        let keys: Vec<(Vec<u8>, Vec<u8>)> = txn
            .scan(partition.id, &row_start, &row_end)?
            .into_iter()
            .collect();
        for (row_key, encoded) in keys {
            let row = key_codec::decode_row(&encoded)?;
            delete_row_and_indexes(txn, &table, partition.id, row_key, &row)?;
            affected += 1;
        }
    }
    catalog.statistics().invalidate(table.id);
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


/// A mutation lowered to compiler-port plan sources. The engine owns
/// dispatch and the frontend supplies expression and relation lowering.
pub enum MutationCommand<'a> {
    Insert(&'a dyn trixdb_compiler_port::dml::InsertPlanSource),
    Update(&'a dyn trixdb_compiler_port::dml::UpdatePlanSource),
    Delete(&'a dyn trixdb_compiler_port::dml::DeletePlanSource),
    Merge(&'a dyn trixdb_compiler_port::dml::MergePlanSource),
}

pub fn execute_mutation(
    txn: &mut Transaction,
    env: &crate::dml::WriteEnv<'_>,
    config: &dyn trixdb_compiler_port::BindConfig,
    inputs: trixdb_compiler_port::BindInputs<'_>,
    command: MutationCommand<'_>,
    cache: &dyn crate::dml::DmlWriteProgramSlot,
    sequences: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<(u32, crate::dml::DmlCounts), DbError> {
    use crate::dml::{delete_tracked, insert_tracked, merge_tracked, update_tracked};
    match command {
        MutationCommand::Insert(source) => insert_tracked(txn, env, config, inputs, source, sequences),
        MutationCommand::Update(source) => update_tracked(txn, env, config, inputs, source, cache, sequences),
        MutationCommand::Delete(source) => delete_tracked(txn, env, config, inputs, source, cache),
        MutationCommand::Merge(source) => merge_tracked(txn, env, config, inputs, source, sequences),
    }
}

pub fn execute_rename_tables(
    txn: &mut Transaction,
    catalog: &CatalogState,
    renames: &[trixdb_compiler_port::RenameTable],
) -> Result<(), DbError> {
    use std::collections::HashSet;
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
        old_schema: String,
        old_name: String,
        new_schema: String,
        new_name: String,
        spelling: String,
        table: TableDef,
        table_comment: Option<String>,
        column_comments: Vec<(String, String)>,
    }
    let mut leaving: HashSet<(String, String)> = HashSet::new();
    let mut pending: Vec<Pending> = Vec::with_capacity(renames.len());
    for entry in renames {
        let (old_schema, old_name) = catalog.resolve_object_name(&entry.old_schema, &entry.old_name);
        if !leaving.insert((old_schema.clone(), old_name.clone())) {
            return Err(DbError::TableAlreadyExists(format!(
                "duplicate RENAME source {old_schema}.{old_name}"
            )));
        }
        let source = catalog
            .table(&old_schema, &old_name)
            .ok_or_else(|| DbError::TableNotFound(format!("{old_schema}.{old_name}")))?;
        let (new_schema, new_name) = catalog.resolve_object_name(&entry.new_schema, &entry.new_name);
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
        pending.push(Pending {
            old_schema,
            old_name,
            new_schema,
            new_name,
            spelling: entry.spelling.clone(),
            table: source.as_ref().clone(),
            table_comment,
            column_comments,
        });
    }

    let mut targets: HashSet<(String, String)> = HashSet::new();
    for rename in &pending {
        let target = (rename.new_schema.clone(), rename.new_name.clone());
        if !targets.insert(target.clone()) {
            return Err(DbError::TableAlreadyExists(format!(
                "duplicate RENAME target {}.{}",
                target.0, target.1
            )));
        }
        let same = rename.old_schema == rename.new_schema && rename.old_name == rename.new_name;
        if !same
            && !leaving.contains(&target)
            && (catalog.table(&target.0, &target.1).is_some()
                || catalog.view(&target.0, &target.1).is_some())
        {
            return Err(DbError::TableAlreadyExists(format!(
                "object {}.{} already exists",
                target.0, target.1
            )));
        }
    }

    let mapping: std::collections::HashMap<(String, String), (String, String)> = pending
        .iter()
        .filter(|rename| {
            rename.old_schema != rename.new_schema || rename.old_name != rename.new_name
        })
        .map(|rename| {
            (
                (rename.old_schema.clone(), rename.old_name.clone()),
                (rename.new_schema.clone(), rename.new_name.clone()),
            )
        })
        .collect();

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
        } else {
            persist_table(txn, &updated)?;
        }
    }

    // Delete all old names/comments before writing targets so swaps never
    // erase a newly published comment or name index.
    for rename in &pending {
        if rename.old_schema == rename.new_schema && rename.old_name == rename.new_name {
            continue;
        }
        if rename.table_comment.is_some() {
            delete_table_comment(txn, &rename.old_schema, &rename.old_name);
        }
        for (column, _) in &rename.column_comments {
            delete_column_comment(txn, &rename.old_schema, &rename.old_name, column);
        }
        txn.delete(
            0,
            key_codec::meta_name_index_key(&rename.old_schema, &rename.old_name),
        );
    }

    for rename in &mut pending {
        if rename.old_schema == rename.new_schema && rename.old_name == rename.new_name {
            continue;
        }
        rename.table.schema = rename.new_schema.clone();
        rename.table.name = rename.new_name.clone();
        rename.table.spelling = rename.spelling.clone();
        persist_table(txn, &rename.table)?;
        if let Some(comment) = &rename.table_comment {
            persist_table_comment(txn, &rename.new_schema, &rename.new_name, comment)?;
        }
        for (column, comment) in &rename.column_comments {
            persist_column_comment(txn, &rename.new_schema, &rename.new_name, column, comment)?;
        }
    }
    Ok(())
}

