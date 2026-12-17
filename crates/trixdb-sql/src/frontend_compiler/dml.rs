//! Parser-aware DML lowering: turns parsed INSERT/UPDATE/DELETE/MERGE and
//! Oracle multitable INSERT syntax into the parser-free plans executed by the
//! DML mutation pipeline.

use crate::dialect::BindConfigExt as _;
use sqlparser::ast::{
    AssignmentTarget, Delete, Expr, FromTable, Insert, JoinConstraint, JoinOperator, Merge,
    MergeAction, MergeClauseKind, MergeInsertKind, ObjectName, OutputClause, SelectItem, SetExpr,
    TableFactor, TableObject, TableWithJoins, Update, visit_expressions,
};
use trixdb_catalog::{CatalogState, TableDef};
use trixdb_compiler_port::BindConfig;
use trixdb_compiler_port::dml::{
    BoundInsertAllLowered, BoundInsertAllPlan, BoundInsertAllTarget, BoundInsertInputs,
    BoundInsertTarget, BoundJoinTarget, BoundJoinWrite, BoundMergeBody, BoundMergeClause,
    BoundMergeSource, BoundReturning, BoundSingleWrite, BoundTable, BoundUpsert, BoundWritePlan,
    DeletePlanSource, InsertAllPlanSource, InsertPlanSource, LowerContext, MergePlanSource,
    Mutation, SourceQuery, UpdatePlanSource, ValuesCell, ViewRowCheck, WriteExprs,
    insert_arity_error, resolve_dml_sequence_refs,
};
use trixdb_core::{DbError, Dialect};
use trixdb_frontend_support::CatalogScope;
use trixdb_frontend_support::expr_bind::{Binder, bind_order_limit};
use trixdb_ir::Scope;
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::spec::JoinType;

const NEW_ROW: &str = "__NEW_ROW";

use std::sync::Arc;

use sqlparser::ast::Statement as Ast;
use trixdb_dialect_oracle::insert_all::{
    MultiTableInsertAst, MultiTableIntoAst, MultiTableWhenAst,
};

use crate::parser::ParsedStatement;
use crate::subquery_runner::{join_source_query, source_query, subquery_plan};
use crate::view_write::{BoundViewDml, ViewDmlEvent};

/// The lowering of a write to a table, refusing forms no execution could run.
pub(crate) fn lower(
    parsed: &Arc<ParsedStatement>,
    config: &dyn BindConfig,
) -> Result<Mutation, DbError> {
    let parsed = Arc::clone(parsed);
    Ok(match &parsed.statement {
        Ast::Insert(insert) => {
            check_insert_form(insert)?;
            Mutation::Insert(Arc::new(InsertLowering(parsed)))
        }
        Ast::Update(update) => {
            if update.from.is_some()
                || update.output.is_some()
                || update
                    .or
                    .as_ref()
                    .is_some_and(|or| *or != sqlparser::ast::SqliteOnConflict::Ignore)
                || (!config.semantics().ordered_dml
                    && (!update.order_by.is_empty() || update.limit.is_some()))
            {
                return Err(DbError::Unsupported("unsupported UPDATE form".into()));
            }
            if !update.table.joins.is_empty() {
                if config.dialect() != Dialect::MySql {
                    return Err(DbError::Unsupported(
                        "joined UPDATE targets are not supported".into(),
                    ));
                }
                if !update.order_by.is_empty() {
                    return Err(DbError::Mysql {
                        code: 1221,
                        message: "Incorrect usage of UPDATE and ORDER BY".into(),
                    });
                }
                if update.limit.is_some() {
                    return Err(DbError::Mysql {
                        code: 1221,
                        message: "Incorrect usage of UPDATE and LIMIT".into(),
                    });
                }
                Mutation::Update(Arc::new(MultiUpdateLowering(parsed)))
            } else {
                Mutation::Update(Arc::new(UpdateLowering(parsed)))
            }
        }
        Ast::Delete(delete) => {
            if delete.output.is_some() {
                return Err(DbError::Unsupported("unsupported DELETE form".into()));
            }
            let from = match &delete.from {
                FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
            };
            let simple = delete.tables.is_empty()
                && delete.using.is_none()
                && from.len() == 1
                && from[0].joins.is_empty()
                && matches!(from[0].relation, TableFactor::Table { .. });
            if !simple {
                if config.dialect() != Dialect::MySql {
                    return Err(DbError::Unsupported(
                        "multi-table DELETE is not supported".into(),
                    ));
                }
                if !delete.order_by.is_empty() || delete.limit.is_some() {
                    // MySQL rejects ORDER BY/LIMIT on a multi-table DELETE as
                    // syntax, before any semantic check.
                    return Err(DbError::Mysql {
                        code: 1064,
                        message: "You have an error in your SQL syntax; multi-table DELETE does not accept ORDER BY or LIMIT".into(),
                    });
                }
                Mutation::Delete(Arc::new(MultiDeleteLowering(parsed)))
            } else {
                if !config.semantics().ordered_dml
                    && (!delete.order_by.is_empty() || delete.limit.is_some())
                {
                    return Err(DbError::Unsupported("unsupported DELETE form".into()));
                }
                Mutation::Delete(Arc::new(DeleteLowering(parsed)))
            }
        }
        Ast::Merge(merge) => {
            if merge.clauses.is_empty() {
                return Err(DbError::Syntax("MERGE requires a WHEN clause".into()));
            }
            returning_items(merge)?;
            Mutation::Merge(Arc::new(MergeLowering(parsed)))
        }
        _ => return Err(not_a_write()),
    })
}

fn not_a_write() -> DbError {
    DbError::Internal("a write lowering over another statement".into())
}

