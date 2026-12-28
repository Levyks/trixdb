//! Views, synonyms, sequences, stored units, comments and the removal of
//! objects, with the dependency edges every change leaves behind.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use trixdb_catalog::{
    Catalog, CatalogState, CreationContext, DependencyKind, ObjectClass, ObjectDependency,
    PrincipalKind, ProgramUnitDef, ProgramUnitKind, SynonymDef, TableDef, ViewDef,
    allocate_counter_range, delete_column_comment, delete_comments_for_table,
    delete_partition_bucket_guard, delete_partition_metadata, delete_program_unit,
    delete_sequence_catalog_entry, delete_synonym_catalog_entry, delete_table_catalog_entry,
    delete_table_comment, delete_table_extras, delete_view_catalog_entry, ensure_namespace_in_txn,
    persist_column_comment, persist_program_unit, persist_sequence, persist_synonym, persist_table,
    persist_table_comment, persist_table_dependencies, persist_view, read_sequence_state,
    scan_partitions,
};
use trixdb_compiler_port::Compiler;
use trixdb_compiler_port::schema::{
    CreateProgramUnit, CreateView, DropKind, DropObjects, ObjectTarget, SequenceChange,
};
use trixdb_core::{DbError, ObjectKind, ReferencedTarget, Rule, SequenceFault};
use trixdb_rowstore::keyutil::{all_unique_index_guard_range, primary_key_guard_range};
use trixdb_storage::{Transaction, key_codec};

use super::{SchemaEnv, table_partitions};
use crate::access::{purge_execute_grants, purge_object_grants};
use crate::constraints::referencing;

impl std::fmt::Display for Qualified<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.0.schema, self.0.name)
    }
}

/// `schema.name`, as failures spell an object.
struct Qualified<'a>(&'a ObjectTarget);

pub(super) fn create_view(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateView,
) -> Result<(), DbError> {
    let (schema, name) = (&create.name.schema, &create.name.name);
    if env.catalog.table(schema, name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "table {schema}.{name} already uses this object name"
        )));
    }
    let existing = env.catalog.view(schema, name);
    if existing.is_some() {
        if create.if_not_exists {
            return Ok(());
        }
        if !create.or_replace {
            return Err(DbError::TableAlreadyExists(format!("view {schema}.{name}")));
        }
    }
    let id = match &existing {
        Some(existing) => existing.id,
        None => u32::try_from(allocate_counter_range(env.storage, "VIEW_ID", 1, 1)?)
            .map_err(|_| DbError::Internal("view id overflow".into()))?,
    };
    ensure_namespace_in_txn(txn, schema)?;
    persist_view(
        txn,
        &ViewDef {
            id,
            schema: schema.clone(),
            spelling: create.name.spelling.clone(),
            name: name.clone(),
            query_sql: create.query_sql.clone(),
            columns: create.columns.clone(),
            creation: env.creation(),
            definition_version: 0,
            algorithm: create.algorithm,
            rights: create.rights,
            check_option: create.check_option,
            definer_user: create.definer_user.clone(),
            definer_host: create.definer_host.clone(),
            definer_id: create.definer_id,
        },
    )
}

pub(super) fn create_synonym(
    txn: &mut Transaction,
    catalog: &CatalogState,
    or_replace: bool,
    public: bool,
    name: &ObjectTarget,
    target: &ObjectTarget,
) -> Result<(), DbError> {
    if !public
        && (catalog.table(&name.schema, &name.name).is_some()
            || catalog.view(&name.schema, &name.name).is_some())
    {
        return Err(DbError::TableAlreadyExists(format!(
            "object {} already exists",
            Qualified(name)
        )));
    }
    if !or_replace && catalog.synonym(&name.schema, &name.name).is_some() {
        return Err(DbError::TableAlreadyExists(format!(
            "synonym {}",
            Qualified(name)
        )));
    }
    ensure_namespace_in_txn(txn, &name.schema)?;
    persist_synonym(
        txn,
        &SynonymDef {
            schema: name.schema.clone(),
            name: name.name.clone(),
            target_schema: target.schema.clone(),
            target_name: target.name.clone(),
            definition_version: 0,
        },
    )
}

