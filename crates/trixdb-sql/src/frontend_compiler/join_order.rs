//! The order inner joins run in.
//!
//! A block's `FROM` list and its inner joins name one set of tables, and the
//! equalities of `ON` and `WHERE` connect them. This pass reads that set from
//! the bound plan, attaches each equality to the first join that has both its
//! columns, and starts from the tables that leave the least work. Outer joins,
//! views and derived tables take part as single inputs. The order as written
//! stays unless another one is clearly cheaper, so plans do not change over an
//! estimate that is about even.

use std::sync::Arc;

use trixdb_catalog::TableStats;
use trixdb_executor::join_cost::{BUILD, FOLLOW, LOOKUP, PASS, Probe, SCAN};
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, collect_expr_columns};
use trixdb_ir::spec::JoinType;
use trixdb_ir::{BinaryOp, Scope};
use trixdb_planner::logical::{LogicalRightJoinCandidate, LogicalTableScan};
use trixdb_storage::key_codec;

use super::access_path::key_equality;
use super::compiled::{cannot_fail, collect_conjuncts, combine_and};
use super::cost::{estimate_predicate, table_stats};
use super::{LogicalPlan, LogicalQuery, ReadContext};

/// How much cheaper another order has to look before it replaces the written.
const WORTH_REORDERING: f64 = 1.25;
/// Rows every table without statistics is taken to have beyond those it has
/// now: a plan is kept while its tables fill.
const GROWTH: f64 = 1000.0;
/// Rows of an input nothing is known about.
const UNKNOWN_ROWS: f64 = 1000.0;
/// Every order is compared up to this many inputs; past it the next input is
/// the one that costs least.
const EXHAUSTIVE: usize = 8;
const MOST_INPUTS: usize = 64;

/// Order the joins of every block of `query`.
pub(super) fn order_joins(query: &mut LogicalQuery, ctx: &ReadContext<'_, '_>) {
    order_plan(&mut query.body, &mut [], ctx);
}

/// `above` are the conjuncts applied over `plan`, on its own column positions.
/// One a join takes over is removed.
fn order_plan(plan: &mut LogicalPlan, above: &mut [Option<BoundExpr>], ctx: &ReadContext<'_, '_>) {
    match plan {
        LogicalPlan::Join { join_type, .. } => {
            if matches!(join_type, JoinType::Inner | JoinType::Cross)
                && order_inner(plan, above, ctx)
            {
                return;
            }
            let LogicalPlan::Join {
                left,
                right,
                join_type,
                coalesce_pairs,
                left_width,
                ..
            } = plan
            else {
                return;
            };
            // An outer join keeps the rows of its left input, so a condition
            // on those alone holds before it as well as after.
            if *join_type == JoinType::Left && coalesce_pairs.is_empty() {
                let mut inside: Vec<_> = above
                    .iter_mut()
                    .map(|conjunct| conjunct.take_if(|expr| last_column(expr) < Some(*left_width)))
                    .collect();
                order_plan(left, &mut inside, ctx);
                for (outer, inner) in above.iter_mut().zip(inside) {
                    if inner.is_some() {
                        *outer = inner;
                    }
                }
            } else {
                order_plan(left, &mut [], ctx);
            }
            order_plan(right, &mut [], ctx);
        }
        LogicalPlan::Selection {
            input,
            post_conjuncts,
            ..
        } => {
            let mut above: Vec<_> = post_conjuncts
                .iter()
                .map(|conjunct| Some(conjunct.expr.clone()))
                .collect();
            order_plan(input, &mut above, ctx);
            let mut left = above.iter();
            post_conjuncts.retain(|_| left.next().is_some_and(Option::is_some));
        }
        LogicalPlan::Derived { query, .. } => order_joins(query, ctx),
        LogicalPlan::View(view) => order_joins(&mut view.query, ctx),
        LogicalPlan::LockRows { input, .. }
        | LogicalPlan::Aggregate { input, .. }
        | LogicalPlan::Project { input, .. }
        | LogicalPlan::Permute { input, .. }
        | LogicalPlan::Window { input, .. }
        | LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Lateral { left: input, .. } => order_plan(input, &mut [], ctx),
        LogicalPlan::SetOp { left, right, .. } => {
            order_plan(left, &mut [], ctx);
            order_plan(right, &mut [], ctx);
        }
        // Rows of a hierarchy without ORDER SIBLINGS come out in the order
        // their siblings were read.
        LogicalPlan::ConnectBy { .. }
        | LogicalPlan::Dual { .. }
        | LogicalPlan::TableScan(_)
        | LogicalPlan::SysRelScan(_)
        | LogicalPlan::TableFunction(_)
        | LogicalPlan::WorkingTable { .. } => {}
    }
}

