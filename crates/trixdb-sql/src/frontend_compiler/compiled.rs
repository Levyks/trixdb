//! The compiled physical form of a query and how one execution opens it.
//!
//! [`super::access_path`] makes every access, join and order decision once,
//! over expressions that still hold parameter slots. Opening a
//! [`CompiledQuery`] only fills those slots, reads the partitions visible to
//! the statement and assembles the [`PhysicalQuery`]. The decisions that depend
//! on a value are guards here: a key that is not exactly representable, the
//! number of partitions a scan is left with, and the statistics estimate that
//! chooses between a hash join and an indexed loop.

use std::sync::Arc;

use trixdb_core::numeric::NumericDomain;
use trixdb_core::{ColumnMeta, DataType, DbError, PartitionMeta, Row, Value};
use trixdb_executor::operators::LockTarget;
use trixdb_executor::{
    PhysicalPlan, PhysicalQuery, PhysicalScanSpec, UniqueKey, partitions_for_scan,
};
use trixdb_ir::BinaryOp;
use trixdb_ir::Scope;
use trixdb_ir::access::{AccessPath, ProbeShape};
use trixdb_ir::expr::{
    AggregateSpec, BoundExpr, ExprKind, ExprRef, HierarchyExtras, SortKey, WindowSpec, child_exprs,
};
use trixdb_ir::spec::{FetchCount, FetchWindow, JoinType, RowLimit, RowWindow, SetOperator};
use trixdb_planner::access::{
    AccessTemplate, choose_access, exactly_enforced, partition_bounds, primary_suffix_bounds,
};
use trixdb_planner::logical::{
    ConjunctId, LogicalConjunct, LogicalLockSpec, LogicalLockTarget, RowLockWait,
};

use super::program::bind_access;
use super::recursive::{Member, RecursiveTable};
use super::subquery::SemiJoinPlan;
use super::subquery::build_subquery_evaluator;
use super::{LogicalSubqueryBatch, PartitionScanTrace, ReadContext};
use crate::catalog::{TableDef, ViewDef, scan_partitions_visible};
use crate::dialect::{BindConfig, BindConfigExt as _};
use trixdb_compiler_port::Frame;

/// Outer rows a semi-join answers with per-row index probes before reading the
/// whole inner side.
const SEMI_JOIN_EAGER_ROWS: u64 = 16;

/// A walk a driving scan takes instead of sorting its rows.
pub(super) type Reorder = (AccessPath<usize>, bool);

pub(crate) struct CompiledQuery {
    pub(super) recursion: Vec<Arc<RecursiveTable>>,
    pub(super) body: Node,
    pub(super) output_schema: Vec<ColumnMeta>,
    pub(super) sort: Option<CompiledSort>,
    pub(super) carry_input_for_order: bool,
    pub(super) row_limit: Option<RowLimit<BoundExpr>>,
    pub(super) deferred_projection: Option<Vec<BoundExpr>>,
}

pub(super) struct CompiledSort {
    pub(super) keys: Vec<SortKey>,
    /// Present when the input arrives in `keys` order, provided every access
    /// guard holds and the driving scan reads one partition. `Some(walk)`
    /// inside is the walk that makes it so.
    pub(super) elide: Option<Option<Reorder>>,
}

pub(super) enum Node {
    Dual(Vec<ColumnMeta>),
    WorkingTable(String, Vec<ColumnMeta>),
    Lateral(Box<LateralNode>),
    Scan(Box<ScanNode>),
    Dictionary {
        parts: Vec<String>,
        columns: Vec<ColumnMeta>,
        needed: Option<Vec<bool>>,
        filters: Vec<trixdb_catalog::ColumnFilter>,
    },
    TableFunction {
        plan: trixdb_ir::table_function::TableFunctionPlan,
        args: Vec<BoundExpr>,
        schema: Vec<ColumnMeta>,
    },
    Nested(Box<CompiledQuery>),
    View {
        view: Arc<ViewDef>,
        env: std::sync::Arc<dyn BindConfig>,
        query: Box<CompiledQuery>,
    },
    ConnectBy {
        input: Box<Node>,
        condition: BoundExpr,
        start_with: Option<BoundExpr>,
        nocycle: bool,
        has_prior: bool,
        scan_width: usize,
        extras: Box<HierarchyExtras>,
        schema: Vec<ColumnMeta>,
    },
    Join(Box<JoinNode>),
    Selection(Box<SelectionNode>),
    LockRows {
        input: Box<Node>,
        targets: Vec<LogicalLockTarget>,
    },
    Aggregate {
        input: Box<Node>,
        input_width: usize,
        group_exprs: Vec<BoundExpr>,
        grouping_sets: Option<Vec<Vec<usize>>>,
        specs: Vec<AggregateSpec>,
        subqueries: Option<LogicalSubqueryBatch>,
        output_exprs: Vec<BoundExpr>,
        having: Option<BoundExpr>,
        schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    Project {
        input: Box<Node>,
        exprs: Vec<BoundExpr>,
        subqueries: Option<LogicalSubqueryBatch>,
        schema: Vec<ColumnMeta>,
        carry_input_for_order: bool,
    },
    Window {
        input: Box<Node>,
        specs: Vec<WindowSpec>,
        schema: Vec<ColumnMeta>,
    },
    Distinct {
        input: Box<Node>,
        width: Option<usize>,
        schema: Vec<ColumnMeta>,
    },
    SetOp {
        left: Box<Node>,
        right: Box<Node>,
        op: SetOperator,
        left_coercions: Option<Vec<DataType>>,
        right_coercions: Option<Vec<DataType>>,
        schema: Vec<ColumnMeta>,
    },
}

pub(super) struct LateralNode {
    pub(super) left: Node,
    pub(super) right: Arc<Member>,
    pub(super) left_scope: Scope,
    pub(super) predicate: Option<BoundExpr>,
    pub(super) keep_unmatched: bool,
    pub(super) right_width: usize,
    pub(super) schema: Vec<ColumnMeta>,
}

pub(super) struct ScanNode {
    pub(super) table: Arc<TableDef>,
    pub(super) predicate: Option<BoundExpr>,
    pub(super) access: AccessTemplate,
    pub(super) needed_columns: Option<Vec<bool>>,
    /// Shared with every scan an execution opens from this node.
    pub(super) schema: Arc<[ColumnMeta]>,
    pub(super) pushed_conjunct: Option<ConjunctId>,
    pub(super) owns_selection: bool,
    pub(super) desc_order_hint: bool,
}

pub(super) struct SelectionNode {
    pub(super) input: Node,
    /// The input's schema with ROWNUM appended, made on the first open.
    pub(super) rownum_schema: std::sync::OnceLock<Arc<[ColumnMeta]>>,
    /// Columns of the input, which is where a row number is appended.
    pub(super) input_width: usize,
    pub(super) scope: Scope,
    pub(super) direct_filter: Option<BoundExpr>,
    /// The conjuncts that did not become semi-joins.
    pub(super) conjuncts: Vec<LogicalConjunct>,
    pub(super) semi_joins: Vec<(BoundExpr, Arc<SemiJoinPlan>)>,
    pub(super) subqueries: Option<LogicalSubqueryBatch>,
    pub(super) has_rownum: bool,
}

pub(super) struct JoinNode {
    pub(super) left: Node,
    pub(super) strategy: JoinStrategy,
    pub(super) selective_driver: bool,
}

pub(super) enum JoinStrategy {
    Merge(Box<MergeSpec>),
    Lookup(Box<LookupSpec>),
    Indexed(Box<IndexedSpec>),
    General(Box<GeneralJoin>),
}

pub(super) struct MergeSpec {
    pub(super) right: Arc<TableDef>,
    pub(super) index_id: u32,
    pub(super) needed_columns: Option<Vec<bool>>,
    pub(super) output_reachable: Vec<bool>,
    pub(super) right_schema: Vec<ColumnMeta>,
    pub(super) left_key: usize,
    pub(super) right_key: usize,
    pub(super) domain: NumericDomain,
    pub(super) residual: Option<BoundExpr>,
    pub(super) schema: Vec<ColumnMeta>,
}

pub(super) struct LookupSpec {
    pub(super) table: Arc<TableDef>,
    pub(super) key: UniqueKey,
    pub(super) left_keys: Vec<usize>,
    pub(super) residual: Option<BoundExpr>,
    pub(super) keep_unmatched: bool,
    pub(super) needed_columns: Option<Vec<bool>>,
    pub(super) schema: Vec<ColumnMeta>,
}

pub(super) struct IndexedSpec {
    pub(super) table: Arc<TableDef>,
    pub(super) shapes: Vec<ProbeShape>,
    /// Necessary scan predicates, filled once per execution for partition and
    /// primary suffix bounds. The original selection remains above the join.
    pub(super) right_predicate: Option<BoundExpr>,
    pub(super) left_keys: Vec<usize>,
    pub(super) right_keys: Vec<usize>,
    pub(super) residual: Option<BoundExpr>,
    pub(super) schema: Vec<ColumnMeta>,
    pub(super) needed_columns: Option<Vec<bool>>,
    pub(super) left_key_types: Vec<DataType>,
    pub(super) output_reachable: Vec<bool>,
    /// A `LEFT JOIN`: a left row nothing matches comes out once with NULLs.
    pub(super) keep_unmatched: bool,
    /// Outer rows come in the order of the inner table's primary key, so
    /// probing reads that table once from front to back.
    pub(super) follows: bool,
    /// The join to run instead when the statistics of an execution favor
    /// hashing the inner side.
    pub(super) hashed: Option<GeneralJoin>,
}

pub(super) struct GeneralJoin {
    pub(super) right: Node,
    pub(super) join_type: JoinType,
    pub(super) predicate: Option<BoundExpr>,
    pub(super) subqueries: Option<LogicalSubqueryBatch>,
    pub(super) keys: Option<(Vec<usize>, Vec<usize>, Option<BoundExpr>)>,
    pub(super) joined_schema: Vec<ColumnMeta>,
    pub(super) coalesce_pairs: Vec<(usize, usize)>,
    pub(super) physical_width: usize,
    pub(super) output_schema: Vec<ColumnMeta>,
    pub(super) propagate_enforced: bool,
}

/// An opened node and what its filters and order may rely on.
struct Opened {
    plan: PhysicalPlan,
    /// Conjuncts a scan below enforces exactly for this execution.
    enforced: Vec<ConjunctId>,
    /// The scan below enforces the whole selection above it.
    exact_selection: bool,
    /// Every access guard on the driving path held.
    held: bool,
    /// The driving scan reads at most one partition.
    single_partition: bool,
}

impl Opened {
    fn leaf(plan: PhysicalPlan) -> Self {
        Self {
            plan,
            enforced: Vec::new(),
            exact_selection: false,
            held: true,
            single_partition: true,
        }
    }

