//! Parameter types for statements outside the simple-select shape (G19.A).
//!
//! A slot is typed only where the statement names the column it meets: an
//! INSERT VALUES cell, an UPDATE assignment, or a comparison, BETWEEN or IN
//! against a column of the one table the statement reads or writes. Joins,
//! subqueries, views and expressions leave the slot open rather than guessed.

use std::sync::Arc;

use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, FromTable, ObjectName, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Value as SqlValue,
};

use trixdb_compiler_port::BindLayout;
use trixdb_core::DataType;

use crate::catalog::{CatalogState, TableDef};
use crate::parser::ParsedStatement;

struct Target<'a> {
    table: Arc<TableDef>,
    config: &'a dyn crate::dialect::BindConfig,
    layout: &'a trixdb_frontend_support::bind::BindLayout,
    parameters: &'a mut [Option<DataType>],
}

/// The type of each parameter: what the statement shows, else what the caller
/// declared.
pub(crate) fn types(
    parsed: &ParsedStatement,
    layout: &BindLayout,
    config: &dyn crate::dialect::BindConfig,
    catalog: &CatalogState,
) -> Vec<Option<DataType>> {
    let mut types = vec![None; layout.arity];
    infer(parsed, config, catalog, &mut types);
    for (slot, data_type) in types.iter_mut().enumerate() {
        if data_type.is_none() {
            *data_type = layout.declared_type(slot).cloned();
        }
    }
    types
}

/// Fill the types that are still open in `parameters`.
fn infer<'a>(
    parsed: &'a ParsedStatement,
    config: &'a dyn crate::dialect::BindConfig,
    catalog: &CatalogState,
    parameters: &'a mut [Option<DataType>],
) {
    if parsed.extension.is_some() || parameters.is_empty() {
        return;
    }
    let resolve = |name: &ObjectName| -> Option<Arc<TableDef>> {
        let parts = crate::parser::object_name_parts(name, config).ok()?;
        let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
        let (schema, object) = catalog.resolve_object_name(&schema, &object);
        catalog.table(&schema, &object)
    };
    let single = |from: &TableWithJoins| -> Option<Arc<TableDef>> {
        match &from.relation {
            TableFactor::Table {
                name, args: None, ..
            } if from.joins.is_empty() => resolve(name),
            _ => None,
        }
    };
    let (table, selection) = match &parsed.statement {
        Statement::Query(query) if query.with.is_none() => match query.body.as_ref() {
            SetExpr::Select(select) if select.from.len() == 1 => {
                (single(&select.from[0]), select.selection.as_ref())
            }
            _ => return,
        },
        Statement::Insert(insert) => {
            let TableObject::TableName(name) = &insert.table else {
                return;
            };
            (resolve(name), None)
        }
        Statement::Update(update) => (single(&update.table), update.selection.as_ref()),
        Statement::Delete(delete) => {
            let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
            let table = match from.as_slice() {
                [one] => single(one),
                _ => None,
            };
            (table, delete.selection.as_ref())
        }
        _ => return,
    };
    let Some(table) = table else {
        return;
    };
    let mut target = Target {
        table,
        config,
        layout: &parsed.bind_layout,
        parameters,
    };
    match &parsed.statement {
        Statement::Insert(insert) => {
            let columns: Vec<Option<usize>> = if insert.columns.is_empty() {
                target
                    .table
                    .columns
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| !column.hidden && !column.invisible)
                    .map(|(index, _)| Some(index))
                    .collect()
            } else {
                insert
                    .columns
                    .iter()
                    .map(|name| target.column_named(name))
                    .collect()
            };
            if let Some(source) = &insert.source
                && let SetExpr::Values(values) = source.body.as_ref()
            {
                for row in &values.rows {
                    for (cell, column) in row.content.iter().zip(&columns) {
                        if let Some(column) = column {
                            target.record(*column, cell);
                        }
                    }
                }
            }
        }
        Statement::Update(update) => {
            for assignment in &update.assignments {
                if let AssignmentTarget::ColumnName(name) = &assignment.target
                    && let Some(column) = target.column_named(name)
                {
                    target.record(column, &assignment.value);
                }
            }
        }
        _ => {}
    }
    if let Some(selection) = selection {
        target.predicate(selection);
    }
}

impl Target<'_> {
    fn column_named(&self, name: &ObjectName) -> Option<usize> {
        let parts = crate::parser::object_name_parts(name, self.config).ok()?;
        self.table.column_index(parts.last()?)
    }

    fn column_of(&self, expr: &Expr) -> Option<usize> {
        let ident = match expr {
            Expr::Identifier(ident) => ident,
            Expr::CompoundIdentifier(parts) => parts.last()?,
            Expr::Nested(inner) => return self.column_of(inner),
            _ => return None,
        };
        self.table.column_index(&crate::parser::normalize_ident(
            ident,
            self.config.dialect(),
        ))
    }

    /// Type the slot of `expr`, when it is a placeholder, from `column`.
    fn record(&mut self, column: usize, expr: &Expr) {
        if let Expr::Value(value) = expr
            && let SqlValue::Placeholder(text) = &value.value
            && let Some(id) = trixdb_frontend_support::bind::BindLayout::decode_internal(text)
            && let Some(occurrence) = self.layout.occurrence(id)
            && let Some(data_type) = self.parameters.get_mut(occurrence.slot as usize)
            && data_type.is_none()
        {
            *data_type = Some(self.table.columns[column].data_type.clone());
        }
    }

    fn predicate(&mut self, expr: &Expr) {
        match expr {
            Expr::Nested(inner) => self.predicate(inner),
            Expr::UnaryOp { expr, .. } => self.predicate(expr),
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And | BinaryOperator::Or,
                right,
            } => {
                self.predicate(left);
                self.predicate(right);
            }
            Expr::BinaryOp {
                left,
                op:
                    BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq,
                right,
            } => {
                if let Some(column) = self.column_of(left) {
                    self.record(column, right);
                } else if let Some(column) = self.column_of(right) {
                    self.record(column, left);
                }
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                if let Some(column) = self.column_of(expr) {
                    self.record(column, low);
                    self.record(column, high);
                }
            }
            Expr::InList { expr, list, .. } => {
                if let Some(column) = self.column_of(expr) {
                    for item in list {
                        self.record(column, item);
                    }
                }
            }
            _ => {}
        }
    }
}