/// Lower a MySQL write whose target is an updatable view.
pub(crate) fn lower_view(
    parsed: &Arc<ParsedStatement>,
    _config: &dyn BindConfig,
    schema: String,
    name: String,
) -> Result<Mutation, DbError> {
    let parsed = Arc::clone(parsed);
    let view = |schema: String, name: String| ViewTarget {
        schema,
        name,
    };
    Ok(match &parsed.statement {
        Ast::Insert(insert) => {
            check_insert_form(insert)?;
            Mutation::Insert(Arc::new(ViewInsertLowering {
                parsed,
                view: view(schema, name),
            }))
        }
        Ast::Update(update) => {
            if update.from.is_some()
                || update.output.is_some()
                || update
                    .or
                    .as_ref()
                    .is_some_and(|or| *or != sqlparser::ast::SqliteOnConflict::Ignore)
                || !update.table.joins.is_empty()
                || !matches!(update.table.relation, TableFactor::Table { .. })
                || (!_config.semantics().ordered_dml
                    && (!update.order_by.is_empty() || update.limit.is_some()))
            {
                return Err(DbError::Unsupported("unsupported UPDATE form".into()));
            }
            Mutation::Update(Arc::new(ViewUpdateLowering {
                parsed,
                view: view(schema, name),
            }))
        }
        Ast::Delete(delete) => {
            let tables = match &delete.from {
                FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
            };
            if delete.output.is_some()
                || delete.using.is_some()
                || (!_config.semantics().ordered_dml
                    && (!delete.order_by.is_empty() || delete.limit.is_some()))
                || !delete.tables.is_empty()
                || tables.len() != 1
                || !tables[0].joins.is_empty()
                || !matches!(tables[0].relation, TableFactor::Table { .. })
            {
                return Err(DbError::Unsupported("unsupported DELETE form".into()));
            }
            Mutation::Delete(Arc::new(ViewDeleteLowering {
                parsed,
                view: view(schema, name),
            }))
        }
        _ => return Err(not_a_write()),
    })
}

struct ViewTarget {
    schema: String,
    name: String,
}

fn bind_view_target(
    context: &LowerContext<'_>,
    event: ViewDmlEvent,
    target: &ViewTarget,
) -> Result<BoundViewDml, DbError> {
    let bound = crate::view_write::resolve_updatable_view(
        context.catalog,
        context.config,
        &target.schema,
        &target.name,
        event,
        context.deferred,
    )?;
    if bound.uncacheable {
        context.depends_on_values();
    }
    Ok(bound)
}

fn view_relation_qualifier(
    relation: &TableFactor,
    config: &dyn BindConfig,
) -> Result<String, DbError> {
    let TableFactor::Table { name, alias, .. } = relation else {
        return Err(DbError::Unsupported(
            "UPDATE/DELETE target must be a base table".into(),
        ));
    };
    let parts = config.object_name_parts(name)?;
    let written = parts.last().cloned().unwrap_or_default();
    Ok(alias
        .as_ref()
        .map(|alias| config.frontend().normalize_ident(&alias.name))
        .unwrap_or(written))
}

fn view_row_checks(bound: &BoundViewDml, predicates: Vec<BoundExpr>) -> Vec<ViewRowCheck> {
    predicates
        .into_iter()
        .map(|predicate| ViewRowCheck {
            view: bound.display.clone(),
            predicate,
        })
        .collect()
}

/// Lowering source for one parsed MySQL INSERT into a view.
struct ViewInsertLowering {
    parsed: Arc<ParsedStatement>,
    view: ViewTarget,
}

impl ViewInsertLowering {
    fn insert(&self) -> Result<&Insert, DbError> {
        match &self.parsed.statement {
            Ast::Insert(insert) => Ok(insert),
            _ => Err(not_a_write()),
        }
    }
}

impl InsertPlanSource for ViewInsertLowering {
    fn returning_requested(&self) -> bool {
        self.insert().is_ok_and(|insert| insert.returning.is_some())
    }

    fn ignore(&self) -> bool {
        self.insert().is_ok_and(|insert| insert.ignore)
    }

    fn lower_target(&self, context: &LowerContext<'_>) -> Result<BoundInsertTarget, DbError> {
        let bound = bind_view_target(context, ViewDmlEvent::Insert, &self.view)?;
        let insert = self.insert()?;
        let target_columns = view_insert_target_columns(&bound, insert, context.config)?;
        Ok(BoundInsertTarget {
            table: BoundTable {
                schema: bound.table.schema.clone(),
                name: bound.table.name.clone(),
                qualifier: bound.table.name.clone(),
            },
            target_columns,
        })
    }

    fn lower_inputs(
        &self,
        context: &LowerContext<'_>,
        width: usize,
    ) -> Result<BoundInsertInputs, DbError> {
        InsertLowering(Arc::clone(&self.parsed)).lower_inputs(context, width)
    }