    /// `plan` over this node, which decides no conjunct of its own.
    fn wrap(self, plan: impl FnOnce(Box<PhysicalPlan>) -> PhysicalPlan) -> Self {
        Self {
            plan: plan(Box::new(self.plan)),
            enforced: Vec::new(),
            exact_selection: false,
            ..self
        }
    }
}

/// The physical plan of one execution of `query`.
pub(super) fn open_query(
    query: &CompiledQuery,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<PhysicalQuery, DbError> {
    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Instantiation);
    let (opened, output_schema) = open_block(query, ctx, frame)?;
    let deferred_projection = query
        .deferred_projection
        .as_ref()
        .map(|exprs| frame.exprs(exprs))
        .transpose()?;
    Ok(PhysicalQuery {
        plan: opened.plan,
        output_schema,
        deferred_projection,
    })
}

fn open_block(
    query: &CompiledQuery,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<(Opened, Vec<ColumnMeta>), DbError> {
    if query.recursion.is_empty() {
        return open_clauses(query, ctx, frame);
    }
    let mut tables = ctx.cte_rows.to_vec();
    for table in &query.recursion {
        tables.push(if frame.is_describing() {
            table.holding(Vec::new())
        } else {
            super::recursive::materialize(table, &tables, ctx)?
        });
    }
    open_clauses(query, &ctx.with_cte_rows(&tables), frame)
}

/// The body of a block under its lock, order and row limit clauses.
fn open_clauses(
    query: &CompiledQuery,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<(Opened, Vec<ColumnMeta>), DbError> {
    // A description has no values to limit by; the shape does not depend on
    // them.
    let window = match &query.row_limit {
        Some(limit) if !frame.is_describing() => {
            let empty = Row::new(Vec::new());
            Some(limit.resolve(|operand| frame.expr(operand)?.eval(&empty))?)
        }
        _ => None,
    };
    let sorted_window = query
        .row_limit
        .as_ref()
        .filter(|limit| limit.needs_sorted_input())
        .zip(window);
    let reorder = query
        .sort
        .as_ref()
        .and_then(|sort| sort.elide.as_ref())
        .and_then(Option::as_ref);
    let body = open_node(&query.body, ctx, frame, reorder)?;
    let (held, single_partition) = (body.held, body.single_partition);
    let mut plan = body.plan;
    let mut output_schema = query.output_schema.clone();
    // A scalar subquery is typed only once its evaluator is built; until then
    // its column carries the unsized VARCHAR placeholder. Projection results
    // whose expression type depends on runtime values are updated by the
    // Project node that owns those expressions.
    for (column, opened) in output_schema.iter_mut().zip(plan.output_schema()) {
        if column.data_type == (DataType::Varchar { max_len: None }) {
            column.data_type = opened.data_type.clone();
        }
    }

    if let Some(sort) = &query.sort
        && !(sort.elide.is_some() && held && single_partition)
    {
        plan = PhysicalPlan::Sort {
            input: Box::new(plan),
            keys: frame.sort_keys(&sort.keys)?,
            window: sorted_window.and_then(|(limit, window)| {
                Some(FetchWindow {
                    count: window.count?,
                    offset: window.offset,
                    ties: limit.ties,
                })
            }),
            top: match sorted_window {
                Some(_) => None,
                None => window.and_then(|window| window.reach()),
            },
            output_schema: output_schema.clone(),
        };
    }

    if query.carry_input_for_order {
        let strip_exprs = output_schema
            .iter()
            .enumerate()
            .map(|(index, column)| {
                BoundExpr::column(index, column.data_type.clone(), String::new())
            })
            .collect();
        plan = PhysicalPlan::Project {
            input: Box::new(plan),
            exprs: strip_exprs,
            schema: output_schema.clone(),
        };
    }

    if sorted_window.is_none()
        && let Some(RowWindow { offset, count }) = window
        && (count.is_some() || offset > 0)
    {
        plan = PhysicalPlan::Limit {
            input: Box::new(plan),
            limit: match count {
                Some(FetchCount::Rows(count)) => count,
                _ => u64::MAX,
            },
            offset,
            output_schema: output_schema.clone(),
        };
    }

    let mut opened = Opened::leaf(plan);
    opened.held = held;
    opened.single_partition = single_partition;
    Ok((opened, output_schema))
}

/// `reorder` follows the driving path down to its scan.
fn open_node(
    node: &Node,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
    reorder: Option<&Reorder>,
) -> Result<Opened, DbError> {
    Ok(match node {
        Node::Dual(schema) => Opened::leaf(PhysicalPlan::Dual {
            output_schema: schema.clone(),
        }),
        Node::WorkingTable(name, schema) => {
            let table = ctx
                .cte_rows
                .iter()
                .rev()
                .find(|table| table.name == *name)
                .ok_or_else(|| DbError::Internal(format!("working table {name} has no rows")))?;
            Opened::leaf(PhysicalPlan::Materialized {
                rows: Arc::clone(&table.rows),
                schema: schema.clone(),
            })
        }
        Node::Lateral(lateral) => open_lateral(lateral, ctx, frame)?,
        Node::Scan(scan) => open_scan(scan, ctx, frame, reorder)?,
        Node::Dictionary {
            parts,
            columns,
            needed,
            filters,
        } => Opened::leaf(PhysicalPlan::Source((ctx.virtual_relation)(
            parts,
            columns.clone(),
            trixdb_catalog::RelationRequest {
                needed: needed.clone(),
                filters: filters.clone(),
                explain_only: ctx.explain_only || frame.is_describing(),
            },
            ctx,
        )?)),
        Node::TableFunction { plan, args, schema } => {
            if frame.is_describing() || ctx.explain_only {
                return Ok(Opened::leaf(PhysicalPlan::EmptyVec {
                    schema: schema.clone(),
                }));
            }
            let args = frame.exprs(args)?;
            let empty = Row::new(Vec::new());
            let values = args
                .iter()
                .map(|arg| arg.eval(&empty))
                .collect::<Result<Vec<_>, _>>()?;
            let rows = trixdb_ir::table_function::eval_table_function(plan, &values)?;
            Opened::leaf(PhysicalPlan::Materialized {
                rows: Arc::new(rows),
                schema: schema.clone(),
            })
        }
        Node::Nested(query) => open_block(query, ctx, frame)?.0,
        Node::View { view, env, query } => {
            let view_ctx = view_context(ctx, env.as_ref(), view);
            open_block(query, &view_ctx, frame)?.0
        }
        Node::ConnectBy {
            input,
            condition,
            start_with,
            nocycle,
            has_prior,
            scan_width,
            extras,
            schema,
        } => {
            let child = open_node(input, ctx, frame, None)?;
            let condition = frame.expr(condition)?;
            let start_with = frame.option(start_with)?;
            let extras = Box::new(frame.hierarchy(extras)?);
            let enforced = child.enforced.clone();
            let mut opened = child.wrap(|input| PhysicalPlan::ConnectBy {
                input,
                condition,
                start_with,
                nocycle: *nocycle,
                has_prior: *has_prior,
                scan_width: *scan_width,
                extras,
                output_schema: schema.clone(),
            });
            opened.enforced = enforced;
            opened
        }
        Node::Join(join) => open_join(join, ctx, frame, reorder)?,
        Node::Selection(selection) => open_selection(selection, ctx, frame, reorder)?,
        Node::LockRows { input, targets } => {
            let child = open_node(input, ctx, frame, reorder)?;
            let timeout = ctx.for_update.as_ref().and_then(|lock| lock.wait_secs);
            let mut targets = targets
                .iter()
                .map(|target| lock_target(target, timeout, ctx, frame))
                .collect::<Result<Vec<_>, _>>()?;
            let mut scans = Vec::new();
            collect_scan_paths(&child.plan, &mut scans);
            if ctx
                .for_update
                .as_ref()
                .is_some_and(|lock| lock.implicit_shared)
            {
                for target in &mut targets {
                    for (_, path) in scans.iter().filter(|(id, _)| *id == target.table.id) {
                        let refined = if matches!(path, AccessPath::Full) {
                            lock_scan_predicate(&child.plan, target.table.id).map(|predicate| {
                                choose_access(&target.table, Some(predicate), false)
                            })
                        } else {
                            None
                        };
                        target.ranges.extend(trixdb_executor::lock_ranges_for_path(
                            &target.table,
                            refined.as_ref().unwrap_or(path),
                        )?);
                    }
                    if target.ranges.is_empty() {
                        return Err(DbError::Unsupported(
                            "serializable locking requires a visible base-table scan".into(),
                        ));
                    }
                }
            } else if scans.len() == 1 && targets.len() == 1 && scans[0].0 == targets[0].table.id {
                let ranges = if matches!(scans[0].1, AccessPath::Full) {
                    // A full scan may stop early (LIMIT / SKIP LOCKED) or
                    // contain a subquery. Do not lock the whole table when
                    // no narrower driving predicate can be established.
                    match lock_scan_predicate(&child.plan, targets[0].table.id) {
                        Some(predicate) => {
                            match choose_access(&targets[0].table, Some(predicate), false) {
                                AccessPath::Full
                                    if !matches!(
                                        targets[0].wait,
                                        trixdb_storage::LockWait::SkipLocked
                                    ) && unfiltered_lock_scan(
                                        &child.plan,
                                        targets[0].table.id,
                                    ) =>
                                {
                                    trixdb_executor::lock_ranges_for_path(
                                        &targets[0].table,
                                        &AccessPath::Full,
                                    )?
                                }
                                AccessPath::Full => Vec::new(),
                                path => {
                                    trixdb_executor::lock_ranges_for_path(&targets[0].table, &path)?
                                }
                            }
                        }
                        None if !matches!(
                            targets[0].wait,
                            trixdb_storage::LockWait::SkipLocked
                        ) && unfiltered_lock_scan(&child.plan, targets[0].table.id) =>
                        {
                            trixdb_executor::lock_ranges_for_path(
                                &targets[0].table,
                                &AccessPath::Full,
                            )?
                        }
                        None => Vec::new(),
                    }
                } else {
                    trixdb_executor::lock_ranges_for_path(&targets[0].table, &scans[0].1)?
                };
                targets[0].ranges = ranges;
            }
            child.wrap(|input| PhysicalPlan::LockRows {
                output_schema: input.output_schema().to_vec(),
                input,
                targets,
            })
        }
        Node::Aggregate {
            input,
            input_width,
            group_exprs,
            grouping_sets,
            specs,
            subqueries,
            output_exprs,
            having,
            schema,
            carry_input_for_order,
        } => {
            let child = open_node(input, ctx, frame, None)?;
            let mut group_exprs = frame.exprs(group_exprs)?;
            let mut specs = specs
                .iter()
                .map(|spec| frame.aggregate(spec))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(LogicalSubqueryBatch { captures }) = subqueries {
                let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
                let computed = group_exprs
                    .iter_mut()
                    .chain(specs.iter_mut().flat_map(|spec| {
                        let AggregateSpec { arg, ordered, .. } = spec;
                        arg.as_deref_mut().into_iter().chain(
                            ordered
                                .iter_mut()
                                .flat_map(|o| o.keys.iter_mut().map(|key| &mut key.expr)),
                        )
                    }));
                for expr in computed {
                    *expr = trixdb_ir::expr::rewrite_scalar_subqueries_lazy(
                        &*expr,
                        &slot_types,
                        &evaluator,
                    )?;
                }
            }
            let output_exprs = frame.exprs(output_exprs)?;
            let having = frame.option(having)?;
            child.wrap(|input| PhysicalPlan::HashAggregate {
                input,
                input_width: *input_width,
                group_exprs,
                grouping_sets: grouping_sets.clone(),
                specs,
                output_exprs,
                having,
                physical_schema: schema.clone(),
                carry_input_for_order: *carry_input_for_order,
            })
        }
        Node::Project {
            input,
            exprs,
            subqueries,
            schema,
            carry_input_for_order,
        } => {
            let child = open_node(input, ctx, frame, reorder)?;
            // Runtime values can change a projection's type (an untyped bind
            // multiplied by a number); constant folding can only widen the
            // value, so keep the described type for closed expressions.
            let open: Vec<bool> = exprs
                .iter()
                .map(|expr| {
                    trixdb_ir::expr::contains_open_value(expr)
                        || matches!(
                            expr.node(),
                            ExprKind::RuntimeSlot { .. } | ExprKind::ScalarSubquery { .. }
                        )
                })
                .collect();
            let mut exprs = frame.exprs(exprs)?;
            let mut schema = schema.clone();
            if let Some(LogicalSubqueryBatch { captures }) = subqueries {
                let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
                exprs = exprs
                    .iter()
                    .map(|expr| {
                        trixdb_ir::expr::rewrite_scalar_subqueries_lazy(
                            expr,
                            &slot_types,
                            &evaluator,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
            }
            for ((column, expr), open) in schema.iter_mut().zip(&exprs).zip(&open) {
                if *open || column.data_type == (DataType::Varchar { max_len: None }) {
                    column.data_type = ctx.config.frontend().result_type(expr);
                }
            }
            child.wrap(|input| {
                if *carry_input_for_order {
                    PhysicalPlan::ProjectWithInputCarry {
                        input,
                        exprs,
                        schema,
                    }
                } else {
                    PhysicalPlan::Project {
                        input,
                        exprs,
                        schema,
                    }
                }
            })
        }
        Node::Window {
            input,
            specs,
            schema,
        } => {
            let child = open_node(input, ctx, frame, None)?;
            let specs = specs
                .iter()
                .map(|spec| frame.window(spec))
                .collect::<Result<Vec<_>, _>>()?;
            child.wrap(|input| PhysicalPlan::Window {
                input,
                specs,
                output_schema: schema.clone(),
            })
        }
        Node::Distinct {
            input,
            width,
            schema,
        } => open_node(input, ctx, frame, None)?.wrap(|input| PhysicalPlan::Distinct {
            input,
            width: *width,
            output_schema: schema.clone(),
        }),
        Node::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            schema,
        } => {
            let left = open_node(left, ctx, frame, None)?;
            let right = open_node(right, ctx, frame, None)?;
            Opened::leaf(PhysicalPlan::SetOp {
                left: Box::new(left.plan),
                right: Box::new(right.plan),
                op: *op,
                left_coercions: left_coercions.clone(),
                right_coercions: right_coercions.clone(),
                output_schema: schema.clone(),
            })
        }
    })
}

/// The left side is read in full, so the result is a materialized relation.
fn open_lateral(
    lateral: &LateralNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<Opened, DbError> {
    if frame.is_describing() {
        return Ok(Opened::leaf(PhysicalPlan::EmptyVec {
            schema: lateral.schema.clone(),
        }));
    }
    let left = open_node(&lateral.left, ctx, frame, None)?.plan;
    let output_schema = left.output_schema().to_vec();
    let mut left_exec = super::build_operators(
        PhysicalQuery {
            plan: left,
            output_schema,
            deferred_projection: None,
        },
        ctx,
    )?
    .exec;
    let mut left_rows = Vec::new();
    while let Some(row) = left_exec.next_row()? {
        ctx.cancel.check()?;
        left_rows.push(row);
    }
    let predicate = frame.option(&lateral.predicate)?;
    let mut joined = Vec::new();
    for left_row in left_rows {
        ctx.cancel.check()?;
        let outer = Arc::new(
            lateral
                .left_scope
                .outer_values(&left_row.values, super::program::outer_values(ctx)),
        );
        let row_ctx = ctx.with_subquery_outer(Some((
            std::sync::Arc::new(lateral.left_scope.clone()),
            Some(outer),
        )));
        let mut matched = false;
        for right_row in lateral.right.rows(&row_ctx)? {
            let mut values = left_row.values.clone();
            values.extend(right_row.values);
            let row = Row::new(values);
            let keep = match &predicate {
                Some(predicate) => predicate.eval(&row)?.truthy() == Some(true),
                None => true,
            };
            if keep {
                matched = true;
                joined.push(row);
            }
        }
        if !matched && lateral.keep_unmatched {
            let mut values = left_row.values.clone();
            values.extend(std::iter::repeat_n(Value::Null, lateral.right_width));
            joined.push(Row::new(values));
        }
    }
    Ok(Opened::leaf(PhysicalPlan::Materialized {
        rows: Arc::new(joined),
        schema: lateral.schema.clone(),
    }))
}

/// As at binding: a view body runs with its owner's rights and the language it
/// was bound in.
pub(super) fn view_context<'b, 't>(
    ctx: &ReadContext<'b, 't>,
    env: &'b dyn BindConfig,
    view: &ViewDef,
) -> ReadContext<'b, 't> {
    ReadContext {
        partition_trace: ctx.partition_trace,
        explain_only: ctx.explain_only,
        view_path: ctx.view_path,
        instr: ctx.instr.clone(),
        storage: ctx.storage.clone(),
        catalog_pin: ctx.catalog_pin.clone(),
        pending_stat_churn: ctx.pending_stat_churn,
        for_update: ctx
            .for_update
            .as_ref()
            .filter(|lock| lock.implicit_shared)
            .cloned(),
        virtual_relation: ctx.virtual_relation,
        subquery_runner: ctx.subquery_runner,
        ..ReadContext::new(
            ctx.txn,
            ctx.frozen,
            ctx.catalog,
            env,
            (ctx.binds, ctx.layout),
            match view.rights {
                trixdb_catalog::RightsPolicy::CurrentUser => std::sync::Arc::clone(&ctx.rights),
                trixdb_catalog::RightsPolicy::Definer => ctx
                    .rights
                    .definer(view.definer_name(), view.definer_owner_id()),
            },
            ctx.cancel.clone(),
        )
    }
}

/// Where an execution counts what it does. Opening a plan only to describe it
/// is not an execution, and its NULL parameters decide nothing.
fn execution_stats<'a>(
    ctx: &'a ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Option<&'a trixdb_ir::controls::PlanInstrumentation> {
    ctx.instr.as_deref().filter(|_| !frame.is_describing())
}

/// How a locking clause holds its rows, under the execution's `timeout`.
pub(super) fn lock_policy(
    spec: &LogicalLockSpec,
    timeout: Option<u64>,
) -> (trixdb_storage::LockMode, trixdb_storage::LockWait) {
    let mode = if spec.exclusive {
        trixdb_storage::LockMode::Exclusive
    } else {
        trixdb_storage::LockMode::Shared
    };
    let wait = match spec.wait {
        RowLockWait::Wait(limit) => {
            trixdb_storage::LockWait::Wait(timeout.map_or(limit, std::time::Duration::from_secs))
        }
        RowLockWait::NoWait => trixdb_storage::LockWait::NoWait,
        RowLockWait::SkipLocked => trixdb_storage::LockWait::SkipLocked,
    };
    (mode, wait)
}

fn lock_target(
    target: &LogicalLockTarget,
    timeout: Option<u64>,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<LockTarget, DbError> {
    let LogicalLockTarget {
        table,
        columns,
        spec,
    } = target;
    let (mode, wait) = lock_policy(spec, timeout);
    Ok(LockTarget {
        table: Arc::clone(table),
        partitions: scan_partitions(ctx, frame, table, &[])?
            .iter()
            .map(|partition| partition.id)
            .collect(),
        primary_key: table
            .primary_key
            .iter()
            .map(|column| columns[*column])
            .collect(),
        mode,
        wait,
        ranges: Vec::new(),
    })
}

/// The top filter of a single-table locking scan, when no key path was
/// precomputed from the scan template (unqualified comparisons and BETWEEN
/// stay as a filter above the base scan).
fn lock_scan_predicate(plan: &PhysicalPlan, table_id: u32) -> Option<&BoundExpr> {
    match plan {
        PhysicalPlan::Filter {
            input, predicate, ..
        } => match input.as_ref() {
            PhysicalPlan::Scan(spec) if spec.table.id == table_id => Some(predicate),
            _ => lock_scan_predicate(input, table_id),
        },
        _ => None,
    }
}

/// A scan without a subquery or early stop visits the complete table, even
/// when its residual filter rejects every row.
fn unfiltered_lock_scan(plan: &PhysicalPlan, table_id: u32) -> bool {
    match plan {
        PhysicalPlan::Scan(spec) => spec.table.id == table_id,
        PhysicalPlan::Filter {
            input, predicate, ..
        } => {
            fn has_subquery(expr: ExprRef<'_>) -> bool {
                if matches!(
                    expr.node(),
                    ExprKind::ScalarSubquery { .. }
                        | ExprKind::ScalarSubqueryEval { .. }
                        | ExprKind::InSubquery { .. }
                ) {
                    return true;
                }
                expr.try_for_each_child(|child| if has_subquery(child) { Err(()) } else { Ok(()) })
                    .is_err()
            }
            !has_subquery(predicate.as_ref()) && unfiltered_lock_scan(input, table_id)
        }
        PhysicalPlan::Project { input, .. }
        | PhysicalPlan::ProjectWithInputCarry { input, .. }
        | PhysicalPlan::Sort { input, .. }
        | PhysicalPlan::Distinct { input, .. }
        | PhysicalPlan::HashAggregate { input, .. } => unfiltered_lock_scan(input, table_id),
        _ => false,
    }
}

/// Collect the base-table scan paths under a locking read's child plan.
fn collect_scan_paths(plan: &PhysicalPlan, out: &mut Vec<(u32, AccessPath)>) {
    match plan {
        PhysicalPlan::Scan(spec) => out.push((spec.table.id, spec.path.clone())),
        PhysicalPlan::MergeJoin { left, right, .. }
        | PhysicalPlan::HashJoin { left, right, .. }
        | PhysicalPlan::NestedLoopJoin { left, right, .. } => {
            collect_scan_paths(left, out);
            collect_scan_paths(right, out);
        }
        PhysicalPlan::SetOp { left, right, .. } => {
            collect_scan_paths(left, out);
            collect_scan_paths(right, out);
        }
        PhysicalPlan::Filter { input, .. }
        | PhysicalPlan::SemiJoin { input, .. }
        | PhysicalPlan::Rownum { input, .. }
        | PhysicalPlan::RownumFilter { input, .. }
        | PhysicalPlan::ConnectBy { input, .. }
        | PhysicalPlan::IndexedNestedLoop { left: input, .. }
        | PhysicalPlan::LookupJoin { left: input, .. }
        | PhysicalPlan::UsingCoalesce { input, .. }
        | PhysicalPlan::HashAggregate { input, .. }
        | PhysicalPlan::Project { input, .. }
        | PhysicalPlan::ProjectWithInputCarry { input, .. }
        | PhysicalPlan::Distinct { input, .. }
        | PhysicalPlan::Sort { input, .. }
        | PhysicalPlan::Limit { input, .. }
        | PhysicalPlan::Window { input, .. }
        | PhysicalPlan::LockRows { input, .. } => collect_scan_paths(input, out),
        _ => {}
    }
}

/// The partitions of `table` a scan bounded on its partitioning column visits.
fn scan_partitions(
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
    table: &TableDef,
    bounds: &[(usize, trixdb_ir::CompareOp, trixdb_core::Value)],
) -> Result<Vec<PartitionMeta>, DbError> {
    partitions_for_scan(
        ctx.txn,
        ctx.catalog,
        table,
        bounds,
        execution_stats(ctx, frame),
    )
}

fn force_base_scan(ctx: &ReadContext<'_, '_>) -> bool {
    ctx.instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_base_scan)
}

fn open_scan(
    scan: &ScanNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
    reorder: Option<&Reorder>,
) -> Result<Opened, DbError> {
    let force_base = force_base_scan(ctx);
    let bound = bind_access(frame, &scan.access, &scan.table)?;
    let held = bound.is_some();
    let (path, bounds, exact, keys) = match bound {
        Some(bound) => {
            let ordered = reorder.map(|(walk, reverse)| (bound.keyed(walk), *reverse));
            (
                bound.path,
                bound.partition_bounds,
                scan.access.exact,
                ordered,
            )
        }
        None => {
            // The guard failed: decide from the values of this execution.
            let predicate = frame.option(&scan.predicate)?;
            let predicate = predicate.as_ref();
            (
                choose_access(&scan.table, predicate, force_base),
                partition_bounds(&scan.table, predicate),
                predicate.is_some_and(|p| exactly_enforced(p, &scan.table, force_base)),
                None,
            )
        }
    };
    let partitions = scan_partitions(ctx, frame, &scan.table, &bounds)?;
    if let Some(trace) = ctx.partition_trace {
        let total_partitions = if scan.table.partition.is_some() {
            scan_partitions_visible(ctx.txn, ctx.catalog, scan.table.id)?.len()
        } else {
            1
        };
        let estimate = super::cost::scan_explain_estimate(scan, ctx, frame);
        trace
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(PartitionScanTrace {
                schema: scan.table.schema.clone(),
                table: scan.table.name.clone(),
                access: match &path {
                    AccessPath::IndexRange {
                        index_id,
                        prefix,
                        lower,
                        upper,
                    } => {
                        let name = scan
                            .table
                            .usable_indexes()
                            .find(|index| index.id == *index_id)
                            .map_or("<unknown>", |index| index.name.as_str());
                        format!(
                            "SECONDARY {name} prefix={prefix:?} lower={lower:?} upper={upper:?}"
                        )
                    }
                    _ => format!("PRIMARY {path:?}"),
                },
                selected_partition_ids: partitions.iter().map(|p| p.id).collect(),
                selected_partition_names: partitions.iter().map(|p| p.name.clone()).collect(),
                selected_partitions: partitions.len(),
                total_partitions,
                estimated_rows: estimate.rows,
                estimated_bytes: estimate.bytes,
                statistics_generation: estimate.generation,
                statistics_sample_seed: estimate.sample_seed,
                statistics_confidence_bps: estimate.confidence_bps,
            });
    }
    let single_partition = partitions.len() == 1;
    let (path, reverse) = match keys.filter(|_| single_partition) {
        Some(ordered) => ordered,
        None => {
            let reverse = scan.desc_order_hint && path.is_row_range();
            (path, reverse)
        }
    };
    let plan = if ctx.explain_only {
        PhysicalPlan::EmptyVec {
            schema: scan.schema.to_vec(),
        }
    } else {
        PhysicalPlan::Scan(PhysicalScanSpec {
            narrowed: None,
            table: Arc::clone(&scan.table),
            partitions,
            path,
            reverse,
            needed_columns: scan.needed_columns.clone(),
            output_reachable: None,
            schema: scan.schema.clone(),
            filter: None,
        })
    };
    Ok(Opened {
        plan,
        enforced: scan
            .pushed_conjunct
            .filter(|_| !scan.owns_selection && exact)
            .into_iter()
            .collect(),
        exact_selection: scan.owns_selection && exact,
        held,
        single_partition,
    })
}

fn open_selection(
    selection: &SelectionNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
    reorder: Option<&Reorder>,
) -> Result<Opened, DbError> {
    let child = open_node(&selection.input, ctx, frame, reorder)?;
    // A filter the frame's values made trivially true is no filter.
    let is_true = |expr: &BoundExpr| matches!(expr.node(), ExprKind::Literal(Value::Bool(true)));
    let direct_filter = frame
        .option(&selection.direct_filter)?
        .filter(|expr| !is_true(expr));
    let mut conjuncts = selection
        .conjuncts
        .iter()
        .map(|conjunct| {
            Ok(LogicalConjunct {
                id: conjunct.id,
                expr: frame.expr(&conjunct.expr)?,
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    conjuncts.retain(|conjunct| !is_true(&conjunct.expr));

    let mut semi_joins = Vec::with_capacity(selection.semi_joins.len());
    if !selection.semi_joins.is_empty()
        && let Some(LogicalSubqueryBatch { captures }) = &selection.subqueries
    {
        let (evaluator, slot_types) = build_subquery_evaluator(captures, ctx)?;
        for (conjunct, plan) in &selection.semi_joins {
            let fallback = trixdb_ir::expr::rewrite_scalar_subqueries_lazy(
                &frame.expr(conjunct)?,
                &slot_types,
                &evaluator,
            )?;
            let inner = match &plan.program {
                Some(program) => program.lower(ctx, frame)?.plan,
                None => {
                    let logical = super::bind::bind_query(&plan.query, ctx, &plan.usage)?;
                    let logical = super::optimize(logical, ctx);
                    let compiled = super::access_path::compile_query(&logical, ctx)?;
                    open_query(&compiled, ctx, frame)?.plan
                }
            };
            semi_joins.push((inner, plan, fallback));
        }
    }

    let predicate = if child.exact_selection {
        None
    } else if direct_filter.is_some() {
        direct_filter
    } else if !conjuncts.is_empty() {
        let remaining = drop_enforced_conjuncts(conjuncts, &child.enforced);
        match (remaining, &selection.subqueries) {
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
        .map(|predicate| split_rownum_predicate(predicate, &selection.scope))
        .unwrap_or((None, None));

    let mut plan = child.plan;
    let ordinary_predicate =
        ordinary_predicate.and_then(|pred| push_into_joins(&mut plan, pred, ctx));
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
            eager: if semi.indexed {
                SEMI_JOIN_EAGER_ROWS
            } else {
                0
            },
            output_schema,
        };
    }
    if selection.has_rownum {
        let schema = Arc::clone(
            selection
                .rownum_schema
                .get_or_init(|| trixdb_executor::operators::rownum_schema(plan.output_schema())),
        );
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
    Ok(Opened {
        plan,
        enforced: child.enforced,
        exact_selection: false,
        held: child.held,
        single_partition: child.single_partition,
    })
}

fn open_join(
    join: &JoinNode,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
    reorder: Option<&Reorder>,
) -> Result<Opened, DbError> {
    let left = open_node(&join.left, ctx, frame, reorder)?;
    let (held, single_partition) = (left.held, left.single_partition);
    let enforced = left.enforced.clone();
    // Outer rows of a lookup join come out in the order they went in; no other
    // join keeps an order a sort could rely on.
    let opened = |plan, enforced| Opened {
        plan,
        enforced,
        exact_selection: false,
        held,
        single_partition,
    };
    Ok(match &join.strategy {
        JoinStrategy::Merge(spec) => {
            let partitions = scan_partitions(ctx, frame, &spec.right, &[])?;
            if !frame.is_describing() && (partitions.len() != 1 || !held || !single_partition) {
                return Err(DbError::Unsupported(
                    "forced merge join rejected: a scan spans partitions or lost its order".into(),
                ));
            }
            let right = PhysicalPlan::Scan(PhysicalScanSpec {
                narrowed: None,
                table: Arc::clone(&spec.right),
                partitions,
                path: AccessPath::IndexRange {
                    index_id: spec.index_id,
                    prefix: Vec::new(),
                    lower: None,
                    upper: None,
                },
                reverse: false,
                needed_columns: spec.needed_columns.clone(),
                output_reachable: Some(spec.output_reachable.clone()),
                schema: spec.right_schema.as_slice().into(),
                filter: None,
            });
            opened(
                PhysicalPlan::MergeJoin {
                    left: Box::new(left.plan),
                    right: Box::new(right),
                    left_key: spec.left_key,
                    right_key: spec.right_key,
                    domain: spec.domain,
                    residual: frame.option(&spec.residual)?,
                    schema: spec.schema.clone(),
                },
                enforced,
            )
        }
        JoinStrategy::Lookup(spec) => {
            let partitions = scan_partitions(ctx, frame, &spec.table, &[])?;
            let [partition] = partitions.as_slice() else {
                return Err(DbError::Internal(
                    "unpartitioned lookup table without its partition".into(),
                ));
            };
            if let Some(instr) = execution_stats(ctx, frame) {
                instr.stats.count(&instr.stats.join_lookup_scans, 1);
            }
            opened(
                PhysicalPlan::LookupJoin {
                    left: Box::new(left.plan),
                    table: Arc::clone(&spec.table),
                    partition: partition.id,
                    key: spec.key.clone(),
                    left_keys: spec.left_keys.clone(),
                    residual: frame.option(&spec.residual)?,
                    keep_unmatched: spec.keep_unmatched,
                    needed_columns: spec.needed_columns.clone(),
                    inner_filter: None,
                    schema: spec.schema.clone(),
                },
                enforced,
            )
        }
        JoinStrategy::Indexed(spec) => {
            // A failed hint conversion must never raise before the original
            // predicate is reached, including on an empty driving input.
            let right_predicate = frame.option(&spec.right_predicate).ok().flatten();
            let bounds = partition_bounds(&spec.table, right_predicate.as_ref());
            // Inspect the execution's selected partitions without charging
            // pruning counters for a path we may not choose.
            let pruning_disabled = ctx
                .instr
                .as_ref()
                .is_some_and(|i| i.controls.disable_pruning);
            let partitions = partitions_for_scan(
                ctx.txn,
                ctx.catalog,
                &spec.table,
                if pruning_disabled { &[] } else { &bounds },
                None,
            )?;
            let dynamic_partition = !pruning_disabled
                && matches!(
                    &spec.table.partition,
                    Some(trixdb_core::PartitionSpec::Interval { column_idx, .. })
                        if spec.right_keys.contains(column_idx)
                );
            let fanout = if dynamic_partition {
                1
            } else {
                partitions.len().max(1)
            };
            // An outer join probes per row only when a key selects its driving
            // rows: over a whole table, hashing the inner side once is cheaper,
            // and without statistics the cost check below cannot tell.
            let complete_primary = !spec.table.primary_key.is_empty()
                && spec
                    .table
                    .primary_key
                    .iter()
                    .all(|c| spec.right_keys.contains(c));
            let selective_driver = complete_primary && join.selective_driver;
            let unselective_outer =
                spec.keep_unmatched && !keyed_outer(&left.plan) && !selective_driver;
            let outer = super::cost::estimate_outer(&join.left, ctx, frame);
            let unknown_broad_fanout =
                fanout > 1 && outer.is_none() && !single_outer_row(&left.plan);
            if let Some(general) = &spec.hashed
                && !frame.is_describing()
                && !(spec.follows && partitions.len() == 1)
                && (unselective_outer
                    || unknown_broad_fanout
                    || outer.is_some_and(|outer| {
                        super::cost::prefer_hash(
                            &outer,
                            spec.left_keys[0],
                            &spec.table,
                            spec.right_keys[0],
                            fanout,
                            fanout > 1 && !single_outer_row(&left.plan),
                            ctx,
                        )
                    }))
            {
                if let Some(instr) = execution_stats(ctx, frame) {
                    instr.stats.count(&instr.stats.cost_hash_joins, 1);
                }
                return open_general(general, left, ctx, frame);
            }
            if let Some(instr) = execution_stats(ctx, frame) {
                instr.stats.count(&instr.stats.join_lookup_scans, 1);
            }
            let prefix_len = spec
                .table
                .primary_key
                .iter()
                .take_while(|column| spec.right_keys.contains(column))
                .count();
            let primary_bounds =
                primary_suffix_bounds(&spec.table, right_predicate.as_ref(), prefix_len);
            opened(
                PhysicalPlan::IndexedNestedLoop {
                    shapes: spec.shapes.clone(),
                    left: Box::new(left.plan),
                    table: Arc::clone(&spec.table),
                    partitions: scan_partitions(ctx, frame, &spec.table, &bounds)?,
                    primary_bounds,
                    left_keys: spec.left_keys.clone(),
                    right_keys: spec.right_keys.clone(),
                    residual: frame.option(&spec.residual)?,
                    schema: spec.schema.clone(),
                    needed_columns: spec.needed_columns.clone(),
                    left_key_types: spec.left_key_types.clone(),
                    output_reachable: spec.output_reachable.clone(),
                    keep_unmatched: spec.keep_unmatched,
                },
                enforced,
            )
        }
        JoinStrategy::General(general) => open_general(general, left, ctx, frame)?,
    })
}

/// Whether the rows driving `plan` are read through a key rather than a walk
/// of a whole table.
fn keyed_outer(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::Scan(scan) => !matches!(scan.path, AccessPath::Full),
        PhysicalPlan::Filter { input, .. } | PhysicalPlan::Project { input, .. } => {
            keyed_outer(input)
        }
        PhysicalPlan::IndexedNestedLoop { left, .. }
        | PhysicalPlan::LookupJoin { left, .. }
        | PhysicalPlan::HashJoin { left, .. }
        | PhysicalPlan::MergeJoin { left, .. } => keyed_outer(left),
        _ => false,
    }
}

/// Give a complete-key join a selectivity hint from its enclosing WHERE.
/// A CASE arm can refer to a unique column without the whole expression
/// being unique. This is a costing hint only and never removes a predicate
/// or limits the number of matching rows.
pub(super) fn mark_selective_join(node: &mut Node, predicate: ExprRef<'_>) {
    fn unique_column(table: &TableDef, column: usize) -> bool {
        table.partition.is_none()
            && (table.primary_key.as_slice() == [column]
                || table.usable_indexes().any(|index| {
                    index.unique
                        && index.state.enabled
                        && index.columns.len() == 1
                        && index.columns[0].column_idx == column
                }))
    }
    fn origin(node: &Node, column: usize) -> bool {
        fn projected(input: &Node, expr: ExprRef<'_>) -> bool {
            match expr.node() {
                ExprKind::Column { index, .. } => origin(input, *index),
                ExprKind::Case {
                    conditions,
                    else_result,
                    ..
                } => {
                    conditions
                        .iter()
                        .any(|(_, result)| projected(input, result))
                        || else_result.is_some_and(|result| projected(input, result))
                }
                _ => false,
            }
        }
        match node {
            Node::Scan(scan) => unique_column(&scan.table, column),
            Node::Selection(selection) => origin(&selection.input, column),
            Node::Project { input, exprs, .. } => exprs
                .get(column)
                .is_some_and(|expr| projected(input, expr.as_ref())),
            Node::View { query, .. } | Node::Nested(query) => origin(&query.body, column),
            Node::Join(join) => {
                let (table, width) = match &join.strategy {
                    JoinStrategy::Lookup(spec) => (&spec.table, spec.schema.len()),
                    JoinStrategy::Indexed(spec) => (&spec.table, spec.schema.len()),
                    _ => return false,
                };
                let Some(left_width) = width.checked_sub(table.columns.len()) else {
                    return false;
                };
                if column < left_width {
                    origin(&join.left, column)
                } else {
                    unique_column(table, column - left_width)
                }
            }
            _ => false,
        }
    }
    fn has_equality(node: &Node, predicate: ExprRef<'_>) -> bool {
        let constant = |expr: ExprRef<'_>| match expr.typed_bind().unwrap_or(expr).node() {
            ExprKind::Literal(value) => !value.is_null(),
            ExprKind::BindSlot { .. } => true,
            _ => false,
        };
        let unique = |expr: ExprRef<'_>| match expr.node() {
            ExprKind::Column { index, .. } => origin(node, *index),
            _ => false,
        };
        match predicate.node() {
            ExprKind::Binary {
                left,
                op: BinaryOp::And,
                right,
            } => has_equality(node, left) || has_equality(node, right),
            ExprKind::Binary {
                left,
                op: BinaryOp::Eq,
                right,
            } => (unique(left) && constant(right)) || (constant(left) && unique(right)),
            _ => false,
        }
    }
    if has_equality(node, predicate)
        && let Node::Join(join) = node
    {
        join.selective_driver = true;
    }
}

/// A point read of an unpartitioned table has at most one output row.
/// Partitioned point reads can produce one row per partition, so only the
/// single-partition case is a safe bound here.
fn single_outer_row(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::Scan(scan) => {
            scan.partitions.len() <= 1 && matches!(scan.path, AccessPath::Point(_))
        }
        PhysicalPlan::Filter { input, .. } | PhysicalPlan::Project { input, .. } => {
            single_outer_row(input)
        }
        _ => false,
    }
}

fn open_general(
    join: &GeneralJoin,
    left: Opened,
    ctx: &ReadContext<'_, '_>,
    frame: &Frame<'_>,
) -> Result<Opened, DbError> {
    let right = open_node(&join.right, ctx, frame, None)?;
    let evaluator = join
        .subqueries
        .as_ref()
        .map(|batch| build_subquery_evaluator(&batch.captures, ctx))
        .transpose()?;
    let condition = |expr: &Option<BoundExpr>| -> Result<Option<BoundExpr>, DbError> {
        let expr = frame.option(expr)?;
        match (expr, &evaluator) {
            (Some(expr), Some((evaluator, slot_types))) => {
                trixdb_ir::expr::rewrite_scalar_subqueries_lazy(&expr, slot_types, evaluator)
                    .map(Some)
            }
            (expr, _) => Ok(expr),
        }
    };
    let mut plan = if let Some((left_keys, right_keys, residual)) = &join.keys {
        PhysicalPlan::HashJoin {
            left: Box::new(left.plan),
            right: Box::new(right.plan),
            join_type: join.join_type,
            left_keys: left_keys.clone(),
            right_keys: right_keys.clone(),
            residual: condition(residual)?,
            schema: join.joined_schema.clone(),
        }
    } else {
        PhysicalPlan::NestedLoopJoin {
            left: Box::new(left.plan),
            right: Box::new(right.plan),
            join_type: join.join_type,
            predicate: condition(&join.predicate)?,
            schema: join.joined_schema.clone(),
        }
    };
    if !join.coalesce_pairs.is_empty() {
        plan = PhysicalPlan::UsingCoalesce {
            input: Box::new(plan),
            coalesce_pairs: join.coalesce_pairs.clone(),
            raw_width: join.joined_schema.len(),
            physical_width: join.physical_width,
            output_schema: join.output_schema.clone(),
        };
    }
    let mut enforced = left.enforced;
    if join.propagate_enforced {
        enforced.extend(right.enforced);
    }
    Ok(Opened {
        plan,
        enforced,
        exact_selection: false,
        held: left.held,
        single_partition: left.single_partition,
    })
}

/// Move the conjuncts of a WHERE predicate that read one join input only down
/// to that input, returning what has to stay above.
fn push_into_joins(
    plan: &mut PhysicalPlan,
    predicate: BoundExpr,
    ctx: &ReadContext<'_, '_>,
) -> Option<BoundExpr> {
    let mut conjuncts = Vec::new();
    collect_conjuncts(&predicate, &mut conjuncts);
    let mut remaining = None;
    for conjunct in conjuncts {
        if !(cannot_fail(conjunct) && push_conjunct(plan, conjunct, ctx)) {
            remaining = combine_and(remaining, Some(conjunct.to_expr()));
        }
    }
    remaining
}

/// Whether evaluating a predicate on rows the join would have discarded can
/// never raise: comparisons of same-typed columns and literals only.
pub(super) fn cannot_fail(expr: ExprRef<'_>) -> bool {
    fn text_operand(expr: ExprRef<'_>) -> bool {
        let expr = expr.typed_bind().unwrap_or(expr);
        if !matches!(
            expr.data_type(),
            trixdb_core::DataType::Varchar { .. }
                | trixdb_core::DataType::Collated { .. }
                | trixdb_core::DataType::Text(_)
        ) {
            return false;
        }
        match expr.node() {
            ExprKind::Column { .. } | ExprKind::Literal(_) => true,
            ExprKind::Scalar {
                func: trixdb_ir::expr::ScalarFunc::Lower | trixdb_ir::expr::ScalarFunc::Upper,
                args,
            } => args.len() == 1 && text_operand(args.at(0)),
            _ => false,
        }
    }
    let operand = |expr: ExprRef<'_>| {
        matches!(
            expr.typed_bind().unwrap_or(expr).node(),
            ExprKind::Column { .. } | ExprKind::Literal(_)
        )
    };
    let comparable = |a: ExprRef<'_>, b: ExprRef<'_>| {
        let column_literal = |a: ExprRef<'_>, b: ExprRef<'_>| {
            matches!(a.node(), ExprKind::Column { .. })
                && matches!(
                    b.typed_bind().unwrap_or(b).node(),
                    ExprKind::Literal(Value::Varchar(_))
                )
        };
        // A column compared with a text literal can use different declared
        // types. Resolve MySQL's collation first so moving the comparison
        // cannot expose an illegal collation mix on a discarded row.
        let text_comparison = text_operand(a)
            && text_operand(b)
            && (column_literal(a, b) || column_literal(b, a))
            && expr.env().is_none_or(|env| {
                matches!(
                    trixdb_ir::mysql::compare_mode(
                        "=",
                        &trixdb_ir::mysql::Ty::of(a),
                        &trixdb_ir::mysql::Ty::of(b),
                        (true, true),
                        env.connection_collation
                    ),
                    Ok(trixdb_ir::mysql::CompareMode::Text(_))
                )
            });
        text_comparison
            || (operand(a)
                && operand(b)
                && super::access_path::hash_join_types_compatible(&a.data_type(), &b.data_type()))
    };
    match expr.node() {
        ExprKind::Binary { left, op, right } => match op {
            BinaryOp::And | BinaryOp::Or => cannot_fail(left) && cannot_fail(right),
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq => comparable(left, right),
            _ => false,
        },
        ExprKind::IsNull { expr, .. } => operand(expr),
        ExprKind::Between {
            expr, low, high, ..
        } => comparable(expr, low) && comparable(expr, high),
        ExprKind::InList { expr, list, .. } => list.iter().all(|item| comparable(expr, item)),
        ExprKind::Like { expr, pattern, .. } => text_operand(expr) && text_operand(pattern),
        _ => false,
    }
}

/// Push one conjunct below the topmost join of `plan`, if it reads only one
/// side and filtering that side first cannot change the join's result.
fn push_conjunct(
    plan: &mut PhysicalPlan,
    conjunct: ExprRef<'_>,
    ctx: &ReadContext<'_, '_>,
) -> bool {
    let mut columns = Vec::new();
    trixdb_ir::expr::collect_expr_columns(conjunct, &mut columns);
    let (Some(first), Some(last)) = (columns.iter().copied().min(), columns.iter().copied().max())
    else {
        return false;
    };
    match plan {
        PhysicalPlan::Filter { input, .. } => push_conjunct(input, conjunct, ctx),
        // Joins that run in another order than written.
        PhysicalPlan::Project { input, exprs, .. } => {
            let Some(conjunct) = through_columns(conjunct, exprs) else {
                return false;
            };
            push_into_input(input, conjunct, ctx);
            true
        }
        PhysicalPlan::LookupJoin {
            left,
            table,
            keep_unmatched,
            inner_filter,
            ..
        } => {
            let width = left.output_schema().len();
            if last < width {
                push_into_input(left, conjunct.to_expr(), ctx);
                true
            } else if first >= width && !*keep_unmatched && last < width + table.columns.len() {
                let Some(shifted) = unshift_columns(conjunct.to_expr(), width) else {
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
                push_into_input(left, conjunct.to_expr(), ctx);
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
                push_into_input(left, conjunct.to_expr(), ctx);
                true
            } else if first >= width && inner && last < width + right.output_schema().len() {
                let Some(shifted) = unshift_columns(conjunct.to_expr(), width) else {
                    return false;
                };
                push_into_input(right, shifted, ctx);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// `expr` over the input of a projection, if it reads columns that are only
/// passed on.
fn through_columns(expr: ExprRef<'_>, exprs: &[BoundExpr]) -> Option<BoundExpr> {
    if let ExprKind::Column { index, .. } = expr.node() {
        return exprs
            .get(*index)
            .filter(|from| matches!(from.node(), ExprKind::Column { .. }))
            .cloned();
    }
    trixdb_ir::expr::map_bound_children(expr, |child| {
        through_columns(child, exprs)
            .ok_or_else(|| DbError::Internal("predicate reads a computed column".into()))
    })
    .ok()
}

/// Filter a join input by `conjunct`, as far down as it can go.
fn push_into_input(plan: &mut PhysicalPlan, conjunct: BoundExpr, ctx: &ReadContext<'_, '_>) {
    if push_conjunct(plan, conjunct.as_ref(), ctx) {
        return;
    }
    // A full scan has no key constraints to preserve. Replan the pushed
    // predicate so it can drive the join rather than merely filter its rows.
    if let PhysicalPlan::Scan(scan) = plan
        && matches!(scan.path, AccessPath::Full)
        && scan.filter.is_none()
    {
        scan.path = choose_access(&scan.table, Some(&conjunct), force_base_scan(ctx));
        scan.filter = Some(conjunct);
        return;
    }
    if let PhysicalPlan::Filter { predicate, .. } = plan {
        let existing = std::mem::replace(predicate, conjunct.clone());
        *predicate = BoundExpr::binary(existing, BinaryOp::And, conjunct);
        return;
    }
    let output_schema = plan.output_schema().to_vec();
    let input = std::mem::replace(plan, PhysicalPlan::EmptyVec { schema: Vec::new() });
    *plan = PhysicalPlan::Filter {
        input: Box::new(input),
        predicate: conjunct,
        output_schema,
    };
}

/// Rebind columns of a joined row to the right input's own row.
fn unshift_columns(expr: BoundExpr, width: usize) -> Option<BoundExpr> {
    if let ExprKind::Column {
        index,
        data_type,
        declared,
    } = expr.node()
    {
        return Some(BoundExpr::column(
            index.checked_sub(width)?,
            data_type.clone(),
            declared.clone(),
        ));
    }
    trixdb_ir::expr::map_bound_children(&expr, |child| {
        unshift_columns(child.to_expr(), width)
            .ok_or_else(|| DbError::Internal("predicate crosses join inputs".into()))
    })
    .ok()
}

pub(super) fn collect_conjuncts<'a>(expr: impl Into<ExprRef<'a>>, out: &mut Vec<ExprRef<'a>>) {
    let expr = expr.into();
    if let ExprKind::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr.node()
    {
        collect_conjuncts(left, out);
        collect_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

pub(super) fn combine_and(left: Option<BoundExpr>, right: Option<BoundExpr>) -> Option<BoundExpr> {
    match (left, right) {
        (Some(left), Some(right)) => Some(BoundExpr::binary(left, BinaryOp::And, right)),
        (Some(expr), None) | (None, Some(expr)) => Some(expr),
        (None, None) => None,
    }
}

fn drop_enforced_conjuncts(
    conjuncts: Vec<LogicalConjunct>,
    enforced: &[ConjunctId],
) -> Option<BoundExpr> {
    conjuncts
        .into_iter()
        .filter(|conjunct| !enforced.contains(&conjunct.id))
        .fold(None, |combined, conjunct| {
            combine_and(combined, Some(conjunct.expr))
        })
}

pub(super) fn mentions_rownum<'a>(expr: impl Into<ExprRef<'a>>, scope: &Scope) -> bool {
    let expr = expr.into();
    match expr.node() {
        ExprKind::Column { index, .. } => scope
            .columns
            .get(*index)
            .is_some_and(|column| column.name == "ROWNUM"),
        _ => child_exprs(expr)
            .into_iter()
            .any(|child| mentions_rownum(child, scope)),
    }
}

fn split_rownum_predicate(
    expr: BoundExpr,
    scope: &Scope,
) -> (Option<BoundExpr>, Option<BoundExpr>) {
    if !mentions_rownum(&expr, scope) {
        return (Some(expr), None);
    }
    if let ExprKind::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr.node()
    {
        let (left_ordinary, left_rownum) = split_rownum_predicate(left.to_expr(), scope);
        let (right_ordinary, right_rownum) = split_rownum_predicate(right.to_expr(), scope);
        return (
            combine_and(left_ordinary, right_ordinary),
            combine_and(left_rownum, right_rownum),
        );
    }
    (None, Some(expr))
}
