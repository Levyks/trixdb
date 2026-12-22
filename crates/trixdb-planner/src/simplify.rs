//! Algebraic `LogicalQuery -> LogicalQuery` rewrites.
//!
//! Constant folding over closed literal subexpressions, elimination of
//! filters that are trivially true, outer joins reduced by null-rejecting
//! filters, and of `DISTINCT` over rows already proven unique.

use trixdb_core::{DataType, Value};
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, fold_constants, map_bound_children};
use trixdb_ir::spec::JoinType;

use crate::logical::{LogicalPlan, LogicalQuery, PlanPayload};
use crate::nulls::reduce_outer_joins;
use crate::properties::unique_keys;

pub fn optimize_logical<P: PlanPayload>(mut query: LogicalQuery<P>) -> LogicalQuery<P> {
    query.body = Box::new(optimize_node(*query.body));
    query.body = Box::new(drop_redundant_distinct(*query.body));
    query
}

/// `DISTINCT` compares the first `width` columns. When those include a unique
/// key of its input, no two rows are equal and every row passes.
fn drop_redundant_distinct<P: PlanPayload>(plan: LogicalPlan<P>) -> LogicalPlan<P> {
    match plan {
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => {
            let compared = width.unwrap_or(output_schema.len());
            if unique_keys(&input)
                .iter()
                .any(|key| key.iter().all(|position| *position < compared))
            {
                *input
            } else {
                LogicalPlan::Distinct {
                    input,
                    width,
                    output_schema,
                }
            }
        }
        other => other,
    }
}

