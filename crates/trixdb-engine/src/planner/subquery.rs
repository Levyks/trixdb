//! Subquery AST detection and runtime evaluator construction.

use std::sync::{Arc, OnceLock};

use sqlparser::ast::Expr;
use trixdb_core::{DataType, DbError};

use crate::expr::ScalarSubqueryCapture;
use crate::subquery_runner::{AstSubqueryRunner, ScalarSubqueryRuntime, ScalarSubquerySpec};
use trixdb_executor::operators::ScalarSubqueryEvaluator;
use trixdb_ir::expr::SubqueryHandle;

use super::semijoin::SemiJoinPlan;
use super::{QueryProgram, ReadContext, analyze_query_column_usage, bind};

/// Planning results of one captured subquery, each tied to the catalog
/// generation it was derived under. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct CompiledCapture {
    spec: Arc<OnceLock<(u64, Arc<ScalarSubquerySpec>)>>,
    semi_join: Arc<OnceLock<(u64, Option<Arc<SemiJoinPlan>>)>>,
}

impl CompiledCapture {
    pub(crate) fn spec(&self, generation: u64) -> Option<Arc<ScalarSubquerySpec>> {
        self.spec
            .get()
            .filter(|(compiled, _)| *compiled == generation)
            .map(|(_, spec)| Arc::clone(spec))
    }

    /// Keep a spec whose body compiled to a program; any other shape depends
    /// on the execution that planned it.
    pub(crate) fn keep_spec(&self, generation: u64, spec: &Arc<ScalarSubquerySpec>) {
        if spec.program.is_some() {
            let _ = self.spec.set((generation, Arc::clone(spec)));
        }
    }

    /// The semi-join form of this capture, `None` once it is known to have
    /// none, derived by `derive` when nothing is kept for `generation`.
    pub(super) fn semi_join(
        &self,
        generation: u64,
        derive: impl FnOnce() -> Option<SemiJoinPlan>,
    ) -> Option<Arc<SemiJoinPlan>> {
        if let Some((compiled, plan)) = self.semi_join.get()
            && *compiled == generation
        {
            return plan.clone();
        }
        let plan = derive().map(Arc::new);
        let _ = self.semi_join.set((generation, plan.clone()));
        plan
    }
}

impl std::fmt::Debug for CompiledCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledCapture")
            .field("spec", &self.spec.get().is_some())
            .field("semi_join", &self.semi_join.get().is_some())
            .finish()
    }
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
            sqlparser::ast::FunctionArguments::List(list) => {
                list.args.iter().any(|arg| match arg {
                    sqlparser::ast::FunctionArg::Unnamed(
                        sqlparser::ast::FunctionArgExpr::Expr(e),
                    ) => expr_has_subquery_syntax(e),
                    sqlparser::ast::FunctionArg::Named {
                        arg: sqlparser::ast::FunctionArgExpr::Expr(e),
                        ..
                    } => expr_has_subquery_syntax(e),
                    _ => false,
                })
            }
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
                    expr_has_subquery_syntax(&when.condition)
                        || expr_has_subquery_syntax(&when.result)
                })
                || else_result.as_deref().is_some_and(expr_has_subquery_syntax)
        }
        _ => false,
    }
}

