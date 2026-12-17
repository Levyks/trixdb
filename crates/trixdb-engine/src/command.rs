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
