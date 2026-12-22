//! Index builds: `CREATE INDEX` and the indexes behind unique constraints.

use trixdb_catalog::{
    ColumnDef, FUNCTION_INDEX_PREFIX, IndexColumnDef, IndexDef, IndexKind, TableDef, TableExtras,
    persist_table, persist_table_extras,
};
use trixdb_compiler_port::schema::{CreateIndex, IndexKey};
use trixdb_core::cancel::Cancel;
use trixdb_core::{ConstraintState, DbError, Row, Value};
use trixdb_executor::{RowRead, rewrite_visible_payload, visit_table_rows};
use trixdb_ir::access::AccessPath;
use trixdb_rowstore::keyutil::{
    encode_guard_owner, unique_index_guard_key, unique_index_guard_range,
};
use trixdb_rowstore::values::coerce_column;
use trixdb_storage::{FrozenReadView, Transaction, WriteOp, key_codec};

use super::{SchemaEnv, is_rowid, stored_rows, table_partitions};

pub(super) fn create_index(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateIndex,
) -> Result<(), DbError> {
    let spec = &create.index;
    let target = &create.table;
    let mut table = env
        .catalog
        .table(&target.schema, &target.name)
        .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", target.schema, target.name)))?
        .as_ref()
        .clone();
    let (index_name, index_spelling) = match &spec.name {
        Some(label) => (label.key.clone(), label.spelling.clone()),
        None => {
            let fallback_name = spec
                .keys
                .first()
                .and_then(|(key, _)| match key {
                    IndexKey::Column { name, .. } => Some(name.clone()),
                    IndexKey::Expression { .. } => None,
                })
                .ok_or_else(|| DbError::Syntax("CREATE INDEX requires a name".into()))?;
            (fallback_name, String::new())
        }
    };
    if env
        .catalog
        .find_index(&target.schema, &index_name)
        .is_some()
    {
        if create.if_not_exists {
            return Ok(());
        }
        return Err(DbError::IndexAlreadyExists(format!(
            "{}.{}",
            target.schema, index_name
        )));
    }
    let mut extras = env
        .catalog
        .table_extras(table.id)
        .cloned()
        .unwrap_or_default();
    let mut expressions = spec.existing_expressions.clone();
    let mut keys = Vec::with_capacity(spec.keys.len());
    let mut added_expression = false;
    for (key, desc) in &spec.keys {
        let (name, prefix) = match key {
            IndexKey::Column { name, prefix } => (name.clone(), *prefix),
            IndexKey::Expression { sql, canonical } => {
                let column = match expressions.iter().find(|(known, _)| known == canonical) {
                    Some((_, column)) => column.clone(),
                    None => {
                        let column = add_expression_column(txn, env, &mut table, &mut extras, sql)?;
                        expressions.push((canonical.clone(), column.clone()));
                        added_expression = true;
                        column
                    }
                };
                (column, None)
            }
        };
        keys.push((name, *desc, prefix));
    }
    if added_expression {
        persist_table_extras(txn, &table.schema, table.id, &extras)?;
    }
    let columns = keys
        .iter()
        .map(|(name, desc, prefix)| {
            let slot = table
                .column_index(name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
            let column = &table.columns[slot];
            if column.hidden && !column.name.starts_with(FUNCTION_INDEX_PREFIX) {
                return Err(DbError::Unsupported(
                    "indexes on hidden rowid columns are not supported".into(),
                ));
            }
            Ok(IndexColumnDef {
                column_idx: slot,
                desc: *desc,
                prefix: *prefix,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if spec.unique {
        super::table::reject_zoned_key(&table.columns, columns.iter().map(|c| c.column_idx))?;
        let slots: Vec<usize> = columns.iter().map(|column| column.column_idx).collect();
        super::table::validate_mysql_partition_key_columns(&table, &slots, &index_name)?;
    }
    let index = IndexDef {
        id: next_index_id(&table),
        name: index_name,
        columns,
        unique: spec.unique,
        kind: IndexKind::Secondary,
        nulls: env.config.semantics().unique_nulls,
        spelling: index_spelling,
        // A standalone CREATE [UNIQUE] INDEX is never a constraint: Oracle and
        // MySQL agree that only in-table declarations produce constraint rows.
        constraint: None,
        state: ConstraintState::ENABLED_VALIDATED,
        attributes: spec.attributes.clone(),
        key_index: None,
    };
    table.indexes.push(index.clone());
    build_index(
        txn,
        &table,
        &index,
        spec.unique,
        env.cancel,
        env.unique_build_budget,
    )
    .map_err(|error| match error {
        DbError::UniqueViolation(_) => DbError::UniqueViolation(
            format!("existing rows violate unique index {}", index.name).into(),
        ),
        other => other,
    })?;
    persist_table(txn, &table)
}

pub(super) fn next_index_id(table: &TableDef) -> u32 {
    table
        .indexes
        .iter()
        .map(|index| index.id)
        .max()
        .unwrap_or(0)
        + 1
}

/// Write the entries of `index` for every stored row of `table`, claiming a
/// uniqueness guard per key when `guarded`.
///
/// Duplicates are found with the exact canonical guard bytes live validation
/// compares. The guards held at once are bounded by `budget`: a larger build
/// fails as a whole and publishes nothing.
pub(super) fn build_index(
    txn: &mut Transaction,
    table: &TableDef,
    index: &IndexDef,
    guarded: bool,
    cancel: &Cancel,
    budget: usize,
) -> Result<(), DbError> {
    let partitions = table_partitions(txn, table)?;
    let desc: Vec<bool> = index.columns.iter().map(|column| column.desc).collect();
    let mut needed = vec![false; table.columns.len()];
    for column in &index.columns {
        needed[column.column_idx] = true;
    }
    let row_prefix = key_codec::table_range(table.id).0.len();
    let entry_prefix = key_codec::index_prefix(table.id, index.id);
    let view = FrozenReadView::capture(txn);
    let mut guards: Vec<(Vec<u8>, WriteOp)> = Vec::new();
    for partition in &partitions {
        let mut entries: Vec<(Vec<u8>, WriteOp)> = Vec::new();
        visit_table_rows(
            &view,
            table,
            std::slice::from_ref(partition),
            &AccessPath::Full,
            RowRead::all(cancel).columns(&needed),
            |_, row_key, row| {
                let values = table.index_values(index, row);
                let key = table.canonical_index(index, &values)?;
                // A row key is the table's prefix and the primary key, which
                // is also what identifies the row in the index.
                let primary = &row_key[row_prefix..];
                if guarded && index.nulls.guard_required(&values) {
                    if guards.len() >= budget {
                        return Err(DbError::Unsupported(format!(
                            "unique index {} build exceeds the workspace budget of {budget} guards",
                            index.name
                        )));
                    }
                    // Guards name their owner exactly like live writes: later
                    // claims are validated against the owner's liveness.
                    let owner = encode_guard_owner(partition.id, 0, primary);
                    let guard = unique_index_guard_key(table.id, index.id, &key);
                    guards.push((guard, WriteOp::Put(owner)));
                }
                let mut entry =
                    Vec::with_capacity(entry_prefix.len() + key.len() * 9 + primary.len() + 2);
                entry.extend_from_slice(&entry_prefix);
                key_codec::encode_composite_key_into(&key, &desc, &mut entry);
                entry.extend_from_slice(primary);
                entries.push((entry, WriteOp::Put(Vec::new())));
                Ok(())
            },
        )?;
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        txn.put_sorted(partition.id, entries);
    }
    drop(view);
    guards.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    if guards.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(DbError::UniqueViolation(
            format!("existing rows violate unique constraint {}", index.name).into(),
        ));
    }
    txn.put_sorted(0, guards);
    Ok(())
}

/// Remove every entry and uniqueness guard of `index`.
pub(super) fn clear_index(
    txn: &mut Transaction,
    table: &TableDef,
    index: &IndexDef,
) -> Result<(), DbError> {
    let (start, end) = key_codec::index_range(table.id, index.id);
    for partition in table_partitions(txn, table)? {
        for (key, _) in txn.scan(partition.id, &start, &end)? {
            txn.delete(partition.id, key);
        }
    }
    let (start, end) = unique_index_guard_range(table.id, index.id);
    for (key, _) in txn.scan(0, &start, &end)? {
        txn.delete(0, key);
    }
    Ok(())
}

/// Make room for a column at `at` in every stored slot number.
pub(super) fn shift_slots(table: &mut TableDef, at: usize) {
    remap_slots(table, |slot| slot + usize::from(slot >= at));
}

/// Follow columns that moved, in every slot number the definition stores.
pub(super) fn remap_slots(table: &mut TableDef, moved: impl Fn(usize) -> usize) {
    let shift = |slot: &mut usize| *slot = moved(*slot);
    table.primary_key.iter_mut().for_each(shift);
    for index in &mut table.indexes {
        index
            .columns
            .iter_mut()
            .for_each(|column| shift(&mut column.column_idx));
    }
    for key in &mut table.foreign_keys {
        key.columns.iter_mut().for_each(shift);
    }
    if let Some(spec) = &mut table.partition {
        spec.remap_columns(moved);
    }
}

/// Where a new column goes: before the hidden row id, which stays last.
pub(super) fn insert_position(table: &TableDef) -> usize {
    match table.columns.last() {
        Some(last) if is_rowid(last) => table.columns.len() - 1,
        _ => table.columns.len(),
    }
}

/// An indexed expression is a hidden virtual column, recomputed by every
/// write, under an ordinary secondary index. Adds it and fills it for the
/// stored rows.
fn add_expression_column(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    table: &mut TableDef,
    extras: &mut TableExtras,
    sql: &str,
) -> Result<String, DbError> {
    let creation = env.creation();
    let data_type = env.bind_row(table, sql, &creation)?.data_type();
    let name = format!("{FUNCTION_INDEX_PREFIX}{:05}$", table.columns.len() + 1);
    let column_extras = extras.columns.entry(name.clone()).or_default();
    column_extras.generated_expr_sql = Some(sql.to_string());
    column_extras.generated_creation = Some(creation.clone());
    let at = insert_position(table);
    shift_slots(table, at);
    let mut column = ColumnDef::visible(name.clone(), data_type, true)?;
    column.hidden = true;
    table.columns.insert(at, column);
    fill_generated(txn, env, table, at, sql, &creation)?;
    Ok(name)
}

/// Compute a new generated column for the rows stored before it existed.
pub(super) fn fill_generated(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    table: &TableDef,
    slot: usize,
    sql: &str,
    creation: &trixdb_catalog::CreationContext,
) -> Result<(), DbError> {
    let rows = stored_rows(txn, table)?;
    if rows.is_empty() {
        return Ok(());
    }
    let mysql = env.mysql();
    let bound = env.bind_row(table, sql, creation)?.with_env(mysql.clone());
    for (partition, key, mut values) in rows {
        values.insert(slot, Value::Null);
        let row = Row::new(values);
        let computed = coerce_column(bound.eval(&row)?, &table.columns[slot], mysql.as_deref())?;
        let mut values = row.values;
        values[slot] = computed;
        rewrite_visible_payload(txn, table, partition, key, &values)?;
    }
    Ok(())
}
