//! The physical plan of one statement and the operators it is built into.
//! Planning decides every access path, join algorithm and order; building only
//! opens what the plan names.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_core::numeric::NumericDomain;
use trixdb_core::{ColumnMeta, DataType, DbError, Domain, PartitionMeta, Row};
use trixdb_ir::access::{AccessPath, KeyBound, ProbeShape};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_ir::expr::{AggregateSpec, BoundExpr, ExprKind, ExprRef, SortKey, map_bound_children};
use trixdb_ir::spec::{JoinType, SetOperator};
use trixdb_storage::FrozenReadView;

use crate::join_cost::{HashSwitch, Probe, whole_table};
use crate::narrowed::KeyedOuter;
use crate::operators::{
    CoerceExec, ConcatExec, ConnectByExec, DistinctExec, Executor, FilterExec, HashAggregateExec,
    HashJoinExec, IndexedNestedLoopExec, JoinExec, LimitExec, LockRowsExec, LookupJoinExec,
    MergeJoinExec, OperatorLimits, ProjectExec, RownumExec, RownumFilterExec, ScanExec,
    SemiJoinExec, SetOpExec, SetOpKind, SortExec, UsingCoalesceExec, VecExec, WindowExec,
};
use crate::volcano::HashAlternative;
use crate::{LazyScan, ScanInlAccess, UniqueKey, UniqueProbe};

/// What building operators needs from the statement being executed.
pub struct BuildContext<'a> {
    pub frozen: &'a Arc<FrozenReadView>,
    pub catalog: &'a CatalogState,
    pub cancel: Cancel,
    pub operator_budget_bytes: u64,
    pub instr: Option<Arc<PlanInstrumentation>>,
    pub for_update: Option<&'a ForUpdateRuntime>,
    pub spill: Option<Arc<crate::spill::SpillScope>>,
}

/// The locking handle and wait policy of `SELECT ... FOR UPDATE`.
#[derive(Clone)]
pub struct ForUpdateRuntime {
    pub wait_secs: Option<u64>,
    pub lock_handle: trixdb_storage::TxnLockHandle,
    pub snapshot_seq: u64,
    pub storage: trixdb_storage::Storage,
    pub retry_flag: Arc<std::sync::atomic::AtomicBool>,
    /// Take gap/next-key interval locks for eligible key scans.
    pub range_locks: bool,
    /// MySQL SERIALIZABLE makes ordinary reads shared locking reads.
    pub implicit_shared: bool,
    pub cancel: Cancel,
}

/// A sequence-carrying final projection evaluated after the synchronous
/// pipeline drains. Rows flow through scan/filter/sort/limit in input layout;
/// allocation happens per materialized row at the statement boundary, then
/// references materialize to literals and the projection evaluates. ORDER BY
/// keys are rebound against the input scope at plan time, so no operator below
/// ever observes a sequence reference.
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

pub struct PhysicalQuery {
    pub plan: PhysicalPlan,
    pub output_schema: Vec<ColumnMeta>,
    pub deferred_projection: Option<Vec<BoundExpr>>,
}

/// One base-table read as planned: nothing is opened until the operators are
/// built.
pub struct PhysicalScanSpec {
    pub table: Arc<TableDef>,
    pub partitions: Vec<PartitionMeta>,
    pub path: AccessPath,
    pub reverse: bool,
    pub needed_columns: Option<Vec<bool>>,
    /// Which columns reach the output, when canonical covering decode is
    /// permitted.
    pub output_reachable: Option<Vec<bool>>,
    pub schema: std::sync::Arc<[ColumnMeta]>,
    /// The part of the filtering above the scan that the scan itself applies.
    pub filter: Option<BoundExpr>,
    /// Where a semi-join above leaves the keys it wants, over a full path.
    pub narrowed: Option<crate::Narrowed>,
}

