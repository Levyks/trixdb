//! DDL execution and persistent catalog maintenance.

use crate::dialect::BindConfigExt as _;
use crate::config::CreationContextExt as _;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use trixdb_frontend_support::CatalogScope;

use sqlparser::ast::{
    AlterColumnOperation, AlterTable, AlterTableOperation, CheckConstraint,
    ColumnDef as AstColumnDef, CommentObject, CreateIndex, CreateTable, CreateTableOptions,
    CreateView, Expr, ForeignKeyConstraint, Ident, IndexColumn, ObjectName, ObjectType, OnCommit,
    ReferentialAction, RenameTableNameKind, SequenceOptions, visit_expressions,
};
use trixdb_core::{
    ConstraintAction, ConstraintState, DataType, DbError, ObjectKind, PartitionMeta, PartitionSpec,
    ReferencedTarget, Row, SequenceFault, Value,
};
use trixdb_storage::key_codec;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::catalog::{
    CatalogState, CheckDef, ColumnDef, ConstraintProvenance, DeleteRule, DependencyKind,
    FUNCTION_INDEX_PREFIX, ForeignKeyDef, IdentityDef, IdentityGeneration, IndexColumnDef,
    IndexDef, IndexKind, ObjectDependency, SequenceDef, SynonymDef, TableDef, TableExtras,
    TempTableScope, ViewDef, allocate_counter_range, allocate_table_rowids, delete_column_comment,
    delete_comments_for_table, delete_partition_bucket_guard, delete_partition_metadata,
    delete_sequence_catalog_entry, delete_synonym_catalog_entry, delete_table_catalog_entry,
    delete_table_comment, delete_table_extras, delete_view_catalog_entry, ensure_namespace_in_txn,
    persist_column_comment, persist_partition, persist_sequence, persist_synonym, persist_table,
    persist_table_comment, persist_table_dependencies, persist_table_extras, persist_view,
    read_sequence_state, scan_partitions, write_partition_bucket_guard,
};
use crate::config::LanguageState;
use crate::constraints::referencing;
use crate::dialect::oracle::raise;
use crate::dialect::{BindConfig, resolve_schema_name};
use trixdb_frontend_support::expr_bind::Binder;
use crate::frontend_compiler::{ReadContext, collect_planned_maybe_deferred, plan_query};
use crate::keyutil::{
    all_unique_index_guard_range, primary_key_guard_range, unique_index_guard_key,
    unique_index_guard_range,
};
use crate::parser::normalize_ident;
use crate::parser::object_name_parts;
use crate::rowstore::drop_partition_data_and_metadata;
use trixdb_dialect_oracle::ddl::{
    AlterSequenceOption, OracleAlterTable, OracleAlterTableOp, OracleConstraintKind,
    OracleCreateHints, OracleDdlCommand, parse_oracle_ddl_statement,
};
use trixdb_dialect_oracle::partition::PartitionClause;
use trixdb_executor::{partitions_for_scan, scan_table_rows};
use trixdb_executor::{
    publish_visible_row as write_row_and_indexes_visible,
    remove_visible_row as delete_row_and_indexes,
};
use trixdb_frontend_support::ddl::{ColumnChange, ColumnEdit, ConstraintSpec, IdentityKind};
use trixdb_ir::Scope;
use trixdb_ir::access::AccessPath;

/// A constraint as written in CREATE TABLE, before the table definition exists.
pub(crate) enum Declared<'a> {
    Check {
        name: Option<String>,
        /// Set for a column-level constraint, which may only name its column.
        column: Option<usize>,
        check: &'a CheckConstraint,
        state: ConstraintState,
    },
    ForeignKey {
        name: Option<String>,
        columns: Vec<usize>,
        key: &'a ForeignKeyConstraint,
        state: ConstraintState,
    },
}

/// Validate the declared constraints and add them to `table`.
pub(crate) fn define(
    table: &mut TableDef,
    declared: Vec<Declared<'_>>,
    catalog: &CatalogState,
    config: &dyn BindConfig,
    source: &str,
) -> Result<(), DbError> {
    let mut names: HashSet<String> = table.indexes.iter().map(|i| i.name.clone()).collect();
    for other in catalog.tables().filter(|t| t.schema == table.schema) {
        names.extend(other.checks.iter().map(|c| c.name.clone()));
        names.extend(other.foreign_keys.iter().map(|k| k.name.clone()));
        names.extend(other.indexes.iter().map(|i| i.name.clone()));
    }
    let mut claim = |name: Option<String>, generated: String| {
        let name = name.unwrap_or(generated);
        if names.insert(name.clone())
            || table
                .indexes
                .iter()
                .any(|index| index.name == name && index.constraint.is_none())
        {
            Ok(name)
        } else {
            Err(DbError::ConstraintNameInUse(name.clone()))
        }
    };
    let mut checks = Vec::new();
    let mut foreign_keys = Vec::new();
    for item in declared {
        match item {
            Declared::Check {
                name,
                column,
                check,
                state,
            } => {
                // The text is looked for under the constraint's name, or the
                // column that declares it.
                let written_name = name.clone().or_else(|| {
                    column.map(|slot| table.columns[slot].display_spelling().to_string())
                });
                let name = claim(name, format!("SYS_C{}_C{}", table.id, checks.len()))?;
                validate_check(table, column, &check.expr, config)?;
                checks.push(CheckDef {
                    name,
                    expr_sql: config.frontend().expression_text(
                        source,
                        written_name.as_deref(),
                        &check.expr,
                    ),
                    creation: Some(config.capture_creation()),
                    state: state.normalized(),
                });
            }
            Declared::ForeignKey {
                name,
                columns,
                key,
                state,
            } => {
                let name = claim(name, format!("SYS_C{}_F{}", table.id, foreign_keys.len()))?;
                let mut def = foreign_key(table, name, columns, key, catalog, config)?;
                def.state = state.normalized();
                foreign_keys.push(def);
            }
        }
    }
    table.checks = checks;
    table.foreign_keys = foreign_keys;
    Ok(())
}

