//! DDL execution and persistent catalog maintenance.

use sqlparser::ast::{
    ColumnOption, CreateIndex, CreateTable, CreateTableOptions, CreateView, Expr, IndexColumn,
    ObjectType, SequenceOptions, TableConstraint,
};
use trixdb_core::{DataType, DbError, PartitionMeta, PartitionSpec};
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{
    ColumnDef, IndexColumnDef, IndexDef, SequenceDef, TableDef, ViewDef, allocate_counter_range,
    delete_partition_bucket_guard, delete_partition_metadata, delete_sequence_catalog_entry,
    delete_table_catalog_entry, delete_view_catalog_entry, persist_partition, persist_sequence,
    persist_table, persist_view, scan_partitions, write_partition_bucket_guard,
};
use crate::config::SessionConfig;
use crate::constraints::{Declared, referencing};
use crate::expr::{Binder, Scope};
use crate::ident::normalize_ident;
use crate::keyutil::{
    all_unique_index_guard_range, primary_key_guard_range, unique_index_guard_key,
    unique_index_guard_range,
};
use crate::parser::PartitionClause;
use crate::planner::{ReadContext, object_name_parts, plan_query, resolve_schema_name};
use crate::rowstore::{
    delete_row_and_indexes, drop_partition_data_and_metadata, partitions_for_scan, scan_table_rows,
};
use crate::values::convert_data_type;

/// Unique-constraint NULL policy for newly created constraints follows the
/// creation-time dialect (K3.2): Oracle exempts only all-NULL keys while
/// MySQL exempts any key containing NULL. The policy persists with the
/// constraint definition; writers never consult the session dialect.
fn creation_null_policy(config: &SessionConfig) -> crate::catalog::UniqueNulls {
    match config.dialect {
        crate::config::Dialect::Oracle => crate::catalog::UniqueNulls::ExemptAllNull,
        crate::config::Dialect::MySql => crate::catalog::UniqueNulls::ExemptAnyNull,
    }
}