fn optimize_node<P: PlanPayload>(plan: LogicalPlan<P>) -> LogicalPlan<P> {
    match plan {
        LogicalPlan::TableScan(mut scan) => {
            scan.scan_predicate = scan.scan_predicate.map(fold_constants);
            scan.bound_filter = scan.bound_filter.map(fold_constants);
            LogicalPlan::TableScan(scan)
        }
        LogicalPlan::SysRelScan(mut sys) => {
            sys.bound_filter = sys.bound_filter.map(fold_constants);
            LogicalPlan::SysRelScan(sys)
        }
        LogicalPlan::TableFunction(mut function) => {
            function.args = function.args.into_iter().map(fold_constants).collect();
            LogicalPlan::TableFunction(function)
        }
        LogicalPlan::Derived {
            query,
            output_schema,
        } => LogicalPlan::Derived {
            query: Box::new(optimize_logical(*query)),
            output_schema,
        },
        LogicalPlan::View(mut view) => {
            view.query = Box::new(optimize_logical(*view.query));
            view.bound_filter = view.bound_filter.map(fold_constants);
            LogicalPlan::View(view)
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
        } => LogicalPlan::ConnectBy {
            input: Box::new(optimize_node(*input)),
            condition: fold_constants(condition),
            start_with: start_with.map(fold_constants),
            nocycle,
            has_prior,
            scan_width,
            extras,
            output_schema,
        },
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
            mut right_candidate,
            propagate_enforced,
            in_order,
        } => {
            if let Some(cand) = &mut right_candidate {
                cand.constraint_on = cand.constraint_on.take().map(fold_constants);
            }
            LogicalPlan::Join {
                left: Box::new(optimize_node(*left)),
                right: Box::new(optimize_node(*right)),
                join_type,
                predicate: predicate.map(fold_constants),
                subqueries,
                coalesce_pairs,
                left_width,
                right_width,
                left_scope,
                merged_scope,
                output_schema,
                right_candidate,
                propagate_enforced,
                in_order,
            }
        }
        LogicalPlan::Selection {
            input,
            scope,
            direct_filter,
            mut post_conjuncts,
            subqueries,
            has_rownum,
        } => {
            let mut input = Box::new(optimize_node(*input));
            let direct_filter = direct_filter
                .map(fold_constants)
                .filter(|expr| !matches!(expr.node(), ExprKind::Literal(Value::Bool(true))));
            for c in &mut post_conjuncts {
                c.expr = fold_constants(c.expr.clone());
            }
            post_conjuncts
                .retain(|c| !matches!(c.expr.node(), ExprKind::Literal(Value::Bool(true))));
            // Every filter here applies above the joins of `input`. A row number
            // is appended after their columns and counts only surviving rows.
            let filters: Vec<&BoundExpr> = direct_filter
                .iter()
                .chain(post_conjuncts.iter().map(|conjunct| &conjunct.expr))
                .collect();
            reduce_outer_joins(&mut input, 0, &filters);
            // Keep the original filter above the relation. These additional
            // predicates only restrict the keys visited by underlying scans.
            if matches!(
                input.as_ref(),
                LogicalPlan::View(_) | LogicalPlan::Join { .. }
            ) {
                for filter in &filters {
                    push_scan_conjuncts(&mut input, filter.as_ref());
                }
            }
            LogicalPlan::Selection {
                input,
                scope,
                direct_filter,
                post_conjuncts,
                subqueries,
                has_rownum,
            }
        }
        LogicalPlan::LockRows { input, targets } => LogicalPlan::LockRows {
            input: Box::new(optimize_node(*input)),
            targets,
        },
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
        } => LogicalPlan::Aggregate {
            input: Box::new(optimize_node(*input)),
            input_width,
            group_exprs,
            grouping_sets,
            specs,
            subqueries,
            output_exprs,
            having: having.map(fold_constants),
            physical_schema,
            carry_input_for_order,
        },
        LogicalPlan::Project {
            input,
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        } => LogicalPlan::Project {
            input: Box::new(optimize_node(*input)),
            // Keep projected expressions: constant folding would erase the
            // expression shape from which frontends derive result metadata.
            exprs,
            subqueries,
            physical_schema,
            carry_input_for_order,
        },
        LogicalPlan::Permute {
            input,
            columns,
            output_schema,
        } => LogicalPlan::Permute {
            input: Box::new(optimize_node(*input)),
            columns,
            output_schema,
        },
        LogicalPlan::Window {
            input,
            specs,
            output_schema,
        } => LogicalPlan::Window {
            input: Box::new(optimize_node(*input)),
            specs,
            output_schema,
        },
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => LogicalPlan::Distinct {
            input: Box::new(optimize_node(*input)),
            width,
            output_schema,
        },
        LogicalPlan::SetOp {
            left,
            right,
            op,
            left_coercions,
            right_coercions,
            output_schema,
        } => LogicalPlan::SetOp {
            left: Box::new(optimize_node(*left)),
            right: Box::new(optimize_node(*right)),
            op,
            left_coercions,
            right_coercions,
            output_schema,
        },
        LogicalPlan::Lateral {
            left,
            right,
            left_scope,
            predicate,
            keep_unmatched,
            right_width,
            output_schema,
        } => LogicalPlan::Lateral {
            left: Box::new(optimize_node(*left)),
            right,
            left_scope,
            predicate: predicate.map(fold_constants),
            keep_unmatched,
            right_width,
            output_schema,
        },
        other @ (LogicalPlan::Dual { .. } | LogicalPlan::WorkingTable { .. }) => other,
    }
}

