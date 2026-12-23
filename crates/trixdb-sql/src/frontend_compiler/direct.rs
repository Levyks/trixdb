//! Direct plans: a point read or index walk over one base table that runs
//! without building operators.
//!
//! A [`DirectPlan`] is a specialization of the bound logical tree, so names,
//! literal types and clause legality are decided by the binder alone. It is
//! taken only when the tree is a column projection of one table under ANDed
//! column comparisons; every other tree runs its compiled query program.

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};
use trixdb_executor::operators::{Executor, LockTarget, compare_keys_for_sort};
use trixdb_executor::{
    IndexWalk, RangeBinding, RawTruth, RowRead, compare_raw, compares_raw, partitions_for_scan,
    scan_table_rows,
};
use trixdb_ir::access::{AccessPath, RangeProgram};
use trixdb_ir::expr::{AggregateFunc, BoundExpr, ExprKind, ExprRef};
use trixdb_ir::{BinaryOp, CompareOp};
use trixdb_planner::access::{choose_access, exactly_enforced, partition_bounds};
use trixdb_planner::logical::LogicalLockSpec;
use trixdb_planner::{IndexRangeChoice, RangeConjunct, RangeOrder, choose_index_range};
use trixdb_storage::row_codec::{RawCol, RawRow};
use trixdb_storage::{FrozenReadView, KvSnapshot, Transaction};

use super::compiled::lock_policy;
use super::{LogicalPlan, LogicalQuery};
use crate::catalog::TableDef;
use crate::controls::PlanInstrumentation;
use crate::dialect::BindConfig;

const MAX_MATERIALIZED_LIMIT: usize = 1024;

use trixdb_ir::spec::{RowLimit, RowWindow};

pub(crate) enum DirectOutput {
    Point(Arc<[ColumnMeta]>, Option<Row>),
    Rows(Arc<[ColumnMeta]>, Vec<Row>),
    Stream(Box<dyn Executor>, Arc<[ColumnMeta]>),
}

