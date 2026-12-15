//! Oracle `PIVOT` and `UNPIVOT`, lowered to derived tables: PIVOT to grouped
//! conditional aggregates, UNPIVOT to a `UNION ALL` of one branch per column.

use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Ident,
    NullInclusion, PivotValueSource, Query, SelectItem, SetExpr, SetOperator, SetQuantifier,
    Statement, TableFactor, TableWithJoins, Value, visit_expressions,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;

use super::{ReadContext, analyze_query_column_usage, bind::bind_query};
use crate::ident::normalize_ident;

/// A query whose clauses are then replaced node by node.
fn skeleton(sql: &str) -> Result<Query, DbError> {
    match Parser::parse_sql(&GenericDialect {}, sql) {
        Ok(mut statements) => match statements.pop() {
            Some(Statement::Query(query)) => Ok(*query),
            _ => Err(DbError::Internal("pivot skeleton is not a query".into())),
        },
        Err(error) => Err(DbError::Internal(format!("pivot skeleton: {error}"))),
    }
}

/// The exact name of a resolved column.
fn quoted(name: &str) -> Ident {
    Ident::with_quote('"', name)
}

fn source_columns(table: &TableFactor, ctx: &ReadContext<'_, '_>) -> Result<Vec<String>, DbError> {
    let mut query = skeleton("SELECT * FROM t")?;
    set_from(&mut query, table);
    let usage = analyze_query_column_usage(&query, ctx.config.dialect);
    let bound = bind_query(&query, ctx, &usage)?;
    Ok(bound.output_schema.into_iter().map(|c| c.name).collect())
}

fn set_from(query: &mut Query, table: &TableFactor) {
    if let SetExpr::Select(select) = query.body.as_mut() {
        select.from = vec![TableWithJoins {
            relation: table.clone(),
            joins: Vec::new(),
        }];
    }
}

/// `CASE WHEN column = value THEN argument END`.
fn only_when(column: &Expr, value: &Expr, argument: Expr) -> Result<Expr, DbError> {
    let mut query = skeleton("SELECT CASE WHEN a THEN b END")?;
    if let SetExpr::Select(select) = query.body.as_mut()
        && let Some(SelectItem::UnnamedExpr(expr)) = select.projection.first_mut()
    {
        if let Expr::Case { conditions, .. } = expr
            && let Some(when) = conditions.first_mut()
        {
            when.condition = Expr::BinaryOp {
                left: Box::new(column.clone()),
                op: BinaryOperator::Eq,
                right: Box::new(value.clone()),
            };
            when.result = argument;
        }
        return Ok(expr.clone());
    }
    Err(DbError::Internal("pivot CASE skeleton".into()))
}

/// The aggregate restricted to the rows of one pivot value.
fn restricted(aggregate: &Expr, column: &Expr, value: &Expr) -> Result<Expr, DbError> {
    let mut aggregate = aggregate.clone();
    if let Expr::Function(function) = &mut aggregate
        && let FunctionArguments::List(list) = &mut function.args
        && let Some(FunctionArg::Unnamed(argument)) = list.args.first_mut()
    {
        let inner = match argument {
            FunctionArgExpr::Expr(expr) => expr.clone(),
            _ => Expr::value(Value::Number("1".parse().expect("number"), false)),
        };
        *argument = FunctionArgExpr::Expr(only_when(column, value, inner)?);
        return Ok(aggregate);
    }
    Err(DbError::Oracle {
        code: 56902,
        message: "expect aggregate function inside pivot operation".into(),
    })
}