/// Only comparisons of columns with values can safely narrow a scan before
/// projection or joining. In particular, never evaluate arbitrary expressions
/// on rows that the original plan might have discarded.
fn simple_scan_filter(expr: ExprRef<'_>) -> bool {
    let operand = |expr: ExprRef<'_>| {
        matches!(
            expr.node(),
            ExprKind::Column { .. } | ExprKind::Literal(_) | ExprKind::BindSlot { .. }
        ) || expr.typed_bind().is_some()
            || matches!(expr.node(), ExprKind::Cast {
                expr: child, data_type: DataType::Date | DataType::Timestamp { .. }
            } if matches!(child.node(), ExprKind::Literal(Value::Timestamp(_))))
            || matches!(expr.node(), ExprKind::Scalar {
                func: trixdb_ir::expr::ScalarFunc::Oracle(
                    trixdb_ir::expr::OracleFunc::ToDate | trixdb_ir::expr::OracleFunc::ToTimestamp
                ), args
            } if trixdb_ir::expr::fixed_oracle_calendar_args(args)
                && (matches!(args.at(0).node(), ExprKind::Literal(_) | ExprKind::BindSlot { .. })
                    || matches!(args.at(0).node(), ExprKind::Cast {
                        expr: child, data_type: DataType::Varchar { max_len: None }
                    } if matches!(child.node(), ExprKind::Literal(Value::Varchar(_)) | ExprKind::BindSlot { .. }))
                    || args.at(0).typed_bind().is_some()))
    };
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => simple_scan_filter(left) && simple_scan_filter(right),
        ExprKind::Binary { left, op, right } => {
            op.comparison().is_some() && operand(left) && operand(right)
        }
        ExprKind::Between {
            expr,
            low,
            high,
            negated: false,
        } => operand(expr) && operand(low) && operand(high),
        ExprKind::InList {
            expr,
            list,
            negated: false,
        } => operand(expr) && list.iter().all(|item| operand(item)),
        _ => false,
    }
}

/// Substitute row positions without changing the types of the source columns.
fn map_scan_columns(expr: ExprRef<'_>, columns: &[BoundExpr]) -> Option<BoundExpr> {
    if let ExprKind::Column { index, .. } = expr.node() {
        return columns.get(*index).cloned();
    }
    map_bound_children(expr, |child| {
        map_scan_columns(child, columns)
            .ok_or_else(|| trixdb_core::DbError::Internal("unmapped scan column".into()))
    })
    .ok()
}

// A pushed filter must not suppress failures or volatile calls in the join
// predicate. Column equality and null tests have no such effects.
fn safe_join_predicate(expr: ExprRef<'_>) -> bool {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => safe_join_predicate(left) && safe_join_predicate(right),
        ExprKind::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            matches!(left.node(), ExprKind::Column { .. })
                && matches!(right.node(), ExprKind::Column { .. })
                && left.data_type() == right.data_type()
        }
        ExprKind::IsNull { expr, .. } => matches!(expr.node(), ExprKind::Column { .. }),
        _ => trixdb_ir::expr::is_discardable(expr),
    }
}

