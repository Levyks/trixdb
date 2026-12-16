//! Parser-aware DML lowering: turns parsed INSERT/UPDATE/DELETE/MERGE and
//! Oracle multitable INSERT syntax into the parser-free plans executed by the
//! DML mutation pipeline.

use crate::dialect::BindConfigExt as _;
use sqlparser::ast::{
    AssignmentTarget, Delete, Expr, FromTable, Insert, Merge, MergeAction, MergeClauseKind,
    MergeInsertKind, ObjectName, OutputClause, SelectItem, SetExpr, TableFactor, TableObject,
    TableWithJoins, Update, visit_expressions,
};
use trixdb_catalog::{CatalogState, TableDef};
use trixdb_core::{DbError, Value};
use trixdb_frontend_support::CatalogScope;
use trixdb_frontend_support::bind::{BindInputs, BindLayout};
use trixdb_frontend_support::dml::{
    BoundInsertAllLowered, BoundInsertAllPlan, BoundInsertAllTarget, BoundInsertInputs,
    BoundInsertTarget, BoundMergeBody, BoundMergeClause, BoundMergeSource, BoundReturning,
    BoundTable, BoundUpsert, BoundWritePlan, DeletePlanSource, InsertAllPlanSource,
    InsertPlanSource, MergePlanSource, SourceQuery, UpdatePlanSource, ValuesCell, WriteExprs,
    insert_arity_error, resolve_dml_sequence_refs,
};
use trixdb_frontend_support::expr_bind::{BindConfig, Binder, bind_order_limit};
use trixdb_ir::Scope;
use trixdb_ir::expr::BoundExpr;

const NEW_ROW: &str = "__NEW_ROW";

/// Bind a possibly routine/rowid-lowered DML expression.
fn bind_dml_expr(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
    catalog: &CatalogState,
    config: &dyn BindConfig,
    rowid: Option<(&trixdb_frontend_support::lower::RowAddress, Option<&str>)>,
) -> Result<BoundExpr, DbError> {
    let routine_lowered = trixdb_dialect_oracle::routine::lower_expr(
        expr,
        catalog,
        config.dialect(),
        config.schema(),
        config.routine_package(),
    );
    let lowered = rowid.map(|(address, alias)| {
        trixdb_dialect_oracle::rowid::lower_table_expr(
            routine_lowered.as_ref(),
            address.clone(),
            alias,
        )
    });
    binder.bind(
        lowered.as_deref().unwrap_or(routine_lowered.as_ref()),
        scope,
    )
}

fn bind_returning_exprs(
    binder: &mut Binder<'_>,
    scope: &Scope,
    items: Option<&[SelectItem]>,
) -> Result<Vec<BoundExpr>, DbError> {
    items
        .unwrap_or_default()
        .iter()
        .map(|item| match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                binder.bind(expr, scope)
            }
            _ => Err(DbError::Unsupported("RETURNING takes expressions".into())),
        })
        .collect()
}

fn returning_names(items: &[SelectItem], exprs: &[BoundExpr]) -> Vec<String> {
    items
        .iter()
        .zip(exprs)
        .map(|(item, _expr)| {
            let name = match item {
                SelectItem::ExprWithAlias { alias, .. } => alias.value.clone(),
                other => other.to_string(),
            };
            name.to_ascii_uppercase()
        })
        .collect()
}