    fn lower_upsert(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundUpsert>, DbError> {
        InsertLowering(Arc::clone(&self.parsed)).lower_upsert(context, table)
    }

    fn lower_returning(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundReturning>, DbError> {
        InsertLowering(Arc::clone(&self.parsed)).lower_returning(context, table)
    }

    fn lower_checks(
        &self,
        context: &LowerContext<'_>,
        _table: &TableDef,
    ) -> Result<Vec<ViewRowCheck>, DbError> {
        let bound = bind_view_target(context, ViewDmlEvent::Insert, &self.view)?;
        Ok(view_row_checks(&bound, bound.check_predicates.clone()))
    }
}

fn view_insert_target_columns(
    bound: &BoundViewDml,
    insert: &Insert,
    config: &dyn BindConfig,
) -> Result<Vec<usize>, DbError> {
    let view_columns = &bound.view.columns;
    let positions: Vec<usize> = if insert.columns.is_empty() {
        if let Some(source) = &insert.source
            && let SetExpr::Values(values) = source.body.as_ref()
            && values.rows.iter().all(|row| row.content.is_empty())
        {
            return Ok(Vec::new());
        }
        (0..view_columns.len()).collect()
    } else {
        let mut out = Vec::with_capacity(insert.columns.len());
        for object in &insert.columns {
            let parts = config.object_name_parts(object)?;
            let Some(name) = parts.last() else {
                return Err(DbError::Syntax("empty INSERT column name".into()));
            };
            let position = view_columns
                .iter()
                .position(|column| column.name == *name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
            out.push(position);
        }
        out
    };
    let mut seen = std::collections::HashSet::with_capacity(positions.len());
    let mut targets = Vec::with_capacity(positions.len());
    for position in positions {
        let base = bound
            .direct
            .get(position)
            .and_then(|direct| *direct)
            .ok_or_else(|| bound.non_insertable())?;
        if !seen.insert(base) {
            return Err(DbError::DuplicateColumn(
                bound.table.columns[base].name.clone(),
            ));
        }
        targets.push(base);
    }
    Ok(targets)
}

/// Lowering source for one parsed MySQL UPDATE of a view.
struct ViewUpdateLowering {
    parsed: Arc<ParsedStatement>,
    view: ViewTarget,
}

impl ViewUpdateLowering {
    fn update(&self) -> Result<&Update, DbError> {
        match &self.parsed.statement {
            Ast::Update(update) => Ok(update),
            _ => Err(not_a_write()),
        }
    }
}

impl UpdatePlanSource for ViewUpdateLowering {
    fn returning_requested(&self) -> bool {
        self.update().is_ok_and(|update| update.returning.is_some())
    }

    fn ignore(&self) -> bool {
        self.update().is_ok_and(|update| {
            update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore)
        })
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let update = self.update()?;
        if update.returning.is_some() {
            return Err(DbError::Unsupported(
                "RETURNING from an UPDATE of a view".into(),
            ));
        }
        let ignore = update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore);
        let bound = bind_view_target(context, ViewDmlEvent::Update, &self.view)?;
        let qualifier = view_relation_qualifier(&update.table.relation, config)?;
        let scope = bound.view.scope(Some(qualifier));
        let mut binder = binder_of(context);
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
            let position = bound
                .view
                .columns
                .iter()
                .position(|column| column.name == name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
            let column_idx = bound
                .direct
                .get(position)
                .and_then(|direct| *direct)
                .ok_or_else(|| bound.non_updatable(ViewDmlEvent::Update))?;
            check_assignable(catalog, &bound.table, column_idx)?;
            let expr = bind_dml_expr(
                &mut binder,
                &assignment.value,
                &scope,
                catalog,
                config,
                None,
            )?;
            assignments.push((column_idx, bound.compose_expr(expr)?));
        }
        binder.allow_sequence_refs = false;
        let predicate = update
            .selection
            .as_ref()
            .map(|expr| {
                bind_dml_expr(&mut binder, expr, &scope, catalog, config, None)
                    .and_then(|bound_expr| bound.compose_expr(bound_expr))
            })
            .transpose()?;
        let (order_keys, limit) =
            bind_order_limit(&mut binder, &scope, &update.order_by, update.limit.as_ref())?;
        let order_keys = order_keys
            .into_iter()
            .map(|(expr, descending)| Ok((bound.compose_expr(expr)?, descending)))
            .collect::<Result<Vec<_>, DbError>>()?;
        let limit = limit
            .map(|expr| bound.compose_expr(expr))
            .transpose()?;
        binder.allow_scalar_subqueries = false;
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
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
        settle(context, &binder);
        let exprs = WriteExprs {
            assignments,
            predicate,
            order_keys,
            limit,
            returning: Vec::new(),
            returning_names: None,
            selection_predicates: bound.visible_predicates.clone(),
            row_checks: view_row_checks(&bound, bound.check_predicates.clone()),
        };
        Ok(BoundWritePlan::Single(BoundSingleWrite {
            table: BoundTable {
                schema: bound.table.schema.clone(),
                name: bound.table.name.clone(),
                qualifier: bound.table.name.clone(),
            },
            captures,
            exprs,
            ignore,
        }))
    }
}

/// Lowering source for one parsed MySQL DELETE from a view.
struct ViewDeleteLowering {
    parsed: Arc<ParsedStatement>,
    view: ViewTarget,
}

impl ViewDeleteLowering {
    fn delete(&self) -> Result<&Delete, DbError> {
        match &self.parsed.statement {
            Ast::Delete(delete) => Ok(delete),
            _ => Err(not_a_write()),
        }
    }
}

impl DeletePlanSource for ViewDeleteLowering {
    fn returning_requested(&self) -> bool {
        self.delete().is_ok_and(|delete| delete.returning.is_some())
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let delete = self.delete()?;
        if delete.returning.is_some() {
            return Err(DbError::Unsupported(
                "RETURNING from a DELETE of a view".into(),
            ));
        }
        let bound = bind_view_target(context, ViewDmlEvent::Delete, &self.view)?;
        let tables = match &delete.from {
            FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
        };
        let Some(table) = tables.first() else {
            return Err(DbError::Unsupported("DELETE requires a target".into()));
        };
        let qualifier = view_relation_qualifier(&table.relation, config)?;
        let scope = bound.view.scope(Some(qualifier));
        let mut binder = binder_of(context);
        binder.allow_scalar_subqueries = true;
        let predicate = delete
            .selection
            .as_ref()
            .map(|expr| {
                bind_dml_expr(&mut binder, expr, &scope, catalog, config, None)
                    .and_then(|bound_expr| bound.compose_expr(bound_expr))
            })
            .transpose()?;
        let (order_keys, limit) =
            bind_order_limit(&mut binder, &scope, &delete.order_by, delete.limit.as_ref())?;
        let order_keys = order_keys
            .into_iter()
            .map(|(expr, descending)| Ok((bound.compose_expr(expr)?, descending)))
            .collect::<Result<Vec<_>, DbError>>()?;
        let limit = limit.map(|expr| bound.compose_expr(expr)).transpose()?;
        binder.allow_scalar_subqueries = false;
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        settle(context, &binder);
        let exprs = WriteExprs {
            assignments: Vec::new(),
            predicate,
            order_keys,
            limit,
            returning: Vec::new(),
            returning_names: None,
            selection_predicates: bound.visible_predicates.clone(),
            row_checks: Vec::new(),
        };
        Ok(BoundWritePlan::Single(BoundSingleWrite {
            table: BoundTable {
                schema: bound.table.schema.clone(),
                name: bound.table.name.clone(),
                qualifier: bound.table.name.clone(),
            },
            captures,
            exprs,
            ignore: false,
        }))
    }
}

/// The binder of one lowering: reusable when the context asks for a template.
fn binder_of<'a>(context: &LowerContext<'a>) -> Binder<'a> {
    let mut binder = Binder::new(
        context.inputs.values,
        context.config,
        context.config.frontend(),
        context.inputs.layout,
    );
    binder.defer_binds = context.deferred;
    binder.capture_bind_slots = context.deferred;
    binder
}