fn last_column(expr: &BoundExpr) -> Option<usize> {
    let mut columns = Vec::new();
    collect_expr_columns(expr.as_ref(), &mut columns);
    columns.into_iter().max()
}

/// One input of a run of inner joins, and where its columns are in the row the
/// run was written to produce.
struct Input {
    plan: LogicalPlan,
    start: usize,
    width: usize,
    estimate: Estimate,
}

struct Estimate {
    /// Rows of the table, and those its own conditions leave.
    rows: f64,
    kept: f64,
    /// Cost of reading the rows kept.
    read: f64,
    stats: Option<Arc<TableStats>>,
}

/// A condition of the run over the inputs in `inputs`, as a bit set.
struct Condition {
    expr: BoundExpr,
    inputs: u64,
    /// The columns an equality joins, by input and position in it.
    key: Option<[(usize, usize); 2]>,
}

/// Whether the run of joins at `plan` can be taken apart: nothing in its
/// conditions may fail or read a subquery on a row it would not have seen.
fn separable(plan: &LogicalPlan) -> bool {
    matches!(
        plan,
        LogicalPlan::Join {
            join_type: JoinType::Inner | JoinType::Cross,
            predicate,
            subqueries: None,
            coalesce_pairs,
            in_order: false,
            ..
        } if coalesce_pairs.is_empty()
            && predicate.as_ref().is_none_or(|predicate| {
                let mut conjuncts = Vec::new();
                collect_conjuncts(predicate, &mut conjuncts);
                conjuncts.into_iter().all(movable)
            })
    )
}

fn movable(expr: ExprRef<'_>) -> bool {
    key_equality(expr).is_some() || cannot_fail(expr)
}

fn count_inputs(plan: &LogicalPlan) -> usize {
    match plan {
        LogicalPlan::Join { left, right, .. } if separable(plan) => {
            count_inputs(left) + count_inputs(right)
        }
        _ => 1,
    }
}

fn take_apart(
    plan: LogicalPlan,
    start: usize,
    inputs: &mut Vec<(LogicalPlan, usize)>,
    conditions: &mut Vec<BoundExpr>,
) {
    if !separable(&plan) {
        inputs.push((plan, start));
        return;
    }
    let LogicalPlan::Join {
        left,
        right,
        predicate,
        left_width,
        ..
    } = plan
    else {
        return;
    };
    if let Some(predicate) = &predicate {
        let mut conjuncts = Vec::new();
        collect_conjuncts(predicate, &mut conjuncts);
        conditions.extend(
            conjuncts
                .into_iter()
                .filter_map(|conjunct| moved(conjunct, &|column| column + start)),
        );
    }
    take_apart(*left, start, inputs, conditions);
    take_apart(*right, start + left_width, inputs, conditions);
}

/// `expr` with every column at `to` its position.
fn moved(expr: ExprRef<'_>, to: &dyn Fn(usize) -> usize) -> Option<BoundExpr> {
    if let ExprKind::Column {
        index,
        data_type,
        declared,
    } = expr.node()
    {
        return Some(BoundExpr::column(
            to(*index),
            data_type.clone(),
            declared.clone(),
        ));
    }
    trixdb_ir::expr::map_bound_children(expr, |child| {
        moved(child, to)
            .ok_or_else(|| trixdb_core::DbError::Internal("column outside its row".into()))
    })
    .ok()
}

