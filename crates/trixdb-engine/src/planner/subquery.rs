//! Subquery AST detection and runtime evaluator construction.

use std::ops::Deref;
use std::sync::{Arc, Mutex};

use trixdb_core::{DataType, DbError, Domain};
use trixdb_ir::expr::BoundExpr;

use crate::expr::ScalarSubqueryCapture;
use crate::subquery_runner::{AstSubqueryRunner, ScalarSubqueryRuntime, ScalarSubquerySpec};
use trixdb_executor::operators::ScalarSubqueryEvaluator;
use trixdb_ir::expr::SubqueryHandle;

use super::{QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage, bind};

/// Planning results of one captured subquery, each tied to the catalog
/// generation it was derived under. Clones share it.
type CachedSpec = (u64, Arc<ScalarSubquerySpec>);
type CachedSemiJoin = (u64, Option<Arc<SemiJoinPlan>>);

#[derive(Clone, Default)]
pub(crate) struct SubqueryPlanCache {
    spec: Arc<Mutex<Option<CachedSpec>>>,
    semi_join: Arc<Mutex<Option<CachedSemiJoin>>>,
}

impl SubqueryPlanCache {
    fn spec(&self, generation: u64) -> Option<Arc<ScalarSubquerySpec>> {
        self.spec
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|(compiled, _)| *compiled == generation)
            .map(|(_, spec)| Arc::clone(spec))
    }

    /// Keep a spec whose body compiled to a program; any other shape depends
    /// on the execution that planned it. A newer catalog generation replaces
    /// the previous entry instead of leaving the cache stale.
    fn keep_spec(&self, generation: u64, spec: &Arc<ScalarSubquerySpec>) {
        if spec.program.is_some() {
            *self.spec.lock().unwrap_or_else(|error| error.into_inner()) =
                Some((generation, Arc::clone(spec)));
        }
    }

    fn semi_join(
        &self,
        generation: u64,
        derive: impl FnOnce() -> Option<SemiJoinPlan>,
    ) -> Option<Arc<SemiJoinPlan>> {
        {
            let guard = self
                .semi_join
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some((compiled, plan)) = guard.as_ref()
                && *compiled == generation
            {
                return plan.clone();
            }
        }
        let plan = derive().map(Arc::new);
        *self
            .semi_join
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some((generation, plan.clone()));
        plan
    }
}

impl std::fmt::Debug for SubqueryPlanCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubqueryPlanCache")
            .field(
                "spec",
                &self
                    .spec
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_some(),
            )
            .field(
                "semi_join",
                &self
                    .semi_join
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_some(),
            )
            .finish()
    }
}

/// A subquery predicate expressed as "read `query` once, then look outer rows
/// up in the result".
pub(crate) struct SemiJoinPlan {
    /// The subquery without its correlation: it selects the correlated inner
    /// columns, then the `IN` column.
    pub(super) query: sqlparser::ast::Query,
    /// `query` compiled once; `None` when each execution has to bind it.
    pub(super) program: Option<QueryProgram>,
    pub(super) usage: QueryColumnUsage,
    /// Outer values matched against those columns, position by position.
    pub(super) probes: Vec<BoundExpr>,
    /// Inner column type and resolved domain of each position. Both sides are
    /// keyed in that domain, the one the column's stored and index keys use.
    pub(super) types: Vec<(DataType, Domain)>,
    pub(super) negated: bool,
    pub(super) needle: bool,
    /// Whether probing the inner table once per outer row is indexed, which
    /// makes it the better choice for the first few rows.
    pub(super) indexed: bool,
}

/// A captured subquery body together with its planner-owned compiled plan
/// cache. The frontend capture itself carries no planner or cache state.
#[derive(Debug, Clone)]
pub(crate) struct PlannedSubqueryCapture {
    source: ScalarSubqueryCapture,
    cache: SubqueryPlanCache,
}

impl PlannedSubqueryCapture {
    pub(crate) fn spec(&self, generation: u64) -> Option<Arc<ScalarSubquerySpec>> {
        self.cache.spec(generation)
    }

    pub(crate) fn keep_spec(&self, generation: u64, spec: &Arc<ScalarSubquerySpec>) {
        self.cache.keep_spec(generation, spec);
    }

    pub(super) fn semi_join(
        &self,
        generation: u64,
        derive: impl FnOnce() -> Option<SemiJoinPlan>,
    ) -> Option<Arc<SemiJoinPlan>> {
        self.cache.semi_join(generation, derive)
    }
}

impl From<ScalarSubqueryCapture> for PlannedSubqueryCapture {
    fn from(source: ScalarSubqueryCapture) -> Self {
        Self {
            source,
            cache: SubqueryPlanCache::default(),
        }
    }
}

impl Deref for PlannedSubqueryCapture {
    type Target = ScalarSubqueryCapture;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

/// Probe-bind captured scalar/EXISTS subqueries for shape validation and
/// runtime specification without constructing executors.
pub(crate) fn build_subquery_specs(
    captures: &[PlannedSubqueryCapture],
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
        if reusable && let Some(spec) = capture.spec(generation) {
            slot_types.push(spec.data_type.clone());
            specs.push(spec);
            continue;
        }
        let kept = capture.clone();
        let routine = trixdb_dialect_oracle::routine::split_marker(&capture.query);
        let synthetic;
        let capture = match routine.as_ref() {
            Some((_, args)) => {
                synthetic = PlannedSubqueryCapture::from(ScalarSubqueryCapture {
                    query: Box::new(args.clone()),
                    outer_scope: capture.outer_scope.clone(),
                    first_row_only: false,
                    list: false,
                });
                &synthetic
            }
            None => capture,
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
        let probe_usage = analyze_query_column_usage(&capture.query, ctx.config.dialect());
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
                trixdb_dialect_oracle::routine::return_type(ctx.catalog, ctx.config.schema(), name)?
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
        config: ctx.config.snapshot(),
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
    captures: &[PlannedSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(SubqueryHandle, Vec<DataType>), DbError> {
    let (specs, slot_types) = build_subquery_specs(captures, ctx)?;
    let shapes = specs.iter().map(|spec| spec.shape()).collect();
    let runtime = subquery_runtime(ctx)?;
    let (cancel, budget) = (
        runtime.cancel.clone(),
        runtime.config.operator_budget_bytes(),
    );
    let runner = std::sync::Arc::new(AstSubqueryRunner::new(specs, runtime));
    let evaluator = SubqueryHandle(std::sync::Arc::new(ScalarSubqueryEvaluator::new(
        shapes, runner, cancel, budget,
    )));
    Ok((evaluator, slot_types))
}
