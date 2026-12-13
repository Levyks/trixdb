//! INSERT, UPDATE, and DELETE execution.

use std::collections::HashMap;

use sqlparser::ast::{
    AssignmentTarget, Delete, Expr, FromTable, Insert, SelectItem, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Update,
};
use trixdb_core::{DbError, Row, Value};
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{Catalog, TableDef, allocate_table_rowids, next_sequence_value_committed};
use crate::config::SessionConfig;
use crate::expr::Binder;
use crate::ident::{compound_object_name, normalize_ident};
use crate::parser::parse_statement;
use crate::planner::{ReadContext, collect_planned, object_name_parts, resolve_schema_name};
use crate::rowstore::{
    delete_row_and_indexes, find_or_create_partition, partitions_for_scan, scan_table_rows,
    write_row_and_indexes_visible,
};
use crate::values::coerce_value;

/// Distinguishes how an INSERT input cell was supplied (Q2.1). The states
/// matter even when the evaluated value is NULL: only omitted columns and the
/// DEFAULT keyword receive the column default; a supplied NULL stays NULL.
#[derive(Debug, Clone)]
pub enum InputCell {
    Omitted,
    DefaultKeyword,
    Supplied(Value),
}

pub async fn insert(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &Catalog,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    insert: &Insert,
    sequence_currval: &mut HashMap<(String, String), i64>,
) -> Result<u64, DbError> {
    let binds = inputs.values;
    let layout = inputs.layout;
    if insert.ignore
        || insert.overwrite
        || insert.partitioned.is_some()
        || !insert.after_columns.is_empty()
        || insert.on.is_some()
        || insert.returning.is_some()
        || insert.output.is_some()
        || !insert.assignments.is_empty()
        || insert.replace_into
        || insert.multi_table_insert_type.is_some()
        || !insert.multi_table_into_clauses.is_empty()
        || !insert.multi_table_when_clauses.is_empty()
        || insert.multi_table_else_clause.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported INSERT form for embedded Oracle v1".into(),
        ));
    }
    let TableObject::TableName(table_name) = &insert.table else {
        return Err(DbError::Unsupported(
            "INSERT into table functions/subqueries is not supported".into(),
        ));
    };
    let parts = object_name_parts(table_name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    if catalog.table(&schema, &name).is_none() && catalog.view(&schema, &name).is_some() {
        return Err(DbError::Unsupported(
            "DML through views is not supported".into(),
        ));
    }
    let table = catalog
        .table(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let target_columns = insert_target_columns(&table, insert, config)?;
    let rows = insert_input_rows(
        txn,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
    )?;

    let needs_rowid = table
        .columns
        .iter()
        .any(|column| column.hidden && column.name == "_ROWID");
    let first_rowid = if needs_rowid && !rows.is_empty() {
        Some(
            allocate_table_rowids(
                storage,
                table.id,
                u64::try_from(rows.len())
                    .map_err(|_| DbError::Internal("insert row count overflow".into()))?,
            )
            .await?,
        )
    } else {
        None
    };

    let mut affected = 0u64;
    for (row_number, input) in rows.into_iter().enumerate() {
        let rowid = match first_rowid {
            Some(first) => {
                let offset = i64::try_from(row_number)
                    .map_err(|_| DbError::Internal("rowid counter overflow".into()))?;
                Some(
                    first
                        .checked_add(offset)
                        .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))?,
                )
            }
            None => None,
        };
        let row = prepare_insert_row(
            storage,
            catalog,
            &table,
            &target_columns,
            &input,
            config,
            rowid,
            sequence_currval,
        )
        .await?;
        let partition = find_or_create_partition(txn, storage, catalog, &table, &row).await?;
        write_row_and_indexes_visible(txn, catalog, &table, partition.id, &row)?;
        affected += 1;
    }
    Ok(affected)
}