#[derive(Clone, Copy)]
enum ReadView<'a> {
    Txn(&'a Transaction),
    Snapshot(&'a dyn KvSnapshot),
}

#[derive(Debug, Clone)]
pub(crate) struct DirectPlan {
    pub(crate) catalog_generation: u64,
    /// Resolved by each execution, whose values may set it.
    limit: Option<RowLimit<Operand>>,
    /// The lock a locking read takes on its one row. Only a point read has a
    /// direct path then.
    lock: Option<LogicalLockSpec>,
    table: Arc<TableDef>,
    projection: Vec<Projection>,
    is_count_star: bool,
    /// A subquery's one aggregate over a column, folded by the executor's
    /// own accumulator; `COUNT(*)` is `is_count_star` instead.
    aggregate: Option<trixdb_ir::spec::AggregateSpec<BoundExpr>>,
    projection_unique: bool,
    predicate: Vec<Conjunct>,
    sort_keys: Vec<DirectSortKey>,
    needed_columns: Vec<bool>,
    proj_needed_columns: Vec<bool>,
    output_schema: Arc<[ColumnMeta]>,
    direct_point: Option<PointSpec>,
    direct_index_range: Option<IndexSpec>,
}

/// Compiled index access: the typed range program plus the operands that feed
/// its bounds. Built once with the plan; executions only supply values.
#[derive(Debug, Clone)]
struct IndexSpec {
    range: RangeProgram,
    /// Bound slot `n` in `range` takes the value of `probes[n]`.
    probes: Vec<Operand>,
    residual_indices: Vec<usize>,
}

impl DirectPlan {
    /// True when this plan has a direct execution path (either point lookup
    /// or index-ordered range scan).
    pub(crate) fn has_direct_path(&self) -> bool {
        self.direct_point.is_some() || self.direct_index_range.is_some()
    }

    /// The rows an execution with `binds` keeps.
    fn window(&self, binds: &[Value], config: &dyn BindConfig) -> Result<RowWindow, DbError> {
        match &self.limit {
            Some(limit) => limit.resolve(|operand| {
                eval_operand(operand, None, binds, config).map(|value| value.into_owned())
            }),
            None => Ok(RowWindow {
                offset: 0,
                count: None,
            }),
        }
    }
}

#[derive(Debug, Clone)]
struct PointSpec {
    target: PointTarget,
    /// Indices into `DirectPlan::predicate` that still need in-memory
    /// checking after decoding the single row.
    residual_indices: Vec<usize>,
}

#[derive(Debug, Clone)]
enum PointTarget {
    PrimaryKey {
        keys: Vec<(DataType, Domain, Operand)>,
    },
    UniqueIndex {
        index_id: u32,
        keys: Vec<(DataType, Domain, Operand)>,
    },
}

#[derive(Debug, Clone)]
enum Projection {
    Column { source_idx: usize },
    Literal(Value),
    Expression(BoundExpr),
    CountStar,
}

#[derive(Debug, Clone)]
struct Conjunct {
    left: Operand,
    op: CompareOp,
    right: Operand,
}

#[derive(Debug, Clone)]
struct DirectSortKey {
    source_idx: usize,
    /// The sorted column's domain.
    domain: trixdb_core::Domain,
    desc: bool,
    nulls_first: bool,
}

#[derive(Debug, Clone)]
enum Operand {
    Column {
        index: usize,
        data_type: DataType,
        /// MySQL declaration (`year`, `float`, `tinyint`, …). Empty when the
        /// column has only its canonical [`DataType`].
        declared: String,
        /// The column's resolved domain, copied once at plan compile time.
        domain: Domain,
    },
    OuterCol {
        index: usize,
    },
    Bind {
        index: usize,
    },
    /// A literal as the binder converted it for its comparison.
    Literal(Value),
}

/// Whether the limit says how many rows to keep, not only which to skip.
fn counts_rows(limit: &Option<RowLimit<Operand>>) -> bool {
    limit.as_ref().is_some_and(|limit| limit.count.is_some())
}

/// A row limit operand that is a constant or a parameter by itself.
fn limit_operand(operand: &BoundExpr) -> Option<Operand> {
    match operand.node() {
        ExprKind::BindSlot { index, .. } => Some(Operand::Bind { index: *index }),
        _ if trixdb_ir::expr::contains_open_value(operand) => None,
        _ => operand
            .eval(&Row::new(Vec::new()))
            .ok()
            .map(Operand::Literal),
    }
}

/// Cardinality proof for the materializing gate: every column of the primary
/// key or of one unique index carries an equality comparison, so at most one
/// row can match no matter what values the binds take. Oracle partial-NULL
/// composite-key duplication does not weaken this: a fully equality-constrained
/// key either matches nothing (any NULL constant never compares equal) or one
/// exact key value, which uniqueness stores once.
fn uniquely_bounded_by_equality(table: &TableDef, predicate: &[Conjunct]) -> bool {
    let mut equality_columns = std::collections::BTreeSet::new();
    for comparison in predicate {
        // `a = b` between two columns bounds neither; outer-row columns are
        // constants of one evaluation.
        let (column, other) = match (&comparison.left, &comparison.right) {
            (Operand::Column { index, .. }, other) | (other, Operand::Column { index, .. }) => {
                (*index, other)
            }
            _ => continue,
        };
        if comparison.op == CompareOp::Eq && !matches!(other, Operand::Column { .. }) {
            equality_columns.insert(column);
        }
    }
    if equality_columns.is_empty() {
        return false;
    }
    let covers = |columns: &[usize]| {
        !columns.is_empty() && columns.iter().all(|c| equality_columns.contains(c))
    };
    if covers(&table.primary_key) {
        return true;
    }
    table.indexes.iter().any(|index| {
        index.unique
            && index.state.enabled
            && covers(
                &index
                    .columns
                    .iter()
                    .map(|column| column.column_idx)
                    .collect::<Vec<_>>(),
            )
    })
}

/// Only row-local, side-effect-free expression nodes can run in the direct
/// subquery projection. Mark every column the expression needs to decode.
fn direct_projection_columns(expr: ExprRef<'_>, needed: &mut [bool]) -> Option<()> {
    match expr.node() {
        ExprKind::Column { index, .. } => *needed.get_mut(*index)? = true,
        ExprKind::Literal(_) => {}
        ExprKind::Unary { expr, .. } => direct_projection_columns(expr, needed)?,
        ExprKind::Binary { left, right, .. } => {
            direct_projection_columns(left, needed)?;
            direct_projection_columns(right, needed)?;
        }
        ExprKind::Scalar {
            func: trixdb_ir::expr::ScalarFunc::MySql(call),
            args,
        } if matches!(
            call.func,
            trixdb_ir::mysql::Func::Add
                | trixdb_ir::mysql::Func::Sub
                | trixdb_ir::mysql::Func::Mul
                | trixdb_ir::mysql::Func::Div
                | trixdb_ir::mysql::Func::IntDiv
                | trixdb_ir::mysql::Func::Mod
                | trixdb_ir::mysql::Func::Neg
        ) =>
        {
            for arg in args {
                direct_projection_columns(arg, needed)?;
            }
        }
        _ => return None,
    }
    Some(())
}

impl DirectPlan {
    /// The direct point or index walk of a statement's bound tree.
    pub(crate) fn select(logical: &LogicalQuery, catalog_generation: u64) -> Option<Self> {
        if logical.outer_reach > 0 {
            return None;
        }
        Self::recognize(logical, catalog_generation, false).filter(Self::has_direct_path)
    }

    /// A scalar or `EXISTS` subquery body that is evaluated per outer row
    /// without building operators, whichever access path it takes.
    pub(crate) fn subquery(logical: &LogicalQuery, catalog_generation: u64) -> Option<Self> {
        if logical.row_limit.is_some() {
            return None;
        }
        Self::recognize(logical, catalog_generation, true)
    }

    fn recognize(logical: &LogicalQuery, catalog_generation: u64, subquery: bool) -> Option<Self> {
        if !logical.recursion.is_empty()
            || logical.deferred_projection.is_some()
            || logical
                .row_limit
                .as_ref()
                .is_some_and(|limit| limit.needs_sorted_input())
        {
            return None;
        }
        // `None` is an operand only the compiled plan can evaluate.
        let operand = |operand: &Option<BoundExpr>| match operand {
            Some(operand) => limit_operand(operand).map(Some),
            None => Some(None),
        };
        let limit = match &logical.row_limit {
            Some(limit) => Some(RowLimit {
                offset: operand(&limit.offset)?,
                count: operand(&limit.count)?,
                percent: false,
                ties: false,
                clamped: limit.clamped,
            }),
            None => None,
        };
        let mut aggregate = None;
        let (relation, outputs) = match logical.body.as_ref() {
            LogicalPlan::Project {
                input,
                exprs,
                subqueries: None,
                ..
            } => (input, Some(exprs)),
            LogicalPlan::Aggregate {
                input,
                group_exprs,
                specs,
                output_exprs,
                having: None,
                ..
            } if subquery
                && group_exprs.is_empty()
                && matches!(specs.as_slice(), [spec] if direct_aggregate(spec))
                && matches!(output_exprs.as_slice(), [output]
                    if matches!(output.node(), ExprKind::AggregateRef(0))) =>
            {
                aggregate = specs.first().filter(|spec| spec.arg.is_some()).cloned();
                (input, None)
            }
            _ => return None,
        };
        let (relation, lock) = match relation.as_ref() {
            LogicalPlan::LockRows { input, targets } => match targets.as_slice() {
                [target] if !subquery => (input, Some(target.spec)),
                _ => return None,
            },
            _ => (relation, None),
        };
        let (table, filter) = match relation.as_ref() {
            LogicalPlan::TableScan(scan) if scan.scan_predicate.is_none() => (&scan.table, None),
            LogicalPlan::Selection {
                input,
                direct_filter,
                post_conjuncts,
                subqueries: None,
                ..
            } if post_conjuncts.is_empty() => match input.as_ref() {
                LogicalPlan::TableScan(scan)
                    if direct_filter.is_some() || scan.scan_predicate.is_none() =>
                {
                    (&scan.table, direct_filter.as_ref())
                }
                _ => return None,
            },
            _ => return None,
        };
        let table = Arc::clone(table);
        let width = table.columns.len();
        let mut needed_columns = vec![false; width];
        let mut proj_needed_columns = vec![false; width];

        let is_count_star = outputs.is_none() && aggregate.is_none();
        if let Some(spec) = &aggregate {
            match spec.arg.as_deref().map(BoundExpr::node) {
                Some(ExprKind::Column { index, .. }) if *index < width => {
                    needed_columns[*index] = true;
                }
                _ => return None,
            }
        }
        let mut projection = Vec::new();
        match outputs {
            None => projection.push(Projection::CountStar),
            Some(exprs) => {
                for expr in exprs {
                    match expr.node() {
                        // Positions past the table's columns are row numbers
                        // and other appended values.
                        ExprKind::Column { index, .. } if *index < width => {
                            needed_columns[*index] = true;
                            proj_needed_columns[*index] = true;
                            projection.push(Projection::Column { source_idx: *index });
                        }
                        ExprKind::Literal(value) if subquery => {
                            projection.push(Projection::Literal(value.clone()));
                        }
                        _ if subquery && logical.order_by.is_none() => {
                            direct_projection_columns(expr.as_ref(), &mut needed_columns)?;
                            direct_projection_columns(expr.as_ref(), &mut proj_needed_columns)?;
                            projection.push(Projection::Expression(expr.clone()));
                        }
                        _ => return None,
                    }
                }
            }
        }
        if projection.is_empty() {
            return None;
        }
        let mut seen_columns = std::collections::BTreeSet::new();
        let projection_unique = projection.iter().all(|item| match item {
            Projection::Column { source_idx } => seen_columns.insert(*source_idx),
            Projection::Expression(_) => false,
            _ => true,
        });

        let mut predicate = Vec::new();
        if let Some(filter) = filter {
            collect_conjuncts(filter.as_ref(), &table, subquery, &mut predicate)?;
        }
        for conjunct in &predicate {
            for operand in [&conjunct.left, &conjunct.right] {
                if let Operand::Column { index, .. } = operand {
                    needed_columns[*index] = true;
                }
            }
        }

        let output_width = logical.output_schema.len();
        let mut sort_keys = Vec::new();
        if let Some(keys) = &logical.order_by {
            // An aggregate's one row has no order.
            outputs?;
            for key in keys {
                let ExprKind::Column { index, .. } = key.expr.node() else {
                    return None;
                };
                let source_idx = if *index < output_width {
                    match projection.get(*index)? {
                        Projection::Column { source_idx } => *source_idx,
                        _ => return None,
                    }
                } else if logical.carry_input_for_order && *index - output_width < width {
                    *index - output_width
                } else {
                    return None;
                };
                needed_columns[source_idx] = true;
                sort_keys.push(DirectSortKey {
                    source_idx,
                    domain: table.columns[source_idx].domain.clone(),
                    desc: key.desc,
                    nulls_first: key.nulls_first,
                });
            }
        }

        let uniquely_bounded = uniquely_bounded_by_equality(&table, &predicate);
        let direct_point = if !subquery
            && sort_keys.is_empty()
            && table.partition.is_none()
            && !predicate.is_empty()
        {
            build_point_spec(&table, &predicate)
        } else {
            None
        };
        let direct_index_range =
            if !subquery && lock.is_none() && table.partition.is_none() && direct_point.is_none() {
                build_index_spec(&table, &predicate, &sort_keys, counts_rows(&limit))
            } else {
                None
            };
        if limit.is_some() && !uniquely_bounded && direct_index_range.is_none() {
            return None;
        }

        Some(Self {
            catalog_generation,
            limit,
            lock,
            table,
            projection,
            is_count_star,
            aggregate,
            projection_unique,
            predicate,
            sort_keys,
            needed_columns,
            proj_needed_columns,
            output_schema: logical.output_schema.as_slice().into(),
            direct_point,
            direct_index_range,
        })
    }
}

/// Flatten an `AND` chain of column comparisons, or `None` when any conjunct
/// is something else.
fn collect_conjuncts(
    expr: ExprRef<'_>,
    table: &TableDef,
    subquery: bool,
    out: &mut Vec<Conjunct>,
) -> Option<()> {
    let ExprKind::Binary { left, op, right } = expr.node() else {
        return None;
    };
    let op = match op {
        BinaryOp::And => {
            collect_conjuncts(left, table, subquery, out)?;
            return collect_conjuncts(right, table, subquery, out);
        }
        BinaryOp::Eq => CompareOp::Eq,
        BinaryOp::NotEq => CompareOp::NotEq,
        BinaryOp::Lt => CompareOp::Lt,
        BinaryOp::LtEq => CompareOp::LtEq,
        BinaryOp::Gt => CompareOp::Gt,
        BinaryOp::GtEq => CompareOp::GtEq,
        _ => return None,
    };
    let operand = |expr: ExprRef<'_>| match expr.typed_bind().unwrap_or(expr).node() {
        ExprKind::Column {
            index,
            data_type,
            declared,
        } => table.columns.get(*index).map(|column| Operand::Column {
            index: *index,
            data_type: data_type.clone(),
            declared: declared.clone(),
            domain: column.domain.clone(),
        }),
        ExprKind::Literal(value) => Some(Operand::Literal(value.clone())),
        ExprKind::BindSlot { index, .. } => Some(Operand::Bind { index: *index }),
        ExprKind::Outer { index, .. } if subquery => Some(Operand::OuterCol { index: *index }),
        _ => None,
    };
    out.push(Conjunct {
        left: operand(left)?,
        op,
        right: operand(right)?,
    });
    Some(())
}

