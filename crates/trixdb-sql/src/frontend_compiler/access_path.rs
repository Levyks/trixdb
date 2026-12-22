//! Physical decisions (`LogicalQuery -> CompiledQuery`), made once per
//! program: access paths over parameter slots, MergeJoin / LookupJoin /
//! IndexedNestedLoop / HashJoin / NestedLoop selection, semi-join
//! decorrelation and Sort elimination. Nothing here reads a row or a value;
//! [`super::compiled`] opens the result for each execution.

use std::sync::Arc;

use crate::frontend::CatalogScope;
use crate::frontend::expr_utils::lookup_types_exactly_compatible;
use trixdb_core::numeric::NumericDomain;
use trixdb_core::{DataType, DbError, Domain};
use trixdb_executor::UniqueKey;
use trixdb_ir::BinaryOp;
use trixdb_ir::Scope;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, SortKey};
use trixdb_ir::spec::JoinType;
use trixdb_planner::access::{AccessTemplate, ScanOrderKey, equality_key_ordering, probe_shapes};
use trixdb_planner::logical::{LogicalRightJoinCandidate, LogicalTableScan};

use super::compiled::{
    CompiledQuery, CompiledSort, GeneralJoin, IndexedSpec, JoinNode, JoinStrategy, LateralNode,
    LookupSpec, MergeSpec, Node, Reorder, ScanNode, SelectionNode, collect_conjuncts, combine_and,
    mentions_rownum, view_context,
};
use super::{LogicalPlan, LogicalQuery, LogicalSubqueryBatch, ReadContext};
use crate::catalog::TableDef;

/// The order a compiled node delivers its rows in: ascending input positions
/// and whether the walk is reversed.
type ScanOrdering = Option<(Vec<usize>, bool)>;

struct Lowered {
    node: Node,
    scan_ordering: ScanOrdering,
}

impl Lowered {
    fn unordered(node: Node) -> Self {
        Self {
            node,
            scan_ordering: None,
        }
    }
}

pub(crate) fn compile_query(
    logical: &LogicalQuery,
    ctx: &ReadContext<'_, '_>,
) -> Result<CompiledQuery, DbError> {
    if let Some(instr) = &ctx.instr {
        instr.stats.count(&instr.stats.plan_lowerings, 1);
    }
    compile_block(logical, ctx)
}

fn compile_block(
    logical: &LogicalQuery,
    ctx: &ReadContext<'_, '_>,
) -> Result<CompiledQuery, DbError> {
    let body = compile_node(&logical.body, ctx, false)?;
    let output_width = logical.output_schema.len();
    let needs_sorted_input = logical
        .row_limit
        .as_ref()
        .is_some_and(|limit| limit.needs_sorted_input());
    let sort = if logical.order_by.is_some() || needs_sorted_input {
        let keys = logical.order_by.clone().unwrap_or_default();
        let elide = if needs_sorted_input {
            None
        } else if body
            .scan_ordering
            .as_ref()
            .is_some_and(|(ordering, scan_desc)| {
                keys.len() <= ordering.len()
                    && keys.iter().enumerate().all(|(position, key)| {
                        key.desc == *scan_desc
                            && resolve_scan_position(&key.expr, &logical.projection, output_width)
                                == Some(ordering[position])
                    })
            })
        {
            Some(None)
        } else {
            order_from_scan(
                &body.node,
                &keys,
                &logical.projection,
                output_width,
                logical
                    .row_limit
                    .as_ref()
                    .is_some_and(|limit| limit.count.is_some()),
                ctx,
            )
            .map(Some)
        };
        Some(CompiledSort { keys, elide })
    } else {
        None
    };
    Ok(CompiledQuery {
        recursion: logical.recursion.clone(),
        body: body.node,
        output_schema: logical.output_schema.clone(),
        sort,
        carry_input_for_order: logical.carry_input_for_order,
        row_limit: logical.row_limit.clone(),
        deferred_projection: logical.deferred_projection.clone(),
    })
}