fn order_inner(
    plan: &mut LogicalPlan,
    above: &mut [Option<BoundExpr>],
    ctx: &ReadContext<'_, '_>,
) -> bool {
    if ctx
        .instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_merge_join)
        || !(2..=MOST_INPUTS).contains(&count_inputs(plan))
        || !separable(plan)
    {
        return false;
    }
    let LogicalPlan::Join {
        merged_scope,
        output_schema,
        ..
    } = &*plan
    else {
        return false;
    };
    let (scope, output_schema) = (merged_scope.clone(), output_schema.clone());
    let whole = std::mem::replace(
        plan,
        LogicalPlan::Dual {
            output_schema: Vec::new(),
        },
    );
    let (mut parts, mut written) = (Vec::new(), Vec::new());
    take_apart(whole, 0, &mut parts, &mut written);

    let ends: Vec<usize> = parts
        .iter()
        .skip(1)
        .map(|(_, start)| *start)
        .chain([scope.columns.len()])
        .collect();
    let mut inputs: Vec<Input> = Vec::with_capacity(parts.len());
    for ((mut part, start), end) in parts.into_iter().zip(ends) {
        order_plan(&mut part, &mut [], ctx);
        inputs.push(Input {
            estimate: estimate(&part, ctx),
            plan: part,
            start,
            width: end - start,
        });
    }
    let input_of = |column: usize| inputs.partition_point(|input| input.start <= column) - 1;
    let condition = |expr: BoundExpr| {
        let mut columns = Vec::new();
        collect_expr_columns(expr.as_ref(), &mut columns);
        let of = |column: usize| {
            let input = input_of(column);
            (input, column - inputs[input].start)
        };
        Condition {
            inputs: columns
                .iter()
                .fold(0, |set, column| set | 1u64 << input_of(*column)),
            key: key_equality(expr.as_ref())
                .map(|(left, right)| [of(left), of(right)])
                .filter(|[left, right]| left.0 != right.0),
            expr,
        }
    };
    let mut conditions: Vec<Condition> = written.into_iter().map(&condition).collect();
    for conjunct in above.iter_mut() {
        let joins = conjunct
            .as_ref()
            .and_then(|expr| key_equality(expr.as_ref()))
            .is_some_and(|(left, right)| {
                left.max(right) < scope.columns.len() && input_of(left) != input_of(right)
            });
        if joins && let Some(expr) = conjunct.take() {
            conditions.push(condition(expr));
        }
    }

    let order = choose(&inputs, &conditions);
    *plan = join_in(order, inputs, conditions, &scope, output_schema);
    true
}