/// Tell the context when the binder folded a value of this execution.
fn settle(context: &LowerContext<'_>, binder: &Binder<'_>) {
    if binder.template_uncacheable {
        context.depends_on_values();
    }
}

/// Bind a possibly routine/rowid-lowered DML expression.
fn bind_dml_expr(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
    catalog: &CatalogState,
    config: &dyn BindConfig,
    rowid: Option<(&trixdb_frontend_support::lower::RowAddress, Option<&str>)>,
) -> Result<BoundExpr, DbError> {
    let routine_lowered = crate::routine::lower_expr(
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
struct UpdateLowering(Arc<ParsedStatement>);

impl UpdateLowering {
    fn update(&self) -> Result<&Update, DbError> {
        match &self.0.statement {
            Ast::Update(update) => Ok(update),
            _ => Err(not_a_write()),
        }
    }
}

impl UpdatePlanSource for UpdateLowering {
    fn returning_requested(&self) -> bool {
        self.update().is_ok_and(|update| update.returning.is_some())
    }

    fn ignore(&self) -> bool {
        self.update().is_ok_and(|update| {
            update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore)
        })
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let update = self.update()?;
        let ignore = update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore);
        let (bound_table, table, scope) = single_write_table(&update.table, catalog, config)?;
        let rowid_alias = match &update.table.relation {
            TableFactor::Table { alias, .. } => alias
                .as_ref()
                .map(|a| config.frontend().normalize_ident(&a.name)),
            _ => None,
        };
        let rowid_address = trixdb_frontend_support::lower::table_row_address(catalog, &table);
        let mut binder = binder_of(context);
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
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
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
        settle(context, &binder);
        let exprs = WriteExprs {
            assignments,
            predicate,
            order_keys,
            limit,
            returning,
            returning_names,
            selection_predicates: Vec::new(),
            row_checks: Vec::new(),
        };
        Ok(BoundWritePlan::Single(BoundSingleWrite {
            table: bound_table,
            captures,
            exprs,
            ignore,
        }))
    }
}

/// Lowering source for one parsed DELETE.
struct DeleteLowering(Arc<ParsedStatement>);

impl DeleteLowering {
    fn delete(&self) -> Result<&Delete, DbError> {
        match &self.0.statement {
            Ast::Delete(delete) => Ok(delete),
            _ => Err(not_a_write()),
        }
    }
}

impl DeletePlanSource for DeleteLowering {
    fn returning_requested(&self) -> bool {
        self.delete().is_ok_and(|delete| delete.returning.is_some())
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let delete = self.delete()?;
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
        let mut binder = binder_of(context);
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
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        settle(context, &binder);
        let exprs = WriteExprs {
            assignments: Vec::new(),
            predicate,
            order_keys,
            limit,
            returning,
            returning_names,
            selection_predicates: Vec::new(),
            row_checks: Vec::new(),
        };
        Ok(BoundWritePlan::Single(BoundSingleWrite {
            table: bound_table,
            captures,
            exprs,
            ignore: false,
        }))
    }
}

/// One table factor of a multi-table write, with the source-row positions of
/// its physical columns.
struct JoinSourceTable {
    qualifier: String,
    bound: BoundTable,
    table: Option<Arc<TableDef>>,
    columns: Vec<usize>,
}

struct JoinSourceLayout {
    scope: Scope,
    tables: Vec<JoinSourceTable>,
}

