//! INSERT, UPDATE, and DELETE execution.

use sqlparser::ast::{
    AssignmentTarget, Delete, Expr, FromTable, Insert, SelectItem, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Update,
};
use trixdb_core::{DbError, Row, Value};
use trixdb_storage::FrozenReadView;
use trixdb_storage::key_codec;
use trixdb_storage::{Storage, Transaction};

use crate::catalog::{TableDef, allocate_table_rowids};
use crate::config::SessionConfig;
use crate::expr::Binder;
use crate::ident::normalize_ident;
use crate::parser::parse_statement;
use crate::planner::{
    ReadContext, collect_planned_maybe_deferred, object_name_parts, resolve_schema_name,
};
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

/// Execution environment shared by DML write paths (C3): the storage
/// engine, the transaction-pinned immutable catalog state used to shape all
/// reads and writes, and the live catalog handle used only for post-commit
/// publication of lazily created interval partitions.
pub struct WriteEnv<'a> {
    pub storage: &'a Storage,
    pub catalog: &'a crate::catalog::CatalogState,
    pub live_catalog: &'a crate::catalog::Catalog,
    /// Cooperative cancellation token of the executing statement. DML source
    /// scans (INSERT..SELECT, UPDATE/DELETE driving scans) poll it through
    /// their executors.
    pub cancel: crate::cancel::Cancel,
    /// When true, DML acquires exclusive row locks and signals
    /// SerializationConflict + `retry_flag` if a locked row changed after `snapshot_seq`.
    pub read_committed: bool,
    pub snapshot_seq: u64,
    pub retry_flag: Option<&'a std::sync::atomic::AtomicBool>,
}

pub(crate) fn acquire_dml_row_lock(
    txn: &mut Transaction,
    storage: &Storage,
    partition: trixdb_core::PartitionId,
    key: &[u8],
    expected_bytes: Option<&[u8]>,
    snapshot_seq: u64,
    retry_flag: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), DbError> {
    txn.lock_key(
        (partition, key.to_vec()),
        trixdb_storage::LockMode::Exclusive,
        trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(5)),
    )?;
    if !txn.context().write_buf.contains_key(&(partition, key.to_vec())) {
        let (latest_seq, latest_bytes) = storage.committed_get(partition, key)?;
        if latest_seq > snapshot_seq && latest_bytes.as_deref() != expected_bytes {
            if let Some(flag) = retry_flag {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            return Err(DbError::SerializationConflict);
        }
    }
    Ok(())
}

pub fn insert(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    insert: &Insert,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<u64, DbError> {
    let (table_id, affected) =
        insert_tracked(txn, env, config, inputs, insert, sequence_currval)?;
    env.catalog.statistics().note_churn(table_id, affected);
    Ok(affected)
}

pub(crate) fn insert_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    insert: &Insert,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<(u32, u64), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    let program = InsertProgram::compile(catalog, config, insert)?;
    let table = std::sync::Arc::clone(&program.table);
    let target_columns = &program.target_columns;
    let input_rows = insert_input_rows(
        txn,
        storage,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
        sequence_currval,
        env.cancel.clone(),
    )?;
    // VALUES expressions evaluate here — once per row at the async boundary —
    // so sequence references allocate exactly once per inserted row in
    // first-use order (Q2.2). INSERT SELECT rows arrive already evaluated by
    // the deferred projection of their source query.
    let rows: Vec<Vec<InputCell>> = match input_rows {
        InsertInputRows::Values(rows) => rows,
        InsertInputRows::Exprs(rows) => {
            let empty_row = Row::new(Vec::new());
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let exprs: Vec<crate::expr::BoundExpr> = row
                    .iter()
                    .filter_map(|cell| match cell {
                        ValuesCell::Expr(expr) => Some(expr.clone()),
                        ValuesCell::Default => None,
                    })
                    .collect();
                let materialized = crate::seqproj::allocate_for_row_exprs(
                    storage,
                    catalog,
                    &exprs,
                    sequence_currval,
                )?;
                let mut expr_iter = materialized.iter();
                let mut cells = Vec::with_capacity(row.len());
                for cell in &row {
                    match cell {
                        ValuesCell::Default => cells.push(InputCell::DefaultKeyword),
                        ValuesCell::Expr(_) => {
                            let expr = expr_iter.next().expect("one materialized per expr");
                            cells.push(InputCell::Supplied(expr.eval(&empty_row, None)?));
                        }
                    }
                }
                out.push(cells);
            }
            out
        }
    };

    let needs_rowid = program.needs_rowid;
    let first_rowid = if needs_rowid && !rows.is_empty() {
        Some(
            allocate_table_rowids(
                storage,
                table.id,
                u64::try_from(rows.len())
                    .map_err(|_| DbError::Internal("insert row count overflow".into()))?,
            )?,
        )
    } else {
        None
    };

    let mut constraints = crate::constraints::Statement::new(catalog, &table)?;
    let mut affected = 0u64;
    for (row_number, input) in rows.into_iter().enumerate() {
        // Cooperative cancellation + executor fairness in long batches (G):
        // the loop body is effectively synchronous — its awaits resolve
        // immediately — so without an explicit yield a large batch starves
        // the wire task racing a client break on the same connection.
        if row_number % 256 == 0 {
            env.cancel.check()?;
            if row_number != 0 {
                std::thread::yield_now();
            }
        }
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
        let row = program
            .prepare_row(storage, catalog, &input, rowid, sequence_currval)?;
        let partition =
            find_or_create_partition(txn, storage, catalog, live_catalog, &table, &row)?;
        if env.read_committed && !table.primary_key.is_empty() {
            let pk_vals = table.pk_values(&row);
            if !pk_vals.iter().any(Value::is_null) {
                let pk_vals = key_codec::canonical_key_tuple(&table.pk_types(), &pk_vals)?;
                let row_key = key_codec::row_key(table.id, &pk_vals);
                acquire_dml_row_lock(
                    txn,
                    storage,
                    partition.id,
                    &row_key,
                    None,
                    env.snapshot_seq,
                    env.retry_flag,
                )?;
            }
        }
        constraints.row_written(&row)?;
        write_row_and_indexes_visible(txn, catalog, &table, partition.id, &row)?;
        affected += 1;
    }
    constraints.finish(txn, &env.cancel)?;
    Ok((table.id, affected))
}