fn bind_value<'a>(value: &'a Value, config: &dyn BindConfig) -> std::borrow::Cow<'a, Value> {
    use std::borrow::Cow;
    match value {
        Value::Varchar(text) if text.is_empty() && config.empty_string_as_null() => {
            Cow::Owned(Value::Null)
        }
        other => Cow::Borrowed(other),
    }
}

/// Whether Oracle typing would leave every comparison of `plan` as it is for
/// these values, so the plan runs unchanged: each parameter or literal is
/// compared with a column of its own kind (an integer or decimal against a
/// number, non-empty text against variable-length text). Anything else, NULL,
/// empty text that Oracle reads as NULL, blank-padded or national text, dates,
/// and outer columns, goes through [`oracle_prepared_plan`].
fn oracle_completes_unchanged(
    plan: &DirectPlan,
    binds: &[Value],
    outer_row: Option<&[Value]>,
) -> bool {
    // The column's domain decides padding: a CHAR column is typed as text.
    fn same_kind(column: &DataType, domain: &Domain, value: &Value) -> bool {
        let unpadded = matches!(
            domain,
            Domain::Text {
                padding: trixdb_core::domain::Pad::None,
                ..
            }
        );
        match (column, value) {
            (DataType::Decimal { .. } | DataType::Int64, Value::Int64(_)) => true,
            (DataType::Decimal { .. }, Value::Decimal(_)) => true,
            (DataType::Varchar { .. }, Value::Varchar(text)) => unpadded && !text.is_empty(),
            (DataType::Text(text_type), Value::Varchar(text)) => {
                unpadded && text_type.kind == trixdb_core::TextKind::Varchar2 && !text.is_empty()
            }
            _ => false,
        }
    }
    plan.predicate.iter().all(|comparison| {
        let (column, domain, other) = match (&comparison.left, &comparison.right) {
            (
                Operand::Column {
                    data_type, domain, ..
                },
                other,
            )
            | (
                other,
                Operand::Column {
                    data_type, domain, ..
                },
            ) => (data_type, domain, other),
            _ => return false,
        };
        match other {
            Operand::Bind { index } => binds
                .get(*index)
                .is_some_and(|value| same_kind(column, domain, value)),
            Operand::OuterCol { index } => outer_row
                .and_then(|values| values.get(*index))
                .is_some_and(|value| same_kind(column, domain, value)),
            Operand::Literal(value) => same_kind(column, domain, value),
            Operand::Column { .. } => false,
        }
    })
}

/// Complete a direct plan's comparisons with the values this execution
/// supplies. A comparison whose column itself must be converted (text against
/// a number) cannot keep the direct path; returning `None` sends the execution
/// to the generic compiled plan.
fn oracle_prepared_plan(
    plan: &DirectPlan,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    config: &dyn BindConfig,
) -> Result<Option<DirectPlan>, DbError> {
    if config.dialect() != trixdb_core::Dialect::Oracle {
        return Ok(None);
    }
    let operand_expr = |operand: &Operand| -> Result<BoundExpr, DbError> {
        Ok(match operand {
            Operand::Column {
                index,
                data_type,
                declared,
                ..
            } => BoundExpr::column(*index, data_type.clone(), declared.clone()),
            Operand::OuterCol { index } => {
                let value = outer_row
                    .and_then(|values| values.get(*index))
                    .cloned()
                    .unwrap_or(Value::Null);
                BoundExpr::literal(bind_value(&value, config).into_owned())
            }
            Operand::Bind { index } => {
                let Some(value) = binds.get(*index) else {
                    return Err(DbError::TypeMismatch(format!(
                        "bind requires value at index {index}, but only {} values were supplied",
                        binds.len()
                    )));
                };
                BoundExpr::literal(bind_value(value, config).into_owned())
            }
            Operand::Literal(value) => BoundExpr::literal(value.clone()),
        })
    };
    let keep_operand = |original: &Operand, completed: ExprRef<'_>| -> Option<Operand> {
        match original {
            Operand::Column {
                index,
                data_type,
                declared,
                ..
            } => match completed.node() {
                ExprKind::Column {
                    index: completed_index,
                    data_type: completed_type,
                    declared: completed_declared,
                } if completed_index == index
                    && completed_type == data_type
                    && completed_declared == declared =>
                {
                    Some(original.clone())
                }
                _ => None,
            },
            Operand::Bind { .. } | Operand::OuterCol { .. } | Operand::Literal(_) => {
                match completed.node() {
                    ExprKind::Literal(value) => Some(Operand::Literal(value.clone())),
                    _ => None,
                }
            }
        }
    };
    let mut predicate = Vec::with_capacity(plan.predicate.len());
    for comparison in &plan.predicate {
        let completed = crate::dialect::oracle::typing::complete_runtime(
            config,
            BoundExpr::binary(
                operand_expr(&comparison.left)?,
                comparison.op.into(),
                operand_expr(&comparison.right)?,
            ),
        )?;
        let ExprKind::Binary { left, right, .. } = completed.node() else {
            return Ok(None);
        };
        let Some(left) = keep_operand(&comparison.left, left) else {
            return Ok(None);
        };
        let Some(right) = keep_operand(&comparison.right, right) else {
            return Ok(None);
        };
        predicate.push(Conjunct {
            left,
            op: comparison.op,
            right,
        });
    }
    let mut prepared = plan.clone();
    prepared.predicate = predicate;
    if plan.direct_point.is_some() {
        prepared.direct_point = build_point_spec(&prepared.table, &prepared.predicate);
        if prepared.direct_point.is_none() {
            return Ok(None);
        }
    }
    if plan.direct_index_range.is_some() {
        prepared.direct_index_range = build_index_spec(
            &prepared.table,
            &prepared.predicate,
            &prepared.sort_keys,
            counts_rows(&prepared.limit),
        );
        if prepared.direct_index_range.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(prepared))
}