fn add_join_factor(
    factor: &TableFactor,
    catalog: &CatalogState,
    config: &dyn BindConfig,
    tables: &mut Vec<JoinSourceTable>,
) -> Result<Scope, DbError> {
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return Err(DbError::Unsupported(
            "joined UPDATE/DELETE FROM requires base tables".into(),
        ));
    };
    if args.is_some() || !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty()
    {
        return Err(DbError::Unsupported(
            "table functions, hints, and partition selection are not supported".into(),
        ));
    }
    let parts = config.object_name_parts(name)?;
    let (schema, table_name) = config.resolve_schema_name(&parts);
    let qualifier = alias
        .as_ref()
        .map(|alias| config.frontend().normalize_ident(&alias.name))
        .unwrap_or_else(|| table_name.clone());
    let (object_schema, object_name) = catalog.resolve_object_name(&schema, &table_name);
    if let Some(table) = catalog.table(&object_schema, &object_name) {
        let scope = table.scope(Some(qualifier.clone()));
        tables.push(JoinSourceTable {
            qualifier: qualifier.clone(),
            bound: BoundTable {
                schema: object_schema,
                name: object_name,
                qualifier,
            },
            table: Some(Arc::clone(&table)),
            columns: Vec::new(),
        });
        Ok(scope)
    } else if let Some(view) = catalog.view(&object_schema, &object_name) {
        let scope = view.scope(Some(qualifier.clone()));
        tables.push(JoinSourceTable {
            qualifier: qualifier.clone(),
            bound: BoundTable {
                schema: object_schema,
                name: object_name,
                qualifier,
            },
            table: None,
            columns: Vec::new(),
        });
        Ok(scope)
    } else {
        Err(DbError::TableNotFound(format!("{schema}.{table_name}")))
    }
}

/// The scope of one joined relation, matching the SELECT binder's layout.
fn merge_join_source_scope(
    left: &Scope,
    right: &Scope,
    join_type: JoinType,
    constraint: &JoinConstraint,
    config: &dyn BindConfig,
) -> Result<Scope, DbError> {
    let left_width = left.columns.len();
    let (left_rows, right_rows) = match join_type {
        JoinType::Left => (left.clone(), right.clone().null_extended()),
        JoinType::Right => (left.clone().null_extended(), right.clone()),
        JoinType::Full => (left.clone().null_extended(), right.clone().null_extended()),
        _ => (left.clone(), right.clone()),
    };
    let mut merged = left_rows.merge(&right_rows);
    let using_columns: Vec<String> = match constraint {
        JoinConstraint::Using(columns) => columns
            .iter()
            .filter_map(|object| {
                config
                    .object_name_parts(object)
                    .ok()
                    .and_then(|mut parts| parts.pop())
            })
            .collect(),
        JoinConstraint::Natural => left
            .columns
            .iter()
            .filter(|column| !column.hidden)
            .filter(|column| {
                right
                    .columns
                    .iter()
                    .any(|right| !right.hidden && right.name == column.name)
            })
            .map(|column| column.name.clone())
            .collect(),
        _ => Vec::new(),
    };
    let mut coalesce_pairs = Vec::new();
    for name in &using_columns {
        let right_index = right
            .columns
            .iter()
            .position(|column| column.name == *name);
        let left_index = left
            .columns
            .iter()
            .position(|column| column.name == *name);
        if let (Some(left_index), Some(right_index)) = (left_index, right_index) {
            coalesce_pairs.push((left_index, left_width + right_index));
        }
    }
    if !coalesce_pairs.is_empty() {
        let insert_before: std::collections::BTreeMap<usize, (usize, usize)> =
            coalesce_pairs.iter().map(|(l, r)| (*l, (*l, *r))).collect();
        let mut columns = Vec::with_capacity(merged.columns.len() + coalesce_pairs.len());
        for index in 0..merged.columns.len() {
            if let Some((left_index, right_index)) = insert_before.get(&index) {
                let mut common = merged.columns[*left_index].clone();
                common.nullable &= merged.columns[*right_index].nullable;
                common.qualifier = None;
                common.hidden = false;
                if config.semantics().natural_join_key_unqualified
                    && matches!(constraint, JoinConstraint::Natural)
                {
                    common.join_key = Some(true);
                }
                columns.push(common);
            }
            let mut physical = merged.columns[index].clone();
            if insert_before.contains_key(&index)
                || coalesce_pairs.iter().any(|(_, r)| *r == index)
            {
                physical.hidden = true;
            }
            columns.push(physical);
        }
        merged.columns = columns;
    }
    Ok(merged)
}

fn join_source_layout(
    from: &[TableWithJoins],
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Result<JoinSourceLayout, DbError> {
    let mut tables = Vec::new();
    let mut combined: Option<Scope> = None;
    for item in from {
        let mut local = add_join_factor(&item.relation, catalog, config, &mut tables)?;
        for join in &item.joins {
            let right = add_join_factor(&join.relation, catalog, config, &mut tables)?;
            let (join_type, constraint): (JoinType, &JoinConstraint) = match &join.join_operator {
                JoinOperator::Join(constraint) | JoinOperator::Inner(constraint) => {
                    (JoinType::Inner, constraint)
                }
                JoinOperator::Left(constraint) | JoinOperator::LeftOuter(constraint) => {
                    (JoinType::Left, constraint)
                }
                JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint) => {
                    (JoinType::Right, constraint)
                }
                JoinOperator::FullOuter(constraint) => (JoinType::Full, constraint),
                JoinOperator::CrossJoin(constraint) => (JoinType::Cross, constraint),
                other => {
                    return Err(DbError::Unsupported(format!(
                        "join operator `{other:?}` is not supported"
                    )));
                }
            };
            local = merge_join_source_scope(&local, &right, join_type, constraint, config)?;
        }
        combined = Some(match combined {
            None => local,
            Some(existing) => existing.merge(&local),
        });
    }
    let scope = combined.ok_or_else(|| DbError::Syntax("joined write requires a table".into()))?;
    for (index, factor) in tables.iter().enumerate() {
        if tables[..index]
            .iter()
            .any(|earlier| earlier.qualifier == factor.qualifier)
        {
            return Err(DbError::Mysql {
                code: 1066,
                message: format!("Not unique table/alias: '{}'", factor.qualifier),
            });
        }
    }
    for factor in &mut tables {
        let Some(table) = &factor.table else {
            continue;
        };
        let mut columns = Vec::with_capacity(table.columns.len());
        for column in &table.columns {
            let position = scope
                .columns
                .iter()
                .position(|source| {
                    source.qualifier.as_deref() == Some(factor.qualifier.as_str())
                        && source.name == column.name
                })
                .ok_or_else(|| {
                    DbError::Internal(format!(
                        "column {} of {} is missing from the joined source scope",
                        column.name, table.name
                    ))
                })?;
            columns.push(position);
        }
        factor.columns = columns;
    }
    Ok(JoinSourceLayout { scope, tables })
}

