//! Writes to a view that `INSTEAD OF` triggers carry out: the frontend reads
//! the rows the statement names, the engine runs the triggers on them.

use std::sync::Arc;

use sqlparser::ast::{
    AssignmentTarget, FromTable, Insert, ObjectName, Query, Select, SelectItem, SetExpr,
    Statement as Ast, TableFactor, TableObject, TableWithJoins, Update,
};
use trixdb_catalog::ViewDef;
use trixdb_compiler_port::dml::{ViewRow, ViewRowSource, ViewWrite, insert_arity_error};
use trixdb_compiler_port::{CompileInput, QueryContext, TriggerEvent};
use trixdb_core::{DbError, Row, Value};
use trixdb_frontend_support::expr_bind::Binder;
use trixdb_ir::Scope;
use trixdb_rowstore::values::coerce_column;

use crate::dialect::{BindConfig, BindConfigExt as _};
use crate::frontend_compiler::ReadContext;
use crate::names;
use crate::parser::ParsedStatement;
use crate::subquery_runner::SqlSourceQuery;

/// The trigger-run write `parsed` is; `None` when its target is not a view
/// with an `INSTEAD OF` trigger for the event.
pub(crate) fn lower(
    parsed: &Arc<ParsedStatement>,
    input: &CompileInput<'_>,
) -> Result<Option<ViewWrite>, DbError> {
    let (target, event, returning) = match &parsed.statement {
        Ast::Insert(insert) => {
            let TableObject::TableName(name) = &insert.table else {
                return Ok(None);
            };
            (name, TriggerEvent::Insert, insert.returning.is_some())
        }
        Ast::Update(update) => match table_name(&update.table) {
            Some(name) => (name, TriggerEvent::Update, update.returning.is_some()),
            None => return Ok(None),
        },
        Ast::Delete(delete) => {
            let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                &delete.from;
            match tables.as_slice() {
                [table] => match table_name(table) {
                    Some(name) => (name, TriggerEvent::Delete, delete.returning.is_some()),
                    None => return Ok(None),
                },
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let (schema, name) = names::resolved(target, input.config, input.catalog)?;
    let Some(view) = input.catalog.view(&schema, &name) else {
        return Ok(None);
    };
    let triggers = &crate::trigger_compiler::SqlTriggerCompiler;
    let replaced = trixdb_engine::trigger::triggers_on(input.catalog, triggers, &schema, &name)
        .iter()
        .filter_map(|unit| trixdb_engine::trigger::header(unit, triggers).ok())
        .any(|header| header.replaces(event));
    if !replaced {
        return Ok(None);
    }
    if returning {
        return Err(DbError::Unsupported(format!(
            "RETURNING from an {} of a view",
            event.as_str()
        )));
    }
    let source: Arc<dyn ViewRowSource> = match &parsed.statement {
        Ast::Insert(insert) => Arc::new(Inserted::new(parsed, insert, view, input.config)?),
        Ast::Update(update) => Arc::new(Matched::update(update, view, input.config)?),
        Ast::Delete(delete) => {
            let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                &delete.from;
            Arc::new(Matched {
                query: SqlSourceQuery::new(
                    matched_rows(
                        &tables[0],
                        delete.selection.as_ref(),
                        Vec::new(),
                        input.config,
                    )?,
                    input.config,
                ),
                view,
                assigned: None,
            })
        }
        _ => return Ok(None),
    };
    Ok(Some(ViewWrite {
        schema,
        name,
        event,
        source,
    }))
}

fn table_name(table: &TableWithJoins) -> Option<&ObjectName> {
    match &table.relation {
        TableFactor::Table { name, .. } if table.joins.is_empty() => Some(name),
        _ => None,
    }
}

/// `SELECT *, assigned... FROM target WHERE selection` as a syntax tree, so the
/// rows a statement names are found the way any query finds them.
fn matched_rows(
    target: &TableWithJoins,
    selection: Option<&sqlparser::ast::Expr>,
    assigned: Vec<SelectItem>,
    config: &dyn BindConfig,
) -> Result<Query, DbError> {
    let mut query = config.frontend().parse_select_query("SELECT * FROM DUAL")?;
    let Some(select) = select_of(&mut query) else {
        return Err(DbError::Internal("a view scan is not a SELECT".into()));
    };
    select.projection.extend(assigned);
    select.from = vec![target.clone()];
    select.selection = selection.cloned();
    Ok(query)
}

fn select_of(query: &mut Query) -> Option<&mut Select> {
    match query.body.as_mut() {
        SetExpr::Select(select) => Some(select),
        _ => None,
    }
}

/// The rows an `UPDATE` or `DELETE` matches.
struct Matched {
    query: SqlSourceQuery,
    view: Arc<ViewDef>,
    /// The view column each value after the view's own columns is assigned to;
    /// `None` for a `DELETE`.
    assigned: Option<Vec<usize>>,
}

impl Matched {
    fn update(
        update: &Update,
        view: Arc<ViewDef>,
        config: &dyn BindConfig,
    ) -> Result<Self, DbError> {
        let mut assigned = Vec::with_capacity(update.assignments.len());
        let mut values = Vec::with_capacity(update.assignments.len());
        for assignment in &update.assignments {
            let AssignmentTarget::ColumnName(target) = &assignment.target else {
                return Err(DbError::Unsupported(
                    "tuple UPDATE assignments are not supported".into(),
                ));
            };
            assigned.push(view_column(&view, target, config)?);
            values.push(SelectItem::UnnamedExpr(assignment.value.clone()));
        }
        Ok(Self {
            query: SqlSourceQuery::new(
                matched_rows(&update.table, update.selection.as_ref(), values, config)?,
                config,
            ),
            view,
            assigned: Some(assigned),
        })
    }
}

fn view_column(
    view: &ViewDef,
    name: &ObjectName,
    config: &dyn BindConfig,
) -> Result<usize, DbError> {
    let wanted = config.object_name_parts(name)?.pop().unwrap_or_default();
    view.columns
        .iter()
        .position(|column| column.name == wanted)
        .ok_or(DbError::ColumnNotFound(wanted))
}

impl ViewRowSource for Matched {
    fn rows(&self, ctx: &QueryContext<'_>) -> Result<Vec<ViewRow>, DbError> {
        let width = self.view.columns.len();
        let assigned = self.assigned.as_deref().unwrap_or_default();
        self.query
            .rows(&ReadContext::of_query(ctx))?
            .into_iter()
            .map(|row| {
                let mut old = row.values;
                if old.len() != width + assigned.len() {
                    return Err(DbError::Internal("view row width mismatch".into()));
                }
                let values = old.split_off(width);
                let new = if self.assigned.is_some() {
                    let mut new = old.clone();
                    for (column, value) in assigned.iter().zip(values) {
                        new[*column] = coerce_column(
                            value,
                            &self.view.columns[*column],
                            ctx.slots.and_then(|slots| slots.env.as_deref()),
                        )?;
                    }
                    Some(new)
                } else {
                    None
                };
                Ok(ViewRow {
                    old: Some(old),
                    new,
                })
            })
            .collect()
    }
}

/// The rows an `INSERT` supplies.
struct Inserted {
    view: Arc<ViewDef>,
    /// The view column each supplied value belongs to.
    targets: Vec<usize>,
    source: InsertRows,
}

enum InsertRows {
    /// A `VALUES` list, read from the statement.
    Values(Arc<ParsedStatement>),
    Query(Box<SqlSourceQuery>),
}

impl Inserted {
    fn new(
        parsed: &Arc<ParsedStatement>,
        insert: &Insert,
        view: Arc<ViewDef>,
        config: &dyn BindConfig,
    ) -> Result<Self, DbError> {
        let targets = if insert.columns.is_empty() {
            (0..view.columns.len()).collect()
        } else {
            insert
                .columns
                .iter()
                .map(|name| view_column(&view, name, config))
                .collect::<Result<_, _>>()?
        };
        let source = match &insert.source {
            None => {
                return Err(DbError::Unsupported(
                    "INSERT ... DEFAULT VALUES into a view".into(),
                ));
            }
            Some(source) if matches!(source.body.as_ref(), SetExpr::Values(_)) => {
                InsertRows::Values(Arc::clone(parsed))
            }
            Some(source) => {
                InsertRows::Query(Box::new(SqlSourceQuery::new((**source).clone(), config)))
            }
        };
        Ok(Self {
            view,
            targets,
            source,
        })
    }

    fn supplied(&self, ctx: &QueryContext<'_>) -> Result<Vec<Vec<Value>>, DbError> {
        let parsed = match &self.source {
            InsertRows::Query(query) => {
                let rows = query.rows(&ReadContext::of_query(ctx))?;
                return Ok(rows.into_iter().map(|row| row.values).collect());
            }
            InsertRows::Values(parsed) => parsed,
        };
        let Ast::Insert(insert) = &parsed.statement else {
            return Ok(Vec::new());
        };
        let Some(SetExpr::Values(values)) = insert.source.as_ref().map(|source| &*source.body)
        else {
            return Ok(Vec::new());
        };
        let mut binder = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout);
        let empty = Row::new(Vec::new());
        values
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|expr| binder.bind(expr, &Scope::default())?.eval(&empty))
                    .collect()
            })
            .collect()
    }
}

impl ViewRowSource for Inserted {
    fn rows(&self, ctx: &QueryContext<'_>) -> Result<Vec<ViewRow>, DbError> {
        self.supplied(ctx)?
            .into_iter()
            .map(|values| {
                if values.len() != self.targets.len() {
                    return Err(insert_arity_error(values.len(), self.targets.len()));
                }
                let mut new = vec![Value::Null; self.view.columns.len()];
                for (column, value) in self.targets.iter().zip(values) {
                    new[*column] = coerce_column(
                        value,
                        &self.view.columns[*column],
                        ctx.slots.and_then(|slots| slots.env.as_deref()),
                    )?;
                }
                Ok(ViewRow {
                    old: None,
                    new: Some(new),
                })
            })
            .collect()
    }
}
