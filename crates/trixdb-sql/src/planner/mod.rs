//! Query planning pipeline: AST -> [`LogicalQuery`] -> [`optimize::optimize_logical`]
//! -> [`PhysicalQuery`] -> [`physical::build_executor`] (`Box<dyn Executor>`).
//!
//! * [`bind`]: Name resolution, dialect rules, view expansion, type checking,
//!   and AST-to-`LogicalPlan` lowering (zero storage or executor coupling).
//! * [`optimize`]: Pure algebraic `LogicalPlan -> LogicalPlan` rewrites
//!   (constant folding, trivial predicate elimination, local scan pushdown).
//! * [`access_path`]: Physical decisions (`LogicalPlan -> PhysicalPlan`): access
//!   paths (`decide_access`, `analyze_covering`), partition pruning, join
//!   algorithm selection (`MergeJoin`, `IndexedNestedLoop`, `HashJoin`,
//!   `NestedLoop`), and sort elimination.
//! * [`physical`]: Mechanical `PhysicalPlan -> Box<dyn Executor>` instantiation.

pub(crate) mod access_path;
pub(crate) mod bind;
mod cost;
pub(crate) mod logical;
pub(crate) mod optimize;
pub(crate) mod physical;
mod recursive;
mod pivot;
pub(crate) mod rewrite;
pub(crate) mod rowid;
mod semijoin;
pub(crate) mod subquery;

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, JoinConstraint, JoinOperator, Query, SelectItem, SetExpr, visit_expressions,
};
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::config::SessionConfig;
use crate::executor::{Executor, collect};
use crate::expr::BoundExpr;
use crate::ident::normalize_ident;

pub use subquery::map_bound_children_pub;
pub(crate) use bind::oracle_heading_of;

pub struct ReadContext<'a, 't> {
    pub txn: &'t Transaction,
    /// Frozen scan read position for this statement (P3.1.3): the snapshot
    /// Arc plus the statement-start overlay copy. Every scan operator in the
    /// executor tree reads through this — never the live transaction — so a
    /// cursor-held tree stays consistent no matter what the session does
    /// after execution starts, and scans never observe writes made by their
    /// own statement mid-execution (statement-level read consistency).
    pub frozen: &'a std::sync::Arc<trixdb_storage::FrozenReadView>,
    /// Immutable catalog cut pinned at transaction begin (C3). Planning,
    /// access paths, virtual tables and reads resolve object definitions
    /// exclusively against this state — never the live catalog — so a
    /// transaction can never mix rows of one schema generation with index
    /// definitions of another.
    pub catalog: &'a crate::catalog::CatalogState,
    pub config: &'a SessionConfig,
    pub binds: &'a [Value],
    /// Lexical bind layout fixed at parse time for the executing statement.
    pub layout: &'a crate::params::BindLayout,
    /// Optional planner trace used by EXPLAIN. Normal execution leaves this
    /// unset; the trace records committed/MVCC-visible partition pruning
    /// decisions without executing the scan operators.
    pub partition_trace: Option<&'a std::sync::Mutex<Vec<PartitionScanTrace>>>,
    /// When true, build the same access-path plan but do not read row data.
    /// The executor is never pulled in this mode; EXPLAIN uses it only to
    /// validate bindability and observe deterministic scan decisions.
    pub explain_only: bool,
    /// Canonical `(schema, view)` expansion chain. Views are re-planned from
    /// their stored SQL at execution time; this immutable path rejects direct
    /// and indirect recursive definitions without relying on a depth heuristic.
    pub view_path: &'a [(String, String)],
    /// Per-session plan controls and execution counters. `None` means stock
    /// behavior with no counting and is what internal DDL/DML read contexts
    /// use when no session instrumentation is available.
    pub instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
    /// Cooperative cancellation token for the executing statement. Scan and
    /// blocking operators poll it at least every 256 examined rows.
    pub cancel: trixdb_core::cancel::Cancel,
    /// Correlation context for planning a scalar subquery body: the outer
    /// scope references cascade into, plus the row values to substitute as
    /// literals (None = probe planning, which substitutes NULL purely for
    /// shape validation). `None` for ordinary statement planning.
    pub subquery_outer: Option<(crate::expr::Scope, Option<std::sync::Arc<Vec<Value>>>)>,
    /// Correlation observation channel: when planning a subquery body, the
    /// binder's outer-resolution hits are mirrored here so the caller can
    /// distinguish correlated from uncorrelated captures (cache eligibility).
    pub outer_used_out: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Storage handle for scalar-subquery runtime construction: the
    /// evaluation operator owns a dedicated read transaction because the
    /// planner's read context requires one for partition metadata
    /// visibility. Row data never flows through it — scans read the shared
    /// frozen view. Absent in probe/describe contexts, where scalar
    /// subqueries in projections fail honestly if captured.
    pub storage: Option<trixdb_storage::Storage>,
    /// Pinned catalog as an Arc for the same runtime: executor trees are
    /// 'static and cannot borrow the planning frame.
    pub catalog_pin: Option<std::sync::Arc<crate::catalog::CatalogState>>,
    /// Uncommitted per-table write churn in the current transaction, so the
    /// owning session sees its own uncommitted churn without polluting the
    /// shared statistics store before commit.
    pub pending_stat_churn: Option<&'a std::collections::BTreeMap<u32, u64>>,
    /// Runtime locking handle and wait policy when executing `SELECT ... FOR UPDATE`.
    pub for_update: Option<ForUpdateRuntime>,
    /// Materialized recursive `WITH` results visible to the query being
    /// planned; a later entry shadows an earlier one.
    pub cte_rows: &'a [CteRows],
    /// The rights stored code called from this statement runs under, with the
    /// security view they were checked on. Always present: a context without a
    /// session behind it says so with [`crate::rights::RightsContext::trusted`].
    pub rights: std::sync::Arc<crate::rights::RightsContext>,
}