fn insert_target_columns(
    table: &TableDef,
    insert: &Insert,
    config: &SessionConfig,
) -> Result<Vec<usize>, DbError> {
    if insert.columns.is_empty() {
        return Ok(table
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| !column.hidden)
            .map(|(index, _)| index)
            .collect());
    }
    let mut out = Vec::with_capacity(insert.columns.len());
    for object in &insert.columns {
        let parts = object_name_parts(object, config)?;
        let Some(name) = parts.last() else {
            return Err(DbError::Syntax("empty INSERT column name".into()));
        };
        let index = table
            .column_index(name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        if out.contains(&index) {
            return Err(DbError::Constraint(format!(
                "duplicate INSERT column {name}"
            )));
        }
        out.push(index);
    }
    Ok(out)
}

fn insert_input_rows(
    txn: &Transaction,
    catalog: &Catalog,
    config: &SessionConfig,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    insert: &Insert,
    width: usize,
) -> Result<Vec<Vec<InputCell>>, DbError> {
    let Some(source) = &insert.source else {
        if width == 0 {
            return Ok(vec![Vec::new()]);
        }
        return Err(DbError::Syntax("INSERT requires a source query".into()));
    };
    match source.body.as_ref() {
        SetExpr::Values(values)
            if source.order_by.is_none()
                && source.limit_clause.is_none()
                && source.fetch.is_none() =>
        {
            let mut binder = Binder::new(binds, config, layout);
            let empty_scope = crate::expr::Scope::default();
            let empty_row = Row::new(Vec::new());
            let mut rows = Vec::with_capacity(values.rows.len());
            for row in &values.rows {
                if row.content.len() != width {
                    return Err(DbError::TypeMismatch(format!(
                        "INSERT row has {} values but target expects {width}",
                        row.content.len()
                    )));
                }
                let mut cells = Vec::with_capacity(width);
                for expr in &row.content {
                    // sqlparser surfaces the DEFAULT keyword as a bare
                    // identifier; in Oracle `DEFAULT` is reserved and can
                    // never be a column reference, so the keyword meaning is
                    // unambiguous in this scope-free position.
                    if let Expr::Identifier(ident) = expr
                        && ident.quote_style.is_none()
                        && ident.value.eq_ignore_ascii_case("DEFAULT")
                    {
                        cells.push(InputCell::DefaultKeyword);
                        continue;
                    }
                    cells.push(InputCell::Supplied(
                        binder.bind(expr, &empty_scope)?.eval(&empty_row, None)?,
                    ));
                }
                rows.push(cells);
            }
            Ok(rows)
        }
        _ => {
            let ctx = ReadContext {
                txn,
                catalog,
                config,
                binds,
                layout,
                partition_trace: None,
                explain_only: false,
                instr: None,
                view_path: &[],
            };
            let (schema, rows) = collect_planned(source, &ctx)?;
            if schema.len() != width {
                return Err(DbError::TypeMismatch(format!(
                    "INSERT source has {} columns but target expects {width}",
                    schema.len()
                )));
            }
            Ok(rows
                .into_iter()
                .map(|row| row.values.into_iter().map(InputCell::Supplied).collect())
                .collect())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn prepare_insert_row(
    storage: &Storage,
    catalog: &Catalog,
    table: &TableDef,
    target_columns: &[usize],
    input: &[InputCell],
    config: &SessionConfig,
    rowid: Option<i64>,
    sequence_currval: &mut HashMap<(String, String), i64>,
) -> Result<Vec<Value>, DbError> {
    if input.len() != target_columns.len() {
        return Err(DbError::TypeMismatch(format!(
            "INSERT input has {} values but target expects {}",
            input.len(),
            target_columns.len()
        )));
    }
    // Build the assignment map once: every non-hidden column is either
    // supplied or omitted. Defaults apply only to omitted columns and the
    // DEFAULT keyword — never to a supplied NULL (Q2.1).
    let mut assignments: Vec<InputCell> = vec![InputCell::Omitted; table.columns.len()];
    for (column_idx, cell) in target_columns.iter().zip(input) {
        assignments[*column_idx] = cell.clone();
    }
    let mut row = vec![Value::Null; table.columns.len()];
    for (index, column) in table.columns.iter().enumerate() {
        if column.hidden {
            continue;
        }
        match &assignments[index] {
            InputCell::Supplied(value) => {
                row[index] = coerce_value(value.clone(), &column.data_type)?;
            }
            InputCell::Omitted | InputCell::DefaultKeyword => {
                if let Some(default_sql) = &column.default_sql {
                    let expr = parse_default_expr(default_sql, config)?;
                    let value = if let Some(value) = evaluate_direct_sequence_default(
                        storage,
                        catalog,
                        config,
                        &expr,
                        sequence_currval,
                    )
                    .await?
                    {
                        value
                    } else {
                        let mut binder =
                            Binder::new(&[], config, crate::params::BindLayout::empty());
                        binder
                            .bind(&expr, &crate::expr::Scope::default())?
                            .eval(&Row::new(Vec::new()), None)?
                    };
                    row[index] = coerce_value(value, &column.data_type)?;
                }
            }
        }
    }
    for (index, column) in table.columns.iter().enumerate() {
        if column.hidden && column.name == "_ROWID" {
            row[index] =
                Value::Int64(rowid.ok_or_else(|| {
                    DbError::Internal("missing preallocated hidden rowid".into())
                })?);
        }
    }
    validate_not_null(table, &row)?;
    Ok(row)
}

/// Evaluate a DDL-captured default that is exactly `seq.NEXTVAL` or
/// `seq.CURRVAL`. Keeping the expression textual in the catalog avoids baking
/// a sequence value at CREATE TABLE time; allocation happens once per inserted
/// row here, in the same non-transactional sequence mini-transaction used for
/// explicit SQL references.
async fn evaluate_direct_sequence_default(
    storage: &Storage,
    catalog: &Catalog,
    config: &SessionConfig,
    expr: &Expr,
    sequence_currval: &mut HashMap<(String, String), i64>,
) -> Result<Option<Value>, DbError> {
    let Expr::CompoundIdentifier(parts) = expr else {
        return Ok(None);
    };
    if parts.len() < 2 {
        return Ok(None);
    }
    let terminal = normalize_ident(parts.last().expect("len checked"), config.dialect);
    if terminal != "NEXTVAL" && terminal != "CURRVAL" {
        return Ok(None);
    }
    let (schema, name) =
        compound_object_name(&parts[..parts.len() - 1], &config.schema, config.dialect)?;
    let sequence = catalog
        .sequence(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
    if terminal == "CURRVAL" {
        return sequence_currval
            .get(&(schema, name))
            .copied()
            .map(|value| Some(Value::Int64(value)))
            .ok_or_else(|| {
                DbError::Constraint(format!(
                    "CURRVAL before NEXTVAL for sequence {}",
                    sequence.name
                ))
            });
    }
    let value = next_sequence_value_committed(storage, &sequence).await?;
    sequence_currval.insert((schema, name), value);
    Ok(Some(Value::Int64(value)))
}

fn parse_default_expr(sql: &str, config: &SessionConfig) -> Result<Expr, DbError> {
    let parsed = parse_statement(&format!("SELECT {sql}"), config.dialect)?;
    let Statement::Query(query) = parsed.statement else {
        return Err(DbError::Internal("default did not parse as a query".into()));
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(DbError::Internal("default did not parse as SELECT".into()));
    };
    let Some(SelectItem::UnnamedExpr(expr)) = select.projection.first() else {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    };
    if select.projection.len() != 1 {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    }
    Ok(expr.clone())
}

fn validate_not_null(table: &TableDef, row: &[Value]) -> Result<(), DbError> {
    for (index, column) in table.columns.iter().enumerate() {
        if !column.nullable && row.get(index).is_none_or(Value::is_null) {
            return Err(DbError::NotNullViolation(format!(
                "{}.{}",
                table.qualified_name(),
                column.name
            )));
        }
    }
    Ok(())
}

pub async fn update(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &Catalog,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    update: &Update,
) -> Result<u64, DbError> {
    let binds = inputs.values;
    let layout = inputs.layout;
    if update.from.is_some()
        || update.returning.is_some()
        || update.output.is_some()
        || update.or.is_some()
        || !update.order_by.is_empty()
        || update.limit.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported UPDATE form for embedded Oracle v1".into(),
        ));
    }
    let (table, scope) = single_write_table(&update.table, catalog, config)?;
    let mut binder = Binder::new(binds, config, layout);
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = object_name_parts(object, config)?;
        let name = parts.last().cloned().unwrap_or_default();
        let column_idx = table
            .column_index(&name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        let expr = binder.bind(&assignment.value, &scope)?;
        assignments.push((column_idx, expr));
    }
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;

    let partitions = partitions_for_scan(txn, catalog, &table, predicate.as_ref())?;
    let rows = scan_table_rows(txn, &table, &partitions, predicate.as_ref())?;
    let mut affected = 0u64;
    for located in rows {
        let original = Row::new(located.values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&original, None)?.truthy() != Some(true)
        {
            continue;
        }
        let mut new_values = located.values.clone();
        for (column_idx, expr) in &assignments {
            let value = expr.eval(&original, None)?;
            new_values[*column_idx] = coerce_value(value, &table.columns[*column_idx].data_type)?;
        }
        validate_not_null(&table, &new_values)?;
        let target_partition =
            find_or_create_partition(txn, storage, catalog, &table, &new_values).await?;
        delete_row_and_indexes(
            txn,
            &table,
            located.partition,
            located.key.clone(),
            &located.values,
        )?;
        write_row_and_indexes_visible(txn, catalog, &table, target_partition.id, &new_values)?;
        affected += 1;
    }
    Ok(affected)
}

pub fn delete(
    txn: &mut Transaction,
    catalog: &Catalog,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    delete: &Delete,
) -> Result<u64, DbError> {
    let binds = inputs.values;
    let layout = inputs.layout;
    if delete.returning.is_some()
        || delete.output.is_some()
        || delete.using.is_some()
        || !delete.order_by.is_empty()
        || delete.limit.is_some()
        || !delete.tables.is_empty()
    {
        return Err(DbError::Unsupported(
            "unsupported DELETE form for embedded Oracle v1".into(),
        ));
    }
    let tables = match &delete.from {
        FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
    };
    if tables.len() != 1 {
        return Err(DbError::Unsupported(
            "multi-table DELETE is not supported".into(),
        ));
    }
    let (table, scope) = single_write_table(&tables[0], catalog, config)?;
    let mut binder = Binder::new(binds, config, layout);
    let predicate = delete
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let partitions = partitions_for_scan(txn, catalog, &table, predicate.as_ref())?;
    let rows = scan_table_rows(txn, &table, &partitions, predicate.as_ref())?;
    let mut affected = 0u64;
    for located in rows {
        let row = Row::new(located.values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&row, None)?.truthy() != Some(true)
        {
            continue;
        }
        delete_row_and_indexes(txn, &table, located.partition, located.key, &located.values)?;
        affected += 1;
    }
    Ok(affected)
}

fn single_write_table(
    table: &TableWithJoins,
    catalog: &Catalog,
    config: &SessionConfig,
) -> Result<(TableDef, crate::expr::Scope), DbError> {
    if !table.joins.is_empty() {
        return Err(DbError::Unsupported(
            "joined UPDATE/DELETE targets are not supported".into(),
        ));
    }
    let TableFactor::Table { name, alias, .. } = &table.relation else {
        return Err(DbError::Unsupported(
            "UPDATE/DELETE target must be a base table".into(),
        ));
    };
    let parts = object_name_parts(name, config)?;
    let (schema, table_name) = resolve_schema_name(&parts, config);
    if catalog.table(&schema, &table_name).is_none() && catalog.view(&schema, &table_name).is_some()
    {
        return Err(DbError::Unsupported(
            "DML through views is not supported".into(),
        ));
    }
    let table = catalog
        .table(&schema, &table_name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{table_name}")))?;
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, config.dialect))
        .unwrap_or_else(|| table.name.clone());
    Ok((table.as_ref().clone(), table.scope(Some(qualifier))))
}