fn resolve_join_update_target(
    layout: &JoinSourceLayout,
    qualifier: Option<&str>,
    column: &str,
) -> Result<(usize, usize, Arc<TableDef>), DbError> {
    let index = layout.scope.resolve(qualifier, column)?;
    let scope_column = &layout.scope.columns[index];
    let target_qualifier = scope_column.qualifier.as_deref().ok_or_else(|| {
        DbError::Unsupported("UPDATE of a coalesced join column is not supported".into())
    })?;
    let factor_index = layout
        .tables
        .iter()
        .position(|factor| factor.qualifier == target_qualifier)
        .ok_or_else(|| DbError::ColumnNotFound(column.to_string()))?;
    let table = layout.tables[factor_index]
        .table
        .as_ref()
        .ok_or_else(|| DbError::Unsupported("joined UPDATE of a view is not supported".into()))?
        .clone();
    let column_idx = table
        .columns
        .iter()
        .position(|candidate| !candidate.hidden && candidate.name == scope_column.name)
        .ok_or_else(|| DbError::ColumnNotFound(column.to_string()))?;
    Ok((factor_index, column_idx, table))
}

fn delete_target_name(
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<String, DbError> {
    let mut parts = &name.0[..];
    if parts
        .last()
        .and_then(|part| part.as_ident())
        .is_some_and(|ident| ident.value == "*")
    {
        parts = &parts[..parts.len() - 1];
    }
    let Some(ident) = parts.last().and_then(|part| part.as_ident()) else {
        return Err(DbError::Unsupported(
            "DELETE target must name a table or alias".into(),
        ));
    };
    Ok(config.frontend().normalize_ident(ident))
}

fn delete_using_target_names(
    delete: &Delete,
    config: &dyn BindConfig,
) -> Result<Vec<String>, DbError> {
    let from = match &delete.from {
        FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
    };
    let mut names = Vec::with_capacity(from.len());
    for item in from {
        if !item.joins.is_empty() {
            return Err(DbError::Syntax(
                "DELETE ... USING target list names tables".into(),
            ));
        }
        let TableFactor::Table { name, alias, .. } = &item.relation else {
            return Err(DbError::Unsupported(
                "DELETE target must name a table or alias".into(),
            ));
        };
        if let Some(alias) = alias {
            names.push(config.frontend().normalize_ident(&alias.name));
        } else {
            names.push(delete_target_name(name, config)?);
        }
    }
    if names.is_empty() {
        return Err(DbError::Syntax("DELETE ... USING requires a target".into()));
    }
    Ok(names)
}

struct MultiUpdateLowering(Arc<ParsedStatement>);

impl MultiUpdateLowering {
    fn update(&self) -> Result<&Update, DbError> {
        match &self.0.statement {
            Ast::Update(update) => Ok(update),
            _ => Err(not_a_write()),
        }
    }
}

impl UpdatePlanSource for MultiUpdateLowering {
    fn returning_requested(&self) -> bool {
        self.update().is_ok_and(|update| update.returning.is_some())
    }

    fn ignore(&self) -> bool {
        self.update().is_ok_and(|update| {
            update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore)
        })
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let update = self.update()?;
        if update.returning.is_some() {
            return Err(DbError::Unsupported(
                "RETURNING is not supported for a multi-table UPDATE".into(),
            ));
        }
        let layout = join_source_layout(std::slice::from_ref(&update.table), catalog, config)?;
        let ignore = update.or == Some(sqlparser::ast::SqliteOnConflict::Ignore);
        let mut binder = binder_of(context);
        binder.allow_sequence_refs = true;
        binder.allow_scalar_subqueries = true;
        let mut grouped: Vec<Vec<(usize, BoundExpr)>> =
            (0..layout.tables.len()).map(|_| Vec::new()).collect();
        for assignment in &update.assignments {
            let AssignmentTarget::ColumnName(object) = &assignment.target else {
                return Err(DbError::Unsupported(
                    "tuple UPDATE assignments are not supported".into(),
                ));
            };
            let parts = config.object_name_parts(object)?;
            let Some(column) = parts.last() else {
                return Err(DbError::Syntax("empty UPDATE column name".into()));
            };
            let qualifier = (parts.len() >= 2).then(|| parts[parts.len() - 2].clone());
            let (factor_index, column_idx, table) =
                resolve_join_update_target(&layout, qualifier.as_deref(), column)?;
            check_assignable(catalog, &table, column_idx)?;
            let expr = bind_dml_expr(
                &mut binder,
                &assignment.value,
                &layout.scope,
                catalog,
                config,
                None,
            )?;
            grouped[factor_index].push((column_idx, expr));
        }
        binder.allow_sequence_refs = false;
        binder.allow_scalar_subqueries = false;
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        settle(context, &binder);
        let mut targets = Vec::new();
        for (factor, assignments) in layout.tables.into_iter().zip(grouped) {
            if assignments.is_empty() {
                continue;
            }
            let table = factor.table.ok_or_else(|| {
                DbError::Unsupported("joined UPDATE of a view is not supported".into())
            })?;
            debug_assert_eq!(factor.columns.len(), table.columns.len());
            let assignments = assignments
                .into_iter()
                .map(|(column, expr)| {
                    Ok::<(usize, BoundExpr), DbError>((
                        column,
                        resolve_dml_sequence_refs(vec![expr], catalog)?
                            .into_iter()
                            .next()
                            .expect("one in one out"),
                    ))
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            targets.push(BoundJoinTarget {
                table: factor.bound,
                columns: factor.columns,
                assignments,
            });
        }
        let source = join_source_query(vec![update.table.clone()], update.selection.clone());
        Ok(BoundWritePlan::Join(BoundJoinWrite {
            source,
            targets,
            captures,
            ignore,
        }))
    }
}

struct MultiDeleteLowering(Arc<ParsedStatement>);

impl MultiDeleteLowering {
    fn delete(&self) -> Result<&Delete, DbError> {
        match &self.0.statement {
            Ast::Delete(delete) => Ok(delete),
            _ => Err(not_a_write()),
        }
    }
}

impl DeletePlanSource for MultiDeleteLowering {
    fn returning_requested(&self) -> bool {
        self.delete().is_ok_and(|delete| delete.returning.is_some())
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let delete = self.delete()?;
        if delete.returning.is_some() {
            return Err(DbError::Unsupported(
                "RETURNING is not supported for a multi-table DELETE".into(),
            ));
        }
        let from = match &delete.from {
            FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
        };
        let (references, names): (Vec<TableWithJoins>, Vec<String>) = match &delete.using {
            Some(using) => (using.clone(), delete_using_target_names(delete, config)?),
            None => {
                let names = delete
                    .tables
                    .iter()
                    .map(|name| delete_target_name(name, config))
                    .collect::<Result<Vec<_>, _>>()?;
                (from.clone(), names)
            }
        };
        if names.is_empty() {
            return Err(DbError::Syntax(
                "multi-table DELETE requires a target table".into(),
            ));
        }
        let layout = join_source_layout(&references, catalog, config)?;
        let mut targets = Vec::with_capacity(names.len());
        let mut seen = std::collections::HashSet::new();
        for name in names {
            let (index, factor) = layout
                .tables
                .iter()
                .enumerate()
                .find(|(_, factor)| factor.qualifier == name)
                .ok_or_else(|| DbError::TableNotFound(name.clone()))?;
            let table = factor.table.as_ref().ok_or_else(|| {
                DbError::Unsupported("joined DELETE of a view is not supported".into())
            })?;
            if !seen.insert(index) {
                return Err(DbError::Mysql {
                    code: 1066,
                    message: format!("Not unique table/alias: '{name}'"),
                });
            }
            debug_assert_eq!(factor.columns.len(), table.columns.len());
            targets.push(BoundJoinTarget {
                table: factor.bound.clone(),
                columns: factor.columns.clone(),
                assignments: Vec::new(),
            });
        }
        let source = join_source_query(references, delete.selection.clone());
        Ok(BoundWritePlan::Join(BoundJoinWrite {
            source,
            targets,
            captures: None,
            ignore: false,
        }))
    }
}

fn insert_target_columns(
    table: &TableDef,
    insert: &Insert,
    config: &dyn BindConfig,
) -> Result<Vec<usize>, DbError> {
    if insert.columns.is_empty() {
        // `VALUES ()` supplies nothing: every column takes its default.
        if let Some(source) = &insert.source
            && let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref()
            && values.rows.iter().all(|row| row.content.is_empty())
        {
            return Ok(Vec::new());
        }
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

fn check_insert_form(insert: &Insert) -> Result<(), DbError> {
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
        return Err(DbError::Unsupported("unsupported INSERT form".into()));
    }
    Ok(())
}

/// Lowering source for one parsed INSERT.
struct InsertLowering(Arc<ParsedStatement>);

impl InsertLowering {
    fn insert(&self) -> Result<&Insert, DbError> {
        match &self.0.statement {
            Ast::Insert(insert) => Ok(insert),
            _ => Err(not_a_write()),
        }
    }
}

impl InsertPlanSource for InsertLowering {
    fn returning_requested(&self) -> bool {
        self.insert().is_ok_and(|insert| insert.returning.is_some())
    }

    fn ignore(&self) -> bool {
        self.insert().is_ok_and(|insert| insert.ignore)
    }

    fn lower_target(&self, context: &LowerContext<'_>) -> Result<BoundInsertTarget, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let insert = self.insert()?;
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
        context: &LowerContext<'_>,
        width: usize,
    ) -> Result<BoundInsertInputs, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let insert = self.insert()?;
        let Some(source) = &insert.source else {
            return Ok(BoundInsertInputs::Missing);
        };
        match source.body.as_ref() {
            SetExpr::Values(values)
                if source.order_by.is_none()
                    && source.limit_clause.is_none()
                    && source.fetch.is_none() =>
            {
                let mut binder = binder_of(context);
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
                settle(context, &binder);
                let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
                Ok(BoundInsertInputs::Values { rows, captures })
            }
            _ => Ok(BoundInsertInputs::Query(Box::new(source_query(
                (**source).clone(),
                config,
            )))),
        }
    }

    fn lower_upsert(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundUpsert>, DbError> {
        let syntax = trixdb_dialect_mysql::upsert::upsert_syntax(
            self.insert()?,
            context.config.semantics().upsert_syntax,
        )?;
        let Some(syntax) = syntax else {
            return Ok(None);
        };
        let (row_alias, assignments) = match syntax {
            trixdb_dialect_mysql::upsert::UpsertSyntax::Ignore => {
                return Ok(Some(BoundUpsert::Ignore));
            }
            trixdb_dialect_mysql::upsert::UpsertSyntax::Replace => {
                return Ok(Some(BoundUpsert::Replace));
            }
            trixdb_dialect_mysql::upsert::UpsertSyntax::Update {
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
        let mut binder = binder_of(context);
        let mut bound = Vec::with_capacity(assignments.len());
        for assignment in assignments {
            let column = table
                .column_index(&assignment.column)
                .filter(|index| !table.columns[*index].hidden)
                .ok_or_else(|| DbError::ColumnNotFound(assignment.column.clone()))?;
            let value =
                trixdb_dialect_mysql::upsert::rejected_row_values(assignment.value, NEW_ROW);
            bound.push((column, binder.bind(&value, &scope)?));
        }
        settle(context, &binder);
        Ok(Some(BoundUpsert::Update(bound)))
    }

    fn lower_returning(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundReturning>, DbError> {
        let Some(items) = self.insert()?.returning.as_deref() else {
            return Ok(None);
        };
        let scope = table.scope(None);
        let mut binder = binder_of(context);
        let exprs = bind_returning_exprs(&mut binder, &scope, Some(items))?;
        settle(context, &binder);
        let names = returning_names(items, &exprs);
        Ok(Some(BoundReturning { exprs, names }))
    }
}

fn returning_items(merge: &Merge) -> Result<Option<&[SelectItem]>, DbError> {
    match &merge.output {
        None => Ok(None),
        Some(OutputClause::Returning { select_items, .. }) => Ok(Some(select_items)),
        Some(_) => Err(DbError::Unsupported(
            "MERGE OUTPUT clause is not supported".into(),
        )),
    }
}

/// Lowering source for one parsed MERGE.
struct MergeLowering(Arc<ParsedStatement>);

impl MergeLowering {
    fn merge(&self) -> Result<&Merge, DbError> {
        match &self.0.statement {
            Ast::Merge(merge) => Ok(merge),
            _ => Err(not_a_write()),
        }
    }
}

impl MergePlanSource for MergeLowering {
    fn returning_requested(&self) -> bool {
        self.merge().is_ok_and(|merge| merge.output.is_some())
    }

    fn lower_target(&self, context: &LowerContext<'_>) -> Result<BoundTable, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let TableFactor::Table { name, alias, .. } = &self.merge()?.table else {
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
        context: &LowerContext<'_>,
        table: &TableDef,
        qualifier: &str,
    ) -> Result<Option<BoundReturning>, DbError> {
        let Some(items) = returning_items(self.merge()?)? else {
            return Ok(None);
        };
        let scope = table.scope(Some(qualifier.to_string()));
        let mut binder = binder_of(context);
        let exprs = bind_returning_exprs(&mut binder, &scope, Some(items))?;
        settle(context, &binder);
        let names = returning_names(items, &exprs);
        Ok(Some(BoundReturning { exprs, names }))
    }

    fn lower_source(&self, context: &LowerContext<'_>) -> Result<BoundMergeSource, DbError> {
        let config = context.config;
        let merge = self.merge()?;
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
            relation: merge.source.clone(),
            joins: Vec::new(),
        }];
        let src_qualifier = match &merge.source {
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
            query: source_query(dummy_query, config),
            qualifier: src_qualifier,
        })
    }

    fn lower_body(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
        qualifier: &str,
        source_scope: &Scope,
    ) -> Result<BoundMergeBody, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let merge = self.merge()?;
        let target_scope = table.scope(Some(qualifier.to_string()));
        let combined_scope = target_scope.merge(source_scope);
        let target_width = target_scope.columns.len();
        let mut binder = binder_of(context);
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
        settle(context, &binder);
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        Ok(BoundMergeBody {
            on_cond,
            clauses,
            captures,
        })
    }
}

enum InsertAllShape {
    Unconditional(Vec<MultiTableIntoAst>),
    Conditional {
        is_first: bool,
        whens: Vec<MultiTableWhenAst>,
        elses: Vec<MultiTableIntoAst>,
    },
}

/// Lowering source for one parsed Oracle multitable INSERT.
pub(crate) struct InsertAllLowering {
    shape: InsertAllShape,
    source: SourceQuery,
}

impl InsertAllLowering {
    pub(crate) fn new(insert: MultiTableInsertAst, config: &dyn BindConfig) -> Self {
        let (shape, source) = match insert {
            MultiTableInsertAst::Unconditional {
                into_clauses,
                source,
            } => (InsertAllShape::Unconditional(into_clauses), source),
            MultiTableInsertAst::Conditional {
                is_first,
                when_clauses,
                else_clauses,
                source,
            } => (
                InsertAllShape::Conditional {
                    is_first,
                    whens: when_clauses,
                    elses: else_clauses,
                },
                source,
            ),
        };
        Self {
            shape,
            source: source_query(*source, config),
        }
    }
}

fn lower_multi_into(
    into: &MultiTableIntoAst,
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
    fn source_query(&self) -> &SourceQuery {
        &self.source
    }

    fn lower_plan(
        &self,
        context: &LowerContext<'_>,
        source_scope: &Scope,
    ) -> Result<BoundInsertAllLowered, DbError> {
        let (catalog, config) = (context.catalog, context.config);
        let mut binder = binder_of(context);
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
        settle(context, &binder);
        let captures = subquery_plan(std::mem::take(&mut binder.scalar_subqueries));
        Ok(BoundInsertAllLowered { plan, captures })
    }
}