pub(super) fn drop_synonym(
    txn: &mut Transaction,
    catalog: &CatalogState,
    public: bool,
    if_exists: bool,
    name: &ObjectTarget,
) -> Result<(), DbError> {
    if catalog.synonym(&name.schema, &name.name).is_none() {
        if if_exists {
            return Ok(());
        }
        return Err(DbError::DropTargetMissing {
            kind: if public {
                ObjectKind::PublicSynonym
            } else {
                ObjectKind::Synonym
            },
            name: Qualified(name).to_string(),
        });
    }
    delete_synonym_catalog_entry(txn, &name.schema, &name.name);
    Ok(())
}

pub(super) fn alter_sequence(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    target: &ObjectTarget,
    changes: &[SequenceChange],
) -> Result<(), DbError> {
    if !env.config.semantics().sequences {
        return Err(DbError::Unsupported(
            "sequences are Oracle-only syntax in this project subset".into(),
        ));
    }
    if changes.is_empty() {
        return Err(DbError::Syntax(
            "ALTER SEQUENCE requires at least one option".into(),
        ));
    }
    let mut sequence = env
        .catalog
        .sequence(&target.schema, &target.name)
        .ok_or_else(|| DbError::TableNotFound(format!("sequence {}", Qualified(target))))?
        .as_ref()
        .clone();
    let fault = |fault| DbError::Sequence {
        name: target.name.clone(),
        fault,
    };
    for change in changes {
        match *change {
            SequenceChange::Increment(0) => return Err(fault(SequenceFault::IncrementZero)),
            SequenceChange::Increment(by) => sequence.increment = by,
            SequenceChange::MinValue(Some(min)) => sequence.min_value = Some(min),
            SequenceChange::MinValue(None) => {
                sequence.min_value = Some(if sequence.increment > 0 {
                    1
                } else {
                    i64::MIN + 1
                });
            }
            SequenceChange::MaxValue(Some(max)) => sequence.max_value = Some(max),
            SequenceChange::MaxValue(None) => {
                sequence.max_value = Some(if sequence.increment > 0 { i64::MAX } else { -1 });
            }
            SequenceChange::Cycle(cycle) => sequence.cycle = cycle,
            SequenceChange::Cache(size) if size <= 0 => {
                return Err(fault(SequenceFault::CacheTooSmall));
            }
            // Values are never cached: each one is durable when handed out.
            SequenceChange::Cache(_) => {}
        }
    }
    if let (Some(min), Some(max)) = (sequence.min_value, sequence.max_value)
        && min > max
    {
        return Err(fault(SequenceFault::MinExceedsMax));
    }
    if let Some(current) = read_sequence_state(txn, sequence.id)? {
        if let Some(min) = sequence.min_value.filter(|min| current < *min) {
            return Err(fault(SequenceFault::MinAboveCurrent { min, current }));
        }
        if let Some(max) = sequence.max_value.filter(|max| current > *max) {
            return Err(fault(SequenceFault::MaxBelowCurrent { max, current }));
        }
    }
    persist_sequence(txn, &sequence)
}

pub(super) fn comment_on_table(
    txn: &mut Transaction,
    catalog: &CatalogState,
    target: &ObjectTarget,
    comment: &str,
) -> Result<(), DbError> {
    if catalog.table(&target.schema, &target.name).is_none()
        && catalog.view(&target.schema, &target.name).is_none()
    {
        return Err(DbError::TableNotFound(Qualified(target).to_string()));
    }
    persist_table_comment(txn, &target.schema, &target.name, comment)
}

pub(super) fn comment_on_column(
    txn: &mut Transaction,
    catalog: &CatalogState,
    target: &ObjectTarget,
    column: &str,
    comment: &str,
) -> Result<(), DbError> {
    let exists = if let Some(table) = catalog.table(&target.schema, &target.name) {
        super::visible_column(&table, column).is_ok()
    } else if let Some(view) = catalog.view(&target.schema, &target.name) {
        view.columns
            .iter()
            .any(|known| known.name == column && !known.hidden)
    } else {
        return Err(DbError::TableNotFound(Qualified(target).to_string()));
    };
    if !exists {
        return Err(DbError::ColumnNotFound(format!(
            "{}.{column}",
            Qualified(target)
        )));
    }
    persist_column_comment(txn, &target.schema, &target.name, column, comment)
}