pub fn create_table(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
) -> Result<Option<TableDef>, DbError> {
    if create.or_replace
        || create.temporary
        || create.external
        || create.dynamic
        || create.transient
        || create.volatile
        || create.iceberg
        || create.snapshot
        || create.query.is_some()
        || create.like.is_some()
        || create.clone.is_some()
        || create.partition_of.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE TABLE form for embedded Oracle v1".into(),
        ));
    }
    if create.columns.is_empty() {
        return Err(DbError::Syntax("CREATE TABLE requires columns".into()));
    }
    let parts = object_name_parts(&create.name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    if catalog.table(&schema, &name).is_some() {
        if create.if_not_exists {
            return Ok(None);
        }
        return Err(DbError::TableAlreadyExists(format!(
            "table {schema}.{name}"
        )));
    }
    if catalog.view(&schema, &name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "view {schema}.{name} already uses this object name"
        )));
    }

    let mut columns = Vec::with_capacity(create.columns.len() + 1);
    let mut pk_sets: Vec<Vec<usize>> = Vec::new();
    // Declared PRIMARY KEY constraint name (inline `CONSTRAINT x PRIMARY KEY`
    // or table-level). Oracle constraint and index names share a namespace;
    // the name becomes the primary-alias index name, which is already
    // persisted — no catalog format change is needed.
    let mut pk_constraint_name: Option<String> = None;
    let mut unique_sets: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    // Non-unique bare indexes declared inline (MySQL KEY/INDEX members).
    let mut plain_index_sets: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    let mut declared: Vec<Declared<'_>> = Vec::new();

    for ast_column in &create.columns {
        let column_name = normalize_ident(&ast_column.name, config.dialect);
        if columns
            .iter()
            .any(|column: &ColumnDef| column.name == column_name)
        {
            return Err(DbError::TableAlreadyExists(format!(
                "duplicate column {column_name}"
            )));
        }
        let data_type = convert_data_type(&ast_column.data_type, config.dialect)?;
        let mut nullable = true;
        let mut default_sql = None;
        let column_idx = columns.len();
        for option_def in &ast_column.options {
            match &option_def.option {
                ColumnOption::Null => nullable = true,
                ColumnOption::NotNull => nullable = false,
                ColumnOption::Default(expr) => {
                    // Parameters are rejected in stored defaults for the same
                    // reason as in stored views: the serialized text is
                    // re-parsed standalone for every inserted row.
                    let serialized = expr.to_string();
                    if serialized.contains('\u{1}') {
                        return Err(DbError::Unsupported(
                            "parameters are not supported in stored column defaults".into(),
                        ));
                    }
                    default_sql = Some(serialized);
                }
                ColumnOption::PrimaryKey(_) => {
                    nullable = false;
                    pk_sets.push(vec![column_idx]);
                    if let Some(name) = &option_def.name {
                        pk_constraint_name = Some(normalize_ident(name, config.dialect));
                    }
                }
                ColumnOption::Unique(unique) => {
                    let constraint_name = option_def
                        .name
                        .as_ref()
                        .or(unique.name.as_ref())
                        .or(unique.index_name.as_ref())
                        .map(|ident| normalize_ident(ident, config.dialect));
                    unique_sets.push((constraint_name, vec![column_idx]));
                }
                ColumnOption::Check(check) => declared.push(Declared::Check {
                    name: option_def
                        .name
                        .as_ref()
                        .or(check.name.as_ref())
                        .map(|ident| normalize_ident(ident, config.dialect)),
                    column: Some(column_idx),
                    check,
                }),
                ColumnOption::ForeignKey(key) => declared.push(Declared::ForeignKey {
                    name: option_def
                        .name
                        .as_ref()
                        .or(key.name.as_ref())
                        .map(|ident| normalize_ident(ident, config.dialect)),
                    columns: vec![column_idx],
                    key,
                }),
                ColumnOption::Comment(_) | ColumnOption::DialectSpecific(_) => {}
                other => {
                    return Err(DbError::Unsupported(format!(
                        "column option `{other}` is not supported"
                    )));
                }
            }
        }
        let mut column = ColumnDef::visible(column_name, data_type, nullable);
        column.spelling = crate::ident::raw_spelling(&ast_column.name);
        column.default_sql = default_sql;
        columns.push(column);
    }

    for constraint in &create.constraints {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                pk_sets.push(resolve_index_columns(&columns, &pk.columns, config)?);
                if let Some(name) = &pk.name {
                    pk_constraint_name = Some(normalize_ident(name, config.dialect));
                }
            }
            TableConstraint::Unique(unique) => {
                let constraint_name = unique
                    .name
                    .as_ref()
                    .or(unique.index_name.as_ref())
                    .map(|ident| normalize_ident(ident, config.dialect));
                unique_sets.push((
                    constraint_name,
                    resolve_index_columns(&columns, &unique.columns, config)?,
                ));
            }
            TableConstraint::Index(index) => {
                // MySQL KEY/INDEX table members are NON-unique bare indexes:
                // no uniqueness enforcement and no constraint row, exactly
                // like a standalone CREATE INDEX.
                let index_name = index
                    .name
                    .as_ref()
                    .map(|ident| normalize_ident(ident, config.dialect));
                plain_index_sets.push((
                    index_name,
                    resolve_index_columns(&columns, &index.columns, config)?,
                ));
            }
            TableConstraint::Check(check) => declared.push(Declared::Check {
                name: check
                    .name
                    .as_ref()
                    .map(|ident| normalize_ident(ident, config.dialect)),
                column: None,
                check,
            }),
            TableConstraint::ForeignKey(key) => declared.push(Declared::ForeignKey {
                name: key
                    .name
                    .as_ref()
                    .map(|ident| normalize_ident(ident, config.dialect)),
                columns: key
                    .columns
                    .iter()
                    .map(|ident| {
                        let column = normalize_ident(ident, config.dialect);
                        columns
                            .iter()
                            .position(|c| c.name == column)
                            .ok_or(DbError::ColumnNotFound(column))
                    })
                    .collect::<Result<_, _>>()?,
                key,
            }),
            other => {
                return Err(DbError::Unsupported(format!(
                    "table constraint `{other}` is not supported"
                )));
            }
        }
    }

    let primary_key = match pk_sets.len() {
        0 => Vec::new(),
        1 => pk_sets.remove(0),
        _ => {
            return Err(DbError::Constraint(
                "multiple PRIMARY KEY constraints".into(),
            ));
        }
    };
    for index in &primary_key {
        columns[*index].nullable = false;
    }

    reject_zoned_key(&columns, primary_key.iter().copied())?;
    for (_, unique) in &unique_sets {
        reject_zoned_key(&columns, unique.iter().copied())?;
    }

    let has_user_pk = !primary_key.is_empty();
    let mut primary_key = primary_key;
    if !has_user_pk {
        columns.push(ColumnDef::hidden_rowid());
        primary_key = vec![columns.len() - 1];
    }

    let partition = match partition_clause {
        Some(clause) => {
            let column_idx = columns
                .iter()
                .position(|column| column.name == clause.column)
                .ok_or_else(|| {
                    DbError::ColumnNotFound(format!("partition column {}", clause.column))
                })?;
            if !columns[column_idx].data_type.is_temporal()
                || matches!(columns[column_idx].data_type, DataType::TimestampTz { .. })
            {
                return Err(DbError::TypeMismatch(
                    "partition column must have TIMESTAMP/DATE type".into(),
                ));
            }
            columns[column_idx].nullable = false;
            Some(PartitionSpec {
                column_idx,
                interval_unit: clause.interval_unit,
                interval_count: clause.interval_count,
                retention: clause.retention,
                transition_bound: clause
                    .initial_partitions
                    .last()
                    .map(|partition| partition.high_bound),
            })
        }
        None => None,
    };

    // Allocate the object id outside the DDL transaction. This committed
    // allocation cannot be rolled back (ids may have gaps), but independent
    // concurrent DDL no longer conflicts on the shared counter key.
    let table_id_u64 = allocate_counter_range(storage, "TABLE_ID", 1, 1)?;
    if table_id_u64 > u64::from(crate::catalog::MAX_TABLE_ID) {
        return Err(DbError::Unsupported(format!(
            "table id space exhausted: maximum {} reached",
            crate::catalog::MAX_TABLE_ID
        )));
    }
    let table_id =
        u32::try_from(table_id_u64).map_err(|_| DbError::Internal("table id overflow".into()))?;

    let mut indexes = Vec::new();
    let mut next_index_id = 1u32;
    if has_user_pk {
        // Logical primary-key alias (K3): catalog-visible and optimizer
        // relevant, but backed by the row key itself — no physical secondary
        // entries, backfills or secondary lookups.
        indexes.push(IndexDef {
            id: next_index_id,
            name: pk_constraint_name
                .clone()
                .unwrap_or_else(|| format!("SYS_C{table_id}_PK")),
            columns: primary_key
                .iter()
                .map(|column_idx| IndexColumnDef {
                    column_idx: *column_idx,
                    desc: false,
                })
                .collect(),
            unique: true,
            kind: crate::catalog::IndexKind::PrimaryAlias,
            // PK components are non-null by definition; the policy is
            // recorded for uniformity and never affects enforcement.
            nulls: creation_null_policy(config),
            spelling: String::new(),
            constraint: Some(crate::catalog::ConstraintProvenance::PrimaryKey),
        });
        next_index_id += 1;
    }
    for (ordinal, (constraint_name, column_indexes)) in unique_sets.into_iter().enumerate() {
        indexes.push(IndexDef {
            id: next_index_id,
            name: constraint_name.unwrap_or_else(|| format!("SYS_C{table_id}_U{ordinal}")),
            columns: column_indexes
                .into_iter()
                .map(|column_idx| IndexColumnDef {
                    column_idx,
                    desc: false,
                })
                .collect(),
            unique: true,
            kind: crate::catalog::IndexKind::Secondary,
            nulls: creation_null_policy(config),
            spelling: String::new(),
            constraint: Some(crate::catalog::ConstraintProvenance::Unique),
        });
        next_index_id += 1;
    }
    for (ordinal, (index_name, column_indexes)) in plain_index_sets.into_iter().enumerate() {
        indexes.push(IndexDef {
            id: next_index_id,
            name: index_name.unwrap_or_else(|| format!("IX_{table_id}_{ordinal}")),
            columns: column_indexes
                .into_iter()
                .map(|column_idx| IndexColumnDef {
                    column_idx,
                    desc: false,
                })
                .collect(),
            unique: false,
            kind: crate::catalog::IndexKind::Secondary,
            nulls: creation_null_policy(config),
            spelling: String::new(),
            constraint: None,
        });
        next_index_id += 1;
    }
    let _ = next_index_id;

    let mut table = TableDef {
        id: table_id,
        schema,
        spelling: crate::ident::raw_object_spelling(&create.name).unwrap_or_default(),
        name,
        columns,
        primary_key,
        indexes,
        partition,
        creation: crate::config::CreationContext::capture(config),
        checks: Vec::new(),
        foreign_keys: Vec::new(),
    };
    crate::constraints::define(&mut table, declared, catalog, config)?;
    crate::catalog::ensure_namespace_in_txn(txn, &table.schema)?;
    persist_table(txn, &table)?;

    // Oracle allows one or more explicit range partitions before the interval
    // transition point. Their physical files are registered in the same
    // catalog commit as the table: META_PARTITION writes make the storage
    // transaction adopt them only when the whole DDL statement commits.
    if let Some(clause) = partition_clause
        && !clause.initial_partitions.is_empty()
    {
        validate_initial_partition_bounds(clause)?;
        let mut low_bound = i64::MIN;
        for initial in &clause.initial_partitions {
            let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
            storage.ensure_partition(id)?;
            let partition = PartitionMeta {
                id,
                name: initial.name.clone(),
                low_bound,
                high_bound: initial.high_bound,
            };
            persist_partition(txn, table_id, &partition)?;
            write_partition_bucket_guard(txn, table_id, &partition);
            low_bound = initial.high_bound;
        }
    }
    Ok(Some(table))
}