/// Probe-bind captured scalar/EXISTS subqueries for shape validation and
/// runtime specification without constructing executors.
pub(crate) fn build_subquery_specs(
    captures: &[ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(Vec<Arc<ScalarSubquerySpec>>, Vec<DataType>), DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let mut specs = Vec::with_capacity(captures.len());
    let mut slot_types = Vec::with_capacity(captures.len());
    let generation = ctx.catalog.generation();
    // Plan controls change how a body compiles; nothing is kept under them.
    let reusable = !ctx
        .instr
        .as_ref()
        .is_some_and(|i| i.controls.disable_cache || i.controls.force_base_scan);
    for capture in captures {
        if reusable && let Some(spec) = capture.compiled.spec(generation) {
            slot_types.push(spec.data_type.clone());
            specs.push(spec);
            continue;
        }
        let kept = capture.compiled.clone();
        let routine = trixdb_dialect_oracle::routine::split_marker(&capture.query);
        let capture = &match routine.as_ref() {
            Some((_, args)) => ScalarSubqueryCapture {
                query: Box::new(args.clone()),
                outer_scope: capture.outer_scope.clone(),
                first_row_only: false,
                list: false,
                compiled: Default::default(),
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
            virtual_relation: ctx.virtual_relation,
        };
        let probe_usage = analyze_query_column_usage(&capture.query, ctx.config.dialect);
        let cache_disabled = ctx.instr.as_ref().is_some_and(|i| i.controls.disable_cache);
        // A bind error here is reported by the ordinary probe below.
        let program = if cache_disabled {
            None
        } else {
            QueryProgram::compile_body(&capture.query, &probe_ctx, &probe_usage)
                .ok()
                .flatten()
                .map(std::sync::Arc::new)
        };
        if program.is_some()
            && let Some(instr) = &ctx.instr
        {
            instr.stats.count(&instr.stats.subquery_compiles, 1);
        }
        let (probe_schema, outer_read) = match &program {
            Some(program) => (program.output_schema().to_vec(), program.is_correlated()),
            None => {
                let logical = bind::bind_query(&capture.query, &probe_ctx, &probe_usage)?;
                let outer_read = used_outer.load(std::sync::atomic::Ordering::Relaxed);
                (logical.output_schema, outer_read)
            }
        };
        if routine.is_none() && !capture.first_row_only && probe_schema.len() != 1 {
            return Err(DbError::SubqueryTooManyColumns {
                found: probe_schema.len(),
            });
        }
        let data_type = match &routine {
            Some((name, _)) => {
                trixdb_dialect_oracle::routine::return_type(ctx.catalog, &ctx.config.schema, name)?
            }
            None => probe_schema[0].data_type.clone(),
        };
        let correlated = routine.is_some() || outer_read;
        let simple_plan = if routine.is_some()
            || capture.list
            || ctx
                .instr
                .as_ref()
                .is_some_and(|i| i.controls.force_base_scan)
        {
            None
        } else {
            program
                .as_ref()
                .and_then(|program| program.direct_subquery())
                .map(std::sync::Arc::new)
        };
        slot_types.push(data_type.clone());
        let spec = Arc::new(ScalarSubquerySpec {
            query: (*capture.query).clone(),
            outer_scope: capture.outer_scope.clone(),
            data_type,
            correlated,
            first_row_only: capture.first_row_only,
            list: capture.list,
            column_usage: probe_usage,
            program,
            simple_plan,
            routine: routine.map(|(name, _)| name),
        });
        if reusable {
            kept.keep_spec(generation, &spec);
        }
        specs.push(spec);
    }
    Ok((specs, slot_types))
}

pub(crate) fn subquery_runtime(
    ctx: &ReadContext<'_, '_>,
) -> Result<ScalarSubqueryRuntime, DbError> {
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
        slots: match ctx.slots {
            Some(slots) => slots.clone(),
            None => ctx.config.capture_runtime_frame(),
        },
    })
}

pub(crate) fn build_subquery_evaluator(
    captures: &[ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(SubqueryHandle, Vec<DataType>), DbError> {
    let (specs, slot_types) = build_subquery_specs(captures, ctx)?;
    let shapes = specs.iter().map(|spec| spec.shape()).collect();
    let runtime = subquery_runtime(ctx)?;
    let (cancel, budget) = (runtime.cancel.clone(), runtime.config.operator_budget_bytes);
    let runner = std::sync::Arc::new(AstSubqueryRunner::new(specs, runtime));
    let evaluator = SubqueryHandle(std::sync::Arc::new(ScalarSubqueryEvaluator::new(
        shapes, runner, cancel, budget,
    )));
    Ok((evaluator, slot_types))
}
