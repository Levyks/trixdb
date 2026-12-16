//! Physical access-path selection (`LogicalQuery -> PhysicalQuery`):
//! partition pruning, covering/index/PK scans, MergeJoin / IndexedNestedLoop /
//! HashJoin / NestedLoop selection, and Sort elimination.

use crate::CatalogScope;
use std::sync::Arc;

use trixdb_ir::BinaryOp;
use trixdb_core::{ColumnMeta, DataType, DbError, PartitionMeta};

use crate::catalog::{TableDef, scan_partitions_visible};
use crate::config::LanguageState;
use trixdb_ir::spec::JoinType;
use trixdb_ir::expr::SortKey;
use trixdb_ir::expr::{BoundExpr, child_exprs};
use trixdb_ir::Scope;
use trixdb_core::numeric::NumericDomain;
use trixdb_core::Domain;
use crate::rowstore::{AccessDecision, LazyScan, ScanOrderKey, UniqueKey};

use super::program::Frame;
use trixdb_planner::logical::{
    ConjunctId, LogicalConjunct, LogicalLockSpec, LogicalRightJoinCandidate, LogicalTableScan,
    RowLockWait,
};
use super::{LogicalPlan, LogicalQuery, LogicalSubqueryBatch};
use super::physical::{PhysicalPlan, PhysicalQuery, PhysicalScanSpec};
use super::subquery::build_subquery_evaluator;
use super::{
    PartitionScanTrace, QueryColumnUsage, ReadContext,
};

struct LoweredNode {
    plan: PhysicalPlan,
    enforced_conjuncts: Vec<ConjunctId>,
    scan_ordering: Option<(Vec<usize>, bool)>,
    scan_enforced_selection: bool,
}

pub(crate) fn lower_query(
    logical: &LogicalQuery,
    ctx: &ReadContext<'_, '_>,
    column_usage: &QueryColumnUsage,
    frame: &Frame<'_>,
) -> Result<PhysicalQuery, DbError> {
    let body = lower_node(&logical.body, ctx, column_usage, frame, false)?;
    let mut plan = if let Some(mut lock_spec) = logical.locks {
        if let Some(secs) = ctx.for_update.as_ref().and_then(|fu| fu.wait_secs) {
            lock_spec.wait = RowLockWait::Wait(std::time::Duration::from_secs(secs));
        }
        attach_for_update(body.plan, lock_spec)?
    } else {
        body.plan
    };
    let mut output_schema = logical.output_schema.clone();
    let output_width = output_schema.len();
    // A scalar subquery is typed only once lowering has planned it; until
    // then its column carries the unsized VARCHAR placeholder.
    for (column, lowered) in output_schema.iter_mut().zip(plan.output_schema()) {
        if column.data_type == (DataType::Varchar { max_len: None }) {
            column.data_type = lowered.data_type.clone();
        }
    }

    if logical.order_by.is_some() || logical.window.is_some() {
        let keys = match &logical.order_by {
            Some(keys) => frame.sort_keys(keys)?,
            None => Vec::new(),
        };
        let eliminate = logical.window.is_none()
            && (body.scan_ordering.as_ref().is_some_and(|(ordering, scan_desc)| {
                keys.len() <= ordering.len()
                    && keys.iter().enumerate().all(|(position, key)| {
                        key.desc == *scan_desc
                            && resolve_scan_position(&key.expr, &logical.projection, output_width)
                                == Some(ordering[position])
                    })
            }) || order_from_scan(
                &mut plan,
                &keys,
                &logical.projection,
                output_width,
                logical.limit.is_some(),
            ));
        if !eliminate {
            plan = PhysicalPlan::Sort {
                input: Box::new(plan),
                keys,
                window: logical.window,
                top: logical.limit.map(|limit| limit.saturating_add(logical.offset)),
                output_schema: output_schema.clone(),
            };
        }
    }

    if logical.carry_input_for_order {
        let strip_exprs = output_schema
            .iter()
            .enumerate()
            .map(|(index, column)| BoundExpr::Column {
                index,
                data_type: column.data_type.clone(),
                declared: String::new(),
            })
            .collect();
        plan = PhysicalPlan::Project {
            input: Box::new(plan),
            exprs: strip_exprs,
            schema: output_schema.clone(),
        };
    }

    if logical.limit.is_some() || logical.offset > 0 {
        plan = PhysicalPlan::Limit {
            input: Box::new(plan),
            limit: logical.limit.unwrap_or(u64::MAX),
            offset: logical.offset,
            output_schema: output_schema.clone(),
        };
    }

    let deferred_projection = logical
        .deferred_projection
        .as_ref()
        .map(|exprs| frame.exprs(exprs))
        .transpose()?;
    Ok(PhysicalQuery {
        plan,
        output_schema,
        deferred_projection,
    })
}

/// Ask the single base-table scan under a projection to yield `keys` order.
fn order_from_scan(
    plan: &mut PhysicalPlan,
    keys: &[SortKey],
    projection: &[BoundExpr],
    output_width: usize,
    limited: bool,
) -> bool {
    let Some(keys) = keys
        .iter()
        .map(|key| {
            Some(ScanOrderKey {
                column: resolve_scan_position(&key.expr, projection, output_width)?,
                desc: key.desc,
                nulls_first: key.nulls_first,
            })
        })
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let mut referenced = Vec::new();
    for expr in projection {
        trixdb_ir::expr::collect_expr_columns(expr, &mut referenced);
    }
    let mut node = plan;
    loop {
        match node {
            // Numbering rows nothing reads does not depend on their order.
            PhysicalPlan::Rownum { input, .. } => {
                let rownum = input.output_schema().len();
                if referenced.contains(&rownum) || keys.iter().any(|key| key.column == rownum) {
                    return false;
                }
                node = input;
            }
            PhysicalPlan::Project { input, .. }
            | PhysicalPlan::ProjectWithInputCarry { input, .. }
            | PhysicalPlan::Filter { input, .. }
            | PhysicalPlan::SemiJoin { input, .. }
            | PhysicalPlan::LookupJoin { left: input, .. } => node = input,
            PhysicalPlan::Scan(spec) => {
                let PhysicalScanSpec { scan, predicate, .. } = spec;
                return scan
                    .as_mut()
                    .is_some_and(|scan| scan.order_by(&keys, predicate.as_ref(), limited));
            }
            _ => return false,
        }
    }
}