/// Lower a `PIVOT`/`UNPIVOT` factor; `None` for every other factor.
pub(super) fn lower(
    factor: &TableFactor,
    ctx: &ReadContext<'_, '_>,
) -> Result<Option<TableFactor>, DbError> {
    let dialect = ctx.config.dialect;
    let (query, alias) = match factor {
        TableFactor::Pivot {
            table,
            aggregate_functions,
            value_column,
            value_source,
            default_on_null,
            alias,
        } => {
            let PivotValueSource::List(values) = value_source else {
                return Err(DbError::Unsupported(
                    "PIVOT needs a list of values; ANY and subqueries are not supported".into(),
                ));
            };
            let ([column], None) = (value_column.as_slice(), default_on_null) else {
                return Err(DbError::Unsupported(
                    "PIVOT supports one FOR column and no DEFAULT ON NULL".into(),
                ));
            };
            // Every source column that the clause does not consume groups.
            let mut consumed = Vec::new();
            let mut note = |expr: &Expr| {
                let _ = visit_expressions(expr, |expr| {
                    match expr {
                        Expr::Identifier(ident) => consumed.push(normalize_ident(ident, dialect)),
                        Expr::CompoundIdentifier(parts) => {
                            consumed.extend(parts.last().map(|p| normalize_ident(p, dialect)));
                        }
                        _ => {}
                    }
                    ControlFlow::<()>::Continue(())
                });
            };
            note(column);
            for aggregate in aggregate_functions {
                note(&aggregate.expr);
            }
            let mut projection = Vec::new();
            let mut group = Vec::new();
            for name in source_columns(table, ctx)? {
                if !consumed.contains(&name) {
                    group.push(Expr::Identifier(quoted(&name)));
                    projection.push(SelectItem::UnnamedExpr(Expr::Identifier(quoted(&name))));
                }
            }
            for value in values {
                let label = match &value.alias {
                    Some(alias) => normalize_ident(alias, dialect),
                    None => value.expr.to_string(),
                };
                for aggregate in aggregate_functions {
                    let name = match &aggregate.alias {
                        Some(alias) => format!("{label}_{}", normalize_ident(alias, dialect)),
                        None => label.clone(),
                    };
                    projection.push(SelectItem::ExprWithAlias {
                        expr: restricted(&aggregate.expr, column, &value.expr)?,
                        alias: quoted(&name),
                    });
                }
            }
            let mut query = skeleton("SELECT a FROM t GROUP BY a")?;
            set_from(&mut query, table);
            if let SetExpr::Select(select) = query.body.as_mut() {
                select.projection = projection;
                select.group_by = GroupByExpr::Expressions(group, Vec::new());
            }
            (query, alias)
        }
        TableFactor::Unpivot {
            table,
            value,
            name,
            columns,
            null_inclusion,
            alias,
        } => {
            let listed: Vec<String> = columns
                .iter()
                .map(|column| match &column.expr {
                    Expr::Identifier(ident) => Ok(normalize_ident(ident, dialect)),
                    other => Err(DbError::Unsupported(format!(
                        "UNPIVOT list item `{other}` is not a column"
                    ))),
                })
                .collect::<Result<_, _>>()?;
            let Expr::Identifier(value) = value else {
                return Err(DbError::Unsupported(
                    "UNPIVOT supports one value column".into(),
                ));
            };
            let kept: Vec<String> = source_columns(table, ctx)?
                .into_iter()
                .filter(|column| !listed.contains(column))
                .collect();
            let include_nulls = matches!(null_inclusion, Some(NullInclusion::IncludeNulls));
            let mut union: Option<Box<SetExpr>> = None;
            let mut shape = None;
            for (column, source) in columns.iter().zip(&listed) {
                let label = column
                    .alias
                    .as_ref()
                    .map_or_else(|| source.clone(), |alias| alias.value.clone());
                let mut branch = skeleton("SELECT a FROM t WHERE a IS NOT NULL")?;
                set_from(&mut branch, table);
                if let SetExpr::Select(select) = branch.body.as_mut() {
                    select.projection = kept
                        .iter()
                        .map(|k| SelectItem::UnnamedExpr(Expr::Identifier(quoted(k))))
                        .collect();
                    select.projection.push(SelectItem::ExprWithAlias {
                        expr: Expr::value(Value::SingleQuotedString(label)),
                        alias: quoted(&normalize_ident(name, dialect)),
                    });
                    select.projection.push(SelectItem::ExprWithAlias {
                        expr: Expr::Identifier(quoted(source)),
                        alias: quoted(&normalize_ident(value, dialect)),
                    });
                    select.selection = (!include_nulls).then(|| {
                        Expr::IsNotNull(Box::new(Expr::Identifier(quoted(source))))
                    });
                }
                union = Some(match union {
                    None => branch.body.clone(),
                    Some(left) => Box::new(SetExpr::SetOperation {
                        op: SetOperator::Union,
                        set_quantifier: SetQuantifier::All,
                        left,
                        right: branch.body.clone(),
                    }),
                });
                shape.get_or_insert(branch);
            }
            let (Some(mut query), Some(body)) = (shape, union) else {
                return Err(DbError::Unsupported("UNPIVOT needs a column list".into()));
            };
            query.body = body;
            (query, alias)
        }
        _ => return Ok(None),
    };
    Ok(Some(TableFactor::Derived {
        lateral: false,
        subquery: Box::new(query),
        alias: alias.clone(),
        sample: None,
    }))
}