/// Join `inputs` in `order` and give the columns their written positions back.
fn join_in(
    order: Vec<usize>,
    inputs: Vec<Input>,
    mut conditions: Vec<Condition>,
    scope: &Scope,
    output_schema: Vec<trixdb_core::ColumnMeta>,
) -> LogicalPlan {
    let spans: Vec<(usize, usize)> = inputs
        .iter()
        .map(|input| (input.start, input.width))
        .collect();
    // Where each input starts in the joined row.
    let mut starts = vec![0; inputs.len()];
    let mut next = 0;
    for &input in &order {
        starts[input] = next;
        next += spans[input].1;
    }
    let position = |column: usize| {
        let input = spans.partition_point(|(start, _)| *start <= column) - 1;
        starts[input] + column - spans[input].0
    };
    let in_order = order.is_sorted();
    let mut plans: Vec<Option<LogicalPlan>> =
        inputs.into_iter().map(|input| Some(input.plan)).collect();
    let mut joined: Option<(LogicalPlan, Scope, u64)> = None;
    for &input in &order {
        let right = plans[input].take().expect("each input is joined once");
        let (start, width) = spans[input];
        let right_scope = scope.columns_in(start..start + width);
        let Some((left, left_scope, before)) = joined.take() else {
            joined = Some((right, right_scope, 1 << input));
            continue;
        };
        let have = before | 1 << input;
        let (now, later): (Vec<_>, Vec<_>) = conditions
            .into_iter()
            .partition(|condition| condition.inputs & !have == 0);
        conditions = later;
        let predicate = now
            .iter()
            .filter_map(|condition| moved(condition.expr.as_ref(), &position))
            .fold(None, |all, one| combine_and(all, Some(one)));
        let merged_scope = left_scope.merge(&right_scope);
        let right_candidate = match &right {
            LogicalPlan::TableScan(scan) => Some(LogicalRightJoinCandidate {
                table: Some(Arc::clone(&scan.table)),
                qualifier: scan.qualifier.clone(),
                constraint_on: predicate.clone(),
                reject_reason: None,
                unsupported_syntax: false,
                count_only: false,
            }),
            _ => None,
        };
        let join = LogicalPlan::Join {
            left_width: left_scope.columns.len(),
            right_width: width,
            join_type: if predicate.is_some() {
                JoinType::Inner
            } else {
                JoinType::Cross
            },
            // Only a join without a table to probe tells what its scans have
            // already applied.
            propagate_enforced: predicate.is_none(),
            predicate,
            subqueries: None,
            coalesce_pairs: Vec::new(),
            in_order: false,
            output_schema: merged_scope.column_meta(true),
            left: Box::new(left),
            right: Box::new(right),
            left_scope,
            merged_scope: merged_scope.clone(),
            right_candidate,
        };
        joined = Some((join, merged_scope, have));
    }
    let (plan, ..) = joined.expect("a run of joins has inputs");
    if in_order {
        return plan;
    }
    LogicalPlan::Permute {
        input: Box::new(plan),
        columns: (0..scope.columns.len()).map(position).collect(),
        output_schema,
    }
}

/// The table `plan` reads, if it reads one and nothing else.
fn table_scan(plan: &LogicalPlan) -> Option<&LogicalTableScan> {
    match plan {
        LogicalPlan::TableScan(scan) => Some(scan),
        _ => None,
    }
}

/// Whether equality with `columns` finds at most one row.
fn is_unique(scan: &LogicalTableScan, columns: &[usize]) -> bool {
    let table = &scan.table;
    let covered = |mut key: std::slice::Iter<'_, usize>| key.all(|column| columns.contains(column));
    (!table.primary_key.is_empty() && covered(table.primary_key.iter()))
        || table
            .usable_indexes()
            .filter(|index| index.unique && index.state.enabled)
            .any(|index| {
                let key: Vec<usize> = index.columns.iter().map(|c| c.column_idx).collect();
                covered(key.iter())
            })
}

fn leads_primary_key(scan: &LogicalTableScan, column: usize) -> bool {
    scan.table.primary_key.first() == Some(&column)
}

fn leads_index(scan: &LogicalTableScan, column: usize) -> bool {
    scan.table.usable_indexes().any(|index| {
        index
            .columns
            .first()
            .is_some_and(|first| first.column_idx == column)
    })
}

impl Input {
    /// How many values `column` takes.
    fn distinct(&self, column: usize) -> f64 {
        let rows = self.estimate.rows.max(1.0);
        let Some(scan) = table_scan(&self.plan) else {
            return (rows / 10.0).max(1.0);
        };
        if let Some(stats) = &self.estimate.stats
            && let Some(column) = stats.columns.get(&column)
        {
            return (column.distinct as f64).max(1.0);
        }
        if is_unique(scan, &[column]) {
            rows
        } else if leads_primary_key(scan, column) || leads_index(scan, column) {
            (rows / 20.0).max(1.0)
        } else {
            (rows / 10.0).clamp(1.0, 100.0)
        }
    }
}