fn is_single_scan_chain(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::Scan(_) | PhysicalPlan::EmptyVec { .. } => true,
        PhysicalPlan::Filter { input, .. }
        | PhysicalPlan::SemiJoin { input, .. }
        | PhysicalPlan::Rownum { input, .. }
        | PhysicalPlan::RownumFilter { input, .. } => is_single_scan_chain(input),
        _ => false,
    }
}

fn attach_for_update(
    plan: PhysicalPlan,
    spec: LogicalLockSpec,
) -> Result<PhysicalPlan, DbError> {
    match plan {
        PhysicalPlan::Project {
            input,
            exprs,
            schema,
        } => Ok(PhysicalPlan::Project {
            input: Box::new(attach_for_update(*input, spec)?),
            exprs,
            schema,
        }),
        PhysicalPlan::ProjectWithInputCarry {
            input,
            exprs,
            schema,
        } => Ok(PhysicalPlan::ProjectWithInputCarry {
            input: Box::new(attach_for_update(*input, spec)?),
            exprs,
            schema,
        }),
        other if is_single_scan_chain(&other) => {
            let output_schema = other.output_schema().to_vec();
            Ok(PhysicalPlan::ForUpdate {
                input: Box::new(other),
                mode: if spec.exclusive {
                    trixdb_storage::LockMode::Exclusive
                } else {
                    trixdb_storage::LockMode::Shared
                },
                wait: match spec.wait {
                    RowLockWait::Wait(limit) => trixdb_storage::LockWait::Wait(limit),
                    RowLockWait::NoWait => trixdb_storage::LockWait::NoWait,
                    RowLockWait::SkipLocked => trixdb_storage::LockWait::SkipLocked,
                },
                output_schema,
            })
        }
        _ => Err(DbError::Unsupported(
            "FOR UPDATE is only supported on single-table queries without joins, aggregates, DISTINCT, or set operations".into(),
        )),
    }
}