/// Create or replace a persistent read-only view. The defining query is
/// validated immediately with row reads disabled; execution re-plans the stored
/// query later so schema changes fail as invalid objects instead of relying on
/// a stale compiled plan.
pub fn create_view(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    create: &CreateView,
) -> Result<Option<ViewDef>, DbError> {
    if create.or_alter
        || create.materialized
        || create.secure
        || create.temporary
        || create.copy_grants
        || create.to.is_some()
        || create.params.is_some()
        || create.options != CreateTableOptions::None
        || !create.cluster_by.is_empty()
        || create.comment.is_some()
        || create.with_no_schema_binding
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE VIEW form for embedded Oracle v1".into(),
        ));
    }
    let parts = object_name_parts(&create.name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    let view_spelling = crate::ident::raw_object_spelling(&create.name);
    if catalog.table(&schema, &name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "table {schema}.{name} already uses this object name"
        )));
    }
    let existing_view = catalog.view(&schema, &name);
    if existing_view.is_some() {
        if create.if_not_exists {
            return Ok(None);
        }
        if !create.or_replace {
            return Err(DbError::TableAlreadyExists(format!("view {schema}.{name}")));
        }
    }

    // Parameters are rejected in stored view definitions: a placeholder
    // inside the query carries an internal occurrence id meaningful only
    // within the CREATE statement itself, and the stored text is re-parsed
    // standalone at every use. The control-character spelling is the precise
    // serialization marker of an internal occurrence.
    let view_query_sql = create.query.to_string();
    if view_query_sql.contains('\u{1}') {
        return Err(DbError::Unsupported(
            "parameters are not supported in stored view definitions".into(),
        ));
    }

    // Seed the expansion path with the object being defined. This rejects a
    // direct `CREATE OR REPLACE VIEW v AS SELECT * FROM v` and indirect cycles
    // through existing views rather than validating against the pre-replace
    // definition of `v`.
    let self_path = [(schema.clone(), name.clone())];
    let inferred = {
        let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
        let ctx = ReadContext {
            txn,
            frozen: &frozen,
            catalog,
            config,
            binds: &[],
            layout: crate::params::BindLayout::empty(),
            partition_trace: None,
            explain_only: true,
            instr: None,
            view_path: &self_path,
            // Validation is explain-only: no row is ever pulled, so an inert
            // token is correct here.
            cancel: crate::cancel::Cancel::never(),
            subquery_outer: None,
            outer_used_out: None,
            storage: None,
            catalog_pin: None,
            pending_stat_churn: None,
            for_update: None,
        };
        let planned = plan_query(&create.query, &ctx)?;
        if planned.deferred.is_some() {
            return Err(DbError::Unsupported(
                "sequence references are not supported in CREATE TABLE AS".into(),
            ));
        }
        planned.exec.schema().to_vec()
    };

    let explicit_names = create
        .columns
        .iter()
        .map(|column| {
            if column.data_type.is_some() || column.options.is_some() {
                return Err(DbError::Unsupported(
                    "view column types/options are not supported".into(),
                ));
            }
            Ok(normalize_ident(&column.name, config.dialect))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    if !explicit_names.is_empty() && explicit_names.len() != inferred.len() {
        return Err(DbError::TypeMismatch(format!(
            "view column list has {} names but query produces {} columns",
            explicit_names.len(),
            inferred.len()
        )));
    }

    let mut seen = std::collections::HashSet::new();
    let mut columns = Vec::with_capacity(inferred.len());
    for (index, runtime) in inferred.iter().enumerate() {
        let column_name = explicit_names
            .get(index)
            .cloned()
            .unwrap_or_else(|| runtime.name.clone());
        if !seen.insert(column_name.clone()) {
            return Err(DbError::Constraint(format!(
                "duplicate view column name {column_name}"
            )));
        }
        columns.push(ColumnDef::visible(
            column_name,
            runtime.data_type.clone(),
            runtime.nullable,
        ));
    }
    if columns.is_empty() {
        return Err(DbError::Syntax("CREATE VIEW query has no columns".into()));
    }

    let id = match existing_view.as_ref() {
        Some(existing) => existing.id,
        None => u32::try_from(allocate_counter_range(storage, "VIEW_ID", 1, 1)?)
            .map_err(|_| DbError::Internal("view id overflow".into()))?,
    };
    let view = ViewDef {
        id,
        schema,
        spelling: view_spelling.unwrap_or_default(),
        name,
        query_sql: view_query_sql,
        columns,
        creation: crate::config::CreationContext::capture(config),
    };
    crate::catalog::ensure_namespace_in_txn(txn, &view.schema)?;
    persist_view(txn, &view)?;
    Ok(Some(view))
}

fn validate_initial_partition_bounds(clause: &PartitionClause) -> Result<(), DbError> {
    let mut names = std::collections::HashSet::new();
    let mut previous = i64::MIN;
    for partition in &clause.initial_partitions {
        if !names.insert(partition.name.clone()) {
            return Err(DbError::Partition(format!(
                "duplicate partition name {}",
                partition.name
            )));
        }
        if partition.high_bound <= previous {
            return Err(DbError::Partition(
                "initial partition bounds must be strictly increasing".into(),
            ));
        }
        previous = partition.high_bound;
    }
    let transition = clause
        .initial_partitions
        .last()
        .map(|partition| partition.high_bound)
        .unwrap_or(i64::MIN);
    if transition == i64::MAX {
        return Err(DbError::Partition(
            "interval transition bound cannot be MAXVALUE".into(),
        ));
    }
    Ok(())
}

fn resolve_index_columns(
    columns: &[ColumnDef],
    index_columns: &[IndexColumn],
    config: &SessionConfig,
) -> Result<Vec<usize>, DbError> {
    let mut out = Vec::new();
    for index_column in index_columns {
        let name = match &index_column.column.expr {
            Expr::Identifier(ident) => normalize_ident(ident, config.dialect),
            Expr::CompoundIdentifier(parts) if parts.len() == 1 => {
                normalize_ident(&parts[0], config.dialect)
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "index expression `{other}` is not supported"
                )));
            }
        };
        let index = columns
            .iter()
            .position(|column| column.name == name)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        out.push(index);
    }
    if out.is_empty() {
        return Err(DbError::Syntax("index requires columns".into()));
    }
    Ok(out)
}