/// An equality on a CASE can restrict the nullable input of a left join when
/// every matching row takes the right-column arm. A removed match becomes a
/// null-extended row, which cannot satisfy that arm's equality. The original
/// filter remains above the join, including for unmatched rows.
fn case_join_filter<P: PlanPayload>(
    plan: &LogicalPlan<P>,
    filter: ExprRef<'_>,
) -> Option<BoundExpr> {
    let LogicalPlan::Join {
        left,
        right,
        join_type: JoinType::Left,
        predicate: Some(on),
        coalesce_pairs,
        subqueries: None,
        ..
    } = plan
    else {
        return None;
    };
    if !coalesce_pairs.is_empty() {
        return None;
    }
    let ExprKind::Binary {
        left: a,
        op: BinaryOp::Eq,
        right: b,
    } = filter.node()
    else {
        return None;
    };
    let constant = |e: ExprRef<'_>| {
        matches!(e.node(), ExprKind::Literal(_) | ExprKind::BindSlot { .. })
            || e.typed_bind().is_some()
    };
    let (case, value, case_first) = if constant(b) {
        (a, b, true)
    } else if constant(a) {
        (b, a, false)
    } else {
        return None;
    };
    let ExprKind::Case {
        operand: None,
        conditions,
        ..
    } = case.node()
    else {
        return None;
    };
    if conditions.len() != 1 {
        return None;
    }
    let (condition, result) = conditions.iter().next()?;
    let ExprKind::IsNull {
        expr: test,
        negated: false,
    } = condition.node()
    else {
        return None;
    };
    let ExprKind::Column {
        index: test_index, ..
    } = test.node()
    else {
        return None;
    };
    let width = left.output_schema().len();
    if *test_index >= width {
        return None;
    }
    fn has_test(expr: ExprRef<'_>, index: usize) -> bool {
        match expr.node() {
            ExprKind::Binary {
                left,
                op: BinaryOp::And,
                right,
            } => has_test(left, index) || has_test(right, index),
            ExprKind::IsNull {
                expr,
                negated: false,
            } => matches!(expr.node(), ExprKind::Column { index: i, .. } if *i == index),
            _ => false,
        }
    }
    if !safe_join_predicate(on.as_ref()) || !has_test(on.as_ref(), *test_index) {
        return None;
    }
    let ExprKind::Column {
        index,
        data_type,
        declared,
        ..
    } = result.node()
    else {
        return None;
    };
    if *index < width || *index - width >= right.output_schema().len() {
        return None;
    }
    // CASE is not a column for comparison purposes. A column hint must use
    // the same equality domain, or it could discard matches (notably when
    // MySQL's default text collation differs from the column key domain).
    let value_type = value.data_type();
    let text = |ty: &DataType| {
        matches!(
            ty,
            DataType::Varchar { .. } | DataType::Collated { .. } | DataType::Text(_)
        )
    };
    let same_domain = if text(data_type) && text(&value_type) {
        match filter.env() {
            None => true, // Equal code points always compare equal in the column domain.
            Some(env) => {
                let domain = trixdb_core::Domain::from_data_type(data_type).ok()?;
                let trixdb_core::Domain::Text { collation, .. } = domain else {
                    return None;
                };
                let (a, b) = if case_first {
                    (case, value)
                } else {
                    (value, case)
                };
                collation != trixdb_core::CollationId::BINARY
                    && matches!(trixdb_ir::mysql::compare_mode(
                        "=", &trixdb_ir::mysql::Ty::of(a), &trixdb_ir::mysql::Ty::of(b),
                        (true, true), env.connection_collation,
                    ), Ok(trixdb_ir::mysql::CompareMode::Text(c)) if c == collation)
            }
        }
    } else {
        matches!((data_type, &value_type), (DataType::Int64, DataType::Int64))
    };
    if !same_domain {
        return None;
    }
    Some(BoundExpr::binary(
        BoundExpr::column(*index - width, data_type.clone(), declared.clone()),
        BinaryOp::Eq,
        value.to_expr(),
    ))
}

fn can_push_case_join_filter<P: PlanPayload>(plan: &LogicalPlan<P>, filter: ExprRef<'_>) -> bool {
    if case_join_filter(plan, filter).is_some() {
        return true;
    }
    if let LogicalPlan::Join {
        left,
        join_type: JoinType::Inner | JoinType::Cross | JoinType::Left,
        coalesce_pairs,
        predicate,
        subqueries: None,
        ..
    } = plan
        && coalesce_pairs.is_empty()
        && predicate
            .as_ref()
            .is_none_or(|p| safe_join_predicate(p.as_ref()))
    {
        let mut used = Vec::new();
        trixdb_ir::expr::collect_expr_columns(filter, &mut used);
        return !used.is_empty()
            && used.iter().all(|i| *i < left.output_schema().len())
            && can_push_case_join_filter(left, filter);
    }
    false
}

fn push_scan_conjuncts<P: PlanPayload>(plan: &mut LogicalPlan<P>, expr: ExprRef<'_>) {
    if let ExprKind::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr.node()
    {
        push_scan_conjuncts(plan, left);
        push_scan_conjuncts(plan, right);
    } else if simple_scan_filter(expr) {
        push_scan_filter(plan, expr.to_expr());
    }
}