/// Compiled immutable insert program (E9d): table resolution, target column
/// layout and per-column default expressions compile once per statement or
/// batch under the table's creation context. Per-row work re-evaluates
/// clocks, sequences and values at the row boundary — compile caching never
/// caches their RESULTS, only the immutable programs.
pub(crate) struct InsertProgram {
    pub(crate) table: std::sync::Arc<TableDef>,
    pub(crate) target_columns: Vec<usize>,
    defaults: Vec<Option<crate::expr::BoundExpr>>,
    pub(crate) needs_rowid: bool,
}

impl InsertProgram {
    pub(crate) fn compile(
        catalog: &crate::catalog::CatalogState,
        config: &SessionConfig,
        insert: &Insert,
    ) -> Result<Self, DbError> {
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
        // Column defaults compile once here: they are stored expressions
        // re-parsed and re-bound under the table's creation context (D3.5),
        // never the caller's session language. Sequence catalog identities
        // resolve once; allocation and evaluation stay per-row.
        let mut defaults = Vec::with_capacity(table.columns.len());
        for column in &table.columns {
            if let Some(default_sql) = &column.default_sql {
                let creation_config = table.creation.binding_config();
                let expr = parse_default_expr(default_sql, &creation_config)?;
                let mut binder =
                    Binder::new(&[], &creation_config, crate::params::BindLayout::empty());
                binder.allow_sequence_refs = true;
                let bound = binder.bind(&expr, &crate::expr::Scope::default())?;
                let bound = crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out");
                defaults.push(Some(bound));
            } else {
                defaults.push(None);
            }
        }
        let needs_rowid = table
            .columns
            .iter()
            .any(|column| column.hidden && column.name == "_ROWID");
        Ok(Self {
            table,
            target_columns,
            defaults,
            needs_rowid,
        })
    }

    /// Prepare one physical row from input cells using the compiled default
    /// programs: sequences allocate and expressions evaluate at this row's
    /// boundary, exactly as the uncached path did per row.
    pub(crate) fn prepare_row(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &[InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut crate::seqproj::SequenceCurrval,
    ) -> Result<Vec<Value>, DbError> {
        let table = &self.table;
        if input.len() != self.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT input has {} values but target expects {}",
                input.len(),
                self.target_columns.len()
            )));
        }
        // Build the assignment map once: every non-hidden column is either
        // supplied or omitted. Defaults apply only to omitted columns and the
        // DEFAULT keyword — never to a supplied NULL (Q2.1).
        let mut assignments: Vec<InputCell> = vec![InputCell::Omitted; table.columns.len()];
        for (column_idx, cell) in self.target_columns.iter().zip(input) {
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
                    if let Some(bound) = &self.defaults[index] {
                        let materialized = crate::seqproj::allocate_for_row_exprs(
                            storage,
                            catalog,
                            std::slice::from_ref(bound),
                            sequence_currval,
                        )?;
                        let value = materialized
                            .first()
                            .expect("one in one out")
                            .eval(&Row::new(Vec::new()), None)?;
                        row[index] = coerce_value(value, &column.data_type)?;
                    }
                }
            }
        }
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden && column.name == "_ROWID" {
                row[index] = Value::Int64(rowid.ok_or_else(|| {
                    DbError::Internal("missing preallocated hidden rowid".into())
                })?);
            }
        }
        validate_not_null(table, &row)?;
        Ok(row)
    }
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