fn resolve_target_columns(
    table: &TableDef,
    column_names: &[ObjectName],
    config: &dyn BindConfig,
) -> Result<Vec<usize>, DbError> {
    if column_names.is_empty() {
        return Ok(table
            .columns
            .iter()
            .enumerate()
            .filter_map(|(idx, col)| (!col.hidden).then_some(idx))
            .collect());
    }
    let mut out = Vec::with_capacity(column_names.len());
    let mut seen = std::collections::HashSet::with_capacity(column_names.len());
    for col_obj in column_names {
        let parts = config.object_name_parts(col_obj)?;
        let col_name = parts.last().cloned().unwrap_or_default();
        let idx = table
            .column_index(&col_name)
            .filter(|i| !table.columns[*i].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        if !seen.insert(idx) {
            return Err(DbError::DuplicateColumn(col_name.clone()));
        }
        out.push(idx);
    }
    Ok(out)
}

fn resolve_table_by_name(
    name: &ObjectName,
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Result<(BoundTable, std::sync::Arc<TableDef>), DbError> {
    let parts = config.object_name_parts(name)?;
    let (schema, table_name) = config.resolve_schema_name(&parts);
    let (schema, table_name) = catalog.resolve_object_name(&schema, &table_name);
    if catalog.table(&schema, &table_name).is_none() && catalog.view(&schema, &table_name).is_some()
    {
        return Err(DbError::Unsupported(
            "DML through views is not supported".into(),
        ));
    }
    let table = catalog
        .table(&schema, &table_name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{table_name}")))?;
    let qualifier = table.name.clone();
    Ok((
        BoundTable {
            schema,
            name: table_name,
            qualifier,
        },
        table,
    ))
}

fn single_write_table(
    table: &TableWithJoins,
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Result<(BoundTable, TableDef, Scope), DbError> {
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
    let parts = config.object_name_parts(name)?;
    let (schema, table_name) = config.resolve_schema_name(&parts);
    let written = table_name.clone();
    let (schema, table_name) = catalog.resolve_object_name(&schema, &table_name);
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
        .map(|alias| config.frontend().normalize_ident(&alias.name))
        .unwrap_or(written);
    let scope = table.scope(Some(qualifier.clone()));
    let bound = BoundTable {
        schema,
        name: table_name,
        qualifier,
    };
    Ok((bound, table.as_ref().clone(), scope))
}

fn check_assignable(
    catalog: &CatalogState,
    table: &TableDef,
    column: usize,
) -> Result<(), DbError> {
    let generated = catalog.table_extras(table.id).is_some()
        && catalog
            .column_generated_expr(table.id, &table.columns[column].name)
            .is_some();
    if generated {
        return Err(DbError::Rule(trixdb_core::Rule::VirtualColumnWrite(
            trixdb_core::WriteKind::Update,
        )));
    }
    if catalog
        .column_identity(table.id, &table.columns[column].name)
        .is_some_and(|identity| identity.generation == trixdb_catalog::IdentityGeneration::Always)
    {
        return Err(DbError::Rule(trixdb_core::Rule::IdentityAlwaysWrite(
            trixdb_core::WriteKind::Update,
        )));
    }
    Ok(())
}

/// Lowering source for one parsed UPDATE.
pub(crate) struct UpdateLowering<'a> {
    update: &'a Update,
}

impl<'a> UpdateLowering<'a> {
    pub(crate) fn new(update: &'a Update) -> Self {
        Self { update }
    }
}

impl UpdatePlanSource for UpdateLowering<'_> {
    fn validate(&self, config: &dyn BindConfig) -> Result<bool, DbError> {
        let update = self.update;
        if update.from.is_some()
            || update.output.is_some()
            || update.or.is_some()
            || (!config.semantics().ordered_dml
                && (!update.order_by.is_empty() || update.limit.is_some()))
        {
            return Err(DbError::Unsupported(
                "unsupported UPDATE form for embedded Oracle v1".into(),
            ));
        }
        Ok(update.returning.is_some())
    }

    fn lower(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        deferred: bool,
    ) -> Result<(BoundWritePlan, bool), DbError> {
        let update = self.update;
        let (bound_table, table, scope) = single_write_table(&update.table, catalog, config)?;
        let rowid_alias = match &update.table.relation {
            TableFactor::Table { alias, .. } => alias
                .as_ref()
                .map(|a| config.frontend().normalize_ident(&a.name)),
            _ => None,
        };
        let rowid_address = trixdb_frontend_support::lower::table_row_address(catalog, &table);
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        binder.defer_binds = deferred;
        binder.capture_bind_slots = deferred;
        binder.allow_sequence_refs = true;
        binder.allow_scalar_subqueries = true;
        let mut assignments = Vec::with_capacity(update.assignments.len());
        for assignment in &update.assignments {
            let AssignmentTarget::ColumnName(object) = &assignment.target else {
                return Err(DbError::Unsupported(
                    "tuple UPDATE assignments are not supported".into(),
                ));
            };
            let parts = config.object_name_parts(object)?;
            let name = parts.last().cloned().unwrap_or_default();
            let column_idx = table
                .column_index(&name)
                .filter(|index| !table.columns[*index].hidden)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
            check_assignable(catalog, &table, column_idx)?;
            let expr = bind_dml_expr(
                &mut binder,
                &assignment.value,
                &scope,
                catalog,
                config,
                rowid_address
                    .as_ref()
                    .map(|address| (address, rowid_alias.as_deref())),
            )?;
            assignments.push((column_idx, expr));
        }
        binder.allow_sequence_refs = false;
        let predicate = update
            .selection
            .as_ref()
            .map(|expr| {
                bind_dml_expr(
                    &mut binder,
                    expr,
                    &scope,
                    catalog,
                    config,
                    rowid_address
                        .as_ref()
                        .map(|address| (address, rowid_alias.as_deref())),
                )
            })
            .transpose()?;
        let (order_keys, limit) =
            bind_order_limit(&mut binder, &scope, &update.order_by, update.limit.as_ref())?;
        binder.allow_scalar_subqueries = false;
        let returning = bind_returning_exprs(&mut binder, &scope, update.returning.as_deref())?;
        let returning_names = update
            .returning
            .as_ref()
            .map(|items| returning_names(items, &returning));
        let captures = crate::subquery_runner::subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        let assignments = assignments
            .into_iter()
            .map(|(column_idx, expr)| {
                Ok::<(usize, BoundExpr), DbError>((
                    column_idx,
                    resolve_dml_sequence_refs(vec![expr], catalog)?
                        .into_iter()
                        .next()
                        .expect("one in one out"),
                ))
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        let reusable = !binder.template_uncacheable;
        let exprs = WriteExprs {
            assignments,
            predicate,
            order_keys,
            limit,
            returning,
            returning_names,
        };
        Ok((
            BoundWritePlan {
                table: bound_table,
                captures,
                exprs,
            },
            reusable,
        ))
    }
}

/// Lowering source for one parsed DELETE.
pub(crate) struct DeleteLowering<'a> {
    delete: &'a Delete,
}

impl<'a> DeleteLowering<'a> {
    pub(crate) fn new(delete: &'a Delete) -> Self {
        Self { delete }
    }
}

impl DeletePlanSource for DeleteLowering<'_> {
    fn validate(&self, config: &dyn BindConfig) -> Result<bool, DbError> {
        let delete = self.delete;
        if delete.output.is_some()
            || delete.using.is_some()
            || (!config.semantics().ordered_dml
                && (!delete.order_by.is_empty() || delete.limit.is_some()))
            || !delete.tables.is_empty()
        {
            return Err(DbError::Unsupported(
                "unsupported DELETE form for embedded Oracle v1".into(),
            ));
        }
        Ok(delete.returning.is_some())
    }

    fn lower(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        deferred: bool,
    ) -> Result<(BoundWritePlan, bool), DbError> {
        let delete = self.delete;
        let tables = match &delete.from {
            FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
        };
        if tables.len() != 1 {
            return Err(DbError::Unsupported(
                "multi-table DELETE is not supported".into(),
            ));
        }
        let (bound_table, table, scope) = single_write_table(&tables[0], catalog, config)?;
        let rowid_alias = match &tables[0].relation {
            TableFactor::Table { alias, .. } => alias
                .as_ref()
                .map(|a| config.frontend().normalize_ident(&a.name)),
            _ => None,
        };
        let rowid_address = trixdb_frontend_support::lower::table_row_address(catalog, &table);
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        binder.defer_binds = deferred;
        binder.capture_bind_slots = deferred;
        binder.allow_scalar_subqueries = true;
        let predicate = delete
            .selection
            .as_ref()
            .map(|expr| {
                bind_dml_expr(
                    &mut binder,
                    expr,
                    &scope,
                    catalog,
                    config,
                    rowid_address
                        .as_ref()
                        .map(|address| (address, rowid_alias.as_deref())),
                )
            })
            .transpose()?;
        let (order_keys, limit) =
            bind_order_limit(&mut binder, &scope, &delete.order_by, delete.limit.as_ref())?;
        binder.allow_scalar_subqueries = false;
        let returning = bind_returning_exprs(&mut binder, &scope, delete.returning.as_deref())?;
        let returning_names = delete
            .returning
            .as_ref()
            .map(|items| returning_names(items, &returning));
        let captures = crate::subquery_runner::subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        let reusable = !binder.template_uncacheable;
        let exprs = WriteExprs {
            assignments: Vec::new(),
            predicate,
            order_keys,
            limit,
            returning,
            returning_names,
        };
        Ok((
            BoundWritePlan {
                table: bound_table,
                captures,
                exprs,
            },
            reusable,
        ))
    }
}

fn insert_target_columns(
    table: &TableDef,
    insert: &Insert,
    config: &dyn BindConfig,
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
        let parts = config.object_name_parts(object)?;
        let Some(name) = parts.last() else {
            return Err(DbError::Syntax("empty INSERT column name".into()));
        };
        let index = table
            .column_index(name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        if out.contains(&index) {
            return Err(DbError::DuplicateColumn(name.clone()));
        }
        out.push(index);
    }
    Ok(out)
}

/// Lowering source for one parsed INSERT.
pub(crate) struct InsertLowering<'a> {
    insert: &'a Insert,
}

impl<'a> InsertLowering<'a> {
    pub(crate) fn new(insert: &'a Insert) -> Self {
        Self { insert }
    }

    /// Resolve the target table and target columns for batch drivers.
    pub(crate) fn lower_target_plan(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
    ) -> Result<BoundInsertTarget, DbError> {
        <Self as InsertPlanSource>::lower_target(self, catalog, config)
    }
}

impl InsertPlanSource for InsertLowering<'_> {
    fn returning_requested(&self) -> bool {
        self.insert.returning.is_some()
    }

    fn lower_target(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
    ) -> Result<BoundInsertTarget, DbError> {
        let insert = self.insert;
        if insert.overwrite
            || insert.partitioned.is_some()
            || !insert.after_columns.is_empty()
            || insert.output.is_some()
            || !insert.assignments.is_empty()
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
        let parts = config.object_name_parts(table_name)?;
        let (schema, name) = config.resolve_schema_name(&parts);
        let (schema, name) = catalog.resolve_object_name(&schema, &name);
        if catalog.table(&schema, &name).is_none() && catalog.view(&schema, &name).is_some() {
            return Err(DbError::Unsupported(
                "DML through views is not supported".into(),
            ));
        }
        let table = catalog
            .table(&schema, &name)
            .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
        let target_columns = insert_target_columns(&table, insert, config)?;
        let qualifier = table.name.clone();
        Ok(BoundInsertTarget {
            table: BoundTable {
                schema,
                name,
                qualifier,
            },
            target_columns,
        })
    }

    fn lower_inputs(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        width: usize,
    ) -> Result<BoundInsertInputs, DbError> {
        let insert = self.insert;
        let Some(source) = &insert.source else {
            return Ok(BoundInsertInputs::Missing);
        };
        match source.body.as_ref() {
            SetExpr::Values(values)
                if source.order_by.is_none()
                    && source.limit_clause.is_none()
                    && source.fetch.is_none() =>
            {
                let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
                binder.allow_sequence_refs = true;
                binder.allow_scalar_subqueries = true;
                let empty_scope = Scope::default();
                let mut rows = Vec::with_capacity(values.rows.len());
                for row in &values.rows {
                    if row.content.len() != width {
                        return Err(insert_arity_error(row.content.len(), width));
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
                        cells.push(ValuesCell::Expr(bind_dml_expr(
                            &mut binder,
                            expr,
                            &empty_scope,
                            catalog,
                            config,
                            None,
                        )?));
                    }
                    rows.push(cells);
                }
                let rows = rows
                    .into_iter()
                    .map(|row| {
                        row.into_iter()
                            .map(|cell| match cell {
                                ValuesCell::Default => Ok(ValuesCell::Default),
                                ValuesCell::Expr(expr) => Ok(ValuesCell::Expr(
                                    resolve_dml_sequence_refs(vec![expr], catalog)?
                                        .into_iter()
                                        .next()
                                        .expect("one in one out"),
                                )),
                            })
                            .collect::<Result<Vec<_>, DbError>>()
                    })
                    .collect::<Result<Vec<_>, DbError>>()?;
                let captures = crate::subquery_runner::subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
                Ok(BoundInsertInputs::Values { rows, captures })
            }
            _ => Ok(BoundInsertInputs::Query(Box::new(
                crate::subquery_runner::source_query((**source).clone()),
            ))),
        }
    }

    fn lower_upsert(
        &self,
        _catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundUpsert>, DbError> {
        let syntax = trixdb_dialect_mysql::lower::upsert_syntax(
            self.insert,
            config.semantics().upsert_syntax,
        )?;
        let Some(syntax) = syntax else {
            return Ok(None);
        };
        let (row_alias, assignments) = match syntax {
            trixdb_dialect_mysql::lower::UpsertSyntax::Ignore => {
                return Ok(Some(BoundUpsert::Ignore));
            }
            trixdb_dialect_mysql::lower::UpsertSyntax::Replace => {
                return Ok(Some(BoundUpsert::Replace));
            }
            trixdb_dialect_mysql::lower::UpsertSyntax::Update {
                row_alias,
                assignments,
            } => (row_alias, assignments),
        };
        let existing = table.scope(None);
        let mut rejected = table.scope(Some(row_alias.unwrap_or_else(|| NEW_ROW.into())));
        for column in &mut rejected.columns {
            // Unqualified names mean the existing row.
            column.hidden = true;
        }
        let scope = existing.merge(&rejected);
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        let mut bound = Vec::with_capacity(assignments.len());
        for assignment in assignments {
            let column = table
                .column_index(&assignment.column)
                .filter(|index| !table.columns[*index].hidden)
                .ok_or_else(|| DbError::ColumnNotFound(assignment.column.clone()))?;
            let value = trixdb_dialect_mysql::lower::rejected_row_values(assignment.value, NEW_ROW);
            bound.push((column, binder.bind(&value, &scope)?));
        }
        Ok(Some(BoundUpsert::Update(bound)))
    }

    fn lower_returning(
        &self,
        table: &TableDef,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<Option<BoundReturning>, DbError> {
        let Some(items) = self.insert.returning.as_deref() else {
            return Ok(None);
        };
        let scope = table.scope(None);
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        let exprs = bind_returning_exprs(&mut binder, &scope, Some(items))?;
        let names = returning_names(items, &exprs);
        Ok(Some(BoundReturning { exprs, names }))
    }
}

/// Lowering source for one parsed MERGE.
pub(crate) struct MergeLowering<'a> {
    merge: &'a Merge,
}

impl<'a> MergeLowering<'a> {
    pub(crate) fn new(merge: &'a Merge) -> Self {
        Self { merge }
    }

    fn returning_items(&self) -> Result<Option<&[SelectItem]>, DbError> {
        match &self.merge.output {
            None => Ok(None),
            Some(OutputClause::Returning { select_items, .. }) => Ok(Some(select_items)),
            Some(_) => Err(DbError::Unsupported(
                "MERGE OUTPUT clause is not supported".into(),
            )),
        }
    }
}

impl MergePlanSource for MergeLowering<'_> {
    fn validate(&self) -> Result<bool, DbError> {
        if self.merge.clauses.is_empty() {
            return Err(DbError::Syntax("MERGE requires a WHEN clause".into()));
        }
        Ok(self.returning_items()?.is_some())
    }

    fn lower_target(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
    ) -> Result<BoundTable, DbError> {
        let TableFactor::Table { name, alias, .. } = &self.merge.table else {
            return Err(DbError::Unsupported(
                "MERGE target must be a base table".into(),
            ));
        };
        let (mut bound, table) = resolve_table_by_name(name, catalog, config)?;
        bound.qualifier = alias
            .as_ref()
            .map(|a| config.frontend().normalize_ident(&a.name))
            .unwrap_or_else(|| table.name.clone());
        Ok(bound)
    }

    fn lower_returning(
        &self,
        table: &TableDef,
        target_scope: &Scope,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<Option<BoundReturning>, DbError> {
        let _ = table;
        let Some(items) = self.returning_items()? else {
            return Ok(None);
        };
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        let exprs = bind_returning_exprs(&mut binder, target_scope, Some(items))?;
        let names = returning_names(items, &exprs);
        Ok(Some(BoundReturning { exprs, names }))
    }

    fn lower_source(&self, config: &dyn BindConfig) -> Result<BoundMergeSource, DbError> {
        let mut dummy_query = config
            .frontend()
            .parse_select_query("SELECT * FROM DUAL")
            .map_err(|_| DbError::Internal("synthetic MERGE source query failed".into()))?;
        let SetExpr::Select(select) = dummy_query.body.as_mut() else {
            return Err(DbError::Internal(
                "synthetic MERGE source SELECT failed".into(),
            ));
        };
        select.from = vec![TableWithJoins {
            relation: self.merge.source.clone(),
            joins: Vec::new(),
        }];
        let src_qualifier = match &self.merge.source {
            TableFactor::Table { name, alias, .. } => {
                if let Some(a) = alias {
                    Some(config.frontend().normalize_ident(&a.name))
                } else {
                    config
                        .object_name_parts(name)
                        .ok()
                        .and_then(|p| p.last().cloned())
                }
            }
            TableFactor::Derived { alias, .. } => alias
                .as_ref()
                .map(|a| config.frontend().normalize_ident(&a.name)),
            _ => None,
        };
        Ok(BoundMergeSource {
            query: crate::subquery_runner::source_query(dummy_query),
            qualifier: src_qualifier,
        })
    }

    fn lower_body(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        target_scope: &Scope,
        source_scope: &Scope,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<BoundMergeBody, DbError> {
        let merge = self.merge;
        let combined_scope = target_scope.merge(source_scope);
        let target_width = target_scope.columns.len();
        let mut binder = Binder::new(inputs.values, config, crate::dialect::frontend_ops_static(config.dialect()), inputs.layout);
        binder.allow_sequence_refs = true;
        binder.allow_scalar_subqueries = true;
        let on_cond = bind_dml_expr(
            &mut binder,
            &merge.on,
            &combined_scope,
            catalog,
            config,
            None,
        )?;
        let on_columns: std::collections::HashSet<usize> = {
            let mut columns = std::collections::HashSet::new();
            let _ = visit_expressions(&merge.on, |expr| {
                let parts = match expr {
                    Expr::Identifier(ident) => std::slice::from_ref(ident),
                    Expr::CompoundIdentifier(parts) => parts.as_slice(),
                    _ => return std::ops::ControlFlow::<()>::Continue(()),
                };
                if let Some((column, qualifiers)) = parts.split_last() {
                    let qualifier = qualifiers
                        .last()
                        .map(|part| config.frontend().normalize_ident(part));
                    if let Ok(index) = combined_scope.resolve(
                        qualifier.as_deref(),
                        &config.frontend().normalize_ident(column),
                    ) && index < target_width
                    {
                        columns.insert(index);
                    }
                }
                std::ops::ControlFlow::<()>::Continue(())
            });
            columns
        };
        let mut clauses = Vec::with_capacity(merge.clauses.len());
        for clause in &merge.clauses {
            let clause_pred = clause
                .predicate
                .as_ref()
                .map(|p| bind_dml_expr(&mut binder, p, &combined_scope, catalog, config, None))
                .transpose()?;
            match (&clause.clause_kind, &clause.action) {
                (MergeClauseKind::Matched, MergeAction::Update(upd)) => {
                    let mut assignments = Vec::with_capacity(upd.assignments.len());
                    for assignment in &upd.assignments {
                        let AssignmentTarget::ColumnName(object) = &assignment.target else {
                            return Err(DbError::Unsupported(
                                "tuple MERGE UPDATE assignments are not supported".into(),
                            ));
                        };
                        let parts = config.object_name_parts(object)?;
                        let col_name = parts.last().cloned().unwrap_or_default();
                        let col_idx = table
                            .column_index(&col_name)
                            .filter(|i| !table.columns[*i].hidden)
                            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
                        if on_columns.contains(&col_idx) {
                            return Err(DbError::Rule(trixdb_core::Rule::MergeUpdatesJoinColumn(
                                col_name.to_string(),
                            )));
                        }
                        check_assignable(catalog, table, col_idx)?;
                        let expr = bind_dml_expr(
                            &mut binder,
                            &assignment.value,
                            &combined_scope,
                            catalog,
                            config,
                            None,
                        )?;
                        let expr = resolve_dml_sequence_refs(vec![expr], catalog)?
                            .into_iter()
                            .next()
                            .expect("one in one out");
                        assignments.push((col_idx, expr));
                    }
                    let update_pred = upd
                        .update_predicate
                        .as_ref()
                        .map(|p| {
                            bind_dml_expr(&mut binder, p, &combined_scope, catalog, config, None)
                        })
                        .transpose()?;
                    let delete_pred = upd
                        .delete_predicate
                        .as_ref()
                        .map(|p| {
                            bind_dml_expr(&mut binder, p, &combined_scope, catalog, config, None)
                        })
                        .transpose()?;
                    clauses.push(BoundMergeClause::MatchedUpdate {
                        clause_pred,
                        update_pred,
                        delete_pred,
                        assignments,
                    });
                }
                (MergeClauseKind::Matched, MergeAction::Delete { .. }) => {
                    clauses.push(BoundMergeClause::MatchedDelete { clause_pred });
                }
                (
                    MergeClauseKind::NotMatched | MergeClauseKind::NotMatchedByTarget,
                    MergeAction::Insert(ins),
                ) => {
                    let target_cols = resolve_target_columns(table, &ins.columns, config)?;
                    let MergeInsertKind::Values(values) = &ins.kind else {
                        return Err(DbError::Unsupported(
                            "MERGE INSERT ROW syntax is not supported".into(),
                        ));
                    };
                    let mut values_rows = Vec::with_capacity(values.rows.len());
                    for vrow in &values.rows {
                        if vrow.content.len() != target_cols.len() {
                            return Err(insert_arity_error(vrow.content.len(), target_cols.len()));
                        }
                        let mut cells = Vec::with_capacity(vrow.content.len());
                        for expr in &vrow.content {
                            if let Expr::Identifier(ident) = expr
                                && ident.quote_style.is_none()
                                && ident.value.eq_ignore_ascii_case("DEFAULT")
                            {
                                cells.push(ValuesCell::Default);
                                continue;
                            }
                            let bound = bind_dml_expr(
                                &mut binder,
                                expr,
                                &combined_scope,
                                catalog,
                                config,
                                None,
                            )?;
                            let bound = resolve_dml_sequence_refs(vec![bound], catalog)?
                                .into_iter()
                                .next()
                                .expect("one in one out");
                            cells.push(ValuesCell::Expr(bound));
                        }
                        values_rows.push(cells);
                    }
                    let insert_pred = ins
                        .insert_predicate
                        .as_ref()
                        .map(|p| {
                            bind_dml_expr(&mut binder, p, &combined_scope, catalog, config, None)
                        })
                        .transpose()?;
                    clauses.push(BoundMergeClause::NotMatchedInsert {
                        clause_pred,
                        insert_pred,
                        target: BoundInsertTarget {
                            table: BoundTable {
                                schema: table.schema.clone(),
                                name: table.name.clone(),
                                qualifier: table.name.clone(),
                            },
                            target_columns: target_cols,
                        },
                        values_rows,
                    });
                }
                _ => {
                    return Err(DbError::Unsupported("unsupported MERGE WHEN clause".into()));
                }
            }
        }
        let captures = crate::subquery_runner::subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        Ok(BoundMergeBody {
            on_cond,
            clauses,
            captures,
        })
    }
}

enum InsertAllShape {
    Unconditional(Vec<trixdb_dialect_oracle::insert_all::MultiTableIntoAst>),
    Conditional {
        is_first: bool,
        whens: Vec<trixdb_dialect_oracle::insert_all::MultiTableWhenAst>,
        elses: Vec<trixdb_dialect_oracle::insert_all::MultiTableIntoAst>,
    },
}

/// Lowering source for one parsed Oracle multitable INSERT.
struct InsertAllLowering {
    shape: InsertAllShape,
    source: SourceQuery,
    scanned_layout: BindLayout,
}

pub(crate) fn insert_all_source(
    sql: &str,
) -> Result<Option<Box<dyn InsertAllPlanSource>>, DbError> {
    let Some((ast, scanned_layout)) = trixdb_dialect_oracle::insert_all::parse(sql)? else {
        return Ok(None);
    };
    let lowering = match ast {
        trixdb_dialect_oracle::insert_all::MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        } => InsertAllLowering {
            shape: InsertAllShape::Unconditional(into_clauses),
            source: crate::subquery_runner::source_query(*source),
            scanned_layout,
        },
        trixdb_dialect_oracle::insert_all::MultiTableInsertAst::Conditional {
            is_first,
            when_clauses,
            else_clauses,
            source,
        } => InsertAllLowering {
            shape: InsertAllShape::Conditional {
                is_first,
                whens: when_clauses,
                elses: else_clauses,
            },
            source: crate::subquery_runner::source_query(*source),
            scanned_layout,
        },
    };
    Ok(Some(Box::new(lowering)))
}

fn lower_multi_into(
    into: &trixdb_dialect_oracle::insert_all::MultiTableIntoAst,
    source_scope: &Scope,
    binder: &mut Binder<'_>,
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Result<BoundInsertAllTarget, DbError> {
    let (bound_table, table) = resolve_table_by_name(&into.table, catalog, config)?;
    let target_cols = resolve_target_columns(&table, &into.columns, config)?;
    let values = match &into.values {
        None => {
            if source_scope.columns.len() != target_cols.len() {
                return Err(insert_arity_error(
                    source_scope.columns.len(),
                    target_cols.len(),
                ));
            }
            None
        }
        Some(exprs) => {
            if exprs.len() != target_cols.len() {
                return Err(insert_arity_error(exprs.len(), target_cols.len()));
            }
            let mut cells = Vec::with_capacity(exprs.len());
            for expr in exprs {
                if let Expr::Identifier(ident) = expr
                    && ident.quote_style.is_none()
                    && ident.value.eq_ignore_ascii_case("DEFAULT")
                {
                    cells.push(ValuesCell::Default);
                    continue;
                }
                let bound = binder.bind(expr, source_scope)?;
                let bound = resolve_dml_sequence_refs(vec![bound], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out");
                cells.push(ValuesCell::Expr(bound));
            }
            Some(cells)
        }
    };
    Ok(BoundInsertAllTarget {
        table: bound_table,
        target_columns: target_cols,
        values,
    })
}

impl InsertAllPlanSource for InsertAllLowering {
    fn effective_layout<'a>(&'a self, fallback: &'a BindLayout) -> &'a BindLayout {
        if fallback.arity == 0 && !self.scanned_layout.occurrences.is_empty() {
            &self.scanned_layout
        } else {
            fallback
        }
    }

    fn source_query(&self) -> &SourceQuery {
        &self.source
    }

    fn lower_plan(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        binds: &[Value],
        layout: &BindLayout,
        source_scope: &Scope,
    ) -> Result<BoundInsertAllLowered, DbError> {
        let mut binder = Binder::new(binds, config, crate::dialect::frontend_ops_static(config.dialect()), layout);
        binder.allow_sequence_refs = true;
        binder.allow_scalar_subqueries = true;
        let plan = match &self.shape {
            InsertAllShape::Unconditional(into_clauses) => {
                let mut compiled = Vec::with_capacity(into_clauses.len());
                for into in into_clauses {
                    compiled.push(lower_multi_into(
                        into,
                        source_scope,
                        &mut binder,
                        catalog,
                        config,
                    )?);
                }
                BoundInsertAllPlan::Unconditional(compiled)
            }
            InsertAllShape::Conditional {
                is_first,
                whens,
                elses,
            } => {
                let mut compiled_whens = Vec::with_capacity(whens.len());
                for w in whens {
                    let cond = binder.bind(&w.condition, source_scope)?;
                    let mut compiled = Vec::with_capacity(w.into_clauses.len());
                    for into in &w.into_clauses {
                        compiled.push(lower_multi_into(
                            into,
                            source_scope,
                            &mut binder,
                            catalog,
                            config,
                        )?);
                    }
                    compiled_whens.push((cond, compiled));
                }
                let mut compiled_elses = Vec::with_capacity(elses.len());
                for into in elses {
                    compiled_elses.push(lower_multi_into(
                        into,
                        source_scope,
                        &mut binder,
                        catalog,
                        config,
                    )?);
                }
                BoundInsertAllPlan::Conditional {
                    is_first: *is_first,
                    whens: compiled_whens,
                    elses: compiled_elses,
                }
            }
        };
        let captures = crate::subquery_runner::subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        Ok(BoundInsertAllLowered { plan, captures })
    }
}