/// The rows a recursive common table expression name stands for.
#[derive(Debug, Clone)]
pub struct CteRows {
    pub name: String,
    pub columns: Vec<ColumnMeta>,
    pub rows: std::sync::Arc<Vec<Row>>,
}

impl<'a, 't> ReadContext<'a, 't> {
    /// This context planning a body that correlates against `outer`.
    pub(crate) fn with_subquery_outer<'b>(
        &'b self,
        outer: Option<(crate::expr::Scope, Option<std::sync::Arc<Vec<Value>>>)>,
    ) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        let mut context = self.with_cte_rows(self.cte_rows);
        context.subquery_outer = outer;
        context
    }

    /// This context with another set of recursive `WITH` results.
    fn with_cte_rows<'b>(&self, cte_rows: &'b [CteRows]) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        ReadContext {
            txn: self.txn,
            frozen: self.frozen,
            catalog: self.catalog,
            config: self.config,
            binds: self.binds,
            layout: self.layout,
            partition_trace: self.partition_trace,
            explain_only: self.explain_only,
            view_path: self.view_path,
            instr: self.instr.clone(),
            cancel: self.cancel.clone(),
            subquery_outer: self.subquery_outer.clone(),
            outer_used_out: self.outer_used_out.clone(),
            storage: self.storage.clone(),
            catalog_pin: self.catalog_pin.clone(),
            pending_stat_churn: self.pending_stat_churn,
            for_update: self.for_update.clone(),
            cte_rows,
            rights: self.rights.clone(),
        }
    }
}

#[derive(Clone)]
pub struct ForUpdateRuntime {
    pub wait_secs: Option<u64>,
    pub lock_handle: trixdb_storage::TxnLockHandle,
    pub snapshot_seq: u64,
    pub storage: trixdb_storage::Storage,
    pub retry_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub own_write_keys: std::sync::Arc<std::collections::HashSet<(u64, Vec<u8>)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionScanTrace {
    pub schema: String,
    pub table: String,
    pub selected_partition_ids: Vec<u64>,
    pub selected_partition_names: Vec<String>,
    pub selected_partitions: usize,
    pub total_partitions: usize,
}

/// A sequence-carrying final projection evaluated after the synchronous
/// pipeline drains (Q2.2). Rows flow through scan/filter/sort/limit in input
/// layout; allocation happens per materialized row at the statement boundary,
/// then references materialize to literals and the projection evaluates.
/// ORDER BY keys are rebound against the input scope at plan time, so no
/// operator below ever observes a sequence reference.
pub struct DeferredProjection {
    /// Projection expressions over executor output rows, with sequence
    /// identities resolved against the catalog.
    pub exprs: Vec<BoundExpr>,
    pub schema: Vec<ColumnMeta>,
}

pub struct PlannedQuery {
    pub exec: Box<dyn Executor>,
    /// Present when the outermost projection contains sequence pseudocolumn
    /// references. `exec` then produces pre-projection input rows and the
    /// caller must perform allocation + projection per row.
    pub deferred: Option<DeferredProjection>,
}

/// Entrypoint for full query planning: runs AST -> LogicalPlan -> Optimization
/// -> PhysicalPlan -> Box<dyn Executor>.
pub fn plan_query<'t>(query: &Query, ctx: &ReadContext<'_, 't>) -> Result<PlannedQuery, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect);
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) struct CompiledQueryTemplate {
    pub(crate) catalog_generation: u64,
    pub(crate) logical: logical::LogicalQuery,
}

