//! Stored functions called from SQL expressions.
//!
//! A call `f(a, b)` to a stored function is lowered, before binding, to a
//! scalar subquery `(SELECT 'F' AS "TRIXDB$ROUTINE", a, b FROM DUAL)`. The
//! scalar-subquery machinery then evaluates the arguments per outer row with
//! correlation resolved the usual way, and the evaluator runs the function's
//! PL/SQL body over the statement's own read view: a function called from a
//! query reads, and cannot write, exactly as Oracle requires.

use std::borrow::Cow;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, ObjectNamePart, Query, SelectItem,
    SetExpr, Value as AstValue, VisitMut, VisitorMut, visit_expressions,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use trixdb_core::{ColumnMeta, DbError, Row, Value};

use crate::catalog::{CatalogState, ProgramUnitKind};
use crate::executor::ScalarSubqueryRuntime;
use crate::planner::ReadContext;
use crate::plsql::{DbmsOutputBuffer, PlsqlHost};
use crate::Dialect;

/// Alias of the first projection item of a lowered routine call; it carries
/// the routine's qualified name as a string literal.
pub(crate) const MARKER: &str = "TRIXDB$ROUTINE";

fn function_name(expr: &Expr, config: &crate::SessionConfig) -> Option<(String, String)> {
    let Expr::Function(function) = expr else {
        return None;
    };
    if function.over.is_some()
        || function.filter.is_some()
        || !function.within_group.is_empty()
        || !matches!(function.args, FunctionArguments::List(_) | FunctionArguments::None)
    {
        return None;
    }
    let parts: Vec<String> = function
        .name
        .0
        .iter()
        .map(|part| match part {
            ObjectNamePart::Identifier(ident) => crate::ident::normalize_ident(ident, config.dialect),
            #[allow(unreachable_patterns)]
            _ => String::new(),
        })
        .collect();
    match parts.as_slice() {
        [name] => Some((config.schema.clone(), name.clone())),
        [schema, name] => Some((schema.clone(), name.clone())),
        _ => None,
    }
}

fn mentions_stored_function(
    query: &Query,
    catalog: &CatalogState,
    config: &crate::SessionConfig,
) -> bool {
    visit_expressions(query, |expr| match function_name(expr, config) {
        Some((schema, name))
            if catalog
                .program_unit(&schema, ProgramUnitKind::Function, &name)
                .is_some() =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

pub(crate) fn lower_query<'a>(
    query: &'a Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<Cow<'a, Query>, DbError> {
    if ctx.config.dialect != Dialect::Oracle
        || !ctx
            .catalog
            .program_units()
            .any(|unit| unit.kind == ProgramUnitKind::Function)
        || !mentions_stored_function(query, ctx.catalog, ctx.config)
    {
        return Ok(Cow::Borrowed(query));
    }
    let mut owned = query.clone();
    let mut lowering = Lowering { ctx };
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    Ok(Cow::Owned(owned))
}

struct Lowering<'a, 'c, 't> {
    ctx: &'a ReadContext<'c, 't>,
}

impl VisitorMut for Lowering<'_, '_, '_> {
    type Break = ();

    fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        let Some((schema, name)) = function_name(expr, self.ctx.config) else {
            return ControlFlow::Continue(());
        };
        if self
            .ctx
            .catalog
            .program_unit(&schema, ProgramUnitKind::Function, &name)
            .is_none()
        {
            return ControlFlow::Continue(());
        }
        let Expr::Function(function) = expr else {
            return ControlFlow::Continue(());
        };
        let mut args = Vec::new();
        if let FunctionArguments::List(list) = &function.args {
            for arg in &list.args {
                match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)) => args.push(arg.clone()),
                    // Named and wildcard arguments are not supported from SQL.
                    _ => return ControlFlow::Continue(()),
                }
            }
        }
        let qualified = format!("{schema}.{name}").replace('\'', "''");
        let marker = format!("SELECT '{qualified}' AS \"{MARKER}\" FROM DUAL");
        let Ok(mut query) = Parser::new(&GenericDialect)
            .try_with_sql(&marker)
            .and_then(|mut parser| parser.parse_query())
        else {
            return ControlFlow::Continue(());
        };
        if let SetExpr::Select(select) = query.body.as_mut() {
            select
                .projection
                .extend(args.into_iter().map(SelectItem::UnnamedExpr));
        }
        *expr = Expr::Subquery(query);
        ControlFlow::Continue(())
    }
}