fn estimate(plan: &LogicalPlan, ctx: &ReadContext<'_, '_>) -> Estimate {
    let Some(scan) = table_scan(plan) else {
        let rows = rows_of(plan, ctx);
        return Estimate {
            rows,
            kept: rows,
            read: rows * SCAN as f64,
            stats: None,
        };
    };
    let stats = table_stats(scan.table.id, scan.table.definition_version, ctx);
    let rows = match &stats {
        Some(stats) => stats.rows as f64,
        None => stored_rows(scan, ctx).unwrap_or(UNKNOWN_ROWS) + GROWTH,
    };
    let mut input = Estimate {
        rows,
        kept: rows,
        read: rows * SCAN as f64,
        stats,
    };
    let Some(predicate) = &scan.scan_predicate else {
        return input;
    };
    let mut conjuncts = Vec::new();
    collect_conjuncts(predicate, &mut conjuncts);
    let mut equal = Vec::new();
    let known = Input {
        plan: LogicalPlan::TableScan(Box::new(scan.clone())),
        start: 0,
        width: 0,
        estimate: input,
    };
    let mut kept = rows;
    let mut read = rows * SCAN as f64;
    for conjunct in conjuncts {
        let (column, assumed) = condition_share(conjunct, &known);
        // Values known now say more than the shape of the condition.
        let share = known
            .estimate
            .stats
            .as_ref()
            .filter(|stats| {
                column.is_some_and(|column| stats.columns.contains_key(&column))
                    && !trixdb_ir::expr::contains_open_value(conjunct)
            })
            .map_or(assumed, |stats| {
                let kept = estimate_predicate(stats, Some(&conjunct.to_expr())) as f64;
                if kept < rows {
                    kept / rows
                } else {
                    assumed.max(0.9)
                }
            });
        kept *= share;
        let Some(column) = column else { continue };
        if matches!(
            conjunct.node(),
            ExprKind::Binary {
                op: BinaryOp::Eq,
                ..
            }
        ) {
            equal.push(column);
        }
        if leads_primary_key(scan, column) {
            read = read.min(Probe::PrimaryRange.cost() as f64 + rows * share * SCAN as f64);
        } else if leads_index(scan, column) {
            read = read
                .min(Probe::Index.cost() as f64 + rows * share * Probe::Index.per_match() as f64);
        }
    }
    input = known.estimate;
    if is_unique(scan, &equal) {
        kept = kept.min(1.0);
        read = Probe::Unique.cost() as f64;
    }
    input.kept = kept;
    input.read = read;
    input
}

/// The column a condition compares with values, and the share of the rows it
/// keeps.
fn condition_share(expr: ExprRef<'_>, input: &Input) -> (Option<usize>, f64) {
    let column = |expr: ExprRef<'_>| match expr.node() {
        ExprKind::Column { index, .. } => Some(*index),
        _ => None,
    };
    match expr.node() {
        ExprKind::Binary { left, op, right } => {
            let found = match (column(left), column(right)) {
                (Some(found), None) | (None, Some(found)) => Some(found),
                _ => None,
            };
            let share = match (op, found) {
                (BinaryOp::Eq, Some(found)) => 1.0 / input.distinct(found),
                (BinaryOp::NotEq, _) => 1.0,
                _ => 1.0 / 3.0,
            };
            (found, share)
        }
        ExprKind::Between { expr, .. } => (column(expr), 0.1),
        ExprKind::InList { expr, list, .. } => {
            let found = column(expr);
            let share = found.map_or(1.0 / 3.0, |found| {
                (list.len() as f64 / input.distinct(found)).min(1.0)
            });
            (found, share)
        }
        _ => (None, 1.0 / 3.0),
    }
}

fn stored_rows(scan: &LogicalTableScan, ctx: &ReadContext<'_, '_>) -> Option<f64> {
    let (start, end) = key_codec::row_range(scan.table.id);
    let partitions =
        trixdb_executor::partitions_for_scan(ctx.txn, ctx.catalog, &scan.table, &[], None).ok()?;
    let mut rows = 0;
    for partition in partitions {
        rows += ctx
            .frozen
            .estimate_range(partition.id, &start, &end)
            .ok()??;
    }
    Some(rows as f64)
}

