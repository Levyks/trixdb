//! Subquery AST detection, bound expression child traversal, and runtime evaluator construction.

use sqlparser::ast::Expr;
use trixdb_core::{DataType, DbError};

use crate::executor::ScalarSubqueryEvaluator;
use crate::subquery_runner::{AstSubqueryRunner, ScalarSubqueryRuntime, ScalarSubquerySpec};
use crate::expr::{BoundExpr, ScalarSubqueryCapture};

use super::{ReadContext, analyze_query_column_usage, bind};

pub fn map_bound_children_pub(
    expr: BoundExpr,
    transform: impl Fn(BoundExpr) -> Result<BoundExpr, DbError> + Copy,
) -> Result<BoundExpr, DbError> {
    let t = transform;
    Ok(match expr {
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Column { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::ScalarSubqueryEval { .. }
        | BoundExpr::AggregateRef(_) => expr,
        BoundExpr::Unary { op, expr } => BoundExpr::Unary {
            op,
            expr: Box::new(t(*expr)?),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(t(*left)?),
            op,
            right: Box::new(t(*right)?),
        },
        BoundExpr::IsNull { expr, negated } => BoundExpr::IsNull {
            expr: Box::new(t(*expr)?),
            negated,
        },
        BoundExpr::IsBool {
            expr,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: Box::new(t(*expr)?),
            value,
            negated,
        },
        BoundExpr::Between {
            expr,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: Box::new(t(*expr)?),
            negated,
            low: Box::new(t(*low)?),
            high: Box::new(t(*high)?),
        },
        BoundExpr::InList {
            expr,
            list,
            negated,
        } => BoundExpr::InList {
            expr: Box::new(t(*expr)?),
            list: list.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
            negated,
        },
        BoundExpr::InSubquery {
            expr,
            list,
            negated,
        } => BoundExpr::InSubquery {
            expr: Box::new(t(*expr)?),
            list: Box::new(t(*list)?),
            negated,
        },
        BoundExpr::Like {
            expr,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: Box::new(t(*expr)?),
            negated,
            pattern: Box::new(t(*pattern)?),
            case_insensitive,
            escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func,
            args: args.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast { expr, data_type } => BoundExpr::Cast {
            expr: Box::new(t(*expr)?),
            data_type,
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.map(|o| t(*o).map(Box::new)).transpose()?,
            conditions: conditions
                .into_iter()
                .map(|(condition, result)| Ok((t(condition)?, t(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.map(|e| t(*e).map(Box::new)).transpose()?,
        },
        BoundExpr::Aggregate(spec) => BoundExpr::Aggregate(spec),
    })
}

/// Whether an AST expression contains a subquery anywhere.
pub(crate) fn expr_has_subquery_syntax(expr: &Expr) -> bool {
    use sqlparser::ast::Expr as E;
    match expr {
        E::Exists { .. } | E::InSubquery { .. } | E::Subquery(_) => true,
        E::Nested(inner) => expr_has_subquery_syntax(inner),
        E::UnaryOp { expr, .. } => expr_has_subquery_syntax(expr),
        E::BinaryOp { left, right, .. } => {
            expr_has_subquery_syntax(left) || expr_has_subquery_syntax(right)
        }
        E::IsNull(expr) | E::IsNotNull(expr) => expr_has_subquery_syntax(expr),
        E::Between {
            expr, low, high, ..
        } => {
            expr_has_subquery_syntax(expr)
                || expr_has_subquery_syntax(low)
                || expr_has_subquery_syntax(high)
        }
        E::InList { expr, list, .. } => {
            expr_has_subquery_syntax(expr) || list.iter().any(expr_has_subquery_syntax)
        }
        E::Function(func) => match &func.args {
            sqlparser::ast::FunctionArguments::List(list) => list.args.iter().any(|arg| match arg {
                sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(e)) => {
                    expr_has_subquery_syntax(e)
                }
                sqlparser::ast::FunctionArg::Named {
                    arg: sqlparser::ast::FunctionArgExpr::Expr(e),
                    ..
                } => expr_has_subquery_syntax(e),
                _ => false,
            }),
            _ => false,
        },
        E::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            operand.as_deref().is_some_and(expr_has_subquery_syntax)
                || conditions.iter().any(|when| {
                    expr_has_subquery_syntax(&when.condition) || expr_has_subquery_syntax(&when.result)
                })
                || else_result
                    .as_deref()
                    .is_some_and(expr_has_subquery_syntax)
        }
        _ => false,
    }
}

/// Probe-bind captured scalar/EXISTS subqueries for shape validation and
/// runtime specification without constructing executors.
pub(crate) fn build_subquery_specs(
    captures: &[ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(Vec<ScalarSubquerySpec>, Vec<DataType>), DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let mut specs = Vec::with_capacity(captures.len());
    let mut slot_types = Vec::with_capacity(captures.len());
    for capture in captures {
        let routine = crate::routine::split_marker(&capture.query);
        let capture = &match routine.as_ref() {
            Some((_, args)) => ScalarSubqueryCapture {
                query: Box::new(args.clone()),
                outer_scope: capture.outer_scope.clone(),
                first_row_only: false,
                list: false,
            },
            None => capture.clone(),
        };
        if capture.query.body.as_ref().to_string().is_empty() {
            return Err(DbError::Internal("empty scalar subquery".into()));
        }
        let used_outer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe_ctx = ReadContext {
            txn: ctx.txn,
            frozen: ctx.frozen,
            catalog: ctx.catalog,
            config: ctx.config,
            binds: ctx.binds,
            layout: ctx.layout,
            partition_trace: None,
            explain_only: true,
            view_path: ctx.view_path,
            instr: None,
            cancel: ctx.cancel.clone(),
            subquery_outer: Some((capture.outer_scope.clone(), None)),
            outer_used_out: Some(used_outer.clone()),
            storage: Some(storage.clone()),
            catalog_pin: Some(catalog_pin.clone()),
            pending_stat_churn: ctx.pending_stat_churn,
            for_update: None,
            cte_rows: &[],
            rights: ctx.rights.clone(),
            slots: None,
        };
        let probe_usage = analyze_query_column_usage(&capture.query, ctx.config.dialect);
        let probe_logical = bind::bind_query(&capture.query, &probe_ctx, &probe_usage)?;
        let probe_schema = probe_logical.output_schema;
        if routine.is_none() && !capture.first_row_only && probe_schema.len() != 1 {
            return Err(DbError::SubqueryTooManyColumns {
                found: probe_schema.len(),
            });
        }
        let data_type = match &routine {
            Some((name, _)) => crate::routine::return_type(ctx.catalog, ctx.config, name)?,
            None => probe_schema[0].data_type.clone(),
        };
        let correlated = routine.is_some() || used_outer.load(std::sync::atomic::Ordering::Relaxed);
        let simple_plan = if routine.is_some() || capture.list || ctx.instr.as_ref().is_some_and(|i| i.controls.force_base_scan) {
            None
        } else {
            crate::simple_plan::compile_simple_subquery(
                &capture.query,
                ctx.catalog,
                ctx.config,
                ctx.layout,
                &capture.outer_scope,
            )
            .map(std::sync::Arc::new)
        };
        slot_types.push(data_type.clone());
        specs.push(ScalarSubquerySpec {
            query: (*capture.query).clone(),
            outer_scope: capture.outer_scope.clone(),
            data_type,
            correlated,
            first_row_only: capture.first_row_only,
            list: capture.list,
            column_usage: probe_usage,
            simple_plan,
            routine: routine.map(|(name, _)| name),
        });
    }
    Ok((specs, slot_types))
}

pub(crate) fn subquery_runtime(ctx: &ReadContext<'_, '_>) -> Result<ScalarSubqueryRuntime, DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    Ok(ScalarSubqueryRuntime {
        storage,
        catalog: catalog_pin,
        frozen: std::sync::Arc::clone(ctx.frozen),
        config: ctx.config.clone(),
        binds: ctx.binds.to_vec(),
        layout: ctx.layout.clone(),
        cancel: ctx.cancel.clone(),
        rights: ctx.rights.clone(),
    })
}

pub(crate) fn build_subquery_evaluator(
    captures: &[ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(std::sync::Arc<ScalarSubqueryEvaluator>, Vec<DataType>), DbError> {
    let (specs, slot_types) = build_subquery_specs(captures, ctx)?;
    let shapes = specs.iter().map(ScalarSubquerySpec::shape).collect();
    let runtime = subquery_runtime(ctx)?;
    let (cancel, budget) = (runtime.cancel.clone(), runtime.config.operator_budget_bytes);
    let runner = std::sync::Arc::new(AstSubqueryRunner::new(specs, runtime));
    let evaluator = std::sync::Arc::new(ScalarSubqueryEvaluator::new(shapes, runner, cancel, budget));
    Ok((evaluator, slot_types))
}
