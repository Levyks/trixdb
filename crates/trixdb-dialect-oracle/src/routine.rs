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

use crate::plsql::{StoredCode, UnitIdentity};
use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, ObjectNamePart, Query, SelectItem,
    SetExpr, Value as AstValue, VisitMut, VisitorMut, visit_expressions,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use trixdb_catalog::{CatalogState, ProgramUnitKind};
use trixdb_core::{DbError, Dialect};

/// Alias of the first projection item of a lowered routine call; it carries
/// the routine's qualified name as a string literal.
pub const MARKER: &str = "TRIXDB$ROUTINE";

fn function_name(expr: &Expr, _dialect: Dialect) -> Option<Vec<String>> {
    let Expr::Function(function) = expr else {
        return None;
    };
    if function.over.is_some()
        || function.filter.is_some()
        || !function.within_group.is_empty()
        || !matches!(
            function.args,
            FunctionArguments::List(_) | FunctionArguments::None
        )
    {
        return None;
    }
    let parts: Vec<String> = function
        .name
        .0
        .iter()
        .map(|part| match part {
            ObjectNamePart::Identifier(ident) => crate::naming::normalize_ident(ident),
            #[allow(unreachable_patterns)]
            _ => String::new(),
        })
        .collect();
    (1..=3).contains(&parts.len()).then_some(parts)
}

pub fn mentions_stored_function(
    query: &Query,
    catalog: &CatalogState,
    dialect: Dialect,
    schema: &str,
    package: Option<&str>,
) -> bool {
    visit_expressions(query, |expr| match function_name(expr, dialect) {
        Some(parts) if function_target(catalog, schema, package, &parts).is_some() => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

pub fn lower_query<'a>(
    query: &'a Query,
    catalog: &CatalogState,
    dialect: Dialect,
    schema: &str,
    package: Option<&str>,
) -> Result<Cow<'a, Query>, DbError> {
    if !mentions_stored_function(query, catalog, dialect, schema, package) {
        return Ok(Cow::Borrowed(query));
    }
    let mut owned = query.clone();
    let mut lowering = Lowering {
        catalog,
        dialect,
        schema,
        package,
    };
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    Ok(Cow::Owned(owned))
}

/// Lower stored-function calls in one DML expression to the same marker
/// scalar subqueries used by query expressions.
pub fn lower_expr<'a>(
    expr: &'a Expr,
    catalog: &CatalogState,
    dialect: Dialect,
    schema: &str,
    package: Option<&str>,
) -> Cow<'a, Expr> {
    let mentions = visit_expressions(expr, |node| match function_name(node, dialect) {
        Some(parts) if function_target(catalog, schema, package, &parts).is_some() => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break();
    if !mentions {
        return Cow::Borrowed(expr);
    }
    let mut owned = expr.clone();
    let mut lowering = Lowering {
        catalog,
        dialect,
        schema,
        package,
    };
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    Cow::Owned(owned)
}

struct Lowering<'a> {
    catalog: &'a CatalogState,
    dialect: Dialect,
    schema: &'a str,
    package: Option<&'a str>,
}

impl VisitorMut for Lowering<'_> {
    type Break = ();

    fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        let Some(parts) = function_name(expr, self.dialect) else {
            return ControlFlow::Continue(());
        };
        let Some(qualified) = function_target(self.catalog, self.schema, self.package, &parts)
        else {
            return ControlFlow::Continue(());
        };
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
        let qualified = qualified.replace('\'', "''");
        // A marker query has no FROM clause: the binder's empty-FROM path
        // yields one row for both dialects, independent of the caller's
        // implicit-DUAL setting.
        let marker = format!("SELECT '{qualified}' AS \"{MARKER}\"");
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
/// Alias of the placeholder column a call with no arguments is given so its
/// argument query still yields one row.
const NO_ARGS: &str = "TRIXDB$NOARGS";

/// Whether the argument query of a routine call is the no-argument placeholder.
pub fn has_no_args(args: &Query) -> bool {
    matches!(
        args.body.as_ref(),
        SetExpr::Select(select)
            if matches!(
                select.projection.as_slice(),
                [SelectItem::ExprWithAlias { alias, .. }] if alias.value == NO_ARGS
            )
    )
}