/// About how many rows an input that is not a table yields.
fn rows_of(plan: &LogicalPlan, ctx: &ReadContext<'_, '_>) -> f64 {
    match plan {
        LogicalPlan::Dual { .. } => 1.0,
        LogicalPlan::TableScan(_) => estimate(plan, ctx).kept,
        LogicalPlan::Derived { query, .. } => rows_of_query(query, ctx),
        LogicalPlan::View(view) => rows_of_query(&view.query, ctx),
        LogicalPlan::Selection { input, .. }
        | LogicalPlan::LockRows { input, .. }
        | LogicalPlan::Project { input, .. }
        | LogicalPlan::Permute { input, .. }
        | LogicalPlan::Window { input, .. }
        | LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Lateral { left: input, .. } => rows_of(input, ctx),
        LogicalPlan::Aggregate {
            input, group_exprs, ..
        } => {
            if group_exprs.is_empty() {
                1.0
            } else {
                (rows_of(input, ctx) / 10.0).max(1.0)
            }
        }
        // A join along a key keeps about the rows of its larger input.
        LogicalPlan::Join { left, right, .. } => rows_of(left, ctx).max(rows_of(right, ctx)),
        LogicalPlan::SetOp { left, right, .. } => rows_of(left, ctx) + rows_of(right, ctx),
        LogicalPlan::SysRelScan(_)
        | LogicalPlan::TableFunction(_)
        | LogicalPlan::WorkingTable { .. }
        | LogicalPlan::ConnectBy { .. } => UNKNOWN_ROWS,
    }
}

fn rows_of_query(query: &LogicalQuery, ctx: &ReadContext<'_, '_>) -> f64 {
    let rows = rows_of(&query.body, ctx);
    if query.row_limit.is_some() {
        rows.min(100.0)
    } else {
        rows
    }
}

/// The rows joining `next` to `rows` rows of the inputs in `have` yields, and
/// what it costs.
fn step(
    inputs: &[Input],
    conditions: &[Condition],
    have: u64,
    rows: f64,
    next: usize,
) -> (f64, f64) {
    let input = &inputs[next];
    let estimate = &input.estimate;
    let mut keys = Vec::new();
    let mut yielded = rows * estimate.kept;
    let mut share = 1.0f64;
    let mut follows = false;
    for condition in conditions {
        if condition.inputs & 1 << next == 0 || condition.inputs & !(have | 1 << next) != 0 {
            continue;
        }
        if let Some([left, right]) = condition.key {
            let (other, own) = if right.0 == next {
                (left, right.1)
            } else {
                (right, left.1)
            };
            keys.push(own);
            // The first input comes in the order of its primary key.
            follows |= have == 1 << other.0
                && [(other.0, other.1), (next, own)]
                    .into_iter()
                    .all(|(input, column)| {
                        table_scan(&inputs[input].plan)
                            .is_some_and(|scan| leads_primary_key(scan, column))
                    });
            share /= input.distinct(own).max(inputs[other.0].distinct(other.1));
        } else {
            share /= 3.0;
        }
    }
    let scan = table_scan(&input.plan);
    let unique = scan.is_some_and(|scan| is_unique(scan, &keys));
    if unique {
        share = share.max(1.0 / estimate.rows.max(1.0));
    }
    yielded *= share;
    if keys.is_empty() {
        return (
            yielded,
            estimate.read + rows * estimate.kept.max(1.0) + yielded,
        );
    }
    let hashed = estimate.read + estimate.kept * BUILD as f64 + rows * LOOKUP as f64;
    let probed = scan
        .filter(|scan| scan.table.partition.is_none())
        .and_then(|scan| {
            if unique {
                return Some(rows * Probe::Unique.cost() as f64);
            }
            keys.iter()
                .filter(|column| leads_primary_key(scan, **column) || leads_index(scan, **column))
                .map(|column| {
                    let probe = Probe::of(&scan.table, *column);
                    let matches = estimate.rows / input.distinct(*column);
                    let mut cost = probe.cost() as f64;
                    if follows && probe == Probe::PrimaryRange {
                        let passed = estimate.rows / rows.max(1.0);
                        cost = cost.min(FOLLOW as f64 + passed * PASS as f64);
                    }
                    rows * (cost + matches * probe.per_match() as f64)
                })
                .min_by(f64::total_cmp)
        });
    let cost = probed.map_or(hashed, |probed| probed.min(hashed));
    (yielded, cost + yielded)
}