/// Oracle forbids zone-aware timestamps in unique and primary keys (ORA-02329):
/// equal instants written in different zones have no single key identity.
fn reject_zoned_key(
    columns: &[ColumnDef],
    mut key: impl Iterator<Item = usize>,
) -> Result<(), DbError> {
    if key.any(|idx| matches!(columns[idx].data_type, DataType::TimestampTz { .. })) {
        return Err(DbError::Constraint(
            "a TIMESTAMP WITH TIME ZONE column cannot be unique or a primary key".into(),
        ));
    }
    Ok(())
}

pub fn create_index(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    create: &CreateIndex,
    unique_build_budget: usize,
    cancel: &crate::cancel::Cancel,
) -> Result<Option<(TableDef, IndexDef)>, DbError> {
    if create.concurrently
        || !create.include.is_empty()
        || !create.with.is_empty()
        || create.predicate.is_some()
        || !create.index_options.is_empty()
        || !create.alter_options.is_empty()
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE INDEX options".into(),
        ));
    }
    let Some(name_object) = &create.name else {
        return Err(DbError::Syntax("CREATE INDEX requires a name".into()));
    };
    let name_parts = object_name_parts(name_object, config)?;
    let index_name = name_parts.last().cloned().unwrap_or_default();
    let table_parts = object_name_parts(&create.table_name, config)?;
    let (schema, table_name) = resolve_schema_name(&table_parts, config);
    let Some(table) = catalog.table(&schema, &table_name) else {
        return Err(DbError::TableNotFound(format!("{schema}.{table_name}")));
    };
    let mut table = table.as_ref().clone();
    if catalog.find_index(&schema, &index_name).is_some() {
        if create.if_not_exists {
            return Ok(None);
        }
        return Err(DbError::TableAlreadyExists(format!(
            "index {schema}.{index_name}"
        )));
    }
    let columns = resolve_index_columns_with_direction(&table, &create.columns, config)?;
    if create.unique {
        reject_zoned_key(&table.columns, columns.iter().map(|c| c.column_idx))?;
    }
    let id = table
        .indexes
        .iter()
        .map(|index| index.id)
        .max()
        .unwrap_or(0)
        + 1;
    let index = IndexDef {
        id,
        name: index_name,
        columns,
        unique: create.unique,
        kind: crate::catalog::IndexKind::Secondary,
        nulls: creation_null_policy(config),
        spelling: crate::ident::raw_object_spelling(name_object).unwrap_or_default(),
        // A standalone CREATE [UNIQUE] INDEX is never a constraint — Oracle
        // and MySQL agree: only in-table declarations produce constraint rows.
        constraint: None,
    };
    table.indexes.push(index.clone());

    // Backfill existing rows. `row_and_index_keys` uses the updated index list;
    // the new index is always last, so write only that final key. Uniqueness is
    // checked against rows already present in all table partitions.
    let partitions = partitions_for_scan(txn, catalog, &table, None)?;
    let rows = scan_table_rows(
        &trixdb_storage::FrozenReadView::capture(txn),
        &table,
        &partitions,
        None,
        cancel,
    )?;
    let desc = index
        .columns
        .iter()
        .map(|column| column.desc)
        .collect::<Vec<_>>();
    // Duplicate detection uses exact canonical guard bytes in a hash set
    // (K3.4) — byte-identical guards are exactly what live validation would
    // conflict on, detection is O(1) per row, and nonunique builds track
    // nothing. The workspace is bounded by the configured budget: exceeding
    // it fails the whole build with an explicit resource error and publishes
    // nothing, rather than chunking the index into visible fragments.
    let mut seen: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
    for row in rows {
        let values = table.index_values(&index, &row.values);
        let key_values = key_codec::canonical_key_tuple(&table.index_types(&index), &values)?;
        if create.unique && index.nulls.guard_required(&values) {
            let guard_key = unique_index_guard_key(table.id, index.id, &key_values);
            if seen.len() >= unique_build_budget {
                return Err(DbError::Unsupported(format!(
                    "unique index {} build exceeds the workspace budget of {unique_build_budget} guards",
                    index.name
                )));
            }
            if !seen.insert(guard_key) {
                return Err(DbError::UniqueViolation(format!(
                    "existing rows violate unique index {}",
                    index.name
                )));
            }
        }
        let pk_values = table.pk_values(&row.values);
        let pk_values = key_codec::canonical_key_tuple(&table.pk_types(), &pk_values)?;
        if create.unique && index.nulls.guard_required(&values) {
            // Backfilled guards are owner-bearing exactly like live writes:
            // validation of later claims depends on the owner identity.
            let owner = crate::keyutil::encode_guard_owner(
                row.partition,
                0,
                &key_codec::encode_composite_key(&pk_values, &[]),
            );
            txn.put(
                0,
                unique_index_guard_key(table.id, index.id, &key_values),
                owner,
            );
        }
        let key = key_codec::index_key(table.id, index.id, &key_values, &desc, &pk_values);
        txn.put(row.partition, key, Vec::new());
    }
    persist_table(txn, &table)?;
    Ok(Some((table, index)))
}