pub(super) fn create_program_unit(
    txn: &mut Transaction,
    env: &SchemaEnv<'_>,
    create: &CreateProgramUnit,
) -> Result<(), DbError> {
    let catalog = env.catalog;
    let (schema, name) = (&create.target.schema, &create.target.name);
    // `EXECUTE` grants name a unit by schema and name only, so a procedure,
    // function and package cannot share a name: a grant on one would silently
    // apply to another.
    const CALLABLE: [ProgramUnitKind; 3] = [
        ProgramUnitKind::Procedure,
        ProgramUnitKind::Function,
        ProgramUnitKind::PackageSpec,
    ];
    let replaced = catalog.program_unit(schema, create.kind, name).is_some();
    let other_callable = create.exclusive_name
        && CALLABLE.contains(&create.kind)
        && CALLABLE.iter().any(|kind| {
            *kind != create.kind && catalog.program_unit(schema, *kind, name).is_some()
        });
    let relation = create.exclusive_name
        && matches!(
            create.kind,
            ProgramUnitKind::Procedure | ProgramUnitKind::Function
        )
        && (catalog.table(schema, name).is_some() || catalog.view(schema, name).is_some());
    if (replaced && !create.or_replace) || other_callable || relation {
        return Err(DbError::TableAlreadyExists(format!(
            "name is already used by an existing object: {schema}.{name}"
        )));
    }
    ensure_namespace_in_txn(txn, schema)?;
    if let Some(old) = &create.renamed_from {
        delete_program_unit(txn, &old.schema, create.kind, &old.name);
    }
    reorder_units(txn, catalog, schema, create.kind, &create.reordered)?;
    let now = trixdb_core::datetime::now_micros();
    let stamp = |at: i64| if at == 0 { now } else { at };
    persist_program_unit(
        txn,
        &ProgramUnitDef {
            schema: schema.clone(),
            name: name.clone(),
            kind: create.kind,
            source: create.source.clone(),
            // The definition keeps the language, settings and name scope it was
            // created in, never passwords or transaction options.
            creation: CreationContext {
                schema: create.name_scope.clone(),
                ..env.creation()
            },
            rights: create.rights,
            // Only a user principal can be a definer; the embedded owner's
            // schemas have none.
            owner_id: catalog
                .principal(schema)
                .filter(|principal| principal.kind == PrincipalKind::User)
                .map_or(0, |principal| principal.id),
            definition_version: 0,
            references: create.references.clone(),
            attributes: trixdb_catalog::UnitAttributes {
                created: stamp(create.attributes.created),
                altered: stamp(create.attributes.altered),
                ..create.attributes.clone()
            },
            compiled: Default::default(),
        },
    )
}

/// Triggers stay with their table when it gets another name.
pub(crate) fn move_triggers(
    txn: &mut Transaction,
    catalog: &CatalogState,
    moved: impl Fn(&(String, String)) -> Option<(String, String)>,
) -> Result<(), DbError> {
    for unit in catalog.program_units() {
        if let Some(target) = unit.attributes.table.as_ref().and_then(&moved) {
            let mut unit = (**unit).clone();
            unit.attributes.table = Some(target);
            persist_program_unit(txn, &unit)?;
        }
    }
    Ok(())
}

/// Store new attributes for units that keep their text.
pub(super) fn reorder_units(
    txn: &mut Transaction,
    catalog: &CatalogState,
    schema: &str,
    kind: ProgramUnitKind,
    changed: &[(String, trixdb_catalog::UnitAttributes)],
) -> Result<(), DbError> {
    for (name, attributes) in changed {
        if let Some(unit) = catalog.program_unit(schema, kind, name) {
            let mut unit = (*unit).clone();
            unit.attributes = attributes.clone();
            persist_program_unit(txn, &unit)?;
        }
    }
    Ok(())
}

fn unit_object_kind(kind: ProgramUnitKind) -> ObjectKind {
    match kind {
        ProgramUnitKind::Procedure => ObjectKind::Procedure,
        ProgramUnitKind::Function => ObjectKind::Function,
        ProgramUnitKind::PackageSpec => ObjectKind::Package,
        ProgramUnitKind::PackageBody => ObjectKind::PackageBody,
        ProgramUnitKind::Trigger => ObjectKind::Trigger,
        ProgramUnitKind::Event => ObjectKind::Event,
        ProgramUnitKind::Type => ObjectKind::Type,
    }
}