fn cost_of(inputs: &[Input], conditions: &[Condition], order: &[usize]) -> f64 {
    let first = &inputs[order[0]].estimate;
    let (mut rows, mut cost, mut have) = (first.kept, first.read, 1u64 << order[0]);
    for &next in &order[1..] {
        let (yielded, more) = step(inputs, conditions, have, rows, next);
        rows = yielded;
        cost += more;
        have |= 1 << next;
    }
    cost
}

fn choose(inputs: &[Input], conditions: &[Condition]) -> Vec<usize> {
    let written: Vec<usize> = (0..inputs.len()).collect();
    let best = if inputs.len() <= EXHAUSTIVE {
        best_order(inputs, conditions)
    } else {
        greedy_order(inputs, conditions)
    };
    let better = cost_of(inputs, conditions, &best) * WORTH_REORDERING
        < cost_of(inputs, conditions, &written);
    if better { best } else { written }
}

/// The inputs outside `have` to try next: those a condition connects, or all
/// when none is connected.
fn candidates(inputs: usize, conditions: &[Condition], have: u64) -> Vec<usize> {
    let outside = |next: &usize| have & 1 << *next == 0;
    let connected: Vec<usize> = (0..inputs)
        .filter(outside)
        .filter(|next| {
            conditions.iter().any(|condition| {
                condition.inputs & 1 << *next != 0
                    && condition.inputs & have != 0
                    && condition.inputs & !(have | 1 << *next) == 0
            })
        })
        .collect();
    if connected.is_empty() {
        (0..inputs).filter(outside).collect()
    } else {
        connected
    }
}

struct Partial {
    cost: f64,
    rows: f64,
    order: Vec<usize>,
}

/// The cheapest order, found by extending the cheapest order of every subset.
fn best_order(inputs: &[Input], conditions: &[Condition]) -> Vec<usize> {
    let all = (1usize << inputs.len()) - 1;
    let mut best: Vec<Option<Partial>> = (0..=all).map(|_| None).collect();
    for (first, input) in inputs.iter().enumerate() {
        best[1 << first] = Some(Partial {
            cost: input.estimate.read,
            rows: input.estimate.kept,
            order: vec![first],
        });
    }
    for have in 1..all {
        let Some(partial) = best[have].take() else {
            continue;
        };
        for next in candidates(inputs.len(), conditions, have as u64) {
            let (rows, more) = step(inputs, conditions, have as u64, partial.rows, next);
            let cost = partial.cost + more;
            let known = &mut best[have | 1 << next];
            if known.as_ref().is_none_or(|known| cost < known.cost) {
                let mut order = partial.order.clone();
                order.push(next);
                *known = Some(Partial { cost, rows, order });
            }
        }
    }
    best[all]
        .take()
        .map_or_else(|| (0..inputs.len()).collect(), |partial| partial.order)
}

fn greedy_order(inputs: &[Input], conditions: &[Condition]) -> Vec<usize> {
    let first = (0..inputs.len())
        .min_by(|a, b| {
            let cost = |input: usize| inputs[input].estimate.read + inputs[input].estimate.kept;
            cost(*a).total_cmp(&cost(*b))
        })
        .unwrap_or(0);
    let (mut order, mut have, mut rows) = (vec![first], 1u64 << first, inputs[first].estimate.kept);
    while order.len() < inputs.len() {
        let next = candidates(inputs.len(), conditions, have)
            .into_iter()
            .map(|next| (step(inputs, conditions, have, rows, next), next))
            .min_by(|((_, a), _), ((_, b), _)| a.total_cmp(b));
        let Some(((yielded, _), next)) = next else {
            break;
        };
        rows = yielded;
        have |= 1 << next;
        order.push(next);
    }
    order
}