/// A `column <op> constant-or-bind` comparison with the column on the left.
fn column_probe(comparison: &Conjunct) -> Option<(usize, CompareOp, &Operand)> {
    let (column, op, probe) = match (&comparison.left, &comparison.right) {
        (Operand::Column { index, .. }, probe) => (*index, comparison.op, probe),
        (probe, Operand::Column { index, .. }) => (*index, comparison.op.flip(), probe),
        _ => return None,
    };
    match probe {
        Operand::Bind { .. } | Operand::Literal(_) => Some((column, op, probe)),
        Operand::Column { .. } | Operand::OuterCol { .. } => None,
    }
}

fn build_index_spec(
    table: &TableDef,
    predicate: &[Conjunct],
    sort_keys: &[DirectSortKey],
    limited: bool,
) -> Option<IndexSpec> {
    let order = match sort_keys {
        [] => None,
        [key] => Some(RangeOrder {
            column: key.source_idx,
            desc: key.desc,
            nulls_first: key.nulls_first,
        }),
        _ => return None,
    };
    // The planner addresses probes by conjunct ordinal until the chosen
    // bounds are renumbered into dense slots below.
    let conjuncts: Vec<RangeConjunct> = predicate
        .iter()
        .enumerate()
        .filter_map(|(ordinal, comparison)| {
            let (column, op, _) = column_probe(comparison)?;
            Some(RangeConjunct {
                ordinal,
                column,
                op,
                probe: ordinal,
            })
        })
        .collect();
    let IndexRangeChoice { mut range, covered } =
        choose_index_range(table, &conjuncts, order, limited)?;

    let mut probes = Vec::new();
    let mut slot = |bound: &mut usize| -> Option<()> {
        let (_, _, probe) = column_probe(predicate.get(*bound)?)?;
        *bound = probes.len();
        probes.push(probe.clone());
        Some(())
    };
    if let Some(eq) = range.eq.as_mut() {
        slot(eq)?;
    }
    if let Some(lower) = range.lower.as_mut() {
        slot(&mut lower.probe)?;
    }
    if let Some(upper) = range.upper.as_mut() {
        slot(&mut upper.probe)?;
    }
    let residual_indices = (0..predicate.len())
        .filter(|index| covered[0] != Some(*index) && covered[1] != Some(*index))
        .collect();
    Some(IndexSpec {
        range,
        probes,
        residual_indices,
    })
}

fn build_point_spec(table: &TableDef, predicate: &[Conjunct]) -> Option<PointSpec> {
    let find_eq = |col_idx: usize| -> Option<(usize, Operand)> {
        predicate.iter().enumerate().find_map(|(pred_idx, cmp)| {
            let (column, op, probe) = column_probe(cmp)?;
            (column == col_idx && op == CompareOp::Eq).then(|| (pred_idx, probe.clone()))
        })
    };

    if !table.primary_key.is_empty() {
        let mut keys = Vec::with_capacity(table.primary_key.len());
        let mut covered = Vec::with_capacity(table.primary_key.len());
        let mut ok = true;
        for &pk_col in &table.primary_key {
            if let Some((pred_idx, op)) = find_eq(pk_col) {
                keys.push((
                    table.columns[pk_col].data_type.clone(),
                    table.columns[pk_col].domain.clone(),
                    op,
                ));
                covered.push(pred_idx);
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            let residual_indices = (0..predicate.len())
                .filter(|idx| !covered.contains(idx))
                .collect();
            return Some(PointSpec {
                target: PointTarget::PrimaryKey { keys },
                residual_indices,
            });
        }
    }

    for index in table
        .usable_indexes()
        .filter(|idx| idx.unique && idx.state.enabled)
    {
        let mut keys = Vec::with_capacity(index.columns.len());
        let mut covered = Vec::with_capacity(index.columns.len());
        let mut ok = true;
        for col in &index.columns {
            if let Some((pred_idx, op)) = find_eq(col.column_idx) {
                keys.push((
                    table.columns[col.column_idx].data_type.clone(),
                    table.columns[col.column_idx].domain.clone(),
                    op,
                ));
                covered.push(pred_idx);
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            let residual_indices = (0..predicate.len())
                .filter(|idx| !covered.contains(idx))
                .collect();
            return Some(PointSpec {
                target: PointTarget::UniqueIndex {
                    index_id: index.id,
                    keys,
                },
                residual_indices,
            });
        }
    }

    None
}

fn operand_bound(
    operand: &Operand,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    config: &dyn BindConfig,
) -> Result<BoundExpr, DbError> {
    match operand {
        Operand::Column {
            index,
            data_type,
            declared,
            ..
        } => Ok(BoundExpr::column(
            *index,
            data_type.clone(),
            declared.clone(),
        )),
        Operand::OuterCol { index } => {
            let value = outer_row
                .and_then(|values| values.get(*index))
                .cloned()
                .unwrap_or(Value::Null);
            let value = match value {
                Value::Varchar(s) if config.empty_string_as_null() && s.is_empty() => Value::Null,
                other => other,
            };
            Ok(BoundExpr::literal(value))
        }
        Operand::Bind { index } => {
            let Some(value) = binds.get(*index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind requires value at index {index}, but only {} values were supplied",
                    binds.len()
                )));
            };
            let value = match value {
                Value::Varchar(s) if config.empty_string_as_null() && s.is_empty() => Value::Null,
                other => other.clone(),
            };
            Ok(BoundExpr::literal(value))
        }
        Operand::Literal(value) => Ok(BoundExpr::literal(value.clone())),
    }
}

fn instantiate_predicate(
    plan: &DirectPlan,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    config: &dyn BindConfig,
) -> Result<Option<BoundExpr>, DbError> {
    let mut predicate = None;
    for comparison in &plan.predicate {
        let comparison = BoundExpr::binary(
            operand_bound(&comparison.left, binds, outer_row, config)?,
            comparison.op.into(),
            operand_bound(&comparison.right, binds, outer_row, config)?,
        );
        predicate = Some(match predicate {
            None => comparison,
            Some(existing) => BoundExpr::binary(existing, BinaryOp::And, comparison),
        });
    }
    Ok(predicate)
}

