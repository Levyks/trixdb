//! DDL execution and persistent catalog maintenance.

use crate::CatalogScope;
use crate::config::CreationContextExt as _;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use sqlparser::ast::{
    AlterColumnOperation, AlterTable, AlterTableOperation, ColumnDef as AstColumnDef,
    ColumnOption, ColumnOptionDef, CommentObject, CreateIndex, CreateTable, CreateTableOptions,
    CreateView, Expr, GeneratedAs, GeneratedExpressionMode, Ident, IndexColumn, ObjectName,
    ObjectType, OnCommit, RenameTableNameKind, SequenceOptions, TableConstraint,
};
use trixdb_core::{
    ConstraintAction, DataType, DbError, ObjectKind, PartitionMeta, PartitionSpec, ReferencedTarget,
    Row, SequenceFault, Value,
};
use trixdb_storage::key_codec;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::catalog::{
    CatalogState, ColumnDef, ConstraintProvenance, DependencyKind, IdentityDef,
    IdentityGeneration, ObjectDependency,
    IndexColumnDef, IndexDef, IndexKind, SequenceDef, SynonymDef, TableDef, TableExtras,
    TempTableScope, ViewDef, allocate_counter_range, allocate_table_rowids,
    delete_column_comment, delete_comments_for_table, delete_partition_bucket_guard,
    delete_partition_metadata, delete_sequence_catalog_entry, delete_synonym_catalog_entry,
    delete_table_catalog_entry, delete_table_comment, delete_table_extras,
    delete_view_catalog_entry, ensure_namespace_in_txn, persist_column_comment, persist_partition,
    persist_sequence, persist_synonym, persist_table, persist_table_comment,
    persist_table_dependencies, persist_table_extras,
    persist_view, read_sequence_state, scan_partitions, write_partition_bucket_guard,
};
use crate::config::LanguageState;
use crate::dialect::oracle::raise;
use crate::constraints::{Declared, referencing};
use crate::expr::Binder;
use trixdb_ir::Scope;
use crate::ident::normalize_ident;
use crate::keyutil::{
    all_unique_index_guard_range, primary_key_guard_range, unique_index_guard_key,
    unique_index_guard_range,
};
use trixdb_dialect_oracle::ddl::{
    AlterSequenceOption, OracleAlterTable, OracleAlterTableOp, OracleCreateHints, OracleDdlCommand,
    OracleModifyColumn, parse_oracle_ddl_statement,
};
use trixdb_dialect_oracle::partition::PartitionClause;
use crate::planner::{
    ReadContext, collect_planned_maybe_deferred, object_name_parts, plan_query, resolve_schema_name,
};
use crate::rowstore::drop_partition_data_and_metadata;
use trixdb_executor::{partitions_for_scan, scan_table_rows};
use trixdb_ir::access::AccessPath;
use trixdb_executor::{
    publish_visible_row as write_row_and_indexes_visible,
    remove_visible_row as delete_row_and_indexes,
};

/// The edges other objects draw to tables: views through their queries,
/// triggers through their target and routines through the names in their text.
fn external_edges(
    catalog: &CatalogState,
) -> Result<BTreeMap<(String, String), BTreeSet<(DependencyKind, String)>>, DbError> {
    let mut edges: BTreeMap<(String, String), BTreeSet<(DependencyKind, String)>> =
        BTreeMap::new();
    for view in catalog.views() {
        let parsed = crate::definitions::view_statement(catalog, view)?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            continue;
        };
        for table in crate::definitions::query_tables(catalog, query, &view.creation) {
            edges
                .entry(table)
                .or_default()
                .insert((DependencyKind::View, view.qualified_name()));
        }
    }
    for unit in catalog.program_units() {
        if unit.kind == crate::catalog::ProgramUnitKind::Trigger {
            // A trigger whose header no longer parses is reported when fired.
            let Ok(header) = crate::trigger::header(unit) else {
                continue;
            };
            let target = match header.table.as_slice() {
                [name] => (unit.creation.schema.clone(), name.clone()),
                [schema, name] => (schema.clone(), name.clone()),
                _ => continue,
            };
            edges.entry(target).or_default().insert((
                DependencyKind::Trigger,
                format!("{}.{}", unit.schema, unit.name),
            ));
            continue;
        }
        let name = format!("{} {}.{}", unit.kind.object_type(), unit.schema, unit.name);
        for table in crate::definitions::unit_tables(catalog, &unit.source, &unit.creation) {
            edges
                .entry(table)
                .or_default()
                .insert((DependencyKind::Routine, name.clone()));
        }
    }
    Ok(edges)
}

/// Bring every table's dependency list in line with the objects this DDL
/// transaction leaves behind (G11.B), whatever order they were created,
/// replaced or dropped in. Edges are derived, so rewriting them does not
/// advance the table's definition version.
pub(crate) fn refresh_dependency_edges(txn: &mut Transaction) -> Result<(), DbError> {
    let catalog = crate::catalog::Catalog::read_state(txn)?;
    let mut edges = external_edges(&catalog)?;
    for table in catalog.tables() {
        let wanted = edges
            .remove(&(table.schema.clone(), table.name.clone()))
            .unwrap_or_default();
        let recorded: BTreeSet<(DependencyKind, String)> = table
            .dependencies
            .iter()
            .filter(|edge| edge.kind.is_external())
            .map(|edge| (edge.kind, edge.name.clone()))
            .collect();
        if wanted == recorded {
            continue;
        }
        let mut updated = table.as_ref().clone();
        updated.dependencies.retain(|edge| !edge.kind.is_external());
        for (kind, name) in wanted {
            updated.dependencies.push(ObjectDependency {
                kind,
                name,
                target_id: None,
                definition_version: updated.definition_version,
            });
        }
        persist_table_dependencies(txn, &updated);
    }
    Ok(())
}

/// Unique-constraint NULL policy for newly created constraints follows the
/// creation-time dialect (K3.2): Oracle exempts only all-NULL keys while
/// MySQL exempts any key containing NULL. The policy persists with the
/// constraint definition; writers never consult the session dialect.
fn creation_null_policy(config: &LanguageState) -> crate::catalog::UniqueNulls {
    match config.semantics().unique_nulls {
        trixdb_ir::dialect::UniqueNulls::ExemptAllNull => crate::catalog::UniqueNulls::ExemptAllNull,
        trixdb_ir::dialect::UniqueNulls::ExemptAnyNull => crate::catalog::UniqueNulls::ExemptAnyNull,
    }
}

/// Pending identity column definition captured while building `TableDef`
/// prior to `table_id` allocation.
struct PendingIdentity {
    col_idx: usize,
    col_name: String,
    generation: IdentityGeneration,
    sequence_options: Vec<SequenceOptions>,
}

/// Pending virtual generated column captured while building `TableDef`.
struct PendingVirtualCol {
    col_idx: usize,
    col_name: String,
    expr: Expr,
}

pub fn create_table(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
    source: &str,
) -> Result<Option<TableDef>, DbError> {
    create_table_with_hints(txn, storage, catalog, config, rights, create, partition_clause, None, source)
}