/// Enable or disable a trigger, persisting its new firing state.
pub(super) fn alter_trigger(
    txn: &mut Transaction,
    catalog: &CatalogState,
    target: &ObjectTarget,
    disabled: bool,
) -> Result<(), DbError> {
    let Some(unit) = catalog.program_unit(&target.schema, ProgramUnitKind::Trigger, &target.name)
    else {
        return Err(DbError::DropTargetMissing {
            kind: ObjectKind::Trigger,
            name: Qualified(target).to_string(),
        });
    };
    if unit.attributes.disabled == disabled {
        return Ok(());
    }
    let mut unit = (*unit).clone();
    unit.attributes.disabled = disabled;
    unit.attributes.altered = trixdb_core::datetime::now_micros();
    persist_program_unit(txn, &unit)
}

pub(super) fn drop_program_unit(
    txn: &mut Transaction,
    catalog: &CatalogState,
    kind: ProgramUnitKind,
    target: &ObjectTarget,
) -> Result<(), DbError> {
    let (schema, name) = (&target.schema, &target.name);
    if catalog.program_unit(schema, kind, name).is_none() {
        return Err(DbError::DropTargetMissing {
            kind: unit_object_kind(kind),
            name: Qualified(target).to_string(),
        });
    }
    delete_program_unit(txn, schema, kind, name);
    // A unit created later under this name starts without grants.
    if matches!(
        kind,
        ProgramUnitKind::Procedure | ProgramUnitKind::Function | ProgramUnitKind::PackageSpec
    ) {
        purge_execute_grants(txn, schema, name)?;
    }
    if kind == ProgramUnitKind::PackageSpec {
        delete_program_unit(txn, schema, ProgramUnitKind::PackageBody, name);
    }
    Ok(())
}

/// Drop named partitions and return the physical files to unlink afterwards.
pub(super) fn drop_partitions(
    txn: &mut Transaction,
    catalog: &CatalogState,
    target: &ObjectTarget,
    names: &[String],
    if_exists: bool,
) -> Result<Vec<u64>, DbError> {
    let table = catalog
        .table(&target.schema, &target.name)
        .ok_or_else(|| DbError::TableNotFound(Qualified(target).to_string()))?;
    if table.partition.is_none() {
        return Err(DbError::Unsupported(format!(
            "partition maintenance requires a partitioned table: {}",
            Qualified(target)
        )));
    }
    let partitions = scan_partitions(txn, table.id)?;
    let mut dropped = Vec::new();
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            continue;
        }
        let Some(partition) = crate::command::named_partition(&partitions, name) else {
            if if_exists {
                continue;
            }
            return Err(DbError::Partition(format!(
                "partition {name} does not exist on {}",
                table.qualified_name()
            )));
        };
        // No row is read: the partition's whole keyspace goes at once. The
        // uniqueness guards its rows owned stay behind as debt. Validation
        // resolves an owner's liveness in the reader's catalog cut, so a guard
        // of a partition that is no longer a member can be claimed again, and
        // the incremental sweep reclaims the keys.
        crate::rowstore::drop_partition_data_and_metadata(txn, &table, partition.id)?;
        if partition.id != 0 {
            dropped.push(partition.id);
        }
    }
    Ok(dropped)
}

pub(super) fn drop_objects(
    txn: &mut Transaction,
    catalog: &CatalogState,
    compiler: &dyn Compiler,
    drop: &DropObjects,
) -> Result<Vec<u64>, DbError> {
    let missing = |kind, target: &ObjectTarget| {
        if drop.if_exists {
            Ok(())
        } else {
            Err(DbError::DropTargetMissing {
                kind,
                name: Qualified(target).to_string(),
            })
        }
    };
    let mut partitions = Vec::new();
    for target in &drop.targets {
        let (schema, name) = (&target.schema, &target.name);
        match drop.kind {
            DropKind::Table | DropKind::MaterializedView => match catalog.table(schema, name) {
                Some(table) => {
                    partitions.extend(drop_table(txn, catalog, compiler, &table, drop)?);
                }
                None if drop.kind == DropKind::Table => missing(ObjectKind::Table, target)?,
                None => missing(ObjectKind::MaterializedView, target)?,
            },
            DropKind::View => match catalog.view(schema, name) {
                Some(view) => {
                    drop_triggers(txn, catalog, compiler, schema, name);
                    delete_view_catalog_entry(txn, &view);
                    delete_table_comment(txn, schema, name);
                    for column in &view.columns {
                        delete_column_comment(txn, schema, name, &column.name);
                    }
                    purge_object_grants(txn, ObjectClass::View, view.id)?;
                }
                None => missing(ObjectKind::View, target)?,
            },
            DropKind::Index => match catalog.find_index(schema, name) {
                // An index that enforces a key is dropped with its constraint
                // (ORA-02429), never on its own.
                Some((_, index)) if index.constraint.is_some() => {
                    return Err(DbError::Rule(Rule::IndexEnforcesKey(index.name.clone())));
                }
                Some((table, index)) => {
                    super::alter::ensure_index_not_referenced(catalog, &table, &index)?;
                    super::index::clear_index(txn, &table, &index)?;
                    let mut updated = table.as_ref().clone();
                    updated.indexes.retain(|known| known.id != index.id);
                    persist_table(txn, &updated)?;
                }
                None => missing(ObjectKind::Index, target)?,
            },
            DropKind::Sequence => match catalog.sequence(schema, name) {
                Some(sequence) => {
                    delete_sequence_catalog_entry(txn, &sequence);
                    purge_object_grants(txn, ObjectClass::Sequence, sequence.id)?;
                }
                None => missing(ObjectKind::Sequence, target)?,
            },
        }
    }
    Ok(partitions)
}

