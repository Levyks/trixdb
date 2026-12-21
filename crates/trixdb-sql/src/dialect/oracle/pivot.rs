//! Oracle `PIVOT` and `UNPIVOT`, lowered to derived tables: PIVOT to grouped
//! conditional aggregates, UNPIVOT to a `UNION ALL` of one branch per column.

use std::ops::ControlFlow;

use trixdb_syntax::ast::{
    BinaryOperator, CaseWhen, Expr, FunctionArg, FunctionArguments, GroupByExpr, Ident, Query,
    Select, SelectItem, SetExpr, SetOperator, TableFactor, TableWithJoins, Value,
};
use trixdb_syntax::visit;
use trixdb_core::DbError;

use crate::frontend::lower::RelationShapes;

use crate::dialect::oracle::naming::normalize_ident;

/// The exact name of a resolved column.
fn quoted(name: &str) -> Ident {
    Ident::with_quote('"', name)
}

/// The column itself as a select item.
fn plain(name: &str) -> SelectItem {
    SelectItem::UnnamedExpr {
        expr: Expr::Identifier(quoted(name)),
        text: name.into(),
    }
}

fn from(table: &TableFactor) -> Vec<TableWithJoins> {
    vec![TableWithJoins {
        relation: table.clone(),
        joins: Vec::new(),
    }]
}

fn source_columns(
    table: &TableFactor,
    shapes: &dyn RelationShapes,
) -> Result<Vec<String>, DbError> {
    shapes.output_columns(&Query::from(SetExpr::Select(Box::new(Select {
        projection: vec![SelectItem::Wildcard],
        from: from(table),
        ..Select::default()
    }))))
}

/// `CASE WHEN column = value THEN argument END`.
fn only_when(column: &Expr, value: &Expr, argument: Expr) -> Expr {
    Expr::Case {
        operand: None,
        conditions: vec![CaseWhen {
            condition: Expr::BinaryOp {
                left: Box::new(column.clone()),
                op: BinaryOperator::Eq,
                right: Box::new(value.clone()),
            },
            result: argument,
        }],
        else_result: None,
    }
}

/// The aggregate restricted to the rows of one pivot value.
fn restricted(aggregate: &Expr, column: &Expr, value: &Expr) -> Result<Expr, DbError> {
    let mut aggregate = aggregate.clone();
    if let Expr::Function(function) = &mut aggregate
        && let FunctionArguments::List(list) = &mut function.args
        && let Some(argument) = list.args.first_mut()
    {
        let inner = match argument {
            FunctionArg::Unnamed(expr) => expr.clone(),
            _ => Expr::Value(Value::Number("1".into())),
        };
        *argument = FunctionArg::Unnamed(only_when(column, value, inner));
        return Ok(aggregate);
    }
    Err(DbError::Rule(trixdb_core::Rule::PivotAggregate))
}

/// Lower a `PIVOT`/`UNPIVOT` factor; `None` for every other factor.
pub fn lower(
    factor: &TableFactor,
    shapes: &dyn RelationShapes,
) -> Result<Option<TableFactor>, DbError> {
    let (query, alias) = match factor {
        TableFactor::Pivot(pivot) => {
            let [column] = pivot.value_column.as_slice() else {
                return Err(DbError::Unsupported(
                    "PIVOT supports one FOR column".into(),
                ));
            };
            // Every source column that the clause does not consume groups.
            let mut consumed = Vec::new();
            let mut note = |expr: &Expr| {
                let _ = visit::visit_expressions(expr, |expr| {
                    match expr {
                        Expr::Identifier(ident) => consumed.push(normalize_ident(ident)),
                        Expr::CompoundIdentifier(parts) => {
                            consumed.extend(parts.last().map(normalize_ident));
                        }
                        _ => {}
                    }
                    ControlFlow::<()>::Continue(())
                });
            };
            note(column);
            for aggregate in &pivot.aggregate_functions {
                note(&aggregate.expr);
            }
            let mut projection = Vec::new();
            let mut group = Vec::new();
            for name in source_columns(&pivot.table, shapes)? {
                if !consumed.contains(&name) {
                    group.push(Expr::Identifier(quoted(&name)));
                    projection.push(plain(&name));
                }
            }
            for value in &pivot.values {
                let label = match &value.alias {
                    Some(alias) => normalize_ident(alias),
                    None => value.expr.to_string(),
                };
                for aggregate in &pivot.aggregate_functions {
                    let name = match &aggregate.alias {
                        Some(alias) => format!("{label}_{}", normalize_ident(alias)),
                        None => label.clone(),
                    };
                    projection.push(SelectItem::ExprWithAlias {
                        expr: restricted(&aggregate.expr, column, &value.expr)?,
                        alias: quoted(&name),
                    });
                }
            }
            let query = SetExpr::Select(Box::new(Select {
                projection,
                from: from(&pivot.table),
                group_by: GroupByExpr::Expressions(group, Vec::new()),
                ..Select::default()
            }));
            (query, &pivot.alias)
        }
        TableFactor::Unpivot(unpivot) => {
            let listed: Vec<String> = unpivot
                .columns
                .iter()
                .map(|column| match &column.expr {
                    Expr::Identifier(ident) => Ok(normalize_ident(ident)),
                    other => Err(DbError::Unsupported(format!(
                        "UNPIVOT list item `{other}` is not a column"
                    ))),
                })
                .collect::<Result<_, _>>()?;
            let Expr::Identifier(value) = &unpivot.value else {
                return Err(DbError::Unsupported(
                    "UNPIVOT supports one value column".into(),
                ));
            };
            let kept: Vec<String> = source_columns(&unpivot.table, shapes)?
                .into_iter()
                .filter(|column| !listed.contains(column))
                .collect();
            let include_nulls = unpivot.include_nulls == Some(true);
            let branches = unpivot.columns.iter().zip(&listed).map(|(column, source)| {
                let label = match &column.alias {
                    Some(alias) => alias.value.clone(),
                    None => source.into(),
                };
                let mut projection: Vec<_> = kept.iter().map(|name| plain(name)).collect();
                projection.push(SelectItem::ExprWithAlias {
                    expr: Expr::Value(Value::String(label)),
                    alias: quoted(&normalize_ident(&unpivot.name)),
                });
                projection.push(SelectItem::ExprWithAlias {
                    expr: Expr::Identifier(quoted(source)),
                    alias: quoted(&normalize_ident(value)),
                });
                SetExpr::Select(Box::new(Select {
                    projection,
                    from: from(&unpivot.table),
                    selection: (!include_nulls)
                        .then(|| Expr::IsNotNull(Box::new(Expr::Identifier(quoted(source))))),
                    ..Select::default()
                }))
            });
            let union = branches.reduce(|left, right| SetExpr::SetOperation {
                op: SetOperator::Union,
                all: true,
                left: Box::new(left),
                right: Box::new(right),
            });
            let Some(union) = union else {
                return Err(DbError::Unsupported("UNPIVOT needs a column list".into()));
            };
            (union, &unpivot.alias)
        }
        _ => return Ok(None),
    };
    Ok(Some(TableFactor::Derived {
        lateral: false,
        subquery: Box::new(query.into()),
        alias: alias.clone(),
    }))
}