/// An ungrouped subquery aggregate the direct path folds: `COUNT(*)`, or one
/// plain aggregate whose argument the plan checks is a column.
fn direct_aggregate(spec: &trixdb_ir::spec::AggregateSpec<BoundExpr>) -> bool {
    !spec.distinct
        && spec.ordered.is_none()
        && match spec.func {
            AggregateFunc::Count => true,
            AggregateFunc::Min | AggregateFunc::Max | AggregateFunc::Sum | AggregateFunc::Avg => {
                spec.arg.is_some()
            }
            _ => false,
        }
}

/// Evaluate a scalar or `EXISTS` subquery body for one outer row. The access
/// path is chosen from the instantiated bounds, so each row can take a point,
/// range, index or full read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_with_outer(
    plan: &DirectPlan,
    txn: &Transaction,
    frozen: &trixdb_storage::FrozenReadView,
    catalog: &crate::catalog::CatalogState,
    config: &dyn BindConfig,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    row_limit: Option<usize>,
    instr: Option<&crate::controls::PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<DirectQueryRows>, DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Err(DbError::Internal(
            "stale direct plan reached execution".into(),
        ));
    }
    let prepared;
    let plan = if config.dialect() == trixdb_core::Dialect::Oracle
        && !oracle_completes_unchanged(plan, binds, outer_row)
    {
        let Some(rewritten) = oracle_prepared_plan(plan, binds, outer_row, config)? else {
            return Ok(None);
        };
        prepared = rewritten;
        &prepared
    } else {
        plan
    };
    if row_limit == Some(0) {
        return Ok(Some((plan.output_schema.clone(), Vec::new())));
    }
    let predicate = instantiate_predicate(plan, binds, outer_row, config)?;
    let partition_list = partitions_for_scan(
        txn,
        catalog,
        &plan.table,
        &partition_bounds(&plan.table, predicate.as_ref()),
        None,
    )?;
    // Plans are not compiled under the forced-base-scan control.
    let exact = predicate
        .as_ref()
        .is_some_and(|pred| exactly_enforced(pred, &plan.table, false));
    let all_false_needed;
    let needed = if plan.is_count_star && exact {
        all_false_needed = vec![false; plan.table.columns.len()];
        &all_false_needed
    } else {
        &plan.needed_columns
    };
    let rows = scan_table_rows(
        frozen,
        &plan.table,
        &partition_list,
        &choose_access(&plan.table, predicate.as_ref(), false),
        RowRead {
            needed_columns: Some(needed),
            filter: None,
            instr,
            cancel,
        },
    )?;
    // The residual filter may only be skipped when the chosen access enforces
    // the predicate exactly.
    let residual = if exact { None } else { predicate };

    if let Some(spec) = &plan.aggregate {
        let mut state = trixdb_executor::volcano::agg::AggState::new(spec);
        let mut examined = 0u64;
        for located in rows {
            examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            let row = Row::new(located.values);
            if let Some(predicate) = &residual
                && predicate.eval(&row)?.truthy() != Some(true)
            {
                continue;
            }
            state.update(spec, &row)?;
        }
        return Ok(Some((
            plan.output_schema.clone(),
            vec![Row::new(vec![state.finish()?])],
        )));
    }

    if plan.is_count_star {
        let count = if let Some(predicate) = &residual {
            let mut matched = 0i64;
            let mut examined = 0u64;
            for located in rows {
                examined += 1;
                if examined.is_multiple_of(256) {
                    cancel.check()?;
                }
                let row = Row::new(located.values);
                if predicate.eval(&row)?.truthy() == Some(true) {
                    matched += 1;
                }
            }
            matched
        } else {
            rows.len() as i64
        };
        return Ok(Some((
            plan.output_schema.clone(),
            vec![Row::new(vec![Value::Int64(count)])],
        )));
    }

    let mut filtered = Vec::with_capacity(rows.len());
    let mut examined = 0u64;
    let mut charged = 0u64;
    let sorting = !plan.sort_keys.is_empty();
    let cap = if sorting { None } else { row_limit };
    for located in rows {
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let row = Row::new(located.values);
        if let Some(predicate) = &residual
            && predicate.eval(&row)?.truthy() != Some(true)
        {
            continue;
        }
        // Rows that survive the filter and then sort are the blocking
        // workspace; charge them against the operator budget exactly as the
        // generic sort executor would.
        if sorting {
            charged += trixdb_executor::operators::estimate_row_bytes(&row);
            if charged > config.operator_budget_bytes() {
                return Err(DbError::ResourceExceeded(format!(
                    "sort materialization exceeds the operator budget of {} bytes",
                    config.operator_budget_bytes()
                )));
            }
        }
        filtered.push(row);
        if let Some(limit) = cap
            && filtered.len() >= limit
        {
            break;
        }
    }
    if sorting {
        let mut input_sorted = true;
        for pair in filtered.windows(2) {
            if compare_rows_for_sort(&pair[0], &pair[1], &plan.sort_keys)
                == std::cmp::Ordering::Greater
            {
                input_sorted = false;
                break;
            }
        }
        if !input_sorted {
            filtered.sort_by(|a, b| compare_rows_for_sort(a, b, &plan.sort_keys));
        }
        if let Some(limit) = row_limit
            && filtered.len() > limit
        {
            filtered.truncate(limit);
        }
    }

    let mut out = Vec::with_capacity(filtered.len());
    for row in filtered {
        let mut source = row.values;
        let mut values = Vec::with_capacity(plan.projection.len());
        if plan.projection_unique {
            for projection in &plan.projection {
                match projection {
                    Projection::Column { source_idx } => {
                        let Some(value) = source.get_mut(*source_idx) else {
                            return Err(DbError::Internal(format!(
                                "row column index {} out of bounds",
                                source_idx
                            )));
                        };
                        values.push(std::mem::replace(value, Value::Null));
                    }
                    Projection::Literal(lit) => values.push(lit.clone()),
                    Projection::Expression(expr) => {
                        values.push(expr.eval(&Row::new(source.clone()))?)
                    }
                    Projection::CountStar => unreachable!("handled above"),
                }
            }
        } else {
            for projection in &plan.projection {
                match projection {
                    Projection::Column { source_idx } => {
                        let Some(value) = source.get(*source_idx) else {
                            return Err(DbError::Internal(format!(
                                "row column index {} out of bounds",
                                source_idx
                            )));
                        };
                        values.push(value.clone());
                    }
                    Projection::Literal(lit) => values.push(lit.clone()),
                    Projection::Expression(expr) => {
                        values.push(expr.eval(&Row::new(source.clone()))?)
                    }
                    Projection::CountStar => unreachable!("handled above"),
                }
            }
        }
        out.push(Row::new(values));
    }
    Ok(Some((plan.output_schema.clone(), out)))
}