pub fn split_marker(query: &Query) -> Option<(String, Query)> {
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
                .try_with_sql(&format!("SELECT 1 AS \"{NO_ARGS}\""))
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

/// What the call name `name` refers to, resolved the way Oracle does: a
/// standalone unit, else a package member (`PACKAGE.MEMBER` in the current
/// schema, or `SCHEMA.PACKAGE.MEMBER`).
pub fn resolve_callable(
    catalog: &CatalogState,
    current_schema: &str,
    name: &str,
) -> Option<StoredCode> {
    let identity = |unit: &trixdb_catalog::ProgramUnitDef| UnitIdentity {
        owner: unit.schema.clone(),
        name: unit.name.clone(),
        creation: unit.creation.clone(),
        rights: unit.rights,
        owner_id: unit.owner_id,
    };
    let standalone = |schema: &str, object: &str| {
        [ProgramUnitKind::Procedure, ProgramUnitKind::Function]
            .into_iter()
            .find_map(|kind| catalog.program_unit(schema, kind, object))
            .map(|unit| StoredCode::Sub {
                source: unit.source.clone(),
                unit: identity(&unit),
                definition: unit,
            })
    };
    let package = |schema: &str, package: &str, qualifier: String| {
        catalog
            .program_unit(schema, ProgramUnitKind::PackageBody, package)
            .map(|body| {
                // AUTHID sits on the package specification.
                let spec = catalog.program_unit(schema, ProgramUnitKind::PackageSpec, package);
                let mut unit = identity(&body);
                if let Some(spec) = spec {
                    unit.rights = spec.rights;
                }
                StoredCode::Package {
                    qualifier,
                    source: body.source.clone(),
                    unit,
                    definition: body,
                }
            })
    };
    let parts: Vec<&str> = name.split('.').collect();
    match parts.as_slice() {
        [object] => standalone(current_schema, object),
        [first, second] => standalone(first, second)
            .or_else(|| package(current_schema, first, (*first).to_string())),
        [schema, pkg, _] => package(schema, pkg, format!("{schema}.{pkg}")),
        _ => None,
    }
}

/// The unit of the callable `name` when it is a function.
fn is_function(code: &StoredCode, name: &str) -> bool {
    crate::plsql::stored_return_type(code, name).is_ok()
}

/// `DBMS_METADATA.GET_DDL`, served from the dictionary views.
pub const GET_DDL: &str = "DBMS_METADATA.GET_DDL";

/// The qualified call name of a function the expression `schema.name` or
/// `package.member` denotes, if it is one.
fn function_target(
    catalog: &CatalogState,
    current_schema: &str,
    package: Option<&str>,
    parts: &[String],
) -> Option<String> {
    let name = parts.join(".");
    if name == GET_DDL {
        return Some(name);
    }
    if let [bare] = parts
        && let Some(package) = package
    {
        let member = format!("{package}.{bare}");
        if let Some(code) = resolve_callable(catalog, current_schema, &member)
            && is_function(&code, &member)
        {
            return Some(member);
        }
    }
    let code = resolve_callable(catalog, current_schema, &name)?;
    is_function(&code, &name).then_some(name)
}

/// The stored program units a statement (or any other syntax tree) calls as
/// functions, as `(owner, unit)`, resolved against `catalog` for a session in
/// `schema`. Used to check `EXECUTE` before the statement runs; the call itself
/// checks again when it executes.
pub fn called_units<V: sqlparser::ast::Visit>(
    tree: &V,
    catalog: &CatalogState,
    dialect: Dialect,
    schema: &str,
    package: Option<&str>,
) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let _ = visit_expressions(tree, |expr| {
        if let Some(parts) = function_name(expr, dialect)
            && let Some(name) = function_target(catalog, schema, package, &parts)
            && name != GET_DDL
            && let Some(code) = resolve_callable(catalog, schema, &name)
        {
            let unit = code.unit();
            let identity = (unit.owner.clone(), unit.name.clone());
            if !found.contains(&identity) {
                found.push(identity);
            }
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// The SQL type a stored function returns, from its `RETURN type` clause.
pub fn return_type(
    catalog: &CatalogState,
    schema: &str,
    qualified: &str,
) -> Result<trixdb_core::DataType, DbError> {
    if qualified == GET_DDL {
        return Ok(trixdb_core::DataType::Varchar { max_len: None });
    }
    let code = resolve_callable(catalog, schema, qualified)
        .ok_or_else(|| DbError::Internal(format!("stored function {qualified} disappeared")))?;
    let text = crate::plsql::stored_return_type(&code, qualified)?;
    // `table.column%TYPE` takes the column's type.
    if let Some(anchor) = text
        .strip_suffix("%TYPE")
        .or_else(|| text.strip_suffix("%type"))
    {
        let parts: Vec<String> = anchor
            .trim()
            .split('.')
            .map(|part| part.trim().trim_matches('"').to_uppercase())
            .collect();
        let (table_schema, table, column) = match parts.as_slice() {
            [table, column] => (code.unit().owner.clone(), table.clone(), column.clone()),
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
    crate::types::convert_data_type(&ast)
}
