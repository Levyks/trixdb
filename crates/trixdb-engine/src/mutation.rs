//! Unified compiled mutation pipeline routing through `trixdb-ir`,
//! `trixdb-executor`, and `trixdb-rowstore` (G17).

use trixdb_catalog::{Catalog, CatalogState, TableDef};
use trixdb_core::{DbError, Value};
use trixdb_ir::{MutationCounts, MutationPlan};
use trixdb_storage::{Storage, Transaction};

/// Execute a single validated row insertion through the unified compiled
/// pipeline (`trixdb-executor` -> `trixdb-rowstore`), returning exact
/// [`MutationCounts`] without inferring from KV writes (G17.B/C/D).
pub fn execute_unified_insert(
    plan: &MutationPlan,
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    live_catalog: &Catalog,
    table: &TableDef,
    values: Vec<Value>,
) -> Result<MutationCounts, DbError> {
    if plan.target_table_id != table.id {
        return Err(DbError::Internal(format!(
            "mutation plan target {} does not match table {}",
            plan.target_table_id, table.id
        )));
    }
    trixdb_executor::execute_compiled_insert_row(txn, storage, catalog, live_catalog, table, values)
}

/// Delete a located row and all its secondary index entries through `trixdb-rowstore` (G17.B).
pub fn execute_unified_delete(
    txn: &mut Transaction,
    partition_id: u32,
    table: &TableDef,
    old_row: &[Value],
) -> Result<MutationCounts, DbError> {
    trixdb_rowstore::mutate::delete_row_and_indexes(txn, partition_id, table, old_row)?;
    Ok(MutationCounts {
        matched: 1,
        changed: 1,
        inserted: 0,
        deleted: 1,
    })
}