fn compare_rows_for_sort(a: &Row, b: &Row, keys: &[DirectSortKey]) -> std::cmp::Ordering {
    for key in keys {
        let ordering = compare_keys_for_sort(
            Some(&key.domain),
            &a.values[key.source_idx],
            &b.values[key.source_idx],
            key.desc,
            key.nulls_first,
        );
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

fn eval_operand<'a>(
    operand: &'a Operand,
    row_vals: Option<&'a [Value]>,
    binds: &'a [Value],
    config: &dyn BindConfig,
) -> Result<std::borrow::Cow<'a, Value>, DbError> {
    use std::borrow::Cow;
    match operand {
        Operand::Column { index, .. } => {
            let row = row_vals
                .ok_or_else(|| DbError::Internal("column operand in point key lookup".into()))?;
            Ok(Cow::Borrowed(&row[*index]))
        }
        Operand::OuterCol { .. } => Err(DbError::Internal(
            "outer column operand in non-subquery direct lookup".into(),
        )),
        Operand::Literal(v) => Ok(Cow::Borrowed(v)),
        Operand::Bind { index } => {
            let Some(val) = binds.get(*index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind requires value at index {index}, but only {} values were supplied",
                    binds.len()
                )));
            };
            match val {
                Value::Varchar(s) if config.empty_string_as_null() && s.is_empty() => {
                    Ok(Cow::Owned(Value::Null))
                }
                other => Ok(Cow::Borrowed(other)),
            }
        }
    }
}

/// Rewrite a comparison operand the way assignment to the column would (two-
/// digit YEAR, `TRUE` against `TINYINT(1)`) for columns with a declaration.
fn align_declared<'a>(
    domain: &Domain,
    declared: &str,
    value: std::borrow::Cow<'a, Value>,
) -> std::borrow::Cow<'a, Value> {
    use std::borrow::Cow;
    if declared.is_empty() || value.as_ref().is_null() {
        return value;
    }
    match domain.normalize_input("", value.as_ref().clone()) {
        Ok(next) => Cow::Owned(next),
        Err(_) => value,
    }
}

fn eval_conjunct_on_row(
    cmp: &Conjunct,
    row_vals: &[Value],
    binds: &[Value],
    config: &dyn BindConfig,
) -> Result<bool, DbError> {
    let mut left = eval_operand(&cmp.left, Some(row_vals), binds, config)?;
    let mut right = eval_operand(&cmp.right, Some(row_vals), binds, config)?;
    match (&cmp.left, &cmp.right) {
        (
            Operand::Column {
                domain, declared, ..
            },
            _,
        ) => {
            right = align_declared(domain, declared, right);
        }
        (
            _,
            Operand::Column {
                domain, declared, ..
            },
        ) => {
            left = align_declared(domain, declared, left);
        }
        _ => {}
    }
    let Some(ord) = trixdb_ir::expr::compare_sql_values(&left, &right)? else {
        return Ok(false);
    };
    Ok(cmp.op.holds(ord))
}

type DirectQueryRows = (Arc<[ColumnMeta]>, Vec<Row>);

#[inline]
fn eval_conjunct_raw(
    raw: &RawRow<'_>,
    cmp: &Conjunct,
    binds: &[Value],
    config: &dyn BindConfig,
) -> Result<RawTruth, DbError> {
    let (col_idx, col_ty, domain, declared, raw_op, other) = match (&cmp.left, &cmp.right) {
        (
            Operand::Column {
                index,
                data_type,
                declared,
                domain,
            },
            other,
        ) => (*index, data_type, domain, declared.as_str(), cmp.op, other),
        (
            other,
            Operand::Column {
                index,
                data_type,
                declared,
                domain,
            },
        ) => (
            *index,
            data_type,
            domain,
            declared.as_str(),
            cmp.op.flip(),
            other,
        ),
        _ => return Ok(RawTruth::Undecided),
    };
    if matches!(other, Operand::Column { .. } | Operand::OuterCol { .. }) {
        return Ok(RawTruth::Undecided);
    }
    let rhs = align_declared(domain, declared, eval_operand(other, None, binds, config)?);
    if rhs.is_null() {
        return Ok(RawTruth::NotTrue);
    }
    if !compares_raw(col_ty, &rhs) {
        return Ok(RawTruth::Undecided);
    }
    Ok(match compare_raw(raw, col_idx, &rhs)? {
        RawCol::Value(ordering) if raw_op.holds(ordering) => RawTruth::True,
        RawCol::Value(_) | RawCol::Null => RawTruth::NotTrue,
        RawCol::Fallback => RawTruth::Undecided,
    })
}

#[inline]
fn eval_residual_and_decode(
    bytes: &[u8],
    plan: &DirectPlan,
    residual_indices: &[usize],
    binds: &[Value],
    config: &dyn BindConfig,
    instr: Option<&PlanInstrumentation>,
    row_vals: &mut Vec<Value>,
) -> Result<bool, DbError> {
    let full_decode = instr.is_some_and(|i| i.controls.full_decode);
    if !full_decode {
        let raw_row = RawRow::parse(bytes)?;
        let mut fallback = false;
        for &pred_idx in residual_indices {
            match eval_conjunct_raw(&raw_row, &plan.predicate[pred_idx], binds, config)? {
                RawTruth::NotTrue => {
                    if let Some(instr) = instr {
                        instr.stats.count(&instr.stats.projected_row_decodes, 1);
                    }
                    return Ok(false);
                }
                RawTruth::True => {}
                RawTruth::Undecided => {
                    fallback = true;
                    break;
                }
            }
        }
        if !fallback {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.projected_row_decodes, 1);
            }
            raw_row.decode_into(Some(plan.proj_needed_columns.as_slice()), row_vals)?;
            #[cfg(feature = "test-support")]
            if instr.is_some_and(|i| i.controls.poison_decode) {
                for (value, is_needed) in row_vals
                    .iter_mut()
                    .zip(plan.proj_needed_columns.iter().copied())
                {
                    if !is_needed {
                        *value =
                            Value::Bytes(trixdb_rowstore::encode::OMITTED_SLOT_POISON.to_vec());
                    }
                }
            }
            return Ok(true);
        }
    }

    let needed = if full_decode {
        None
    } else if residual_indices.is_empty() {
        Some(plan.proj_needed_columns.as_slice())
    } else {
        Some(plan.needed_columns.as_slice())
    };
    trixdb_rowstore::encode::decode_scanned_row_into(bytes, needed, instr, row_vals)?;
    for &pred_idx in residual_indices {
        if !eval_conjunct_on_row(&plan.predicate[pred_idx], row_vals, binds, config)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline]
fn project_row_vals(plan: &DirectPlan, row_vals: &mut [Value]) -> Result<Row, DbError> {
    let mut out_vals = Vec::with_capacity(plan.projection.len());
    project_row_into(plan, row_vals, &mut out_vals)?;
    Ok(Row::new(out_vals))
}

/// A point read owns its decoded values. For a narrow, ordered column
/// projection, compact that allocation into the result instead of allocating
/// a second value buffer. Wide rows use the ordinary projection so a small
/// result does not retain an arbitrarily large allocation.
fn project_owned_point(plan: &DirectPlan, mut values: Vec<Value>) -> Result<Row, DbError> {
    if values.capacity() <= plan.projection.len().saturating_mul(2) {
        let mut previous = None;
        let ordered = plan.projection.iter().all(|projection| match projection {
            Projection::Column { source_idx } if previous.is_none_or(|p| p < *source_idx) => {
                previous = Some(*source_idx);
                true
            }
            _ => false,
        });
        if ordered {
            for (dst, projection) in plan.projection.iter().enumerate() {
                let Projection::Column { source_idx } = projection else {
                    unreachable!("ordered column projection");
                };
                values.swap(dst, *source_idx);
            }
            values.truncate(plan.projection.len());
            return Ok(Row::new(values));
        }
    }
    project_row_vals(plan, &mut values)
}

