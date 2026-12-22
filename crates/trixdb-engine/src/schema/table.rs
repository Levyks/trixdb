//! `CREATE TABLE`, from a column list, another table or a query, and the
//! constraint definitions `ALTER TABLE` shares with it.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use trixdb_catalog::{
    CatalogState, CheckDef, ColumnDef, ConstraintProvenance, CreationContext, ForeignKeyDef,
    IdentityDef, IndexColumnDef, IndexDef, IndexKind, Label, MAX_TABLE_ID, TableDef, TableExtras,
    TempTableScope, allocate_counter_range, allocate_table_rowids, ensure_namespace_in_txn,
    persist_column_comment, persist_partition, persist_sequence, persist_table,
    persist_table_comment, persist_table_extras, write_partition_bucket_guard,
};
use trixdb_compiler_port::dml::{DmlSourceQuery, SourceQuery};
use trixdb_compiler_port::schema::{
    CreateTable, FixedPartitionDefinitions, IdentityColumn, IndexKey, NewIndex, ObjectTarget,
    PartitionKeyInput, PartitionRangeBound, Partitioning, TableColumn, TableConstraint,
    TableSource,
};
use trixdb_compiler_port::{DefinitionExpr, DefinitionRole};
use trixdb_core::{
    ColumnMeta, ConstraintState, DataType, DbError, Dialect, Domain, PartitionBoundValue,
    PartitionBounds, PartitionHashing, PartitionKeyComponent, PartitionKeyFunction, PartitionMeta,
    PartitionMethod, PartitionNullOrder, PartitionSpec, Row, Rule, TextKind, UniqueNulls, Value,
};
use trixdb_executor::publish_visible_row;
use trixdb_ir::expr::{BoundExpr, collect_expr_columns};
use trixdb_rowstore::values::coerce_column;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use super::SchemaEnv;

pub(super) fn create_table(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateTable,
) -> Result<Option<TableDef>, DbError> {
    let (schema, name) = (&create.name.schema, &create.name.name);
    if env.catalog.persistent_table(schema, name).is_some() {
        if create.if_not_exists {
            return Ok(None);
        }
        return Err(DbError::TableAlreadyExists(format!(
            "table {schema}.{name}"
        )));
    }
    if env.catalog.view(schema, name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "view {schema}.{name} already uses this object name"
        )));
    }
    match &create.source {
        TableSource::Columns => {
            if create.columns.is_empty() {
                return Err(DbError::Syntax("CREATE TABLE requires columns".into()));
            }
            let (table, _, _) = define_table(txn, env, create, &create.columns, None)?;
            Ok(Some(table))
        }
        TableSource::Like(source) => {
            create_like(txn, env, create, source).map(|(table, _)| Some(table))
        }
        TableSource::Query {
            query,
            fold_names,
            merge_by_name,
            materialized,
        } => {
            let (headings, rows) = source_rows(txn, env, query)?;
            let key_declares_not_null = env.config.semantics().key_declares_not_null;
            let (columns, leading) = if *merge_by_name {
                merged_columns(create, &headings, *fold_names, key_declares_not_null)?
            } else {
                (
                    derived_columns(create, &headings, *fold_names, key_declares_not_null)?,
                    0,
                )
            };
            check_ctas_indexes(create)?;
            let (table, _, partitions) =
                define_table(txn, env, create, &columns, materialized.clone())?;
            load_rows(txn, env, &table, partitions, leading, rows)?;
            Ok(Some(table))
        }
    }
}

fn check_ctas_indexes(create: &CreateTable) -> Result<(), DbError> {
    if create
        .constraints
        .iter()
        .any(|constraint| matches!(constraint, TableConstraint::Index(_)))
    {
        return Err(DbError::Unsupported(
            "indexes are not supported in CREATE TABLE ... AS".into(),
        ));
    }
    Ok(())
}

/// Create a MySQL session-local temporary table. Its definition lives only in
/// the session catalog cut; any rows a `CREATE ... AS SELECT` loads are
/// ordinary private temporary writes in the running transaction.
pub(super) fn create_session_temporary(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateTable,
) -> Result<(), DbError> {
    let (schema, name) = (&create.name.schema, &create.name.name);
    if env
        .session_temporaries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(schema, name)
    {
        if create.if_not_exists {
            return Ok(());
        }
        return Err(DbError::TableAlreadyExists(format!(
            "table {schema}.{name}"
        )));
    }
    let (table, extras) = match &create.source {
        TableSource::Columns => {
            if create.columns.is_empty() {
                return Err(DbError::Syntax("CREATE TABLE requires columns".into()));
            }
            let (table, extras, _) = define_table(txn, env, create, &create.columns, None)?;
            (table, extras)
        }
        TableSource::Like(source) => create_like(txn, env, create, source)?,
        TableSource::Query {
            query,
            fold_names,
            merge_by_name,
            materialized,
        } => {
            let (headings, rows) = source_rows(txn, env, query)?;
            let key_declares_not_null = env.config.semantics().key_declares_not_null;
            let (columns, leading) = if *merge_by_name {
                merged_columns(create, &headings, *fold_names, key_declares_not_null)?
            } else {
                (
                    derived_columns(create, &headings, *fold_names, key_declares_not_null)?,
                    0,
                )
            };
            check_ctas_indexes(create)?;
            let (table, extras, partitions) =
                define_table(txn, env, create, &columns, materialized.clone())?;
            load_rows(txn, env, &table, partitions, leading, rows)?;
            (table, extras)
        }
    };
    env.session_temporaries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(table, extras);
    Ok(())
}

/// Run the query of `CREATE TABLE ... AS` on the statement's cut.
fn source_rows(
    txn: &Transaction,
    env: &SchemaEnv<'_>,
    query: &SourceQuery,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    let frozen = Arc::new(FrozenReadView::capture(txn));
    let (headings, rows, deferred) = query.plan(DmlSourceQuery {
        for_update: None,
        txn,
        frozen: &frozen,
        catalog: env.catalog,
        config: env.config,
        binds: &[],
        layout: trixdb_compiler_port::BindLayout::empty(),
        cancel: env.cancel.clone(),
        storage: Some(env.storage.clone()),
        catalog_pin: Some(Arc::clone(env.catalog)),
        rights: crate::rights::as_plan_rights(Arc::clone(&env.rights)),
    })?;
    let rows = match deferred {
        Some(deferred) => trixdb_executor::seqproj::evaluate_deferred_projection(
            env.storage,
            env.catalog,
            &deferred,
            rows,
            &mut trixdb_executor::seqproj::SequenceCurrval::new(),
        )?,
        None => rows,
    };
    Ok((headings, rows))
}

/// The declared columns completed by, or taken from, the query's headings.
fn derived_columns(
    create: &CreateTable,
    headings: &[ColumnMeta],
    fold_names: bool,
    key_declares_not_null: bool,
) -> Result<Vec<TableColumn>, DbError> {
    if headings.is_empty() {
        return Err(DbError::Syntax(
            "CREATE TABLE AS SELECT query has no columns".into(),
        ));
    }
    if !create.columns.is_empty() && create.columns.len() != headings.len() {
        return Err(DbError::TypeMismatch(format!(
            "CREATE TABLE column list has {} columns but query produces {}",
            create.columns.len(),
            headings.len()
        )));
    }
    headings
        .iter()
        .enumerate()
        .map(|(index, heading)| {
            if let Some(column) = create.columns.get(index) {
                if column.generated.is_some() || column.identity.is_some() {
                    return Err(DbError::Unsupported(
                        "generated columns are not supported in CREATE TABLE ... AS".into(),
                    ));
                }
                let mut column = column.clone();
                column
                    .data_type
                    .get_or_insert_with(|| heading.data_type.clone());
                return Ok(column);
            }
            let name = if fold_names {
                heading.name.to_uppercase()
            } else {
                heading.name.clone()
            };
            if name.is_empty() {
                return Err(DbError::Rule(Rule::ViewColumnNeedsAlias));
            }
            // A dialect decides whether a key-implied NOT NULL is the
            // column's own (MySQL copies it) or only the key's (Oracle copies
            // only an explicitly declared NOT NULL).
            let nullable = if heading.not_null_from_key && !key_declares_not_null {
                true
            } else {
                heading.nullable
            };
            Ok(TableColumn {
                name,
                spelling: heading.name.clone(),
                data_type: Some(heading.data_type.clone()),
                declared_type: None,
                nullable,
                default: None,
                default_on_null: false,
                generated: None,
                identity: None,
                options: Default::default(),
            })
        })
        .collect()
}

/// The declared columns the query does not supply, then the query's columns,
/// each under its declaration when it has one. Returns how many come first.
fn merged_columns(
    create: &CreateTable,
    headings: &[ColumnMeta],
    fold_names: bool,
    key_declares_not_null: bool,
) -> Result<(Vec<TableColumn>, usize), DbError> {
    let undeclared = CreateTable {
        columns: Vec::new(),
        ..create.clone()
    };
    let derived = derived_columns(&undeclared, headings, fold_names, key_declares_not_null)?;
    let supplied = |column: &TableColumn| derived.iter().any(|other| other.name == column.name);
    let mut columns = Vec::with_capacity(create.columns.len() + derived.len());
    for column in &create.columns {
        if column.generated.is_some() || column.identity.is_some() {
            return Err(DbError::Unsupported(
                "generated columns are not supported in CREATE TABLE ... AS".into(),
            ));
        }
        if !supplied(column) {
            columns.push(column.clone());
        }
    }
    let leading = columns.len();
    columns.extend(derived.iter().map(|column| {
        create
            .columns
            .iter()
            .find(|declared| declared.name == column.name)
            .unwrap_or(column)
            .clone()
    }));
    Ok((columns, leading))
}

/// The stored form of a declared column. Identity and generated columns are
/// completed by the caller, which knows the table they belong to.
pub(super) fn column_def(
    column: &TableColumn,
    creation: &CreationContext,
) -> Result<ColumnDef, DbError> {
    let data_type = column.data_type.clone().ok_or_else(|| {
        DbError::Unsupported(format!("column `{}` needs a data type", column.name))
    })?;
    let mut def = ColumnDef::visible(column.name.clone(), data_type, column.nullable)?;
    def.spelling.clone_from(&column.spelling);
    def.invisible = column.options.invisible;
    if let Some(declared) = &column.declared_type {
        def.set_declared(declared.clone())?;
    }
    def.default_sql.clone_from(&column.default);
    if def.default_sql.is_some() {
        def.default_creation = Some(creation.clone());
    }
    Ok(def)
}

fn allocate_table_id(storage: &Storage) -> Result<u32, DbError> {
    // Allocated outside the DDL transaction: ids may have gaps, but
    // independent concurrent DDL does not conflict on the counter key.
    let id = allocate_counter_range(storage, "TABLE_ID", 1, 1)?;
    u32::try_from(id)
        .ok()
        .filter(|id| *id <= MAX_TABLE_ID)
        .ok_or_else(|| {
            DbError::Unsupported(format!(
                "table id space exhausted: maximum {MAX_TABLE_ID} reached"
            ))
        })
}

/// Create the sequence behind an identity column and return its definition
/// with the default that reads it.
pub(super) fn create_identity(
    txn: &mut Transaction,
    storage: &Storage,
    identity: &IdentityColumn,
    schema: &str,
    table: u32,
    slot: usize,
) -> Result<(IdentityDef, String), DbError> {
    let name = format!("ISEQ$$_{table}_{slot}");
    let mut command = identity.sequence.clone();
    command.schema = schema.to_string();
    command.name.clone_from(&name);
    crate::command::execute_create_identity_sequence(txn, storage, &command)?;
    let default = format!("\"{schema}\".\"{name}\".NEXTVAL");
    Ok((
        IdentityDef {
            generation: identity.generation,
            sequence_schema: schema.to_string(),
            sequence_name: name,
        },
        default,
    ))
}