/// Push only through row-preserving projections and the preserved sides of
/// joins. Limits, grouping, windows, distinct, and set operations are barriers.
fn push_scan_filter<P: PlanPayload>(plan: &mut LogicalPlan<P>, filter: BoundExpr) {
    if let Some(right_filter) = case_join_filter(plan, filter.as_ref())
        && let LogicalPlan::Join { right, .. } = plan
    {
        push_scan_filter(right, right_filter);
        return;
    }
    match plan {
        LogicalPlan::TableScan(scan) if !scan.needs_rownum => {
            scan.scan_predicate = Some(match scan.scan_predicate.take() {
                Some(previous) => BoundExpr::binary(previous, BinaryOp::And, filter),
                None => filter,
            });
        }
        LogicalPlan::Selection {
            input,
            has_rownum: false,
            direct_filter,
            post_conjuncts,
            subqueries: None,
            ..
        } if direct_filter
            .as_ref()
            .is_none_or(|p| trixdb_ir::expr::is_discardable(p))
            && post_conjuncts
                .iter()
                .all(|p| trixdb_ir::expr::is_discardable(&p.expr)) =>
        {
            push_scan_filter(input, filter)
        }
        LogicalPlan::View(view) => {
            if view.query.row_limit.is_some()
                || !view.query.recursion.is_empty()
                || view.query.deferred_projection.is_some()
            {
                return;
            }
            let LogicalPlan::Project {
                input,
                exprs,
                carry_input_for_order: false,
                ..
            } = view.query.body.as_mut()
            else {
                return;
            };
            // Oracle DATE preserves the whole-second representation of a
            // zone-less TIMESTAMP(0). A fractional timestamp is not an identity
            // cast, so leave it above the scan.
            let columns: Vec<_> = exprs
                .iter()
                .map(|projection| match projection.node() {
                    ExprKind::Cast {
                        expr,
                        data_type: DataType::Date,
                    } if matches!(expr.node(), ExprKind::Column { .. })
                        && matches!(
                            expr.data_type(),
                            DataType::Date | DataType::Timestamp { precision: 0 }
                        ) =>
                    {
                        expr.to_expr()
                    }
                    _ => projection.clone(),
                })
                .collect();
            let mut used = Vec::new();
            trixdb_ir::expr::collect_expr_columns(filter.as_ref(), &mut used);
            let direct = used.iter().all(|index| {
                matches!(
                    columns.get(*index).map(|e| e.node()),
                    Some(ExprKind::Column { .. })
                )
            });
            if let Some(mapped) = map_scan_columns(filter.as_ref(), &columns)
                && (direct || can_push_case_join_filter(input, mapped.as_ref()))
            {
                push_scan_filter(input, mapped);
            }
        }
        LogicalPlan::Join {
            left,
            right,
            join_type,
            coalesce_pairs,
            predicate,
            subqueries: None,
            ..
        } if coalesce_pairs.is_empty()
            && predicate
                .as_ref()
                .is_none_or(|p| safe_join_predicate(p.as_ref())) =>
        {
            let mut used = Vec::new();
            trixdb_ir::expr::collect_expr_columns(filter.as_ref(), &mut used);
            let width = left.output_schema().len();
            if used.is_empty() {
                return;
            }
            if used.iter().all(|i| *i < width)
                && matches!(
                    join_type,
                    JoinType::Inner | JoinType::Cross | JoinType::Left
                )
            {
                push_scan_filter(left, filter);
            } else if used.iter().all(|i| *i >= width)
                && matches!(
                    join_type,
                    JoinType::Inner | JoinType::Cross | JoinType::Right
                )
            {
                let columns: Vec<_> = right
                    .output_schema()
                    .iter()
                    .enumerate()
                    .map(|(i, col)| BoundExpr::column(i, col.data_type.clone(), col.name.clone()))
                    .collect();
                // The mapping starts at the right input's position in the joined row.
                let mut mapping = vec![BoundExpr::literal(Value::Null); width];
                mapping.extend(columns);
                if let Some(mapped) = map_scan_columns(filter.as_ref(), &mapping) {
                    push_scan_filter(right, mapped);
                }
            }
        }
        _ => {}
    }
}