#[allow(clippy::large_enum_variant)]
pub enum PhysicalPlan {
    Window {
        input: Box<PhysicalPlan>,
        specs: Vec<trixdb_ir::expr::WindowSpec>,
        output_schema: Vec<ColumnMeta>,
    },
    Dual {
        output_schema: Vec<ColumnMeta>,
    },
    Materialized {
        rows: std::sync::Arc<Vec<Row>>,
        schema: Vec<ColumnMeta>,
    },
    EmptyVec {
        schema: Vec<ColumnMeta>,
    },
    Scan(PhysicalScanSpec),
    /// An operator the frontend built itself, such as a system relation.
    Source(Box<dyn Executor>),
    Filter {
        input: Box<PhysicalPlan>,
        predicate: BoundExpr,
        output_schema: Vec<ColumnMeta>,
    },
    SemiJoin {
        input: Box<PhysicalPlan>,
        inner: Box<PhysicalPlan>,
        probes: Vec<BoundExpr>,
        types: Vec<(DataType, Domain)>,
        negated: bool,
        needle: bool,
        fallback: BoundExpr,
        eager: u64,
        output_schema: Vec<ColumnMeta>,
    },
    Rownum {
        input: Box<PhysicalPlan>,
        output_schema: std::sync::Arc<[ColumnMeta]>,
    },
    RownumFilter {
        input: Box<PhysicalPlan>,
        predicate: BoundExpr,
        output_schema: std::sync::Arc<[ColumnMeta]>,
    },
    ConnectBy {
        input: Box<PhysicalPlan>,
        condition: BoundExpr,
        start_with: Option<BoundExpr>,
        nocycle: bool,
        has_prior: bool,
        scan_width: usize,
        extras: Box<trixdb_ir::expr::HierarchyExtras>,
        output_schema: Vec<ColumnMeta>,
    },
    MergeJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        left_key: usize,
        right_key: usize,
        domain: NumericDomain,
        residual: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    IndexedNestedLoop {
        left: Box<PhysicalPlan>,
        shapes: Vec<ProbeShape>,
        table: Arc<TableDef>,
        partitions: Vec<PartitionMeta>,
        primary_bounds: (Option<KeyBound>, Option<KeyBound>),
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
        needed_columns: Option<Vec<bool>>,
        left_key_types: Vec<DataType>,
        output_reachable: Vec<bool>,
        /// A `LEFT JOIN`: unmatched left rows come out with NULLs.
        keep_unmatched: bool,
    },
    HashJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        join_type: JoinType,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        residual: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    LookupJoin {
        left: Box<PhysicalPlan>,
        table: Arc<TableDef>,
        partition: u64,
        key: UniqueKey,
        left_keys: Vec<usize>,
        residual: Option<BoundExpr>,
        /// LEFT OUTER: outer rows without a match are null-extended.
        keep_unmatched: bool,
        needed_columns: Option<Vec<bool>>,
        /// Predicate over the inner table alone, applied while probing.
        inner_filter: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    NestedLoopJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        join_type: JoinType,
        predicate: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    UsingCoalesce {
        input: Box<PhysicalPlan>,
        coalesce_pairs: Vec<(usize, usize)>,
        #[allow(dead_code)]
        raw_width: usize,
        physical_width: usize,
        output_schema: Vec<ColumnMeta>,
    },
    HashAggregate {
        input: Box<PhysicalPlan>,
        input_width: usize,
        group_exprs: Vec<BoundExpr>,
        grouping_sets: Option<Vec<Vec<usize>>>,
        specs: Vec<AggregateSpec>,
        output_exprs: Vec<BoundExpr>,
        having: Option<BoundExpr>,
        physical_schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    Project {
        input: Box<PhysicalPlan>,
        exprs: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    ProjectWithInputCarry {
        input: Box<PhysicalPlan>,
        exprs: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    Distinct {
        input: Box<PhysicalPlan>,
        width: Option<usize>,
        output_schema: Vec<ColumnMeta>,
    },
    SetOp {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        op: SetOperator,
        left_coercions: Option<Vec<DataType>>,
        right_coercions: Option<Vec<DataType>>,
        output_schema: Vec<ColumnMeta>,
    },
    Sort {
        input: Box<PhysicalPlan>,
        keys: Vec<SortKey>,
        window: Option<trixdb_ir::spec::FetchWindow>,
        /// Rows of the sorted result the limit above can consume.
        top: Option<u64>,
        output_schema: Vec<ColumnMeta>,
    },
    Limit {
        input: Box<PhysicalPlan>,
        limit: u64,
        offset: u64,
        output_schema: Vec<ColumnMeta>,
    },
    LockRows {
        input: Box<PhysicalPlan>,
        targets: Vec<crate::operators::LockTarget>,
        output_schema: Vec<ColumnMeta>,
    },
}

impl PhysicalPlan {
    pub fn output_schema(&self) -> &[ColumnMeta] {
        match self {
            Self::Source(exec) => exec.schema(),
            Self::Dual { output_schema }
            | Self::Filter { output_schema, .. }
            | Self::SemiJoin { output_schema, .. }
            | Self::ConnectBy { output_schema, .. }
            | Self::UsingCoalesce { output_schema, .. }
            | Self::Distinct { output_schema, .. }
            | Self::Window { output_schema, .. }
            | Self::SetOp { output_schema, .. }
            | Self::Sort { output_schema, .. }
            | Self::Limit { output_schema, .. }
            | Self::LockRows { output_schema, .. } => output_schema,
            Self::Scan(PhysicalScanSpec { schema, .. }) => schema,
            Self::Rownum { output_schema, .. } | Self::RownumFilter { output_schema, .. } => {
                output_schema
            }
            Self::EmptyVec { schema }
            | Self::Materialized { schema, .. }
            | Self::MergeJoin { schema, .. }
            | Self::IndexedNestedLoop { schema, .. }
            | Self::HashJoin { schema, .. }
            | Self::LookupJoin { schema, .. }
            | Self::NestedLoopJoin { schema, .. }
            | Self::Project { schema, .. }
            | Self::ProjectWithInputCarry { schema, .. } => schema,
            Self::HashAggregate {
                physical_schema, ..
            } => physical_schema,
        }
    }
}

pub fn build_query_executor(
    physical: PhysicalQuery,
    ctx: &BuildContext<'_>,
) -> Result<PlannedQuery, DbError> {
    let exec = build_node(physical.plan, ctx)?;
    let deferred = match physical.deferred_projection {
        Some(exprs) => Some(DeferredProjection {
            exprs: resolve_sequence_identities(exprs, ctx.catalog)?,
            schema: physical.output_schema,
        }),
        None => None,
    };
    Ok(PlannedQuery { exec, deferred })
}

fn build_node(plan: PhysicalPlan, ctx: &BuildContext<'_>) -> Result<Box<dyn Executor>, DbError> {
    let limits = || {
        OperatorLimits::new(ctx.cancel.clone(), ctx.operator_budget_bytes)
            .with_spill(ctx.spill.clone())
    };
    Ok(match plan {
        PhysicalPlan::Dual { output_schema } => {
            Box::new(VecExec::new(output_schema, vec![Row::new(Vec::new())]))
        }
        PhysicalPlan::EmptyVec { schema } => Box::new(VecExec::new(schema, Vec::new())),
        PhysicalPlan::Materialized { rows, schema } => {
            Box::new(VecExec::new(schema, rows.as_ref().clone()))
        }
        PhysicalPlan::Scan(spec) => {
            let mut scan = LazyScan::new(
                Arc::clone(ctx.frozen),
                spec.table,
                spec.partitions,
                &spec.path,
                spec.reverse,
                spec.needed_columns,
                spec.output_reachable.as_deref(),
                ctx.instr.clone(),
            )?;
            if let Some(filter) = spec.filter {
                scan.push_filter(filter, ctx.cancel.clone());
            }
            Box::new(
                ScanExec::new(scan, spec.schema, ctx.cancel.clone()).narrowed_by(spec.narrowed),
            )
        }
        PhysicalPlan::Source(exec) => exec,
        PhysicalPlan::Filter {
            input, predicate, ..
        } => match *input {
            // A predicate over one base row is applied by the scan itself,
            // before the rest of a rejected row is ever decoded.
            PhysicalPlan::Scan(mut spec) if spec.filter.is_none() && is_row_local(&predicate) => {
                spec.filter = Some(predicate);
                build_node(PhysicalPlan::Scan(spec), ctx)?
            }
            input => {
                let child = build_node(input, ctx)?;
                Box::new(FilterExec::new(child, predicate).with_limits(limits()))
            }
        },
        PhysicalPlan::SemiJoin {
            input,
            inner,
            probes,
            types,
            negated,
            needle,
            fallback,
            eager,
            ..
        } => {
            let mut input = input;
            let outer = if negated {
                None
            } else {
                KeyedOuter::find(
                    &mut input,
                    &probes,
                    ctx.frozen,
                    ctx.instr.as_ref(),
                    &ctx.cancel,
                )
            };
            let child = build_node(*input, ctx)?;
            let inner = build_node(*inner, ctx)?;
            Box::new(
                SemiJoinExec::new(
                    child, inner, probes, types, negated, needle, fallback, eager,
                )
                .with_outer_index(outer.map(|(probe, outer)| (probe, Box::new(outer) as _)))
                .with_limits(limits()),
            )
        }
        PhysicalPlan::Rownum {
            input,
            output_schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(RownumExec::with_schema(child, output_schema))
        }
        PhysicalPlan::RownumFilter {
            input,
            predicate,
            output_schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(
                RownumFilterExec::with_schema(child, predicate, output_schema)
                    .with_limits(limits()),
            )
        }
        PhysicalPlan::ConnectBy {
            input,
            condition,
            start_with,
            nocycle,
            has_prior,
            scan_width,
            extras,
            output_schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(
                ConnectByExec::new(child, condition, start_with, nocycle, has_prior, scan_width)
                    .with_extras(*extras, output_schema)
                    .with_limits(limits()),
            )
        }
        PhysicalPlan::MergeJoin {
            left,
            right,
            left_key,
            right_key,
            domain,
            residual,
            schema,
        } => {
            let left_exec = build_node(*left, ctx)?;
            let right_exec = build_node(*right, ctx)?;
            Box::new(
                MergeJoinExec::new(
                    left_exec, right_exec, left_key, right_key, domain, residual, schema,
                )
                .with_limits(limits()),
            )
        }
        PhysicalPlan::IndexedNestedLoop {
            left,
            shapes,
            table,
            partitions,
            primary_bounds,
            left_keys,
            right_keys,
            residual,
            schema,
            needed_columns,
            left_key_types,
            output_reachable,
            keep_unmatched,
        } => {
            // Partitions the outer row's own key picks from cost one probe.
            let keyed_partition = matches!(
                &table.partition,
                Some(trixdb_core::PartitionSpec::Interval { column_idx, .. })
                    if right_keys.contains(column_idx)
            );
            let switch = HashSwitch {
                probe: Probe::of(&table, right_keys[0]),
                frozen: Arc::clone(ctx.frozen),
                table: Arc::clone(&table),
                fanout: if keyed_partition {
                    1
                } else {
                    partitions.len().max(1)
                },
                partitions: partitions.clone(),
                needed_columns: needed_columns.clone(),
                inner_filter: None,
                outer: whole_table(&left),
                limits: limits(),
                instr: ctx.instr.clone(),
                cancel: ctx.cancel.clone(),
            };
            let left_exec = build_node(*left, ctx)?;
            let access = ScanInlAccess::new(
                Arc::clone(ctx.frozen),
                table,
                partitions,
                shapes,
                primary_bounds,
                &right_keys,
                needed_columns,
                &output_reachable,
                ctx.instr.clone(),
            )?;
            Box::new(
                IndexedNestedLoopExec::new(
                    left_exec,
                    Box::new(access),
                    left_keys,
                    right_keys,
                    residual,
                    schema,
                    &left_key_types,
                )
                .keeping_unmatched(keep_unmatched)
                .switching(Box::new(switch))
                .with_limits(limits()),
            )
        }
        PhysicalPlan::LookupJoin {
            left,
            table,
            partition,
            key,
            left_keys,
            residual,
            keep_unmatched,
            needed_columns,
            inner_filter,
            schema,
        } => {
            let inner_width = table.columns.len();
            // Probing remembers rows, so only an outer side known to be large
            // makes hashing the whole inner table worth it.
            let switch = whole_table(&left).map(|outer| {
                let right_keys = match &key {
                    UniqueKey::Primary => table.primary_key.clone(),
                    UniqueKey::Index(index) => index.columns.iter().map(|c| c.column_idx).collect(),
                };
                let switch = HashSwitch {
                    probe: Probe::Unique,
                    frozen: Arc::clone(ctx.frozen),
                    table: Arc::clone(&table),
                    partitions: vec![PartitionMeta {
                        id: partition,
                        ..PartitionMeta::unpartitioned()
                    }],
                    fanout: 1,
                    needed_columns: needed_columns.clone(),
                    inner_filter: inner_filter.clone(),
                    outer: Some(outer),
                    limits: limits(),
                    instr: ctx.instr.clone(),
                    cancel: ctx.cancel.clone(),
                };
                (
                    Box::new(switch) as Box<dyn HashAlternative<BoundExpr>>,
                    right_keys,
                )
            });
            let left_exec = build_node(*left, ctx)?;
            let mut probe = UniqueProbe::new(
                Arc::clone(ctx.frozen),
                table,
                key,
                partition,
                needed_columns,
                ctx.instr.clone(),
            );
            if let Some(filter) = inner_filter {
                probe.push_filter(filter, ctx.cancel.clone());
            }
            Box::new(
                LookupJoinExec::new(
                    left_exec,
                    probe,
                    left_keys,
                    residual,
                    keep_unmatched,
                    inner_width,
                    schema,
                )
                .switching(switch)
                .with_limits(limits()),
            )
        }
        PhysicalPlan::HashJoin {
            left,
            right,
            join_type,
            left_keys,
            right_keys,
            residual,
            ..
        } => {
            let left_exec = build_node(*left, ctx)?;
            let right_exec = build_node(*right, ctx)?;
            Box::new(
                HashJoinExec::new(
                    left_exec, right_exec, join_type, left_keys, right_keys, residual,
                )
                .with_limits(limits()),
            )
        }
        PhysicalPlan::NestedLoopJoin {
            left,
            right,
            join_type,
            predicate,
            ..
        } => {
            let left_exec = build_node(*left, ctx)?;
            let right_exec = build_node(*right, ctx)?;
            Box::new(
                JoinExec::new(left_exec, right_exec, join_type, predicate).with_limits(limits()),
            )
        }
        PhysicalPlan::UsingCoalesce {
            input,
            coalesce_pairs,
            physical_width,
            ..
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(UsingCoalesceExec::new(
                child,
                &coalesce_pairs,
                physical_width,
            ))
        }
        PhysicalPlan::HashAggregate {
            input,
            input_width,
            group_exprs,
            grouping_sets,
            specs,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => {
            let child = build_node(*input, ctx)?;
            let agg = HashAggregateExec::new(
                child,
                input_width,
                group_exprs,
                grouping_sets,
                specs,
                output_exprs,
                having,
                physical_schema,
            );
            Box::new(if carry_input_for_order {
                agg.with_input_carry().with_limits(limits())
            } else {
                agg.with_limits(limits())
            })
        }
        PhysicalPlan::Project {
            input,
            exprs,
            schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(ProjectExec::new(child, exprs, schema))
        }
        PhysicalPlan::ProjectWithInputCarry {
            input,
            exprs,
            schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(ProjectExec::new_with_input_carry(child, exprs, schema))
        }
        PhysicalPlan::Window {
            input,
            specs,
            output_schema,
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(WindowExec::new(child, specs, output_schema, limits()))
        }
        PhysicalPlan::Distinct { input, width, .. } => {
            let child = build_node(*input, ctx)?;
            Box::new(if let Some(width) = width {
                DistinctExec::new_with_width(child, width).with_limits(limits())
            } else {
                DistinctExec::new(child).with_limits(limits())
            })
        }
        PhysicalPlan::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => {
            let mut left_exec = build_node(*left, ctx)?;
            let mut right_exec = build_node(*right, ctx)?;
            if let Some(coerced) = left_coercions {
                left_exec = Box::new(CoerceExec::new(left_exec, coerced, output_schema.clone()));
            }
            if let Some(coerced) = right_coercions {
                right_exec = Box::new(CoerceExec::new(right_exec, coerced, output_schema.clone()));
            }
            match op {
                SetOperator::UnionAll => Box::new(
                    ConcatExec::new(left_exec, right_exec, output_schema).with_limits(limits()),
                ),
                SetOperator::Intersect
                | SetOperator::IntersectAll
                | SetOperator::Except
                | SetOperator::ExceptAll => Box::new(
                    SetOpExec::new(
                        if matches!(op, SetOperator::Intersect | SetOperator::IntersectAll) {
                            SetOpKind::Intersect
                        } else {
                            SetOpKind::Except
                        },
                        matches!(op, SetOperator::IntersectAll | SetOperator::ExceptAll),
                        left_exec,
                        right_exec,
                        output_schema,
                    )
                    .with_limits(limits()),
                ),
            }
        }
        PhysicalPlan::Sort {
            input,
            keys,
            window,
            top,
            ..
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(
                SortExec::new(child, keys)
                    .with_window(window)
                    .with_top(top)
                    .with_limits(limits()),
            )
        }
        PhysicalPlan::Limit {
            input,
            limit,
            offset,
            ..
        } => {
            let child = build_node(*input, ctx)?;
            Box::new(LimitExec::new(child, limit, offset))
        }
        PhysicalPlan::LockRows { input, targets, .. } => {
            let child = build_node(*input, ctx)?;
            match ctx.for_update {
                Some(runtime) => Box::new(LockRowsExec::new(
                    child,
                    targets,
                    Arc::clone(ctx.frozen),
                    runtime.clone(),
                )),
                None => child,
            }
        }
    })
}

/// Whether an expression reads nothing but the current row: no subqueries,
/// sequences or aggregates, whose evaluation has effects or needs other state.
pub fn is_row_local<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    !matches!(
        expr.node(),
        ExprKind::SequenceRef { .. }
            | ExprKind::ScalarSubquery { .. }
            | ExprKind::ScalarSubqueryEval { .. }
            | ExprKind::InSubquery { .. }
            | ExprKind::Aggregate(_)
            | ExprKind::AggregateRef(_)
    ) && trixdb_ir::expr::child_exprs(expr)
        .into_iter()
        .all(is_row_local)
}

fn resolve_sequence_identities(
    exprs: Vec<BoundExpr>,
    catalog: &CatalogState,
) -> Result<Vec<BoundExpr>, DbError> {
    fn resolve(expr: BoundExpr, catalog: &CatalogState) -> Result<BoundExpr, DbError> {
        match expr.node() {
            ExprKind::SequenceRef {
                sequence_id: None,
                schema,
                name,
                op,
            } => {
                let (schema, name) = catalog.resolve_object_name(schema, name);
                let sequence = catalog
                    .sequence(&schema, &name)
                    .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
                Ok(BoundExpr::sequence_ref(
                    Some(sequence.id),
                    schema,
                    name,
                    *op,
                ))
            }
            _ => map_bound_children(&expr, |child| resolve(child.to_expr(), catalog)),
        }
    }
    exprs
        .into_iter()
        .map(|expr| resolve(expr, catalog))
        .collect()
}