/// A generated column may read only stored columns: rows are completed in one
/// pass, so a generated value is not there yet for another one.
fn check_generated(
    env: &SchemaEnv<'_>,
    table: &TableDef,
    extras: &TableExtras,
    sql: &str,
    creation: &CreationContext,
) -> Result<BoundExpr, DbError> {
    let bound = env.bind_row(table, sql, creation)?;
    let mut read = Vec::new();
    collect_expr_columns(&bound, &mut read);
    for slot in read {
        let name = &table.columns[slot].name;
        if extras
            .columns
            .get(name)
            .is_some_and(|extras| extras.generated_expr_sql.is_some())
        {
            return Err(DbError::ColumnNotFound(name.clone()));
        }
    }
    Ok(bound)
}

fn slots(columns: &[ColumnDef], names: &[String]) -> Result<Vec<usize>, DbError> {
    names
        .iter()
        .map(|name| {
            columns
                .iter()
                .position(|column| column.name == *name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))
        })
        .collect()
}

pub(super) fn key_columns(slots: &[usize]) -> Vec<IndexColumnDef> {
    slots
        .iter()
        .map(|slot| IndexColumnDef {
            column_idx: *slot,
            desc: false,
            prefix: None,
        })
        .collect()
}

/// Oracle forbids zone-aware timestamps in unique and primary keys (ORA-02329):
/// equal instants written in different zones have no single key identity.
pub(super) fn reject_zoned_key(
    columns: &[ColumnDef],
    mut key: impl Iterator<Item = usize>,
) -> Result<(), DbError> {
    if key.any(|slot| matches!(columns[slot].data_type, DataType::TimestampTz { .. })) {
        return Err(DbError::Rule(Rule::ZonedKey));
    }
    Ok(())
}

/// The name a key was declared with, its slots and its enforcement state.
type DeclaredKey = (Option<Label>, Vec<usize>, ConstraintState);

fn define_table(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateTable,
    declared: &[TableColumn],
    materialized_query: Option<String>,
) -> Result<(TableDef, TableExtras, Vec<PartitionMeta>), DbError> {
    let creation = env.creation();
    let mut columns: Vec<ColumnDef> = Vec::with_capacity(declared.len() + 1);
    let mut extras = TableExtras {
        temporary: create.temporary.or_else(|| {
            create
                .session_temporary
                .then_some(TempTableScope::PreserveRows)
        }),
        columns: BTreeMap::new(),
        materialized_query,
        options: create.options.recorded.clone(),
        created: trixdb_core::datetime::now_micros(),
    };
    let mut column_comments = Vec::new();
    for column in declared {
        if columns.iter().any(|known| known.name == column.name) {
            return Err(DbError::ColumnAlreadyExists(column.name.clone()));
        }
        columns.push(column_def(column, &creation)?);
        if let Some(comment) = &column.options.comment {
            column_comments.push((column.name.clone(), comment.clone()));
        }
        if column.default_on_null || column.options.stored || column.options.on_update_now {
            let extra = extras.columns.entry(column.name.clone()).or_default();
            extra.default_on_null |= column.default_on_null;
            extra.stored |= column.options.stored;
            extra.on_update_now |= column.options.on_update_now;
        }
    }

    let mut primary: Option<DeclaredKey> = None;
    let mut unique: Vec<DeclaredKey> = Vec::new();
    let mut plain: Vec<NewIndex> = Vec::new();
    for constraint in &create.constraints {
        match constraint {
            TableConstraint::PrimaryKey {
                name,
                columns: names,
                state,
            } => {
                let key = slots(&columns, names)?;
                if primary.is_some() {
                    return Err(DbError::PrimaryKeyExists);
                }
                primary = Some((name.clone(), key, *state));
            }
            TableConstraint::Unique {
                name,
                columns: names,
                state,
            } => unique.push((name.clone(), slots(&columns, names)?, *state)),
            TableConstraint::Index(spec) => plain.push((**spec).clone()),
            TableConstraint::Check { .. } | TableConstraint::ForeignKey { .. } => {}
        }
    }
    for (_, key, _) in primary.iter().chain(&unique) {
        reject_zoned_key(&columns, key.iter().copied())?;
    }

    let primary_key = match &primary {
        Some((_, key, state)) if state.enabled => {
            for slot in key {
                columns[*slot].require_for_key();
            }
            key.clone()
        }
        _ => {
            columns.push(ColumnDef::hidden_rowid());
            vec![columns.len() - 1]
        }
    };
    if create.session_temporary && create.partitioning.is_some() {
        return Err(DbError::Unsupported(
            "partitioned temporary tables are not supported".into(),
        ));
    }
    let declared_primary_key = primary.as_ref().map(|(_, key, _)| key.clone());
    let mysql = env.mysql();
    let partition_plan = create
        .partitioning
        .as_ref()
        .map(|clause| {
            plan_partitions(
                &mut columns,
                clause,
                declared_primary_key.as_deref(),
                creation.dialect,
                mysql.as_deref(),
            )
        })
        .transpose()?;
    let (partition, partition_plans) = match partition_plan {
        Some((spec, plans)) => (Some(spec), Some(plans)),
        None => (None, None),
    };

    let table_id = allocate_table_id(env.storage)?;
    for (slot, column) in declared.iter().enumerate() {
        if let Some(identity) = &column.identity {
            if create.session_temporary {
                return Err(DbError::Unsupported(
                    "AUTO_INCREMENT is not supported on temporary tables".into(),
                ));
            }
            let (def, default) = create_identity(
                txn,
                env.storage,
                identity,
                &create.name.schema,
                table_id,
                slot,
            )?;
            columns[slot].default_sql = Some(default);
            extras
                .columns
                .entry(column.name.clone())
                .or_default()
                .identity = Some(def);
        } else if let Some(sql) = &column.generated {
            let column_extras = extras.columns.entry(column.name.clone()).or_default();
            column_extras.generated_expr_sql = Some(sql.clone());
            column_extras.generated_creation = Some(creation.clone());
        }
    }

    let indexes = declared_indexes(table_id, env, &columns, primary, unique, plain)?;
    let mut table = TableDef {
        id: table_id,
        schema: create.name.schema.clone(),
        spelling: create.name.spelling.clone(),
        name: create.name.name.clone(),
        columns,
        primary_key,
        indexes,
        partition,
        creation: creation.clone(),
        checks: Vec::new(),
        foreign_keys: Vec::new(),
        definition_version: 0,
        dependencies: Vec::new(),
    };
    validate_mysql_partition_key_coverage(&table)?;
    for sql in declared
        .iter()
        .filter_map(|column| column.generated.as_ref())
    {
        check_generated(env, &table, &extras, sql, &creation)?;
    }
    for (slot, column) in declared.iter().enumerate() {
        if column.default.is_some() {
            env.check_default(&table, slot)?;
        }
    }
    for constraint in &create.constraints {
        match constraint {
            TableConstraint::Check {
                name,
                column,
                sql,
                state,
            } => {
                let check = define_check(env, &table, name, column.as_deref(), sql, *state)?;
                table.checks.push(check);
            }
            TableConstraint::ForeignKey { .. } => {
                let key = define_foreign_key(
                    env.catalog,
                    env.config.semantics().dialect,
                    &table,
                    constraint,
                )?;
                backing_foreign_key_index(
                    &mut table,
                    env.config.semantics().dialect,
                    &key,
                    env.config.semantics().unique_nulls,
                );
                table.foreign_keys.push(key);
            }
            _ => {}
        }
    }
    if !create.session_temporary {
        ensure_namespace_in_txn(txn, &table.schema)?;
        persist_table(txn, &table)?;
        persist_table_extras(txn, &table.schema, table.id, &extras)?;
        if let Some(comment) = &create.options.comment {
            persist_table_comment(txn, &table.schema, &table.name, comment)?;
        }
        for (column, comment) in &column_comments {
            persist_column_comment(txn, &table.schema, &table.name, column, comment)?;
        }
    }
    let partitions = match partition_plans {
        Some(plans) => create_partitions(txn, env.storage, table_id, plans, creation.dialect)?,
        None => Vec::new(),
    };
    Ok((table, extras, partitions))
}