pub(crate) fn compile_logical_template(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
    column_usage: &QueryColumnUsage,
) -> Result<Option<CompiledQueryTemplate>, DbError> {
    let Some(logical) = bind::bind_query_template(query, ctx, column_usage)? else {
        return Ok(None);
    };
    Ok(Some(CompiledQueryTemplate {
        catalog_generation: ctx.catalog.generation(),
        logical,
    }))
}

pub(crate) fn plan_from_logical_template<'t>(
    template: &logical::LogicalQuery,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {
    let logical = instantiate_logical_query(template, ctx.binds, ctx.config)?;
    let optimized = optimize::optimize_logical(logical);
    let physical = access_path::lower_query(optimized, ctx, column_usage)?;
    physical::build_query_executor(physical, ctx)
}

pub(crate) fn instantiate_logical_query(
    template: &logical::LogicalQuery,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<logical::LogicalQuery, DbError> {
    let body = Box::new(instantiate_plan((*template.body).clone(), binds, config)?);
    let order_by = template
        .order_by
        .as_ref()
        .map(|keys| {
            keys.iter()
                .map(|key| {
                    Ok(crate::expr::SortKey {
                        expr: instantiate_expr(key.expr.clone(), binds, config)?,
                        desc: key.desc,
                        nulls_first: key.nulls_first,
                    })
                })
                .collect::<Result<Vec<_>, DbError>>()
        })
        .transpose()?;
    let projection = template
        .projection
        .iter()
        .cloned()
        .map(|expr| instantiate_expr(expr, binds, config))
        .collect::<Result<Vec<_>, _>>()?;
    let deferred_projection = template
        .deferred_projection
        .as_ref()
        .map(|exprs| {
            exprs
                .iter()
                .cloned()
                .map(|expr| instantiate_expr(expr, binds, config))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    Ok(logical::LogicalQuery {
        body,
        order_by,
        carry_input_for_order: template.carry_input_for_order,
        output_schema: template.output_schema.clone(),
        projection,
        limit: template.limit,
        offset: template.offset,
        window: template.window,
        deferred_projection,
        used_outer: template.used_outer,
        locks: template.locks,
    })
}

fn instantiate_plan(
    plan: logical::LogicalPlan,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<logical::LogicalPlan, DbError> {
    use logical::LogicalPlan as P;
    Ok(match plan {
        P::Dual { .. } | P::Materialized { .. } => plan,
        P::TableScan(mut scan) => {
            scan.scan_predicate = scan
                .scan_predicate
                .map(|e| instantiate_expr(e, binds, config))
                .transpose()?;
            scan.bound_filter = scan
                .bound_filter
                .map(|e| instantiate_expr(e, binds, config))
                .transpose()?;
            P::TableScan(scan)
        }
        P::SysRelScan(mut sys) => {
            sys.bound_filter = sys
                .bound_filter
                .map(|e| instantiate_expr(e, binds, config))
                .transpose()?;
            P::SysRelScan(sys)
        }
        P::Derived {
            query,
            output_schema,
        } => P::Derived {
            query: Box::new(instantiate_logical_query(&query, binds, config)?),
            output_schema,
        },
        P::View(mut view) => {
            view.query = Box::new(instantiate_logical_query(&view.query, binds, config)?);
            view.bound_filter = view
                .bound_filter
                .map(|e| instantiate_expr(e, binds, config))
                .transpose()?;
            P::View(view)
        }
        P::ConnectBy {
            input,
            condition,
            start_with,
            nocycle,
            has_prior,
            scan_width,
            mut extras,
            output_schema,
        } => {
            for key in &mut extras.siblings {
                key.expr = instantiate_expr(key.expr.clone(), binds, config)?;
            }
            for path in &mut extras.paths {
                match path {
                    crate::expr::HierarchyPath::Root(e)
                    | crate::expr::HierarchyPath::Path(e, _) => {
                        *e = instantiate_expr(e.clone(), binds, config)?;
                    }
                }
            }
            P::ConnectBy {
                input: Box::new(instantiate_plan(*input, binds, config)?),
                condition: instantiate_expr(condition, binds, config)?,
                start_with: start_with
                    .map(|e| instantiate_expr(e, binds, config))
                    .transpose()?,
                nocycle,
                has_prior,
                scan_width,
                extras,
                output_schema,
            }
        }
        P::Join {
            left,
            right,
            join_type,
            predicate,
            coalesce_pairs,
            left_width,
            right_width,
            left_scope,
            merged_scope,
            output_schema,
            mut right_candidate,
            propagate_enforced,
        } => {
            if let Some(cand) = &mut right_candidate {
                cand.constraint_on = cand
                    .constraint_on
                    .take()
                    .map(|e| instantiate_expr(e, binds, config))
                    .transpose()?;
            }
            P::Join {
                left: Box::new(instantiate_plan(*left, binds, config)?),
                right: Box::new(instantiate_plan(*right, binds, config)?),
                join_type,
                predicate: predicate
                    .map(|e| instantiate_expr(e, binds, config))
                    .transpose()?,
                coalesce_pairs,
                left_width,
                right_width,
                left_scope,
                merged_scope,
                output_schema,
                right_candidate,
                propagate_enforced,
            }
        }
        P::Selection {
            input,
            scope,
            direct_filter,
            mut post_conjuncts,
            subqueries,
            has_rownum,
        } => {
            for conjunct in &mut post_conjuncts {
                conjunct.expr = instantiate_expr(conjunct.expr.clone(), binds, config)?;
            }
            P::Selection {
                input: Box::new(instantiate_plan(*input, binds, config)?),
                scope,
                direct_filter: direct_filter
                    .map(|e| instantiate_expr(e, binds, config))
                    .transpose()?,
                post_conjuncts,
                subqueries,
                has_rownum,
            }
        }
        P::Aggregate {
            input,
            input_width,
            group_exprs,
            specs,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => P::Aggregate {
            input: Box::new(instantiate_plan(*input, binds, config)?),
            input_width,
            group_exprs: group_exprs
                .into_iter()
                .map(|e| instantiate_expr(e, binds, config))
                .collect::<Result<Vec<_>, _>>()?,
            specs: specs
                .into_iter()
                .map(|s| instantiate_aggregate_spec(s, binds, config))
                .collect::<Result<Vec<_>, _>>()?,
            output_exprs: output_exprs
                .into_iter()
                .map(|e| instantiate_expr(e, binds, config))
                .collect::<Result<Vec<_>, _>>()?,
            having: having
                .map(|e| instantiate_expr(e, binds, config))
                .transpose()?,
            physical_schema,
            carry_input_for_order,
        },
        P::Project {
            input,
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        } => P::Project {
            input: Box::new(instantiate_plan(*input, binds, config)?),
            exprs: exprs
                .into_iter()
                .map(|e| instantiate_expr(e, binds, config))
                .collect::<Result<Vec<_>, _>>()?,
            subqueries,
            physical_schema,
            carry_input_for_order,
        },
        P::Window {
            input,
            specs,
            output_schema,
        } => P::Window {
            input: Box::new(instantiate_plan(*input, binds, config)?),
            specs: specs
                .into_iter()
                .map(|s| instantiate_window_spec(s, binds, config))
                .collect::<Result<Vec<_>, _>>()?,
            output_schema,
        },
        P::Distinct {
            input,
            width,
            output_schema,
        } => P::Distinct {
            input: Box::new(instantiate_plan(*input, binds, config)?),
            width,
            output_schema,
        },
        P::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => P::SetOp {
            left: Box::new(instantiate_plan(*left, binds, config)?),
            right: Box::new(instantiate_plan(*right, binds, config)?),
            op,
            left_coercions,
            right_coercions,
            output_schema,
        },
    })
}

fn instantiate_aggregate_spec(
    mut spec: crate::expr::AggregateSpec,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<crate::expr::AggregateSpec, DbError> {
    spec.arg = spec
        .arg
        .map(|e| instantiate_expr(*e, binds, config).map(Box::new))
        .transpose()?;
    if let Some(ordered) = &mut spec.ordered {
        for key in &mut ordered.keys {
            key.expr = instantiate_expr(key.expr.clone(), binds, config)?;
        }
    }
    Ok(spec)
}

fn instantiate_window_spec(
    mut spec: crate::expr::WindowSpec,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<crate::expr::WindowSpec, DbError> {
    if let crate::expr::WindowFunc::Aggregate(agg) = spec.func {
        spec.func = crate::expr::WindowFunc::Aggregate(Box::new(
            instantiate_aggregate_spec(*agg, binds, config)?,
        ));
    }
    spec.args = spec
        .args
        .into_iter()
        .map(|e| instantiate_expr(e, binds, config))
        .collect::<Result<Vec<_>, _>>()?;
    spec.partition = spec
        .partition
        .into_iter()
        .map(|e| instantiate_expr(e, binds, config))
        .collect::<Result<Vec<_>, _>>()?;
    for key in &mut spec.order {
        key.expr = instantiate_expr(key.expr.clone(), binds, config)?;
    }
    Ok(spec)
}

fn instantiate_expr(
    expr: BoundExpr,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<BoundExpr, DbError> {
    if let BoundExpr::BindSlot { index, .. } = expr {
        let Some(raw) = binds.get(index) else {
            return Err(DbError::TypeMismatch(format!(
                "bind requires value at index {index}, but only {} values were supplied",
                binds.len()
            )));
        };
        let normalized = match raw {
            Value::Varchar(s) if config.empty_string_as_null && s.is_empty() => Value::Null,
            other => other.clone(),
        };
        return Ok(BoundExpr::Literal(normalized));
    }
    if let BoundExpr::RuntimeSlot { slot, .. } = expr {
        let resolved = match slot {
            trixdb_ir::RuntimeSlot::User => Value::Varchar(config.user.clone()),
            trixdb_ir::RuntimeSlot::UserId => {
                let id = config
                    .user
                    .bytes()
                    .fold(0_i64, |acc, b| (acc * 31 + i64::from(b)) % 60_000);
                Value::Int64(100 + id)
            }
            trixdb_ir::RuntimeSlot::CurrentSchema => Value::Varchar(config.schema.clone()),
            trixdb_ir::RuntimeSlot::SessionTimeZone => match &config.time_zone_region {
                Some(region) => Value::Varchar(region.clone()),
                None => {
                    let minutes = config.time_zone_minutes;
                    let sign = if minutes < 0 { '-' } else { '+' };
                    let abs = minutes.unsigned_abs();
                    Value::Varchar(format!("{sign}{:02}:{:02}", abs / 60, abs % 60))
                }
            },
            trixdb_ir::RuntimeSlot::TimeZoneMinutes => {
                Value::Int64(i64::from(config.time_zone_minutes))
            }
            trixdb_ir::RuntimeSlot::LastInsertId => {
                Value::Int64(i64::try_from(config.last_insert_id).unwrap_or(i64::MAX))
            }
            trixdb_ir::RuntimeSlot::PreviousRowCount => Value::Int64(config.row_count),
            trixdb_ir::RuntimeSlot::ClockMicros => {
                Value::Timestamp(chrono::Utc::now().timestamp_micros())
            }
            trixdb_ir::RuntimeSlot::UserVariable(name) => {
                crate::mysql_vars::user_variable(config, &name)
            }
            trixdb_ir::RuntimeSlot::SystemVariable(name) => {
                crate::mysql_vars::system_variable(config, &name)?
            }
        };
        return Ok(BoundExpr::Literal(resolved));
    }
    let mapped = map_bound_children_pub(expr, |child| instantiate_expr(child, binds, config))?;
    Ok(match mapped {
        BoundExpr::Binary {
            mut left,
            op,
            mut right,
        } => {
            if matches!(
                op,
                trixdb_ir::BinaryOp::Eq
                    | trixdb_ir::BinaryOp::NotEq
                    | trixdb_ir::BinaryOp::Lt
                    | trixdb_ir::BinaryOp::LtEq
                    | trixdb_ir::BinaryOp::Gt
                    | trixdb_ir::BinaryOp::GtEq
            ) {
                crate::expr::normalize_literal(&left, &mut right);
                crate::expr::normalize_literal(&right, &mut left);
            }
            BoundExpr::Binary { left, op, right }
        }
        BoundExpr::InList {
            expr: probe,
            mut list,
            negated,
        } => {
            for item in &mut list {
                crate::expr::normalize_literal(&probe, item);
            }
            BoundExpr::InList {
                expr: probe,
                list,
                negated,
            }
        }
        other => other,
    })
}

pub(crate) fn plan_query_with_column_usage<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {
    let logical = bind::bind_query(query, ctx, column_usage)?;
    let optimized = optimize::optimize_logical(logical);
    let physical = access_path::lower_query(optimized, ctx, column_usage)?;
    physical::build_query_executor(physical, ctx)
}

pub fn collect_planned(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    let planned = plan_query(query, ctx)?;
    if planned.deferred.is_some() {
        return Err(DbError::Internal(
            "sequence-carrying query reached the synchronous collector".into(),
        ));
    }
    collect(planned.exec)
}

/// Plan `query` and drain the pipeline. Sequence-carrying projections return
/// the pre-projection rows plus the deferred projection for the caller;
/// ordinary queries return final rows and no deferred work.
pub type MaybeDeferredRows = (Vec<ColumnMeta>, Vec<Row>, Option<DeferredProjection>);

pub fn collect_planned_maybe_deferred(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<MaybeDeferredRows, DbError> {
    let planned = plan_query(query, ctx)?;
    let schema = match &planned.deferred {
        Some(deferred) => deferred.schema.clone(),
        None => planned.exec.schema().to_vec(),
    };
    let (_, rows) = collect(planned.exec)?;
    Ok((schema, rows, planned.deferred))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct QueryColumnUsage {
    pub(crate) all_columns: bool,
    pub(crate) unqualified: HashSet<String>,
    pub(crate) qualified: HashSet<(String, String)>,
    /// References outside every join constraint (J1).
    pub(crate) output_unqualified: HashSet<String>,
    pub(crate) output_qualified: HashSet<(String, String)>,
}

/// Collect every column reference in the query before binding.
pub(crate) fn analyze_query_column_usage(
    query: &Query,
    dialect: trixdb_core::Dialect,
) -> QueryColumnUsage {
    let mut usage = QueryColumnUsage::default();
    if let SetExpr::Select(select) = query.body.as_ref() {
        usage.all_columns = select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        });
        let has_natural_join = select.from.iter().any(|table| {
            table.joins.iter().any(|join| {
                matches!(
                    join.join_operator,
                    JoinOperator::Join(JoinConstraint::Natural)
                        | JoinOperator::Inner(JoinConstraint::Natural)
                        | JoinOperator::Left(JoinConstraint::Natural)
                        | JoinOperator::LeftOuter(JoinConstraint::Natural)
                        | JoinOperator::Right(JoinConstraint::Natural)
                        | JoinOperator::RightOuter(JoinConstraint::Natural)
                        | JoinOperator::FullOuter(JoinConstraint::Natural)
                )
            })
        });
        if has_natural_join {
            usage.all_columns = true;
        }
        for table in &select.from {
            for join in &table.joins {
                let using = match &join.join_operator {
                    JoinOperator::Join(JoinConstraint::Using(columns))
                    | JoinOperator::Inner(JoinConstraint::Using(columns))
                    | JoinOperator::Left(JoinConstraint::Using(columns))
                    | JoinOperator::LeftOuter(JoinConstraint::Using(columns))
                    | JoinOperator::Right(JoinConstraint::Using(columns))
                    | JoinOperator::RightOuter(JoinConstraint::Using(columns))
                    | JoinOperator::FullOuter(JoinConstraint::Using(columns)) => columns.as_slice(),
                    _ => &[],
                };
                for column in using {
                    if let Some(part) = column.0.last() {
                        let text = match part {
                            sqlparser::ast::ObjectNamePart::Identifier(ident) => {
                                Some(normalize_ident(ident, dialect))
                            }
                            _ => None,
                        };
                        if let Some(text) = text {
                            usage.unqualified.insert(text);
                        } else {
                            usage.all_columns = true;
                        }
                    } else {
                        usage.all_columns = true;
                    }
                }
            }
        }
    }
    let _ = visit_expressions(query, |expr| {
        match expr {
            // ROWID lowers to the key columns, which this pass cannot see.
            Expr::Identifier(ident)
                if ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID") =>
            {
                usage.all_columns = true;
                usage.unqualified.insert(normalize_ident(ident, dialect));
            }
            Expr::Identifier(ident) => {
                usage.unqualified.insert(normalize_ident(ident, dialect));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = normalize_ident(
                    parts.last().expect("compound identifier len checked"),
                    dialect,
                );
                if column == "ROWID" {
                    usage.all_columns = true;
                }
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| normalize_ident(part, dialect))
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = normalize_ident(
                    qualifier_parts.last().expect("qualifier len checked"),
                    dialect,
                );
                usage.qualified.insert((full, column.clone()));
                usage.qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    let has_joins = matches!(query.body.as_ref(), SetExpr::Select(select) if select
        .from
        .iter()
        .any(|table| !table.joins.is_empty()));
    let mut blanked;
    let output_tree = if has_joins {
        blanked = query.clone();
        if let SetExpr::Select(select) = blanked.body.as_mut() {
            for table in &mut select.from {
                for join in &mut table.joins {
                    let blank = |operator: &mut JoinOperator| {
                        if let JoinOperator::Join(constraint)
                        | JoinOperator::Inner(constraint)
                        | JoinOperator::Left(constraint)
                        | JoinOperator::LeftOuter(constraint)
                        | JoinOperator::Right(constraint)
                        | JoinOperator::RightOuter(constraint)
                        | JoinOperator::FullOuter(constraint) = operator
                        {
                            *constraint =
                                JoinConstraint::On(Expr::Value(sqlparser::ast::ValueWithSpan {
                                    value: sqlparser::ast::Value::Boolean(true),
                                    span: sqlparser::tokenizer::Span::empty(),
                                }));
                        }
                    };
                    blank(&mut join.join_operator);
                }
            }
        }
        &blanked
    } else {
        query
    };
    let _ = visit_expressions(output_tree, |expr| {
        match expr {
            Expr::Identifier(ident) => {
                usage
                    .output_unqualified
                    .insert(normalize_ident(ident, dialect));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = normalize_ident(
                    parts.last().expect("compound identifier len checked"),
                    dialect,
                );
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| normalize_ident(part, dialect))
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = normalize_ident(
                    qualifier_parts.last().expect("qualifier len checked"),
                    dialect,
                );
                usage.output_qualified.insert((full, column.clone()));
                usage.output_qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    usage
}

/// Hidden key columns of function-based indexes are always read, because the
/// lowering that points expressions at them runs after usage analysis.
fn is_function_index_column(column: &crate::catalog::ColumnDef) -> bool {
    column.hidden && column.name.starts_with(crate::ddl::FUNCTION_INDEX_PREFIX)
}

pub(crate) fn output_reachability_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Vec<bool> {
    if usage.all_columns {
        return vec![true; table.columns.len()];
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.output_unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .output_qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>()
}

pub(crate) fn needed_columns_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Option<Vec<bool>> {
    if usage.all_columns {
        return None;
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    let needed = table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>();
    Some(needed)
}

pub fn object_name_parts(
    name: &sqlparser::ast::ObjectName,
    config: &SessionConfig,
) -> Result<Vec<String>, DbError> {
    object_name_parts_for_dialect(name, config.dialect)
}

pub fn object_name_parts_for_dialect(
    name: &sqlparser::ast::ObjectName,
    dialect: trixdb_core::Dialect,
) -> Result<Vec<String>, DbError> {
    let mut out = Vec::new();
    for part in &name.0 {
        let Some(ident) = part.as_ident() else {
            return Err(DbError::Unsupported(
                "dynamic object name parts are not supported".into(),
            ));
        };
        out.push(normalize_ident(ident, dialect));
    }
    Ok(out)
}

pub fn resolve_schema_name(parts: &[String], config: &SessionConfig) -> (String, String) {
    match parts {
        [name] => (config.schema.clone(), name.clone()),
        [schema, name] => (schema.clone(), name.clone()),
        _ => (
            config.schema.clone(),
            parts.last().cloned().unwrap_or_default(),
        ),
    }
}