/// `CREATE TABLE` with optional Oracle preprocessor hints (`DEFAULT ON NULL`,
/// `GENERATED BY DEFAULT ON NULL AS IDENTITY`).
#[allow(clippy::too_many_arguments)]
pub fn create_table_with_hints(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
    hints: Option<&OracleCreateHints>,
    source: &str,
) -> Result<Option<TableDef>, DbError> {
    if create.query.is_some() {
        return create_table_as_select(txn, storage, catalog, config, rights, create, partition_clause, source);
    }
    if create.or_replace
        || create.external
        || create.dynamic
        || create.transient
        || create.volatile
        || create.iceberg
        || create.snapshot
        || create.like.is_some()
        || create.clone.is_some()
        || create.partition_of.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE TABLE form for embedded Oracle v1".into(),
        ));
    }
    let temporary_scope = map_temporary_scope(create)?;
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
    let mut pending_identities: Vec<PendingIdentity> = Vec::new();
    let mut pending_virtuals: Vec<PendingVirtualCol> = Vec::new();
    let mut table_extras = TableExtras {
        temporary: temporary_scope,
        columns: BTreeMap::new(),
        materialized_query: None,
    };

    for ast_column in &create.columns {
        let column_name = normalize_ident(&ast_column.name, config.dialect);
        if columns
            .iter()
            .any(|column: &ColumnDef| column.name == column_name)
        {
            return Err(DbError::ColumnAlreadyExists(column_name.to_string()));
        }
        let data_type = crate::dialect::Frontend::for_dialect(config.dialect).data_type(&ast_column.data_type)?;
        let mut nullable = true;
        let mut default_sql = None;
        let mut has_identity = false;
        let mut has_virtual = false;
        let column_idx = columns.len();
        for option_def in &ast_column.options {
            match &option_def.option {
                ColumnOption::Null => nullable = true,
                ColumnOption::NotNull => nullable = false,
                ColumnOption::Default(expr) => {
                    if has_identity || has_virtual {
                        return Err(DbError::Rule(trixdb_core::Rule::DefaultWithGenerated));
                    }
                    // Parameters are rejected in stored defaults for the same
                    // reason as in stored views: the serialized text is
                    // re-parsed standalone for every inserted row.
                    let serialized = expr.to_string();
                    if serialized.contains('\u{1}') {
                        return Err(DbError::Unsupported(
                            "parameters are not supported in stored column defaults".into(),
                        ));
                    }
                    default_sql = Some(crate::stored_text::expression(
                        source,
                        Some(&ast_column.name.value),
                        expr,
                        config,
                    ));
                }
                ColumnOption::Generated {
                    generated_as,
                    sequence_options,
                    generation_expr,
                    generation_expr_mode,
                    ..
                } => {
                    if default_sql.is_some() {
                        return Err(DbError::Rule(trixdb_core::Rule::DefaultWithGenerated));
                    }
                    if let Some(expr) = generation_expr {
                        if matches!(generation_expr_mode, Some(GeneratedExpressionMode::Stored)) {
                            return Err(DbError::Unsupported(
                                "STORED generated columns are not supported; use VIRTUAL".into(),
                            ));
                        }
                        if expr.to_string().contains('\u{1}') {
                            return Err(DbError::Unsupported(
                                "parameters are not supported in virtual column expressions".into(),
                            ));
                        }
                        has_virtual = true;
                        pending_virtuals.push(PendingVirtualCol {
                            col_idx: column_idx,
                            col_name: column_name.clone(),
                            expr: expr.clone(),
                        });
                    } else {
                        if !matches!(data_type, DataType::Decimal { .. } | DataType::Int64) {
                            return Err(DbError::TypeMismatch(
                                "identity column must have a numeric data type".into(),
                            ));
                        }
                        let mut generation = match generated_as {
                            GeneratedAs::Always => IdentityGeneration::Always,
                            GeneratedAs::ByDefault => IdentityGeneration::ByDefault,
                            GeneratedAs::ExpStored => {
                                return Err(DbError::Unsupported(
                                    "unsupported GENERATED identity mode".into(),
                                ));
                            }
                        };
                        if generation == IdentityGeneration::ByDefault
                            && hints.is_some_and(|h| {
                                h.identity_on_null_columns
                                    .iter()
                                    .any(|c| c == &column_name)
                            })
                        {
                            generation = IdentityGeneration::ByDefaultOnNull;
                        }
                        nullable = false;
                        has_identity = true;
                        pending_identities.push(PendingIdentity {
                            col_idx: column_idx,
                            col_name: column_name.clone(),
                            generation,
                            sequence_options: sequence_options.clone().unwrap_or_default(),
                        });
                    }
                }
                ColumnOption::PrimaryKey(pk) => {
                    check_characteristics(pk.characteristics.as_ref())?;
                    nullable = false;
                    pk_sets.push(vec![column_idx]);
                    if let Some(name) = &option_def.name {
                        pk_constraint_name = Some(normalize_ident(name, config.dialect));
                    }
                }
                ColumnOption::Unique(unique) => {
                    check_characteristics(unique.characteristics.as_ref())?;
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
                ColumnOption::DialectSpecific(tokens)
                    if config.semantics().auto_increment
                        && tokens
                            .iter()
                            .any(|t| t.to_string().eq_ignore_ascii_case("AUTO_INCREMENT")) =>
                {
                    if !matches!(data_type, DataType::Decimal { .. } | DataType::Int64) {
                        return Err(DbError::TypeMismatch(
                            "AUTO_INCREMENT column must have a numeric data type".into(),
                        ));
                    }
                    has_identity = true;
                    pending_identities.push(PendingIdentity {
                        col_idx: column_idx,
                        col_name: column_name.clone(),
                        generation: IdentityGeneration::AutoIncrement,
                        sequence_options: Vec::new(),
                    });
                }
                ColumnOption::Comment(_) | ColumnOption::DialectSpecific(_) => {}
                other => {
                    return Err(DbError::Unsupported(format!(
                        "column option `{other}` is not supported"
                    )));
                }
            }
        }
        if hints.is_some_and(|h| h.default_on_null_columns.iter().any(|c| c == &column_name)) {
            table_extras
                .columns
                .entry(column_name.clone())
                .or_default()
                .default_on_null = true;
        }
        let mut column = ColumnDef::visible(column_name, data_type, nullable)?;
        column.spelling = crate::ident::raw_spelling(&ast_column.name);
        if config.semantics().keeps_declared_types {
            column.set_declared(
                crate::mysql_type::declared_type(&ast_column.data_type).unwrap_or_default(),
            )?;
        }
        column.default_sql = default_sql;
        if column.default_sql.is_some() {
            column.default_creation = Some(crate::config::CreationContext::capture(config));
        }
        columns.push(column);
    }

    for constraint in &create.constraints {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                check_characteristics(pk.characteristics.as_ref())?;
                pk_sets.push(resolve_index_columns(&columns, &pk.columns, config)?);
                if let Some(name) = &pk.name {
                    pk_constraint_name = Some(normalize_ident(name, config.dialect));
                }
            }
            TableConstraint::Unique(unique) => {
                check_characteristics(unique.characteristics.as_ref())?;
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

    // Validate virtual generated column expressions against non-virtual columns.
    if !pending_virtuals.is_empty() {
        let virtual_indices: HashSet<usize> =
            pending_virtuals.iter().map(|v| v.col_idx).collect();
        let non_virtual_scope = Scope {
            columns: columns
                .iter()
                .enumerate()
                .filter(|(idx, _)| !virtual_indices.contains(idx))
                .map(|(_, c)| trixdb_ir::ScopeColumn::new(c.name.clone(), None, c.data_type.clone(), false))
                .collect(),
        };
        for pending in &pending_virtuals {
            validate_virtual_expr(&pending.expr, &non_virtual_scope, config)?;
            let column_extras = table_extras
                .columns
                .entry(pending.col_name.clone())
                .or_default();
            column_extras.generated_expr_sql = Some(crate::stored_text::expression(
                source,
                Some(&pending.col_name),
                &pending.expr,
                config,
            ));
            column_extras.generated_creation =
                Some(crate::config::CreationContext::capture(config));
        }
    }

    let primary_key = match pk_sets.len() {
        0 => Vec::new(),
        1 => pk_sets.remove(0),
        _ => {
            return Err(DbError::PrimaryKeyExists);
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

    // Create backing sequences for identity columns and wire `default_sql` so
    // omitted/DEFAULT inserts allocate from the sequence automatically.
    for pending in pending_identities {
        let seq_name = format!("ISEQ$$_{table_id}_{}", pending.col_idx);
        let sequence = build_sequence_def(
            storage,
            schema.clone(),
            seq_name.clone(),
            &pending.sequence_options,
            config,
        )?;
        persist_sequence(txn, &sequence)?;
        columns[pending.col_idx].default_sql =
            Some(format!("\"{}\".\"{}\".NEXTVAL", schema, seq_name));
        table_extras
            .columns
            .entry(pending.col_name)
            .or_default()
            .identity = Some(IdentityDef {
            generation: pending.generation,
            sequence_schema: schema.clone(),
            sequence_name: seq_name,
        });
    }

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
        definition_version: 0,
        dependencies: Vec::new(),
    };
    crate::constraints::define(&mut table, declared, catalog, config, source)?;
    crate::catalog::ensure_namespace_in_txn(txn, &table.schema)?;
    persist_table(txn, &table)?;
    persist_table_extras(txn, &table.schema, table.id, &table_extras)?;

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

fn map_temporary_scope(create: &CreateTable) -> Result<Option<TempTableScope>, DbError> {
    if !create.temporary {
        if create.on_commit.is_some() {
            return Err(DbError::Unsupported(
                "ON COMMIT is only supported on temporary tables".into(),
            ));
        }
        return Ok(None);
    }
    match create.on_commit {
        Some(OnCommit::PreserveRows) => Ok(Some(TempTableScope::PreserveRows)),
        Some(OnCommit::DeleteRows) | None => Ok(Some(TempTableScope::DeleteRows)),
        Some(OnCommit::Drop) => Err(DbError::Unsupported(
            "ON COMMIT DROP is not supported for temporary tables".into(),
        )),
    }
}

fn check_characteristics(
    characteristics: Option<&sqlparser::ast::ConstraintCharacteristics>,
) -> Result<(), DbError> {
    let Some(c) = characteristics else {
        return Ok(());
    };
    if c.enforced == Some(false) {
        return Err(DbError::Unsupported(
            "disabled constraints are not supported".into(),
        ));
    }
    if c.deferrable == Some(true) {
        return Err(DbError::Unsupported(
            "deferrable constraints are not supported".into(),
        ));
    }
    Ok(())
}

fn validate_virtual_expr(
    expr: &Expr,
    scope: &Scope,
    config: &LanguageState,
) -> Result<(), DbError> {
    use sqlparser::ast::visit_expressions;
    let frontend = crate::dialect::Frontend::for_dialect(config.dialect);
    let mut failure: Option<DbError> = None;
    let _ = visit_expressions(expr, |node| {
        match node {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckSubquery));
            }
            Expr::Function(call) => {
                let name = call.name.to_string().to_ascii_uppercase();
                if frontend.is_nondeterministic_call(&name) {
                    failure = Some(DbError::Rule(trixdb_core::Rule::ImpureExpression));
                }
            }
            Expr::Identifier(ident) if ident.quote_style.is_none() => {
                if frontend.is_system_value(&ident.value.to_ascii_uppercase()) {
                    failure = Some(DbError::Rule(trixdb_core::Rule::ImpureExpression));
                }
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let mut binder = Binder::new(&[], config, trixdb_frontend_support::bind::BindLayout::empty());
    binder.bind(expr, scope)?;
    Ok(())
}

/// Execute `CREATE [GLOBAL TEMPORARY] TABLE ... AS SELECT ...` inside `txn`.
pub fn create_table_as_select(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
    source: &str,
) -> Result<Option<TableDef>, DbError> {
    if create.or_replace
        || create.external
        || create.dynamic
        || create.transient
        || create.volatile
        || create.iceberg
        || create.snapshot
        || create.like.is_some()
        || create.clone.is_some()
        || create.partition_of.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE TABLE AS SELECT form".into(),
        ));
    }
    let Some(query) = &create.query else {
        return Err(DbError::Syntax("CREATE TABLE AS SELECT requires a query".into()));
    };
    let temporary_scope = map_temporary_scope(create)?;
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

    let (schema_meta, rows) = {
        let frozen = std::sync::Arc::new(FrozenReadView::capture(txn));
        let ctx = ReadContext {
            txn,
            frozen: &frozen,
            catalog,
            config,
            binds: &[],
            layout: trixdb_frontend_support::bind::BindLayout::empty(),
            partition_trace: None,
            explain_only: false,
            instr: None,
            view_path: &[],
            cancel: trixdb_core::cancel::Cancel::never(),
            subquery_outer: None,
            outer_used_out: None,
            storage: Some(storage.clone()),
            catalog_pin: None,
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: std::sync::Arc::clone(rights),
            slots: None,
        };
        let (schema_meta, rows, deferred) = collect_planned_maybe_deferred(query, &ctx)?;
        let rows = match deferred {
            Some(deferred) => {
                let mut currval = crate::seqproj::SequenceCurrval::new();
                crate::seqproj::evaluate_deferred_projection(
                    storage,
                    catalog,
                    &deferred,
                    rows,
                    &mut currval,
                )?
            }
            None => rows,
        };
        (schema_meta, rows)
    };

    if schema_meta.is_empty() {
        return Err(DbError::Syntax("CREATE TABLE AS SELECT query has no columns".into()));
    }
    if !create.columns.is_empty() && create.columns.len() != schema_meta.len() {
        return Err(DbError::TypeMismatch(format!(
            "CREATE TABLE column list has {} columns but query produces {}",
            create.columns.len(),
            schema_meta.len()
        )));
    }

    let mut columns = Vec::with_capacity(schema_meta.len() + 1);
    let mut pk_sets: Vec<Vec<usize>> = Vec::new();
    let mut pk_constraint_name: Option<String> = None;
    let mut unique_sets: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    let mut declared: Vec<Declared<'_>> = Vec::new();

    for (idx, meta) in schema_meta.iter().enumerate() {
        let (col_name, spelling, data_type, nullable, default_sql) =
            if let Some(ast_col) = create.columns.get(idx) {
                let col_name = normalize_ident(&ast_col.name, config.dialect);
                let dt = if matches!(ast_col.data_type, sqlparser::ast::DataType::Unspecified) {
                    meta.data_type.clone()
                } else {
                    crate::dialect::Frontend::for_dialect(config.dialect).data_type(&ast_col.data_type)?
                };
                let mut col_nullable = true;
                let mut col_default = None;
                for option_def in &ast_col.options {
                    match &option_def.option {
                        ColumnOption::Null => col_nullable = true,
                        ColumnOption::NotNull => col_nullable = false,
                        ColumnOption::Default(expr) => {
                            let serialized = expr.to_string();
                            if serialized.contains('\u{1}') {
                                return Err(DbError::Unsupported(
                                    "parameters are not supported in stored column defaults".into(),
                                ));
                            }
                            col_default = Some(crate::stored_text::expression(
                                source,
                                Some(&ast_col.name.value),
                                expr,
                                config,
                            ));
                        }
                        ColumnOption::PrimaryKey(pk) => {
                            check_characteristics(pk.characteristics.as_ref())?;
                            col_nullable = false;
                            pk_sets.push(vec![idx]);
                            if let Some(cname) = &option_def.name {
                                pk_constraint_name = Some(normalize_ident(cname, config.dialect));
                            }
                        }
                        ColumnOption::Unique(uq) => {
                            check_characteristics(uq.characteristics.as_ref())?;
                            let cname = option_def
                                .name
                                .as_ref()
                                .or(uq.name.as_ref())
                                .or(uq.index_name.as_ref())
                                .map(|ident| normalize_ident(ident, config.dialect));
                            unique_sets.push((cname, vec![idx]));
                        }
                        ColumnOption::Check(check) => declared.push(Declared::Check {
                            name: option_def
                                .name
                                .as_ref()
                                .or(check.name.as_ref())
                                .map(|ident| normalize_ident(ident, config.dialect)),
                            column: Some(idx),
                            check,
                        }),
                        ColumnOption::ForeignKey(key) => declared.push(Declared::ForeignKey {
                            name: option_def
                                .name
                                .as_ref()
                                .or(key.name.as_ref())
                                .map(|ident| normalize_ident(ident, config.dialect)),
                            columns: vec![idx],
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
                (
                    col_name,
                    crate::ident::raw_spelling(&ast_col.name),
                    dt,
                    col_nullable,
                    col_default,
                )
            } else {
                let col_name = if config.semantics().upper_cases_view_columns {
                    meta.name.to_uppercase()
                } else {
                    meta.name.clone()
                };
                if col_name.is_empty() {
                    return Err(raise::view_column_alias());
                }
                (
                    col_name,
                    meta.name.clone(),
                    meta.data_type.clone(),
                    meta.nullable,
                    None,
                )
            };
        if columns.iter().any(|c: &ColumnDef| c.name == col_name) {
            return Err(DbError::ColumnAlreadyExists(col_name.to_string()));
        }
        let mut col = ColumnDef::visible(col_name, data_type, nullable)?;
        col.spelling = spelling;
        if config.semantics().keeps_declared_types
            && let Some(ast_col) = create.columns.get(idx)
        {
            col.set_declared(
                crate::mysql_type::declared_type(&ast_col.data_type).unwrap_or_default(),
            )?;
        }
        col.default_sql = default_sql;
        columns.push(col);
    }

    for constraint in &create.constraints {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                check_characteristics(pk.characteristics.as_ref())?;
                pk_sets.push(resolve_index_columns(&columns, &pk.columns, config)?);
                if let Some(cname) = &pk.name {
                    pk_constraint_name = Some(normalize_ident(cname, config.dialect));
                }
            }
            TableConstraint::Unique(unique) => {
                check_characteristics(unique.characteristics.as_ref())?;
                let cname = unique
                    .name
                    .as_ref()
                    .or(unique.index_name.as_ref())
                    .map(|ident| normalize_ident(ident, config.dialect));
                unique_sets.push((
                    cname,
                    resolve_index_columns(&columns, &unique.columns, config)?,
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
            return Err(DbError::PrimaryKeyExists);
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
            kind: IndexKind::PrimaryAlias,
            nulls: creation_null_policy(config),
            spelling: String::new(),
            constraint: Some(ConstraintProvenance::PrimaryKey),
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
            kind: IndexKind::Secondary,
            nulls: creation_null_policy(config),
            spelling: String::new(),
            constraint: Some(ConstraintProvenance::Unique),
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
        definition_version: 0,
        dependencies: Vec::new(),
    };
    crate::constraints::define(&mut table, declared, catalog, config, source)?;
    ensure_namespace_in_txn(txn, &table.schema)?;
    persist_table(txn, &table)?;
    let extras = TableExtras {
        temporary: temporary_scope,
        columns: BTreeMap::new(),
        materialized_query: None,
    };
    persist_table_extras(txn, &table.schema, table.id, &extras)?;

    let mut initial_partitions = Vec::new();
    if let Some(clause) = partition_clause
        && !clause.initial_partitions.is_empty()
    {
        validate_initial_partition_bounds(clause)?;
        let mut low_bound = i64::MIN;
        for initial in &clause.initial_partitions {
            let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
            storage.ensure_partition(id)?;
            let part = PartitionMeta {
                id,
                name: initial.name.clone(),
                low_bound,
                high_bound: initial.high_bound,
            };
            persist_partition(txn, table_id, &part)?;
            write_partition_bucket_guard(txn, table_id, &part);
            low_bound = initial.high_bound;
            initial_partitions.push(part);
        }
    }

    if !rows.is_empty() {
        let first_rowid = if !has_user_pk {
            Some(allocate_table_rowids(
                storage,
                table.id,
                u64::try_from(rows.len())
                    .map_err(|_| DbError::Internal("ctas row count overflow".into()))?,
            )?)
        } else {
            None
        };
        let mut stmt_constraints = crate::constraints::Statement::new(
            catalog,
            &table,
            &Default::default(),
        )?;
        for (row_idx, src_row) in rows.into_iter().enumerate() {
            let mut phys_row = Vec::with_capacity(table.columns.len());
            let mut src_iter = src_row.values.into_iter();
            for col in &table.columns {
                if col.hidden {
                    let rowid = first_rowid
                        .ok_or_else(|| DbError::Internal("missing hidden rowid".into()))?
                        .checked_add(row_idx as i64)
                        .ok_or_else(|| DbError::Internal("rowid overflow".into()))?;
                    phys_row.push(Value::Int64(rowid));
                } else {
                    let raw = src_iter.next().unwrap_or(Value::Null);
                    let val = crate::values::coerce_column(raw, col)?;
                    if !col.nullable && val.is_null() {
                        return Err(DbError::NotNullViolation(format!(
                            "{}.{}",
                            table.qualified_name(),
                            col.name
                        ).into()));
                    }
                    phys_row.push(val);
                }
            }
            let partition_id = if let Some(spec) = &table.partition {
                let Value::Timestamp(ts) = phys_row[spec.column_idx] else {
                    return Err(DbError::Partition(
                        "partition column requires non-null TIMESTAMP".into(),
                    ));
                };
                if let Some(part) = initial_partitions
                    .iter()
                    .find(|p| p.low_bound <= ts && ts < p.high_bound)
                {
                    part.id
                } else {
                    let (low, high) = crate::partition::anchored_bucket_bounds(
                        ts,
                        spec.interval_unit,
                        spec.interval_count,
                        spec.transition_bound,
                    )?;
                    let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
                    storage.ensure_partition(id)?;
                    let part = PartitionMeta {
                        id,
                        name: crate::partition::partition_name(low, spec.interval_unit),
                        low_bound: low,
                        high_bound: high,
                    };
                    persist_partition(txn, table.id, &part)?;
                    write_partition_bucket_guard(txn, table.id, &part);
                    initial_partitions.push(part.clone());
                    part.id
                }
            } else {
                0
            };
            stmt_constraints.row_written(&phys_row)?;
            write_row_and_indexes_visible(txn, catalog, &table, partition_id, &phys_row)?;
        }
        stmt_constraints.verify_written(txn)?;
    }

    Ok(Some(table))
}

/// `CREATE MATERIALIZED VIEW name AS query`: a table holding the query's rows,
/// with the query kept so `DBMS_MVIEW.REFRESH` can rebuild them. The view is
/// never refreshed on its own: it is the `ON DEMAND` kind.
pub fn create_materialized_view(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateView,
    source: &str,
) -> Result<(), DbError> {
    if create.or_replace
        || create.if_not_exists
        || create.secure
        || create.temporary
        || !create.columns.is_empty()
        || create.to.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported CREATE MATERIALIZED VIEW form".into(),
        ));
    }
    let query_sql = crate::stored_text::view_query(source, &create.query, config.dialect);
    let parsed = crate::parser::parse_statement(
        &format!("CREATE TABLE {} AS {query_sql}", create.name),
        config.dialect,
    )?;
    let sqlparser::ast::Statement::CreateTable(table) = parsed.statement else {
        return Err(DbError::Internal(
            "materialized view build did not parse as CREATE TABLE".into(),
        ));
    };
    let Some(built) = create_table_as_select(txn, storage, catalog, config, rights, &table, None, source)? else {
        return Ok(());
    };
    let extras = TableExtras {
        temporary: None,
        columns: BTreeMap::new(),
        materialized_query: Some(query_sql),
    };
    persist_table_extras(txn, &built.schema, built.id, &extras)?;
    Ok(())
}

/// Create or replace a persistent read-only view. The defining query is
/// validated immediately with row reads disabled; execution re-plans the stored
/// query later so schema changes fail as invalid objects instead of relying on
/// a stale compiled plan.
pub fn create_view(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateView,
    source: &str,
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
    if create.query.to_string().contains('\u{1}') {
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
            layout: trixdb_frontend_support::bind::BindLayout::empty(),
            partition_trace: None,
            explain_only: true,
            instr: None,
            view_path: &self_path,
            // Validation is explain-only: no row is ever pulled, so an inert
            // token is correct here.
            cancel: trixdb_core::cancel::Cancel::never(),
            subquery_outer: None,
            outer_used_out: None,
            storage: None,
            catalog_pin: None,
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: std::sync::Arc::clone(rights),
            slots: None,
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
        // A MySQL heading keeps the spelling the query wrote (`id`), but the
        // resolution key is the shared fold, or another dialect could never
        // name the column. The written spelling is kept for display.
        let inferred_fold = config.semantics().folds_inferred_names && index >= explicit_names.len();
        let column_name = explicit_names.get(index).cloned().unwrap_or_else(|| {
            if inferred_fold {
                crate::ident::fold_unquoted(&runtime.name, config.dialect)
            } else {
                runtime.name.clone()
            }
        });
        if !seen.insert(column_name.clone()) {
            return Err(DbError::ColumnAlreadyExists(column_name.to_string()));
        }
        let mut column =
            ColumnDef::visible(column_name.clone(), runtime.data_type.clone(), runtime.nullable)?;
        if mysql_inferred && runtime.name != column_name {
            column.spelling = runtime.name.clone();
        }
        columns.push(column);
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
        query_sql: crate::stored_text::view_query(source, &create.query, config.dialect),
        columns,
        creation: crate::config::CreationContext::capture(config),
        definition_version: 0,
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
    config: &LanguageState,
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
        return Err(DbError::Rule(trixdb_core::Rule::ZonedKey));
    }
    Ok(())
}

pub fn create_index(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    create: &CreateIndex,
    unique_build_budget: usize,
    cancel: &trixdb_core::cancel::Cancel,
    source: &str,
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
        return Err(DbError::IndexAlreadyExists(format!("{schema}.{index_name}")));
    }
    let mut lowered_columns = create.columns.clone();
    let mut extras = catalog.table_extras(table.id).cloned().unwrap_or_default();
    let mut extras_changed = false;
    for index_column in &mut lowered_columns {
        if matches!(
            &index_column.column.expr,
            Expr::Identifier(_) | Expr::CompoundIdentifier(_)
        ) {
            continue;
        }
        let hidden = function_index_column(
            txn,
            config,
            &mut table,
            &mut extras,
            &index_column.column.expr,
            source,
        )?;
        extras_changed = true;
        index_column.column.expr = Expr::Identifier(Ident::with_quote('"', hidden));
    }
    if extras_changed {
        persist_table_extras(txn, &table.schema, table.id, &extras)?;
    }
    let columns = resolve_index_columns_with_direction(&table, &lowered_columns, config)?;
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
    let partitions = partitions_for_scan(txn, catalog, &table, &[], None)?;
    let rows = scan_table_rows(
        &trixdb_storage::FrozenReadView::capture(txn),
        &table,
        &partitions,
        &AccessPath::Full,
        None,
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
    for (examined, row) in rows.into_iter().enumerate() {
        // Cooperative cancellation in the build loop itself: a cancelled build
        // publishes nothing (the caller discards the staged definition).
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let values = table.index_values(&index, &row.values);
        let key_values = table.canonical_index(&index, &values)?;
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
                ).into()));
            }
        }
        let pk_values = table.pk_values(&row.values);
        let pk_values = table.canonical_pk(&pk_values)?;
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

/// Name prefix of the hidden virtual columns that back function-based indexes.
pub(crate) const FUNCTION_INDEX_PREFIX: &str = "SYS_NC";

fn normalized_expr_text(expr: &str) -> String {
    expr.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect()
}

/// A function-based index key is a hidden virtual column holding the
/// expression, recomputed by every write, with an ordinary secondary index
/// over it. Returns the hidden column's name, reusing an identical one.
fn function_index_column(
    txn: &mut Transaction,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    expr: &Expr,
    source: &str,
) -> Result<String, DbError> {
    let wanted = normalized_expr_text(&expr.to_string());
    for column in &table.columns {
        if column.hidden
            && column.name.starts_with(FUNCTION_INDEX_PREFIX)
            && extras
                .columns
                .get(&column.name)
                .and_then(|ext| ext.generated_expr_sql.as_deref())
                .is_some_and(|sql| {
                    crate::dml::parse_default_expr(sql, config).is_ok_and(|parsed| {
                        normalized_expr_text(&parsed.to_string()) == wanted
                    })
                })
        {
            return Ok(column.name.clone());
        }
    }
    let scope = table.scope(None);
    validate_virtual_expr(expr, &scope, config)?;
    let mut binder = Binder::new(&[], config, trixdb_frontend_support::bind::BindLayout::empty());
    let bound = binder.bind(expr, &scope)?;
    let data_type = bound.data_type();
    let name = format!("{FUNCTION_INDEX_PREFIX}{:05}$", table.columns.len() + 1);
    let insert_pos = if table
        .columns
        .last()
        .is_some_and(|c| c.hidden && c.name == "_ROWID")
    {
        table.columns.len() - 1
    } else {
        table.columns.len()
    };
    {
        let column_extras = extras.columns.entry(name.clone()).or_default();
        column_extras.generated_expr_sql = Some(crate::stored_text::expression(source, None, expr, config));
        column_extras.generated_creation =
            Some(crate::config::CreationContext::capture(config));
    }
    shift_slots_for_insert(table, insert_pos);
    let mut column = ColumnDef::visible(name.clone(), data_type, true)?;
    column.hidden = true;
    table.columns.insert(insert_pos, column);
    if table_has_any_rows(txn, table)? {
        let rows = scan_all_table_rows_raw(txn, table)?;
        for (part_id, row_key, mut values) in rows {
            let mut padded = values.clone();
            padded.insert(insert_pos, Value::Null);
            let computed = bound.eval(&Row::new(padded))?;
            values.insert(
                insert_pos,
                crate::values::coerce_column(computed, &table.columns[insert_pos])?,
            );
            trixdb_executor::rewrite_visible_payload(txn, part_id, row_key, &values)?;
        }
    }
    Ok(name)
}

fn resolve_index_columns_with_direction(
    table: &TableDef,
    index_columns: &[IndexColumn],
    config: &LanguageState,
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
        if table.columns[column_idx].hidden
            && !table.columns[column_idx].name.starts_with(FUNCTION_INDEX_PREFIX)
        {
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

fn maintenance_partition_name(expr: &Expr, config: &LanguageState) -> Result<String, DbError> {
    match expr {
        Expr::Identifier(ident) => Ok(normalize_ident(ident, config.dialect)),
        other => Err(DbError::Unsupported(format!(
            "partition name must be an identifier, got `{other}`"
        ))),
    }
}

fn partitioned_maintenance_table(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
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
    config: &LanguageState,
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
    config: &LanguageState,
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
        return Err(DbError::ReferencedKeyInUse {
            target: ReferencedTarget::Truncate,
            name: table.display_spelling().to_string(),
            referencing: None,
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
    config: &LanguageState,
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
            ObjectType::Table | ObjectType::MaterializedView => {
                let Some(table) = catalog.table(&schema, &object_name) else {
                    if if_exists {
                        continue;
                    }
                    return Err(DbError::DropTargetMissing {
                        kind: if matches!(object_type, ObjectType::MaterializedView) {
                            ObjectKind::MaterializedView
                        } else {
                            ObjectKind::Table
                        },
                        name: format!("{schema}.{object_name}"),
                    });
                };
                for (child, _) in referencing(catalog, &table) {
                    if child.id == table.id {
                        continue;
                    }
                    if !cascade_constraints {
                        return Err(DbError::ReferencedKeyInUse {
                            target: ReferencedTarget::Table,
                            name: table.display_spelling().to_string(),
                            referencing: Some(child.display_spelling().to_string()),
                        });
                    }
                    let mut child = child.as_ref().clone();
                    child.foreign_keys.retain(|key| {
                        key.parent_schema != table.schema || key.parent_table != table.name
                    });
                    persist_table(txn, &child)?;
                }
                for trigger in crate::trigger::triggers_on(catalog, &table.schema, &table.name) {
                    crate::catalog::delete_program_unit(
                        txn,
                        &trigger.schema,
                        crate::catalog::ProgramUnitKind::Trigger,
                        &trigger.name,
                    );
                }
                let physical_partitions = drop_table(txn, catalog, &table)?;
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
                    return Err(DbError::DropTargetMissing {
                        kind: ObjectKind::View,
                        name: format!("{schema}.{object_name}"),
                    });
                };
                delete_view_catalog_entry(txn, &view);
                delete_table_comment(txn, &view.schema, &view.name);
                for col in &view.columns {
                    delete_column_comment(txn, &view.schema, &view.name, &col.name);
                }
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
                    return Err(DbError::DropTargetMissing {
                        kind: ObjectKind::Index,
                        name: format!("{schema}.{object_name}"),
                    });
                };
                // A primary-key alias is the constraint's catalog identity,
                // not a droppable physical index — Oracle rejects dropping it
                // with ORA-02429 (cannot drop index used for enforcement of
                // primary/unique key); the constraint must be dropped instead.
                if index.is_primary_alias() {
                    return Err(DbError::Rule(trixdb_core::Rule::IndexEnforcesKey(index.name.clone())));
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
                    return Err(DbError::DropTargetMissing {
                        kind: ObjectKind::Sequence,
                        name: format!("{schema}.{object_name}"),
                    });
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

fn drop_table(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
) -> Result<Vec<u64>, DbError> {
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
    if let Some(extras) = catalog.table_extras(table.id) {
        for col_ext in extras.columns.values() {
            if let Some(identity) = &col_ext.identity
                && let Some(seq) =
                    catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
            {
                delete_sequence_catalog_entry(txn, &seq);
            }
        }
    }
    delete_table_extras(txn, table.id);
    delete_comments_for_table(txn, table);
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
fn build_sequence_def(
    storage: &Storage,
    schema: String,
    name: String,
    sequence_options: &[SequenceOptions],
    config: &LanguageState,
) -> Result<SequenceDef, DbError> {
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
        return Err(DbError::Sequence {
            name: format!("{schema}.{name}"),
            fault: SequenceFault::IncrementZero,
        });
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
    if let (Some(min), Some(max)) = (min_value, max_value)
        && min > max
    {
        return Err(DbError::Sequence {
            name: format!("{schema}.{name}"),
            fault: SequenceFault::MinExceedsMax,
        });
    }
    let id = u32::try_from(allocate_counter_range(storage, "SEQUENCE_ID", 1, 1)?)
        .map_err(|_| DbError::Internal("sequence id overflow".into()))?;
    Ok(SequenceDef {
        id,
        schema,
        name,
        start,
        increment,
        min_value,
        max_value,
        cycle,
        definition_version: 0,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn create_sequence(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    temporary: bool,
    if_not_exists: bool,
    name_object: &sqlparser::ast::ObjectName,
    data_type: Option<&sqlparser::ast::DataType>,
    sequence_options: &[SequenceOptions],
    owned_by: Option<&sqlparser::ast::ObjectName>,
) -> Result<Option<SequenceDef>, DbError> {
    if !config.semantics().sequences {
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
    let sequence = build_sequence_def(storage, schema, name, sequence_options, config)?;
    crate::catalog::ensure_namespace_in_txn(txn, &sequence.schema)?;
    persist_sequence(txn, &sequence)?;
    Ok(Some(sequence))
}

fn sequence_i64(expr: &Expr, config: &LanguageState) -> Result<i64, DbError> {
    let mut binder = Binder::new(&[], config, trixdb_frontend_support::bind::BindLayout::empty());
    let bound = binder.bind(expr, &Scope::default())?;
    match bound.eval(&trixdb_core::Row::new(Vec::new()))? {
        trixdb_core::Value::Int64(value) => Ok(value),
        other => Err(DbError::TypeMismatch(format!(
            "sequence option must be an integer, got {other:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Oracle DDL extensions: ALTER TABLE, ALTER SEQUENCE, COMMENT ON, SYNONYMS
// ---------------------------------------------------------------------------

/// Truncate rows from an `ON COMMIT DELETE ROWS` global temporary table.
pub fn purge_temporary_table_rows(
    txn: &mut Transaction,
    catalog: &CatalogState,
    table: &TableDef,
) -> Result<u64, DbError> {
    if !matches!(
        catalog.temporary_scope(table.id),
        Some(TempTableScope::DeleteRows)
    ) {
        return Ok(0);
    }
    let (row_start, row_end) = key_codec::table_range(table.id);
    let mut affected = 0u64;
    for (row_key, encoded) in txn.scan(0, &row_start, &row_end)? {
        let row = key_codec::decode_row(&encoded)?;
        delete_row_and_indexes(txn, table, 0, row_key, &row)?;
        affected += 1;
    }
    catalog.statistics().invalidate(table.id);
    Ok(affected)
}

pub fn alter_sequence(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    name_object: &ObjectName,
    options: &[AlterSequenceOption],
) -> Result<SequenceDef, DbError> {
    if !config.semantics().sequences {
        return Err(DbError::Unsupported(
            "sequences are Oracle-only syntax in this project subset".into(),
        ));
    }
    if options.is_empty() {
        return Err(DbError::Syntax("ALTER SEQUENCE requires at least one option".into()));
    }
    let parts = object_name_parts(name_object, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    let existing = catalog
        .sequence(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
    let mut seq = existing.as_ref().clone();
    for option in options {
        match option {
            AlterSequenceOption::IncrementBy(inc) => {
                if *inc == 0 {
                    return Err(DbError::Sequence {
                        name: seq.name.clone(),
                        fault: SequenceFault::IncrementZero,
                    });
                }
                seq.increment = *inc;
            }
            AlterSequenceOption::MinValue(Some(v)) => seq.min_value = Some(*v),
            AlterSequenceOption::MinValue(None) => {
                seq.min_value = Some(if seq.increment > 0 { 1 } else { i64::MIN + 1 });
            }
            AlterSequenceOption::MaxValue(Some(v)) => seq.max_value = Some(*v),
            AlterSequenceOption::MaxValue(None) => {
                seq.max_value = Some(if seq.increment > 0 { i64::MAX } else { -1 });
            }
            AlterSequenceOption::Cycle(c) => seq.cycle = *c,
            AlterSequenceOption::Cache(Some(c)) => {
                if *c <= 1 {
                    // Oracle requires CACHE > 1 when CACHE is explicitly given;
                    // CACHE 0 / negative fails with ORA-04010.
                    if *c <= 0 {
                        return Err(DbError::Sequence {
                            name: seq.name.clone(),
                            fault: SequenceFault::CacheTooSmall,
                        });
                    }
                }
            }
            AlterSequenceOption::Cache(None) | AlterSequenceOption::Order(_) => {}
        }
    }
    if let (Some(min), Some(max)) = (seq.min_value, seq.max_value)
        && min > max
    {
        return Err(DbError::Sequence {
            name: seq.name.clone(),
            fault: SequenceFault::MinExceedsMax,
        });
    }
    if let Some(current) = read_sequence_state(txn, seq.id)? {
        if let Some(min) = seq.min_value
            && current < min
        {
            return Err(DbError::Sequence {
                name: seq.name.clone(),
                fault: SequenceFault::MinAboveCurrent { min, current },
            });
        }
        if let Some(max) = seq.max_value
            && current > max
        {
            return Err(DbError::Sequence {
                name: seq.name.clone(),
                fault: SequenceFault::MaxBelowCurrent { max, current },
            });
        }
    }
    persist_sequence(txn, &seq)?;
    Ok(seq)
}

pub fn comment_on_table(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    target: &ObjectName,
    comment: Option<&str>,
) -> Result<(), DbError> {
    let parts = object_name_parts(target, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    if catalog.table(&schema, &name).is_none() && catalog.view(&schema, &name).is_none() {
        return Err(DbError::TableNotFound(format!("{schema}.{name}")));
    }
    persist_table_comment(txn, &schema, &name, comment.unwrap_or(""))?;
    Ok(())
}

pub fn comment_on_column(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    target: &ObjectName,
    comment: Option<&str>,
) -> Result<(), DbError> {
    let parts = object_name_parts(target, config)?;
    let (schema, table_name, col_name) = match parts.as_slice() {
        [table, column] => (config.schema.clone(), table.clone(), column.clone()),
        [schema, table, column] => (schema.clone(), table.clone(), column.clone()),
        _ => {
            return Err(DbError::Syntax(
                "COMMENT ON COLUMN requires table.column or schema.table.column".into(),
            ));
        }
    };
    let col_exists = if let Some(table) = catalog.table(&schema, &table_name) {
        table
            .column_index(&col_name)
            .is_some_and(|idx| !table.columns[idx].hidden)
    } else if let Some(view) = catalog.view(&schema, &table_name) {
        view.columns.iter().any(|c| c.name == col_name && !c.hidden)
    } else {
        return Err(DbError::TableNotFound(format!("{schema}.{table_name}")));
    };
    if !col_exists {
        return Err(DbError::ColumnNotFound(format!(
            "{schema}.{table_name}.{col_name}"
        )));
    }
    persist_column_comment(txn, &schema, &table_name, &col_name, comment.unwrap_or(""))?;
    Ok(())
}

/// Dispatch `sqlparser::ast::Statement::Comment` for `TABLE` and `COLUMN`.
pub fn execute_comment(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    object_type: &CommentObject,
    object_name: &ObjectName,
    comment: Option<&str>,
) -> Result<(), DbError> {
    match object_type {
        CommentObject::Table => comment_on_table(txn, catalog, config, object_name, comment),
        CommentObject::Column => comment_on_column(txn, catalog, config, object_name, comment),
        other => Err(DbError::Unsupported(format!(
            "COMMENT ON {other} is not supported"
        ))),
    }
}

pub fn create_synonym(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    or_replace: bool,
    public: bool,
    name_object: &ObjectName,
    target_object: &ObjectName,
) -> Result<SynonymDef, DbError> {
    let parts = object_name_parts(name_object, config)?;
    let (schema, name) = if public {
        match parts.as_slice() {
            [name] => ("PUBLIC".to_string(), name.clone()),
            [schema, name] if schema == "PUBLIC" => ("PUBLIC".to_string(), name.clone()),
            _ => {
                return Err(DbError::Syntax(
                    "PUBLIC synonym name cannot have a non-PUBLIC schema qualifier".into(),
                ));
            }
        }
    } else {
        resolve_schema_name(&parts, config)
    };
    if !public
        && (catalog.table(&schema, &name).is_some() || catalog.view(&schema, &name).is_some())
    {
        return Err(DbError::TableAlreadyExists(format!(
            "object {schema}.{name} already exists"
        )));
    }
    if !or_replace && catalog.synonym(&schema, &name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "synonym {schema}.{name}"
        )));
    }
    let target_parts = object_name_parts(target_object, config)?;
    let (target_schema, target_name) = resolve_schema_name(&target_parts, config);
    let synonym = SynonymDef {
        schema: schema.clone(),
        name,
        target_schema,
        target_name,
        definition_version: 0,
    };
    ensure_namespace_in_txn(txn, &schema)?;
    persist_synonym(txn, &synonym)?;
    Ok(synonym)
}

pub fn drop_synonym(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    public: bool,
    if_exists: bool,
    name_object: &ObjectName,
    _force: bool,
) -> Result<(), DbError> {
    let parts = object_name_parts(name_object, config)?;
    let (schema, name) = if public {
        match parts.as_slice() {
            [name] => ("PUBLIC".to_string(), name.clone()),
            [schema, name] if schema == "PUBLIC" => ("PUBLIC".to_string(), name.clone()),
            _ => {
                return Err(DbError::Syntax(
                    "PUBLIC synonym name cannot have a non-PUBLIC schema qualifier".into(),
                ));
            }
        }
    } else {
        resolve_schema_name(&parts, config)
    };
    if catalog.synonym(&schema, &name).is_none() {
        if if_exists {
            return Ok(());
        }
        return Err(DbError::DropTargetMissing { kind: if public { ObjectKind::PublicSynonym } else { ObjectKind::Synonym }, name: format!("{schema}.{name}") });
    }
    delete_synonym_catalog_entry(txn, &schema, &name);
    Ok(())
}

// ---------------------------------------------------------------------------
// ALTER TABLE execution (shared between sqlparser AST and Oracle extensions)
// ---------------------------------------------------------------------------

/// Execute `sqlparser::ast::AlterTable`.
pub fn alter_table(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    alter: &AlterTable,
    source: &str,
) -> Result<Vec<u64>, DbError> {
    if alter.operations.is_empty() {
        return Err(DbError::Syntax("ALTER TABLE requires an operation".into()));
    }
    let mut dropped_partitions = Vec::new();
    let mut table_state: Option<(TableDef, TableExtras)> = None;

    for op in &alter.operations {
        match op {
            AlterTableOperation::DropPartitions {
                partitions,
                if_exists,
            } => {
                if alter.operations.len() != 1 {
                    return Err(DbError::Unsupported(
                        "ALTER TABLE supports one partition operation at a time".into(),
                    ));
                }
                return drop_table_partitions(
                    txn,
                    catalog,
                    config,
                    &alter.name,
                    partitions,
                    *if_exists,
                );
            }
            _ => {
                if table_state.is_none() {
                    let parts = object_name_parts(&alter.name, config)?;
                    let (schema, name) = resolve_schema_name(&parts, config);
                    let table = catalog
                        .table(&schema, &name)
                        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?
                        .as_ref()
                        .clone();
                    let extras = catalog
                        .table_extras(table.id)
                        .cloned()
                        .unwrap_or_default();
                    table_state = Some((table, extras));
                }
            }
        }
    }

    let (mut table, mut extras) = table_state.expect("checked non-empty");
    let mut modified_table = false;
    for op in &alter.operations {
        match op {
            AlterTableOperation::AddColumn {
                if_not_exists,
                column_def,
                ..
            } => {
                let col_name = normalize_ident(&column_def.name, config.dialect);
                if *if_not_exists
                    && table
                        .column_index(&col_name)
                        .is_some_and(|idx| !table.columns[idx].hidden)
                {
                    continue;
                }
                alter_add_columns(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    &[(column_def.clone(), false)],
                    source,
                )?;
                modified_table = true;
            }
            AlterTableOperation::AddConstraint {
                constraint,
                not_valid,
            } => {
                if *not_valid {
                    return Err(DbError::Unsupported(
                        "NOT VALID constraints are not supported".into(),
                    ));
                }
                alter_add_constraints(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    std::slice::from_ref(constraint),
                    source,
                )?;
                modified_table = true;
            }
            AlterTableOperation::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => {
                let cascade = matches!(
                    drop_behavior,
                    Some(sqlparser::ast::DropBehavior::Cascade)
                );
                let parts_dropped = alter_drop_columns(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    column_names,
                    *if_exists,
                    cascade,
                )?;
                dropped_partitions.extend(parts_dropped);
                modified_table = true;
            }
            AlterTableOperation::DropConstraint {
                if_exists,
                name,
                drop_behavior,
            } => {
                let cascade = matches!(
                    drop_behavior,
                    Some(sqlparser::ast::DropBehavior::Cascade)
                );
                let cname = normalize_ident(name, config.dialect);
                alter_drop_constraint(
                    txn,
                    storage,
                    catalog,
                    &mut table,
                    &cname,
                    *if_exists,
                    cascade,
                )?;
                modified_table = true;
            }
            AlterTableOperation::DropPrimaryKey { drop_behavior } => {
                let cascade = matches!(
                    drop_behavior,
                    Some(sqlparser::ast::DropBehavior::Cascade)
                );
                let pk_name = table
                    .indexes
                    .iter()
                    .find(|i| i.constraint == Some(ConstraintProvenance::PrimaryKey))
                    .map(|i| i.name.clone())
                    .ok_or_else(|| DbError::ConstraintMissing { name: None, action: ConstraintAction::Drop })?;
                alter_drop_constraint(txn, storage, catalog, &mut table, &pk_name, false, cascade)?;
                modified_table = true;
            }
            AlterTableOperation::DropForeignKey { name, drop_behavior } => {
                let cascade = matches!(
                    drop_behavior,
                    Some(sqlparser::ast::DropBehavior::Cascade)
                );
                let cname = normalize_ident(name, config.dialect);
                alter_drop_constraint(txn, storage, catalog, &mut table, &cname, false, cascade)?;
                modified_table = true;
            }
            AlterTableOperation::ModifyColumn {
                col_name,
                data_type,
                options,
                ..
            } => {
                let m = OracleModifyColumn {
                    name: col_name.clone(),
                    data_type: Some(data_type.clone()),
                    options: options
                        .iter()
                        .cloned()
                        .map(|option| ColumnOptionDef { name: None, option })
                        .collect(),
                    default_on_null: false,
                };
                alter_modify_columns(
                    txn,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    &[m],
                    source,
                )?;
                modified_table = true;
            }
            AlterTableOperation::AlterColumn { column_name, op } => {
                alter_column_op(txn, catalog, config, &mut table, &mut extras, column_name, op, source)?;
                modified_table = true;
            }
            AlterTableOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => {
                alter_rename_column(
                    txn,
                    config,
                    &mut table,
                    &mut extras,
                    old_column_name,
                    new_column_name,
                )?;
                modified_table = true;
            }
            AlterTableOperation::RenameTable { table_name } => {
                let target_name = match table_name {
                    RenameTableNameKind::To(name) | RenameTableNameKind::As(name) => name,
                };
                alter_rename_table(txn, catalog, config, &mut table, target_name)?;
                modified_table = true;
            }
            AlterTableOperation::ValidateConstraint { name } => {
                let cname = normalize_ident(name, config.dialect);
                if !constraint_exists(&table, &cname) {
                    return Err(DbError::ConstraintMissing { name: Some(cname.to_string()), action: ConstraintAction::Validate });
                }
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported ALTER TABLE operation `{other}`"
                )));
            }
        }
    }
    if modified_table {
        persist_table(txn, &table)?;
        persist_table_extras(txn, &table.schema, table.id, &extras)?;
    }
    Ok(dropped_partitions)
}

/// Execute an [`OracleAlterTable`] parsed by [`parse_oracle_ddl_statement`].
pub fn alter_table_oracle(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    alter: &OracleAlterTable,
    source: &str,
) -> Result<Vec<u64>, DbError> {
    if alter.operations.is_empty() {
        return Err(DbError::Syntax("ALTER TABLE requires an operation".into()));
    }
    let parts = object_name_parts(&alter.table_name, config)?;
    let (schema, name) = resolve_schema_name(&parts, config);
    let mut table = catalog
        .table(&schema, &name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?
        .as_ref()
        .clone();
    let mut extras = catalog.table_extras(table.id).cloned().unwrap_or_default();
    let mut dropped_partitions = Vec::new();
    for op in &alter.operations {
        match op {
            OracleAlterTableOp::AddColumn {
                column,
                default_on_null,
            } => {
                alter_add_columns(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    &[(column.clone(), *default_on_null)],
                    source,
                )?;
            }
            OracleAlterTableOp::AddConstraint(constraint) => {
                alter_add_constraints(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    std::slice::from_ref(constraint),
                    source,
                )?;
            }
            OracleAlterTableOp::ModifyColumns(cols) => {
                alter_modify_columns(txn, catalog, config, &mut table, &mut extras, cols, source)?;
            }
            OracleAlterTableOp::DropColumns { columns, cascade } => {
                let parts = alter_drop_columns(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    columns,
                    false,
                    *cascade,
                )?;
                dropped_partitions.extend(parts);
            }
            OracleAlterTableOp::SetUnusedColumns { columns, cascade } => {
                alter_set_unused_columns(
                    txn,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    columns,
                    *cascade,
                )?;
            }
        }
    }
    persist_table(txn, &table)?;
    persist_table_extras(txn, &table.schema, table.id, &extras)?;
    Ok(dropped_partitions)
}

fn table_partitions_for_alter(
    txn: &Transaction,
    table: &TableDef,
) -> Result<Vec<PartitionMeta>, DbError> {
    if table.partition.is_some() {
        scan_partitions(txn, table.id)
    } else {
        Ok(vec![PartitionMeta {
            id: 0,
            name: "P0".into(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }])
    }
}

/// Partition id, row key and decoded cells of one stored row.
type RawRow = (u64, Vec<u8>, Vec<Value>);

fn scan_all_table_rows_raw(
    txn: &Transaction,
    table: &TableDef,
) -> Result<Vec<RawRow>, DbError> {
    let partitions = table_partitions_for_alter(txn, table)?;
    let (row_start, row_end) = key_codec::table_range(table.id);
    let mut out = Vec::new();
    for part in partitions {
        for (key, encoded) in txn.scan(part.id, &row_start, &row_end)? {
            let row = key_codec::decode_row(&encoded)?;
            out.push((part.id, key, row));
        }
    }
    Ok(out)
}

fn table_has_any_rows(txn: &Transaction, table: &TableDef) -> Result<bool, DbError> {
    let partitions = table_partitions_for_alter(txn, table)?;
    let (row_start, row_end) = key_codec::table_range(table.id);
    for part in partitions {
        if !txn.scan(part.id, &row_start, &row_end)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn eval_default_for_existing_row(
    storage: &Storage,
    catalog: &CatalogState,
    table: &TableDef,
    default_sql: Option<&str>,
    creation: &crate::config::CreationContext,
    target_column: &ColumnDef,
    currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<Value, DbError> {
    let Some(sql) = default_sql else {
        return Ok(Value::Null);
    };
    let creation_config = creation.binding_config();
    let expr = crate::dml::parse_default_expr(sql, &creation_config)?;
    let mut binder = Binder::new(&[], &creation_config, trixdb_frontend_support::bind::BindLayout::empty());
    binder.allow_sequence_refs = true;
    let bound = binder.bind(&expr, &Scope::default())?;
    let resolved = crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?;
    let materialized =
        crate::seqproj::allocate_for_row_exprs(storage, catalog, &resolved, currval)?;
    let val = materialized[0].eval(&Row::new(Vec::new()))?;
    crate::values::coerce_column(val, target_column)
}

fn shift_slots_for_insert(table: &mut TableDef, insert_pos: usize) {
    for slot in &mut table.primary_key {
        if *slot >= insert_pos {
            *slot += 1;
        }
    }
    for index in &mut table.indexes {
        for col in &mut index.columns {
            if col.column_idx >= insert_pos {
                col.column_idx += 1;
            }
        }
    }
    for fk in &mut table.foreign_keys {
        for slot in &mut fk.columns {
            if *slot >= insert_pos {
                *slot += 1;
            }
        }
    }
    if let Some(spec) = &mut table.partition
        && spec.column_idx >= insert_pos
    {
        spec.column_idx += 1;
    }
}

fn alter_add_columns(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    items: &[(AstColumnDef, bool)],
    source: &str,
) -> Result<(), DbError> {
    for (ast_col, default_on_null) in items {
        let col_name = normalize_ident(&ast_col.name, config.dialect);
        if table
            .column_index(&col_name)
            .is_some_and(|idx| !table.columns[idx].hidden)
        {
            return Err(DbError::ColumnAlreadyExists(col_name.to_string()));
        }
        let data_type = crate::dialect::Frontend::for_dialect(config.dialect).data_type(&ast_col.data_type)?;
        let mut nullable = true;
        let mut default_sql = None;
        let mut pk_name: Option<Option<String>> = None;
        let mut unique_name: Option<Option<String>> = None;
        let mut inline_checks: Vec<(Option<String>, sqlparser::ast::CheckConstraint)> = Vec::new();
        let mut inline_fks: Vec<(Option<String>, sqlparser::ast::ForeignKeyConstraint)> =
            Vec::new();
        let mut identity_spec: Option<(IdentityGeneration, Vec<SequenceOptions>)> = None;
        let mut virtual_expr: Option<Expr> = None;

        for option_def in &ast_col.options {
            match &option_def.option {
                ColumnOption::Null => nullable = true,
                ColumnOption::NotNull => nullable = false,
                ColumnOption::Default(expr) => {
                    let serialized = expr.to_string();
                    if serialized.contains('\u{1}') {
                        return Err(DbError::Unsupported(
                            "parameters are not supported in stored column defaults".into(),
                        ));
                    }
                    default_sql = Some(crate::stored_text::expression(
                        source,
                        Some(&ast_col.name.value),
                        expr,
                        config,
                    ));
                }
                ColumnOption::PrimaryKey(pk) => {
                    check_characteristics(pk.characteristics.as_ref())?;
                    nullable = false;
                    pk_name = Some(
                        option_def
                            .name
                            .as_ref()
                            .map(|n| normalize_ident(n, config.dialect)),
                    );
                }
                ColumnOption::Unique(uq) => {
                    check_characteristics(uq.characteristics.as_ref())?;
                    let cname = option_def
                        .name
                        .as_ref()
                        .or(uq.name.as_ref())
                        .or(uq.index_name.as_ref())
                        .map(|n| normalize_ident(n, config.dialect));
                    unique_name = Some(cname);
                }
                ColumnOption::Check(chk) => {
                    let cname = option_def
                        .name
                        .as_ref()
                        .or(chk.name.as_ref())
                        .map(|n| normalize_ident(n, config.dialect));
                    inline_checks.push((cname, chk.clone()));
                }
                ColumnOption::ForeignKey(fk) => {
                    let cname = option_def
                        .name
                        .as_ref()
                        .or(fk.name.as_ref())
                        .map(|n| normalize_ident(n, config.dialect));
                    inline_fks.push((cname, fk.clone()));
                }
                ColumnOption::Generated {
                    generated_as,
                    sequence_options,
                    generation_expr,
                    generation_expr_mode,
                    ..
                } => {
                    if let Some(expr) = generation_expr {
                        if matches!(generation_expr_mode, Some(GeneratedExpressionMode::Stored)) {
                            return Err(DbError::Unsupported(
                                "STORED generated columns are not supported; use VIRTUAL".into(),
                            ));
                        }
                        virtual_expr = Some(expr.clone());
                    } else {
                        if !matches!(data_type, DataType::Decimal { .. } | DataType::Int64) {
                            return Err(DbError::TypeMismatch(
                                "identity column must have a numeric data type".into(),
                            ));
                        }
                        let generation = match generated_as {
                            GeneratedAs::Always => IdentityGeneration::Always,
                            GeneratedAs::ByDefault => IdentityGeneration::ByDefault,
                            GeneratedAs::ExpStored => {
                                return Err(DbError::Unsupported(
                                    "unsupported GENERATED identity mode".into(),
                                ));
                            }
                        };
                        nullable = false;
                        identity_spec =
                            Some((generation, sequence_options.clone().unwrap_or_default()));
                    }
                }
                ColumnOption::Comment(_) | ColumnOption::DialectSpecific(_) => {}
                other => {
                    return Err(DbError::Unsupported(format!(
                        "column option `{other}` is not supported"
                    )));
                }
            }
        }

        let has_rows = table_has_any_rows(txn, table)?;
        if !nullable && default_sql.is_none() && identity_spec.is_none() && virtual_expr.is_none()
            && has_rows
        {
            return Err(raise::mandatory_column_needs_empty_table());
        }

        // Insert visible columns before trailing hidden `_ROWID` if present.
        let insert_pos = if table
            .columns
            .last()
            .is_some_and(|c| c.hidden && c.name == "_ROWID")
        {
            table.columns.len() - 1
        } else {
            table.columns.len()
        };

        if let Some((generation, seq_opts)) = identity_spec {
            let seq_name = format!("ISEQ$$_{}_{}", table.id, insert_pos);
            let seq = build_sequence_def(
                storage,
                table.schema.clone(),
                seq_name.clone(),
                &seq_opts,
                config,
            )?;
            persist_sequence(txn, &seq)?;
            default_sql = Some(format!("\"{}\".\"{}\".NEXTVAL", table.schema, seq_name));
            extras
                .columns
                .entry(col_name.clone())
                .or_default()
                .identity = Some(IdentityDef {
                generation,
                sequence_schema: table.schema.clone(),
                sequence_name: seq_name,
            });
        }
        if *default_on_null {
            extras
                .columns
                .entry(col_name.clone())
                .or_default()
                .default_on_null = true;
        }
        if let Some(expr) = &virtual_expr {
            validate_virtual_expr(expr, &table.scope(None), config)?;
            let column_extras = extras.columns.entry(col_name.clone()).or_default();
            column_extras.generated_expr_sql = Some(crate::stored_text::expression(
                source,
                Some(&ast_col.name.value),
                expr,
                config,
            ));
            column_extras.generated_creation =
                Some(crate::config::CreationContext::capture(config));
        }

        shift_slots_for_insert(table, insert_pos);
        let mut new_col = ColumnDef::visible(col_name.clone(), data_type, nullable)?;
        new_col.spelling = crate::ident::raw_spelling(&ast_col.name);
        if config.semantics().keeps_declared_types {
            new_col.set_declared(
                crate::mysql_type::declared_type(&ast_col.data_type).unwrap_or_default(),
            )?;
        }
        new_col.default_sql = default_sql;
        if new_col.default_sql.is_some() {
            new_col.default_creation =
                Some(crate::config::CreationContext::capture(config));
        }
        table.columns.insert(insert_pos, new_col);

        if has_rows {
            let rows = scan_all_table_rows_raw(txn, table)?;
            let mut currval = crate::seqproj::SequenceCurrval::new();
            let virtual_bound = if let Some(expr) = &virtual_expr {
                let mut binder =
                    Binder::new(&[], config, trixdb_frontend_support::bind::BindLayout::empty());
                Some(binder.bind(expr, &table.scope(None))?)
            } else {
                None
            };
            for (part_id, row_key, mut values) in rows {
                let val = if let Some(bound) = &virtual_bound {
                    let mut padded = values.clone();
                    padded.insert(insert_pos, Value::Null);
                    let eval_val = bound.eval(&Row::new(padded))?;
                    crate::values::coerce_column(eval_val, &table.columns[insert_pos])?
                } else {
                    eval_default_for_existing_row(
                        storage,
                        catalog,
                        table,
                        table.columns[insert_pos].default_sql.as_deref(),
                        table.columns[insert_pos]
                            .default_creation
                            .as_ref()
                            .unwrap_or(&table.creation),
                        &table.columns[insert_pos],
                        &mut currval,
                    )?
                };
                values.insert(insert_pos, val);
                trixdb_executor::rewrite_visible_payload(txn, part_id, row_key, &values)?;
            }
        }

        // Apply any inline constraints declared on the new column.
        if let Some(cname) = pk_name {
            let constraint = TableConstraint::PrimaryKey(sqlparser::ast::PrimaryKeyConstraint {
                name: cname.map(Ident::new),
                index_name: None,
                index_type: None,
                columns: vec![IndexColumn {
                    column: sqlparser::ast::OrderByExpr {
                        expr: Expr::Identifier(ast_col.name.clone()),
                        options: sqlparser::ast::OrderByOptions {
                            asc: None,
                            nulls_first: None,
                        },
                        with_fill: None,
                    },
                    operator_class: None,
                }],
                index_options: vec![],
                characteristics: None,
            });
            alter_add_constraints(txn, storage, catalog, config, table, &[constraint], source)?;
        }
        if let Some(cname) = unique_name {
            let constraint = TableConstraint::Unique(sqlparser::ast::UniqueConstraint {
                name: cname.map(Ident::new),
                index_name: None,
                index_type_display: sqlparser::ast::KeyOrIndexDisplay::None,
                index_type: None,
                columns: vec![IndexColumn {
                    column: sqlparser::ast::OrderByExpr {
                        expr: Expr::Identifier(ast_col.name.clone()),
                        options: sqlparser::ast::OrderByOptions {
                            asc: None,
                            nulls_first: None,
                        },
                        with_fill: None,
                    },
                    operator_class: None,
                }],
                index_options: vec![],
                characteristics: None,
                nulls_distinct: sqlparser::ast::NullsDistinctOption::None,
            });
            alter_add_constraints(txn, storage, catalog, config, table, &[constraint], source)?;
        }
        for (cname, mut chk) in inline_checks {
            chk.name = cname.map(Ident::new);
            alter_add_constraints(
                txn,
                storage,
                catalog,
                config,
                table,
                &[TableConstraint::Check(chk)],
                source,
            )?;
        }
        for (cname, mut fk) in inline_fks {
            fk.name = cname.map(Ident::new);
            fk.columns = vec![ast_col.name.clone()];
            alter_add_constraints(
                txn,
                storage,
                catalog,
                config,
                table,
                &[TableConstraint::ForeignKey(fk)],
                source,
            )?;
        }
    }
    Ok(())
}

fn constraint_exists(table: &TableDef, name: &str) -> bool {
    table
        .indexes
        .iter()
        .any(|i| i.constraint.is_some() && i.name == name)
        || table.checks.iter().any(|c| c.name == name)
        || table.foreign_keys.iter().any(|f| f.name == name)
}

fn program_unit_object_kind(kind: crate::catalog::ProgramUnitKind) -> ObjectKind {
    use crate::catalog::ProgramUnitKind;
    match kind {
        ProgramUnitKind::Procedure => ObjectKind::Procedure,
        ProgramUnitKind::Function => ObjectKind::Function,
        ProgramUnitKind::PackageSpec => ObjectKind::Package,
        ProgramUnitKind::PackageBody => ObjectKind::PackageBody,
        ProgramUnitKind::Trigger => ObjectKind::Trigger,
    }
}

fn ensure_constraint_name_available(
    table: &TableDef,
    catalog: &CatalogState,
    name: &str,
) -> Result<(), DbError> {
    if constraint_exists(table, name)
        || table.indexes.iter().any(|i| i.name == name)
    {
        return Err(DbError::ConstraintNameInUse(name.to_string()));
    }
    for other in catalog.tables().filter(|t| t.schema == table.schema && t.id != table.id) {
        if constraint_exists(other, name) || other.indexes.iter().any(|i| i.name == name) {
            return Err(DbError::ConstraintNameInUse(name.to_string()));
        }
    }
    Ok(())
}

fn rebuild_rows_and_indexes_for_new_pk(
    txn: &mut Transaction,
    catalog: &CatalogState,
    old_table: &TableDef,
    new_table: &TableDef,
) -> Result<(), DbError> {
    let raw_rows = scan_all_table_rows_raw(txn, old_table)?;
    for (part_id, row_key, values) in &raw_rows {
        delete_row_and_indexes(txn, old_table, *part_id, row_key.clone(), values)?;
    }
    for (part_id, _, values) in raw_rows {
        write_row_and_indexes_visible(txn, catalog, new_table, part_id, &values)?;
    }
    Ok(())
}

fn backfill_unique_index(
    txn: &mut Transaction,
    _catalog: &CatalogState,
    table: &TableDef,
    index: &IndexDef,
) -> Result<(), DbError> {
    let partitions = table_partitions_for_alter(txn, table)?;
    let rows = scan_table_rows(
        &FrozenReadView::capture(txn),
        table,
        &partitions,
        &AccessPath::Full,
        None,
        None,
        &trixdb_core::cancel::Cancel::never(),
    )?;
    let desc: Vec<bool> = index.columns.iter().map(|c| c.desc).collect();
    let mut seen = HashSet::new();
    for row in rows {
        let values = table.index_values(index, &row.values);
        let key_values = table.canonical_index(index, &values)?;
        if index.nulls.guard_required(&values) {
            let guard_key = unique_index_guard_key(table.id, index.id, &key_values);
            if !seen.insert(guard_key.clone()) {
                return Err(DbError::UniqueViolation(format!(
                    "existing rows violate unique constraint {}",
                    index.name
                ).into()));
            }
            let pk_values = table.canonical_pk(&table.pk_values(&row.values))?;
            let owner = crate::keyutil::encode_guard_owner(
                row.partition,
                0,
                &key_codec::encode_composite_key(&pk_values, &[]),
            );
            txn.put(0, guard_key, owner);
        }
        let pk_values = table.canonical_pk(&table.pk_values(&row.values))?;
        let key = key_codec::index_key(table.id, index.id, &key_values, &desc, &pk_values);
        txn.put(row.partition, key, Vec::new());
    }
    Ok(())
}

fn alter_add_constraints(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    constraints: &[TableConstraint],
    source: &str,
) -> Result<(), DbError> {
    let _ = storage;
    for constraint in constraints {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                check_characteristics(pk.characteristics.as_ref())?;
                if table
                    .indexes
                    .iter()
                    .any(|i| i.constraint == Some(ConstraintProvenance::PrimaryKey))
                {
                    return Err(DbError::PrimaryKeyExists);
                }
                let pk_cols = resolve_index_columns(&table.columns, &pk.columns, config)?;
                reject_zoned_key(&table.columns, pk_cols.iter().copied())?;
                let cname = match &pk.name {
                    Some(n) => {
                        let norm = normalize_ident(n, config.dialect);
                        ensure_constraint_name_available(table, catalog, &norm)?;
                        norm
                    }
                    None => format!("SYS_C{}_PK", table.id),
                };
                // Verify existing rows have no NULLs in the new PK columns.
                let rows = scan_all_table_rows_raw(txn, table)?;
                for (_, _, values) in &rows {
                    for &slot in &pk_cols {
                        if values.get(slot).is_none_or(Value::is_null) {
                            return Err(DbError::ColumnHasNulls {
                                column: table.columns.get(slot).map(|c| c.name.clone()),
                            });
                        }
                    }
                }
                let old_table = table.clone();
                for &slot in &pk_cols {
                    table.columns[slot].nullable = false;
                }
                let next_index_id = table.indexes.iter().map(|i| i.id).max().unwrap_or(0) + 1;
                table.primary_key = pk_cols.clone();
                table.indexes.push(IndexDef {
                    id: next_index_id,
                    name: cname,
                    columns: pk_cols
                        .iter()
                        .map(|&column_idx| IndexColumnDef {
                            column_idx,
                            desc: false,
                        })
                        .collect(),
                    unique: true,
                    kind: IndexKind::PrimaryAlias,
                    nulls: creation_null_policy(config),
                    spelling: String::new(),
                    constraint: Some(ConstraintProvenance::PrimaryKey),
                });
                if !rows.is_empty() {
                    rebuild_rows_and_indexes_for_new_pk(txn, catalog, &old_table, table)?;
                }
            }
            TableConstraint::Unique(uq) => {
                check_characteristics(uq.characteristics.as_ref())?;
                let uq_cols = resolve_index_columns(&table.columns, &uq.columns, config)?;
                reject_zoned_key(&table.columns, uq_cols.iter().copied())?;
                let cname = match uq.name.as_ref().or(uq.index_name.as_ref()) {
                    Some(n) => {
                        let norm = normalize_ident(n, config.dialect);
                        ensure_constraint_name_available(table, catalog, &norm)?;
                        norm
                    }
                    None => {
                        let ordinal = table.indexes.len();
                        format!("SYS_C{}_U{ordinal}", table.id)
                    }
                };
                let next_index_id = table.indexes.iter().map(|i| i.id).max().unwrap_or(0) + 1;
                let index = IndexDef {
                    id: next_index_id,
                    name: cname,
                    columns: uq_cols
                        .into_iter()
                        .map(|column_idx| IndexColumnDef {
                            column_idx,
                            desc: false,
                        })
                        .collect(),
                    unique: true,
                    kind: IndexKind::Secondary,
                    nulls: creation_null_policy(config),
                    spelling: String::new(),
                    constraint: Some(ConstraintProvenance::Unique),
                };
                backfill_unique_index(txn, catalog, table, &index)?;
                table.indexes.push(index);
            }
            TableConstraint::Check(chk) => {
                let cname = chk
                    .name
                    .as_ref()
                    .map(|n| normalize_ident(n, config.dialect));
                if let Some(norm) = &cname {
                    ensure_constraint_name_available(table, catalog, norm)?;
                }
                let mut temp = table.clone();
                temp.checks.clear();
                temp.foreign_keys.clear();
                crate::constraints::define(
                    &mut temp,
                    vec![Declared::Check {
                        name: cname,
                        column: None,
                        check: chk,
                    }],
                    catalog,
                    config,
                    source,
                )?;
                let mut new_check = temp.checks.remove(0);
                if chk.name.is_none() {
                    new_check.name = format!("SYS_C{}_C{}", table.id, table.checks.len());
                    temp.checks.push(new_check.clone());
                } else {
                    temp.checks.push(new_check.clone());
                }
                // Validate existing rows against the new check constraint.
                let rows = scan_all_table_rows_raw(txn, table)?;
                if !rows.is_empty() {
                    let mut stmt = crate::constraints::Statement::new(
                        catalog,
                        &temp,
                        &Default::default(),
                    )?;
                    for (_, _, values) in &rows {
                        stmt.row_written(values)?;
                    }
                }
                table.checks.push(new_check);
            }
            TableConstraint::ForeignKey(fk) => {
                let cname = fk
                    .name
                    .as_ref()
                    .map(|n| normalize_ident(n, config.dialect));
                if let Some(norm) = &cname {
                    ensure_constraint_name_available(table, catalog, norm)?;
                }
                let cols = fk
                    .columns
                    .iter()
                    .map(|ident| {
                        let col = normalize_ident(ident, config.dialect);
                        table
                            .column_index(&col)
                            .filter(|idx| !table.columns[*idx].hidden)
                            .ok_or(DbError::ColumnNotFound(col))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let mut temp = table.clone();
                temp.checks.clear();
                temp.foreign_keys.clear();
                crate::constraints::define(
                    &mut temp,
                    vec![Declared::ForeignKey {
                        name: cname,
                        columns: cols,
                        key: fk,
                    }],
                    catalog,
                    config,
                    source,
                )?;
                let mut new_fk = temp.foreign_keys.remove(0);
                if fk.name.is_none() {
                    new_fk.name = format!("SYS_C{}_F{}", table.id, table.foreign_keys.len());
                }
                temp.foreign_keys.push(new_fk.clone());
                let rows = scan_all_table_rows_raw(txn, table)?;
                if !rows.is_empty() {
                    let mut stmt = crate::constraints::Statement::new(
                        catalog,
                        &temp,
                        &Default::default(),
                    )?;
                    for (_, _, values) in &rows {
                        stmt.row_written(values)?;
                    }
                    stmt.verify_written(txn)?;
                }
                table.foreign_keys.push(new_fk);
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "table constraint `{other}` is not supported in ALTER TABLE"
                )));
            }
        }
    }
    Ok(())
}

fn alter_drop_constraint(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    table: &mut TableDef,
    name: &str,
    if_exists: bool,
    cascade: bool,
) -> Result<(), DbError> {
    if let Some(idx_pos) = table
        .indexes
        .iter()
        .position(|i| i.constraint.is_some() && i.name == name)
    {
        let index = table.indexes[idx_pos].clone();
        let referenced_cols: Vec<usize> = index.columns.iter().map(|c| c.column_idx).collect();
        for (child, fk) in referencing(catalog, table) {
            if child.id != table.id && fk.parent_columns == referenced_cols {
                if !cascade {
                    return Err(DbError::ReferencedKeyInUse {
                        target: ReferencedTarget::Key,
                        name: name.to_string(),
                        referencing: Some(child.display_spelling().to_string()),
                    });
                }
                let mut child = child.as_ref().clone();
                child
                    .foreign_keys
                    .retain(|k| k.name != fk.name);
                persist_table(txn, &child)?;
            }
        }
        if index.constraint == Some(ConstraintProvenance::PrimaryKey) {
            let old_table = table.clone();
            let raw_rows = scan_all_table_rows_raw(txn, &old_table)?;
            for (part_id, row_key, values) in &raw_rows {
                delete_row_and_indexes(txn, &old_table, *part_id, row_key.clone(), values)?;
            }
            table.indexes.remove(idx_pos);
            let rowid_slot = if let Some(pos) = table
                .columns
                .iter()
                .position(|c| c.hidden && c.name == "_ROWID")
            {
                pos
            } else {
                table.columns.push(ColumnDef::hidden_rowid());
                table.columns.len() - 1
            };
            table.primary_key = vec![rowid_slot];
            if !raw_rows.is_empty() {
                let first_rowid =
                    allocate_table_rowids(storage, table.id, raw_rows.len() as u64)?;
                for (i, (part_id, _, mut values)) in raw_rows.into_iter().enumerate() {
                    let rowid = Value::Int64(first_rowid + i as i64);
                    if rowid_slot < values.len() {
                        values[rowid_slot] = rowid;
                    } else {
                        values.push(rowid);
                    }
                    write_row_and_indexes_visible(txn, catalog, table, part_id, &values)?;
                }
            }
        } else {
            let partitions = table_partitions_for_alter(txn, table)?;
            let (start, end) = key_codec::index_range(table.id, index.id);
            for part in partitions {
                for (k, _) in txn.scan(part.id, &start, &end)? {
                    txn.delete(part.id, k);
                }
            }
            let (g_start, g_end) = unique_index_guard_range(table.id, index.id);
            for (k, _) in txn.scan(0, &g_start, &g_end)? {
                txn.delete(0, k);
            }
            table.indexes.remove(idx_pos);
        }
        return Ok(());
    }
    if let Some(pos) = table.checks.iter().position(|c| c.name == name) {
        table.checks.remove(pos);
        return Ok(());
    }
    if let Some(pos) = table.foreign_keys.iter().position(|f| f.name == name) {
        table.foreign_keys.remove(pos);
        return Ok(());
    }
    if if_exists {
        return Ok(());
    }
    Err(DbError::ConstraintMissing { name: Some(name.to_string()), action: ConstraintAction::Drop })
}

#[allow(clippy::too_many_arguments)]
fn alter_drop_columns(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    column_names: &[Ident],
    if_exists: bool,
    cascade: bool,
) -> Result<Vec<u64>, DbError> {
    let mut drop_slots = HashSet::new();
    for ident in column_names {
        let name = normalize_ident(ident, config.dialect);
        match table
            .column_index(&name)
            .filter(|idx| !table.columns[*idx].hidden)
        {
            Some(idx) => {
                drop_slots.insert(idx);
            }
            None if if_exists => {}
            None => return Err(DbError::ColumnNotFound(name)),
        }
    }
    if drop_slots.is_empty() {
        return Ok(Vec::new());
    }
    let remaining_visible = table
        .columns
        .iter()
        .enumerate()
        .filter(|(idx, c)| !c.hidden && !drop_slots.contains(idx))
        .count();
    if remaining_visible == 0 {
        return Err(DbError::CannotDropAllColumns);
    }
    if let Some(spec) = &table.partition
        && drop_slots.contains(&spec.column_idx)
    {
        return Err(DbError::Partition(
            "cannot drop partitioning key column".into(),
        ));
    }

    // Check child foreign keys referencing dropped columns.
    for (child, fk) in referencing(catalog, table) {
        if child.id == table.id {
            continue;
        }
        if fk.parent_columns.iter().any(|s| drop_slots.contains(s)) {
            if !cascade {
                let column = fk
                    .parent_columns
                    .iter()
                    .find(|s| drop_slots.contains(s))
                    .and_then(|s| table.columns.get(*s))
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                return Err(DbError::ReferencedKeyInUse {
                    target: ReferencedTarget::Column,
                    name: column,
                    referencing: Some(child.display_spelling().to_string()),
                });
            }
            let mut updated_child = child.as_ref().clone();
            updated_child.foreign_keys.retain(|k| k.name != fk.name);
            persist_table(txn, &updated_child)?;
        }
    }

    // Check multi-column constraints referencing dropped columns unless CASCADE.
    let pk_drops = table.primary_key.iter().any(|s| drop_slots.contains(s));
    if pk_drops && table.primary_key.len() > 1 && !cascade {
        return Err(raise::column_in_multicolumn_constraint());
    }
    for index in &table.indexes {
        if index.columns.iter().any(|c| drop_slots.contains(&c.column_idx))
            && index.columns.len() > 1
            && !cascade
        {
            return Err(raise::column_in_multicolumn_constraint());
        }
    }
    for fk in &table.foreign_keys {
        if fk.columns.iter().any(|s| drop_slots.contains(s)) && fk.columns.len() > 1 && !cascade {
            return Err(raise::column_in_multicolumn_constraint());
        }
    }

    // Read existing rows before modifying structure.
    let old_table = table.clone();
    let raw_rows = scan_all_table_rows_raw(txn, &old_table)?;
    for (part_id, row_key, values) in &raw_rows {
        delete_row_and_indexes(txn, &old_table, *part_id, row_key.clone(), values)?;
    }

    // Drop indexes referencing any dropped column.
    table
        .indexes
        .retain(|idx| !idx.columns.iter().any(|c| drop_slots.contains(&c.column_idx)));
    table
        .foreign_keys
        .retain(|fk| !fk.columns.iter().any(|s| drop_slots.contains(s)));
    // Drop checks mentioning dropped column names.
    let dropped_names: Vec<String> = drop_slots
        .iter()
        .map(|&i| old_table.columns[i].name.clone())
        .collect();
    table.checks.retain(|chk| {
        let upper = chk.expr_sql.to_uppercase();
        !dropped_names.iter().any(|n| upper.contains(n))
    });

    // Clean up extras, comments, and identity sequences for dropped columns.
    for col_name in &dropped_names {
        delete_column_comment(txn, &table.schema, &table.name, col_name);
        if let Some(col_ext) = extras.columns.remove(col_name)
            && let Some(identity) = col_ext.identity
            && let Some(seq) =
                catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
        {
            delete_sequence_catalog_entry(txn, &seq);
        }
    }

    // Build old -> new slot mapping and compact `table.columns`.
    let mut old_to_new: Vec<Option<usize>> = Vec::with_capacity(table.columns.len());
    let mut new_columns = Vec::with_capacity(table.columns.len());
    for (old_idx, col) in table.columns.iter().enumerate() {
        if drop_slots.contains(&old_idx) {
            old_to_new.push(None);
        } else {
            old_to_new.push(Some(new_columns.len()));
            new_columns.push(col.clone());
        }
    }
    table.columns = new_columns;

    if pk_drops {
        let rowid_slot = if let Some(pos) = table
            .columns
            .iter()
            .position(|c| c.hidden && c.name == "_ROWID")
        {
            pos
        } else {
            table.columns.push(ColumnDef::hidden_rowid());
            table.columns.len() - 1
        };
        table.primary_key = vec![rowid_slot];
    } else {
        table.primary_key = table
            .primary_key
            .iter()
            .filter_map(|&s| old_to_new[s])
            .collect();
    }
    for index in &mut table.indexes {
        for c in &mut index.columns {
            c.column_idx = old_to_new[c.column_idx].expect("index column survived");
        }
    }
    for fk in &mut table.foreign_keys {
        for s in &mut fk.columns {
            *s = old_to_new[*s].expect("fk column survived");
        }
    }
    if let Some(spec) = &mut table.partition {
        spec.column_idx = old_to_new[spec.column_idx].expect("partition column survived");
    }

    // Remap `parent_columns` on surviving child foreign keys.
    for (child, _) in referencing(catalog, &old_table) {
        if child.id == table.id {
            continue;
        }
        let mut updated_child = child.as_ref().clone();
        let mut changed = false;
        for fk in &mut updated_child.foreign_keys {
            if fk.parent_schema == table.schema && fk.parent_table == table.name {
                for pslot in &mut fk.parent_columns {
                    if let Some(Some(mapped)) = old_to_new.get(*pslot)
                        && *mapped != *pslot
                    {
                        *pslot = *mapped;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            persist_table(txn, &updated_child)?;
        }
    }

    // Rewrite surviving row payloads (with new rowids if PK reverted to _ROWID).
    if !raw_rows.is_empty() {
        let first_rowid = if pk_drops {
            Some(allocate_table_rowids(
                storage,
                table.id,
                raw_rows.len() as u64,
            )?)
        } else {
            None
        };
        for (row_num, (part_id, _, values)) in raw_rows.into_iter().enumerate() {
            let mut new_values = Vec::with_capacity(table.columns.len());
            for (old_idx, val) in values.into_iter().enumerate() {
                if old_to_new[old_idx].is_some() {
                    new_values.push(val);
                }
            }
            if let Some(first) = first_rowid {
                let rowid = Value::Int64(first + row_num as i64);
                let rowid_slot = table.primary_key[0];
                if rowid_slot < new_values.len() {
                    new_values[rowid_slot] = rowid;
                } else {
                    new_values.push(rowid);
                }
            }
            write_row_and_indexes_visible(txn, catalog, table, part_id, &new_values)?;
        }
    }
    Ok(Vec::new())
}

fn alter_set_unused_columns(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    column_names: &[Ident],
    cascade: bool,
) -> Result<(), DbError> {
    let mut slots = Vec::new();
    for ident in column_names {
        let name = normalize_ident(ident, config.dialect);
        let idx = table
            .column_index(&name)
            .filter(|i| !table.columns[*i].hidden)
            .ok_or(DbError::ColumnNotFound(name))?;
        slots.push(idx);
    }
    let remaining_visible = table
        .columns
        .iter()
        .enumerate()
        .filter(|(idx, c)| !c.hidden && !slots.contains(idx))
        .count();
    if remaining_visible == 0 {
        return Err(DbError::CannotDropAllColumns);
    }
    for &idx in &slots {
        if table.primary_key.contains(&idx) {
            return Err(raise::set_unused_primary_key_column());
        }
        if table.partition.as_ref().is_some_and(|p| p.column_idx == idx) {
            return Err(DbError::Partition(
                "cannot set unused partitioning key column".into(),
            ));
        }
        for (child, fk) in referencing(catalog, table) {
            if child.id != table.id && fk.parent_columns.contains(&idx) {
                if !cascade {
                    return Err(DbError::ReferencedKeyInUse {
                        target: ReferencedTarget::Column,
                        name: table.columns[idx].name.clone(),
                        referencing: Some(child.display_spelling().to_string()),
                    });
                }
                let mut updated_child = child.as_ref().clone();
                updated_child.foreign_keys.retain(|k| k.name != fk.name);
                persist_table(txn, &updated_child)?;
            }
        }
        // Drop any secondary indexes touching this unused column.
        let mut drop_idx_ids = Vec::new();
        for index in &table.indexes {
            if index.columns.iter().any(|c| c.column_idx == idx) {
                drop_idx_ids.push(index.id);
            }
        }
        for index_id in drop_idx_ids {
            if let Some(index) = table.indexes.iter().find(|i| i.id == index_id).cloned() {
                let partitions = table_partitions_for_alter(txn, table)?;
                let (start, end) = key_codec::index_range(table.id, index.id);
                for part in partitions {
                    for (k, _) in txn.scan(part.id, &start, &end)? {
                        txn.delete(part.id, k);
                    }
                }
                let (gs, ge) = unique_index_guard_range(table.id, index.id);
                for (k, _) in txn.scan(0, &gs, &ge)? {
                    txn.delete(0, k);
                }
                table.indexes.retain(|i| i.id != index_id);
            }
        }
        table
            .foreign_keys
            .retain(|fk| !fk.columns.contains(&idx));
        let old_name = table.columns[idx].name.clone();
        delete_column_comment(txn, &table.schema, &table.name, &old_name);
        if let Some(col_ext) = extras.columns.remove(&old_name)
            && let Some(identity) = col_ext.identity
            && let Some(seq) =
                catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
        {
            delete_sequence_catalog_entry(txn, &seq);
        }
        let col = &mut table.columns[idx];
        col.hidden = true;
        col.nullable = true;
        col.default_sql = None;
        col.default_creation = None;
        col.spelling.clear();
        col.name = format!("SYS_C{}_UNUSED_{idx}", table.id);
    }
    Ok(())
}

fn data_type_family(dt: &DataType) -> u8 {
    match dt {
        DataType::Decimal { .. } | DataType::Int64 => 0,
        DataType::Float64 => 1,
        DataType::Varchar { .. } => 2,
        DataType::Timestamp { .. }
        | DataType::TimestampTz { .. }
        | DataType::Date
        | DataType::DateOnly => 3,
        DataType::Bytes | DataType::Blob => 4,
        DataType::Bool => 5,
        DataType::Json => 9,
        DataType::Uuid => 10,
        DataType::Unsigned { .. } => 0,
        DataType::Enum { .. } => 2,
        DataType::TimestampLtz { .. } => 3,
        DataType::Time { .. } => 6,
        DataType::IntervalYm { .. } => 7,
        DataType::IntervalDs { .. } => 8,
    }
}

fn alter_modify_columns(
    txn: &mut Transaction,
    _catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    mods: &[OracleModifyColumn],
    source: &str,
) -> Result<(), DbError> {
    for item in mods {
        let col_name = normalize_ident(&item.name, config.dialect);
        let col_idx = table
            .column_index(&col_name)
            .filter(|i| !table.columns[*i].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        let mut raw_rows: Option<Vec<RawRow>> = None;

        if let Some(ast_dt) = &item.data_type {
            let new_type = crate::dialect::Frontend::for_dialect(config.dialect).data_type(ast_dt)?;
            let old_type = table.columns[col_idx].data_type.clone();
            // A MySQL MODIFY can change only the declared width (INT to
            // BIGINT, both i64 canonically): the declaration and what it
            // enforces must follow, and every stored value must satisfy it
            // before anything is written.
            // Outside MySQL a changed type has no declaration: the old text no
            // longer describes the column.
            let new_declared = if config.semantics().keeps_declared_types {
                crate::mysql_type::declared_type(ast_dt).unwrap_or_default()
            } else if new_type == old_type {
                table.columns[col_idx].declared.clone()
            } else {
                String::new()
            };
            let declared_changed = new_declared != table.columns[col_idx].declared;
            if new_type != old_type || declared_changed {
                if table
                    .partition
                    .as_ref()
                    .is_some_and(|p| p.column_idx == col_idx)
                {
                    return Err(DbError::Unsupported(
                        "cannot modify data type of partitioning column".into(),
                    ));
                }
                let rows = match raw_rows.take() {
                    Some(r) => r,
                    None => scan_all_table_rows_raw(txn, table)?,
                };
                if !rows.is_empty() && data_type_family(&old_type) != data_type_family(&new_type) {
                    return Err(raise::modify_datatype_needs_empty_column());
                }
                let mut updated_rows = Vec::with_capacity(rows.len());
                let mut any_value_changed = false;
                let mut target = table.columns[col_idx].clone();
                target.declared = new_declared;
                target.set_data_type(new_type)?;
                for (part_id, row_key, mut values) in rows {
                    let coerced = crate::values::coerce_column(values[col_idx].clone(), &target)?;
                    if coerced != values[col_idx] {
                        any_value_changed = true;
                    }
                    values[col_idx] = coerced;
                    updated_rows.push((part_id, row_key, values));
                }
                if any_value_changed {
                    for (part_id, row_key, values) in &updated_rows {
                        trixdb_executor::rewrite_visible_payload(
                            txn,
                            *part_id,
                            row_key.clone(),
                            values,
                        )?;
                    }
                }
                raw_rows = Some(updated_rows);
                table.columns[col_idx] = target;
            }
        }

        for option_def in &item.options {
            match &option_def.option {
                ColumnOption::NotNull => {
                    let rows = match raw_rows.take() {
                        Some(r) => r,
                        None => scan_all_table_rows_raw(txn, table)?,
                    };
                    if rows
                        .iter()
                        .any(|(_, _, v)| v.get(col_idx).is_none_or(Value::is_null))
                    {
                        return Err(raise::enable_constraint_null_values());
                    }
                    raw_rows = Some(rows);
                    table.columns[col_idx].nullable = false;
                }
                ColumnOption::Null => {
                    if table.primary_key.contains(&col_idx) {
                        return Err(DbError::Rule(trixdb_core::Rule::PrimaryKeyColumnNull(table.columns[col_idx].name.clone())));
                    }
                    table.columns[col_idx].nullable = true;
                }
                ColumnOption::Default(expr) => {
                    let serialized = expr.to_string();
                    if serialized.contains('\u{1}') {
                        return Err(DbError::Unsupported(
                            "parameters are not supported in stored column defaults".into(),
                        ));
                    }
                    table.columns[col_idx].default_sql = Some(crate::stored_text::expression(
                        source,
                        Some(&item.name.value),
                        expr,
                        config,
                    ));
                    table.columns[col_idx].default_creation =
                        Some(crate::config::CreationContext::capture(config));
                }
                ColumnOption::DialectSpecific(_) => {}
                other => {
                    return Err(DbError::Unsupported(format!(
                        "column option `{other}` is not supported in MODIFY"
                    )));
                }
            }
        }
        if item.default_on_null {
            extras
                .columns
                .entry(col_name)
                .or_default()
                .default_on_null = true;
        }
    }
    Ok(())
}

fn alter_column_op(
    txn: &mut Transaction,
    _catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    column_name: &Ident,
    op: &AlterColumnOperation,
    source: &str,
) -> Result<(), DbError> {
    let col_name = normalize_ident(column_name, config.dialect);
    let col_idx = table
        .column_index(&col_name)
        .filter(|i| !table.columns[*i].hidden)
        .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
    match op {
        AlterColumnOperation::SetNotNull => {
            let m = OracleModifyColumn {
                name: column_name.clone(),
                data_type: None,
                options: vec![ColumnOptionDef {
                    name: None,
                    option: ColumnOption::NotNull,
                }],
                default_on_null: false,
            };
            alter_modify_columns(txn, _catalog, config, table, extras, &[m], source)
        }
        AlterColumnOperation::DropNotNull => {
            let m = OracleModifyColumn {
                name: column_name.clone(),
                data_type: None,
                options: vec![ColumnOptionDef {
                    name: None,
                    option: ColumnOption::Null,
                }],
                default_on_null: false,
            };
            alter_modify_columns(txn, _catalog, config, table, extras, &[m], source)
        }
        AlterColumnOperation::SetDefault { value } => {
            let serialized = value.to_string();
            if serialized.contains('\u{1}') {
                return Err(DbError::Unsupported(
                    "parameters are not supported in stored column defaults".into(),
                ));
            }
            table.columns[col_idx].default_sql = Some(crate::stored_text::expression(
                source,
                Some(&column_name.value),
                value,
                config,
            ));
            table.columns[col_idx].default_creation =
                Some(crate::config::CreationContext::capture(config));
            Ok(())
        }
        AlterColumnOperation::DropDefault => {
            table.columns[col_idx].default_sql = None;
            table.columns[col_idx].default_creation = None;
            if let Some(col_ext) = extras.columns.get_mut(&col_name) {
                col_ext.default_on_null = false;
            }
            Ok(())
        }
        AlterColumnOperation::SetDataType { data_type, .. } => {
            let m = OracleModifyColumn {
                name: column_name.clone(),
                data_type: Some(data_type.clone()),
                options: Vec::new(),
                default_on_null: false,
            };
            alter_modify_columns(txn, _catalog, config, table, extras, &[m], source)
        }
        other => Err(DbError::Unsupported(format!(
            "unsupported ALTER COLUMN operation `{other}`"
        ))),
    }
}

fn alter_rename_column(
    txn: &mut Transaction,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    old_ident: &Ident,
    new_ident: &Ident,
) -> Result<(), DbError> {
    let old_name = normalize_ident(old_ident, config.dialect);
    let new_name = normalize_ident(new_ident, config.dialect);
    let col_idx = table
        .column_index(&old_name)
        .filter(|i| !table.columns[*i].hidden)
        .ok_or_else(|| DbError::ColumnNotFound(old_name.clone()))?;
    if old_name == new_name {
        return Ok(());
    }
    if table.column_index(&new_name).is_some() {
        return Err(DbError::ColumnAlreadyExists(new_name.to_string()));
    }
    table.columns[col_idx].name = new_name.clone();
    table.columns[col_idx].spelling = crate::ident::raw_spelling(new_ident);
    if let Some(ext) = extras.columns.remove(&old_name) {
        extras.columns.insert(new_name.clone(), ext);
    }
    if let Some(text) =
        crate::catalog::read_column_comment(txn, &table.schema, &table.name, &old_name)?
    {
        delete_column_comment(txn, &table.schema, &table.name, &old_name);
        persist_column_comment(txn, &table.schema, &table.name, &new_name, &text)?;
    }
    Ok(())
}

fn alter_rename_table(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    target_name: &ObjectName,
) -> Result<(), DbError> {
    let parts = object_name_parts(target_name, config)?;
    let (target_schema, new_name) = resolve_schema_name(&parts, config);
    if target_schema != table.schema {
        return Err(raise::rename_other_schema());
    }
    if new_name == table.name {
        return Ok(());
    }
    if catalog.table(&table.schema, &new_name).is_some()
        || catalog.view(&table.schema, &new_name).is_some()
    {
        return Err(DbError::TableAlreadyExists(format!(
            "object {}.{} already exists",
            table.schema, new_name
        )));
    }
    let old_name = table.name.clone();
    for (child, _) in referencing(catalog, table) {
        if child.id == table.id {
            continue;
        }
        let mut updated_child = child.as_ref().clone();
        for fk in &mut updated_child.foreign_keys {
            if fk.parent_schema == table.schema && fk.parent_table == old_name {
                fk.parent_table = new_name.clone();
            }
        }
        persist_table(txn, &updated_child)?;
    }
    // Move any table or column comments for this table.
    if let Some(comment) = catalog.table_comment(&table.schema, &old_name) {
        let comment = comment.to_string();
        delete_table_comment(txn, &table.schema, &old_name);
        persist_table_comment(txn, &table.schema, &new_name, &comment)?;
    }
    for col in &table.columns {
        if !col.hidden
            && let Some(comment) = catalog.column_comment(&table.schema, &old_name, &col.name)
        {
            let comment = comment.to_string();
            delete_column_comment(txn, &table.schema, &old_name, &col.name);
            persist_column_comment(txn, &table.schema, &new_name, &col.name, &comment)?;
        }
    }
    txn.delete(
        0,
        key_codec::meta_name_index_key(&table.schema, &old_name),
    );
    table.name = new_name;
    table.spelling = crate::ident::raw_object_spelling(target_name).unwrap_or_default();
    Ok(())
}

// ---------------------------------------------------------------------------
// Dispatcher & lightweight Oracle DDL parser / preprocessor
// ---------------------------------------------------------------------------

/// Execute a parsed [`OracleDdlCommand`] inside `txn`.
pub fn execute_oracle_ddl_command(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    command: &OracleDdlCommand,
    source: &str,
) -> Result<Vec<u64>, DbError> {
    match command {
        OracleDdlCommand::CommentOnTable { target, comment } => {
            comment_on_table(txn, catalog, config, target, comment.as_deref())?;
            Ok(Vec::new())
        }
        OracleDdlCommand::CommentOnColumn { target, comment } => {
            comment_on_column(txn, catalog, config, target, comment.as_deref())?;
            Ok(Vec::new())
        }
        OracleDdlCommand::CreateSynonym {
            or_replace,
            public,
            name,
            target,
        } => {
            create_synonym(txn, catalog, config, *or_replace, *public, name, target)?;
            Ok(Vec::new())
        }
        OracleDdlCommand::DropSynonym {
            public,
            if_exists,
            name,
            force,
        } => {
            drop_synonym(txn, catalog, config, *public, *if_exists, name, *force)?;
            Ok(Vec::new())
        }
        OracleDdlCommand::AlterSequence { name, options } => {
            alter_sequence(txn, catalog, config, name, options)?;
            Ok(Vec::new())
        }
        OracleDdlCommand::AlterTable(alter) => {
            alter_table_oracle(txn, storage, catalog, config, alter, source)
        }
        OracleDdlCommand::CreateProgramUnit {
            or_replace,
            kind,
            name,
            source,
        } => {
            if *kind == crate::catalog::ProgramUnitKind::PackageBody {
                // Parsing rejects what the interpreter cannot run (package
                // variables, cursors, initialisation blocks) at creation.
                trixdb_dialect_oracle::plsql::validate_package_body(source)?;
                let parts = object_name_parts(name, config)?;
                let (schema, package) = resolve_schema_name(&parts, config);
                if catalog
                    .program_unit(&schema, crate::catalog::ProgramUnitKind::PackageSpec, &package)
                    .is_none()
                {
                    return Err(raise::package_without_specification(&package));
                }
            }
            // AUTHID is honored when it is CURRENT_USER or DEFINER and refused
            // otherwise, never ignored: a unit does not silently run with
            // other rights than the ones its text asks for.
            if matches!(
                kind,
                crate::catalog::ProgramUnitKind::Procedure
                    | crate::catalog::ProgramUnitKind::Function
                    | crate::catalog::ProgramUnitKind::PackageSpec
            ) {
                trixdb_dialect_oracle::plsql::unit_invoker_rights(source)?;
            }
            if *kind == crate::catalog::ProgramUnitKind::Trigger {
                let header = trixdb_dialect_oracle::plsql::parse_trigger(source)?;
                let (table_schema, table_name) = match header.table.as_slice() {
                    [table] => (config.schema.clone(), table.clone()),
                    [schema, table] => (schema.clone(), table.clone()),
                    _ => {
                        return Err(DbError::Syntax("invalid trigger table name".into()));
                    }
                };
                let (table_schema, table_name) =
                    catalog.resolve_object_name(&table_schema, &table_name);
                let on_view = catalog.view(&table_schema, &table_name).is_some();
                if catalog.table(&table_schema, &table_name).is_none() && !on_view {
                    return Err(DbError::TableNotFound(format!("{table_schema}.{table_name}")));
                }
                if on_view != (header.timing == trixdb_dialect_oracle::plsql::TriggerTiming::InsteadOf) {
                    return Err(raise::trigger_type_for_object(on_view));
                }
                if header.timing == trixdb_dialect_oracle::plsql::TriggerTiming::InsteadOf
                    && header
                        .events
                        .iter()
                        .any(|(event, _)| *event != trixdb_dialect_oracle::plsql::TriggerEvent::Insert)
                {
                    return Err(DbError::Unsupported(
                        "INSTEAD OF triggers are supported for INSERT only".into(),
                    ));
                }
            }
            let parts = object_name_parts(name, config)?;
            let (schema, name) = resolve_schema_name(&parts, config);
            if !or_replace && catalog.program_unit(&schema, *kind, &name).is_some() {
                return Err(DbError::TableAlreadyExists(format!(
                    "name is already used by an existing object: {schema}.{name}"
                )));
            }
            // `EXECUTE` grants name a unit by schema and name only, so a
            // procedure, function and package cannot share a name: a grant on
            // one would silently apply to another.
            {
                use crate::catalog::ProgramUnitKind as Kind;
                let callable = [Kind::Procedure, Kind::Function, Kind::PackageSpec];
                if callable.contains(kind)
                    && callable
                        .iter()
                        .any(|other| other != kind && catalog.program_unit(&schema, *other, &name).is_some())
                {
                    return Err(DbError::TableAlreadyExists(format!(
                        "name is already used by an existing object: {schema}.{name}"
                    )));
                }
            }
            if matches!(
                kind,
                crate::catalog::ProgramUnitKind::Procedure
                    | crate::catalog::ProgramUnitKind::Function
            ) && (catalog.table(&schema, &name).is_some()
                || catalog.view(&schema, &name).is_some())
            {
                return Err(DbError::TableAlreadyExists(format!(
                    "name is already used by an existing object: {schema}.{name}"
                )));
            }
            ensure_namespace_in_txn(txn, &schema)?;
            // Capture the definition context and revision at creation (G13.A):
            // language/settings/schema and the stable owner identity, never
            // passwords or transaction options.
            let creation = crate::config::CreationContext::capture(config);
            let rights = match kind {
                crate::catalog::ProgramUnitKind::Trigger => {
                    crate::catalog::RightsPolicy::Definer
                }
                crate::catalog::ProgramUnitKind::Procedure
                | crate::catalog::ProgramUnitKind::Function
                | crate::catalog::ProgramUnitKind::PackageSpec => {
                    if trixdb_dialect_oracle::plsql::unit_invoker_rights(source)? {
                        crate::catalog::RightsPolicy::CurrentUser
                    } else {
                        crate::catalog::RightsPolicy::Definer
                    }
                }
                crate::catalog::ProgramUnitKind::PackageBody => catalog
                    .program_unit(
                        &schema,
                        crate::catalog::ProgramUnitKind::PackageSpec,
                        &name,
                    )
                    .map(|spec| spec.rights)
                    .unwrap_or(crate::catalog::RightsPolicy::Definer),
            };
            let references = crate::definitions::unit_references(catalog, source, &creation);
            // Only a user principal can be a definer; the embedded owner's
            // schemas have none.
            let owner_id = catalog
                .principal(&schema)
                .filter(|principal| principal.kind == crate::security::PrincipalKind::User)
                .map_or(0, |principal| principal.id);
            crate::catalog::persist_program_unit(
                txn,
                &crate::catalog::ProgramUnitDef {
                    schema,
                    name,
                    kind: *kind,
                    source: source.clone(),
                    creation,
                    rights,
                    owner_id,
                    definition_version: 0,
                    references,
                    compiled: Default::default(),
                },
            )?;
            Ok(Vec::new())
        }
        OracleDdlCommand::DropProgramUnit { kind, name } => {
            let parts = object_name_parts(name, config)?;
            let (schema, name) = resolve_schema_name(&parts, config);
            if catalog.program_unit(&schema, *kind, &name).is_none() {
                return Err(DbError::DropTargetMissing { kind: program_unit_object_kind(*kind), name: format!("{schema}.{name}") });
            }
            crate::catalog::delete_program_unit(txn, &schema, *kind, &name);
            // A unit created later under this name starts without grants.
            if matches!(
                kind,
                crate::catalog::ProgramUnitKind::Procedure
                    | crate::catalog::ProgramUnitKind::Function
                    | crate::catalog::ProgramUnitKind::PackageSpec
            ) {
                crate::security::purge_execute_grants(txn, &schema, &name)?;
            }
            if *kind == crate::catalog::ProgramUnitKind::PackageSpec {
                crate::catalog::delete_program_unit(
                    txn,
                    &schema,
                    crate::catalog::ProgramUnitKind::PackageBody,
                    &name,
                );
            }
            Ok(Vec::new())
        }
    }
}

/// Convenience entrypoint: parse and execute an Oracle DDL extension statement
/// in one step. Returns `Ok(None)` if `sql` is not one of the extension forms.
pub fn try_handle_oracle_ddl(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    sql: &str,
) -> Result<Option<Vec<u64>>, DbError> {
    if !config.semantics().oracle_ddl {
        return Ok(None);
    }
    let Some(cmd) = parse_oracle_ddl_statement(sql)? else {
        return Ok(None);
    };
    let partitions = execute_oracle_ddl_command(txn, storage, catalog, config, &cmd, sql)?;
    Ok(Some(partitions))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_statement;
    use trixdb_dialect_oracle::ddl::preprocess_oracle_ddl;
    use trixdb_storage::Storage;

    fn oracle_cfg() -> LanguageState {
        LanguageState::oracle()
    }

    fn run_sql_ddl(storage: &Storage, catalog: &crate::catalog::Catalog, cfg: &LanguageState, sql: &str) {
        let mut txn = storage.begin().unwrap();
        let state = catalog.pin();
        if let Some(cmd) = parse_oracle_ddl_statement(sql).unwrap() {
            execute_oracle_ddl_command(&mut txn, storage, &state, cfg, &cmd, sql).unwrap();
        } else {
            let eff = preprocess_oracle_ddl(sql).unwrap();
            let text = eff.as_ref().map(|p| p.sql.as_str()).unwrap_or(sql);
            let hints = eff.as_ref().map(|p| &p.hints);
            let parsed = parse_statement(text, cfg.dialect).unwrap();
            match &parsed.statement {
                sqlparser::ast::Statement::CreateTable(c) => {
                    create_table_with_hints(&mut txn, storage, &state, cfg, &crate::rights::RightsContext::trusted(state.clone()), c, parsed.partition_clause.as_ref(), hints, sql).unwrap();
                }
                sqlparser::ast::Statement::AlterTable(a) => {
                    alter_table(&mut txn, storage, &state, cfg, a, sql).unwrap();
                }
                sqlparser::ast::Statement::Comment { object_type, object_name, comment, .. } => {
                    execute_comment(&mut txn, &state, cfg, object_type, object_name, comment.as_deref()).unwrap();
                }
                sqlparser::ast::Statement::CreateSequence { temporary, if_not_exists, name, data_type, sequence_options, owned_by } => {
                    create_sequence(&mut txn, storage, &state, cfg, *temporary, *if_not_exists, name, data_type.as_ref(), sequence_options, owned_by.as_ref()).unwrap();
                }
                sqlparser::ast::Statement::Drop { object_type, if_exists, names, cascade, .. } => {
                    drop_object(&mut txn, &state, cfg, object_type, *if_exists, names, *cascade).unwrap();
                }
                other => panic!("unexpected statement in test helper: {other}"),
            }
        }
        // Commit & publish catalog diff.
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf).unwrap();
        let cat = catalog.clone();
        let completion = diff.map(|d| Box::new(move || cat.publish_diff(d)) as trixdb_storage::CommitCompletion);
        txn.commit_with(completion).unwrap();
    }

    #[test]
    fn ctas_creates_table_and_copies_rows() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();
        run_sql_ddl(&storage, &catalog, &cfg, "CREATE TABLE src (id NUMBER(10) PRIMARY KEY, name VARCHAR2(30))");
        {
            let mut txn = storage.begin().unwrap();
            let state = catalog.pin();
            let src = state.table("DEFAULT", "SRC").unwrap();
            write_row_and_indexes_visible(&mut txn, &state, &src, 0, &[Value::Int64(1), Value::Varchar("Ada".into())]).unwrap();
            write_row_and_indexes_visible(&mut txn, &state, &src, 0, &[Value::Int64(2), Value::Varchar("Linus".into())]).unwrap();
            txn.commit().unwrap();
        }
        run_sql_ddl(&storage, &catalog, &cfg, "CREATE TABLE ctas_demo AS SELECT id, name FROM src WHERE id = 2");
        let state = catalog.pin();
        let ctas = state.table("DEFAULT", "CTAS_DEMO").unwrap();
        assert_eq!(ctas.columns.iter().filter(|c| !c.hidden).count(), 2);
        let txn = storage.begin().unwrap();
        let rows = scan_all_table_rows_raw(&txn, &ctas).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2[0], Value::Int64(2));
        assert_eq!(rows[0].2[1], Value::Varchar("Linus".into()));
    }

    #[test]
    fn gtt_and_physical_storage_clauses_and_default_on_null() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE GLOBAL TEMPORARY TABLE gtt_demo (id NUMBER) ON COMMIT PRESERVE ROWS");
        let gtt = catalog.table("DEFAULT", "GTT_DEMO").unwrap();
        assert_eq!(catalog.pin().temporary_scope(gtt.id), Some(TempTableScope::PreserveRows));

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE phys (id NUMBER, label VARCHAR2(20)) TABLESPACE users PCTFREE 10 INITRANS 2 STORAGE (INITIAL 64K NEXT 1M) LOGGING PARALLEL 4 SEGMENT CREATION IMMEDIATE",
        );
        assert!(catalog.table("DEFAULT", "PHYS").is_some());

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE don_demo (id NUMBER, v VARCHAR2(10) DEFAULT ON NULL 'dflt' NOT NULL)",
        );
        let don = catalog.table("DEFAULT", "DON_DEMO").unwrap();
        assert!(catalog.pin().column_default_on_null(don.id, "V"));
        assert_eq!(don.columns[1].default_sql.as_deref(), Some("'dflt'"));
    }

    #[test]
    fn identity_and_virtual_columns_metadata_and_cleanup() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE id_tbl (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label VARCHAR2(20))",
        );
        let t = catalog.table("DEFAULT", "ID_TBL").unwrap();
        let identity = catalog.pin().column_identity(t.id, "ID").unwrap().clone();
        assert_eq!(identity.generation, IdentityGeneration::Always);
        assert!(catalog.sequence(&identity.sequence_schema, &identity.sequence_name).is_some());

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE vc_demo (price NUMBER, qty NUMBER, total NUMBER GENERATED ALWAYS AS (price * qty) VIRTUAL)",
        );
        let vc = catalog.table("DEFAULT", "VC_DEMO").unwrap();
        assert_eq!(
            catalog.pin().column_generated_expr(vc.id, "TOTAL"),
            Some("price * qty")
        );

        run_sql_ddl(&storage, &catalog, &cfg, "DROP TABLE id_tbl");
        assert!(catalog.sequence(&identity.sequence_schema, &identity.sequence_name).is_none());
    }

    #[test]
    fn alter_table_operations_add_modify_drop_unused_rename_constraints() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE TABLE alt_t (id NUMBER, code VARCHAR2(5))");
        {
            let mut txn = storage.begin().unwrap();
            let state = catalog.pin();
            let tbl = state.table("DEFAULT", "ALT_T").unwrap();
            write_row_and_indexes_visible(&mut txn, &state, &tbl, 0, &[Value::Int64(1), Value::Varchar("ab".into()), Value::Int64(1)]).unwrap();
            txn.commit().unwrap();
        }
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t ADD (label VARCHAR2(20) DEFAULT 'x')");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t MODIFY (code VARCHAR2(50))");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t MODIFY (label DEFAULT 'revised')");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t ADD CONSTRAINT alt_t_pk PRIMARY KEY (id)");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t ADD CONSTRAINT alt_t_uq UNIQUE (code)");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t RENAME COLUMN label TO tag");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t SET UNUSED (tag)");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t DROP CONSTRAINT alt_t_uq");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t DROP (code)");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t RENAME TO alt_t2");

        let state = catalog.pin();
        assert!(state.table("DEFAULT", "ALT_T").is_none());
        let tbl = state.table("DEFAULT", "ALT_T2").unwrap();
        assert!(tbl.column_index("ID").is_some());
        assert!(tbl.column_index("CODE").is_none());
        assert!(tbl.column_index("TAG").is_none());
    }

    #[test]
    fn alter_sequence_comments_and_synonyms() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE TABLE p (id NUMBER, name VARCHAR2(20))");
        run_sql_ddl(&storage, &catalog, &cfg, "COMMENT ON TABLE p IS 'people table'");
        run_sql_ddl(&storage, &catalog, &cfg, "COMMENT ON COLUMN p.name IS 'person name'");
        assert_eq!(catalog.table_comment("DEFAULT", "P").as_deref(), Some("people table"));
        assert_eq!(catalog.column_comment("DEFAULT", "P", "NAME").as_deref(), Some("person name"));

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE SYNONYM p_syn FOR p");
        assert_eq!(
            catalog.resolve_synonym_target("DEFAULT", "P_SYN"),
            Some(("DEFAULT".into(), "P".into()))
        );
        run_sql_ddl(&storage, &catalog, &cfg, "CREATE OR REPLACE SYNONYM p_syn FOR other_t");
        assert_eq!(
            catalog.resolve_synonym_target("DEFAULT", "P_SYN"),
            Some(("DEFAULT".into(), "OTHER_T".into()))
        );
        run_sql_ddl(&storage, &catalog, &cfg, "DROP SYNONYM p_syn");
        assert!(catalog.synonym("DEFAULT", "P_SYN").is_none());

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE SEQUENCE s1 START WITH 1 INCREMENT BY 1");
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER SEQUENCE s1 INCREMENT BY 5 MAXVALUE 100 MINVALUE 1 CACHE 10 CYCLE");
        let seq = catalog.sequence("DEFAULT", "S1").unwrap();
        assert_eq!(seq.increment, 5);
        assert_eq!(seq.max_value, Some(100));
        assert!(seq.cycle);

        let err = parse_oracle_ddl_statement("ALTER SEQUENCE s1 START WITH 99").unwrap_err();
        assert!(matches!(
            err,
            DbError::Sequence { fault: SequenceFault::StartNotAlterable, .. }
        ));
    }
}