/// `count_only` marks the input of a lone `COUNT(*)`: a join reached through
/// selections then only has to produce its cardinality.
fn lower_node(
    node: &LogicalPlan,
    ctx: &ReadContext<'_, '_>,
    column_usage: &QueryColumnUsage,
    frame: &Frame<'_>,
    count_only: bool,
) -> Result<LoweredNode, DbError> {
    match node {
        LogicalPlan::Dual { output_schema } => Ok(LoweredNode {
            plan: PhysicalPlan::Dual {
                output_schema: output_schema.clone(),
            },
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
            scan_enforced_selection: false,
        }),
        LogicalPlan::Materialized {
            rows,
            output_schema,
        } => Ok(LoweredNode {
            plan: PhysicalPlan::Materialized {
                rows: Arc::clone(rows),
                schema: output_schema.clone(),
            },
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
            scan_enforced_selection: false,
        }),
        LogicalPlan::TableScan(scan) => lower_table_scan(scan, ctx, frame),
        LogicalPlan::SysRelScan(sys) => Ok(LoweredNode {
            plan: PhysicalPlan::SysRel {
                parts: sys.parts.clone(),
                columns: sys.columns.clone(),
            },
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
            scan_enforced_selection: false,
        }),
        LogicalPlan::Derived {
            query,
            output_schema: _,
        } => {
            let child_usage = super::QueryColumnUsage::default();
            let sub = lower_query(query, ctx, &child_usage, frame)?;
            Ok(LoweredNode {
                plan: sub.plan,
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::View(view) => {
            let view_ctx = ReadContext {
                txn: ctx.txn,
                frozen: ctx.frozen,
                catalog: ctx.catalog,
                config: &view.env,
                binds: ctx.binds,
                layout: ctx.layout,
                partition_trace: ctx.partition_trace,
                explain_only: ctx.explain_only,
                view_path: ctx.view_path,
                instr: ctx.instr.clone(),
                cancel: ctx.cancel.clone(),
                subquery_outer: None,
                outer_used_out: None,
                storage: ctx.storage.clone(),
                catalog_pin: ctx.catalog_pin.clone(),
                pending_stat_churn: ctx.pending_stat_churn,
                for_update: None,
                cte_rows: &[],
                // As at binding: a view body runs with its owner's rights.
                rights: ctx.rights.definer(&view.view.schema),
                slots: None,
            };
            let child_usage = super::QueryColumnUsage::default();
            let sub = lower_query(&view.query, &view_ctx, &child_usage, frame)?;
            Ok(LoweredNode {
                plan: sub.plan,
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::ConnectBy {
            input,
            condition,
            start_with,
            nocycle,
            has_prior,
            scan_width,
            extras,
            output_schema,
        } => {
            let child = lower_node(input, ctx, column_usage, frame, false)?;
            Ok(LoweredNode {
                plan: PhysicalPlan::ConnectBy {
                    input: Box::new(child.plan),
                    condition: frame.expr(condition)?,
                    start_with: frame.option(start_with)?,
                    nocycle: *nocycle,
                    has_prior: *has_prior,
                    scan_width: *scan_width,
                    extras: Box::new(frame.hierarchy(extras)?),
                    output_schema: output_schema.clone(),
                },
                enforced_conjuncts: child.enforced_conjuncts,
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::Join {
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
            right_candidate,
            propagate_enforced,
        } => {
            let right_candidate = right_candidate
                .as_ref()
                .map(|candidate| {
                    let mut candidate = candidate.clone();
                    candidate.constraint_on = frame.option(&candidate.constraint_on)?;
                    candidate.count_only |= count_only;
                    Ok::<_, DbError>(candidate)
                })
                .transpose()?;
            lower_join(
                left,
                right,
                *join_type,
                frame.option(predicate)?,
                coalesce_pairs,
                *left_width,
                *right_width,
                left_scope,
                merged_scope,
                output_schema,
                right_candidate,
                *propagate_enforced,
                ctx,
                column_usage,
                frame,
            )
        }
        LogicalPlan::Selection {
            input,
            scope,
            direct_filter,
            post_conjuncts,
            subqueries,
            has_rownum,
        } => {
            let child = lower_node(input, ctx, column_usage, frame, count_only)?;
            // A filter the frame's values made trivially true is no filter.
            let is_true = |expr: &BoundExpr| {
                matches!(expr, BoundExpr::Literal(trixdb_core::Value::Bool(true)))
            };
            let direct_filter = frame.option(direct_filter)?.filter(|expr| !is_true(expr));
            let mut post_conjuncts = post_conjuncts
                .iter()
                .map(|conjunct| {
                    Ok(LogicalConjunct {
                        id: conjunct.id,
                        expr: frame.expr(&conjunct.expr)?,
                    })
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            post_conjuncts.retain(|conjunct| !is_true(&conjunct.expr));
            // `EXISTS` / `IN` conjuncts that can become semi-joins leave the
            // ordinary predicate.
            let mut semi_joins = Vec::new();
            if let Some(LogicalSubqueryBatch { captures }) = subqueries
                && !ctx.explain_only
                && ctx.subquery_outer.is_none()
            {
                let mut plans = Vec::new();
                post_conjuncts.retain(|conjunct| {
                    match super::semijoin::decorrelate(&conjunct.expr, captures, ctx) {
                        Some(plan) => {
                            plans.push((conjunct.expr.clone(), plan));
                            false
                        }
                        None => true,
                    }
                });
                if !plans.is_empty() {
                    let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
                    for (conjunct, plan) in plans {
                        let fallback = trixdb_ir::expr::rewrite_scalar_subqueries_lazy(
                            &conjunct,
                            &slot_types,
                            &evaluator,
                        )?;
                        let inner = match &plan.program {
                            Some(program) => program.lower(ctx, frame)?.plan,
                            None => {
                                let logical =
                                    super::bind::bind_query(&plan.query, ctx, &plan.usage)?;
                                let logical = trixdb_planner::simplify::optimize_logical(logical);
                                lower_query(&logical, ctx, &plan.usage, frame)?.plan
                            }
                        };
                        semi_joins.push((inner, plan, fallback));
                    }
                }
            }
            let predicate = if child.scan_enforced_selection {
                None
            } else if direct_filter.is_some() {
                direct_filter
            } else if !post_conjuncts.is_empty() {
                let remaining =
                    drop_bound_enforced_conjuncts(post_conjuncts, &child.enforced_conjuncts);
                match (remaining, subqueries) {
                    (Some(predicate), Some(LogicalSubqueryBatch { captures })) => {
                        let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
                        Some(trixdb_ir::expr::rewrite_scalar_subqueries_lazy(
                            &predicate,
                            &slot_types,
                            &evaluator,
                        )?)
                    }
                    (remaining, _) => remaining,
                }
            } else {
                None
            };

            let (ordinary_predicate, rownum_predicate) = predicate
                .map(|predicate| split_rownum_predicate(predicate, &scope))
                .unwrap_or((None, None));

            let mut plan = child.plan;
            let ordinary_predicate =
                ordinary_predicate.and_then(|pred| push_into_joins(&mut plan, pred));
            if let Some(pred) = ordinary_predicate {
                let schema = plan.output_schema().to_vec();
                plan = PhysicalPlan::Filter {
                    input: Box::new(plan),
                    predicate: pred,
                    output_schema: schema,
                };
            }
            for (inner, semi, fallback) in semi_joins {
                let output_schema = plan.output_schema().to_vec();
                plan = PhysicalPlan::SemiJoin {
                    input: Box::new(plan),
                    inner: Box::new(inner),
                    probes: semi.probes.clone(),
                    types: semi.types.clone(),
                    negated: semi.negated,
                    needle: semi.needle,
                    fallback,
                    eager: if semi.indexed { SEMI_JOIN_EAGER_ROWS } else { 0 },
                    output_schema,
                };
            }
            if *has_rownum {
                let mut schema = plan.output_schema().to_vec();
                schema.push(ColumnMeta::new(
                    "ROWNUM".to_string(),
                    DataType::Int64,
                    false,
                ));
                plan = if let Some(pred) = rownum_predicate {
                    PhysicalPlan::RownumFilter {
                        input: Box::new(plan),
                        predicate: pred,
                        output_schema: schema,
                    }
                } else {
                    PhysicalPlan::Rownum {
                        input: Box::new(plan),
                        output_schema: schema,
                    }
                };
            }
            Ok(LoweredNode {
                plan,
                enforced_conjuncts: child.enforced_conjuncts,
                scan_ordering: child.scan_ordering,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::Aggregate {
            input,
            input_width,
            group_exprs,
            specs,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => {
            let lone_count = group_exprs.is_empty()
                && matches!(specs.as_slice(), [spec] if spec.func == trixdb_ir::expr::AggregateFunc::Count
                    && spec.arg.is_none()
                    && !spec.distinct);
            let child = lower_node(input, ctx, column_usage, frame, lone_count)?;
            Ok(LoweredNode {
                plan: PhysicalPlan::HashAggregate {
                    input: Box::new(child.plan),
                    input_width: *input_width,
                    group_exprs: frame.exprs(group_exprs)?,
                    specs: specs
                        .iter()
                        .map(|spec| frame.aggregate(spec))
                        .collect::<Result<Vec<_>, _>>()?,
                    output_exprs: frame.exprs(output_exprs)?,
                    having: frame.option(having)?,
                    physical_schema: physical_schema.clone(),
                    carry_input_for_order: *carry_input_for_order,
                },
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::Project {
            input,
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        } => {
            let child = lower_node(input, ctx, column_usage, frame, false)?;
            let mut exprs = frame.exprs(exprs)?;
            let mut physical_schema = physical_schema.clone();
            if let Some(LogicalSubqueryBatch { captures }) = subqueries {
                let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
                exprs = exprs
                    .iter()
                    .map(|expr| {
                        trixdb_ir::expr::rewrite_scalar_subqueries_lazy(expr, &slot_types, &evaluator)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                for (column, expr) in physical_schema.iter_mut().zip(&exprs) {
                    if matches!(expr, BoundExpr::ScalarSubqueryEval { .. }) {
                        column.data_type = expr.data_type();
                    }
                }
            }
            let plan = if *carry_input_for_order {
                PhysicalPlan::ProjectWithInputCarry {
                    input: Box::new(child.plan),
                    exprs,
                    schema: physical_schema,
                }
            } else {
                PhysicalPlan::Project {
                    input: Box::new(child.plan),
                    exprs,
                    schema: physical_schema,
                }
            };
            Ok(LoweredNode {
                plan,
                enforced_conjuncts: Vec::new(),
                scan_ordering: child.scan_ordering,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::Window {
            input,
            specs,
            output_schema,
        } => {
            let child = lower_node(input, ctx, column_usage, frame, false)?;
            Ok(LoweredNode {
                plan: PhysicalPlan::Window {
                    input: Box::new(child.plan),
                    specs: specs
                        .iter()
                        .map(|spec| frame.window(spec))
                        .collect::<Result<Vec<_>, _>>()?,
                    output_schema: output_schema.clone(),
                },
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => {
            let child = lower_node(input, ctx, column_usage, frame, false)?;
            Ok(LoweredNode {
                plan: PhysicalPlan::Distinct {
                    input: Box::new(child.plan),
                    width: *width,
                    output_schema: output_schema.clone(),
                },
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
        LogicalPlan::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => {
            let l = lower_node(left, ctx, column_usage, frame, false)?;
            let r = lower_node(right, ctx, column_usage, frame, false)?;
            Ok(LoweredNode {
                plan: PhysicalPlan::SetOp {
                    left: Box::new(l.plan),
                    right: Box::new(r.plan),
                    op: *op,
                    left_coercions: left_coercions.clone(),
                    right_coercions: right_coercions.clone(),
                    output_schema: output_schema.clone(),
                },
                enforced_conjuncts: Vec::new(),
                scan_ordering: None,
                scan_enforced_selection: false,
            })
        }
    }
}

fn lower_table_scan(
    scan: &LogicalTableScan,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<LoweredNode, DbError> {
    let bound_predicate = frame.option(&scan.scan_predicate)?;
    let scan_predicate = bound_predicate.as_ref();
    let partition_list: Vec<PartitionMeta> = crate::rowstore::partitions_for_scan_controlled(
        ctx.txn,
        ctx.catalog,
        &scan.table,
        scan_predicate,
        ctx.instr.as_deref(),
    )?;
    if let Some(trace) = ctx.partition_trace {
        let total_partitions = if scan.table.partition.is_some() {
            scan_partitions_visible(ctx.txn, ctx.catalog, scan.table.id)?.len()
        } else {
            1
        };
        trace
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(PartitionScanTrace {
                schema: scan.table.schema.clone(),
                table: scan.table.name.clone(),
                selected_partition_ids: partition_list.iter().map(|p| p.id).collect(),
                selected_partition_names: partition_list.iter().map(|p| p.name.clone()).collect(),
                selected_partitions: partition_list.len(),
                total_partitions,
            });
    }

    let scan_enforced_selection = scan.owns_selection
        && scan_predicate.is_some_and(|pred| {
            crate::rowstore::scan_exactly_enforces(pred, &scan.table, ctx.instr.as_deref())
        });

    let mut lazy_scan = None;
    if !ctx.explain_only {
        lazy_scan = Some(LazyScan::with_direction(
            Arc::clone(ctx.frozen),
            Arc::clone(&scan.table),
            partition_list.clone(),
            scan_predicate,
            scan.needed_columns.clone(),
            ctx.instr.clone(),
            scan.desc_order_hint,
        ));
    }

    let has_lazy_scan = lazy_scan.is_some();
    let row_order_access = lazy_scan
        .as_ref()
        .is_some_and(|s| s.produces_row_order());
    let scan_desc = lazy_scan.as_ref().is_some_and(|s| s.is_desc());
    let pk_order_proof = lazy_scan
        .as_ref()
        .and_then(|s| s.equality_pk_ordering())
        .or_else(|| {
            let force_base = ctx
                .instr
                .as_ref()
                .is_some_and(|instr| instr.controls.force_base_scan);
            let access = crate::rowstore::decide_access(&scan.table, scan_predicate, force_base);
            crate::rowstore::equality_pk_ordering_of(&access, &scan.table)
        });

    let arrives_in_access_order = has_lazy_scan || pk_order_proof.is_some();
    let scan_ordering = if arrives_in_access_order
        && (row_order_access || pk_order_proof.is_some())
        && partition_list.len() == 1
        && !scan.table.primary_key.is_empty()
        && scan
            .table
            .primary_key
            .iter()
            .all(|position| !scan.table.columns[*position].nullable)
    {
        Some((scan.table.primary_key.clone(), scan_desc))
    } else {
        None
    };

    let enforced_conjuncts = scan
        .pushed_conjunct
        .filter(|_| {
            !scan.owns_selection
                && scan_predicate.is_some_and(|predicate| {
                    crate::rowstore::scan_exactly_enforces(
                        predicate,
                        &scan.table,
                        ctx.instr.as_deref(),
                    )
                })
        })
        .into_iter()
        .collect::<Vec<_>>();

    let plan = if let Some(lazy) = lazy_scan {
        PhysicalPlan::Scan(PhysicalScanSpec {
            scan: Some(lazy),
            schema: scan.scan_schema.clone(),
            predicate: bound_predicate,
        })
    } else {
        PhysicalPlan::EmptyVec {
            schema: scan.scan_schema.clone(),
        }
    };

    Ok(LoweredNode {
        plan,
        enforced_conjuncts,
        scan_ordering,
        scan_enforced_selection,
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_join(
    left: &LogicalPlan,
    right: &LogicalPlan,
    join_type: JoinType,
    predicate: Option<BoundExpr>,
    coalesce_pairs: &[(usize, usize)],
    left_width: usize,
    right_width: usize,
    left_scope: &Scope,
    merged_scope: &Scope,
    output_schema: &[ColumnMeta],
    right_candidate: Option<LogicalRightJoinCandidate>,
    propagate_enforced: bool,
    ctx: &ReadContext<'_, '_>,
    column_usage: &QueryColumnUsage,
    frame: &Frame<'_>,
) -> Result<LoweredNode, DbError> {
    let outer_estimate = super::cost::estimate_outer(left, ctx, frame);
    let l = lower_node(left, ctx, column_usage, frame, false)?;

    if !propagate_enforced
        && let Some(cand) = right_candidate.as_ref()
    {
        if let Some(plan) = check_merge_join(&l.scan_ordering, left_scope, join_type, cand, ctx)? {
            let partitions = crate::rowstore::partitions_for_scan_controlled(
                ctx.txn,
                ctx.catalog,
                &plan.table,
                None,
                ctx.instr.as_deref(),
            )?;
            if partitions.len() != 1 {
                return Err(DbError::Unsupported(
                    "forced merge join rejected: right table scan spans partitions".into(),
                ));
            }
            let right_key = plan.right_keys[0];
            let left_key = plan.left_keys[0];
            let index = plan
                .table
                .physical_indexes()
                .find(|index| {
                    index
                        .columns
                        .first()
                        .is_some_and(|column| column.column_idx == right_key && !column.desc)
                })
                .expect("merge eligibility proved the key index")
                .clone();
            let index_columns = index
                .columns
                .iter()
                .map(|column| {
                    (
                        plan.table.columns[column.column_idx].data_type.clone(),
                        column.desc,
                    )
                })
                .collect::<Vec<_>>();
            let start = trixdb_storage::key_codec::index_prefix(plan.table.id, index.id);
            let end = trixdb_storage::key_codec::prefix_successor(&start)
                .unwrap_or_else(|| trixdb_storage::key_codec::row_prefix_end(plan.table.id));
            let (needed_columns, output_reachable) = right_columns(right, &plan.table);
            let scan = LazyScan::with_covering_layout(
                Arc::clone(ctx.frozen),
                Arc::clone(&plan.table),
                partitions,
                AccessDecision::IndexRange {
                    index,
                    start,
                    end,
                    index_columns,
                },
                needed_columns,
                ctx.instr.clone(),
                Some(output_reachable),
                None,
            );
            let right_scope = plan.table.scope(Some(plan.qualifier.clone()));
            let right_schema = right_scope.column_meta(true);
            let right_plan = PhysicalPlan::Scan(PhysicalScanSpec {
                scan: Some(scan),
                schema: right_schema,
                predicate: None,
            });
            let left_domain = Domain::from_data_type(&left_scope.columns[left_key].data_type)?;
            let right_domain =
                Domain::from_data_type(&plan.table.columns[right_key].data_type)?;
            let domain = Domain::join_comparison(&left_domain, &right_domain)
                .and_then(|domain| domain.comparison_numeric())
                .expect("merge eligibility proved a numeric domain");
            let schema = merged_scope.column_meta(true);
            return Ok(LoweredNode {
                plan: PhysicalPlan::MergeJoin {
                    left: Box::new(l.plan),
                    right: Box::new(right_plan),
                    left_key,
                    right_key,
                    domain,
                    residual: plan.residual,
                    schema,
                },
                enforced_conjuncts: l.enforced_conjuncts,
                scan_ordering: None,
                scan_enforced_selection: false,
            });
        }

        if coalesce_pairs.is_empty()
            && let Some(lookup) = check_unique_lookup(left_scope, join_type, cand, ctx)
        {
            let partitions = crate::rowstore::partitions_for_scan_controlled(
                ctx.txn,
                ctx.catalog,
                &lookup.table,
                None,
                ctx.instr.as_deref(),
            )?;
            if let [partition] = partitions.as_slice() {
                if let Some(instr) = &ctx.instr {
                    instr.stats.count(&instr.stats.join_lookup_scans, 1);
                }
                let (needed_columns, _) = right_columns(right, &lookup.table);
                return Ok(LoweredNode {
                    plan: PhysicalPlan::LookupJoin {
                        left: Box::new(l.plan),
                        table: lookup.table,
                        partition: partition.id,
                        key: lookup.key,
                        left_keys: lookup.left_keys,
                        residual: lookup.residual,
                        keep_unmatched: join_type == JoinType::Left,
                        needed_columns,
                        inner_filter: None,
                        schema: merged_scope.column_meta(true),
                    },
                    enforced_conjuncts: l.enforced_conjuncts,
                    // Outer rows come out in the order they went in.
                    scan_ordering: l.scan_ordering,
                    scan_enforced_selection: false,
                });
            }
        }

        let indexed = check_indexed_nested_loop(left_scope, join_type, cand, ctx).filter(|plan| {
            let hash = !cand.count_only
                && outer_estimate.as_ref().is_some_and(|outer| {
                    super::cost::prefer_hash(
                        outer,
                        plan.left_keys[0],
                        &plan.table,
                        plan.right_keys[0],
                        ctx,
                    )
                });
            if hash && let Some(instr) = &ctx.instr {
                instr.stats.count(&instr.stats.cost_hash_joins, 1);
            }
            !hash
        });
        if let Some(plan) = indexed {
            if let Some(instr) = &ctx.instr {
                instr.stats.count(&instr.stats.join_lookup_scans, 1);
            }
            let partitions = crate::rowstore::partitions_for_scan_controlled(
                ctx.txn,
                ctx.catalog,
                &plan.table,
                None,
                ctx.instr.as_deref(),
            )?;
            let (needed_columns, output_reachable) = right_columns(right, &plan.table);
            let left_key_types: Vec<DataType> = plan
                .left_keys
                .iter()
                .map(|index| left_scope.columns[*index].data_type.clone())
                .collect();
            let schema = merged_scope.column_meta(true);
            return Ok(LoweredNode {
                plan: PhysicalPlan::IndexedNestedLoop {
                    left: Box::new(l.plan),
                    table: plan.table,
                    partitions,
                    left_keys: plan.left_keys,
                    right_keys: plan.right_keys,
                    residual: plan.residual,
                    schema,
                    needed_columns,
                    left_key_types,
                    output_reachable,
                },
                enforced_conjuncts: l.enforced_conjuncts,
                scan_ordering: None,
                scan_enforced_selection: false,
            });
        }
    }

    let r = lower_node(right, ctx, column_usage, frame, false)?;
    let hash_join = if join_type == JoinType::Cross {
        None
    } else {
        predicate
            .as_ref()
            .and_then(|pred| extract_hash_join(pred, left_width))
    };
    let joined_schema = merged_scope.column_meta(true);
    let mut plan = if let Some((left_keys, right_keys, residual)) = hash_join {
        PhysicalPlan::HashJoin {
            left: Box::new(l.plan),
            right: Box::new(r.plan),
            join_type,
            left_keys,
            right_keys,
            residual,
            schema: joined_schema.clone(),
        }
    } else {
        PhysicalPlan::NestedLoopJoin {
            left: Box::new(l.plan),
            right: Box::new(r.plan),
            join_type,
            predicate,
            schema: joined_schema.clone(),
        }
    };
    if !coalesce_pairs.is_empty() {
        plan = PhysicalPlan::UsingCoalesce {
            input: Box::new(plan),
            coalesce_pairs: coalesce_pairs.to_vec(),
            raw_width: joined_schema.len(),
            physical_width: left_width + right_width,
            output_schema: output_schema.to_vec(),
        };
    }
    let mut enforced_conjuncts = l.enforced_conjuncts;
    if propagate_enforced {
        enforced_conjuncts.extend(r.enforced_conjuncts);
    }
    Ok(LoweredNode {
        plan,
        enforced_conjuncts,
        scan_ordering: None,
        scan_enforced_selection: false,
    })
}

/// The columns a join must decode from its right table, and those that can
/// reach the output. Binding decided both with the query that names the table,
/// which for a view or derived table is not the statement's own text.
fn right_columns(right: &LogicalPlan, table: &TableDef) -> (Option<Vec<bool>>, Vec<bool>) {
    match right {
        LogicalPlan::TableScan(scan) if scan.table.id == table.id => {
            (scan.needed_columns.clone(), scan.output_reachable.clone())
        }
        _ => (None, vec![true; table.columns.len()]),
    }
}

struct SelectedRightJoinPlan {
    table: Arc<TableDef>,
    qualifier: String,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    residual: Option<BoundExpr>,
}

fn check_merge_join(
    left_ordering: &Option<(Vec<usize>, bool)>,
    left_scope: &Scope,
    join_type: JoinType,
    cand: &LogicalRightJoinCandidate,
    ctx: &ReadContext<'_, '_>,
) -> Result<Option<SelectedRightJoinPlan>, DbError> {
    let forced = ctx
        .instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_merge_join);
    if !forced {
        return Ok(None);
    }
    let reject = |reason: &str| -> Result<Option<SelectedRightJoinPlan>, DbError> {
        Err(DbError::Unsupported(format!(
            "forced merge join rejected: {reason}"
        )))
    };
    if join_type != JoinType::Inner || ctx.explain_only {
        return reject("merge join supports inner joins only");
    }
    if let Some(reason) = cand.reject_reason {
        return reject(reason);
    }
    let Some(table) = cand.table.clone() else {
        return reject("merge right table not found");
    };
    let Some(bound) = cand.constraint_on.as_ref() else {
        return reject("merge join requires an ON equality constraint");
    };
    let left_width = left_scope.columns.len();
    let Some((left_keys, right_keys, residual)) = extract_hash_join(bound, left_width) else {
        return reject("no equality join keys");
    };
    if left_keys.len() != 1 {
        return reject("merge v1 requires exactly one equality key pair");
    }
    let left_key = left_keys[0];
    let right_key = right_keys[0];
    let ordered_unique = left_ordering
        .as_ref()
        .is_some_and(|(ordering, desc)| !desc && ordering.len() == 1 && ordering[0] == left_key);
    if !ordered_unique {
        return reject("left input is not proven ascending-unique by the join key");
    }
    let left_type = &left_scope.columns[left_key].data_type;
    let right_type = &table.columns[right_key].data_type;
    if !lookup_types_exactly_compatible(left_type, right_type) {
        return reject("join key types are not exactly compatible");
    }
    let Ok(left_domain) = Domain::from_data_type(left_type) else {
        return reject("invalid left join key domain");
    };
    let Ok(right_domain) = Domain::from_data_type(right_type) else {
        return reject("invalid right join key domain");
    };
    let domain = Domain::join_comparison(&left_domain, &right_domain)
        .and_then(|domain| domain.comparison_numeric());
    if !matches!(domain, Some(NumericDomain::Int | NumericDomain::Decimal)) {
        return reject("merge v1 requires exact integer or decimal key domains");
    }
    let has_key_index = table.physical_indexes().any(|index| {
        index
            .columns
            .first()
            .is_some_and(|column| column.column_idx == right_key && !column.desc)
    });
    if !has_key_index {
        return reject("right table has no ascending index led by the join key");
    }
    Ok(Some(SelectedRightJoinPlan {
        table,
        qualifier: cand.qualifier.clone(),
        left_keys,
        right_keys,
        residual,
    }))
}

struct UniqueLookupPlan {
    table: Arc<TableDef>,
    key: UniqueKey,
    left_keys: Vec<usize>,
    residual: Option<BoundExpr>,
}

/// An inner or left join whose equalities cover the whole primary key or a
/// whole unique index of the right table, so each outer row has at most one
/// match.
fn check_unique_lookup(
    left_scope: &Scope,
    join_type: JoinType,
    cand: &LogicalRightJoinCandidate,
    ctx: &ReadContext<'_, '_>,
) -> Option<UniqueLookupPlan> {
    if !matches!(join_type, JoinType::Inner | JoinType::Left)
        || ctx.explain_only
        || cand.unsupported_syntax
        || cand.count_only
    {
        return None;
    }
    if ctx.instr.as_ref().is_some_and(|instr| {
        instr.controls.disable_join_lookup
            || instr.controls.force_merge_join
            || instr.controls.force_base_scan
    }) {
        return None;
    }
    let table = cand.table.clone()?;
    if table.partition.is_some() {
        return None;
    }
    let bound = cand.constraint_on.as_ref()?;
    let left_width = left_scope.columns.len();
    let (left_keys, right_keys, mut residual) = extract_hash_join(bound, left_width)?;
    let pair_for = |column: usize| {
        right_keys.iter().zip(&left_keys).position(|(right, left)| {
            *right == column
                && lookup_types_exactly_compatible(
                    &left_scope.columns[*left].data_type,
                    &table.columns[column].data_type,
                )
        })
    };
    let pairs_for = |columns: Vec<usize>| {
        (!columns.is_empty())
            .then(|| columns.into_iter().map(pair_for).collect::<Option<Vec<_>>>())
            .flatten()
    };
    let (key, pairs) = match pairs_for(table.primary_key.clone()) {
        Some(pairs) => (UniqueKey::Primary, pairs),
        None => table
            .physical_indexes()
            .filter(|index| index.unique)
            .find_map(|index| {
                let columns = index.columns.iter().map(|c| c.column_idx).collect();
                Some((UniqueKey::Index(index.clone()), pairs_for(columns)?))
            })?,
    };
    // Equalities the key does not use still have to hold.
    for (pair, (left, right)) in left_keys.iter().zip(&right_keys).enumerate() {
        if !pairs.contains(&pair) {
            let equality = BoundExpr::Binary {
                left: Box::new(BoundExpr::Column {
                    index: *left,
                    data_type: left_scope.columns[*left].data_type.clone(),
                    declared: left_scope.columns[*left].declared.clone(),
                }),
                op: BinaryOp::Eq,
                right: Box::new(BoundExpr::Column {
                    index: left_width + right,
                    data_type: table.columns[*right].data_type.clone(),
                    declared: table.columns[*right].declared.clone(),
                }),
            };
            residual = combine_and(residual, Some(equality));
        }
    }
    Some(UniqueLookupPlan {
        left_keys: pairs.iter().map(|pair| left_keys[*pair]).collect(),
        table,
        key,
        residual,
    })
}

/// Move the conjuncts of a WHERE predicate that read one join input only down
/// to that input, returning what has to stay above.
fn push_into_joins(plan: &mut PhysicalPlan, predicate: BoundExpr) -> Option<BoundExpr> {
    let mut conjuncts = Vec::new();
    collect_conjuncts(&predicate, &mut conjuncts);
    let mut remaining = None;
    for conjunct in conjuncts {
        if !(cannot_fail(conjunct) && push_conjunct(plan, conjunct)) {
            remaining = combine_and(remaining, Some(conjunct.clone()));
        }
    }
    remaining
}

/// Whether evaluating a predicate on rows the join would have discarded can
/// never raise: comparisons of same-typed columns and literals only.
fn cannot_fail(expr: &BoundExpr) -> bool {
    let operand = |expr: &BoundExpr| {
        matches!(expr, BoundExpr::Column { .. } | BoundExpr::Literal(_))
    };
    let comparable = |a: &BoundExpr, b: &BoundExpr| {
        operand(a) && operand(b) && hash_join_types_compatible(&a.data_type(), &b.data_type())
    };
    match expr {
        BoundExpr::Binary { left, op, right } => match op {
            BinaryOp::And | BinaryOp::Or => cannot_fail(left) && cannot_fail(right),
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq => comparable(left, right),
            _ => false,
        },
        BoundExpr::IsNull { expr, .. } => operand(expr),
        BoundExpr::Between {
            expr, low, high, ..
        } => comparable(expr, low) && comparable(expr, high),
        BoundExpr::InList { expr, list, .. } => list.iter().all(|item| comparable(expr, item)),
        _ => false,
    }
}

/// Push one conjunct below the topmost join of `plan`, if it reads only one
/// side and filtering that side first cannot change the join's result.
fn push_conjunct(plan: &mut PhysicalPlan, conjunct: &BoundExpr) -> bool {
    let mut columns = Vec::new();
    trixdb_ir::expr::collect_expr_columns(conjunct, &mut columns);
    let (Some(first), Some(last)) = (
        columns.iter().copied().min(),
        columns.iter().copied().max(),
    ) else {
        return false;
    };
    match plan {
        PhysicalPlan::Filter { input, .. } => push_conjunct(input, conjunct),
        PhysicalPlan::LookupJoin {
            left,
            table,
            keep_unmatched,
            inner_filter,
            ..
        } => {
            let width = left.output_schema().len();
            if last < width {
                push_into_input(left, conjunct.clone());
                true
            } else if first >= width && !*keep_unmatched && last < width + table.columns.len() {
                let Some(shifted) = unshift_columns(conjunct.clone(), width) else {
                    return false;
                };
                *inner_filter = combine_and(inner_filter.take(), Some(shifted));
                true
            } else {
                false
            }
        }
        PhysicalPlan::IndexedNestedLoop { left, .. } | PhysicalPlan::MergeJoin { left, .. } => {
            let inside = last < left.output_schema().len();
            if inside {
                push_into_input(left, conjunct.clone());
            }
            inside
        }
        PhysicalPlan::HashJoin {
            left,
            right,
            join_type,
            ..
        }
        | PhysicalPlan::NestedLoopJoin {
            left,
            right,
            join_type,
            ..
        } => {
            let width = left.output_schema().len();
            let inner = matches!(join_type, JoinType::Inner | JoinType::Cross);
            if last < width && (inner || *join_type == JoinType::Left) {
                push_into_input(left, conjunct.clone());
                true
            } else if first >= width && inner && last < width + right.output_schema().len() {
                let Some(shifted) = unshift_columns(conjunct.clone(), width) else {
                    return false;
                };
                push_into_input(right, shifted);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Filter a join input by `conjunct`, as far down as it can go.
fn push_into_input(plan: &mut PhysicalPlan, conjunct: BoundExpr) {
    if push_conjunct(plan, &conjunct) {
        return;
    }
    if let PhysicalPlan::Filter { predicate, .. } = plan {
        let existing = std::mem::replace(predicate, conjunct.clone());
        *predicate = BoundExpr::Binary {
            left: Box::new(existing),
            op: BinaryOp::And,
            right: Box::new(conjunct),
        };
        return;
    }
    let output_schema = plan.output_schema().to_vec();
    let input = std::mem::replace(
        plan,
        PhysicalPlan::EmptyVec { schema: Vec::new() },
    );
    *plan = PhysicalPlan::Filter {
        input: Box::new(input),
        predicate: conjunct,
        output_schema,
    };
}

/// Rebind columns of a joined row to the right input's own row.
fn unshift_columns(expr: BoundExpr, width: usize) -> Option<BoundExpr> {
    if let BoundExpr::Column {
        index,
        data_type,
        declared,
    } = expr
    {
        return Some(BoundExpr::Column {
            index: index.checked_sub(width)?,
            data_type,
            declared,
        });
    }
    trixdb_ir::expr::map_bound_children(expr, |child| {
        unshift_columns(child, width)
            .ok_or_else(|| DbError::Internal("predicate crosses join inputs".into()))
    })
    .ok()
}

fn check_indexed_nested_loop(
    left_scope: &Scope,
    join_type: JoinType,
    cand: &LogicalRightJoinCandidate,
    ctx: &ReadContext<'_, '_>,
) -> Option<SelectedRightJoinPlan> {
    if join_type != JoinType::Inner || ctx.explain_only {
        return None;
    }
    if ctx
        .instr
        .as_ref()
        .is_some_and(|instr| instr.controls.disable_join_lookup)
    {
        return None;
    }
    if cand.unsupported_syntax {
        return None;
    }
    let table = cand.table.clone()?;
    if table.partition.is_some() {
        return None;
    }
    let bound = cand.constraint_on.as_ref()?;
    let left_width = left_scope.columns.len();
    let (left_keys, right_keys, residual) = extract_hash_join(bound, left_width)?;
    if left_keys.is_empty() {
        return None;
    }
    let mut any_indexed = false;
    for (left_key, right_key) in left_keys.iter().zip(&right_keys) {
        if !hash_join_types_compatible(
            &left_scope.columns[*left_key].data_type,
            &table.columns[*right_key].data_type,
        ) {
            return None;
        }
        if ordered_lookup_access(&table, *right_key)
            && lookup_types_exactly_compatible(
                &left_scope.columns[*left_key].data_type,
                &table.columns[*right_key].data_type,
            )
        {
            any_indexed = true;
        }
    }
    if !any_indexed {
        return None;
    }
    Some(SelectedRightJoinPlan {
        table,
        qualifier: cand.qualifier.clone(),
        left_keys,
        right_keys,
        residual,
    })
}

/// Outer rows a semi-join answers with per-row index probes before reading the
/// whole inner side.
const SEMI_JOIN_EAGER_ROWS: u64 = 16;

pub(super) fn lookup_types_exactly_compatible(left: &DataType, right: &DataType) -> bool {
    let exact_numeric = |ty: &DataType| matches!(ty, DataType::Int64 | DataType::Decimal { .. });
    if exact_numeric(left) && exact_numeric(right) {
        return true;
    }
    matches!(
        (left, right),
        (DataType::Float64, DataType::Float64)
            | (DataType::Varchar { .. }, DataType::Varchar { .. })
            | (DataType::Timestamp { .. }, DataType::Timestamp { .. })
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp { .. }, DataType::Date)
            | (DataType::Date, DataType::Timestamp { .. })
            | (DataType::Bytes, DataType::Bytes)
            | (DataType::Bool, DataType::Bool)
    )
}

fn ordered_lookup_access(table: &TableDef, column_idx: usize) -> bool {
    table.primary_key.first().copied() == Some(column_idx)
        || table.physical_indexes().any(|index| {
            index
                .columns
                .first()
                .is_some_and(|column| column.column_idx == column_idx)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinColumnSide {
    Left(usize),
    Right(usize),
}

fn join_column_side(expr: &BoundExpr, left_width: usize) -> Option<(JoinColumnSide, &DataType)> {
    let BoundExpr::Column { index, data_type, .. } = expr else {
        return None;
    };
    if *index < left_width {
        Some((JoinColumnSide::Left(*index), data_type))
    } else {
        Some((JoinColumnSide::Right(*index - left_width), data_type))
    }
}

fn hash_join_types_compatible(left: &DataType, right: &DataType) -> bool {
    fn numeric(data_type: &DataType) -> bool {
        matches!(
            data_type,
            DataType::Decimal { .. } | DataType::Int64 | DataType::Float64
        )
    }
    if numeric(left) && numeric(right) {
        return true;
    }
    matches!(
        (left, right),
        (DataType::Varchar { .. }, DataType::Varchar { .. })
            | (DataType::Timestamp { .. }, DataType::Timestamp { .. })
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp { .. }, DataType::Date)
            | (DataType::Date, DataType::Timestamp { .. })
            | (DataType::Bytes, DataType::Bytes)
            | (DataType::Bool, DataType::Bool)
    )
}

fn collect_conjuncts<'a>(expr: &'a BoundExpr, out: &mut Vec<&'a BoundExpr>) {
    if let BoundExpr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr
    {
        collect_conjuncts(left, out);
        collect_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

fn extract_hash_join(
    predicate: &BoundExpr,
    left_width: usize,
) -> Option<(Vec<usize>, Vec<usize>, Option<BoundExpr>)> {
    let mut conjuncts = Vec::new();
    collect_conjuncts(predicate, &mut conjuncts);
    let mut left_keys = Vec::new();
    let mut right_keys = Vec::new();
    let mut residual = None;

    for conjunct in conjuncts {
        let key = if let BoundExpr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = conjunct
        {
            match (
                join_column_side(left, left_width),
                join_column_side(right, left_width),
            ) {
                (
                    Some((JoinColumnSide::Left(left), left_type)),
                    Some((JoinColumnSide::Right(right), right_type)),
                ) if hash_join_types_compatible(left_type, right_type) => Some((left, right)),
                (
                    Some((JoinColumnSide::Right(right), right_type)),
                    Some((JoinColumnSide::Left(left), left_type)),
                ) if hash_join_types_compatible(left_type, right_type) => Some((left, right)),
                _ => None,
            }
        } else {
            None
        };
        if let Some((left, right)) = key {
            left_keys.push(left);
            right_keys.push(right);
        } else {
            residual = combine_and(residual, Some(conjunct.clone()));
        }
    }

    (!left_keys.is_empty()).then_some((left_keys, right_keys, residual))
}

fn combine_and(left: Option<BoundExpr>, right: Option<BoundExpr>) -> Option<BoundExpr> {
    match (left, right) {
        (Some(left), Some(right)) => Some(BoundExpr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        }),
        (Some(expr), None) | (None, Some(expr)) => Some(expr),
        (None, None) => None,
    }
}

fn drop_bound_enforced_conjuncts(
    conjuncts: Vec<LogicalConjunct>,
    enforced: &[ConjunctId],
) -> Option<BoundExpr> {
    if enforced.is_empty() {
        let mut combined = None;
        for c in conjuncts {
            combined = combine_and(combined, Some(c.expr));
        }
        return combined;
    }
    let mut combined = None;
    for c in conjuncts {
        if enforced.contains(&c.id) {
            continue;
        }
        combined = combine_and(combined, Some(c.expr));
    }
    combined
}

fn mentions_rownum(expr: &BoundExpr, scope: &Scope) -> bool {
    match expr {
        BoundExpr::Column { index, .. } => scope
            .columns
            .get(*index)
            .is_some_and(|column| column.name == "ROWNUM"),
        _ => child_exprs(expr)
            .into_iter()
            .any(|child| mentions_rownum(child, scope)),
    }
}

fn split_rownum_predicate(expr: BoundExpr, scope: &Scope) -> (Option<BoundExpr>, Option<BoundExpr>) {
    if !mentions_rownum(&expr, scope) {
        return (Some(expr), None);
    }
    if let BoundExpr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr
    {
        let (left_ordinary, left_rownum) = split_rownum_predicate(*left, scope);
        let (right_ordinary, right_rownum) = split_rownum_predicate(*right, scope);
        return (
            combine_and(left_ordinary, right_ordinary),
            combine_and(left_rownum, right_rownum),
        );
    }
    (None, Some(expr))
}

fn resolve_scan_position(
    expr: &BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Option<usize> {
    let BoundExpr::Column { index, .. } = expr else {
        return None;
    };
    if *index < output_width {
        if *index < projection.len() {
            let BoundExpr::Column {
                index: scan_position,
                ..
            } = projection[*index]
            else {
                return None;
            };
            return Some(scan_position);
        }
        return None;
    }
    Some(index - output_width)
}

#[allow(dead_code)]
fn _keep_session_config_used(_: &LanguageState) {}