fn validate_check(
    table: &TableDef,
    column: Option<usize>,
    expr: &Expr,
    config: &dyn BindConfig,
) -> Result<(), DbError> {
    let frontend = config.frontend();
    let mut failure = None;
    let _ = visit_expressions(expr, |node| {
        match node {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckSubquery));
            }
            Expr::Function(call) => {
                let name = call.name.to_string().to_ascii_uppercase();
                if frontend.is_nondeterministic_call(&name) {
                    failure = Some(DbError::Rule(trixdb_core::Rule::CheckSystemVariable));
                }
            }
            Expr::Identifier(ident)
                if ident.quote_style.is_none()
                    && frontend.is_system_value(&ident.value.to_ascii_uppercase()) =>
            {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckSystemVariable));
            }
            _ => {}
        }
        if let (Some(column), Expr::Identifier(ident)) = (column, node) {
            let referenced = normalize_ident(ident, config.dialect());
            if table
                .column_index(&referenced)
                .is_some_and(|slot| slot != column)
            {
                failure = Some(DbError::Rule(trixdb_core::Rule::CheckOtherColumn));
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let mut binder = Binder::new(
        &[],
        config,
        config.frontend(),
        trixdb_frontend_support::bind::BindLayout::empty(),
    );
    binder.bind(expr, &table.scope(None))?;
    Ok(())
}

fn family(data_type: &DataType) -> u8 {
    match data_type {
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

fn foreign_key(
    table: &TableDef,
    name: String,
    columns: Vec<usize>,
    key: &ForeignKeyConstraint,
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Result<ForeignKeyDef, DbError> {
    if key.on_update.is_some() || key.match_kind.is_some() || key.characteristics.is_some() {
        return Err(DbError::Unsupported(
            "ON UPDATE, MATCH and deferrable foreign keys are not supported".into(),
        ));
    }
    let on_delete = match key.on_delete {
        None | Some(ReferentialAction::NoAction) => DeleteRule::NoAction,
        Some(ReferentialAction::Cascade) => DeleteRule::Cascade,
        Some(ReferentialAction::SetNull) => DeleteRule::SetNull,
        Some(_) => return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyAction)),
    };
    let parts = object_name_parts(&key.foreign_table, config)?;
    let (schema, parent_name) = resolve_schema_name(&parts, config);
    let existing: Option<Arc<TableDef>> = catalog.table(&schema, &parent_name);
    let parent: &TableDef = if schema == table.schema && parent_name == table.name {
        table
    } else {
        existing
            .as_deref()
            .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{parent_name}")))?
    };
    if parent.partition.is_some() {
        return Err(DbError::Unsupported(
            "foreign keys that reference partitioned tables are not supported".into(),
        ));
    }
    let referenced = if key.referred_columns.is_empty() {
        if parent
            .primary_key
            .iter()
            .any(|slot| parent.columns[*slot].hidden)
            || parent.primary_key.is_empty()
        {
            return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyParentWithoutKey));
        }
        parent.primary_key.clone()
    } else {
        key.referred_columns
            .iter()
            .map(|ident| {
                let column = normalize_ident(ident, config.dialect());
                parent
                    .column_index(&column)
                    .ok_or(DbError::ColumnNotFound(column))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    if referenced.len() != columns.len() {
        return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyColumnCount));
    }
    // Store both column lists in the order of the referenced key.
    let key_order = std::iter::once(parent.primary_key.clone())
        .chain(
            parent
                .physical_indexes()
                .filter(|index| index.unique && index.constraint.is_some() && index.state.enabled)
                .map(|index| index.columns.iter().map(|c| c.column_idx).collect()),
        )
        .find(|slots: &Vec<usize>| {
            slots.len() == referenced.len() && slots.iter().all(|slot| referenced.contains(slot))
        })
        .ok_or(DbError::Rule(trixdb_core::Rule::ForeignKeyNoMatchingKey))?;
    let columns: Vec<usize> = key_order
        .iter()
        .map(|slot| columns[referenced.iter().position(|r| r == slot).expect("checked")])
        .collect();
    for (child, parent_slot) in columns.iter().zip(&key_order) {
        if family(&table.columns[*child].data_type)
            != family(&parent.columns[*parent_slot].data_type)
        {
            return Err(DbError::Rule(trixdb_core::Rule::ForeignKeyTypeMismatch));
        }
    }
    Ok(ForeignKeyDef {
        name,
        columns,
        parent_schema: schema,
        parent_table: parent_name,
        parent_columns: key_order,
        on_delete,
        state: ConstraintState::ENABLED_VALIDATED,
    })
}

/// The edges other objects draw to tables: views through their queries,
/// triggers through their target and routines through the names in their text.
#[allow(clippy::type_complexity)]
fn external_edges(
    catalog: &CatalogState,
) -> Result<BTreeMap<(String, String), BTreeSet<(DependencyKind, String)>>, DbError> {
    let mut edges: BTreeMap<(String, String), BTreeSet<(DependencyKind, String)>> = BTreeMap::new();
    for view in catalog.views() {
        let parsed = crate::parser::view_statement(catalog, view)?;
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
            let Ok(compiled) = crate::trigger::header(
                unit,
                crate::trigger_compiler::compiler(),
            ) else {
                continue;
            };
            let target = match compiled.table.as_slice() {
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

#[allow(clippy::too_many_arguments)]
pub fn create_table(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
    source: &str,
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<Option<TableDef>, DbError> {
    create_table_with_hints(
        txn,
        storage,
        catalog,
        config,
        rights,
        create,
        partition_clause,
        None,
        source,
        compiler,
    )
}

fn oracle_constraint_kind(spec: &ConstraintSpec) -> OracleConstraintKind {
    match spec {
        ConstraintSpec::PrimaryKey { .. } => OracleConstraintKind::PrimaryKey,
        ConstraintSpec::Unique { .. } => OracleConstraintKind::Unique,
        ConstraintSpec::Check { .. } => OracleConstraintKind::Check,
        ConstraintSpec::ForeignKey { .. } => OracleConstraintKind::ForeignKey,
        ConstraintSpec::Index { .. } => OracleConstraintKind::Unique,
    }
}

fn apply_oracle_constraint_states(specs: &mut [ConstraintSpec], hints: Option<&OracleCreateHints>) {
    let Some(hints) = hints else {
        return;
    };
    if hints.constraint_states.is_empty() {
        return;
    }
    let mut used = vec![false; hints.constraint_states.len()];
    for spec in specs.iter_mut() {
        let kind = oracle_constraint_kind(spec);
        if matches!(spec, ConstraintSpec::Index { .. }) {
            continue;
        }
        let (name, inline_column): (Option<&str>, Option<&str>) = match spec {
            ConstraintSpec::PrimaryKey { name, columns, .. }
            | ConstraintSpec::Unique { name, columns, .. } => (
                name.as_deref(),
                (columns.len() == 1).then(|| columns[0].as_str()),
            ),
            ConstraintSpec::Check { name, column, .. } => (name.as_deref(), column.as_deref()),
            ConstraintSpec::ForeignKey { name, columns, .. } => (
                name.as_deref(),
                (columns.len() == 1).then(|| columns[0].as_str()),
            ),
            ConstraintSpec::Index { .. } => (None, None),
        };
        let mut matched = None;
        if let Some(name) = name {
            matched = hints
                .constraint_states
                .iter()
                .enumerate()
                .find(|(idx, hint)| {
                    !used[*idx]
                        && hint.kind == kind
                        && hint
                            .name
                            .as_deref()
                            .is_some_and(|h| h.eq_ignore_ascii_case(name))
                })
                .map(|(idx, _)| idx);
        }
        if matched.is_none() && name.is_none() {
            matched = hints
                .constraint_states
                .iter()
                .enumerate()
                .find(|(idx, hint)| {
                    if used[*idx] || hint.kind != kind || hint.name.is_some() {
                        return false;
                    }
                    match (&hint.column, inline_column) {
                        (Some(hc), Some(sc)) => hc.eq_ignore_ascii_case(sc),
                        (None, _) => hint.column.is_none(),
                        (Some(_), None) => false,
                    }
                })
                .map(|(idx, _)| idx);
        }
        if let Some(idx) = matched {
            used[idx] = true;
            let state = hints.constraint_states[idx].state.normalized();
            match spec {
                ConstraintSpec::PrimaryKey { state: s, .. }
                | ConstraintSpec::Unique { state: s, .. }
                | ConstraintSpec::Check { state: s, .. }
                | ConstraintSpec::ForeignKey { state: s, .. } => *s = state,
                ConstraintSpec::Index { .. } => {}
            }
        }
    }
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
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<Option<TableDef>, DbError> {
    if create.query.is_some() {
        return create_table_as_select(
            txn,
            storage,
            catalog,
            config,
            rights,
            create,
            partition_clause,
            hints,
            source,
            compiler,
        );
    }
    if let Some(like) = &create.like {
        if create.or_replace
            || create.external
            || create.dynamic
            || create.transient
            || create.volatile
            || create.iceberg
            || create.snapshot
            || create.clone.is_some()
            || create.partition_of.is_some()
        {
            return Err(DbError::Unsupported(
                "unsupported CREATE TABLE LIKE form".into(),
            ));
        }
        return create_table_like(txn, storage, catalog, config, create, like);
    }
    if create.or_replace
        || create.external
        || create.dynamic
        || create.transient
        || create.volatile
        || create.iceberg
        || create.snapshot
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
    let mut pk_sets: Vec<(Vec<usize>, ConstraintState)> = Vec::new();
    // Declared PRIMARY KEY constraint name (inline `CONSTRAINT x PRIMARY KEY`
    // or table-level). Oracle constraint and index names share a namespace;
    // the name becomes the primary-alias index name, which is already
    // persisted — no catalog format change is needed.
    let mut pk_constraint_name: Option<String> = None;
    let mut unique_sets: Vec<(Option<String>, Vec<usize>, ConstraintState)> = Vec::new();
    // Non-unique bare indexes declared inline (MySQL KEY/INDEX members).
    let mut plain_index_sets: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    let mut constraints: Vec<ConstraintSpec> = Vec::new();
    let mut declared: Vec<Declared<'_>> = Vec::new();
    let mut pending_identities: Vec<PendingIdentity> = Vec::new();
    let mut pending_virtuals: Vec<PendingVirtualCol> = Vec::new();
    let mut table_extras = TableExtras {
        temporary: temporary_scope,
        columns: BTreeMap::new(),
        materialized_query: None,
    };

    let frontend = config.frontend();
    for ast_column in &create.columns {
        let spec = frontend.lower_column(ast_column, hints)?;
        if columns
            .iter()
            .any(|column: &ColumnDef| column.name == spec.name)
        {
            return Err(DbError::ColumnAlreadyExists(spec.name));
        }
        let column_idx = columns.len();
        let data_type = spec.data_type.ok_or_else(|| {
            DbError::Unsupported(format!("column `{}` needs a data type", spec.name))
        })?;
        if spec.default_on_null {
            table_extras
                .columns
                .entry(spec.name.clone())
                .or_default()
                .default_on_null = true;
        }
        if let Some(expr) = spec.generated {
            pending_virtuals.push(PendingVirtualCol {
                col_idx: column_idx,
                col_name: spec.name.clone(),
                expr,
            });
        }
        if let Some(identity) = spec.identity {
            pending_identities.push(PendingIdentity {
                col_idx: column_idx,
                col_name: spec.name.clone(),
                generation: identity_generation(identity.kind),
                sequence_options: identity.options,
            });
        }
        constraints.extend(spec.constraints);
        let mut column = ColumnDef::visible(spec.name, data_type, spec.nullable)?;
        column.spelling = crate::parser::raw_spelling(&ast_column.name);
        if let Some(declared_type) = spec.declared_type {
            column.set_declared(declared_type)?;
        }
        column.default_sql = spec.default.as_ref().map(|expr| {
            config
                .frontend()
                .expression_text(source, Some(&ast_column.name.value), expr)
        });
        if column.default_sql.is_some() {
            column.default_creation = Some(crate::config::CreationContext::capture(config));
        }
        columns.push(column);
    }

    for constraint in &create.constraints {
        constraints.push(frontend.lower_constraint(constraint)?);
    }
    apply_oracle_constraint_states(&mut constraints, hints);
    for constraint in &constraints {
        match constraint {
            ConstraintSpec::PrimaryKey {
                name,
                columns: names,
                state,
            } => {
                pk_sets.push((column_positions(&columns, names)?, *state));
                if name.is_some() {
                    pk_constraint_name.clone_from(name);
                }
            }
            ConstraintSpec::Unique {
                name,
                columns: names,
                state,
            } => unique_sets.push((name.clone(), column_positions(&columns, names)?, *state)),
            // MySQL KEY/INDEX members are non-unique bare indexes, exactly
            // like a standalone CREATE INDEX.
            ConstraintSpec::Index {
                name,
                columns: names,
            } => plain_index_sets.push((name.clone(), column_positions(&columns, names)?)),
            ConstraintSpec::Check {
                name,
                column,
                check,
                state,
            } => declared.push(Declared::Check {
                name: name.clone(),
                column: column
                    .as_ref()
                    .map(|column| column_position(&columns, column))
                    .transpose()?,
                check,
                state: state.normalized(),
            }),
            ConstraintSpec::ForeignKey {
                name,
                columns: names,
                key,
                state,
            } => declared.push(Declared::ForeignKey {
                name: name.clone(),
                columns: names
                    .iter()
                    .map(|column| column_position(&columns, column))
                    .collect::<Result<_, _>>()?,
                key,
                state: state.normalized(),
            }),
        }
    }

    // Validate virtual generated column expressions against non-virtual columns.
    if !pending_virtuals.is_empty() {
        let virtual_indices: HashSet<usize> = pending_virtuals.iter().map(|v| v.col_idx).collect();
        let non_virtual_scope = Scope {
            columns: columns
                .iter()
                .enumerate()
                .filter(|(idx, _)| !virtual_indices.contains(idx))
                .map(|(_, c)| {
                    trixdb_ir::ScopeColumn::new(c.name.clone(), None, c.data_type.clone(), false)
                })
                .collect(),
        };
        for pending in &pending_virtuals {
            validate_virtual_expr(&pending.expr, &non_virtual_scope, config)?;
            let column_extras = table_extras
                .columns
                .entry(pending.col_name.clone())
                .or_default();
            column_extras.generated_expr_sql = Some(config.frontend().expression_text(
                source,
                Some(&pending.col_name),
                &pending.expr,
            ));
            column_extras.generated_creation =
                Some(crate::config::CreationContext::capture(config));
        }
    }

    let declared_pk: Option<(Vec<usize>, ConstraintState)> = match pk_sets.len() {
        0 => None,
        1 => Some(pk_sets.remove(0)),
        _ => {
            return Err(DbError::PrimaryKeyExists);
        }
    };
    let declared_pk_cols = declared_pk.as_ref().map(|(cols, _)| cols.clone());
    let pk_state = declared_pk
        .as_ref()
        .map(|(_, state)| state.normalized())
        .unwrap_or(ConstraintState::ENABLED_VALIDATED);
    let has_enabled_pk = declared_pk.as_ref().is_some_and(|(_, state)| state.enabled);
    if has_enabled_pk {
        for index in declared_pk_cols.as_deref().unwrap_or_default() {
            columns[*index].nullable = false;
        }
    }

    reject_zoned_key(
        &columns,
        declared_pk_cols
            .as_deref()
            .unwrap_or_default()
            .iter()
            .copied(),
    )?;
    for (_, unique, _) in &unique_sets {
        reject_zoned_key(&columns, unique.iter().copied())?;
    }

    let mut primary_key = declared_pk_cols.clone().unwrap_or_default();
    if !has_enabled_pk {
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
    if let Some(pk_cols) = declared_pk_cols {
        let kind = if pk_state.enabled {
            crate::catalog::IndexKind::PrimaryAlias
        } else {
            crate::catalog::IndexKind::Secondary
        };
        indexes.push(IndexDef {
            id: next_index_id,
            name: pk_constraint_name
                .clone()
                .unwrap_or_else(|| format!("SYS_C{table_id}_PK")),
            columns: pk_cols
                .iter()
                .map(|column_idx| IndexColumnDef {
                    column_idx: *column_idx,
                    desc: false,
                })
                .collect(),
            unique: true,
            kind,
            nulls: config.semantics().unique_nulls,
            spelling: String::new(),
            constraint: Some(crate::catalog::ConstraintProvenance::PrimaryKey),
            state: pk_state,
        });
        next_index_id += 1;
    }
    for (ordinal, (constraint_name, column_indexes, state)) in unique_sets.into_iter().enumerate() {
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
            nulls: config.semantics().unique_nulls,
            spelling: String::new(),
            constraint: Some(crate::catalog::ConstraintProvenance::Unique),
            state: state.normalized(),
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
            nulls: config.semantics().unique_nulls,
            spelling: String::new(),
            constraint: None,
            state: ConstraintState::ENABLED_VALIDATED,
        });
        next_index_id += 1;
    }
    let _ = next_index_id;

    let mut table = TableDef {
        id: table_id,
        schema,
        spelling: crate::parser::raw_object_spelling(&create.name).unwrap_or_default(),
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
    define(&mut table, declared, catalog, config, source)?;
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

/// Create an empty table with the source table's columns, indexes, checks,
/// generated columns and identity defaults (`CREATE TABLE new LIKE old`).
fn create_table_like(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    create: &CreateTable,
    like: &sqlparser::ast::CreateTableLikeKind,
) -> Result<Option<TableDef>, DbError> {
    use sqlparser::ast::{CreateTableLikeDefaults, CreateTableLikeKind};
    let like = match like {
        CreateTableLikeKind::Plain(like) | CreateTableLikeKind::Parenthesized(like) => like,
    };
    if matches!(like.defaults, Some(CreateTableLikeDefaults::Excluding)) {
        return Err(DbError::Unsupported(
            "CREATE TABLE LIKE EXCLUDING DEFAULTS is not supported".into(),
        ));
    }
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
    let source_parts = object_name_parts(&like.name, config)?;
    let (source_schema, source_name) = resolve_schema_name(&source_parts, config);
    let (source_schema, source_name) = catalog.resolve_object_name(&source_schema, &source_name);
    let source = catalog
        .table(&source_schema, &source_name)
        .ok_or_else(|| DbError::TableNotFound(format!("{source_schema}.{source_name}")))?;
    if source.partition.is_some() {
        return Err(DbError::Unsupported(
            "CREATE TABLE LIKE of a partitioned table is not supported".into(),
        ));
    }
    let source_id = source.id;

    let table_id_u64 = allocate_counter_range(storage, "TABLE_ID", 1, 1)?;
    if table_id_u64 > u64::from(crate::catalog::MAX_TABLE_ID) {
        return Err(DbError::Unsupported(format!(
            "table id space exhausted: maximum {} reached",
            crate::catalog::MAX_TABLE_ID
        )));
    }
    let table_id =
        u32::try_from(table_id_u64).map_err(|_| DbError::Internal("table id overflow".into()))?;

    let mut table = source.as_ref().clone();
    table.id = table_id;
    table.schema = schema.clone();
    table.name = name;
    table.spelling = crate::parser::raw_object_spelling(&create.name).unwrap_or_default();
    table.creation = crate::config::CreationContext::capture(config);
    table.definition_version = 0;
    table.dependencies.clear();
    // MySQL copies indexes and checks, not foreign keys.
    table.foreign_keys.clear();

    let mut extras = catalog.table_extras(source_id).cloned().unwrap_or_default();
    extras.temporary = temporary_scope;
    extras.materialized_query = None;
    for (column_name, column_extras) in extras.columns.iter_mut() {
        let Some(identity) = column_extras.identity.as_mut() else {
            continue;
        };
        let source_sequence = catalog
            .sequence(&identity.sequence_schema, &identity.sequence_name)
            .ok_or_else(|| {
                DbError::Internal(format!(
                    "identity sequence {} is missing for {}",
                    identity.sequence_name, source_name
                ))
            })?;
        let column_idx = table
            .columns
            .iter()
            .position(|column| &column.name == column_name)
            .ok_or_else(|| DbError::Internal("identity column is missing".into()))?;
        let sequence_name = format!("ISEQ$$_{table_id}_{column_idx}");
        let sequence_id = u32::try_from(allocate_counter_range(storage, "SEQUENCE_ID", 1, 1)?)
            .map_err(|_| DbError::Internal("sequence id overflow".into()))?;
        let mut sequence = source_sequence.as_ref().clone();
        sequence.id = sequence_id;
        sequence.schema = schema.clone();
        sequence.name = sequence_name.clone();
        sequence.definition_version = 0;
        persist_sequence(txn, &sequence)?;
        identity.sequence_schema = schema.clone();
        identity.sequence_name = sequence_name.clone();
        table.columns[column_idx].default_sql =
            Some(format!("\"{}\".\"{}\".NEXTVAL", schema, sequence_name));
    }

    crate::catalog::ensure_namespace_in_txn(txn, &table.schema)?;
    persist_table(txn, &table)?;
    persist_table_extras(txn, &table.schema, table.id, &extras)?;
    Ok(Some(table))
}

fn identity_generation(kind: IdentityKind) -> IdentityGeneration {
    match kind {
        IdentityKind::Always => IdentityGeneration::Always,
        IdentityKind::ByDefault => IdentityGeneration::ByDefault,
        IdentityKind::ByDefaultOnNull => IdentityGeneration::ByDefaultOnNull,
        IdentityKind::AutoIncrement => IdentityGeneration::AutoIncrement,
    }
}

fn column_position(columns: &[ColumnDef], name: &str) -> Result<usize, DbError> {
    columns
        .iter()
        .position(|column| column.name == name)
        .ok_or_else(|| DbError::ColumnNotFound(name.to_string()))
}

fn column_positions(columns: &[ColumnDef], names: &[String]) -> Result<Vec<usize>, DbError> {
    names
        .iter()
        .map(|name| column_position(columns, name))
        .collect()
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
            Expr::Identifier(ident)
                if ident.quote_style.is_none()
                    && frontend.is_system_value(&ident.value.to_ascii_uppercase()) =>
            {
                failure = Some(DbError::Rule(trixdb_core::Rule::ImpureExpression));
            }
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let mut binder = Binder::new(
        &[],
        config,
        config.frontend(),
        trixdb_frontend_support::bind::BindLayout::empty(),
    );
    binder.bind(expr, scope)?;
    Ok(())
}

/// Execute `CREATE [GLOBAL TEMPORARY] TABLE ... AS SELECT ...` inside `txn`.
#[allow(clippy::too_many_arguments)]
pub fn create_table_as_select(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateTable,
    partition_clause: Option<&PartitionClause>,
    hints: Option<&OracleCreateHints>,
    source: &str,
    compiler: &dyn trixdb_compiler_port::Compiler,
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
        return Err(DbError::Syntax(
            "CREATE TABLE AS SELECT requires a query".into(),
        ));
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
            rights: crate::rights::as_plan_rights(std::sync::Arc::clone(rights)),
            slots: None,
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: crate::subquery_runner::build_subquery_runner,
        };
        let (schema_meta, rows, deferred) = collect_planned_maybe_deferred(query, &ctx)?;
        let rows = match deferred {
            Some(deferred) => {
                let mut currval = trixdb_executor::seqproj::SequenceCurrval::new();
                trixdb_executor::seqproj::evaluate_deferred_projection(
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
        return Err(DbError::Syntax(
            "CREATE TABLE AS SELECT query has no columns".into(),
        ));
    }
    if !create.columns.is_empty() && create.columns.len() != schema_meta.len() {
        return Err(DbError::TypeMismatch(format!(
            "CREATE TABLE column list has {} columns but query produces {}",
            create.columns.len(),
            schema_meta.len()
        )));
    }

    let mut columns = Vec::with_capacity(schema_meta.len() + 1);
    let mut pk_sets: Vec<(Vec<usize>, ConstraintState)> = Vec::new();
    let mut pk_constraint_name: Option<String> = None;
    let mut unique_sets: Vec<(Option<String>, Vec<usize>, ConstraintState)> = Vec::new();
    let mut constraints: Vec<ConstraintSpec> = Vec::new();
    let mut declared: Vec<Declared<'_>> = Vec::new();

    let frontend = config.frontend();
    for (idx, meta) in schema_meta.iter().enumerate() {
        let (col_name, spelling, data_type, nullable, default_sql, declared_type) =
            if let Some(ast_col) = create.columns.get(idx) {
                let spec = frontend.lower_column(ast_col, None)?;
                if spec.generated.is_some() || spec.identity.is_some() {
                    return Err(DbError::Unsupported(
                        "generated columns are not supported in CREATE TABLE ... AS".into(),
                    ));
                }
                constraints.extend(spec.constraints);
                let default_sql = spec.default.as_ref().map(|expr| {
                    config
                        .frontend()
                        .expression_text(source, Some(&ast_col.name.value), expr)
                });
                (
                    spec.name,
                    crate::parser::raw_spelling(&ast_col.name),
                    spec.data_type.unwrap_or_else(|| meta.data_type.clone()),
                    spec.nullable,
                    default_sql,
                    spec.declared_type,
                )
            } else {
                let col_name = if config.semantics().upper_cases_view_columns {
                    meta.name.to_uppercase()
                } else {
                    meta.name.clone()
                };
                if col_name.is_empty() {
                    return Err(DbError::Rule(trixdb_core::Rule::ViewColumnNeedsAlias));
                }
                (
                    col_name,
                    meta.name.clone(),
                    meta.data_type.clone(),
                    meta.nullable,
                    None,
                    None,
                )
            };
        if columns.iter().any(|c: &ColumnDef| c.name == col_name) {
            return Err(DbError::ColumnAlreadyExists(col_name.to_string()));
        }
        let mut col = ColumnDef::visible(col_name, data_type, nullable)?;
        col.spelling = spelling;
        if let Some(declared_type) = declared_type {
            col.set_declared(declared_type)?;
        }
        col.default_sql = default_sql;
        columns.push(col);
    }

    for constraint in &create.constraints {
        constraints.push(frontend.lower_constraint(constraint)?);
    }
    apply_oracle_constraint_states(&mut constraints, hints);
    for constraint in &constraints {
        match constraint {
            ConstraintSpec::PrimaryKey {
                name,
                columns: names,
                state,
            } => {
                pk_sets.push((column_positions(&columns, names)?, *state));
                if name.is_some() {
                    pk_constraint_name.clone_from(name);
                }
            }
            ConstraintSpec::Unique {
                name,
                columns: names,
                state,
            } => unique_sets.push((name.clone(), column_positions(&columns, names)?, *state)),
            ConstraintSpec::Check {
                name,
                column,
                check,
                state,
            } => declared.push(Declared::Check {
                name: name.clone(),
                column: column
                    .as_ref()
                    .map(|column| column_position(&columns, column))
                    .transpose()?,
                check,
                state: state.normalized(),
            }),
            ConstraintSpec::ForeignKey {
                name,
                columns: names,
                key,
                state,
            } => declared.push(Declared::ForeignKey {
                name: name.clone(),
                columns: names
                    .iter()
                    .map(|column| column_position(&columns, column))
                    .collect::<Result<_, _>>()?,
                key,
                state: state.normalized(),
            }),
            ConstraintSpec::Index { .. } => {
                return Err(DbError::Unsupported(
                    "indexes are not supported in CREATE TABLE ... AS".into(),
                ));
            }
        }
    }

    let declared_pk: Option<(Vec<usize>, ConstraintState)> = match pk_sets.len() {
        0 => None,
        1 => Some(pk_sets.remove(0)),
        _ => {
            return Err(DbError::PrimaryKeyExists);
        }
    };
    let declared_pk_cols = declared_pk.as_ref().map(|(cols, _)| cols.clone());
    let pk_state = declared_pk
        .as_ref()
        .map(|(_, state)| state.normalized())
        .unwrap_or(ConstraintState::ENABLED_VALIDATED);
    let has_enabled_pk = declared_pk.as_ref().is_some_and(|(_, state)| state.enabled);
    let has_user_pk = has_enabled_pk;
    if has_enabled_pk {
        for index in declared_pk_cols.as_deref().unwrap_or_default() {
            columns[*index].nullable = false;
        }
    }
    reject_zoned_key(
        &columns,
        declared_pk_cols
            .as_deref()
            .unwrap_or_default()
            .iter()
            .copied(),
    )?;
    for (_, unique, _) in &unique_sets {
        reject_zoned_key(&columns, unique.iter().copied())?;
    }

    let mut primary_key = declared_pk_cols.clone().unwrap_or_default();
    if !has_enabled_pk {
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
    if let Some(pk_cols) = declared_pk_cols {
        let kind = if pk_state.enabled {
            IndexKind::PrimaryAlias
        } else {
            IndexKind::Secondary
        };
        indexes.push(IndexDef {
            id: next_index_id,
            name: pk_constraint_name
                .clone()
                .unwrap_or_else(|| format!("SYS_C{table_id}_PK")),
            columns: pk_cols
                .iter()
                .map(|column_idx| IndexColumnDef {
                    column_idx: *column_idx,
                    desc: false,
                })
                .collect(),
            unique: true,
            kind,
            nulls: config.semantics().unique_nulls,
            spelling: String::new(),
            constraint: Some(ConstraintProvenance::PrimaryKey),
            state: pk_state,
        });
        next_index_id += 1;
    }
    for (ordinal, (constraint_name, column_indexes, state)) in unique_sets.into_iter().enumerate() {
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
            nulls: config.semantics().unique_nulls,
            spelling: String::new(),
            constraint: Some(ConstraintProvenance::Unique),
            state: state.normalized(),
        });
        next_index_id += 1;
    }
    let _ = next_index_id;

    let mut table = TableDef {
        id: table_id,
        schema,
        spelling: crate::parser::raw_object_spelling(&create.name).unwrap_or_default(),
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
    define(&mut table, declared, catalog, config, source)?;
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
            &crate::rights::FunctionOutput::default(),
            compiler,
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
                    let val = trixdb_rowstore::values::coerce_column(raw, col)?;
                    if !col.nullable && val.is_null() {
                        return Err(DbError::NotNullViolation(
                            format!("{}.{}", table.qualified_name(), col.name).into(),
                        ));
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
                    let (low, high) = trixdb_rowstore::partition_runtime::anchored_bucket_bounds(
                        ts,
                        spec.interval_unit,
                        spec.interval_count,
                        spec.transition_bound,
                    )?;
                    let id = allocate_counter_range(storage, "PARTITION_ID", 1, 1)?;
                    storage.ensure_partition(id)?;
                    let part = PartitionMeta {
                        id,
                        name: trixdb_rowstore::partition_runtime::partition_name(
                            low,
                            spec.interval_unit,
                        ),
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
#[allow(clippy::too_many_arguments)]
pub fn create_materialized_view(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    rights: &std::sync::Arc<crate::rights::RightsContext>,
    create: &CreateView,
    source: &str,
    compiler: &dyn trixdb_compiler_port::Compiler,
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
    let query_sql = config.frontend().view_query_text(source, &create.query);
    let parsed = crate::parser::parse_statement(
        &format!("CREATE TABLE {} AS {query_sql}", create.name),
        config.dialect,
    )?;
    let sqlparser::ast::Statement::CreateTable(table) = parsed.statement else {
        return Err(DbError::Internal(
            "materialized view build did not parse as CREATE TABLE".into(),
        ));
    };
    let Some(built) = create_table_as_select(
        txn, storage, catalog, config, rights, &table, None, None, source, compiler,
    )?
    else {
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
    let view_spelling = crate::parser::raw_object_spelling(&create.name);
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
            rights: crate::rights::as_plan_rights(std::sync::Arc::clone(rights)),
            slots: None,
            virtual_relation: crate::sysrel::open_relation,
            subquery_runner: crate::subquery_runner::build_subquery_runner,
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
        let inferred_fold =
            config.semantics().folds_inferred_names && index >= explicit_names.len();
        let column_name = explicit_names.get(index).cloned().unwrap_or_else(|| {
            if inferred_fold {
                crate::dialect::fold_unquoted(&runtime.name, config.dialect)
            } else {
                runtime.name.clone()
            }
        });
        if !seen.insert(column_name.clone()) {
            return Err(DbError::ColumnAlreadyExists(column_name.to_string()));
        }
        let mut column = ColumnDef::visible(
            column_name.clone(),
            runtime.data_type.clone(),
            runtime.nullable,
        )?;
        if inferred_fold && runtime.name != column_name {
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
        query_sql: config.frontend().view_query_text(source, &create.query),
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
        return Err(DbError::IndexAlreadyExists(format!(
            "{schema}.{index_name}"
        )));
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
        nulls: config.semantics().unique_nulls,
        spelling: crate::parser::raw_object_spelling(name_object).unwrap_or_default(),
        // A standalone CREATE [UNIQUE] INDEX is never a constraint — Oracle
        // and MySQL agree: only in-table declarations produce constraint rows.
        constraint: None,
        state: ConstraintState::ENABLED_VALIDATED,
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
                return Err(DbError::UniqueViolation(
                    format!("existing rows violate unique index {}", index.name).into(),
                ));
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
                    config
                        .frontend()
                        .parse_scalar_expression(sql)
                        .is_ok_and(|parsed| normalized_expr_text(&parsed.to_string()) == wanted)
                })
        {
            return Ok(column.name.clone());
        }
    }
    let scope = table.scope(None);
    validate_virtual_expr(expr, &scope, config)?;
    let mut binder = Binder::new(
        &[],
        config,
        config.frontend(),
        trixdb_frontend_support::bind::BindLayout::empty(),
    );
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
        column_extras.generated_expr_sql =
            Some(config.frontend().expression_text(source, None, expr));
        column_extras.generated_creation = Some(crate::config::CreationContext::capture(config));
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
                trixdb_rowstore::values::coerce_column(computed, &table.columns[insert_pos])?,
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
            && !table.columns[column_idx]
                .name
                .starts_with(FUNCTION_INDEX_PREFIX)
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
                for trigger in crate::trigger::triggers_on(
                    catalog,
                    crate::trigger_compiler::compiler(),
                    &table.schema,
                    &table.name,
                ) {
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
                    return Err(DbError::Rule(trixdb_core::Rule::IndexEnforcesKey(
                        index.name.clone(),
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
    let mut binder = Binder::new(
        &[],
        config,
        config.frontend(),
        trixdb_frontend_support::bind::BindLayout::empty(),
    );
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
        return Err(DbError::Syntax(
            "ALTER SEQUENCE requires at least one option".into(),
        ));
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
        return Err(DbError::DropTargetMissing {
            kind: if public {
                ObjectKind::PublicSynonym
            } else {
                ObjectKind::Synonym
            },
            name: format!("{schema}.{name}"),
        });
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
    compiler: &dyn trixdb_compiler_port::Compiler,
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
                    let extras = catalog.table_extras(table.id).cloned().unwrap_or_default();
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
                        compiler,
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
                    &[config.frontend().lower_constraint(constraint)?],
                    source,
                        compiler,
                )?;
                modified_table = true;
            }
            AlterTableOperation::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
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
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
                let cname = normalize_ident(name, config.dialect);
                alter_drop_constraint(
                    txn, storage, catalog, &mut table, &cname, *if_exists, cascade,
                )?;
                modified_table = true;
            }
            AlterTableOperation::DropPrimaryKey { drop_behavior } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
                let pk_name = table
                    .indexes
                    .iter()
                    .find(|i| i.constraint == Some(ConstraintProvenance::PrimaryKey))
                    .map(|i| i.name.clone())
                    .ok_or(DbError::ConstraintMissing {
                        name: None,
                        action: ConstraintAction::Drop,
                    })?;
                alter_drop_constraint(txn, storage, catalog, &mut table, &pk_name, false, cascade)?;
                modified_table = true;
            }
            AlterTableOperation::DropForeignKey {
                name,
                drop_behavior,
            } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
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
                let options: Vec<&sqlparser::ast::ColumnOption> = options.iter().collect();
                let change =
                    config
                        .frontend()
                        .lower_change(col_name, Some(data_type), &options, false)?;
                alter_modify_columns(
                    txn,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    &[change],
                    source,
                )?;
                modified_table = true;
            }
            AlterTableOperation::AlterColumn { column_name, op } => {
                alter_column_op(
                    txn,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    column_name,
                    op,
                    source,
                )?;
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
                    return Err(DbError::ConstraintMissing {
                        name: Some(cname.to_string()),
                        action: ConstraintAction::Validate,
                    });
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
    compiler: &dyn trixdb_compiler_port::Compiler,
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
                        compiler,
                )?;
            }
            OracleAlterTableOp::AddConstraint(constraint) => {
                alter_add_constraints(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &[config.frontend().lower_constraint(constraint)?],
                    source,
                        compiler,
                )?;
            }
            OracleAlterTableOp::SetConstraintState { name, state } => {
                let cname = normalize_ident(name, config.dialect);
                alter_set_constraint_state(
                    txn,
                    storage,
                    catalog,
                    config,
                    &mut table,
                    &cname,
                    state.normalized(),
                        compiler,
                )?;
            }
            OracleAlterTableOp::ModifyColumns(cols) => {
                let changes = cols
                    .iter()
                    .map(|item| {
                        let options: Vec<&sqlparser::ast::ColumnOption> =
                            item.options.iter().map(|def| &def.option).collect();
                        config.frontend().lower_change(
                            &item.name,
                            item.data_type.as_ref(),
                            &options,
                            item.default_on_null,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                alter_modify_columns(
                    txn,
                    catalog,
                    config,
                    &mut table,
                    &mut extras,
                    &changes,
                    source,
                )?;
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

fn validate_unique_constraint_rows(
    table: &TableDef,
    index: &IndexDef,
    rows: &[Vec<Value>],
) -> Result<(), DbError> {
    let mut seen = HashSet::new();
    for row in rows {
        let values = table.index_values(index, row);
        if !index.nulls.guard_required(&values) {
            continue;
        }
        let canonical = table.canonical_index(index, &values)?;
        let bytes = key_codec::encode_composite_key(&canonical, &[]);
        if !seen.insert(bytes) {
            return Err(DbError::Rule(trixdb_core::Rule::EnableUniqueViolation));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn alter_set_constraint_state(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    name: &str,
    state: ConstraintState,
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<(), DbError> {
    if let Some(pos) = table
        .indexes
        .iter()
        .position(|i| i.constraint.is_some() && i.name == name)
    {
        let provenance = table.indexes[pos].constraint.expect("checked");
        if !state.enabled {
            if provenance == ConstraintProvenance::PrimaryKey
                && table.indexes[pos].kind == IndexKind::PrimaryAlias
            {
                let old_table = table.clone();
                let raw_rows = scan_all_table_rows_raw(txn, &old_table)?;
                for (part, key, values) in &raw_rows {
                    delete_row_and_indexes(txn, &old_table, *part, key.clone(), values)?;
                }
                table.indexes[pos].kind = IndexKind::Secondary;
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
                    let first = allocate_table_rowids(storage, table.id, raw_rows.len() as u64)?;
                    for (i, (part, _, mut values)) in raw_rows.into_iter().enumerate() {
                        let rowid = Value::Int64(first + i as i64);
                        if rowid_slot < values.len() {
                            values[rowid_slot] = rowid;
                        } else {
                            values.push(rowid);
                        }
                        write_row_and_indexes_visible(txn, catalog, table, part, &values)?;
                    }
                }
            }
            table.indexes[pos].state = ConstraintState::DISABLED;
            return Ok(());
        }
        if provenance == ConstraintProvenance::PrimaryKey {
            let pk_cols: Vec<usize> = table.indexes[pos]
                .columns
                .iter()
                .map(|c| c.column_idx)
                .collect();
            let physical_hidden = table.primary_key.len() == 1
                && table
                    .columns
                    .get(table.primary_key[0])
                    .is_some_and(|c| c.hidden && c.name == "_ROWID");
            let raw_rows = scan_all_table_rows_raw(txn, table)?;
            if state.validated {
                for (_, _, values) in &raw_rows {
                    for &slot in &pk_cols {
                        if values.get(slot).is_none_or(Value::is_null) {
                            return Err(DbError::ColumnHasNulls {
                                column: table.columns.get(slot).map(|c| c.name.clone()),
                            });
                        }
                    }
                }
                let row_values: Vec<Vec<Value>> =
                    raw_rows.iter().map(|(_, _, v)| v.clone()).collect();
                validate_unique_constraint_rows(table, &table.indexes[pos], &row_values)?;
            }
            if physical_hidden && state.validated {
                let old_table = table.clone();
                let rowid_slot = table.primary_key[0];
                for (part, key, values) in &raw_rows {
                    delete_row_and_indexes(txn, &old_table, *part, key.clone(), values)?;
                }
                let removable = rowid_slot + 1 == table.columns.len()
                    && table.columns[rowid_slot].hidden
                    && table.columns[rowid_slot].name == "_ROWID";
                if removable {
                    table.columns.pop();
                }
                table.primary_key = pk_cols.clone();
                for &slot in &pk_cols {
                    table.columns[slot].nullable = false;
                }
                table.indexes[pos].kind = IndexKind::PrimaryAlias;
                table.indexes[pos].state = state;
                for (part, _, values) in raw_rows {
                    let values = if removable {
                        values[..table.columns.len()].to_vec()
                    } else {
                        values
                    };
                    write_row_and_indexes_visible(txn, catalog, table, part, &values)?;
                }
                return Ok(());
            }
            table.indexes[pos].state = state;
            return Ok(());
        }
        let index = table.indexes[pos].clone();
        if state.validated {
            let raw_rows = scan_all_table_rows_raw(txn, table)?;
            let row_values: Vec<Vec<Value>> = raw_rows.iter().map(|(_, _, v)| v.clone()).collect();
            validate_unique_constraint_rows(table, &index, &row_values)?;
            backfill_unique_index(txn, catalog, table, &index).map_err(|error| match error {
                DbError::UniqueViolation(_) => {
                    DbError::Rule(trixdb_core::Rule::EnableUniqueViolation)
                }
                other => other,
            })?;
        }
        table.indexes[pos].state = state;
        return Ok(());
    }
    if let Some(pos) = table.checks.iter().position(|c| c.name == name) {
        if state.enabled && state.validated {
            let mut check = table.checks[pos].clone();
            check.state = state;
            let mut temp = table.clone();
            temp.checks = vec![check];
            temp.foreign_keys.clear();
            let raw_rows = scan_all_table_rows_raw(txn, table)?;
            if !raw_rows.is_empty() {
                temp.definition_version = temp.definition_version.wrapping_add(1);
                let mut stmt = crate::constraints::Statement::new(
                    catalog,
                    &temp,
                    &crate::rights::FunctionOutput::default(),
                    compiler,
                )?;
                for (_, _, values) in &raw_rows {
                    if let Err(error) = stmt.row_written(values) {
                        return Err(match error {
                            DbError::CheckViolation { .. } => {
                                DbError::Rule(trixdb_core::Rule::EnableCheckViolation)
                            }
                            other => other,
                        });
                    }
                }
            }
        }
        table.checks[pos].state = state;
        return Ok(());
    }
    if let Some(pos) = table.foreign_keys.iter().position(|f| f.name == name) {
        if state.enabled && state.validated {
            let mut key = table.foreign_keys[pos].clone();
            key.state = state;
            let raw_rows = scan_all_table_rows_raw(txn, table)?;
            let row_values: Vec<Vec<Value>> = raw_rows.iter().map(|(_, _, v)| v.clone()).collect();
            crate::constraints::validate_foreign_key_rows(txn, catalog, table, &key, &row_values)
                .map_err(|error| match error {
                DbError::ForeignKeyParentMissing(_) => {
                    DbError::Rule(trixdb_core::Rule::EnableForeignKeyViolation)
                }
                other => other,
            })?;
        }
        table.foreign_keys[pos].state = state;
        return Ok(());
    }
    let _ = config;
    Err(DbError::ConstraintMissing {
        name: Some(name.to_string()),
        action: ConstraintAction::Validate,
    })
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

fn scan_all_table_rows_raw(txn: &Transaction, table: &TableDef) -> Result<Vec<RawRow>, DbError> {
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
    _table: &TableDef,
    default_sql: Option<&str>,
    creation: &crate::config::CreationContext,
    target_column: &ColumnDef,
    currval: &mut trixdb_executor::seqproj::SequenceCurrval,
) -> Result<Value, DbError> {
    let Some(sql) = default_sql else {
        return Ok(Value::Null);
    };
    let creation_config = creation.binding_config();
    let expr = creation_config.frontend().parse_scalar_expression(sql)?;
    let mut binder = Binder::new(
        &[],
        &creation_config,
        creation_config.frontend(),
        trixdb_frontend_support::bind::BindLayout::empty(),
    );
    binder.allow_sequence_refs = true;
    let bound = binder.bind(&expr, &Scope::default())?;
    let resolved = trixdb_executor::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?;
    let materialized =
        trixdb_executor::seqproj::allocate_for_row_exprs(storage, catalog, &resolved, currval)?;
    let val = materialized[0].eval(&Row::new(Vec::new()))?;
    trixdb_rowstore::values::coerce_column(val, target_column)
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

#[allow(clippy::too_many_arguments)]
fn alter_add_columns(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    extras: &mut TableExtras,
    items: &[(AstColumnDef, bool)],
    source: &str,
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<(), DbError> {
    for (ast_col, default_on_null) in items {
        let spec = config.frontend().lower_column(ast_col, None)?;
        let col_name = spec.name;
        if table
            .column_index(&col_name)
            .is_some_and(|idx| !table.columns[idx].hidden)
        {
            return Err(DbError::ColumnAlreadyExists(col_name));
        }
        let data_type = spec.data_type.ok_or_else(|| {
            DbError::Unsupported(format!("column `{col_name}` needs a data type"))
        })?;
        let nullable = spec.nullable;
        let mut default_sql = spec.default.as_ref().map(|expr| {
            config
                .frontend()
                .expression_text(source, Some(&ast_col.name.value), expr)
        });
        let identity_spec = spec
            .identity
            .map(|identity| (identity_generation(identity.kind), identity.options));
        let virtual_expr = spec.generated;

        let has_rows = table_has_any_rows(txn, table)?;
        if !nullable
            && default_sql.is_none()
            && identity_spec.is_none()
            && virtual_expr.is_none()
            && has_rows
        {
            return Err(DbError::Rule(
                trixdb_core::Rule::MandatoryColumnNeedsEmptyTable,
            ));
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
            extras.columns.entry(col_name.clone()).or_default().identity = Some(IdentityDef {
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
            column_extras.generated_expr_sql = Some(config.frontend().expression_text(
                source,
                Some(&ast_col.name.value),
                expr,
            ));
            column_extras.generated_creation =
                Some(crate::config::CreationContext::capture(config));
        }

        shift_slots_for_insert(table, insert_pos);
        let mut new_col = ColumnDef::visible(col_name.clone(), data_type, nullable)?;
        new_col.spelling = crate::parser::raw_spelling(&ast_col.name);
        if let Some(declared_type) = spec.declared_type {
            new_col.set_declared(declared_type)?;
        }
        new_col.default_sql = default_sql;
        if new_col.default_sql.is_some() {
            new_col.default_creation = Some(crate::config::CreationContext::capture(config));
        }
        table.columns.insert(insert_pos, new_col);

        if has_rows {
            let rows = scan_all_table_rows_raw(txn, table)?;
            let mut currval = trixdb_executor::seqproj::SequenceCurrval::new();
            let virtual_bound = if let Some(expr) = &virtual_expr {
                let mut binder = Binder::new(
                    &[],
                    config,
                    config.frontend(),
                    trixdb_frontend_support::bind::BindLayout::empty(),
                );
                Some(binder.bind(expr, &table.scope(None))?)
            } else {
                None
            };
            for (part_id, row_key, mut values) in rows {
                let val = if let Some(bound) = &virtual_bound {
                    let mut padded = values.clone();
                    padded.insert(insert_pos, Value::Null);
                    let eval_val = bound.eval(&Row::new(padded))?;
                    trixdb_rowstore::values::coerce_column(eval_val, &table.columns[insert_pos])?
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
        alter_add_constraints(
            txn,
            storage,
            catalog,
            config,
            table,
            &spec.constraints,
            source,
                compiler,
        )?;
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
    if constraint_exists(table, name) || table.indexes.iter().any(|i| i.name == name) {
        return Err(DbError::ConstraintNameInUse(name.to_string()));
    }
    for other in catalog
        .tables()
        .filter(|t| t.schema == table.schema && t.id != table.id)
    {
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
                return Err(DbError::UniqueViolation(
                    format!("existing rows violate unique constraint {}", index.name).into(),
                ));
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

fn backfill_index_entries_only(
    txn: &mut Transaction,
    table: &TableDef,
    index: &IndexDef,
) -> Result<(), DbError> {
    let desc: Vec<bool> = index.columns.iter().map(|c| c.desc).collect();
    let raw_rows = scan_all_table_rows_raw(txn, table)?;
    for (part_id, _, values) in raw_rows {
        let index_values = table.index_values(index, &values);
        let key_values = table.canonical_index(index, &index_values)?;
        let pk_values = table.canonical_pk(&table.pk_values(&values))?;
        let key = key_codec::index_key(table.id, index.id, &key_values, &desc, &pk_values);
        txn.put(part_id, key, Vec::new());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn alter_add_constraints(
    txn: &mut Transaction,
    storage: &Storage,
    catalog: &CatalogState,
    config: &LanguageState,
    table: &mut TableDef,
    constraints: &[ConstraintSpec],
    source: &str,
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<(), DbError> {
    let _ = storage;
    for constraint in constraints {
        match constraint {
            ConstraintSpec::PrimaryKey {
                name,
                columns,
                state,
            } => {
                if table
                    .indexes
                    .iter()
                    .any(|i| i.constraint == Some(ConstraintProvenance::PrimaryKey))
                {
                    return Err(DbError::PrimaryKeyExists);
                }
                let state = state.normalized();
                let pk_cols = column_positions(&table.columns, columns)?;
                reject_zoned_key(&table.columns, pk_cols.iter().copied())?;
                let cname = match name {
                    Some(name) => {
                        ensure_constraint_name_available(table, catalog, name)?;
                        name.clone()
                    }
                    None => format!("SYS_C{}_PK", table.id),
                };
                let next_index_id = table.indexes.iter().map(|i| i.id).max().unwrap_or(0) + 1;
                if !state.enabled {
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
                        kind: IndexKind::Secondary,
                        nulls: config.semantics().unique_nulls,
                        spelling: String::new(),
                        constraint: Some(ConstraintProvenance::PrimaryKey),
                        state,
                    });
                    continue;
                }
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
                    nulls: config.semantics().unique_nulls,
                    spelling: String::new(),
                    constraint: Some(ConstraintProvenance::PrimaryKey),
                    state,
                });
                if !rows.is_empty() {
                    rebuild_rows_and_indexes_for_new_pk(txn, catalog, &old_table, table)?;
                }
            }
            ConstraintSpec::Unique {
                name,
                columns,
                state,
            } => {
                let state = state.normalized();
                let uq_cols = column_positions(&table.columns, columns)?;
                reject_zoned_key(&table.columns, uq_cols.iter().copied())?;
                let cname = match name {
                    Some(name) => {
                        ensure_constraint_name_available(table, catalog, name)?;
                        name.clone()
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
                    nulls: config.semantics().unique_nulls,
                    spelling: String::new(),
                    constraint: Some(ConstraintProvenance::Unique),
                    state,
                };
                if state.enabled && state.validated {
                    backfill_unique_index(txn, catalog, table, &index)?;
                } else {
                    backfill_index_entries_only(txn, table, &index)?;
                }
                table.indexes.push(index);
            }
            ConstraintSpec::Check {
                name,
                column,
                check,
                state,
            } => {
                let state = state.normalized();
                let cname = name.clone();
                let column = column
                    .as_ref()
                    .map(|column| column_position(&table.columns, column))
                    .transpose()?;
                if let Some(norm) = &cname {
                    ensure_constraint_name_available(table, catalog, norm)?;
                }
                let mut temp = table.clone();
                temp.checks.clear();
                temp.foreign_keys.clear();
                define(
                    &mut temp,
                    vec![Declared::Check {
                        name: cname,
                        column,
                        check,
                        state,
                    }],
                    catalog,
                    config,
                    source,
                )?;
                let mut new_check = temp.checks.remove(0);
                if name.is_none() {
                    new_check.name = format!("SYS_C{}_C{}", table.id, table.checks.len());
                    temp.checks.push(new_check.clone());
                } else {
                    temp.checks.push(new_check.clone());
                }
                let rows = scan_all_table_rows_raw(txn, table)?;
                if state.enabled && state.validated && !rows.is_empty() {
                    temp.definition_version = temp.definition_version.wrapping_add(1);
                    let mut stmt = crate::constraints::Statement::new(
                        catalog,
                        &temp,
                        &crate::rights::FunctionOutput::default(),
                        compiler,
                    )?;
                    for (_, _, values) in &rows {
                        stmt.row_written(values)?;
                    }
                }
                table.checks.push(new_check);
            }
            ConstraintSpec::ForeignKey {
                name,
                columns,
                key,
                state,
            } => {
                let state = state.normalized();
                let cname = name.clone();
                if let Some(norm) = &cname {
                    ensure_constraint_name_available(table, catalog, norm)?;
                }
                let cols = columns
                    .iter()
                    .map(|col| {
                        table
                            .column_index(col)
                            .filter(|idx| !table.columns[*idx].hidden)
                            .ok_or_else(|| DbError::ColumnNotFound(col.clone()))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let mut temp = table.clone();
                temp.checks.clear();
                temp.foreign_keys.clear();
                define(
                    &mut temp,
                    vec![Declared::ForeignKey {
                        name: cname,
                        columns: cols,
                        key,
                        state,
                    }],
                    catalog,
                    config,
                    source,
                )?;
                let mut new_fk = temp.foreign_keys.remove(0);
                if name.is_none() {
                    new_fk.name = format!("SYS_C{}_F{}", table.id, table.foreign_keys.len());
                }
                temp.foreign_keys.push(new_fk.clone());
                let rows = scan_all_table_rows_raw(txn, table)?;
                if state.enabled && state.validated && !rows.is_empty() {
                    let mut stmt = crate::constraints::Statement::new(
                        catalog,
                        &temp,
                        &crate::rights::FunctionOutput::default(),
                        compiler,
                    )?;
                    for (_, _, values) in &rows {
                        stmt.row_written(values)?;
                    }
                    stmt.verify_written(txn)?;
                }
                table.foreign_keys.push(new_fk);
            }
            ConstraintSpec::Index { .. } => {
                return Err(DbError::Unsupported(
                    "index constraints are not supported in ALTER TABLE".into(),
                ));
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
                child.foreign_keys.retain(|k| k.name != fk.name);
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
                let first_rowid = allocate_table_rowids(storage, table.id, raw_rows.len() as u64)?;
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
    Err(DbError::ConstraintMissing {
        name: Some(name.to_string()),
        action: ConstraintAction::Drop,
    })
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
        return Err(DbError::Rule(
            trixdb_core::Rule::ColumnInMultiColumnConstraint,
        ));
    }
    for index in &table.indexes {
        if index
            .columns
            .iter()
            .any(|c| drop_slots.contains(&c.column_idx))
            && index.columns.len() > 1
            && !cascade
        {
            return Err(DbError::Rule(
                trixdb_core::Rule::ColumnInMultiColumnConstraint,
            ));
        }
    }
    for fk in &table.foreign_keys {
        if fk.columns.iter().any(|s| drop_slots.contains(s)) && fk.columns.len() > 1 && !cascade {
            return Err(DbError::Rule(
                trixdb_core::Rule::ColumnInMultiColumnConstraint,
            ));
        }
    }

    // Read existing rows before modifying structure.
    let old_table = table.clone();
    let raw_rows = scan_all_table_rows_raw(txn, &old_table)?;
    for (part_id, row_key, values) in &raw_rows {
        delete_row_and_indexes(txn, &old_table, *part_id, row_key.clone(), values)?;
    }

    // Drop indexes referencing any dropped column.
    table.indexes.retain(|idx| {
        !idx.columns
            .iter()
            .any(|c| drop_slots.contains(&c.column_idx))
    });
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
            && let Some(seq) = catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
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
        if table
            .partition
            .as_ref()
            .is_some_and(|p| p.column_idx == idx)
        {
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
        table.foreign_keys.retain(|fk| !fk.columns.contains(&idx));
        let old_name = table.columns[idx].name.clone();
        delete_column_comment(txn, &table.schema, &table.name, &old_name);
        if let Some(col_ext) = extras.columns.remove(&old_name)
            && let Some(identity) = col_ext.identity
            && let Some(seq) = catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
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
    changes: &[ColumnChange],
    source: &str,
) -> Result<(), DbError> {
    for item in changes {
        let col_name = item.name.clone();
        let col_idx = table
            .column_index(&col_name)
            .filter(|i| !table.columns[*i].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        let mut raw_rows: Option<Vec<RawRow>> = None;

        if let Some(new_type) = item.data_type.clone() {
            let old_type = table.columns[col_idx].data_type.clone();
            // A MySQL MODIFY can change only the declared width (INT to
            // BIGINT, both i64 canonically): the declaration and what it
            // enforces must follow, and every stored value must satisfy it
            // before anything is written.
            // Outside MySQL a changed type has no declaration: the old text no
            // longer describes the column.
            let new_declared = if let Some(declared) = item.declared_type.clone() {
                declared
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
                    return Err(DbError::Rule(trixdb_core::Rule::ModifyTypeNeedsEmptyColumn));
                }
                let mut updated_rows = Vec::with_capacity(rows.len());
                let mut any_value_changed = false;
                let mut target = table.columns[col_idx].clone();
                target.declared = new_declared;
                target.set_data_type(new_type)?;
                for (part_id, row_key, mut values) in rows {
                    let coerced =
                        trixdb_rowstore::values::coerce_column(values[col_idx].clone(), &target)?;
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

        for edit in &item.edits {
            match edit {
                ColumnEdit::NotNull => {
                    let rows = match raw_rows.take() {
                        Some(r) => r,
                        None => scan_all_table_rows_raw(txn, table)?,
                    };
                    if rows
                        .iter()
                        .any(|(_, _, v)| v.get(col_idx).is_none_or(Value::is_null))
                    {
                        return Err(DbError::Rule(trixdb_core::Rule::ConstraintNullValues));
                    }
                    raw_rows = Some(rows);
                    table.columns[col_idx].nullable = false;
                }
                ColumnEdit::Null => {
                    if table.primary_key.contains(&col_idx) {
                        return Err(DbError::Rule(trixdb_core::Rule::PrimaryKeyColumnNull(
                            table.columns[col_idx].name.clone(),
                        )));
                    }
                    table.columns[col_idx].nullable = true;
                }
                ColumnEdit::Default(expr) => {
                    table.columns[col_idx].default_sql = Some(config.frontend().expression_text(
                        source,
                        Some(&item.written.value),
                        expr,
                    ));
                    table.columns[col_idx].default_creation =
                        Some(crate::config::CreationContext::capture(config));
                }
            }
        }
        if item.default_on_null {
            extras.columns.entry(col_name).or_default().default_on_null = true;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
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
    let change = |data_type, edits| ColumnChange {
        written: column_name.clone(),
        name: col_name.clone(),
        data_type,
        declared_type: None,
        edits,
        default_on_null: false,
    };
    match op {
        AlterColumnOperation::SetNotNull => {
            let m = change(None, vec![ColumnEdit::NotNull]);
            alter_modify_columns(txn, _catalog, config, table, extras, &[m], source)
        }
        AlterColumnOperation::DropNotNull => {
            let m = change(None, vec![ColumnEdit::Null]);
            alter_modify_columns(txn, _catalog, config, table, extras, &[m], source)
        }
        AlterColumnOperation::SetDefault { value } => {
            let serialized = value.to_string();
            if serialized.contains('\u{1}') {
                return Err(DbError::Unsupported(
                    "parameters are not supported in stored column defaults".into(),
                ));
            }
            table.columns[col_idx].default_sql = Some(config.frontend().expression_text(
                source,
                Some(&column_name.value),
                value,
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
            let mut m = config
                .frontend()
                .lower_change(column_name, Some(data_type), &[], false)?;
            m.name = col_name.clone();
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
    table.columns[col_idx].spelling = crate::parser::raw_spelling(new_ident);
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
        return Err(DbError::Rule(trixdb_core::Rule::RenameAcrossSchemas));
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
    txn.delete(0, key_codec::meta_name_index_key(&table.schema, &old_name));
    table.name = new_name;
    table.spelling = crate::parser::raw_object_spelling(target_name).unwrap_or_default();
    Ok(())
}

/// Execute MySQL `RENAME TABLE old TO new [, ...]` atomically over the DDL
/// transaction, including swaps of existing table names.
pub fn rename_tables(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    renames: &[sqlparser::ast::RenameTable],
) -> Result<(), DbError> {
    if renames.is_empty() {
        return Err(DbError::Syntax(
            "RENAME TABLE requires at least one table".into(),
        ));
    }
    struct Pending {
        old_schema: String,
        old_name: String,
        new_schema: String,
        new_name: String,
        spelling: String,
        table: TableDef,
        table_comment: Option<String>,
        column_comments: Vec<(String, String)>,
    }
    let mut leaving: HashSet<(String, String)> = HashSet::new();
    let mut pending: Vec<Pending> = Vec::with_capacity(renames.len());
    for entry in renames {
        let old_parts = object_name_parts(&entry.old_name, config)?;
        let (old_schema, old_name) = resolve_schema_name(&old_parts, config);
        let (old_schema, old_name) = catalog.resolve_object_name(&old_schema, &old_name);
        if !leaving.insert((old_schema.clone(), old_name.clone())) {
            return Err(DbError::TableAlreadyExists(format!(
                "duplicate RENAME source {old_schema}.{old_name}"
            )));
        }
        let source = catalog
            .table(&old_schema, &old_name)
            .ok_or_else(|| DbError::TableNotFound(format!("{old_schema}.{old_name}")))?;
        let new_parts = object_name_parts(&entry.new_name, config)?;
        let (new_schema, new_name) = resolve_schema_name(&new_parts, config);
        let (new_schema, new_name) = catalog.resolve_object_name(&new_schema, &new_name);
        let table_comment = catalog
            .table_comment(&old_schema, &old_name)
            .map(str::to_string);
        let column_comments = source
            .columns
            .iter()
            .filter(|column| !column.hidden)
            .filter_map(|column| {
                catalog
                    .column_comment(&old_schema, &old_name, &column.name)
                    .map(|text| (column.name.clone(), text.to_string()))
            })
            .collect();
        pending.push(Pending {
            old_schema,
            old_name,
            new_schema,
            new_name,
            spelling: crate::parser::raw_object_spelling(&entry.new_name).unwrap_or_default(),
            table: source.as_ref().clone(),
            table_comment,
            column_comments,
        });
    }

    let mut targets: HashSet<(String, String)> = HashSet::new();
    for rename in &pending {
        let target = (rename.new_schema.clone(), rename.new_name.clone());
        if !targets.insert(target.clone()) {
            return Err(DbError::TableAlreadyExists(format!(
                "duplicate RENAME target {}.{}",
                target.0, target.1
            )));
        }
        let same = rename.old_schema == rename.new_schema && rename.old_name == rename.new_name;
        if !same
            && !leaving.contains(&target)
            && (catalog.table(&target.0, &target.1).is_some()
                || catalog.view(&target.0, &target.1).is_some())
        {
            return Err(DbError::TableAlreadyExists(format!(
                "object {}.{} already exists",
                target.0, target.1
            )));
        }
    }

    let mapping: std::collections::HashMap<(String, String), (String, String)> = pending
        .iter()
        .filter(|rename| {
            rename.old_schema != rename.new_schema || rename.old_name != rename.new_name
        })
        .map(|rename| {
            (
                (rename.old_schema.clone(), rename.old_name.clone()),
                (rename.new_schema.clone(), rename.new_name.clone()),
            )
        })
        .collect();

    // Rewrite foreign-key parent names. Renamed tables are updated in place
    // below; other tables that reference them are persisted here.
    for existing in catalog.tables() {
        let mut updated = existing.as_ref().clone();
        let mut changed = false;
        for fk in &mut updated.foreign_keys {
            if let Some((schema, table)) =
                mapping.get(&(fk.parent_schema.clone(), fk.parent_table.clone()))
            {
                fk.parent_schema = schema.clone();
                fk.parent_table = table.clone();
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        if let Some(rename) = pending.iter_mut().find(|r| r.table.id == updated.id) {
            rename.table = updated;
        } else {
            persist_table(txn, &updated)?;
        }
    }

    // Delete all old names/comments before writing targets so swaps never
    // erase a newly published comment or name index.
    for rename in &pending {
        if rename.old_schema == rename.new_schema && rename.old_name == rename.new_name {
            continue;
        }
        if rename.table_comment.is_some() {
            delete_table_comment(txn, &rename.old_schema, &rename.old_name);
        }
        for (column, _) in &rename.column_comments {
            delete_column_comment(txn, &rename.old_schema, &rename.old_name, column);
        }
        txn.delete(
            0,
            key_codec::meta_name_index_key(&rename.old_schema, &rename.old_name),
        );
    }

    for rename in &mut pending {
        if rename.old_schema == rename.new_schema && rename.old_name == rename.new_name {
            continue;
        }
        rename.table.schema = rename.new_schema.clone();
        rename.table.name = rename.new_name.clone();
        rename.table.spelling = rename.spelling.clone();
        persist_table(txn, &rename.table)?;
        if let Some(comment) = &rename.table_comment {
            persist_table_comment(txn, &rename.new_schema, &rename.new_name, comment)?;
        }
        for (column, comment) in &rename.column_comments {
            persist_column_comment(txn, &rename.new_schema, &rename.new_name, column, comment)?;
        }
    }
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
    compiler: &dyn trixdb_compiler_port::Compiler,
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
            alter_table_oracle(txn, storage, catalog, config, alter, source, compiler)
        }
        OracleDdlCommand::LockTable {
            tables,
            exclusive,
            wait_seconds,
            nowait,
        } => {
            let wait = if *nowait {
                trixdb_storage::LockWait::NoWait
            } else {
                trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(
                    wait_seconds.unwrap_or(5),
                ))
            };
            let mode = if *exclusive {
                trixdb_storage::LockMode::Exclusive
            } else {
                trixdb_storage::LockMode::Shared
            };
            for name in tables {
                let parts = object_name_parts(name, config)?;
                let (schema, table) = resolve_schema_name(&parts, config);
                let (schema, table) = catalog.resolve_object_name(&schema, &table);
                let def = catalog
                    .table(&schema, &table)
                    .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{table}")))?;
                let rows = scan_all_table_rows_raw(txn, &def)?;
                for (part, row_key, _) in rows {
                    txn.lock_key((part, row_key), mode, wait)?;
                }
                let mut key = vec![0xFE, b'L'];
                key.extend_from_slice(&def.id.to_be_bytes());
                txn.lock_key((0, key), mode, wait)?;
            }
            Ok(Vec::new())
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
                    .program_unit(
                        &schema,
                        crate::catalog::ProgramUnitKind::PackageSpec,
                        &package,
                    )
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
                    return Err(DbError::TableNotFound(format!(
                        "{table_schema}.{table_name}"
                    )));
                }
                if on_view
                    != (header.timing == trixdb_dialect_oracle::plsql::TriggerTiming::InsteadOf)
                {
                    return Err(raise::trigger_type_for_object(on_view));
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
                    && callable.iter().any(|other| {
                        other != kind && catalog.program_unit(&schema, *other, &name).is_some()
                    })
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
                crate::catalog::ProgramUnitKind::Trigger => crate::catalog::RightsPolicy::Definer,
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
                    .program_unit(&schema, crate::catalog::ProgramUnitKind::PackageSpec, &name)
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
                return Err(DbError::DropTargetMissing {
                    kind: program_unit_object_kind(*kind),
                    name: format!("{schema}.{name}"),
                });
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
    compiler: &dyn trixdb_compiler_port::Compiler,
) -> Result<Option<Vec<u64>>, DbError> {
    if !config.semantics().oracle_ddl {
        return Ok(None);
    }
    let Some(cmd) = parse_oracle_ddl_statement(sql)? else {
        return Ok(None);
    };
    let partitions = execute_oracle_ddl_command(txn, storage, catalog, config, &cmd, sql, compiler)?;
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

    fn run_sql_ddl(
        storage: &Storage,
        catalog: &crate::catalog::Catalog,
        cfg: &LanguageState,
        sql: &str,
    ) {
        let mut txn = storage.begin().unwrap();
        let state = catalog.pin();
        let compiler = crate::compiler::SqlCompiler;
        if let Some(cmd) = parse_oracle_ddl_statement(sql).unwrap() {
            execute_oracle_ddl_command(&mut txn, storage, &state, cfg, &cmd, sql, &compiler).unwrap();
        } else {
            let eff = preprocess_oracle_ddl(sql).unwrap();
            let text = eff.as_ref().map(|p| p.sql.as_str()).unwrap_or(sql);
            let hints = eff.as_ref().map(|p| &p.hints);
            let parsed = parse_statement(text, cfg.dialect).unwrap();
            match &parsed.statement {
                sqlparser::ast::Statement::CreateTable(c) => {
                    create_table_with_hints(
                        &mut txn,
                        storage,
                        &state,
                        cfg,
                        &crate::rights::RightsContext::trusted(state.clone()),
                        c,
                        parsed.partition_clause.as_ref(),
                        hints,
                        sql,
                        &compiler,
                    )
                    .unwrap();
                }
                sqlparser::ast::Statement::AlterTable(a) => {
                    alter_table(&mut txn, storage, &state, cfg, a, sql, &compiler).unwrap();
                }
                sqlparser::ast::Statement::Comment {
                    object_type,
                    object_name,
                    comment,
                    ..
                } => {
                    execute_comment(
                        &mut txn,
                        &state,
                        cfg,
                        object_type,
                        object_name,
                        comment.as_deref(),
                    )
                    .unwrap();
                }
                sqlparser::ast::Statement::CreateSequence {
                    temporary,
                    if_not_exists,
                    name,
                    data_type,
                    sequence_options,
                    owned_by,
                } => {
                    create_sequence(
                        &mut txn,
                        storage,
                        &state,
                        cfg,
                        *temporary,
                        *if_not_exists,
                        name,
                        data_type.as_ref(),
                        sequence_options,
                        owned_by.as_ref(),
                    )
                    .unwrap();
                }
                sqlparser::ast::Statement::Drop {
                    object_type,
                    if_exists,
                    names,
                    cascade,
                    ..
                } => {
                    drop_object(
                        &mut txn,
                        &state,
                        cfg,
                        object_type,
                        *if_exists,
                        names,
                        *cascade,
                    )
                    .unwrap();
                }
                other => panic!("unexpected statement in test helper: {other}"),
            }
        }
        // Commit & publish catalog diff.
        let diff = crate::catalog::CatalogDiff::from_write_buf(&txn.context().write_buf).unwrap();
        let cat = catalog.clone();
        let completion =
            diff.map(|d| Box::new(move || cat.publish_diff(d)) as trixdb_storage::CommitCompletion);
        txn.commit_with(completion).unwrap();
    }

    #[test]
    fn ctas_creates_table_and_copies_rows() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE src (id NUMBER(10) PRIMARY KEY, name VARCHAR2(30))",
        );
        {
            let mut txn = storage.begin().unwrap();
            let state = catalog.pin();
            let src = state.table("DEFAULT", "SRC").unwrap();
            write_row_and_indexes_visible(
                &mut txn,
                &state,
                &src,
                0,
                &[Value::Int64(1), Value::Varchar("Ada".into())],
            )
            .unwrap();
            write_row_and_indexes_visible(
                &mut txn,
                &state,
                &src,
                0,
                &[Value::Int64(2), Value::Varchar("Linus".into())],
            )
            .unwrap();
            txn.commit().unwrap();
        }
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE ctas_demo AS SELECT id, name FROM src WHERE id = 2",
        );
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

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE GLOBAL TEMPORARY TABLE gtt_demo (id NUMBER) ON COMMIT PRESERVE ROWS",
        );
        let gtt = catalog.table("DEFAULT", "GTT_DEMO").unwrap();
        assert_eq!(
            catalog.pin().temporary_scope(gtt.id),
            Some(TempTableScope::PreserveRows)
        );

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
        assert!(
            catalog
                .sequence(&identity.sequence_schema, &identity.sequence_name)
                .is_some()
        );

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
        assert!(
            catalog
                .sequence(&identity.sequence_schema, &identity.sequence_name)
                .is_none()
        );
    }

    #[test]
    fn alter_table_operations_add_modify_drop_unused_rename_constraints() {
        let storage = Storage::in_memory().unwrap();
        let catalog = crate::catalog::Catalog::load(&storage).unwrap();
        let cfg = oracle_cfg();

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE alt_t (id NUMBER, code VARCHAR2(5))",
        );
        {
            let mut txn = storage.begin().unwrap();
            let state = catalog.pin();
            let tbl = state.table("DEFAULT", "ALT_T").unwrap();
            write_row_and_indexes_visible(
                &mut txn,
                &state,
                &tbl,
                0,
                &[
                    Value::Int64(1),
                    Value::Varchar("ab".into()),
                    Value::Int64(1),
                ],
            )
            .unwrap();
            txn.commit().unwrap();
        }
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t ADD (label VARCHAR2(20) DEFAULT 'x')",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t MODIFY (code VARCHAR2(50))",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t MODIFY (label DEFAULT 'revised')",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t ADD CONSTRAINT alt_t_pk PRIMARY KEY (id)",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t ADD CONSTRAINT alt_t_uq UNIQUE (code)",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t RENAME COLUMN label TO tag",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t SET UNUSED (tag)",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t DROP CONSTRAINT alt_t_uq",
        );
        run_sql_ddl(&storage, &catalog, &cfg, "ALTER TABLE alt_t DROP (code)");
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER TABLE alt_t RENAME TO alt_t2",
        );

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

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE TABLE p (id NUMBER, name VARCHAR2(20))",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "COMMENT ON TABLE p IS 'people table'",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "COMMENT ON COLUMN p.name IS 'person name'",
        );
        assert_eq!(
            catalog.table_comment("DEFAULT", "P").as_deref(),
            Some("people table")
        );
        assert_eq!(
            catalog.column_comment("DEFAULT", "P", "NAME").as_deref(),
            Some("person name")
        );

        run_sql_ddl(&storage, &catalog, &cfg, "CREATE SYNONYM p_syn FOR p");
        assert_eq!(
            catalog.resolve_synonym_target("DEFAULT", "P_SYN"),
            Some(("DEFAULT".into(), "P".into()))
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE OR REPLACE SYNONYM p_syn FOR other_t",
        );
        assert_eq!(
            catalog.resolve_synonym_target("DEFAULT", "P_SYN"),
            Some(("DEFAULT".into(), "OTHER_T".into()))
        );
        run_sql_ddl(&storage, &catalog, &cfg, "DROP SYNONYM p_syn");
        assert!(catalog.synonym("DEFAULT", "P_SYN").is_none());

        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "CREATE SEQUENCE s1 START WITH 1 INCREMENT BY 1",
        );
        run_sql_ddl(
            &storage,
            &catalog,
            &cfg,
            "ALTER SEQUENCE s1 INCREMENT BY 5 MAXVALUE 100 MINVALUE 1 CACHE 10 CYCLE",
        );
        let seq = catalog.sequence("DEFAULT", "S1").unwrap();
        assert_eq!(seq.increment, 5);
        assert_eq!(seq.max_value, Some(100));
        assert!(seq.cycle);

        let err = parse_oracle_ddl_statement("ALTER SEQUENCE s1 START WITH 99").unwrap_err();
        assert!(matches!(
            err,
            DbError::Sequence {
                fault: SequenceFault::StartNotAlterable,
                ..
            }
        ));
    }
}