/// A trigger does not outlive the table or view it is declared on.
fn drop_triggers(
    txn: &mut Transaction,
    catalog: &CatalogState,
    compiler: &dyn Compiler,
    schema: &str,
    name: &str,
) {
    for trigger in crate::trigger::triggers_on(catalog, compiler.triggers(), schema, name) {
        delete_program_unit(
            txn,
            &trigger.schema,
            ProgramUnitKind::Trigger,
            &trigger.name,
        );
    }
}

/// Remove a table with its data, guards, triggers, grants and identity
/// sequences. Physical partitions are returned, not unlinked: a failed commit
/// must not destroy data whose catalog entry survives.
fn drop_table(
    txn: &mut Transaction,
    catalog: &CatalogState,
    compiler: &dyn Compiler,
    table: &TableDef,
    drop: &DropObjects,
) -> Result<Vec<u64>, DbError> {
    let mut released = BTreeSet::new();
    for (child, _) in referencing(catalog, table) {
        // A child that the same statement drops takes its foreign keys along.
        let goes_too = drop
            .targets
            .iter()
            .any(|target| target.schema == child.schema && target.name == child.name);
        if goes_too || !released.insert(child.id) {
            continue;
        }
        if !drop.cascade {
            return Err(DbError::ReferencedKeyInUse {
                target: ReferencedTarget::Table,
                name: table.display_spelling().to_string(),
                referencing: Some(child.display_spelling().to_string()),
            });
        }
        let mut child = child.as_ref().clone();
        child
            .foreign_keys
            .retain(|key| key.parent_schema != table.schema || key.parent_table != table.name);
        persist_table(txn, &child)?;
    }
    drop_triggers(txn, catalog, compiler, &table.schema, &table.name);
    let partitions = table_partitions(txn, table)?;
    let mut ranges = vec![key_codec::row_range(table.id)];
    ranges.extend(
        table
            .indexes
            .iter()
            .map(|index| key_codec::index_range(table.id, index.id)),
    );
    for partition in &partitions {
        for (start, end) in &ranges {
            for (key, _) in txn.scan(partition.id, start, end)? {
                txn.delete(partition.id, key);
            }
        }
        if table.partition.is_some() {
            delete_partition_metadata(txn, table.id, partition.id);
            delete_partition_bucket_guard(txn, table.id, partition);
        }
    }
    // Cross-partition guards live in metadata partition zero.
    for (start, end) in [
        primary_key_guard_range(table.id),
        all_unique_index_guard_range(table.id),
    ] {
        for (key, _) in txn.scan(0, &start, &end)? {
            txn.delete(0, key);
        }
    }
    if let Some(extras) = catalog.table_extras(table.id) {
        for identity in extras.columns.values().filter_map(|c| c.identity.as_ref()) {
            if let Some(sequence) =
                catalog.sequence(&identity.sequence_schema, &identity.sequence_name)
            {
                delete_sequence_catalog_entry(txn, &sequence);
            }
        }
    }
    delete_table_extras(txn, table.id);
    delete_comments_for_table(txn, table);
    delete_table_catalog_entry(txn, table);
    purge_object_grants(txn, ObjectClass::Table, table.id)?;
    Ok(partitions
        .iter()
        .filter(|partition| table.partition.is_some() && partition.id != 0)
        .map(|partition| partition.id)
        .collect())
}