/// Project a decoded row into `out`, reusing the values it holds. A column
/// projected once is swapped with the decoded row's, which gets the old
/// value back for its next decode; otherwise it is copied in place.
fn project_row_into(
    plan: &DirectPlan,
    row_vals: &mut [Value],
    out: &mut Vec<Value>,
) -> Result<(), DbError> {
    out.truncate(plan.projection.len());
    for (at, proj) in plan.projection.iter().enumerate() {
        let slot = if at < out.len() {
            &mut out[at]
        } else {
            out.push(Value::Null);
            &mut out[at]
        };
        match proj {
            Projection::Column { source_idx } if plan.projection_unique => {
                std::mem::swap(slot, &mut row_vals[*source_idx]);
            }
            Projection::Column { source_idx } => slot.clone_from(&row_vals[*source_idx]),
            Projection::Literal(lit) => slot.clone_from(lit),
            Projection::Expression(expr) => *slot = expr.eval(&Row::new(row_vals.to_vec()))?,
            Projection::CountStar => {
                return Err(DbError::Internal(
                    "unexpected COUNT(*) in row projection".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Frontend side of the index range operator: selective decode, typed residual
/// comparisons and projection of one base row.
struct DirectRowDecoder<P, C> {
    plan: P,
    config: C,
    binds: Vec<Value>,
    instr: Option<Arc<PlanInstrumentation>>,
    row_vals: Vec<Value>,
}

impl<P, C> trixdb_executor::RowDecoder for DirectRowDecoder<P, C>
where
    P: std::ops::Deref<Target = DirectPlan> + Send,
    C: std::borrow::Borrow<dyn BindConfig> + Send,
{
    fn decode(&mut self, bytes: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError> {
        let plan: &DirectPlan = &self.plan;
        let Some(spec) = plan.direct_index_range.as_ref() else {
            return Err(DbError::Internal(
                "index range decoder on a plan without a range".into(),
            ));
        };
        if !eval_residual_and_decode(
            bytes,
            plan,
            &spec.residual_indices,
            &self.binds,
            self.config.borrow(),
            self.instr.as_deref(),
            &mut self.row_vals,
        )? {
            return Ok(false);
        }
        project_row_into(plan, &mut self.row_vals, out)?;
        Ok(true)
    }

    fn batch_started(&mut self) {
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.index_scans, 1);
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
    }
}

/// Direct execution on a read-only `KvSnapshot`, used by autocommit
/// single-statement SELECTs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_snapshot(
    plan: &Arc<DirectPlan>,
    snapshot: &Arc<dyn KvSnapshot>,
    snapshot_seq: u64,
    catalog: &crate::catalog::CatalogState,
    config: &dyn BindConfig,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<DirectOutput>, DbError> {
    // A snapshot has no transaction to hold a lock.
    if plan.catalog_generation != catalog.generation() || plan.lock.is_some() {
        return Ok(None);
    }
    let instr_ref = instr.map(|i| i.as_ref());
    if instr_ref.is_some_and(|i| i.controls.force_base_scan || i.controls.generic_only) {
        return Ok(None);
    }
    let prepared;
    let plan: &Arc<DirectPlan> = if config.dialect() == trixdb_core::Dialect::Oracle
        && !oracle_completes_unchanged(plan, binds, None)
    {
        let Some(rewritten) = oracle_prepared_plan(plan.as_ref(), binds, None, config)? else {
            return Ok(None);
        };
        prepared = Arc::new(rewritten);
        &prepared
    } else {
        plan
    };
    let window = plan.window(binds, config)?;
    if window.keeps_none() {
        return Ok(Some(DirectOutput::Rows(
            plan.output_schema.clone(),
            Vec::new(),
        )));
    }
    if let Some(direct) = &plan.direct_point
        && let Some((schema, rows)) = try_execute_direct_point(
            plan,
            direct,
            window,
            None,
            ReadView::Snapshot(snapshot.as_ref()),
            config,
            binds,
            instr_ref,
            cancel,
        )?
    {
        return Ok(Some(DirectOutput::Point(schema, rows)));
    }
    if let Some(spec) = &plan.direct_index_range {
        return try_execute_direct_index_range(
            plan,
            spec,
            window,
            ReadView::Snapshot(snapshot.as_ref()),
            || {
                Arc::new(FrozenReadView::from_snapshot(
                    Arc::clone(snapshot),
                    snapshot_seq,
                ))
            },
            config,
            binds,
            instr,
            cancel,
        );
    }
    Ok(None)
}

/// Direct execution inside a transaction, which takes the locks of a locking
/// read.
pub(crate) fn execute_txn(
    plan: &Arc<DirectPlan>,
    ctx: &trixdb_compiler_port::QueryContext<'_>,
) -> Result<Option<DirectOutput>, DbError> {
    let (txn, catalog, config, binds) = (ctx.txn, ctx.catalog, ctx.config, ctx.binds);
    let (instr, cancel) = (ctx.instr.as_ref(), &ctx.cancel);
    let locking = match (plan.lock, &ctx.for_update) {
        (None, _) => None,
        (Some(spec), Some(runtime)) => Some(PointLock {
            spec,
            runtime,
            frozen: ctx.frozen,
        }),
        (Some(_), None) => return Ok(None),
    };
    if plan.catalog_generation != catalog.generation() {
        return Ok(None);
    }
    let instr_ref = instr.map(|i| i.as_ref());
    if instr_ref.is_some_and(|i| i.controls.force_base_scan || i.controls.generic_only) {
        return Ok(None);
    }
    let prepared;
    let plan: &Arc<DirectPlan> = if config.dialect() == trixdb_core::Dialect::Oracle
        && !oracle_completes_unchanged(plan, binds, None)
    {
        let Some(rewritten) = oracle_prepared_plan(plan.as_ref(), binds, None, config)? else {
            return Ok(None);
        };
        prepared = Arc::new(rewritten);
        &prepared
    } else {
        plan
    };
    let window = plan.window(binds, config)?;
    if window.keeps_none() {
        return Ok(Some(DirectOutput::Rows(
            plan.output_schema.clone(),
            Vec::new(),
        )));
    }
    if let Some(direct) = &plan.direct_point
        && let Some((schema, rows)) = try_execute_direct_point(
            plan,
            direct,
            window,
            locking,
            ReadView::Txn(txn),
            config,
            binds,
            instr_ref,
            cancel,
        )?
    {
        return Ok(Some(DirectOutput::Point(schema, rows)));
    }
    if let Some(spec) = &plan.direct_index_range {
        return try_execute_direct_index_range(
            plan,
            spec,
            window,
            ReadView::Txn(txn),
            || Arc::new(FrozenReadView::capture(txn)),
            config,
            binds,
            instr,
            cancel,
        );
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn try_execute_direct_index_range(
    plan: &Arc<DirectPlan>,
    spec: &IndexSpec,
    window: RowWindow,
    view: ReadView<'_>,
    make_frozen: impl FnOnce() -> Arc<FrozenReadView>,
    config: &dyn BindConfig,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<DirectOutput>, DbError> {
    let reach = match window.reach() {
        Some(reach) => match usize::try_from(reach) {
            Ok(reach) if reach <= MAX_MATERIALIZED_LIMIT => Some(reach),
            _ => return Ok(None),
        },
        None if window.offset > 0 => return Ok(None),
        None => None,
    };
    let binding = IndexWalk::bind(&spec.range, &plan.table, &mut |slot| {
        let operand = spec
            .probes
            .get(slot)
            .ok_or_else(|| DbError::Internal(format!("index range bound {slot} has no operand")))?;
        eval_operand(operand, None, binds, config).map(|value| value.into_owned())
    })?;
    let mut walk = match binding {
        RangeBinding::Empty => {
            return Ok(Some(DirectOutput::Rows(
                plan.output_schema.clone(),
                Vec::new(),
            )));
        }
        RangeBinding::Unrepresentable => {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.program_fallbacks, 1);
            }
            return Ok(None);
        }
        RangeBinding::Walk(walk) => walk,
    };
    if let Some(instr) = instr {
        instr.stats.count(&instr.stats.program_executions, 1);
    }

    if let Some(reach) = reach {
        let mut decoder = DirectRowDecoder {
            plan: plan.as_ref(),
            config: config.snapshot(),
            binds: binds.to_vec(),
            instr: instr.cloned(),
            row_vals: Vec::with_capacity(plan.table.columns.len()),
        };
        let mut rows = trixdb_executor::collect_index_range(
            &mut walk,
            point_read(view),
            cancel,
            reach,
            &mut decoder,
        )?;
        // At most `reach`, so it fits.
        rows.drain(..rows.len().min(window.offset as usize));
        return Ok(Some(DirectOutput::Rows(plan.output_schema.clone(), rows)));
    }

    // Without a limit, stream lazily via Executor so cancellation, memory
    // budget, and O(batch) first fetch hold (E4).
    let decoder = DirectRowDecoder {
        plan: Arc::clone(plan),
        config: config.snapshot(),
        binds: binds.to_vec(),
        instr: instr.cloned(),
        row_vals: Vec::with_capacity(plan.table.columns.len()),
    };
    let exec = trixdb_executor::IndexRangeExec::new(
        make_frozen(),
        walk,
        decoder,
        plan.output_schema.clone(),
        cancel.clone(),
    );
    Ok(Some(DirectOutput::Stream(
        Box::new(exec),
        plan.output_schema.clone(),
    )))
}

fn point_read<'a>(view: ReadView<'a>) -> trixdb_executor::PointRead<'a> {
    match view {
        ReadView::Txn(txn) => trixdb_executor::PointRead::Txn(txn),
        ReadView::Snapshot(snapshot) => trixdb_executor::PointRead::Snapshot(snapshot),
    }
}

/// What a locking point read needs to hold its row.
#[derive(Clone, Copy)]
struct PointLock<'a> {
    spec: LogicalLockSpec,
    runtime: &'a trixdb_executor::ForUpdateRuntime,
    frozen: &'a FrozenReadView,
}

impl PointLock<'_> {
    /// The lock of the row, and of its gap where the isolation level holds
    /// those, for the canonical `key` of `direct`.
    fn target(
        &self,
        plan: &DirectPlan,
        direct: &PointSpec,
        key: &[Value],
    ) -> Result<LockTarget, DbError> {
        let ranges = if self.runtime.range_locks {
            let path = match &direct.target {
                PointTarget::PrimaryKey { .. } => AccessPath::Point(key.to_vec()),
                PointTarget::UniqueIndex { index_id, .. } => AccessPath::IndexRange {
                    index_id: *index_id,
                    prefix: key.to_vec(),
                    lower: None,
                    upper: None,
                },
            };
            trixdb_executor::lock_ranges_for_path(&plan.table, &path)?
        } else {
            Vec::new()
        };
        let (mode, wait) = lock_policy(&self.spec, self.runtime.wait_secs);
        Ok(LockTarget {
            table: Arc::clone(&plan.table),
            // Unpartitioned tables live in partition 0.
            partitions: vec![0],
            primary_key: plan.table.primary_key.clone(),
            mode,
            wait,
            ranges,
        })
    }
}

/// The columns of a point read, and its row if there is one.
type PointRow = (Arc<[ColumnMeta]>, Option<Row>);

#[allow(clippy::too_many_arguments)]
fn try_execute_direct_point(
    plan: &DirectPlan,
    direct: &PointSpec,
    window: RowWindow,
    locking: Option<PointLock<'_>>,
    view: ReadView<'_>,
    config: &dyn BindConfig,
    binds: &[Value],
    instr: Option<&PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<PointRow>, DbError> {
    let keys = match &direct.target {
        PointTarget::PrimaryKey { keys } | PointTarget::UniqueIndex { keys, .. } => keys,
    };
    let mut single = None;
    let mut multiple = Vec::with_capacity(if keys.len() == 1 { 0 } else { keys.len() });
    for (data_type, domain, operand) in keys {
        let raw = eval_operand(operand, None, binds, config)?;
        if raw.is_null() {
            return Ok(Some((plan.output_schema.clone(), None)));
        }
        let Some(canon) = trixdb_core::probe_domain_key(data_type, domain, &raw) else {
            return Ok(None);
        };
        if keys.len() == 1 {
            single = Some(canon);
        } else {
            multiple.push(canon);
        }
    }
    let key_values = single.as_slice();
    let key_values = if single.is_some() {
        key_values
    } else {
        multiple.as_slice()
    };
    if let Some(instr) = instr {
        instr.stats.count(&instr.stats.program_executions, 1);
    }
    // The key or its gap is held before the row is read, whether or not the
    // rest of the predicate accepts the row.
    let locking = match locking {
        Some(locking) => {
            let target = locking.target(plan, direct, key_values)?;
            trixdb_executor::lock_scan_ranges(locking.frozen, locking.runtime, &target)?;
            Some((locking, target))
        }
        None => None,
    };
    let read = point_read(view);
    let row_key = match &direct.target {
        PointTarget::PrimaryKey { .. } => {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.point_scans, 1);
            }
            Some(trixdb_rowstore::encode::encode_canonical_pk_key(
                &plan.table,
                key_values,
            )?)
        }
        PointTarget::UniqueIndex { index_id, .. } => {
            let index = plan
                .table
                .usable_indexes()
                .find(|index| index.id == *index_id)
                .ok_or_else(|| DbError::Internal(format!("direct plan has no index {index_id}")))?;
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.index_scans, 1);
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
            trixdb_executor::unique_index_row_key(read, &plan.table, index, key_values, cancel)?
                .map(trixdb_rowstore::encode::EncodedPkKey::Other)
        }
    };
    let mut row = None;
    if let Some(row_key) = row_key {
        let mut row_values = Vec::new();
        let mut matched = false;
        // Unpartitioned tables live in partition 0.
        trixdb_executor::read_row_bytes_with(read, 0, row_key.as_bytes(), cancel, &mut |bytes| {
            matched = eval_residual_and_decode(
                bytes,
                plan,
                &direct.residual_indices,
                binds,
                config,
                instr,
                &mut row_values,
            )?;
            Ok(())
        })?;
        if matched && let Some((locking, target)) = &locking {
            matched = trixdb_executor::lock_point_row(
                locking.frozen,
                locking.runtime,
                target,
                row_key.as_bytes(),
            )?;
        }
        // The one row there can be is the first an offset leaves out.
        if matched && window.offset == 0 {
            row = Some(project_owned_point(plan, row_values)?);
        }
    }
    Ok(Some((plan.output_schema.clone(), row)))
}