/// The routine a lowered scalar subquery calls and the argument query that
/// remains once the marker is removed, or `None` for an ordinary subquery.
pub(crate) fn split_marker(query: &Query) -> Option<(String, Query)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let Some(SelectItem::ExprWithAlias {
        expr: Expr::Value(value),
        alias,
    }) = select.projection.first()
    else {
        return None;
    };
    if alias.value != MARKER {
        return None;
    }
    let AstValue::SingleQuotedString(name) = &value.value else {
        return None;
    };
    let mut args = query.clone();
    if let SetExpr::Select(select) = args.body.as_mut() {
        select.projection.remove(0);
        if select.projection.is_empty() {
            // A call with no arguments still needs one row from DUAL.
            let Ok(mut one) = Parser::new(&GenericDialect)
                .try_with_sql("SELECT 1 FROM DUAL")
                .and_then(|mut parser| parser.parse_query())
            else {
                return None;
            };
            if let SetExpr::Select(one_select) = one.body.as_mut() {
                select.projection = std::mem::take(&mut one_select.projection);
            }
        }
    }
    Some((name.clone(), args))
}

/// Split a qualified `SCHEMA.NAME` call name.
fn split_name(qualified: &str) -> (&str, &str) {
    qualified.split_once('.').unwrap_or(("", qualified))
}

/// The SQL type a stored function returns, from its `RETURN type` clause.
pub(crate) fn return_type(
    catalog: &CatalogState,
    config: &crate::SessionConfig,
    qualified: &str,
) -> Result<trixdb_core::DataType, DbError> {
    let (schema, name) = split_name(qualified);
    let unit = catalog
        .program_unit(schema, ProgramUnitKind::Function, name)
        .ok_or_else(|| DbError::Internal(format!("stored function {qualified} disappeared")))?;
    let text = crate::plsql::stored_return_type(&unit.source)?;
    // `table.column%TYPE` takes the column's type.
    if let Some(anchor) = text.strip_suffix("%TYPE").or_else(|| text.strip_suffix("%type")) {
        let parts: Vec<String> = anchor
            .trim()
            .split('.')
            .map(|part| part.trim().trim_matches('"').to_uppercase())
            .collect();
        let (table_schema, table, column) = match parts.as_slice() {
            [table, column] => (config.schema.clone(), table.clone(), column.clone()),
            [schema, table, column] => (schema.clone(), table.clone(), column.clone()),
            _ => {
                return Err(DbError::Syntax(format!("unsupported return type `{text}`")));
            }
        };
        return catalog
            .table(&table_schema, &table)
            .and_then(|table| {
                table
                    .columns
                    .iter()
                    .find(|c| c.name == column)
                    .map(|c| c.data_type.clone())
            })
            .ok_or_else(|| DbError::Syntax(format!("unknown column in return type `{text}`")));
    }
    let ast = Parser::new(&sqlparser::dialect::OracleDialect {})
        .try_with_sql(&text)
        .and_then(|mut parser| parser.parse_data_type())
        .map_err(|e| DbError::Syntax(format!("unsupported return type `{text}`: {e}")))?;
    crate::values::convert_data_type(&ast, Dialect::Oracle)
}

/// Run the stored function `qualified` with `args` against the read view the
/// running statement holds.
pub(crate) fn call_function(
    runtime: &ScalarSubqueryRuntime,
    txn: &trixdb_storage::Transaction,
    qualified: &str,
    args: Vec<Value>,
) -> Result<Value, DbError> {
    let mut host = ReadOnlyHost {
        runtime,
        txn,
        output: DbmsOutputBuffer::new(),
    };
    crate::plsql::call_function_with_host(&mut host, qualified, args)
}

/// A PL/SQL host that can query but not modify, so a function called from SQL
/// cannot change the data its own statement is reading.
struct ReadOnlyHost<'a> {
    runtime: &'a ScalarSubqueryRuntime,
    txn: &'a trixdb_storage::Transaction,
    output: DbmsOutputBuffer,
}

impl PlsqlHost for ReadOnlyHost<'_> {
    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        let parsed = crate::parser::parse_statement(sql, self.runtime.config.dialect)?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::Oracle {
                code: 14551,
                message: "cannot perform a DML operation inside a query".into(),
            });
        };
        let ctx = ReadContext {
            txn: self.txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &self.runtime.config,
            binds,
            layout: &parsed.bind_layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: None,
            outer_used_out: None,
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
        };
        crate::planner::collect_planned(query, &ctx)
    }

    fn execute_sql(&mut self, _sql: &str, _binds: &[Value]) -> Result<u64, DbError> {
        Err(DbError::Oracle {
            code: 14551,
            message: "cannot perform a DML operation inside a query".into(),
        })
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.runtime.cancel.check()
    }

    fn schema_name(&self) -> &str {
        &self.runtime.config.schema
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<String>, DbError> {
        let (schema, object) = match name.split_once('.') {
            Some((schema, object)) => (schema.to_uppercase(), object.to_uppercase()),
            None => (self.runtime.config.schema.clone(), name.to_uppercase()),
        };
        Ok([ProgramUnitKind::Procedure, ProgramUnitKind::Function]
            .into_iter()
            .find_map(|kind| self.runtime.catalog.program_unit(&schema, kind, &object))
            .map(|unit| unit.source.clone()))
    }
}