/// Drop everything `owner` owns, for `DROP USER`. Without `cascade` a user
/// that still owns something is refused.
pub fn drop_owned_objects(
    txn: &mut Transaction,
    catalog: &CatalogState,
    compiler: &dyn Compiler,
    owner: &str,
    cascade: bool,
) -> Result<Vec<u64>, DbError> {
    let target = |name: &str| ObjectTarget {
        schema: owner.to_string(),
        name: name.to_string(),
    };
    let owned: [(DropKind, Vec<ObjectTarget>); 3] = [
        (
            DropKind::View,
            catalog
                .views()
                .filter(|view| view.schema == owner)
                .map(|view| target(&view.name))
                .collect(),
        ),
        (
            DropKind::Table,
            catalog
                .tables()
                .filter(|table| table.schema == owner)
                .map(|table| target(&table.name))
                .collect(),
        ),
        (
            DropKind::Sequence,
            catalog
                .sequences_list()
                .filter(|sequence| sequence.schema == owner)
                .map(|sequence| target(&sequence.name))
                .collect(),
        ),
    ];
    let units: Vec<_> = catalog
        .program_units()
        .filter(|unit| unit.schema == owner)
        .cloned()
        .collect();
    if !cascade && (!units.is_empty() || owned.iter().any(|(_, targets)| !targets.is_empty())) {
        return Err(DbError::Rule(Rule::DropUserNeedsCascade(owner.to_string())));
    }
    let tables: Vec<u32> = catalog
        .tables()
        .filter(|table| table.schema == owner)
        .map(|table| table.id)
        .collect();
    super::claim_tables(txn, &tables)?;
    for unit in &units {
        delete_program_unit(txn, &unit.schema, unit.kind, &unit.name);
        purge_execute_grants(txn, &unit.schema, &unit.name)?;
    }
    let mut partitions = Vec::new();
    for (kind, targets) in owned {
        partitions.extend(drop_objects(
            txn,
            catalog,
            compiler,
            &DropObjects {
                kind,
                targets,
                // An identity sequence goes with its table.
                if_exists: true,
                cascade: true,
                session_temporary: false,
            },
        )?);
    }
    Ok(partitions)
}

type Edges = BTreeMap<(String, String), BTreeSet<(DependencyKind, String)>>;

/// The edges other objects draw to tables: views through their queries,
/// triggers through their target and routines through the names in their text.
fn external_edges(catalog: &CatalogState, compiler: &dyn Compiler) -> Result<Edges, DbError> {
    let mut edges = Edges::new();
    let mut draw = |tables: BTreeSet<(String, String)>, kind, name: String| {
        for table in tables {
            edges.entry(table).or_default().insert((kind, name.clone()));
        }
    };
    for view in catalog.views() {
        let tables = compiler
            .view_tables(catalog, view)
            .map_err(|fault| fault.condition)?;
        draw(tables, DependencyKind::View, view.qualified_name());
    }
    for unit in catalog.program_units() {
        if unit.kind != ProgramUnitKind::Trigger {
            draw(
                compiler.unit_tables(catalog, unit),
                DependencyKind::Routine,
                format!("{} {}.{}", unit.kind.object_type(), unit.schema, unit.name),
            );
            continue;
        }
        // A trigger whose header no longer parses is reported when it fires.
        if let Ok(header) = crate::trigger::header(unit, compiler.triggers())
            && let Some(target) = header.target(&unit.creation.schema)
        {
            draw(
                BTreeSet::from([target]),
                DependencyKind::Trigger,
                format!("{}.{}", unit.schema, unit.name),
            );
        }
    }
    Ok(edges)
}

/// Bring every table's dependency list in line with the objects this DDL
/// transaction leaves behind, whatever order they were created, replaced or
/// dropped in. Edges are derived, so rewriting them does not advance the
/// table's definition version.
pub fn refresh_dependency_edges(
    txn: &mut Transaction,
    base: &Arc<CatalogState>,
    compiler: &dyn Compiler,
) -> Result<(), DbError> {
    let catalog = Catalog::staged_state(base, txn)?;
    debug_assert_eq!(
        catalog.contents_difference(&Catalog::read_state(txn)?),
        None,
        "staged catalog differs from the stored one"
    );
    let mut edges = external_edges(&catalog, compiler)?;
    for table in catalog.tables() {
        if edges.is_empty()
            && !table
                .dependencies
                .iter()
                .any(|edge| edge.kind.is_external())
        {
            continue;
        }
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
