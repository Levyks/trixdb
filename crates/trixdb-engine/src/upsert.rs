//! MySQL conflict handling for `INSERT`: `ON DUPLICATE KEY UPDATE`,
//! `REPLACE INTO` and `INSERT IGNORE`. A conflict is any row already holding
//! the new row's primary key or one of its unique keys.

use trixdb_core::{DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::dml::{TableWriter, WriteEnv};
use crate::rowstore::{ConflictingRow, find_conflicting_row};
/// MySQL conflict actions are lowered by the SQL frontend into this
/// parser-free executor-owned decision.
pub(crate) use trixdb_frontend_support::dml::BoundUpsert as Upsert;
use trixdb_ir::expr::BoundExpr;
use trixdb_rowstore::values::coerce_column;

/// Apply the rule to one row about to be inserted. Returns the affected count
/// MySQL reports when the row was handled here, or `None` when the caller
/// should insert it (after `REPLACE` removed the rows in its way, with their
/// number added to `removed`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    upsert: &Upsert,
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    writer: &mut TableWriter<'_>,
    partition: trixdb_core::PartitionId,
    row: &[Value],
    removed: &mut u64,
    updated: &mut Option<Vec<Value>>,
) -> Result<Option<u64>, DbError> {
    let table = std::sync::Arc::clone(writer.table());
    while let Some(found) = find_conflicting_row(txn, env.catalog, &table, partition, row)? {
        writer.lock_existing(txn, env, found.partition, &found.key, &found.values)?;
        match upsert {
            Upsert::Ignore => return Ok(Some(0)),
            Upsert::Replace => {
                writer.delete(txn, found.partition, found.key, &found.values)?;
                *removed += 1;
            }
            Upsert::Update(assignments) => {
                return update(txn, env, writer, found, row, assignments, updated).map(Some);
            }
        }
    }
    Ok(None)
}

fn update(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    writer: &mut TableWriter<'_>,
    found: ConflictingRow,
    rejected: &[Value],
    assignments: &[(usize, BoundExpr)],
    updated: &mut Option<Vec<Value>>,
) -> Result<u64, DbError> {
    let table = std::sync::Arc::clone(writer.table());
    let mut combined = found.values.clone();
    combined.extend_from_slice(rejected);
    let mut combined = Row::new(combined);
    // Left to right: a later assignment reads the earlier results.
    for (column, expr) in assignments {
        let value = expr.eval(&combined)?;
        combined.values[*column] = coerce_column(value, &table.columns[*column])?;
    }
    let mut new_values = combined.values;
    new_values.truncate(table.columns.len());
    if new_values == found.values {
        return Ok(0);
    }
    let assigned: Vec<usize> = assignments.iter().map(|(column, _)| *column).collect();
    *updated = Some(writer.update(
        txn,
        env,
        found.partition,
        &found.key,
        &found.values,
        new_values,
        &assigned,
    )?);
    Ok(2)
}