/// One cell of an INSERT VALUES row: either the DEFAULT keyword or a bound
/// value expression. Expressions stay unevaluated until the per-row async
/// boundary so sequence references allocate exactly once per row (Q2.2).
pub enum ValuesCell {
    Default,
    Expr(crate::expr::BoundExpr),
}

pub enum InsertInputRows {
    Exprs(Vec<Vec<ValuesCell>>),
    Values(Vec<Vec<InputCell>>),
}

#[allow(clippy::too_many_arguments)]
fn insert_input_rows(
    txn: &Transaction,
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    insert: &Insert,
    width: usize,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
    cancel: crate::cancel::Cancel,
) -> Result<InsertInputRows, DbError> {
    let Some(source) = &insert.source else {
        if width == 0 {
            return Ok(InsertInputRows::Values(vec![Vec::new()]));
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
            binder.allow_sequence_refs = true;
            let empty_scope = crate::expr::Scope::default();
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
                        cells.push(ValuesCell::Default);
                        continue;
                    }
                    cells.push(ValuesCell::Expr(binder.bind(expr, &empty_scope)?));
                }
                rows.push(cells);
            }
            // Resolve sequence catalog identities once per statement, not per
            // row.
            let rows = rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|cell| match cell {
                            ValuesCell::Default => Ok(ValuesCell::Default),
                            ValuesCell::Expr(expr) => Ok(ValuesCell::Expr(
                                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                                    .into_iter()
                                    .next()
                                    .expect("one in one out"),
                            )),
                        })
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            Ok(InsertInputRows::Exprs(rows))
        }
        _ => {
            let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = ReadContext {
                txn,
                frozen: &frozen,
                catalog,
                config,
                binds,
                layout,
                partition_trace: None,
                explain_only: false,
                instr: None,
                view_path: &[],
                cancel,
                subquery_outer: None,
                outer_used_out: None,
                storage: None,
                catalog_pin: None,
                pending_stat_churn: None,
                for_update: None,
            };
            let (schema, rows, deferred) = collect_planned_maybe_deferred(source, &ctx)?;
            if schema.len() != width {
                return Err(DbError::TypeMismatch(format!(
                    "INSERT source has {} columns but target expects {width}",
                    schema.len()
                )));
            }
            let rows = match deferred {
                Some(deferred) => {
                    crate::seqproj::evaluate_deferred_projection(
                        storage,
                        catalog,
                        &deferred,
                        rows,
                        sequence_currval,
                    )?
                }
                None => rows,
            };
            Ok(InsertInputRows::Values(
                rows.into_iter()
                    .map(|row| row.values.into_iter().map(InputCell::Supplied).collect())
                    .collect(),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_default_expr(sql: &str, config: &SessionConfig) -> Result<Expr, DbError> {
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

pub fn update(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    update: &Update,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<u64, DbError> {
    let (table_id, affected) =
        update_tracked(txn, env, config, inputs, update, sequence_currval)?;
    env.catalog.statistics().note_churn(table_id, affected);
    Ok(affected)
}

pub(crate) fn update_tracked(
    txn: &mut Transaction,
    env: &WriteEnv<'_>,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    update: &Update,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<(u32, u64), DbError> {
    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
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
    binder.allow_sequence_refs = true;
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
    binder.allow_sequence_refs = false;
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    // Resolve sequence identities in assignment values once per statement.
    let assignments = assignments
        .into_iter()
        .map(|(column_idx, expr)| {
            Ok::<(usize, crate::expr::BoundExpr), DbError>((
                column_idx,
                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out"),
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;

    // P1.1 planned mutation: dependency slots are the columns whose change
    // would invalidate physical entries beyond the base row payload —
    // primary-key slots (row key + every secondary suffix), the partition
    // key slot (placement), and every physical index's columns (secondary
    // keys and unique guards). Assignments disjoint from all of these
    // rewrite the base payload in place: one write, no index or guard churn.
    let mut dependencies = std::collections::HashSet::new();
    dependencies.extend(table.primary_key.iter().copied());
    if let Some(partition_column) = table.partition_column_name()
        && let Some(slot) = table.column_index(partition_column)
    {
        dependencies.insert(slot);
    }
    for index in table.physical_indexes() {
        for column in &index.columns {
            dependencies.insert(column.column_idx);
        }
    }
    let in_place = assignments
        .iter()
        .all(|(column_idx, _)| !dependencies.contains(column_idx));

    let partitions = partitions_for_scan(txn, catalog, &table, predicate.as_ref())?;
    let rows = scan_table_rows(
        &FrozenReadView::capture(txn),
        &table,
        &partitions,
        predicate.as_ref(),
        &env.cancel,
    )?;
    let mut constraints = crate::constraints::Statement::new(catalog, &table)?;
    let mut affected = 0u64;
    for (visited, located) in rows.into_iter().enumerate() {
        // Same cooperative contract as the insert loop (G): long updates
        // must observe client breaks and must not starve the wire task.
        if visited.is_multiple_of(256) {
            env.cancel.check()?;
            if visited != 0 {
                std::thread::yield_now();
            }
        }
        let original = Row::new(located.values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&original, None)?.truthy() != Some(true)
        {
            continue;
        }
        if env.read_committed {
            let orig_bytes = key_codec::encode_row(&located.values)?;
            acquire_dml_row_lock(
                txn,
                storage,
                located.partition,
                &located.key,
                Some(orig_bytes.as_slice()),
                env.snapshot_seq,
                env.retry_flag,
            )?;
        }
        let mut new_values = located.values.clone();
        let exprs: Vec<crate::expr::BoundExpr> =
            assignments.iter().map(|(_, expr)| expr.clone()).collect();
        let materialized =
            crate::seqproj::allocate_for_row_exprs(storage, catalog, &exprs, sequence_currval)?;
        for ((column_idx, _), expr) in assignments.iter().zip(&materialized) {
            let value = expr.eval(&original, None)?;
            new_values[*column_idx] = coerce_value(value, &table.columns[*column_idx].data_type)?;
        }
        validate_not_null(&table, &new_values)?;
        constraints.row_written(&new_values)?;
        constraints.row_removed(&located.values);
        if in_place {
            // Dependency-disjoint assignment: row key, partition placement,
            // secondary keys and guard keys are all byte-identical, so the
            // mutation is exactly one base payload write. The put still
            // writes the physical row key even when the payload is unchanged,
            // preserving write-write OCC conflict semantics.
            let encoded = key_codec::encode_row(&new_values)?;
            txn.put(located.partition, located.key.clone(), encoded);
        } else {
            let target_partition =
                find_or_create_partition(txn, storage, catalog, live_catalog, &table, &new_values)?;
            delete_row_and_indexes(
                txn,
                &table,
                located.partition,
                located.key.clone(),
                &located.values,
            )?;
            write_row_and_indexes_visible(txn, catalog, &table, target_partition.id, &new_values)?;
        }
        affected += 1;
    }
    constraints.finish(txn, &env.cancel)?;
    Ok((table.id, affected))
}

pub fn delete(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    delete: &Delete,
    cancel: &crate::cancel::Cancel,
) -> Result<u64, DbError> {
    let (table_id, affected) =
        delete_tracked(txn, catalog, config, inputs, delete, cancel, None)?;
    catalog.statistics().note_churn(table_id, affected);
    Ok(affected)
}

pub(crate) fn delete_tracked(
    txn: &mut Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    inputs: crate::params::BindInputs<'_>,
    delete: &Delete,
    cancel: &crate::cancel::Cancel,
    read_committed_ctx: Option<(&Storage, u64, &std::sync::atomic::AtomicBool)>,
) -> Result<(u32, u64), DbError> {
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
    let rows = scan_table_rows(
        &FrozenReadView::capture(txn),
        &table,
        &partitions,
        predicate.as_ref(),
        cancel,
    )?;
    let mut constraints = crate::constraints::Statement::new(catalog, &table)?;
    let mut affected = 0u64;
    for (visited, located) in rows.into_iter().enumerate() {
        // Cancellation polling at the write cadence; this function is
        // synchronous so executor fairness comes from the driving scan —
        // the loop itself can still abort promptly on a break.
        if visited.is_multiple_of(256) {
            cancel.check()?;
        }
        let row = Row::new(located.values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&row, None)?.truthy() != Some(true)
        {
            continue;
        }
        if let Some((rc_storage, snapshot_seq, retry_flag)) = read_committed_ctx {
            let orig_bytes = key_codec::encode_row(&located.values)?;
            acquire_dml_row_lock(
                txn,
                rc_storage,
                located.partition,
                &located.key,
                Some(orig_bytes.as_slice()),
                snapshot_seq,
                Some(retry_flag),
            )?;
        }
        delete_row_and_indexes(txn, &table, located.partition, located.key, &located.values)?;
        constraints.row_removed(&located.values);
        affected += 1;
    }
    constraints.finish(txn, cancel)?;
    Ok((table.id, affected))
}

fn single_write_table(
    table: &TableWithJoins,
    catalog: &crate::catalog::CatalogState,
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