/// The walk of the single base-table scan under a projection that yields
/// `keys` order. Only nodes that keep both the order and the column positions
/// of that scan are passed through.
fn order_from_scan(
    node: &Node,
    keys: &[SortKey],
    projection: &[BoundExpr],
    output_width: usize,
    limited: bool,
    ctx: &ReadContext<'_, '_>,
) -> Option<Reorder> {
    if ctx.explain_only || force_base_scan(ctx) {
        return None;
    }
    let keys = keys
        .iter()
        .map(|key| {
            Some(ScanOrderKey {
                column: resolve_scan_position(&key.expr, projection, output_width)?,
                desc: key.desc,
                nulls_first: key.nulls_first,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let mut referenced = Vec::new();
    for expr in projection {
        trixdb_ir::expr::collect_expr_columns(expr, &mut referenced);
    }
    let mut node = node;
    loop {
        match node {
            Node::Project { input, .. } | Node::LockRows { input, .. } => node = input,
            Node::Selection(selection) => {
                if selection.has_rownum {
                    // A row-number filter depends on the order rows arrive in,
                    // and so does a number something reads.
                    let rownum = selection.input_width;
                    let filtered = selection
                        .conjuncts
                        .iter()
                        .map(|conjunct| &conjunct.expr)
                        .chain(&selection.direct_filter)
                        .any(|expr| mentions_rownum(expr, &selection.scope));
                    if filtered
                        || referenced.contains(&rownum)
                        || keys.iter().any(|key| key.column == rownum)
                    {
                        return None;
                    }
                }
                node = &selection.input;
            }
            Node::Join(join) if matches!(join.strategy, JoinStrategy::Lookup(_)) => {
                node = &join.left;
            }
            Node::Scan(scan) => {
                let ordered = scan.access.ordered(&scan.table, &keys, limited)?;
                return Some((ordered.path, ordered.reverse));
            }
            _ => return None,
        }
    }
}

/// `count_only` marks the input of a lone `COUNT(*)`: a join reached through
/// selections then only has to produce its cardinality.
fn compile_node(
    node: &LogicalPlan,
    ctx: &ReadContext<'_, '_>,
    count_only: bool,
) -> Result<Lowered, DbError> {
    Ok(match node {
        LogicalPlan::Dual { output_schema } => {
            Lowered::unordered(Node::Dual(output_schema.clone()))
        }
        LogicalPlan::WorkingTable {
            name,
            output_schema,
        } => Lowered::unordered(Node::WorkingTable(name.clone(), output_schema.clone())),
        LogicalPlan::Lateral {
            left,
            right,
            left_scope,
            predicate,
            keep_unmatched,
            right_width,
            output_schema,
        } => Lowered::unordered(Node::Lateral(Box::new(LateralNode {
            left: compile_node(left, ctx, false)?.node,
            right: Arc::clone(right),
            left_scope: left_scope.clone(),
            predicate: predicate.clone(),
            keep_unmatched: *keep_unmatched,
            right_width: *right_width,
            schema: output_schema.clone(),
        }))),
        LogicalPlan::TableScan(scan) => compile_table_scan(scan, ctx),
        LogicalPlan::SysRelScan(sys) => Lowered::unordered(Node::Dictionary {
            parts: sys.parts.clone(),
            columns: sys.columns.clone(),
            needed: sys.needed_columns.clone(),
            filters: sys.filters.clone(),
        }),
        LogicalPlan::TableFunction(function) => Lowered::unordered(Node::TableFunction {
            plan: function.plan.clone(),
            args: function.args.clone(),
            schema: function.output_schema.clone(),
        }),
        LogicalPlan::Derived {
            query,
            output_schema: _,
        } => Lowered::unordered(Node::Nested(Box::new(compile_block(query, ctx)?))),
        LogicalPlan::View(view) => {
            let view_ctx = view_context(ctx, view.env.as_ref(), &view.view);
            Lowered::unordered(Node::View {
                view: Arc::clone(&view.view),
                env: view.env.clone(),
                query: Box::new(compile_block(&view.query, &view_ctx)?),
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
        } => Lowered::unordered(Node::ConnectBy {
            input: Box::new(compile_node(input, ctx, false)?.node),
            condition: condition.clone(),
            start_with: start_with.clone(),
            nocycle: *nocycle,
            has_prior: *has_prior,
            scan_width: *scan_width,
            extras: extras.clone(),
            schema: output_schema.clone(),
        }),
        LogicalPlan::Join {
            left,
            right,
            join_type,
            predicate,
            subqueries,
            coalesce_pairs,
            left_width,
            right_width,
            left_scope,
            merged_scope,
            output_schema,
            right_candidate,
            propagate_enforced,
            in_order: _,
        } => {
            let right_candidate = right_candidate.as_ref().map(|candidate| {
                let mut candidate = candidate.clone();
                candidate.count_only |= count_only;
                candidate
            });
            let left = compile_node(left, ctx, false)?;
            let general = || -> Result<GeneralJoin, DbError> {
                let keys = if *join_type == JoinType::Cross {
                    None
                } else {
                    predicate
                        .as_ref()
                        .and_then(|pred| extract_hash_join(pred, *left_width))
                };
                Ok(GeneralJoin {
                    right: compile_node(right, ctx, false)?.node,
                    join_type: *join_type,
                    predicate: predicate.clone(),
                    subqueries: subqueries.clone(),
                    keys,
                    joined_schema: merged_scope.column_meta(true),
                    coalesce_pairs: coalesce_pairs.clone(),
                    physical_width: left_width + right_width,
                    output_schema: output_schema.clone(),
                    propagate_enforced: *propagate_enforced,
                })
            };
            // Locking each base scan requires a visible scan on both sides;
            // lookup joins otherwise hide the right-hand access from lock planning.
            let candidate = right_candidate.as_ref().filter(|_| {
                !propagate_enforced
                    && !ctx
                        .for_update
                        .as_ref()
                        .is_some_and(|lock| lock.implicit_shared)
            });
            let mut scan_ordering = None;
            let strategy = if let Some(cand) = candidate
                && let Some(spec) = check_merge_join(
                    right,
                    &left.scan_ordering,
                    left_scope,
                    merged_scope,
                    *join_type,
                    cand,
                    ctx,
                )? {
                JoinStrategy::Merge(Box::new(spec))
            } else if let Some(cand) = candidate
                && coalesce_pairs.is_empty()
                && let Some(lookup) = check_unique_lookup(left_scope, *join_type, cand, ctx)
            {
                // Outer rows come out in the order they went in.
                scan_ordering = left.scan_ordering.clone();
                let (needed_columns, _) = right_columns(right, &lookup.table);
                JoinStrategy::Lookup(Box::new(LookupSpec {
                    table: lookup.table,
                    key: lookup.key,
                    left_keys: lookup.left_keys,
                    residual: lookup.residual,
                    keep_unmatched: *join_type == JoinType::Left,
                    needed_columns,
                    schema: merged_scope.column_meta(true),
                }))
            } else if let Some(cand) = candidate
                && !matches!(right.as_ref(), LogicalPlan::TableScan(scan) if scan.owns_selection)
                && let Some(plan) = check_indexed_nested_loop(left_scope, *join_type, cand, ctx)
            {
                let (needed_columns, output_reachable) = right_columns(right, &plan.table);
                let left_key_types = plan
                    .left_keys
                    .iter()
                    .map(|index| left_scope.columns[*index].data_type.clone())
                    .collect();
                let shapes = if force_base_scan(ctx) {
                    Vec::new()
                } else {
                    probe_shapes(&plan.table, &plan.right_keys)
                };
                JoinStrategy::Indexed(Box::new(IndexedSpec {
                    shapes,
                    right_predicate: match right.as_ref() {
                        LogicalPlan::TableScan(scan) => scan.scan_predicate.clone(),
                        _ => None,
                    },
                    follows: left.scan_ordering.as_ref().is_some_and(|(order, desc)| {
                        !desc
                            && plan
                                .left_keys
                                .iter()
                                .zip(&plan.right_keys)
                                .any(|(left, right)| {
                                    order.first() == Some(left)
                                        && plan.table.primary_key.first() == Some(right)
                                })
                    }),
                    hashed: if cand.count_only && plan.table.partition.is_none() {
                        None
                    } else {
                        Some(general()?)
                    },
                    table: plan.table,
                    left_keys: plan.left_keys,
                    right_keys: plan.right_keys,
                    residual: plan.residual,
                    schema: merged_scope.column_meta(true),
                    needed_columns,
                    left_key_types,
                    output_reachable,
                    keep_unmatched: *join_type == JoinType::Left,
                }))
            } else {
                JoinStrategy::General(Box::new(general()?))
            };
            Lowered {
                node: Node::Join(Box::new(JoinNode {
                    left: left.node,
                    strategy,
                    selective_driver: false,
                })),
                scan_ordering,
            }
        }
        LogicalPlan::Selection {
            input,
            scope,
            direct_filter,
            post_conjuncts,
            subqueries,
            has_rownum,
        } => {
            let mut child = compile_node(input, ctx, count_only)?;
            for predicate in direct_filter
                .iter()
                .chain(post_conjuncts.iter().map(|c| &c.expr))
            {
                super::compiled::mark_selective_join(&mut child.node, predicate.as_ref());
            }
            // `EXISTS` / `IN` conjuncts that can become semi-joins leave the
            // ordinary predicate.
            let mut conjuncts = post_conjuncts.clone();
            let mut semi_joins = Vec::new();
            if let Some(LogicalSubqueryBatch { captures }) = subqueries
                && !ctx.explain_only
                && ctx.subquery_outer.is_none()
            {
                conjuncts.retain(|conjunct| {
                    match super::semijoin::decorrelate(&conjunct.expr, captures, ctx) {
                        Some(plan) => {
                            semi_joins.push((conjunct.expr.clone(), plan));
                            false
                        }
                        None => true,
                    }
                });
            }
            Lowered {
                node: Node::Selection(Box::new(SelectionNode {
                    input: child.node,
                    rownum_schema: std::sync::OnceLock::new(),
                    input_width: input.output_schema().len(),
                    scope: scope.clone(),
                    direct_filter: direct_filter.clone(),
                    conjuncts,
                    semi_joins,
                    subqueries: subqueries.clone(),
                    has_rownum: *has_rownum,
                })),
                scan_ordering: child.scan_ordering,
            }
        }
        LogicalPlan::LockRows { input, targets } => {
            let child = compile_node(input, ctx, false)?;
            Lowered {
                node: Node::LockRows {
                    input: Box::new(child.node),
                    targets: targets.clone(),
                },
                scan_ordering: child.scan_ordering,
            }
        }
        LogicalPlan::Aggregate {
            input,
            input_width,
            group_exprs,
            grouping_sets,
            specs,
            subqueries,
            output_exprs,
            having,
            physical_schema,
            carry_input_for_order,
        } => {
            let lone_count = group_exprs.is_empty()
                && grouping_sets.is_none()
                && matches!(specs.as_slice(), [spec] if spec.func == trixdb_ir::expr::AggregateFunc::Count
                    && spec.arg.is_none()
                    && !spec.distinct);
            Lowered::unordered(Node::Aggregate {
                input: Box::new(compile_node(input, ctx, lone_count)?.node),
                input_width: *input_width,
                group_exprs: group_exprs.clone(),
                grouping_sets: grouping_sets.clone(),
                specs: specs.clone(),
                subqueries: subqueries.clone(),
                output_exprs: output_exprs.clone(),
                having: having.clone(),
                schema: physical_schema.clone(),
                carry_input_for_order: *carry_input_for_order,
            })
        }
        LogicalPlan::Project {
            input,
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        } => {
            let child = compile_node(input, ctx, false)?;
            Lowered {
                node: Node::Project {
                    input: Box::new(child.node),
                    exprs: exprs.clone(),
                    subqueries: subqueries.clone(),
                    schema: physical_schema.clone(),
                    carry_input_for_order: *carry_input_for_order,
                },
                scan_ordering: child.scan_ordering,
            }
        }
        LogicalPlan::Permute {
            input,
            columns,
            output_schema,
        } => {
            let types = input.output_schema();
            let exprs = columns
                .iter()
                .map(|column| {
                    let from = &types[*column];
                    BoundExpr::column(*column, from.data_type.clone(), from.name.clone())
                })
                .collect();
            let child = compile_node(input, ctx, false)?;
            Lowered {
                node: Node::Project {
                    input: Box::new(child.node),
                    exprs,
                    subqueries: None,
                    schema: output_schema.clone(),
                    carry_input_for_order: false,
                },
                scan_ordering: child.scan_ordering.and_then(|(ordering, desc)| {
                    let ordering = ordering
                        .iter()
                        .map(|from| columns.iter().position(|column| column == from))
                        .collect::<Option<_>>()?;
                    Some((ordering, desc))
                }),
            }
        }
        LogicalPlan::Window {
            input,
            specs,
            output_schema,
        } => Lowered::unordered(Node::Window {
            input: Box::new(compile_node(input, ctx, false)?.node),
            specs: specs.clone(),
            schema: output_schema.clone(),
        }),
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => Lowered::unordered(Node::Distinct {
            input: Box::new(compile_node(input, ctx, false)?.node),
            width: *width,
            schema: output_schema.clone(),
        }),
        LogicalPlan::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => Lowered::unordered(Node::SetOp {
            left: Box::new(compile_node(left, ctx, false)?.node),
            right: Box::new(compile_node(right, ctx, false)?.node),
            op: *op,
            left_coercions: left_coercions.clone(),
            right_coercions: right_coercions.clone(),
            schema: output_schema.clone(),
        }),
    })
}

fn force_base_scan(ctx: &ReadContext<'_, '_>) -> bool {
    ctx.instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_base_scan)
}

fn compile_table_scan(scan: &LogicalTableScan, ctx: &ReadContext<'_, '_>) -> Lowered {
    let access = AccessTemplate::compile(
        &scan.table,
        scan.scan_predicate.as_ref(),
        force_base_scan(ctx),
    );
    let reverse = scan.desc_order_hint && access.path.is_row_range();
    // A single-value index range is ordered by primary key; row ranges are
    // ordered by it whenever the plan reads rows at all. Holding this for one
    // partition only is checked when the scan is opened.
    let row_order = !ctx.explain_only && access.path.yields_row_order();
    let scan_ordering = ((row_order || equality_key_ordering(&scan.table, &access.path).is_some())
        && !scan.table.primary_key.is_empty()
        && scan
            .table
            .primary_key
            .iter()
            .all(|position| !scan.table.columns[*position].nullable))
    .then(|| (scan.table.primary_key.clone(), !ctx.explain_only && reverse));
    Lowered {
        node: Node::Scan(Box::new(ScanNode {
            table: Arc::clone(&scan.table),
            predicate: scan.scan_predicate.clone(),
            access,
            needed_columns: scan.needed_columns.clone(),
            schema: scan.scan_schema.as_slice().into(),
            pushed_conjunct: scan.pushed_conjunct,
            owns_selection: scan.owns_selection,
            desc_order_hint: scan.desc_order_hint,
        })),
        scan_ordering,
    }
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
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    residual: Option<BoundExpr>,
}

/// The forced merge join, or why it cannot be run.
fn check_merge_join(
    right: &LogicalPlan,
    left_ordering: &ScanOrdering,
    left_scope: &Scope,
    merged_scope: &Scope,
    join_type: JoinType,
    cand: &LogicalRightJoinCandidate,
    ctx: &ReadContext<'_, '_>,
) -> Result<Option<MergeSpec>, DbError> {
    let forced = ctx
        .instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_merge_join);
    if !forced {
        return Ok(None);
    }
    let reject = |reason: &str| -> Result<Option<MergeSpec>, DbError> {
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
    let Some(index_id) = table
        .usable_indexes()
        .find(|index| {
            index
                .columns
                .first()
                .is_some_and(|column| column.column_idx == right_key && !column.desc)
        })
        .map(|index| index.id)
    else {
        return reject("right table has no ascending index led by the join key");
    };
    let (needed_columns, output_reachable) = right_columns(right, &table);
    let right_schema = table.scope(Some(cand.qualifier.clone())).column_meta(true);
    Ok(Some(MergeSpec {
        index_id,
        needed_columns,
        output_reachable,
        right_schema,
        left_key,
        right_key,
        domain: domain.expect("matched above"),
        residual,
        schema: merged_scope.column_meta(true),
        right: table,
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
    // A unique key is local to a partition. LookupJoin assumes one physical
    // partition and cannot establish global uniqueness across partitions.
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
            .then(|| {
                columns
                    .into_iter()
                    .map(pair_for)
                    .collect::<Option<Vec<_>>>()
            })
            .flatten()
    };
    let (key, pairs) = match pairs_for(table.primary_key.clone()) {
        Some(pairs) => (UniqueKey::Primary, pairs),
        None => table
            .usable_indexes()
            .filter(|index| index.unique && index.state.enabled)
            .find_map(|index| {
                let columns = index.columns.iter().map(|c| c.column_idx).collect();
                Some((UniqueKey::Index(index.clone()), pairs_for(columns)?))
            })?,
    };
    // Equalities the key does not use still have to hold.
    for (pair, (left, right)) in left_keys.iter().zip(&right_keys).enumerate() {
        if !pairs.contains(&pair) {
            let equality = BoundExpr::binary(
                BoundExpr::column(
                    *left,
                    left_scope.columns[*left].data_type.clone(),
                    left_scope.columns[*left].declared.clone(),
                ),
                BinaryOp::Eq,
                BoundExpr::column(
                    left_width + right,
                    table.columns[*right].data_type.clone(),
                    table.columns[*right].declared.clone(),
                ),
            );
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

fn check_indexed_nested_loop(
    left_scope: &Scope,
    join_type: JoinType,
    cand: &LogicalRightJoinCandidate,
    ctx: &ReadContext<'_, '_>,
) -> Option<SelectedRightJoinPlan> {
    if !matches!(join_type, JoinType::Inner | JoinType::Left) || ctx.explain_only {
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
    // Locking reads require visible base scans on both sides of the join.
    if table.partition.is_some() && (ctx.for_update.is_some() || !ctx.row_locks.is_empty()) {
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
        left_keys,
        right_keys,
        residual,
    })
}

fn ordered_lookup_access(table: &TableDef, column_idx: usize) -> bool {
    table.primary_key.first().copied() == Some(column_idx)
        || table.usable_indexes().any(|index| {
            index
                .columns
                .first()
                .is_some_and(|column| column.column_idx == column_idx)
        })
}

pub(super) fn hash_join_types_compatible(left: &DataType, right: &DataType) -> bool {
    fn numeric(data_type: &DataType) -> bool {
        matches!(
            data_type,
            DataType::Decimal { .. }
                | DataType::BinaryDecimal { .. }
                | DataType::Int64
                | DataType::Float64
                | DataType::Float32
        )
    }
    if numeric(left) && numeric(right) {
        return true;
    }
    if matches!((left, right),
        (DataType::Collated { collation: a, .. }, DataType::Collated { collation: b, .. }) if a == b
    ) {
        return true;
    }
    matches!(
        (left, right),
        (
            DataType::Varchar { .. } | DataType::Text(_),
            DataType::Varchar { .. } | DataType::Text(_)
        ) | (DataType::Timestamp { .. }, DataType::Timestamp { .. })
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp { .. }, DataType::Date)
            | (DataType::Date, DataType::Timestamp { .. })
            | (
                DataType::Bytes | DataType::Blob | DataType::Raw { .. },
                DataType::Bytes | DataType::Blob | DataType::Raw { .. }
            )
            | (DataType::Bool, DataType::Bool)
    )
}

/// The two columns an equality compares, when equal keys are equal values.
pub(super) fn key_equality(expr: ExprRef<'_>) -> Option<(usize, usize)> {
    // MySQL text equality carries the chosen collation in the operator.
    // A key probe or hash is valid only when both column keys use that
    // exact collation. Other comparison modes remain residual predicates.
    let operands = match expr.node() {
        ExprKind::Binary { left, op: BinaryOp::Eq, right } => Some((left, right)),
        ExprKind::Scalar {
            func: trixdb_ir::expr::ScalarFunc::MySql(call),
            args,
        } if args.len() == 2 => {
            match call.func {
                trixdb_ir::mysql::Func::Compare(
                    trixdb_ir::CompareOp::Eq,
                    trixdb_ir::mysql::CompareMode::Text(collation),
                ) if [args.at(0), args.at(1)].iter().all(|arg|
                    matches!(arg.data_type(), DataType::Collated { collation: c, .. } if c == collation)
                ) => Some((args.at(0), args.at(1))),
                _ => None,
            }
        }
        _ => None,
    };
    let (left, right) = operands?;
    let (
        ExprKind::Column {
            index: left,
            data_type: left_type,
            ..
        },
        ExprKind::Column {
            index: right,
            data_type: right_type,
            ..
        },
    ) = (left.node(), right.node())
    else {
        return None;
    };
    hash_join_types_compatible(left_type, right_type).then_some((*left, *right))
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
        let key = key_equality(conjunct).and_then(|(one, other)| {
            match (one < left_width, other < left_width) {
                (true, false) => Some((one, other - left_width)),
                (false, true) => Some((other, one - left_width)),
                _ => None,
            }
        });
        if let Some((left, right)) = key {
            left_keys.push(left);
            right_keys.push(right);
        } else {
            residual = combine_and(residual, Some(conjunct.to_expr()));
        }
    }

    (!left_keys.is_empty()).then_some((left_keys, right_keys, residual))
}

fn resolve_scan_position(
    expr: &BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Option<usize> {
    let ExprKind::Column { index, .. } = expr.node() else {
        return None;
    };
    if *index < output_width {
        if *index < projection.len() {
            let ExprKind::Column {
                index: scan_position,
                ..
            } = projection[*index].node()
            else {
                return None;
            };
            return Some(*scan_position);
        }
        return None;
    }
    Some(*index - output_width)
}
