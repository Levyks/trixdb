//! Engine execution of parser-free DDL/statistics commands compiled by the
//! SQL frontend.

use trixdb_catalog::CatalogState;
use trixdb_core::{DbError, PartitionMeta, ReferencedTarget};
use trixdb_storage::key_codec::table_range;
use trixdb_storage::{Transaction, key_codec};
use trixdb_executor::remove_visible_row as delete_row_and_indexes;

use crate::catalog::scan_partitions;
use crate::constraints::referencing;
use trixdb_compiler_port::{AnalyzeTable, TruncateTable};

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