fn resolve_index_columns_with_direction(
    table: &TableDef,
    index_columns: &[IndexColumn],
    config: &SessionConfig,
) -> Result<Vec<IndexColumnDef>, DbError> {
    let mut out = Vec::new();
    for index_column in index_columns {
        let name = match &index_column.column.expr {
            Expr::Identifier(ident) => normalize_ident(ident, config.dialect),
            Expr::CompoundIdentifier(parts) if parts.len() == 1 => {
                normalize_ident(&parts[0], config.dialect)
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "index expression `{other}` is not supported"
                )));
            }
        };
        let column_idx = table
            .column_index(&name)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        if table.columns[column_idx].hidden {
            return Err(DbError::Unsupported(
                "indexes on hidden rowid columns are not supported".into(),
            ));
        }
        out.push(IndexColumnDef {
            column_idx,
            desc: index_column.column.options.asc == Some(false),
        });
    }
    if out.is_empty() {
        return Err(DbError::Syntax("CREATE INDEX requires columns".into()));
    }
    Ok(out)
}

fn maintenance_partition_name(expr: &Expr, config: &SessionConfig) -> Result<String, DbError> {
    match expr {
        Expr::Identifier(ident) => Ok(normalize_ident(ident, config.dialect)),
        other => Err(DbError::Unsupported(format!(
            "partition name must be an identifier, got `{other}`"
        ))),
    }
}

