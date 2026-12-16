//! MySQL conflict handling for `INSERT`: `ON DUPLICATE KEY UPDATE`,
//! `REPLACE INTO` and `INSERT IGNORE`. A conflict is any row already holding
//! the new row's primary key or one of its unique keys.

use crate::CatalogScope;
use std::ops::ControlFlow;

use sqlparser::ast::{
    AssignmentTarget, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, Insert,
    OnInsert, visit_expressions_mut,
};
use trixdb_core::{DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::TableDef;
use crate::config::LanguageState;
use crate::dml::{TableWriter, WriteEnv};
use crate::expr::Binder;
use trixdb_ir::expr::BoundExpr;
use crate::ident::normalize_ident;
use crate::planner::object_name_parts;
use crate::rowstore::{ConflictingRow, find_conflicting_row};
use crate::values::coerce_column;

/// Qualifier of the rejected row inside `ON DUPLICATE KEY UPDATE`.
const NEW_ROW: &str = "__NEW_ROW";

pub(crate) enum Upsert {
    Ignore,
    Replace,
    /// Assignments over the existing row followed by the rejected one.
    Update(Vec<(usize, BoundExpr)>),
}

/// The conflict rule of `insert`, when it has one. Only MySQL sessions accept
/// these clauses.
pub(crate) fn compile(
    insert: &Insert,
    table: &TableDef,
    config: &LanguageState,
    inputs: trixdb_frontend_support::bind::BindInputs<'_>,
) -> Result<Option<Upsert>, DbError> {
    if insert.on.is_none() && !insert.replace_into && !insert.ignore {
        return Ok(None);
    }
    if !config.semantics().upsert_syntax {
        return Err(DbError::Unsupported(
            "ON DUPLICATE KEY UPDATE, REPLACE and INSERT IGNORE are MySQL syntax".into(),
        ));
    }
    let Some(on) = &insert.on else {
        return Ok(Some(if insert.replace_into {
            Upsert::Replace
        } else {
            Upsert::Ignore
        }));
    };
    let OnInsert::DuplicateKeyUpdate(assignments) = on else {
        return Err(DbError::Unsupported("ON CONFLICT is not supported".into()));
    };
    // `AS new` names the rejected row; `VALUES(column)` always does.
    let row_alias = insert
        .insert_alias
        .as_ref()
        .and_then(|alias| alias.row_alias.0.last())
        .and_then(|part| part.as_ident())
        .map(|ident| normalize_ident(ident, config.dialect));
    let existing = table.scope(None);
    let mut rejected = table.scope(Some(row_alias.unwrap_or_else(|| NEW_ROW.into())));
    for column in &mut rejected.columns {
        // Unqualified names mean the existing row.
        column.hidden = true;
    }
    let scope = existing.merge(&rejected);
    let mut binder = Binder::new(inputs.values, config, inputs.layout);
    let mut bound = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple assignments are not supported".into(),
            ));
        };
        let name = object_name_parts(object, config)?
            .last()
            .cloned()
            .unwrap_or_default();
        let column = table
            .column_index(&name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        let value = rewrite_values_calls(assignment.value.clone());
        bound.push((column, binder.bind(&value, &scope)?));
    }
    Ok(Some(Upsert::Update(bound)))
}

/// `VALUES(c)` → `__NEW_ROW.c`.
fn rewrite_values_calls(mut expr: Expr) -> Expr {
    let _ = visit_expressions_mut(&mut expr, |node| {
        if let Expr::Function(function) = node
            && function.name.to_string().eq_ignore_ascii_case("VALUES")
            && let FunctionArguments::List(list) = &function.args
            && let [FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(column)))] =
                list.args.as_slice()
        {
            *node = Expr::CompoundIdentifier(vec![
                Ident::with_quote('`', NEW_ROW),
                column.clone(),
            ]);
        }
        ControlFlow::<()>::Continue(())
    });
    expr
}

/// Apply the rule to one row about to be inserted. Returns the affected count
/// MySQL reports when the row was handled here, or `None` when the caller
/// should insert it (after `REPLACE` removed the rows in its way, with their
/// number added to `removed`).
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