fn declared_indexes(
    table: u32,
    env: &SchemaEnv<'_>,
    columns: &[ColumnDef],
    primary: Option<DeclaredKey>,
    unique: Vec<DeclaredKey>,
    plain: Vec<NewIndex>,
) -> Result<Vec<IndexDef>, DbError> {
    let nulls = env.config.semantics().unique_nulls;
    let mut indexes: Vec<IndexDef> = Vec::new();
    let mut add = |label: Option<Label>,
                   fallback: String,
                   columns: Vec<IndexColumnDef>,
                   unique: bool,
                   kind,
                   constraint: Option<_>,
                   state,
                   attributes| {
        let (name, spelling) = match label {
            Some(label) => (label.key, label.spelling),
            None => (fallback, String::new()),
        };
        indexes.push(IndexDef {
            id: indexes.len() as u32 + 1,
            name,
            columns,
            unique,
            kind,
            nulls,
            spelling,
            constraint,
            state,
            attributes,
            key_index: None,
        });
    };
    if let Some((name, key, state)) = primary {
        add(
            name,
            format!("SYS_C{table}_PK"),
            key_columns(&key),
            true,
            if state.enabled {
                IndexKind::PrimaryAlias
            } else {
                IndexKind::Secondary
            },
            Some(ConstraintProvenance::PrimaryKey),
            state,
            Default::default(),
        );
    }
    for (ordinal, (name, key, state)) in unique.into_iter().enumerate() {
        add(
            name,
            format!("SYS_C{table}_U{ordinal}"),
            key_columns(&key),
            true,
            IndexKind::Secondary,
            Some(ConstraintProvenance::Unique),
            state,
            Default::default(),
        );
    }
    for (ordinal, spec) in plain.into_iter().enumerate() {
        if spec.attributes.spatial {
            validate_spatial_index(columns, &spec)?;
        }
        let mut resolved = Vec::with_capacity(spec.keys.len());
        for (key, desc) in &spec.keys {
            let IndexKey::Column { name, prefix } = key else {
                return Err(DbError::Unsupported(
                    "expression keys in a table index require a standalone CREATE INDEX".into(),
                ));
            };
            let slot = columns
                .iter()
                .position(|column| !column.hidden && column.name == *name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
            resolved.push(IndexColumnDef {
                column_idx: slot,
                desc: *desc,
                prefix: *prefix,
            });
        }
        if spec.kind == IndexKind::Fulltext {
            if spec.unique {
                return Err(DbError::Unsupported(
                    "FULLTEXT indexes cannot be unique".into(),
                ));
            }
            validate_fulltext_columns(columns, &resolved)?;
        }
        let fallback = spec
            .keys
            .first()
            .and_then(|(key, _)| match key {
                IndexKey::Column { name, .. } => Some(name.clone()),
                IndexKey::Expression { .. } => None,
            })
            .unwrap_or_else(|| format!("IX_{table}_{ordinal}"));
        let constraint = if spec.declared_constraint && spec.unique {
            Some(ConstraintProvenance::Unique)
        } else {
            None
        };
        add(
            spec.name,
            fallback,
            resolved,
            spec.unique,
            spec.kind,
            constraint,
            ConstraintState::ENABLED_VALIDATED,
            spec.attributes,
        );
    }
    Ok(indexes)
}

/// A FULLTEXT index covers whole character columns, in the column's
/// character set; expressions, prefixes, directions and uniqueness do not
/// belong to it.
pub(super) fn validate_fulltext_columns(
    columns: &[ColumnDef],
    key: &[IndexColumnDef],
) -> Result<(), DbError> {
    if key.is_empty() {
        return Err(DbError::Syntax("FULLTEXT index requires columns".into()));
    }
    for part in key {
        if part.prefix.is_some() {
            return Err(DbError::Unsupported(
                "prefix lengths are not supported on FULLTEXT indexes".into(),
            ));
        }
        if part.desc {
            return Err(DbError::Unsupported(
                "descending columns are not supported on FULLTEXT indexes".into(),
            ));
        }
        let column = columns
            .get(part.column_idx)
            .ok_or_else(|| DbError::Internal("FULLTEXT index column is out of range".into()))?;
        if column.hidden || !column.data_type.is_text() {
            return Err(DbError::Unsupported(format!(
                "FULLTEXT index column `{}` must be a character column",
                column.name
            )));
        }
    }
    Ok(())
}

/// MySQL allows one NOT NULL geometry column in a SPATIAL index.
pub(super) fn validate_spatial_index(
    columns: &[ColumnDef],
    spec: &NewIndex,
) -> Result<(), DbError> {
    if spec.keys.len() != 1 {
        return Err(DbError::Rule(Rule::SpatialIndexKeyParts));
    }
    let (key, _) = &spec.keys[0];
    let IndexKey::Column { name, prefix } = key else {
        return Err(DbError::Unsupported(
            "expression keys in a table index require a standalone CREATE INDEX".into(),
        ));
    };
    if prefix.is_some() {
        return Err(DbError::Rule(Rule::SpatialIndexPrefix));
    }
    let slot = columns
        .iter()
        .position(|column| !column.hidden && column.name == *name)
        .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
    if !matches!(columns[slot].data_type, DataType::Geometry { .. }) {
        return Err(DbError::Rule(Rule::SpatialIndexGeometry));
    }
    if columns[slot].nullable {
        return Err(DbError::Rule(Rule::SpatialIndexNotNull));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct PartitionPlan {
    /// `None` is filled from the allocated id/ordinal by the creation dialect.
    name: Option<String>,
    ordinal: u32,
    bounds: PartitionBounds,
}

struct ResolvedPartitionKeyPart {
    component: PartitionKeyComponent,
    column: ColumnDef,
}

/// The bucket function the creating vendor applies to a hash or key scheme.
/// MySQL `HASH` reduces the integer value and MySQL `KEY` hashes the stored
/// bytes of integer columns, both reproduced exactly so `PARTITION (p)`
/// selection and partition metadata agree with MySQL. Oracle hashing and
/// MySQL `KEY` over other column types use TrixDB's stable hash.
fn partition_hashing(
    method: PartitionMethod,
    key: &[ResolvedPartitionKeyPart],
    dialect: Dialect,
) -> PartitionHashing {
    match (dialect, method) {
        (Dialect::MySql, PartitionMethod::Hash | PartitionMethod::LinearHash) => {
            PartitionHashing::MysqlValue
        }
        (Dialect::MySql, PartitionMethod::Key | PartitionMethod::LinearKey) => key
            .iter()
            .map(
                |part| match (&part.column.domain, part.component.function) {
                    (
                        Domain::Signed { bits } | Domain::Unsigned { bits },
                        PartitionKeyFunction::None,
                    ) => Some(bits / 8),
                    (Domain::Bool, PartitionKeyFunction::None) => Some(1),
                    _ => None,
                },
            )
            .collect::<Option<Vec<u8>>>()
            .map_or(PartitionHashing::Stable, |widths| {
                PartitionHashing::MysqlKey { widths }
            }),
        _ => PartitionHashing::Stable,
    }
}

fn comparison_partition_tuple(
    values: &[Value],
    key: &[ResolvedPartitionKeyPart],
) -> Result<Vec<Value>, DbError> {
    values.iter().zip(key).map(|(value, part)| {
        if !value.is_null() && matches!(part.column.data_type, DataType::Collated { collation, .. } if !collation.key_is_text()) {
            part.column.domain.canonical_key(value)
        } else {
            Ok(value.clone())
        }
    }).collect()
}

/// Types with a deterministic stored comparison/equality representation that
/// the fixed router can evaluate honestly. Large/loosely typed payloads and
/// vendor types whose values do not compare in SQL remain unsupported rather
/// than being routed by accidental representation order.
fn partition_column_supported(column: &ColumnDef, interval: bool) -> bool {
    if interval {
        // Preserve the existing Oracle interval input contract exactly:
        // zone-less DATE/TIMESTAMP columns are accepted, TIMESTAMP WITH TIME
        // ZONE is not. WITH LOCAL TIME ZONE follows the legacy behavior here.
        return column.data_type.is_temporal()
            && !matches!(column.data_type, DataType::TimestampTz { .. });
    }
    match &column.data_type {
        DataType::Decimal { .. }
        | DataType::Int64
        | DataType::Float32
        | DataType::Float64
        | DataType::BinaryDecimal { .. }
        | DataType::Date
        | DataType::DateOnly
        | DataType::Timestamp { .. } => true,
        DataType::Varchar { max_len } => {
            matches!(max_len, Some(len) if *len != DataType::CLOB_LENGTH)
        }
        DataType::Collated { max_len, collation } => {
            let _ = collation;
            matches!(max_len, Some(len) if *len != DataType::CLOB_LENGTH)
        }
        DataType::Bool | DataType::Unsigned { .. } | DataType::Year => true,
        DataType::Text(text) => {
            matches!(
                text.kind,
                TextKind::Varchar2 | TextKind::Char | TextKind::Nvarchar2 | TextKind::Nchar
            ) && matches!(text.max_len, Some(len) if len != DataType::CLOB_LENGTH)
        }
        _ => false,
    }
}

/// MySQL's type restriction is method-dependent: non-COLUMNS RANGE, LIST and
/// HASH expressions must produce an integer; COLUMNS methods admit integer,
/// date/datetime and bounded string columns; KEY accepts broader input because
/// the server-side hash produces the integer. Temporal extraction functions
/// already prove their integer result, and their input type is checked before
/// this method-specific test.
fn mysql_partition_column_supported(
    column: &ColumnDef,
    method: PartitionMethod,
    function: PartitionKeyFunction,
) -> bool {
    if function.is_temporal() {
        return true;
    }
    let integer = matches!(
        &column.data_type,
        DataType::Int64 | DataType::Unsigned { .. } | DataType::Bool | DataType::Year
    );
    if integer {
        return true;
    }
    if method.is_key() {
        return matches!(
            &column.data_type,
            DataType::Decimal { .. }
                | DataType::Float32
                | DataType::Float64
                | DataType::Date
                | DataType::DateOnly
                | DataType::Timestamp { .. }
                | DataType::Varchar { .. }
                | DataType::Collated { .. }
        );
    }
    if method.is_columns() {
        return matches!(
            &column.data_type,
            DataType::Date | DataType::DateOnly | DataType::Timestamp { .. }
        ) || matches!(
            &column.data_type,
            DataType::Varchar { .. } | DataType::Collated { .. }
        );
    }
    false
}

/// Resolve key column names to slots and validate the shape the method can
/// evaluate. An empty KEY() list is special: it means the declared primary key
/// in the lowering input, never the hidden rowid fallback the engine adds for
/// tables without one.
fn resolve_partition_key(
    columns: &[ColumnDef],
    method: PartitionMethod,
    key: &[PartitionKeyInput],
    primary_key: Option<&[usize]>,
    dialect: Dialect,
) -> Result<Vec<ResolvedPartitionKeyPart>, DbError> {
    let mut primary_inputs = Vec::new();
    if key.is_empty() {
        if !method.is_key() {
            return Err(DbError::Syntax(format!(
                "{} partitioning requires at least one key column",
                method.name()
            )));
        }
        let Some(primary) = primary_key.filter(|primary| !primary.is_empty()) else {
            return Err(DbError::Unsupported(
                "KEY partitioning without columns requires a declared primary key".into(),
            ));
        };
        primary_inputs = primary
            .iter()
            .map(|slot| {
                columns
                    .get(*slot)
                    .filter(|column| !column.hidden)
                    .map(|column| PartitionKeyInput {
                        column: column.name.clone(),
                        function: None,
                    })
                    .ok_or_else(|| {
                        DbError::Internal(
                            "declared primary key column is outside the table columns".into(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, DbError>>()?;
    }
    let key = if key.is_empty() { &primary_inputs } else { key };

    // MySQL's plain RANGE/LIST/HASH methods evaluate one expression, while
    // its COLUMNS and KEY families are explicit column tuples. Oracle uses
    // the same RANGE/LIST/HASH method names for ordered column tuples
    // instead; the creation dialect therefore owns this validation
    // distinction. The stored key and physical comparison shape are identical
    // either way.
    let oracle_column_tuple = matches!(dialect, Dialect::Oracle)
        && matches!(
            method,
            PartitionMethod::Range | PartitionMethod::List | PartitionMethod::Hash
        );
    let expression_method = !method.is_columns() && !method.is_key() && !oracle_column_tuple;
    if expression_method && key.len() != 1 {
        return Err(DbError::Partition(format!(
            "{} partitioning supports exactly one key expression",
            method.name()
        )));
    }
    if !expression_method && key.is_empty() {
        return Err(DbError::Partition(format!(
            "{} partitioning requires at least one key column",
            method.name()
        )));
    }

    let mut seen = HashSet::new();
    let mut resolved = Vec::with_capacity(key.len());
    for input in key {
        let slot = columns
            .iter()
            .position(|column| !column.hidden && column.name == input.column)
            .ok_or_else(|| DbError::ColumnNotFound(format!("partition column {}", input.column)))?;
        if !seen.insert(slot) {
            return Err(DbError::Partition(format!(
                "duplicate partitioning column {}",
                input.column
            )));
        }
        let column = &columns[slot];
        let function = input.function.unwrap_or(PartitionKeyFunction::None);
        if function.is_temporal() {
            if dialect == Dialect::Oracle || !expression_method {
                return Err(DbError::Unsupported(format!(
                    "partition key functions are not supported for {}",
                    method.name()
                )));
            }
            if !column.data_type.is_temporal() {
                return Err(DbError::TypeMismatch(format!(
                    "partition function on column {} requires a DATE/TIMESTAMP column",
                    column.name
                )));
            }
        }
        if !partition_column_supported(column, false)
            || (dialect == Dialect::MySql
                && !mysql_partition_column_supported(column, method, function))
        {
            return Err(DbError::TypeMismatch(format!(
                "column {} cannot be a partitioning key",
                column.name
            )));
        }
        resolved.push(ResolvedPartitionKeyPart {
            component: PartitionKeyComponent {
                column_idx: slot,
                function,
            },
            column: column.clone(),
        });
    }
    Ok(resolved)
}

/// The type a partition literal is coerced to. Direct columns use their own
/// assignment domain; temporal extraction functions produce integers, so
/// their bounds do as well.
fn partition_literal_column(part: &ResolvedPartitionKeyPart) -> Result<ColumnDef, DbError> {
    if part.component.function.is_temporal() {
        ColumnDef::visible("partition key function", DataType::Int64, true)
    } else {
        Ok(part.column.clone())
    }
}

fn coerce_partition_literal(
    value: Value,
    part: &ResolvedPartitionKeyPart,
    mysql: Option<&trixdb_ir::mysql::Env>,
) -> Result<Value, DbError> {
    let target = partition_literal_column(part)?;
    coerce_column(value, &target, mysql)
}

/// Oracle stops evaluating a multicolumn RANGE bound at its first MAXVALUE:
/// `(MAXVALUE, 0)` and `(MAXVALUE, MAXVALUE)` are the same effective upper
/// bound. Truncate validation input the same way so a later finite or
/// MAXVALUE suffix cannot make an already unbounded tuple appear higher.
fn oracle_effective_range_bound(bound: &[PartitionBoundValue]) -> &[PartitionBoundValue] {
    let end = bound
        .iter()
        .position(|value| matches!(value, PartitionBoundValue::MaxValue))
        .map_or(bound.len(), |index| index + 1);
    &bound[..end]
}

fn compare_range_bound_tuples(
    left: &[PartitionBoundValue],
    right: &[PartitionBoundValue],
) -> Result<std::cmp::Ordering, DbError> {
    for (left, right) in left.iter().zip(right) {
        let ordering = match (left, right) {
            (PartitionBoundValue::MaxValue, PartitionBoundValue::MaxValue) => {
                std::cmp::Ordering::Equal
            }
            (PartitionBoundValue::MaxValue, PartitionBoundValue::Value(_)) => {
                std::cmp::Ordering::Greater
            }
            (PartitionBoundValue::Value(_), PartitionBoundValue::MaxValue) => {
                std::cmp::Ordering::Less
            }
            (PartitionBoundValue::Value(left), PartitionBoundValue::Value(right)) => {
                left.cmp_sql(right).ok_or_else(|| {
                    DbError::TypeMismatch("partition bounds are not comparable".into())
                })?
            }
        };
        if ordering != std::cmp::Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

fn plan_range_partitions(
    partitions: &[trixdb_compiler_port::schema::RangePartition],
    key: &[ResolvedPartitionKeyPart],
    mysql: Option<&trixdb_ir::mysql::Env>,
    dialect: Dialect,
) -> Result<Vec<PartitionPlan>, DbError> {
    if partitions.is_empty() {
        return Err(DbError::Syntax("partition list cannot be empty".into()));
    }
    let mut names = HashSet::new();
    let mut plans = Vec::with_capacity(partitions.len());
    let mut previous: Option<Vec<PartitionBoundValue>> = None;
    for (ordinal, partition) in partitions.iter().enumerate() {
        if !names.insert(partition.name.as_str()) {
            return Err(DbError::Partition(format!(
                "duplicate partition name {}",
                partition.name
            )));
        }
        if partition.upper.len() != key.len() {
            return Err(DbError::Partition(format!(
                "range partition {} has {} bound values for {} key columns",
                partition.name,
                partition.upper.len(),
                key.len()
            )));
        }
        // Oracle multi-component bounds are lexicographic:
        // `(1, MAXVALUE) < (2, 0)`, so a MAXVALUE in a later component is
        // valid before another partition. Other fixed-range forms keep the
        // stricter terminal-marker rule. Once Oracle sees MAXVALUE, however,
        // the rest of that bound is irrelevant; the comparison below uses the
        // same effective prefix, making a first-component MAXVALUE terminal.
        let maxvalue_requires_final = key.len() == 1 || dialect != Dialect::Oracle;
        if maxvalue_requires_final
            && ordinal + 1 != partitions.len()
            && partition
                .upper
                .iter()
                .any(|bound| matches!(bound, PartitionRangeBound::MaxValue))
        {
            return Err(DbError::Partition(
                "MAXVALUE is allowed only in the final range partition".into(),
            ));
        }
        let mut upper = Vec::with_capacity(partition.upper.len());
        for (bound, part) in partition.upper.iter().zip(key) {
            let bound = match bound {
                PartitionRangeBound::MaxValue => PartitionBoundValue::MaxValue,
                PartitionRangeBound::Value(value) => {
                    if value.is_null() {
                        return Err(DbError::Partition("partition bound cannot be NULL".into()));
                    }
                    let value = coerce_partition_literal(value.clone(), part, mysql)?;
                    if value.is_null() {
                        return Err(DbError::Partition("partition bound cannot be NULL".into()));
                    }
                    PartitionBoundValue::Value(value)
                }
            };
            upper.push(bound);
        }
        let mut comparison_upper = upper.clone();
        for (bound, part) in comparison_upper.iter_mut().zip(key) {
            if let PartitionBoundValue::Value(value) = bound {
                *value = comparison_partition_tuple(
                    std::slice::from_ref(value),
                    std::slice::from_ref(part),
                )?
                .remove(0);
            }
        }
        if let Some(previous) = &previous {
            let ordering = if dialect == Dialect::Oracle {
                compare_range_bound_tuples(
                    oracle_effective_range_bound(&comparison_upper),
                    oracle_effective_range_bound(previous),
                )?
            } else {
                compare_range_bound_tuples(&comparison_upper, previous)?
            };
            if ordering != std::cmp::Ordering::Greater {
                return Err(DbError::Partition(
                    "partition bound must be higher than that of the last partition".into(),
                ));
            }
        }
        previous = Some(comparison_upper);
        plans.push(PartitionPlan {
            name: Some(partition.name.clone()),
            ordinal: u32::try_from(ordinal)
                .map_err(|_| DbError::Internal("partition ordinal overflow".into()))?,
            bounds: PartitionBounds::RangeUpper(upper),
        });
    }
    Ok(plans)
}

/// SQL equality for one list tuple. NULL equals NULL for partition membership;
/// numeric representations that compare equal are duplicates even when their
/// stored `Value` variants differ.
fn partition_tuple_equal(left: &[Value], right: &[Value]) -> Result<bool, DbError> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left.iter().zip(right) {
        if left.is_null() || right.is_null() {
            if left.is_null() != right.is_null() {
                return Ok(false);
            }
            continue;
        }
        match left.cmp_sql(right) {
            Some(std::cmp::Ordering::Equal) => {}
            Some(_) => return Ok(false),
            None => {
                return Err(DbError::TypeMismatch(
                    "list partition values are not comparable".into(),
                ));
            }
        }
    }
    Ok(true)
}

fn plan_list_partitions(
    partitions: &[trixdb_compiler_port::schema::ListPartition],
    key: &[ResolvedPartitionKeyPart],
    mysql: Option<&trixdb_ir::mysql::Env>,
) -> Result<Vec<PartitionPlan>, DbError> {
    if partitions.is_empty() {
        return Err(DbError::Syntax("partition list cannot be empty".into()));
    }
    if partitions
        .iter()
        .filter(|partition| partition.default)
        .count()
        > 1
    {
        return Err(DbError::Partition(
            "only one DEFAULT partition can be specified".into(),
        ));
    }
    let mut names = HashSet::new();
    let mut all_values: Vec<Vec<Value>> = Vec::new();
    let mut plans = Vec::with_capacity(partitions.len());
    let mut saw_default = false;
    for (ordinal, partition) in partitions.iter().enumerate() {
        if !names.insert(partition.name.as_str()) {
            return Err(DbError::Partition(format!(
                "duplicate partition name {}",
                partition.name
            )));
        }
        if saw_default || (partition.default && ordinal + 1 != partitions.len()) {
            return Err(DbError::Partition(
                "DEFAULT partition must be last partition specified".into(),
            ));
        }
        if partition.default && !partition.values.is_empty() {
            return Err(DbError::Partition(
                "DEFAULT partition cannot list explicit values".into(),
            ));
        }
        if !partition.default && partition.values.is_empty() {
            return Err(DbError::Syntax(
                "partition list values cannot be empty".into(),
            ));
        }
        let mut values = Vec::with_capacity(partition.values.len());
        for tuple in &partition.values {
            if tuple.len() != key.len() {
                return Err(DbError::Partition(format!(
                    "list partition {} has a tuple of {} values for {} key columns",
                    partition.name,
                    tuple.len(),
                    key.len()
                )));
            }
            let tuple = tuple
                .iter()
                .zip(key)
                .map(|(value, part)| coerce_partition_literal(value.clone(), part, mysql))
                .collect::<Result<Vec<_>, DbError>>()?;
            let comparison_tuple = comparison_partition_tuple(&tuple, key)?;
            for known in values.iter().chain(all_values.iter()) {
                if partition_tuple_equal(
                    &comparison_tuple,
                    &comparison_partition_tuple(known, key)?,
                )? {
                    return Err(DbError::Partition(format!(
                        "list value {} specified twice in partition {}",
                        display_partition_value(&tuple[0]),
                        partition.name
                    )));
                }
            }
            values.push(tuple);
        }
        all_values.extend(values.iter().cloned());
        if partition.default {
            saw_default = true;
        }
        plans.push(PartitionPlan {
            name: Some(partition.name.clone()),
            ordinal: u32::try_from(ordinal)
                .map_err(|_| DbError::Internal("partition ordinal overflow".into()))?,
            bounds: PartitionBounds::List {
                values,
                default: partition.default,
            },
        });
    }
    Ok(plans)
}

fn display_partition_value(value: &Value) -> String {
    match value {
        Value::Varchar(text) => format!("'{text}'"),
        Value::Int64(v) => v.to_string(),
        Value::Decimal(v) => v.normalize().to_string(),
        other => format!("{other:?}"),
    }
}

fn plan_hash_partitions(
    hash: &trixdb_compiler_port::schema::HashPartitioning,
) -> Result<(u32, Vec<PartitionPlan>), DbError> {
    let invalid_count =
        || DbError::Partition("invalid number of partitions specified in PARTITIONS clause".into());
    let named_count = hash
        .partition_names
        .as_ref()
        .map(|names| u32::try_from(names.len()).map_err(|_| invalid_count()))
        .transpose()?;
    let count = match (hash.partition_count, named_count) {
        (Some(count), Some(named)) if count != named => {
            return Err(DbError::Partition(
                "PARTITIONS count does not match the number of partition definitions".into(),
            ));
        }
        (Some(count), _) => count,
        (None, Some(named)) => named,
        (None, None) => {
            return Err(DbError::Syntax(
                "hash partitioning requires a partition count or partition names".into(),
            ));
        }
    };
    if count == 0 {
        return Err(invalid_count());
    }
    if let Some(names) = &hash.partition_names {
        let mut seen = HashSet::new();
        for name in names {
            if !seen.insert(name.as_str()) {
                return Err(DbError::Partition(format!(
                    "duplicate partition name {name}"
                )));
            }
        }
    }
    let plans = (0..count)
        .map(|index| PartitionPlan {
            name: hash
                .partition_names
                .as_ref()
                .map(|names| names[index as usize].clone()),
            ordinal: index,
            bounds: PartitionBounds::Hash { index },
        })
        .collect();
    Ok((count, plans))
}

fn plan_fixed_definitions(
    method: PartitionMethod,
    key: &[ResolvedPartitionKeyPart],
    partitions: &FixedPartitionDefinitions,
    mysql: Option<&trixdb_ir::mysql::Env>,
    dialect: Dialect,
) -> Result<(u32, Vec<PartitionPlan>), DbError> {
    match (method, partitions) {
        (
            PartitionMethod::Range | PartitionMethod::RangeColumns,
            FixedPartitionDefinitions::Range(partitions),
        ) => Ok((0, plan_range_partitions(partitions, key, mysql, dialect)?)),
        (
            PartitionMethod::List | PartitionMethod::ListColumns,
            FixedPartitionDefinitions::List(partitions),
        ) => Ok((0, plan_list_partitions(partitions, key, mysql)?)),
        (
            PartitionMethod::Hash
            | PartitionMethod::LinearHash
            | PartitionMethod::Key
            | PartitionMethod::LinearKey,
            FixedPartitionDefinitions::Hash(hash),
        ) => plan_hash_partitions(hash),
        _ => Err(DbError::Partition(
            "partition definitions do not match the partitioning method".into(),
        )),
    }
}

/// Resolve and validate a compile-time partitioning clause, returning the
/// persisted scheme and the physical partitions to allocate. No partition id
/// is allocated here: storage creation stays in the table's catalog commit.
fn plan_partitions(
    columns: &mut [ColumnDef],
    clause: &Partitioning,
    primary_key: Option<&[usize]>,
    dialect: Dialect,
    mysql: Option<&trixdb_ir::mysql::Env>,
) -> Result<(PartitionSpec, Vec<PartitionPlan>), DbError> {
    match clause {
        Partitioning::Interval {
            column,
            interval_unit,
            interval_count,
            retention,
            initial,
        } => {
            if *interval_count == 0 {
                return Err(DbError::Partition(
                    "interval count must be greater than zero".into(),
                ));
            }
            let slot = columns
                .iter()
                .position(|known| known.name == *column)
                .ok_or_else(|| DbError::ColumnNotFound(format!("partition column {column}")))?;
            if dialect == Dialect::MySql
                && matches!(columns[slot].data_type, DataType::Date | DataType::DateOnly)
                && *interval_unit == trixdb_core::IntervalUnit::Hour
            {
                return Err(DbError::Partition(
                    "DATE partition keys cannot use an HOUR interval".into(),
                ));
            }
            if columns[slot].data_type == DataType::Uuid && !initial.is_empty() {
                return Err(DbError::Unsupported(
                    "explicit initial partitions are not supported for UUIDv7 intervals".into(),
                ));
            }
            if columns[slot].data_type != DataType::Uuid
                && !partition_column_supported(&columns[slot], true)
            {
                return Err(DbError::TypeMismatch(
                    "interval partition column must have DATE, DATETIME, TIMESTAMP, or UUID type"
                        .into(),
                ));
            }
            columns[slot].nullable = false;

            let mut names = HashSet::new();
            let mut plans = Vec::with_capacity(initial.len());
            let mut previous = i64::MIN;
            let mut low_bound = i64::MIN;
            for initial_partition in initial {
                if !names.insert(initial_partition.name.as_str()) {
                    return Err(DbError::Partition(format!(
                        "duplicate partition name {}",
                        initial_partition.name
                    )));
                }
                if initial_partition.high_bound <= previous {
                    return Err(DbError::Partition(
                        "initial partition bounds must be strictly increasing".into(),
                    ));
                }
                plans.push(PartitionPlan {
                    name: Some(initial_partition.name.clone()),
                    // Timestamp partitions order by their bounds, not a fixed
                    // declaration ordinal; zero is also the legacy catalog form.
                    ordinal: 0,
                    bounds: PartitionBounds::Timestamp {
                        low_bound,
                        high_bound: initial_partition.high_bound,
                    },
                });
                low_bound = initial_partition.high_bound;
                previous = initial_partition.high_bound;
            }
            if previous == i64::MAX {
                return Err(DbError::Partition(
                    "interval transition bound cannot be MAXVALUE".into(),
                ));
            }
            Ok((
                PartitionSpec::Interval {
                    column_idx: slot,
                    interval_unit: *interval_unit,
                    interval_count: *interval_count,
                    retention: *retention,
                    transition_bound: initial.last().map(|partition| partition.high_bound),
                },
                plans,
            ))
        }
        Partitioning::Fixed {
            method,
            key,
            partitions,
        } => {
            let key_parts = resolve_partition_key(columns, *method, key, primary_key, dialect)?;
            let (partition_count, plans) =
                plan_fixed_definitions(*method, &key_parts, partitions, mysql, dialect)?;
            let hashing = partition_hashing(*method, &key_parts, dialect);
            Ok((
                PartitionSpec::Fixed {
                    hashing,
                    method: *method,
                    key: key_parts.into_iter().map(|part| part.component).collect(),
                    partition_count,
                    null_order: match dialect {
                        Dialect::Oracle => PartitionNullOrder::High,
                        Dialect::MySql => PartitionNullOrder::Low,
                    },
                },
                plans,
            ))
        }
    }
}

/// MySQL's partitioning unique-key rule belongs to tables created by MySQL.
/// It is deliberately not applied to Oracle-created tables shared in the same
/// database, whose unique keys may be narrower than the partitioning key.
pub(super) fn validate_mysql_partition_key_columns(
    table: &TableDef,
    slots: &[usize],
    label: &str,
) -> Result<(), DbError> {
    if table.creation.dialect != Dialect::MySql {
        return Ok(());
    }
    let Some(spec) = &table.partition else {
        return Ok(());
    };
    let required = spec.key_columns();
    let present: HashSet<usize> = slots.iter().copied().collect();
    if let Some(missing) = required.iter().find(|slot| !present.contains(*slot)) {
        return Err(DbError::Partition(format!(
            "unique key {label} does not include partitioning column {}",
            table.columns[*missing].name
        )));
    }
    Ok(())
}

fn validate_mysql_partition_key_coverage(table: &TableDef) -> Result<(), DbError> {
    // `primary_key` may denote the hidden-rowid fallback rather than a user
    // unique key. Validate only visible user-declared slots; the fallback is
    // not a constraint users can shape to satisfy MySQL's rule.
    let declared_primary: Vec<usize> = table
        .primary_key
        .iter()
        .copied()
        .filter(|slot| !table.columns[*slot].hidden)
        .collect();
    if !declared_primary.is_empty() {
        validate_mysql_partition_key_columns(table, &declared_primary, "primary key")?;
    }
    for index in table.indexes.iter().filter(|index| index.unique) {
        let slots: Vec<usize> = index
            .columns
            .iter()
            .map(|column| column.column_idx)
            .collect();
        validate_mysql_partition_key_columns(table, &slots, &index.name)?;
    }
    Ok(())
}

/// Allocate physical partitions and persist their catalog rows in the table's
/// own transaction, exactly as explicit interval anchors already did. A named
/// fixed partition keeps its declared name; absent hash names are generated
/// only after the id exists so Oracle's `SYS_P<id>` spelling is stable.
fn create_partitions(
    txn: &mut Transaction,
    storage: &Storage,
    table: u32,
    plans: Vec<PartitionPlan>,
    dialect: Dialect,
) -> Result<Vec<PartitionMeta>, DbError> {
    plans
        .into_iter()
        .map(|plan| create_partition(txn, storage, table, plan, dialect))
        .collect()
}

fn create_partition(
    txn: &mut Transaction,
    storage: &Storage,
    table: u32,
    plan: PartitionPlan,
    dialect: Dialect,
) -> Result<PartitionMeta, DbError> {
    let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
    storage.ensure_partition(id)?;
    let name = plan.name.unwrap_or_else(|| match dialect {
        Dialect::Oracle => format!("SYS_P{id}"),
        Dialect::MySql => format!("p{}", plan.ordinal),
    });
    let partition = PartitionMeta {
        id,
        name,
        ordinal: plan.ordinal,
        bounds: plan.bounds,
    };
    persist_partition(txn, table, &partition)?;
    write_partition_bucket_guard(txn, table, &partition);
    Ok(partition)
}

fn new_partition(
    txn: &mut Transaction,
    storage: &Storage,
    table: u32,
    name: String,
    low_bound: i64,
    high_bound: i64,
) -> Result<PartitionMeta, DbError> {
    create_partition(
        txn,
        storage,
        table,
        PartitionPlan {
            name: Some(name),
            ordinal: 0,
            bounds: PartitionBounds::Timestamp {
                low_bound,
                high_bound,
            },
        },
        // The name is always explicit here; the dialect is only consulted for
        // generated hash names.
        Dialect::Oracle,
    )
}

/// Store the rows a `CREATE TABLE ... AS` query returned.
fn load_rows(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    table: &TableDef,
    mut partitions: Vec<PartitionMeta>,
    leading: usize,
    rows: Vec<Row>,
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let count =
        u64::try_from(rows.len()).map_err(|_| DbError::Internal("row count overflow".into()))?;
    let first_rowid = if table.columns.iter().any(|column| column.hidden) {
        Some(allocate_table_rowids(env.storage, table.id, count)?)
    } else {
        None
    };
    // The columns the query does not supply hold their default.
    let clock = env.clock();
    let defaults = table.columns[..leading]
        .iter()
        .map(|column| match &column.default_sql {
            None => Ok(Value::Null),
            Some(sql) => env
                .compiler
                .bind_definition(DefinitionExpr {
                    table,
                    sql,
                    creation: column.default_creation.as_ref().unwrap_or(&table.creation),
                    role: DefinitionRole::Default {
                        caller: env.config,
                        clock,
                        identity: false,
                    },
                })
                .map_err(|fault| fault.condition)?
                .eval(&Row::new(Vec::new())),
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let mut constraints = crate::constraints::Statement::new(
        env.catalog,
        table,
        env.rights.output.as_ref(),
        env.compiler,
    )?;
    let mysql = env.mysql();
    let mut scratch = crate::rowstore::WriteScratch::default();
    for (index, source) in rows.into_iter().enumerate() {
        if index % 256 == 0 {
            env.cancel.check()?;
        }
        let mut cells = defaults.iter().cloned().chain(source.values);
        let row = table
            .columns
            .iter()
            .map(|column| {
                if column.hidden {
                    return first_rowid
                        .and_then(|first| first.checked_add(index as i64))
                        .map(Value::Int64)
                        .ok_or_else(|| DbError::Internal("row id overflow".into()));
                }
                let value = coerce_column(
                    cells.next().unwrap_or(Value::Null),
                    column,
                    mysql.as_deref(),
                )?;
                if !column.nullable && value.is_null() {
                    return Err(DbError::NotNullViolation(
                        format!("{}.{}", table.qualified_name(), column.name).into(),
                    ));
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        let partition = match &table.partition {
            Some(spec) => partition_of(txn, env.storage, table.id, spec, &mut partitions, &row)?,
            None => 0,
        };
        constraints.row_written(&row)?;
        publish_visible_row(txn, env.catalog, table, partition, &row, &mut scratch)?;
    }
    constraints.verify_written(txn)
}

fn partition_of(
    txn: &mut Transaction,
    storage: &Storage,
    table: u32,
    spec: &PartitionSpec,
    partitions: &mut Vec<PartitionMeta>,
    row: &[Value],
) -> Result<u64, DbError> {
    if let Some(column_idx) = spec.interval_column()
        && !matches!(row.get(column_idx), Some(Value::Timestamp(_)))
    {
        return Err(DbError::Partition(
            "partition column requires non-null TIMESTAMP".into(),
        ));
    }
    match trixdb_rowstore::partition_runtime::locate_partition(spec, partitions, row)? {
        trixdb_rowstore::partition_runtime::PartitionRoute::Existing(partition) => Ok(partition.id),
        trixdb_rowstore::partition_runtime::PartitionRoute::IntervalBucket { low, high, name } => {
            let partition = new_partition(txn, storage, table, name, low, high)?;
            let id = partition.id;
            partitions.push(partition);
            Ok(id)
        }
        trixdb_rowstore::partition_runtime::PartitionRoute::Missing => {
            let key = spec
                .key_values(row)?
                .first()
                .cloned()
                .unwrap_or(Value::Null);
            Err(DbError::Partition(format!(
                "Table has no partition for value {key:?}"
            )))
        }
    }
}

/// An empty table with the source table's columns, indexes, checks, generated
/// columns and identity defaults (`CREATE TABLE new LIKE old`).
fn create_like(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateTable,
    source: &ObjectTarget,
) -> Result<(TableDef, TableExtras), DbError> {
    let catalog = env.catalog;
    let source_table = catalog
        .table(&source.schema, &source.name)
        .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", source.schema, source.name)))?;
    if source_table.partition.is_some() {
        return Err(DbError::Unsupported(
            "CREATE TABLE LIKE of a partitioned table is not supported".into(),
        ));
    }
    let schema = &create.name.schema;
    let mut table = source_table.as_ref().clone();
    table.id = allocate_table_id(env.storage)?;
    table.schema.clone_from(schema);
    table.name.clone_from(&create.name.name);
    table.spelling.clone_from(&create.name.spelling);
    table.creation = env.creation();
    table.definition_version = 0;
    table.dependencies.clear();
    // MySQL copies indexes and checks, not foreign keys.
    table.foreign_keys.clear();

    let mut extras = catalog
        .table_extras(source_table.id)
        .cloned()
        .unwrap_or_default();
    extras.temporary = create.temporary.or_else(|| {
        create
            .session_temporary
            .then_some(TempTableScope::PreserveRows)
    });
    extras.materialized_query = None;
    for (column, column_extras) in &mut extras.columns {
        let Some(identity) = column_extras.identity.as_mut() else {
            continue;
        };
        if create.session_temporary {
            return Err(DbError::Unsupported(
                "AUTO_INCREMENT is not supported on temporary tables".into(),
            ));
        }
        let mut sequence = catalog
            .sequence(&identity.sequence_schema, &identity.sequence_name)
            .ok_or_else(|| {
                DbError::Internal(format!(
                    "identity sequence {} is missing for {}",
                    identity.sequence_name, source.name
                ))
            })?
            .as_ref()
            .clone();
        let slot = table
            .columns
            .iter()
            .position(|known| known.name == *column)
            .ok_or_else(|| DbError::Internal("identity column is missing".into()))?;
        sequence.id = u32::try_from(allocate_counter_range(env.storage, "SEQUENCE_ID", 1, 1)?)
            .map_err(|_| DbError::Internal("sequence id overflow".into()))?;
        sequence.schema.clone_from(schema);
        sequence.name = format!("ISEQ$$_{}_{slot}", table.id);
        sequence.definition_version = 0;
        persist_sequence(txn, &sequence)?;
        table.columns[slot].default_sql =
            Some(format!("\"{schema}\".\"{}\".NEXTVAL", sequence.name));
        identity.sequence_schema.clone_from(schema);
        identity.sequence_name = sequence.name;
    }

    if !create.session_temporary {
        ensure_namespace_in_txn(txn, &table.schema)?;
        persist_table(txn, &table)?;
        persist_table_extras(txn, &table.schema, table.id, &extras)?;
    }
    Ok((table, extras))
}

/// Whether `table` already has a constraint called `name`.
pub(super) fn has_constraint(table: &TableDef, name: &str) -> bool {
    table
        .indexes
        .iter()
        .any(|index| index.constraint.is_some() && index.name == name)
        || table.checks.iter().any(|check| check.name == name)
        || table.foreign_keys.iter().any(|key| key.name == name)
}

/// The name of a new constraint. Constraint and index names share one
/// namespace per schema, except that a constraint may take the name of the
/// standalone index of its own table that supports it.
pub(super) fn constraint_name(
    catalog: &CatalogState,
    table: &TableDef,
    name: &Option<Label>,
    generated: impl FnOnce() -> String,
) -> Result<String, DbError> {
    let name = name.as_ref().map(|label| &label.key);
    let Some(name) = name else {
        return Ok(generated());
    };
    let taken = has_constraint(table, name)
        || catalog
            .tables()
            .filter(|other| other.schema == table.schema && other.id != table.id)
            .any(|other| {
                has_constraint(other, name) || other.indexes.iter().any(|i| i.name == *name)
            });
    if taken {
        return Err(DbError::ConstraintNameInUse(name.clone()));
    }
    Ok(name.clone())
}

pub(super) fn define_check(
    env: &SchemaEnv<'_>,
    table: &TableDef,
    name: &Option<Label>,
    column: Option<&str>,
    sql: &str,
    state: ConstraintState,
) -> Result<CheckDef, DbError> {
    let spelling = name
        .as_ref()
        .map(|label| label.spelling.clone())
        .unwrap_or_default();
    let name = constraint_name(env.catalog, table, name, || {
        format!("SYS_C{}_C{}", table.id, table.checks.len())
    })?;
    let creation = env.creation();
    let bound = env.bind_row(table, sql, &creation)?;
    if let Some(column) = column {
        // A column-level constraint reads its own column only.
        let mut read = Vec::new();
        collect_expr_columns(&bound, &mut read);
        if read.iter().any(|slot| table.columns[*slot].name != column) {
            return Err(DbError::Rule(Rule::CheckOtherColumn));
        }
    }
    Ok(CheckDef {
        name,
        spelling,
        expr_sql: sql.to_string(),
        creation: Some(creation),
        state,
    })
}

/// Types a referencing column may pair with a referenced one, and a stored
/// column may change to without losing its values.
pub(super) fn type_family(data_type: &DataType) -> u8 {
    match data_type {
        DataType::Decimal { .. }
        | DataType::BinaryDecimal { .. }
        | DataType::Int64
        | DataType::Unsigned { .. } => 0,
        DataType::Float64 | DataType::Float32 => 1,
        DataType::Varchar { .. }
        | DataType::Text(_)
        | DataType::RowId { .. }
        | DataType::Collated { .. }
        | DataType::Enum { .. }
        | DataType::Set { .. } => 2,
        DataType::Year => 11,
        DataType::Bit { .. } => 12,
        DataType::Geometry { .. } => 13,
        DataType::Timestamp { .. }
        | DataType::TimestampTz { .. }
        | DataType::TimestampLtz { .. }
        | DataType::Date
        | DataType::DateOnly => 3,
        DataType::Bytes | DataType::Blob | DataType::Raw { .. } | DataType::LongRaw => 4,
        DataType::Bool => 5,
        DataType::Time { .. } => 6,
        DataType::IntervalYm { .. } => 7,
        DataType::IntervalDs { .. } => 8,
        DataType::Json => 9,
        DataType::Uuid => 10,
    }
}

/// MySQL keeps an index behind every foreign key: when none starts with the
/// child columns, the server creates one named after the constraint. It is a
/// real index in the catalog, so every scan and dictionary row sees it.
pub(super) fn backing_foreign_key_index(
    table: &mut TableDef,
    dialect: Dialect,
    key: &ForeignKeyDef,
    nulls: UniqueNulls,
) {
    if dialect != Dialect::MySql
        || table
            .indexes
            .iter()
            .any(|index| index.starts_with(&key.columns))
    {
        return;
    }
    let auto_constraint = format!(
        "{}_ibfk_{}",
        table.display_spelling(),
        table.foreign_keys.len() + 1
    );
    let (name, spelling) = if key.spelling.eq_ignore_ascii_case(&auto_constraint) {
        let first = &table.columns[key.columns[0]];
        (first.name.clone(), first.display_spelling().to_string())
    } else {
        (key.name.clone(), key.spelling.clone())
    };
    let id = table
        .indexes
        .iter()
        .map(|index| index.id)
        .max()
        .unwrap_or(0)
        + 1;
    table.indexes.push(IndexDef {
        id,
        name,
        columns: key_columns(&key.columns),
        unique: false,
        kind: IndexKind::Secondary,
        nulls,
        spelling,
        constraint: None,
        state: key.state,
        attributes: Default::default(),
        key_index: None,
    });
}

pub(super) fn define_foreign_key(
    catalog: &CatalogState,
    dialect: Dialect,
    table: &TableDef,
    constraint: &TableConstraint,
) -> Result<ForeignKeyDef, DbError> {
    let TableConstraint::ForeignKey {
        name,
        index: _,
        columns,
        parent: target,
        parent_columns,
        on_delete,
        on_update,
        state,
    } = constraint
    else {
        return Err(DbError::Internal("expected a foreign key".into()));
    };
    let auto = name.is_none().then(|| {
        if dialect == Dialect::MySql {
            format!(
                "{}_ibfk_{}",
                table.display_spelling(),
                table.foreign_keys.len() + 1
            )
        } else {
            format!("SYS_C{}_F{}", table.id, table.foreign_keys.len())
        }
    });
    let spelling = name
        .as_ref()
        .map(|label| label.spelling.clone())
        .or_else(|| auto.clone())
        .unwrap_or_default();
    let name = match name {
        Some(_label) => constraint_name(catalog, table, name, String::new)?,
        None => {
            let spelling = auto.clone().unwrap_or_default();
            let key = spelling.to_ascii_uppercase();
            if has_constraint(table, &key) {
                return Err(DbError::ConstraintNameInUse(key));
            }
            key
        }
    };
    let columns = columns
        .iter()
        .map(|column| super::visible_column(table, column))
        .collect::<Result<Vec<_>, _>>()?;
    let existing;
    let parent = if target.schema == table.schema && target.name == table.name {
        table
    } else {
        existing = catalog
            .table(&target.schema, &target.name)
            .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", target.schema, target.name)))?;
        existing.as_ref()
    };
    if parent.partition.is_some() {
        return Err(DbError::Unsupported(
            "foreign keys that reference partitioned tables are not supported".into(),
        ));
    }
    let referenced = if parent_columns.is_empty() {
        if parent.primary_key.is_empty()
            || parent
                .primary_key
                .iter()
                .any(|slot| parent.columns[*slot].hidden)
        {
            return Err(DbError::Rule(Rule::ForeignKeyParentWithoutKey));
        }
        parent.primary_key.clone()
    } else {
        parent_columns
            .iter()
            .map(|column| {
                parent
                    .column_index(column)
                    .ok_or_else(|| DbError::ColumnNotFound(column.clone()))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    if referenced.len() != columns.len() {
        return Err(DbError::Rule(Rule::ForeignKeyColumnCount));
    }
    // Both column lists are stored in the order of the referenced key.
    let key: Vec<usize> = std::iter::once(parent.primary_key.clone())
        .chain(
            parent
                .physical_indexes()
                .filter(|index| {
                    index.unique
                        && index.state.enabled
                        && (index.constraint.is_some() || dialect == Dialect::MySql)
                        && index
                            .columns
                            .iter()
                            .all(|column| !parent.columns[column.column_idx].hidden)
                })
                .map(|index| {
                    index
                        .columns
                        .iter()
                        .map(|column| column.column_idx)
                        .collect()
                }),
        )
        .find(|slots: &Vec<usize>| {
            slots.len() == referenced.len() && slots.iter().all(|slot| referenced.contains(slot))
        })
        .ok_or(DbError::Rule(Rule::ForeignKeyNoMatchingKey))?;
    let columns: Vec<usize> = key
        .iter()
        .map(|slot| {
            columns[referenced
                .iter()
                .position(|r| r == slot)
                .expect("matched above")]
        })
        .collect();
    for (child, parent_slot) in columns.iter().zip(&key) {
        if type_family(&table.columns[*child].data_type)
            != type_family(&parent.columns[*parent_slot].data_type)
        {
            return Err(DbError::Rule(Rule::ForeignKeyTypeMismatch));
        }
    }
    Ok(ForeignKeyDef {
        name,
        spelling,
        columns,
        parent_schema: target.schema.clone(),
        parent_table: target.name.clone(),
        parent_columns: key,
        on_delete: *on_delete,
        on_update: *on_update,
        state: *state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_compiler_port::schema::{
        HashPartitioning, InitialPartition, ListPartition, RangePartition,
    };
    use trixdb_core::IntervalUnit;

    fn column(name: &str, data_type: DataType) -> ColumnDef {
        ColumnDef::visible(name, data_type, true).unwrap()
    }

    fn key(column: &str) -> PartitionKeyInput {
        PartitionKeyInput {
            column: column.into(),
            function: None,
        }
    }

    fn hash_definitions(count: u32) -> FixedPartitionDefinitions {
        FixedPartitionDefinitions::Hash(HashPartitioning {
            partition_names: None,
            partition_count: Some(count),
        })
    }

    fn plan(
        columns: &mut [ColumnDef],
        clause: &Partitioning,
        primary_key: Option<&[usize]>,
        dialect: Dialect,
    ) -> Result<(PartitionSpec, Vec<PartitionPlan>), DbError> {
        plan_partitions(columns, clause, primary_key, dialect, None)
    }

    fn assert_plan_error_contains(
        result: Result<(PartitionSpec, Vec<PartitionPlan>), DbError>,
        expected: &str,
    ) {
        let error = result.expect_err("partition planning should fail");
        assert!(
            error.to_string().contains(expected),
            "expected `{expected}` in `{error}`"
        );
    }

    fn persist_roundtrip(
        table: u32,
        plans: Vec<PartitionPlan>,
        dialect: Dialect,
    ) -> Vec<PartitionMeta> {
        let storage = Storage::in_memory().unwrap();
        let mut txn = storage.begin().unwrap();
        let created = create_partitions(&mut txn, &storage, table, plans, dialect).unwrap();
        txn.commit().unwrap();
        let txn = storage.begin().unwrap();
        let stored = trixdb_catalog::scan_partitions(&txn, table).unwrap();
        assert_eq!(stored, created);
        created
    }

    #[test]
    fn fixed_range_planning_coerces_bounds_and_persists_metadata() {
        let mut columns = vec![column(
            "N",
            DataType::Decimal {
                precision: Some(10),
                scale: Some(0),
            },
        )];
        let clause = Partitioning::Fixed {
            method: PartitionMethod::Range,
            key: vec![key("N")],
            partitions: FixedPartitionDefinitions::Range(vec![
                RangePartition {
                    name: "P10".into(),
                    upper: vec![PartitionRangeBound::Value(Value::Decimal(
                        trixdb_core::Number::new(96, 1),
                    ))],
                },
                RangePartition {
                    name: "PMAX".into(),
                    upper: vec![PartitionRangeBound::MaxValue],
                },
            ]),
        };
        let (spec, plans) = plan(&mut columns, &clause, None, Dialect::Oracle).unwrap();
        let PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            null_order,
            hashing,
        } = spec
        else {
            panic!("expected fixed partitioning")
        };
        assert_eq!(method, PartitionMethod::Range);
        assert_eq!(key.len(), 1);
        assert_eq!(key[0].column_idx, 0);
        assert_eq!(partition_count, 0);
        assert_eq!(null_order, PartitionNullOrder::High);
        assert_eq!(hashing, PartitionHashing::Stable);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].ordinal, 0);
        assert_eq!(plans[1].ordinal, 1);
        let PartitionBounds::RangeUpper(first) = &plans[0].bounds else {
            panic!("expected a range upper bound")
        };
        assert!(
            matches!(&first[0], PartitionBoundValue::Value(Value::Int64(10))),
            "range literal did not use the decimal column rounding/coercion path: {first:?}"
        );

        let stored = persist_roundtrip(71, plans, Dialect::Oracle);
        assert_eq!(stored[0].name, "P10");
        assert_eq!(stored[1].name, "PMAX");
        assert!(matches!(
            stored[1].bounds,
            PartitionBounds::RangeUpper(ref bounds)
                if matches!(bounds[0], PartitionBoundValue::MaxValue)
        ));
    }

    #[test]
    fn fixed_list_columns_planning_preserves_tuples_nulls_and_default() {
        let mut columns = vec![
            column("A", DataType::Int64),
            column("B", DataType::Varchar { max_len: Some(20) }),
        ];
        let clause = Partitioning::Fixed {
            method: PartitionMethod::ListColumns,
            key: vec![key("A"), key("B")],
            partitions: FixedPartitionDefinitions::List(vec![
                ListPartition {
                    name: "P1".into(),
                    values: vec![
                        vec![Value::Int64(1), Value::Varchar("x".into())],
                        vec![Value::Int64(2), Value::Null],
                    ],
                    default: false,
                },
                ListPartition {
                    name: "PD".into(),
                    values: Vec::new(),
                    default: true,
                },
            ]),
        };
        let (spec, plans) = plan(&mut columns, &clause, None, Dialect::MySql).unwrap();
        let PartitionSpec::Fixed {
            method,
            key,
            null_order,
            ..
        } = spec
        else {
            panic!("expected fixed partitioning")
        };
        assert_eq!(method, PartitionMethod::ListColumns);
        assert_eq!(
            key.iter().map(|part| part.column_idx).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(null_order, PartitionNullOrder::Low);
        let PartitionBounds::List { values, default } = &plans[0].bounds else {
            panic!("expected list bounds")
        };
        assert!(!default);
        assert_eq!(values[0][1], Value::Varchar("x".into()));
        assert_eq!(values[1][1], Value::Null);
        let PartitionBounds::List { values, default } = &plans[1].bounds else {
            panic!("expected default list bounds")
        };
        assert!(default);
        assert!(values.is_empty());

        let stored = persist_roundtrip(72, plans, Dialect::MySql);
        assert_eq!(stored[0].ordinal, 0);
        assert_eq!(stored[1].ordinal, 1);
    }

    #[test]
    fn hash_partition_creation_generates_names_by_creation_dialect() {
        for (dialect, oracle_generated) in [(Dialect::Oracle, true), (Dialect::MySql, false)] {
            let mut columns = vec![column("ID", DataType::Int64)];
            let clause = Partitioning::Fixed {
                method: PartitionMethod::Hash,
                key: vec![key("ID")],
                partitions: hash_definitions(3),
            };
            let (spec, plans) = plan(&mut columns, &clause, None, dialect).unwrap();
            let PartitionSpec::Fixed {
                partition_count, ..
            } = spec
            else {
                panic!("expected fixed partitioning")
            };
            assert_eq!(partition_count, 3);
            let stored = persist_roundtrip(if oracle_generated { 73 } else { 74 }, plans, dialect);
            assert_eq!(stored.len(), 3);
            for (ordinal, partition) in stored.iter().enumerate() {
                assert_eq!(partition.ordinal, ordinal as u32);
                assert_eq!(partition.hash_index(), Some(ordinal as u32));
                if oracle_generated {
                    assert_eq!(partition.name, format!("SYS_P{}", partition.id));
                } else {
                    assert_eq!(partition.name, format!("p{ordinal}"));
                }
            }
        }
    }

    #[test]
    fn key_without_columns_resolves_declared_primary_key_or_fails_explicitly() {
        let clause = Partitioning::Fixed {
            method: PartitionMethod::Key,
            key: Vec::new(),
            partitions: hash_definitions(2),
        };
        let mut columns = vec![
            column("ID", DataType::Int64),
            column("TENANT", DataType::Int64),
        ];
        let (spec, _) = plan(&mut columns, &clause, Some(&[1, 0]), Dialect::MySql).unwrap();
        let PartitionSpec::Fixed { key, .. } = spec else {
            panic!("expected fixed partitioning")
        };
        assert_eq!(
            key.iter().map(|part| part.column_idx).collect::<Vec<_>>(),
            [1, 0]
        );

        let mut columns = vec![column("ID", DataType::Int64)];
        assert_plan_error_contains(
            plan(&mut columns, &clause, None, Dialect::MySql),
            "requires a declared primary key",
        );
    }

    #[test]
    fn temporal_key_function_bounds_coerce_to_integer() {
        let mut columns = vec![column("TS", DataType::Timestamp { precision: 6 })];
        let clause = Partitioning::Fixed {
            method: PartitionMethod::Range,
            key: vec![PartitionKeyInput {
                column: "TS".into(),
                function: Some(PartitionKeyFunction::Year),
            }],
            partitions: FixedPartitionDefinitions::Range(vec![RangePartition {
                name: "P2024".into(),
                upper: vec![PartitionRangeBound::Value(Value::Decimal(
                    trixdb_core::Number::from(2024),
                ))],
            }]),
        };
        let (spec, plans) = plan(&mut columns, &clause, None, Dialect::MySql).unwrap();
        let PartitionSpec::Fixed { key, .. } = spec else {
            panic!("expected fixed partitioning")
        };
        assert_eq!(key[0].function, PartitionKeyFunction::Year);
        let PartitionBounds::RangeUpper(bound) = &plans[0].bounds else {
            panic!("expected range bounds")
        };
        assert_eq!(
            bound[0],
            PartitionBoundValue::Value(Value::Int64(2024)),
            "temporal key-function bounds must be integers"
        );
    }

    #[test]
    fn fixed_partition_key_validation_is_explicit() {
        let valid_hash = || Partitioning::Fixed {
            method: PartitionMethod::Hash,
            key: vec![key("ID")],
            partitions: hash_definitions(1),
        };

        let mut columns = vec![column("ID", DataType::Int64)];
        let mut unknown = valid_hash();
        let Partitioning::Fixed { key: inputs, .. } = &mut unknown else {
            unreachable!()
        };
        inputs[0].column = "MISSING".into();
        assert!(matches!(
            plan(&mut columns, &unknown, None, Dialect::MySql),
            Err(DbError::ColumnNotFound(_))
        ));

        let duplicate_columns = Partitioning::Fixed {
            method: PartitionMethod::Key,
            key: vec![key("ID"), key("ID")],
            partitions: hash_definitions(1),
        };
        assert_plan_error_contains(
            plan(&mut columns, &duplicate_columns, None, Dialect::MySql),
            "duplicate partitioning column",
        );

        let wrong_function_column = Partitioning::Fixed {
            method: PartitionMethod::Range,
            key: vec![PartitionKeyInput {
                column: "ID".into(),
                function: Some(PartitionKeyFunction::Year),
            }],
            partitions: FixedPartitionDefinitions::Range(vec![RangePartition {
                name: "P".into(),
                upper: vec![PartitionRangeBound::Value(Value::Int64(1))],
            }]),
        };
        assert_plan_error_contains(
            plan(&mut columns, &wrong_function_column, None, Dialect::MySql),
            "requires a DATE/TIMESTAMP column",
        );

        for unsupported in [
            DataType::Json,
            DataType::Bytes,
            DataType::Varchar { max_len: None },
            DataType::Collated {
                max_len: None,
                collation: trixdb_core::CollationId::UTF8MB4_0900_BIN,
            },
            DataType::Collated {
                max_len: Some(10),
                collation: trixdb_core::CollationId::UTF8MB4_0900_AI_CI,
            },
            DataType::Text(trixdb_core::TextType::new(TextKind::Varchar2, None, false)),
        ] {
            let mut unsupported_columns = vec![column("DOC", unsupported)];
            let unsupported_key = Partitioning::Fixed {
                method: PartitionMethod::Hash,
                key: vec![key("DOC")],
                partitions: hash_definitions(1),
            };
            assert_plan_error_contains(
                plan(
                    &mut unsupported_columns,
                    &unsupported_key,
                    None,
                    Dialect::MySql,
                ),
                "cannot be a partitioning key",
            );
        }

        let mut binary_text_columns = vec![column(
            "DOC",
            DataType::Collated {
                max_len: Some(10),
                collation: trixdb_core::CollationId::UTF8MB4_0900_BIN,
            },
        )];
        let binary_text_key = Partitioning::Fixed {
            method: PartitionMethod::RangeColumns,
            key: vec![key("DOC")],
            partitions: FixedPartitionDefinitions::Range(vec![RangePartition {
                name: "P".into(),
                upper: vec![PartitionRangeBound::Value(Value::Varchar("z".into()))],
            }]),
        };
        assert!(
            plan(
                &mut binary_text_columns,
                &binary_text_key,
                None,
                Dialect::MySql
            )
            .is_ok(),
            "binary-collated bounded text has the same ordering as its stored value"
        );

        let text_hash_key = Partitioning::Fixed {
            method: PartitionMethod::Hash,
            key: vec![key("DOC")],
            partitions: hash_definitions(1),
        };
        assert_plan_error_contains(
            plan(
                &mut binary_text_columns,
                &text_hash_key,
                None,
                Dialect::MySql,
            ),
            "cannot be a partitioning key",
        );

        let mismatched_definitions = Partitioning::Fixed {
            method: PartitionMethod::Range,
            key: vec![key("ID")],
            partitions: hash_definitions(1),
        };
        assert_plan_error_contains(
            plan(&mut columns, &mismatched_definitions, None, Dialect::MySql),
            "do not match the partitioning method",
        );
    }

    #[test]
    fn range_partition_validation_rejects_malformed_bounds() {
        let clause_with = |partitions: Vec<RangePartition>| Partitioning::Fixed {
            method: PartitionMethod::Range,
            key: vec![key("ID")],
            partitions: FixedPartitionDefinitions::Range(partitions),
        };
        let mut columns = vec![column("ID", DataType::Int64)];

        assert_plan_error_contains(
            plan(
                &mut columns,
                &clause_with(vec![RangePartition {
                    name: "P".into(),
                    upper: vec![PartitionRangeBound::Value(Value::Null)],
                }]),
                None,
                Dialect::Oracle,
            ),
            "cannot be NULL",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &clause_with(vec![
                    RangePartition {
                        name: "P1".into(),
                        upper: vec![PartitionRangeBound::Value(Value::Int64(10))],
                    },
                    RangePartition {
                        name: "P2".into(),
                        upper: vec![PartitionRangeBound::Value(Value::Int64(10))],
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "must be higher",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &clause_with(vec![
                    RangePartition {
                        name: "P1".into(),
                        upper: vec![PartitionRangeBound::MaxValue],
                    },
                    RangePartition {
                        name: "P2".into(),
                        upper: vec![PartitionRangeBound::Value(Value::Int64(10))],
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "MAXVALUE",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &clause_with(vec![RangePartition {
                    name: "P".into(),
                    upper: vec![
                        PartitionRangeBound::Value(Value::Int64(1)),
                        PartitionRangeBound::Value(Value::Int64(2)),
                    ],
                }]),
                None,
                Dialect::Oracle,
            ),
            "bound values",
        );
    }

    #[test]
    fn list_and_hash_validation_reject_duplicate_and_malformed_definitions() {
        let mut columns = vec![column("ID", DataType::Int64)];
        let list_clause = |partitions: Vec<ListPartition>| Partitioning::Fixed {
            method: PartitionMethod::List,
            key: vec![key("ID")],
            partitions: FixedPartitionDefinitions::List(partitions),
        };
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![
                    ListPartition {
                        name: "P1".into(),
                        values: vec![vec![Value::Int64(1)]],
                        default: false,
                    },
                    ListPartition {
                        name: "P2".into(),
                        values: vec![vec![Value::Int64(1)]],
                        default: false,
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "specified twice",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![ListPartition {
                    name: "P".into(),
                    values: Vec::new(),
                    default: false,
                }]),
                None,
                Dialect::Oracle,
            ),
            "cannot be empty",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![
                    ListPartition {
                        name: "P".into(),
                        values: vec![vec![Value::Int64(1)]],
                        default: false,
                    },
                    ListPartition {
                        name: "P".into(),
                        values: vec![vec![Value::Int64(2)]],
                        default: false,
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "duplicate partition name",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![
                    ListPartition {
                        name: "PD".into(),
                        values: Vec::new(),
                        default: true,
                    },
                    ListPartition {
                        name: "P1".into(),
                        values: vec![vec![Value::Int64(1)]],
                        default: false,
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "must be last",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![
                    ListPartition {
                        name: "PD1".into(),
                        values: Vec::new(),
                        default: true,
                    },
                    ListPartition {
                        name: "PD2".into(),
                        values: Vec::new(),
                        default: true,
                    },
                ]),
                None,
                Dialect::Oracle,
            ),
            "only one DEFAULT",
        );
        assert_plan_error_contains(
            plan(
                &mut columns,
                &list_clause(vec![ListPartition {
                    name: "P".into(),
                    values: vec![vec![Value::Int64(1), Value::Int64(2)]],
                    default: false,
                }]),
                None,
                Dialect::Oracle,
            ),
            "tuple of 2 values",
        );

        let duplicate_hash_names = Partitioning::Fixed {
            method: PartitionMethod::Hash,
            key: vec![key("ID")],
            partitions: FixedPartitionDefinitions::Hash(HashPartitioning {
                partition_names: Some(vec!["P".into(), "P".into()]),
                partition_count: None,
            }),
        };
        assert_plan_error_contains(
            plan(&mut columns, &duplicate_hash_names, None, Dialect::MySql),
            "duplicate partition name",
        );
        let mismatched_hash_count = Partitioning::Fixed {
            method: PartitionMethod::Hash,
            key: vec![key("ID")],
            partitions: FixedPartitionDefinitions::Hash(HashPartitioning {
                partition_names: Some(vec!["P0".into(), "P1".into()]),
                partition_count: Some(3),
            }),
        };
        assert_plan_error_contains(
            plan(&mut columns, &mismatched_hash_count, None, Dialect::MySql),
            "does not match",
        );
    }

    #[test]
    fn interval_planning_preserves_timestamp_anchors_and_transition_bound() {
        let mut columns = vec![column("TS", DataType::Timestamp { precision: 6 })];
        let clause = Partitioning::Interval {
            column: "TS".into(),
            interval_unit: IntervalUnit::Month,
            interval_count: 1,
            retention: Some((IntervalUnit::Month, 6)),
            initial: vec![
                InitialPartition {
                    name: "P0".into(),
                    high_bound: 1_000,
                },
                InitialPartition {
                    name: "P1".into(),
                    high_bound: 2_000,
                },
            ],
        };
        let (spec, plans) = plan(&mut columns, &clause, None, Dialect::Oracle).unwrap();
        assert!(!columns[0].nullable);
        let PartitionSpec::Interval {
            column_idx,
            interval_unit,
            interval_count,
            retention,
            transition_bound,
        } = spec
        else {
            panic!("expected interval partitioning")
        };
        assert_eq!(column_idx, 0);
        assert_eq!(interval_unit, IntervalUnit::Month);
        assert_eq!(interval_count, 1);
        assert_eq!(retention, Some((IntervalUnit::Month, 6)));
        assert_eq!(transition_bound, Some(2_000));
        assert_eq!(
            plans[0].bounds,
            PartitionBounds::Timestamp {
                low_bound: i64::MIN,
                high_bound: 1_000,
            }
        );
        assert_eq!(
            plans[1].bounds,
            PartitionBounds::Timestamp {
                low_bound: 1_000,
                high_bound: 2_000,
            }
        );
        assert_eq!(plans[0].ordinal, 0);
    }

    #[test]
    fn ctas_partition_lookup_uses_fixed_runtime_routing() {
        let spec = PartitionSpec::Fixed {
            method: PartitionMethod::Range,
            key: vec![PartitionKeyComponent {
                column_idx: 0,
                function: PartitionKeyFunction::None,
            }],
            partition_count: 0,
            null_order: PartitionNullOrder::Low,
            hashing: PartitionHashing::Stable,
        };
        let mut partitions = vec![
            PartitionMeta {
                id: 11,
                name: "P10".into(),
                ordinal: 0,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::Value(
                    Value::Int64(10),
                )]),
            },
            PartitionMeta {
                id: 12,
                name: "PMAX".into(),
                ordinal: 1,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::MaxValue]),
            },
        ];
        let storage = Storage::in_memory().unwrap();
        let mut txn = storage.begin().unwrap();
        assert_eq!(
            partition_of(
                &mut txn,
                &storage,
                99,
                &spec,
                &mut partitions,
                &[Value::Int64(9)]
            )
            .unwrap(),
            11
        );
        assert_eq!(
            partition_of(
                &mut txn,
                &storage,
                99,
                &spec,
                &mut partitions,
                &[Value::Int64(10)]
            )
            .unwrap(),
            12
        );
        assert_eq!(
            partition_of(
                &mut txn,
                &storage,
                99,
                &spec,
                &mut partitions,
                &[Value::Null]
            )
            .unwrap(),
            11
        );

        let mut bounded_only = vec![partitions[0].clone()];
        let error = partition_of(
            &mut txn,
            &storage,
            99,
            &spec,
            &mut bounded_only,
            &[Value::Int64(10)],
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Table has no partition for value")
        );
    }

    fn unique_key_table(dialect: Dialect, unique_columns: Vec<usize>) -> TableDef {
        let columns = vec![
            column("ID", DataType::Int64),
            column("EMAIL", DataType::Int64),
        ];
        TableDef {
            id: 1,
            schema: "S".into(),
            spelling: "T".into(),
            name: "T".into(),
            primary_key: vec![0],
            indexes: vec![IndexDef {
                id: 1,
                name: "UQ".into(),
                columns: unique_columns
                    .into_iter()
                    .map(|column_idx| IndexColumnDef {
                        column_idx,
                        desc: false,
                        prefix: None,
                    })
                    .collect(),
                unique: true,
                kind: IndexKind::Secondary,
                nulls: UniqueNulls::ExemptAnyNull,
                spelling: String::new(),
                constraint: Some(ConstraintProvenance::Unique),
                state: ConstraintState::ENABLED_VALIDATED,
                attributes: Default::default(),
                key_index: None,
            }],
            partition: Some(PartitionSpec::Fixed {
                method: PartitionMethod::Hash,
                key: vec![PartitionKeyComponent {
                    column_idx: 0,
                    function: PartitionKeyFunction::None,
                }],
                partition_count: 2,
                null_order: PartitionNullOrder::Low,
                hashing: PartitionHashing::MysqlValue,
            }),
            creation: CreationContext::new(dialect, "S", true),
            columns,
            checks: Vec::new(),
            foreign_keys: Vec::new(),
            definition_version: 0,
            dependencies: Vec::new(),
        }
    }

    #[test]
    fn mysql_unique_key_partition_coverage_is_dialect_scoped() {
        let narrow = unique_key_table(Dialect::MySql, vec![1]);
        let error = validate_mysql_partition_key_coverage(&narrow).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not include partitioning column")
        );

        let covering = unique_key_table(Dialect::MySql, vec![0, 1]);
        validate_mysql_partition_key_coverage(&covering).unwrap();

        let mut uncovered_primary = covering.clone();
        uncovered_primary.primary_key = vec![1];
        let error = validate_mysql_partition_key_coverage(&uncovered_primary).unwrap_err();
        assert!(error.to_string().contains("primary key"));

        // Oracle-created partitioned tables deliberately do not inherit
        // MySQL's every-unique-key restriction.
        let oracle_narrow = unique_key_table(Dialect::Oracle, vec![1]);
        validate_mysql_partition_key_coverage(&oracle_narrow).unwrap();
    }
}