fn partitioned_maintenance_table(
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    table_name: &sqlparser::ast::ObjectName,
) -> Result<TableDef, DbError> {
    let parts = object_name_parts(table_name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    let table = catalog
        .table(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    if table.partition.is_none() {
        return Err(DbError::Unsupported(format!(
            "partition maintenance requires a partitioned table: {schema}.{name}"
        )));
    }
    Ok(table.as_ref().clone())
}

/// Execute Oracle `ALTER TABLE ... DROP PARTITION ...` for one or more named
/// partitions. Data files are only unlinked by the session layer after the
/// catalog-removal transaction commits.
pub fn drop_table_partitions(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    table_name: &sqlparser::ast::ObjectName,
    partition_exprs: &[Expr],
    if_exists: bool,
) -> Result<Vec<u64>, DbError> {
    let table = partitioned_maintenance_table(catalog, config, table_name)?;
    let partitions = scan_partitions(txn, table.id)?;
    let mut physical_partitions = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for expr in partition_exprs {
        let partition_name = maintenance_partition_name(expr, config)?;
        if !seen.insert(partition_name.clone()) {
            continue;
        }
        let Some(partition) = partitions
            .iter()
            .find(|partition| partition.name == partition_name)
            .cloned()
        else {
            if if_exists {
                continue;
            }
            return Err(DbError::Partition(format!(
                "partition {partition_name} does not exist on {}",
                table.qualified_name()
            )));
        };
        // C4.1: no row enumeration. Whole-partition removal deletes the
        // physical keyspace wholesale; the uniqueness guards rows in this
        // partition owned become retired-owner debt the moment membership
        // publishes. Guard validation resolves owner liveness in the
        // reader's catalog cut, so a guard whose owner partition is no
        // longer a live member is reclaimable without touching physical
        // bytes; the incremental sweeper reclaims the debt keys.
        drop_partition_data_and_metadata(txn, &table, partition.id)?;
        if partition.id != 0 {
            physical_partitions.push(partition.id);
        }
    }
    Ok(physical_partitions)
}

/// Execute `TRUNCATE TABLE` / `ALTER TABLE ... TRUNCATE PARTITION` by removing
/// row and secondary-index entries while preserving partition metadata.
pub fn truncate_table_partitions(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    table_name: &sqlparser::ast::ObjectName,
    partition_exprs: Option<&[Expr]>,
) -> Result<u64, DbError> {
    let parts = object_name_parts(table_name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    let table = catalog
        .table(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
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
    let selected: Vec<PartitionMeta> = match partition_exprs {
        Some(exprs) => {
            if table.partition.is_none() {
                return Err(DbError::Unsupported(format!(
                    "TRUNCATE PARTITION requires a partitioned table: {schema}.{name}"
                )));
            }
            let mut selected = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for expr in exprs {
                let partition_name = maintenance_partition_name(expr, config)?;
                if !seen.insert(partition_name.clone()) {
                    continue;
                }
                let Some(partition) = available
                    .iter()
                    .find(|partition| partition.name == partition_name)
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
        return Err(DbError::Oracle {
            code: 2266,
            message: "unique/primary keys in table referenced by enabled foreign keys".into(),
        });
    }

    let (row_start, row_end) = key_codec::table_range(table.id);
    let mut affected = 0u64;
    for partition in selected {
        for (row_key, encoded) in txn.scan(partition.id, &row_start, &row_end)? {
            let row = key_codec::decode_row(&encoded)?;
            delete_row_and_indexes(txn, &table, partition.id, row_key, &row)?;
            affected += 1;
        }
    }
    catalog.statistics().invalidate(table.id);
    Ok(affected)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedObject {
    pub schema: String,
    pub name: String,
    /// Physical partitions that may be unlinked only after the catalog-removal
    /// transaction has committed successfully.
    pub physical_partitions: Vec<u64>,
}

pub fn drop_object(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    object_type: &ObjectType,
    if_exists: bool,
    names: &[sqlparser::ast::ObjectName],
    cascade_constraints: bool,
) -> Result<Vec<DroppedObject>, DbError> {
    let mut dropped = Vec::new();
    for name in names {
        let parts = object_name_parts(name, config)?;
        let (schema, object_name) = resolve_schema_name(&parts, config);
        match object_type {
            ObjectType::Table => {
                let Some(table) = catalog.table(&schema, &object_name) else {
                    if if_exists {
                        continue;
                    }
                    return Err(DbError::TableNotFound(format!("{schema}.{object_name}")));
                };
                for (child, _) in referencing(catalog, &table) {
                    if child.id == table.id {
                        continue;
                    }
                    if !cascade_constraints {
                        return Err(DbError::Oracle {
                            code: 2449,
                            message: "unique/primary keys in table referenced by foreign keys"
                                .into(),
                        });
                    }
                    let mut child = child.as_ref().clone();
                    child.foreign_keys.retain(|key| {
                        key.parent_schema != table.schema || key.parent_table != table.name
                    });
                    persist_table(txn, &child)?;
                }
                let physical_partitions = drop_table(txn, &table)?;
                crate::security::purge_object_grants(
                    txn,
                    crate::security::ObjectClass::Table,
                    table.id,
                )?;
                dropped.push(DroppedObject {
                    schema,
                    name: object_name,
                    physical_partitions,
                });
            }
            ObjectType::View => {
                let Some(view) = catalog.view(&schema, &object_name) else {
                    if if_exists {
                        continue;
                    }
                    return Err(DbError::TableNotFound(format!(
                        "view {schema}.{object_name}"
                    )));
                };
                delete_view_catalog_entry(txn, &view);
                crate::security::purge_object_grants(
                    txn,
                    crate::security::ObjectClass::View,
                    view.id,
                )?;
                dropped.push(DroppedObject {
                    schema,
                    name: object_name,
                    physical_partitions: Vec::new(),
                });
            }
            ObjectType::Index => {
                let Some((table, index)) = catalog.find_index(&schema, &object_name) else {
                    if if_exists {
                        continue;
                    }
                    return Err(DbError::TableNotFound(format!(
                        "index {schema}.{object_name}"
                    )));
                };
                // A primary-key alias is the constraint's catalog identity,
                // not a droppable physical index — Oracle rejects dropping it
                // with ORA-02429 (cannot drop index used for enforcement of
                // primary/unique key); the constraint must be dropped instead.
                if index.is_primary_alias() {
                    return Err(DbError::Constraint(format!(
                        "cannot drop index {} used for enforcement of the primary key on {}",
                        index.name,
                        table.qualified_name()
                    )));
                }
                drop_index(txn, &table, &index)?;
                dropped.push(DroppedObject {
                    schema,
                    name: object_name,
                    physical_partitions: Vec::new(),
                });
            }
            ObjectType::Sequence => {
                let Some(sequence) = catalog.sequence(&schema, &object_name) else {
                    if if_exists {
                        continue;
                    }
                    return Err(DbError::TableNotFound(format!(
                        "sequence {schema}.{object_name}"
                    )));
                };
                delete_sequence_catalog_entry(txn, &sequence);
                crate::security::purge_object_grants(
                    txn,
                    crate::security::ObjectClass::Sequence,
                    sequence.id,
                )?;
                dropped.push(DroppedObject {
                    schema,
                    name: object_name,
                    physical_partitions: Vec::new(),
                });
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "DROP {other} is not supported"
                )));
            }
        }
    }
    Ok(dropped)
}

fn drop_table(txn: &mut Transaction, table: &TableDef) -> Result<Vec<u64>, DbError> {
    let partitions = if table.partition.is_some() {
        scan_partitions(txn, table.id)?
    } else {
        vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }]
    };
    for partition in &partitions {
        delete_table_keys_in_partition(txn, table, partition.id)?;
    }
    for partition in &partitions {
        if table.partition.is_some() {
            delete_partition_metadata(txn, table.id, partition.id);
            delete_partition_bucket_guard(txn, table.id, partition);
        }
    }
    // Cross-partition primary-key guards live in metadata partition zero and
    // are not covered by per-partition row/index range deletion.
    let (guard_start, guard_end) = primary_key_guard_range(table.id);
    for (key, _) in txn.scan(0, &guard_start, &guard_end)? {
        txn.delete(0, key);
    }
    let (unique_start, unique_end) = all_unique_index_guard_range(table.id);
    for (key, _) in txn.scan(0, &unique_start, &unique_end)? {
        txn.delete(0, key);
    }
    delete_table_catalog_entry(txn, table);
    // The caller performs physical unlinking only after the catalog-removal
    // transaction commits. Doing it here would make a failed/rolled-back DROP
    // destroy data whose catalog entry survived.
    Ok(partitions
        .iter()
        .filter(|partition| table.partition.is_some() && partition.id != 0)
        .map(|partition| partition.id)
        .collect())
}

fn delete_table_keys_in_partition(
    txn: &mut Transaction,
    table: &TableDef,
    partition: u64,
) -> Result<(), DbError> {
    let (row_start, row_end) = key_codec::table_range(table.id);
    for (key, _) in txn.scan(partition, &row_start, &row_end)? {
        txn.delete(partition, key);
    }
    for index in &table.indexes {
        let (start, end) = key_codec::index_range(table.id, index.id);
        for (key, _) in txn.scan(partition, &start, &end)? {
            txn.delete(partition, key);
        }
    }
    Ok(())
}

fn drop_index(txn: &mut Transaction, table: &TableDef, index: &IndexDef) -> Result<(), DbError> {
    let partitions = if table.partition.is_some() {
        scan_partitions(txn, table.id)?
    } else {
        vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }]
    };
    let (start, end) = key_codec::index_range(table.id, index.id);
    for partition in partitions {
        for (key, _) in txn.scan(partition.id, &start, &end)? {
            txn.delete(partition.id, key);
        }
    }
    let (guard_start, guard_end) = unique_index_guard_range(table.id, index.id);
    for (key, _) in txn.scan(0, &guard_start, &guard_end)? {
        txn.delete(0, key);
    }
    let mut updated = table.clone();
    updated.indexes.retain(|candidate| candidate.id != index.id);
    persist_table(txn, &updated)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn create_sequence(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    temporary: bool,
    if_not_exists: bool,
    name_object: &sqlparser::ast::ObjectName,
    data_type: Option<&sqlparser::ast::DataType>,
    sequence_options: &[SequenceOptions],
    owned_by: Option<&sqlparser::ast::ObjectName>,
) -> Result<Option<SequenceDef>, DbError> {
    if matches!(config.dialect, crate::config::Dialect::MySql) {
        return Err(DbError::Unsupported(
            "sequences are Oracle-only syntax in this project subset".into(),
        ));
    }
    if temporary || owned_by.is_some() || data_type.is_some() {
        return Err(DbError::Unsupported(
            "temporary/typed/owned sequences are not supported".into(),
        ));
    }
    let parts = object_name_parts(name_object, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    if catalog.sequence(&schema, &name).is_some() {
        if if_not_exists {
            return Ok(None);
        }
        return Err(DbError::TableAlreadyExists(format!(
            "sequence {schema}.{name}"
        )));
    }
    let mut start = 1i64;
    let mut increment = 1i64;
    let mut min_value = None;
    let mut max_value = None;
    let mut cycle = false;
    for option in sequence_options {
        match option {
            SequenceOptions::IncrementBy(expr, _) => increment = sequence_i64(expr, config)?,
            SequenceOptions::StartWith(expr, _) => start = sequence_i64(expr, config)?,
            SequenceOptions::MinValue(expr) => {
                min_value = expr
                    .as_ref()
                    .map(|expr| sequence_i64(expr, config))
                    .transpose()?
            }
            SequenceOptions::MaxValue(expr) => {
                max_value = expr
                    .as_ref()
                    .map(|expr| sequence_i64(expr, config))
                    .transpose()?
            }
            // In sqlparser this boolean represents the presence of `NO` in
            // `NO CYCLE`; invert it for the actual cycle permission.
            SequenceOptions::Cycle(no_cycle) => cycle = !*no_cycle,
            SequenceOptions::Cache(_) => {}
        }
    }
    if increment == 0 {
        return Err(DbError::Constraint(
            "sequence INCREMENT cannot be zero".into(),
        ));
    }
    // Oracle assigns bounding defaults when the DDL omits them (and
    // NOMINVALUE/NOMAXVALUE explicitly request these same defaults, not
    // unboundedness): ascending sequences run 1..=9999999999999999999999999999
    // (10^28-1), descending -(10^27-1)..=-1. The engine's sequence state is
    // i64, so the unrepresentable extremes clamp to the i64 range — a
    // documented representation divergence, never reachable because the
    // sequence state itself cannot leave i64 either way.
    if increment > 0 {
        min_value = min_value.or(Some(1));
        max_value = max_value.or(Some(i64::MAX));
    } else {
        max_value = max_value.or(Some(-1));
        min_value = min_value.or(Some(i64::MIN + 1));
    }
    let id = u32::try_from(allocate_counter_range(storage, "SEQUENCE_ID", 1, 1)?)
        .map_err(|_| DbError::Internal("sequence id overflow".into()))?;
    let sequence = SequenceDef {
        id,
        schema,
        name,
        start,
        increment,
        min_value,
        max_value,
        cycle,
    };
    crate::catalog::ensure_namespace_in_txn(txn, &sequence.schema)?;
    persist_sequence(txn, &sequence)?;
    Ok(Some(sequence))
}

fn sequence_i64(expr: &Expr, config: &SessionConfig) -> Result<i64, DbError> {
    let mut binder = Binder::new(&[], config, crate::params::BindLayout::empty());
    let bound = binder.bind(expr, &Scope::default())?;
    match bound.eval(&trixdb_core::Row::new(Vec::new()), None)? {
        trixdb_core::Value::Int64(value) => Ok(value),
        other => Err(DbError::TypeMismatch(format!(
            "sequence option must be an integer, got {other:?}"
        ))),
    }
}
