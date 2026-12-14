//! Binder plus deterministic logical/physical planning for SELECT queries.
//!
//! The optimizer is deliberately small and deterministic: access-path selection
//! and partition pruning happen at the table scan, expressions are folded where
//! literals are bound, and LIMIT is applied as the outermost Volcano operator.

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, ConnectByKind, Distinct, Expr, GroupByExpr, JoinConstraint, JoinOperator,
    LimitClause, ObjectName, OrderByKind, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, TableFactor, Value as AstValue, visit_expressions,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::{ViewDef, scan_partitions_visible};
use crate::config::{Dialect, SessionConfig};
use crate::executor::{
    DistinctExec, Executor, FilterExec, HashAggregateExec, HashJoinExec, JoinExec, JoinType,
    LimitExec, ProjectExec, RownumExec, RownumFilterExec, SortExec, SortKey, VecExec, collect,
};
use crate::expr::{
    AggregateSpec, Binder, BoundExpr, Scope, ScopeColumn, child_exprs, collect_aggregates,
    contains_aggregate,
};
use crate::ident::{fold_unquoted, normalize_ident};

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
    pub cancel: crate::cancel::Cancel,
    /// Correlation context for planning a scalar subquery body: the outer
    /// scope references cascade into, plus the row values to substitute as
    /// literals (None = probe planning, which substitutes NULL purely for
    /// shape validation). `None` for ordinary statement planning.
    pub subquery_outer: Option<(Scope, Option<std::sync::Arc<Vec<Value>>>)>,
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

struct PlannedRelation {
    exec: Box<dyn Executor>,
    scope: Scope,
    filter: Option<BoundExpr>,
    /// Selection conjuncts (AST clones) this relation's scans provably
    /// enforce exactly through their access paths (J4): every row the
    /// relation yields satisfies them, so the post-join filter may drop
    /// them. Only single-conjunct exact enforcements are tracked —
    /// multi-conjunct interactions stay conservatively filtered.
    enforced_conjuncts: Vec<Expr>,
    /// Scan column positions whose values arrive in physical key order,
    /// with the scan direction — present only for a single-partition
    /// row-order scan of a table whose primary-key columns are all
    /// non-nullable. Joins, aggregation, DISTINCT and any reordering
    /// operator drop the claim.
    scan_ordering: Option<(Vec<usize>, bool)>,
}

struct PlannedSelect {
    exec: Box<dyn Executor>,
    /// User-visible projection schema, without internal ORDER BY carry columns.
    output_schema: Vec<ColumnMeta>,
    /// Projection expressions over input rows in the non-aggregate path —
    /// used to resolve ORDER BY output-column references back to scan column
    /// positions for sort elimination. Empty when aggregates or deferred
    /// sequence projections reshape rows.
    projection: Vec<BoundExpr>,
    /// Scan column positions arriving in physical key order, propagated
    /// only while every operator in the pipeline preserves row order. See
    /// PlannedRelation::scan_ordering.
    scan_ordering: Option<(Vec<usize>, bool)>,
    /// Pre-projection input row scope. In carried rows these values are
    /// positioned after all user-visible projection values.
    input_scope: Scope,
    distinct: bool,
    /// Sequence-carrying projection expressions over input-layout rows, when
    /// the outermost projection uses pseudocolumns. `exec` then yields input
    /// rows and no physical projection has been applied.
    deferred_projection: Option<Vec<BoundExpr>>,
}

/// A sequence-carrying final projection evaluated after the synchronous
/// pipeline drains (Q2.2). Rows flow through scan/filter/sort/limit in input
/// layout; allocation happens per materialized row at the async statement
/// boundary, then references materialize to literals and the projection
/// evaluates. ORDER BY keys are rebound against the input scope at plan time,
/// so no operator below ever observes a sequence reference.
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
    /// caller must perform allocation + projection per row; `exec` is fully
    /// drained in memory either way, so the two-phase shape costs nothing.
    pub deferred: Option<DeferredProjection>,
}


/// Derived-table column names fold exactly like identifiers: an output name
/// the inner projection spelled lowercase is referenceable by its uppercase
/// unquoted form, matching Oracle. Names containing characters no identifier
/// can spell (expression-derived fallbacks) are unreachable by reference —
/// the same Oracle outcome — and pass through unchanged.
fn normalize_derived_column_name(name: &str, dialect: Dialect) -> String {
    if matches!(dialect, Dialect::Oracle) {
        name.to_uppercase()
    } else {
        name.to_string()
    }
}

/// Bind through a trial clone but merge binder-state mutations back on
/// success: outer-scope correlation hits and scalar-subquery captures are
/// semantic observations that must survive the speculative-binding pattern
/// scan planning uses. On error nothing merges — the statement fails or the
/// fallback path rebinds cleanly.
fn bind_preserving(
    binder: &mut Binder<'_>,
    expr: &Expr,
    scope: &Scope,
) -> Result<BoundExpr, DbError> {
    let mut trial = binder.clone();
    let bound = trial.bind(expr, scope)?;
    binder.used_outer |= trial.used_outer;
    binder.scalar_subqueries.append(&mut trial.scalar_subqueries);
    Ok(bound)
}

fn used_outer_store(cell: &std::sync::atomic::AtomicBool, value: bool) {
    cell.store(value, std::sync::atomic::Ordering::Relaxed);
}

pub fn plan_query<'t>(query: &Query, ctx: &ReadContext<'_, 't>) -> Result<PlannedQuery, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect);
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) fn plan_query_with_column_usage<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {
    if query.with.is_some() {
        return Err(DbError::Unsupported(
            "WITH queries are not supported".into(),
        ));
    }
    if !query.locks.is_empty() || query.for_clause.is_some() || !query.pipe_operators.is_empty() {
        return Err(DbError::Unsupported(
            "locking, FOR XML/JSON, and pipe operators are not supported".into(),
        ));
    }
    let is_set_operation = matches!(query.body.as_ref(), SetExpr::SetOperation { .. });
    if !is_set_operation && !matches!(query.body.as_ref(), SetExpr::Select(_)) {
        return Err(DbError::Unsupported(
            "only SELECT and set-operation query bodies are supported".into(),
        ));
    }
    let mut binder = Binder::new(ctx.binds, ctx.config, ctx.layout);
    if let Some((outer_scope, outer_values)) = &ctx.subquery_outer {
        binder.outer_scope = Some(outer_scope.clone());
        binder.outer_values = outer_values.clone();
    }
    let carry_input_for_order =
        query
            .order_by
            .as_ref()
            .is_some_and(|order_by| match &order_by.kind {
                OrderByKind::Expressions(expressions) => !expressions.is_empty(),
                OrderByKind::All(_) => false,
            });
    // Reverse-scan hint (P3.1.3): every ORDER BY key explicitly DESC. The
    // scan reversal itself is validated structurally at scan-planning time
    // and the elimination check re-validates positions and directions after
    // binding — the hint alone never changes results.
    // ROWNUM numbering observes scan production order, so reversal is
    // forbidden when the query references ROWNUM at all. Scope presence
    // alone is NOT a blocker: the numbering operator passes rows through
    // without reordering them, and unreferenced numbers are invisible.
    let references_rownum = column_usage.unqualified.contains("ROWNUM")
        || column_usage
            .qualified
            .iter()
            .any(|(_, column)| column == "ROWNUM");
    let desc_order_hint = !references_rownum
        && query
            .order_by
            .as_ref()
            .is_some_and(|order_by| match &order_by.kind {
                OrderByKind::Expressions(expressions) => {
                    !expressions.is_empty()
                        && expressions
                            .iter()
                            .all(|order| order.options.asc == Some(false))
                }
                OrderByKind::All(_) => false,
            });
    let planned = match query.body.as_ref() {
        SetExpr::Select(select) => plan_select(
            select,
            ctx,
            &mut binder,
            carry_input_for_order,
            column_usage,
            true,
            desc_order_hint,
        )?,
        SetExpr::SetOperation { .. } => {
            plan_set_operation_body(&query.body, ctx, &mut binder, column_usage)?
        }
        other => unreachable!("validated query body shape: {:?}", std::mem::discriminant(other)),
    };
    let output_width = planned.output_schema.len();
    let mut exec = planned.exec;
    let deferred_exprs = planned.deferred_projection.as_ref();
    // Set-operation output rows have no pre-projection input layout: ORDER BY
    // binds strictly against output columns (the Oracle rule for compound
    // queries), and the input-carry strip projection must not fire.
    let carry_input_for_order = carry_input_for_order && !is_set_operation;

    if let Some(order_by) = &query.order_by {
        let OrderByKind::Expressions(expressions) = &order_by.kind else {
            return Err(DbError::Unsupported("ORDER BY ALL is not supported".into()));
        };
        if !expressions.is_empty() {
            let output_scope = scope_from_meta(&planned.output_schema);
            let mut keys = Vec::with_capacity(expressions.len());
            for order in expressions {
                let bound = bind_order_expr(
                    order_expr_as_usize(&order.expr, output_width),
                    &order.expr,
                    &mut binder,
                    &output_scope,
                    (carry_input_for_order && !planned.distinct).then_some(&planned.input_scope),
                    (carry_input_for_order && planned.distinct)
                        .then_some((&planned.input_scope, planned.projection.as_slice())),
                )?;
                let expr = if let Some(projection) = deferred_exprs {
                    // Deferred rows are pre-projection input rows. Rebase
                    // output-column references onto the projection expressions
                    // (rejecting any that would sort on a sequence value) and
                    // input-carry positions onto their natural layout.
                    rebase_order_key(bound, projection, output_width)?
                } else {
                    bound
                };
                let desc = order.options.asc == Some(false);
                keys.push(SortKey {
                    expr,
                    desc,
                    nulls_first: order
                        .options
                        .nulls_first
                        .unwrap_or_else(|| ctx.config.dialect.default_nulls_first(desc)),
                });
            }
            // Sort elimination (P3.3): when the scan delivers rows in
            // ascending physical key order and every ORDER BY key resolves
            // — through the projection or the input carry — to the next
            // primary-key column in scan order, all ascending, the blocking
            // sort is observably redundant. Elimination never changes
            // results: the scan order IS the SQL ascending order for the
            // order-preserving key encoding, primary-key columns are
            // non-nullable under the claim so NULL placement is irrelevant,
            // and unmatched keys or directions keep the sort.
            let eliminate = planned
                .scan_ordering
                .as_ref()
                .is_some_and(|(ordering, scan_desc)| {
                    keys.len() <= ordering.len()
                        && keys.iter().enumerate().all(|(position, key)| {
                            key.desc == *scan_desc
                                && resolve_scan_position(
                                    &key.expr,
                                    &planned.projection,
                                    output_width,
                                ) == Some(ordering[position])
                        })
                });
            if !eliminate {
                exec = Box::new(SortExec::new(exec, keys).with_limits(
                    crate::executor::OperatorLimits::new(
                        ctx.cancel.clone(),
                        ctx.config.operator_budget_bytes,
                    ),
                ));
            }
        }
    }

    if carry_input_for_order && deferred_exprs.is_none() {
        // Remove internal input-row carry values after sorting. Output aliases
        // and ordinals see only the public projection; the carried tail exists
        // solely while ORDER BY keys are evaluated.
        let strip_exprs = planned
            .output_schema
            .iter()
            .enumerate()
            .map(|(index, column)| BoundExpr::Column {
                index,
                data_type: column.data_type.clone(),
            })
            .collect();
        exec = Box::new(ProjectExec::new(
            exec,
            strip_exprs,
            planned.output_schema.clone(),
        ));
    }

    let (limit, offset) = limit_offset(query, &mut binder)?;
    if limit.is_some() || offset > 0 {
        exec = Box::new(LimitExec::new(exec, limit.unwrap_or(u64::MAX), offset));
    }
    let deferred = match planned.deferred_projection {
        Some(exprs) => Some(DeferredProjection {
            exprs: resolve_sequence_identities(exprs, ctx.catalog)?,
            schema: planned.output_schema,
        }),
        None => None,
    };
    if let Some(used_out) = &ctx.outer_used_out {
        used_outer_store(used_out, binder.used_outer);
    }
    Ok(PlannedQuery { exec, deferred })
}

/// Rebase an ORDER BY key bound against the output scope onto the deferred
/// pre-projection row layout. Output positions map to their projection
/// expression — rejecting any that would sort by a sequence value, which is a
/// context Oracle itself does not define — and input-carry positions shift
/// back to their natural input layout.
fn rebase_order_key(
    expr: BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Result<BoundExpr, DbError> {
    match expr {
        BoundExpr::Column { index, .. } if index < output_width => {
            let target = projection
                .get(index)
                .ok_or_else(|| DbError::Internal("ORDER BY output index out of range".into()))?;
            if crate::expr::contains_sequence_ref(target) {
                return Err(DbError::Unsupported(
                    "ORDER BY over a sequence-valued projection column is not supported".into(),
                ));
            }
            Ok(target.clone())
        }
        // Input-carry positions live after the projection in carried rows but
        // at natural positions in the deferred layout.
        BoundExpr::Column { index, data_type } if index >= output_width => Ok(BoundExpr::Column {
            index: index - output_width,
            data_type,
        }),
        other => map_bound_children_pub(other, |child| {
            rebase_order_key(child, projection, output_width)
        }),
    }
}

/// Rewrite children of a bound expression with a recursive transform,
/// preserving node structure. Shared by ORDER BY rebasing; sequence
/// references have no children and pass through unchanged.
pub fn map_bound_children_pub(
    expr: BoundExpr,
    transform: impl Fn(BoundExpr) -> Result<BoundExpr, DbError> + Copy,
) -> Result<BoundExpr, DbError> {
    let t = transform;
    Ok(match expr {
        BoundExpr::Literal(_)
        | BoundExpr::Column { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::ScalarSubquery { .. }
        | BoundExpr::AggregateRef(_) => expr,
        BoundExpr::Unary { op, expr } => BoundExpr::Unary {
            op,
            expr: Box::new(t(*expr)?),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(t(*left)?),
            op,
            right: Box::new(t(*right)?),
        },
        BoundExpr::IsNull { expr, negated } => BoundExpr::IsNull {
            expr: Box::new(t(*expr)?),
            negated,
        },
        BoundExpr::IsBool {
            expr,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: Box::new(t(*expr)?),
            value,
            negated,
        },
        BoundExpr::Between {
            expr,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: Box::new(t(*expr)?),
            negated,
            low: Box::new(t(*low)?),
            high: Box::new(t(*high)?),
        },
        BoundExpr::InList {
            expr,
            list,
            negated,
        } => BoundExpr::InList {
            expr: Box::new(t(*expr)?),
            list: list.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
            negated,
        },
        BoundExpr::Like {
            expr,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: Box::new(t(*expr)?),
            negated,
            pattern: Box::new(t(*pattern)?),
            case_insensitive,
            escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func,
            args: args.into_iter().map(t).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast { expr, data_type } => BoundExpr::Cast {
            expr: Box::new(t(*expr)?),
            data_type,
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.map(|o| t(*o).map(Box::new)).transpose()?,
            conditions: conditions
                .into_iter()
                .map(|(condition, result)| Ok((t(condition)?, t(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.map(|e| t(*e).map(Box::new)).transpose()?,
        },
        BoundExpr::Aggregate(spec) => BoundExpr::Aggregate(spec),
    })
}

/// Fill sequence catalog identities in a projection tree. Identity is
/// captured once at plan time; allocation revalidates the same id against the
/// live catalog so a dropped/recreated sequence can never hand out values
/// through a stale reference.
fn resolve_sequence_identities(
    exprs: Vec<BoundExpr>,
    catalog: &crate::catalog::CatalogState,
) -> Result<Vec<BoundExpr>, DbError> {
    fn resolve(
        expr: BoundExpr,
        catalog: &crate::catalog::CatalogState,
    ) -> Result<BoundExpr, DbError> {
        match expr {
            BoundExpr::SequenceRef {
                sequence_id: None,
                schema,
                name,
                op,
            } => {
                let sequence = catalog
                    .sequence(&schema, &name)
                    .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
                Ok(BoundExpr::SequenceRef {
                    sequence_id: Some(sequence.id),
                    schema,
                    name,
                    op,
                })
            }
            other => map_bound_children_pub(other, |child| resolve(child, catalog)),
        }
    }
    exprs
        .into_iter()
        .map(|expr| resolve(expr, catalog))
        .collect()
}

fn order_expr_as_usize(expr: &Expr, width: usize) -> Option<usize> {
    let Expr::Value(value) = expr else {
        return None;
    };
    let AstValue::Number(text, _) = &value.value else {
        return None;
    };
    let index = text.parse::<usize>().ok()?;
    (index > 0 && index <= width).then_some(index - 1)
}

fn bind_order_expr(
    ordinal: Option<usize>,
    expr: &Expr,
    binder: &mut Binder<'_>,
    output_scope: &Scope,
    input_scope: Option<&Scope>,
    distinct_match: Option<(&Scope, &[BoundExpr])>,
) -> Result<BoundExpr, DbError> {
    if let Some(index) = ordinal {
        let column = output_scope
            .columns
            .get(index)
            .ok_or_else(|| DbError::ColumnNotFound(format!("ORDER BY position {}", index + 1)))?;
        return Ok(BoundExpr::Column {
            index,
            data_type: column.data_type.clone(),
        });
    }
    // Use a trial binder for output-name resolution so placeholders in a
    // failed resolution attempt are not consumed before input-scope fallback.
    let mut output_binder = binder.clone();
    match output_binder.bind(expr, output_scope) {
        Ok(bound) => {
            *binder = output_binder;
            Ok(bound)
        }
        Err(error @ DbError::ColumnNotFound(_)) => {
            if let Some((distinct_input_scope, projection)) = distinct_match {
                // SELECT DISTINCT collapses rows onto the projection output, so
                // carried input positions cannot feed the sort. Oracle's rule
                // for this shape: every ORDER BY expression must appear in the
                // select list (ORA-01791 otherwise). Bind the term against the
                // input scope and match it structurally against the projection;
                // a match at position i is exactly output column i, which the
                // post-distinct sort rows carry.
                let mut trial = binder.clone();
                if let Ok(bound_input) = trial.bind(expr, distinct_input_scope)
                    && let Some(index) = projection.iter().position(|p| *p == bound_input)
                    && index < output_scope.columns.len()
                {
                    *binder = trial;
                    return Ok(BoundExpr::Column {
                        index,
                        data_type: output_scope.columns[index].data_type.clone(),
                    });
                }
                return Err(DbError::ColumnNotFound(format!(
                    "ORDER BY expression is not a SELECTed expression under DISTINCT: {expr}"
                )));
            }
            let Some(input_scope) = input_scope else {
                return Err(error);
            };
            // Output aliases take precedence. If a term is not an output
            // column at all, SQL also permits ordering by a source-column
            // expression; internally those source values are carried after
            // the projection until sorting completes.
            let combined = output_scope.merge(input_scope);
            binder.bind(expr, &combined)
        }
        Err(error) => Err(error),
    }
}

fn limit_offset(query: &Query, binder: &mut Binder<'_>) -> Result<(Option<u64>, u64), DbError> {
    let mut limit = None;
    let mut offset = 0;
    if let Some(limit_clause) = &query.limit_clause {
        match limit_clause {
            LimitClause::LimitOffset {
                limit: limit_expr,
                offset: offset_expr,
                limit_by,
            } => {
                if !limit_by.is_empty() {
                    return Err(DbError::Unsupported("LIMIT BY is not supported".into()));
                }
                if let Some(expr) = limit_expr {
                    limit = Some(eval_u64_constant(expr, binder, "LIMIT")?);
                }
                if let Some(offset_expr) = offset_expr {
                    offset = eval_u64_constant(&offset_expr.value, binder, "OFFSET")?;
                }
            }
            LimitClause::OffsetCommaLimit {
                offset: offset_expr,
                limit: limit_expr,
            } => {
                offset = eval_u64_constant(offset_expr, binder, "LIMIT offset")?;
                limit = Some(eval_u64_constant(limit_expr, binder, "LIMIT")?);
            }
        }
    }
    if let Some(fetch) = &query.fetch {
        if fetch.with_ties || fetch.percent {
            return Err(DbError::Unsupported(
                "FETCH WITH TIES/PERCENT is not supported".into(),
            ));
        }
        limit = Some(match &fetch.quantity {
            Some(expr) => eval_u64_constant(expr, binder, "FETCH FIRST")?,
            None => 1,
        });
    }
    Ok((limit, offset))
}

fn eval_u64_constant(expr: &Expr, binder: &mut Binder<'_>, context: &str) -> Result<u64, DbError> {
    let bound = binder.bind(expr, &Scope::default())?;
    let value = bound.eval(&Row::new(Vec::new()), None)?;
    let negative = DbError::TypeMismatch(format!("{context} must be a non-negative integer"));
    match value {
        Value::Int64(v) if v >= 0 => Ok(v as u64),
        Value::Decimal(v) if v >= rust_decimal::Decimal::ZERO && v.fract().is_zero() => {
            v.to_string().parse::<u64>().map_err(|_| negative)
        }
        _ => Err(negative),
    }
}

/// Unified column type for one set-operation branch pairing: numeric-family
/// widening (Int64 < Decimal < Float64) and varchar-length relaxation are
/// compatible; everything else is an honest mismatch. Returns the unified
/// type plus whether each side needs row coercion.
fn unify_branch_type(
    left: &trixdb_core::DataType,
    right: &trixdb_core::DataType,
) -> Result<(trixdb_core::DataType, bool, bool), DbError> {
    use trixdb_core::DataType as T;
    if left == right {
        return Ok((left.clone(), false, false));
    }
    let numeric = |t: &T| matches!(t, T::Decimal { .. } | T::Int64 | T::Float64);
    if numeric(left) && numeric(right) {
        let rank = |t: &T| match t {
            T::Float64 => 3,
            T::Decimal { .. } => 2,
            _ => 1,
        };
        let widest = if rank(left) >= rank(right) { left } else { right };
        // Numeric unification canonicalizes decimal parameters away: the
        // union of NUMBER(5,2) and NUMBER(10,0) is unconstrained NUMBER.
        let unified = match widest {
            T::Decimal { .. } => T::Decimal { precision: None, scale: None },
            other => other.clone(),
        };
        let left_coerce = left != &unified;
        let right_coerce = right != &unified;
        return Ok((unified, left_coerce, right_coerce));
    }
    if matches!(left, T::Varchar { .. }) && matches!(right, T::Varchar { .. }) {
        return Ok((T::Varchar { max_len: None }, false, false));
    }
    Err(DbError::TypeMismatch(format!(
        "set operation branches have incompatible column types {left:?} and {right:?} (ORA-01790-style error)"
    )))
}

/// Plan one branch of a set operation into a row executor and its output
/// schema. Sequence pseudocolumn projections are rejected honestly rather
/// than silently misaligned.
fn plan_set_branch<'t>(
    body: &SetExpr,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<(Box<dyn crate::executor::Executor>, Vec<ColumnMeta>), DbError> {
    match body {
        SetExpr::Select(select) => {
            let planned = plan_select(select, ctx, binder, false, column_usage, true, false)?;
            if planned.deferred_projection.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            Ok((planned.exec, planned.output_schema))
        }
        SetExpr::Query(query) => {
            let usage = analyze_query_column_usage(query, ctx.config.dialect);
            let _ = column_usage;
            let planned = plan_query_with_column_usage(query, ctx, &usage)?;
            if planned.deferred.is_some() {
                return Err(DbError::Unsupported(
                    "sequence pseudocolumns in set-operation branches are not supported".into(),
                ));
            }
            let schema = planned.exec.schema().to_vec();
            Ok((planned.exec, schema))
        }
        SetExpr::SetOperation { .. } => {
            let planned = plan_set_operation_body(body, ctx, binder, column_usage)?;
            Ok((planned.exec, planned.output_schema))
        }
        other => Err(DbError::Unsupported(format!(
            "set-operation branch shape {other:?} is not supported"
        ))),
    }
}

/// Plan a UNION/INTERSECT/EXCEPT/MINUS query body. Oracle semantics:
/// column names and types come from the FIRST branch; every branch must
/// project the same number of columns (ORA-01789 otherwise); the operator
/// is distinct-valued except UNION ALL; INTERSECT/EXCEPT/MINUS collapse
/// duplicates on both sides with NULL-equal key semantics shared with
/// DISTINCT. Type resolution is numeric widening plus varchar-length
/// relaxation — anything else is the honest ORA-01790 analogue.
fn plan_set_operation_body<'t>(
    body: &SetExpr,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedSelect, DbError> {
    let SetExpr::SetOperation {
        left,
        op,
        set_quantifier,
        right,
    } = body
    else {
        return Err(DbError::Internal(
            "plan_set_operation_body called with a non-set-operation body".into(),
        ));
    };
    use sqlparser::ast::{SetOperator, SetQuantifier};
    match set_quantifier {
        SetQuantifier::None | SetQuantifier::All | SetQuantifier::Distinct => {}
        other => {
            return Err(DbError::Unsupported(format!(
                "set-operation quantifier {other:?} is not supported"
            )));
        }
    }
    if matches!(set_quantifier, SetQuantifier::All) && !matches!(op, SetOperator::Union) {
        return Err(DbError::Unsupported(
            "ALL quantifier is only valid for UNION in Oracle".into(),
        ));
    }

    let (left_exec, left_schema) = plan_set_branch(left, ctx, binder, column_usage)?;
    let (right_exec, right_schema) = plan_set_branch(right, ctx, binder, column_usage)?;
    if left_schema.len() != right_schema.len() {
        return Err(DbError::TypeMismatch(format!(
            "set-operation branches project {} and {} columns (ORA-01789: query block has incorrect number of result columns)",
            left_schema.len(),
            right_schema.len()
        )));
    }

    let mut unified_types = Vec::with_capacity(left_schema.len());
    let mut left_targets: Vec<Option<trixdb_core::DataType>> = Vec::new();
    let mut right_targets: Vec<Option<trixdb_core::DataType>> = Vec::new();
    for (l, r) in left_schema.iter().zip(&right_schema) {
        let (unified, lc, rc) = unify_branch_type(&l.data_type, &r.data_type)?;
        left_targets.push(lc.then_some(unified.clone()));
        right_targets.push(rc.then_some(unified.clone()));
        unified_types.push(unified);
    }
    let output_schema: Vec<ColumnMeta> = left_schema
        .iter()
        .zip(&unified_types)
        .map(|(l, t)| {
            let mut col = l.clone();
            col.data_type = t.clone();
            col
        })
        .collect();

    let limits = || {
        crate::executor::OperatorLimits::new(ctx.cancel.clone(), ctx.config.operator_budget_bytes)
    };
    let wrap = |exec: Box<dyn crate::executor::Executor>,
                targets: Vec<Option<trixdb_core::DataType>>,
                schema: &Vec<ColumnMeta>|
     -> Box<dyn crate::executor::Executor> {
        if targets.iter().any(|t| t.is_some()) {
            let coerced: Vec<trixdb_core::DataType> = targets
                .iter()
                .zip(schema.iter())
                .map(|(t, c)| t.clone().unwrap_or_else(|| c.data_type.clone()))
                .collect();
            Box::new(crate::executor::CoerceExec::new(exec, coerced, schema.clone()))
        } else {
            exec
        }
    };
    let left_exec = wrap(left_exec, left_targets, &output_schema);
    let right_exec = wrap(right_exec, right_targets, &output_schema);

    use crate::executor::{ConcatExec, DistinctExec, SetOpExec, SetOpKind};
    let output_for_concat = output_schema.clone();
    let distinct_default = !matches!(set_quantifier, SetQuantifier::All);
    let exec: Box<dyn crate::executor::Executor> = match op {
        SetOperator::Union => {
            let concat: Box<dyn crate::executor::Executor> = Box::new(
                ConcatExec::new(left_exec, right_exec, output_for_concat).with_limits(limits()),
            );
            if distinct_default {
                Box::new(DistinctExec::new(concat).with_limits(limits()))
            } else {
                concat
            }
        }
        SetOperator::Intersect => Box::new(
            SetOpExec::new(SetOpKind::Intersect, left_exec, right_exec, output_schema.clone())
                .with_limits(limits()),
        ),
        SetOperator::Except | SetOperator::Minus => Box::new(
            SetOpExec::new(SetOpKind::Except, left_exec, right_exec, output_schema.clone())
                .with_limits(limits()),
        ),
    };

    Ok(PlannedSelect {
        exec,
        output_schema: output_schema.clone(),
        projection: Vec::new(),
        scan_ordering: None,
        input_scope: scope_from_meta(&output_schema),
        distinct: false,
        deferred_projection: None,
    })
}


/// Whether an AST expression contains a subquery anywhere — an EXISTS
/// predicate or a scalar subquery. WHERE selections carrying one route
/// through the filter-level capture pipeline instead of scan ownership.
fn expr_has_subquery_syntax(expr: &Expr) -> bool {
    use sqlparser::ast::Expr as E;
    match expr {
        E::Exists { .. } | E::Subquery(_) => true,
        E::Nested(inner) => expr_has_subquery_syntax(inner),
        E::UnaryOp { expr, .. } => expr_has_subquery_syntax(expr),
        E::BinaryOp { left, right, .. } => {
            expr_has_subquery_syntax(left) || expr_has_subquery_syntax(right)
        }
        E::IsNull(expr) | E::IsNotNull(expr) => expr_has_subquery_syntax(expr),
        E::Between { expr, low, high, .. } => {
            expr_has_subquery_syntax(expr)
                || expr_has_subquery_syntax(low)
                || expr_has_subquery_syntax(high)
        }
        E::InList { expr, list, .. } => {
            expr_has_subquery_syntax(expr) || list.iter().any(expr_has_subquery_syntax)
        }
        E::Function(func) => match &func.args {
            sqlparser::ast::FunctionArguments::List(list) => list
                .args
                .iter()
                .any(|arg| match arg {
                    sqlparser::ast::FunctionArg::Unnamed(
                        sqlparser::ast::FunctionArgExpr::Expr(e),
                    ) => expr_has_subquery_syntax(e),
                    sqlparser::ast::FunctionArg::Named {
                        arg: sqlparser::ast::FunctionArgExpr::Expr(e),
                        ..
                    } => expr_has_subquery_syntax(e),
                    _ => false,
                }),
            _ => false,
        },
        E::Case { operand, conditions, else_result, .. } => {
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

/// Probe-plan captured scalar/EXISTS subqueries once each for shape
/// validation and output typing, producing the runtime specs plus per-slot
/// types. Shared by the projection-pipeline and WHERE-predicate capture
/// processing; the rewrite and eval-wrap are position-specific and stay at
/// the call sites.
fn build_subquery_specs(
    captures: &[crate::expr::ScalarSubqueryCapture],
    ctx: &ReadContext<'_, '_>,
) -> Result<(Vec<crate::executor::ScalarSubquerySpec>, Vec<DataType>), DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let mut specs = Vec::with_capacity(captures.len());
    let mut slot_types = Vec::with_capacity(captures.len());
    for capture in captures {
        if capture.query.body.as_ref().to_string().is_empty() {
            return Err(DbError::Internal("empty scalar subquery".into()));
        }
        // Probe-plan with NULL correlation purely for shape validation and
        // output typing. Row data is never pulled here.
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
        };
        let probe_usage = analyze_query_column_usage(&capture.query, ctx.config.dialect);
        let probe = plan_query_with_column_usage(&capture.query, &probe_ctx, &probe_usage)?;
        let probe_schema = probe.exec.schema().to_vec();
        drop(probe);
        // EXISTS captures never read a column value — row presence is the
        // whole semantics — so the single-column rule applies only to
        // scalar-value captures. Oracle accepts multi-column EXISTS
        // projections without ORA-00913.
        if !capture.first_row_only && probe_schema.len() != 1 {
            return Err(DbError::TypeMismatch(format!(
                "scalar subquery must return exactly one column, found {} (ORA-00913)",
                probe_schema.len()
            )));
        }
        let data_type = probe_schema[0].data_type.clone();
        let correlated = used_outer.load(std::sync::atomic::Ordering::Relaxed);
        slot_types.push(data_type.clone());
        specs.push(crate::executor::ScalarSubquerySpec {
            query: (*capture.query).clone(),
            outer_scope: capture.outer_scope.clone(),
            data_type,
            correlated,
            first_row_only: capture.first_row_only,
        });
    }
    Ok((specs, slot_types))
}

/// Wrap a pipeline executor with per-row subquery evaluation: rows gain
/// one appended value per spec, evaluated against the row itself.
fn wrap_subquery_eval(
    exec: Box<dyn Executor>,
    input_meta: Vec<ColumnMeta>,
    specs: Vec<crate::executor::ScalarSubquerySpec>,
    ctx: &ReadContext<'_, '_>,
) -> Result<Box<dyn Executor>, DbError> {
    let storage = ctx.storage.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let catalog_pin = ctx.catalog_pin.clone().ok_or_else(|| {
        DbError::Unsupported("subqueries are not supported in this execution context".into())
    })?;
    let runtime = std::sync::Arc::new(crate::executor::ScalarSubqueryRuntime {
        storage,
        catalog: catalog_pin,
        frozen: std::sync::Arc::clone(ctx.frozen),
        config: ctx.config.clone(),
        binds: ctx.binds.to_vec(),
        layout: ctx.layout.clone(),
        cancel: ctx.cancel.clone(),
    });
    let mut appended_schema = input_meta;
    for (slot, spec) in specs.iter().enumerate() {
        appended_schema.push(ColumnMeta::new(
            format!("__subquery_{slot}"),
            spec.data_type.clone(),
            true,
        ));
    }
    let limits = crate::executor::OperatorLimits::new(
        ctx.cancel.clone(),
        ctx.config.operator_budget_bytes,
    );
    Ok(Box::new(
        crate::executor::SubqueryEvalExec::new(exec, specs, appended_schema, runtime)
            .with_limits(limits),
    ))
}

fn plan_select<'t>(
    select: &Select,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    carry_input_for_order: bool,
    column_usage: &QueryColumnUsage,
    allow_sequences: bool,
    desc_order_hint: bool,
) -> Result<PlannedSelect, DbError> {
    if select.into.is_some()
        || select.prewhere.is_some()
        || !select.lateral_views.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.qualify.is_some()
        || select.top.is_some()
    {
        return Err(DbError::Unsupported(
            "unsupported SELECT clause in embedded Oracle v1".into(),
        ));
    }

    // WHERE subqueries (EXISTS or scalar) evaluate through the filter-level
    // capture pipeline below: the scan must not own or speculatively bind
    // the selection, so the query takes the ordinary residual-filter path
    // exactly as if it were not a simple table scan. Extraction still pushes
    // the non-subquery conjuncts — subquery-bearing conjuncts never match
    // the simple extraction shapes and stay residual naturally.
    let selection_has_subquery = select
        .selection
        .as_ref()
        .is_some_and(expr_has_subquery_syntax);
    // Hierarchical queries never take the scan-ownership path: WHERE filters
    // the hierarchy output in Oracle semantics, it never trims traversal, so
    // the selection must stay a residual filter above the CONNECT BY operator.
    let simple_table = select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(select.from[0].relation, TableFactor::Table { .. })
        && !selection_has_subquery
        && select.connect_by.is_empty();
    // ROWNUM is Oracle-only syntax (D3.2): numbering exists only for Oracle
    // simple-table scans and multi-table Oracle queries. Scan ownership of the
    // selection is the coupled Oracle behavior; MySQL always uses ordinary
    // pushdown, which applies WHERE exactly once through extraction plus the
    // residual filter.
    let oracle = matches!(ctx.config.dialect, crate::config::Dialect::Oracle);
    let simple_needs_rownum = simple_table && oracle;
    let simple_owns_selection = simple_table && oracle;

    let relation = if select.from.is_empty() {
        let exec: Box<dyn Executor> =
            Box::new(VecExec::new(Vec::new(), vec![Row::new(Vec::new())]));
        let mut scope = Scope::default();
        if oracle {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        PlannedRelation {
            exec,
            scope,
            filter: None,
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
        }
    } else {
        let mut planned: Option<PlannedRelation> = None;
        for table_with_joins in &select.from {
            let one = plan_table_with_joins(
                table_with_joins,
                ctx,
                binder,
                select.selection.as_ref(),
                ScanSelectionMode {
                    whole_selection_in_scope: simple_table,
                    owns_selection: simple_owns_selection,
                    needs_rownum: simple_needs_rownum,
                    desc_order_hint: desc_order_hint && simple_table,
                },
                column_usage,
            )?;
            planned = Some(match planned {
                None => one,
                Some(left) => cross_join(
                    left,
                    one,
                    crate::executor::OperatorLimits::new(
                        ctx.cancel.clone(),
                        ctx.config.operator_budget_bytes,
                    ),
                )?,
            });
        }
        let mut relation = planned.expect("from list checked non-empty");
        if !simple_table && oracle {
            relation = append_rownum(relation);
        }
        relation
    };

    let mut relation = relation;
    if !select.connect_by.is_empty() {
        relation = wrap_connect_by(relation, &select.connect_by, ctx, binder)?;
    }

    let predicate = if simple_table {
        relation.filter.take()
    } else if let Some(filter) = relation.filter.take() {
        Some(filter)
    } else {
        binder.allow_scalar_subqueries = true;
        let bound = select
            .selection
            .as_ref()
            .map(|expr| drop_enforced_conjuncts(expr, &relation.enforced_conjuncts))
            .map(|stripped| {
                stripped
                    .map(|expr| binder.bind(&expr, &relation.scope))
                    .transpose()
            })
            .transpose()?
            .flatten();
        binder.allow_scalar_subqueries = false;
        // WHERE captures evaluate below the filter: the pipeline gains the
        // appended per-row existence/value columns first, then the
        // rewritten predicate tests them like ordinary columns.
        if !binder.scalar_subqueries.is_empty() {
            if ctx.subquery_outer.is_some() {
                return Err(DbError::Unsupported(
                    "nested subqueries are not supported".into(),
                ));
            }
            let captures = std::mem::take(&mut binder.scalar_subqueries);
            let (specs, slot_types) = build_subquery_specs(&captures, ctx)?;
            // ROWNUM sits in the scope but only enters rows physically when
            // the numbering operator wraps the pipeline AFTER the ordinary
            // filter — evaluation columns append at scan width instead.
            // Mirroring that exact layout in the scope (hidden columns
            // inserted ahead of ROWNUM) keeps every downstream index —
            // ROWNUM references included — correct by construction.
            let scan_width = relation
                .scope
                .columns
                .iter()
                .position(|column| column.name == "ROWNUM")
                .unwrap_or(relation.scope.columns.len());
            let input_meta = relation.scope.columns[..scan_width]
                .iter()
                .map(|column| ColumnMeta::new(column.name.clone(), column.data_type.clone(), true))
                .collect();
            for (slot, data_type) in slot_types.iter().enumerate() {
                relation.scope.columns.insert(
                    scan_width + slot,
                    crate::expr::ScopeColumn::new(
                        format!("__where_subquery_{slot}"),
                        None,
                        data_type.clone(),
                        true,
                    ),
                );
            }
            relation.exec = wrap_subquery_eval(relation.exec, input_meta, specs, ctx)?;
            bound
                .map(|expr| crate::expr::rewrite_scalar_subqueries(expr, scan_width, &slot_types))
                .transpose()?
        } else {
            bound
        }
    };
    let (ordinary_predicate, rownum_predicate) = predicate
        .map(|predicate| split_rownum_predicate(predicate, &relation.scope))
        .unwrap_or((None, None));
    if let Some(predicate) = ordinary_predicate {
        relation.exec = Box::new(
            FilterExec::new(relation.exec, predicate).with_limits(
                crate::executor::OperatorLimits::new(
                    ctx.cancel.clone(),
                    ctx.config.operator_budget_bytes,
                ),
            ),
        );
    }
    if relation
        .scope
        .columns
        .iter()
        .any(|column| column.name == "ROWNUM")
    {
        relation.exec = if let Some(predicate) = rownum_predicate {
            Box::new(
                RownumFilterExec::new(relation.exec, predicate).with_limits(
                    crate::executor::OperatorLimits::new(
                        ctx.cancel.clone(),
                        ctx.config.operator_budget_bytes,
                    ),
                ),
            )
        } else {
            Box::new(RownumExec::new(relation.exec))
        };
    }

    let input_scope = relation.scope.clone();
    let input_width = input_scope.columns.len();
    let group_exprs = match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) => {
            if !modifiers.is_empty() {
                return Err(DbError::Unsupported(
                    "GROUP BY modifiers are not supported".into(),
                ));
            }
            exprs
                .iter()
                .map(|expr| binder.bind(expr, &input_scope))
                .collect::<Result<Vec<_>, _>>()?
        }
        GroupByExpr::All(_) => {
            return Err(DbError::Unsupported("GROUP BY ALL is not supported".into()));
        }
    };

    // Sequence pseudocolumn references may bind only in the outermost
    // projection of a top-level query (Q2.2). The flag is scoped exactly to
    // this expansion: predicates, grouping, ordering, joins and every nested
    // context keep rejecting them at bind time.
    binder.allow_sequence_refs = allow_sequences;
    binder.allow_scalar_subqueries = true;
    let raw_projection = expand_projection(&select.projection, &input_scope, binder);
    binder.allow_sequence_refs = false;
    binder.allow_scalar_subqueries = false;
    let raw_projection = raw_projection?;
    let mut output_exprs = Vec::with_capacity(raw_projection.len());
    let mut output_names = Vec::with_capacity(raw_projection.len());
    for (expr, name) in raw_projection {
        output_exprs.push(expr);
        output_names.push(name);
    }
    let projection_has_sequences = output_exprs.iter().any(crate::expr::contains_sequence_ref);

    // Scalar subqueries captured during projection binding (P-sql): each
    // capture probe-plans once for shape validation and output typing, the
    // placeholder expressions rewrite into appended-column references, and
    // the input pipeline gains the evaluation operator below the projection.
    if !binder.scalar_subqueries.is_empty() {
        if ctx.subquery_outer.is_some() {
            return Err(DbError::Unsupported(
                "nested scalar subqueries are not supported".into(),
            ));
        }
        let captures = std::mem::take(&mut binder.scalar_subqueries);
        if output_exprs.iter().any(contains_aggregate) {
            return Err(DbError::Unsupported(
                "scalar subqueries in aggregate projections are not supported".into(),
            ));
        }
        let (specs, slot_types) = build_subquery_specs(&captures, ctx)?;
        // Rewrite placeholders into appended-column references. Slots append
        // in capture order after the physical input width — which includes
        // any columns a WHERE-stage evaluation appended below.
        let input_width = input_scope.columns.len();
        output_exprs = output_exprs
            .iter()
            .map(|expr| crate::expr::rewrite_scalar_subqueries(expr.clone(), input_width, &slot_types))
            .collect::<Result<Vec<_>, _>>()?;
        relation.exec = wrap_subquery_eval(relation.exec, input_scope.column_meta(true), specs, ctx)?;
    }

    let mut raw_having = select
        .having
        .as_ref()
        .map(|expr| binder.bind(expr, &input_scope))
        .transpose()?;
    let has_aggregates = output_exprs.iter().any(contains_aggregate)
        || raw_having.as_ref().is_some_and(contains_aggregate)
        || !group_exprs.is_empty();

    if projection_has_sequences
        && (has_aggregates
            || !group_exprs.is_empty()
            || raw_having.is_some()
            || matches!(select.distinct, Some(Distinct::Distinct)))
    {
        return Err(DbError::Unsupported(
            "sequence references are not supported in grouped, aggregate or DISTINCT queries"
                .into(),
        ));
    }

    let output_schema: Vec<ColumnMeta>;
    if projection_has_sequences {
        // Deferred final projection (Q2.2): the pipeline continues to produce
        // pre-projection input rows. The projection expressions and output
        // schema travel in PlannedSelect::deferred_projection and are applied
        // row-by-row at the async statement boundary after sort/limit.
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| ColumnMeta::new(name.clone(), expr.data_type(), true))
            .collect();
        return Ok(PlannedSelect {
            exec: relation.exec,
            output_schema,
            input_scope,
            projection: Vec::new(),
            scan_ordering: None,
            distinct: false,
            deferred_projection: Some(output_exprs),
        });
    }
    // The projection snapshot for ORDER BY resolution is captured before
    // the expressions move into the executor.
    let projection_snapshot = output_exprs.clone();
    // Ordering propagation (P3.3): filters, ROWNUM numbering and plain
    // projections never reorder rows, so the scan claim survives them.
    // Aggregation reorders through the hash table and DISTINCT is treated
    // conservatively, so both drop it.
    let ordering_claim = if has_aggregates
        || matches!(
            select.distinct,
            Some(Distinct::Distinct) | Some(Distinct::On(_))
        ) {
        None
    } else {
        relation.scan_ordering.clone()
    };
    if has_aggregates {
        validate_grouped_references(&output_exprs, raw_having.as_ref(), &group_exprs)?;
        let mut specs: Vec<AggregateSpec> = Vec::new();
        output_exprs = output_exprs
            .iter()
            .map(|expr| collect_aggregates(expr, &mut specs))
            .collect();
        raw_having = raw_having
            .as_ref()
            .map(|expr| collect_aggregates(expr, &mut specs));
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| {
                ColumnMeta::new(name.clone(), aggregate_aware_type(expr, &specs), true)
            })
            .collect();
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        let aggregate = HashAggregateExec::new(
            relation.exec,
            input_width,
            group_exprs,
            specs,
            output_exprs,
            raw_having,
            physical_schema,
        );
        let limits = crate::executor::OperatorLimits::new(
            ctx.cancel.clone(),
            ctx.config.operator_budget_bytes,
        );
        relation.exec = Box::new(if carry_input_for_order {
            aggregate.with_input_carry().with_limits(limits)
        } else {
            aggregate.with_limits(limits)
        });
    } else {
        if raw_having.is_some() {
            return Err(DbError::TypeMismatch(
                "HAVING requires aggregation or GROUP BY".into(),
            ));
        }
        output_schema = output_exprs
            .iter()
            .zip(&output_names)
            .map(|(expr, name)| ColumnMeta::new(name.clone(), expr.data_type(), true))
            .collect();
        let physical_schema =
            schema_with_input_carry(&output_schema, &input_scope, carry_input_for_order);
        relation.exec = Box::new(if carry_input_for_order {
            ProjectExec::new_with_input_carry(relation.exec, output_exprs, physical_schema)
        } else {
            ProjectExec::new(relation.exec, output_exprs, physical_schema)
        });
    }

    if matches!(select.distinct, Some(Distinct::Distinct)) {
        let limits = crate::executor::OperatorLimits::new(
            ctx.cancel.clone(),
            ctx.config.operator_budget_bytes,
        );
        relation.exec = Box::new(if carry_input_for_order {
            DistinctExec::new_with_width(relation.exec, output_schema.len()).with_limits(limits)
        } else {
            DistinctExec::new(relation.exec).with_limits(limits)
        });
    } else if matches!(select.distinct, Some(Distinct::On(_))) {
        return Err(DbError::Unsupported("DISTINCT ON is not supported".into()));
    }
    let projection = if has_aggregates {
        Vec::new()
    } else {
        projection_snapshot
    };
    Ok(PlannedSelect {
        exec: relation.exec,
        output_schema,
        input_scope,
        projection,
        scan_ordering: ordering_claim,
        distinct: matches!(select.distinct, Some(Distinct::Distinct)),
        deferred_projection: None,
    })
}

fn schema_with_input_carry(
    output_schema: &[ColumnMeta],
    input_scope: &Scope,
    carry: bool,
) -> Vec<ColumnMeta> {
    let mut schema = output_schema.to_vec();
    if carry {
        schema.extend(
            input_scope
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    ColumnMeta::new(
                        format!("__TRIXDB_ORDER_CARRY_{index}"),
                        column.data_type.clone(),
                        true,
                    )
                }),
        );
    }
    schema
}

fn aggregate_aware_type(expr: &BoundExpr, specs: &[AggregateSpec]) -> DataType {
    if let BoundExpr::AggregateRef(index) = expr
        && let Some(spec) = specs.get(*index)
    {
        return BoundExpr::Aggregate(spec.clone()).data_type();
    }
    expr.data_type()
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

fn combine_and(left: Option<BoundExpr>, right: Option<BoundExpr>) -> Option<BoundExpr> {
    match (left, right) {
        (Some(left), Some(right)) => Some(BoundExpr::Binary {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        }),
        (Some(expr), None) | (None, Some(expr)) => Some(expr),
        (None, None) => None,
    }
}

/// Split top-level AND conjuncts into predicates independent of ROWNUM and
/// predicates that mention it. The independent part must run before row
/// numbering; the ROWNUM part is evaluated by the numbering operator itself.
fn split_rownum_predicate(
    expr: BoundExpr,
    scope: &Scope,
) -> (Option<BoundExpr>, Option<BoundExpr>) {
    if !mentions_rownum(&expr, scope) {
        return (Some(expr), None);
    }
    if let BoundExpr::Binary {
        left,
        op: BinaryOperator::And,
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

/// Oracle rejects non-aggregate column references that are not derived from
/// GROUP BY expressions; it must not substitute values from an arbitrary first
/// row in a group. A grouped subexpression may be wrapped in deterministic
/// scalar expressions (`UPPER(x)` is valid when `x` is grouped), while columns
/// inside aggregate arguments are intentionally outside this check.
fn grouped_expression_valid(expr: &BoundExpr, group_exprs: &[BoundExpr]) -> bool {
    if group_exprs.iter().any(|group| group == expr) {
        return true;
    }
    match expr {
        BoundExpr::Literal(_) | BoundExpr::Aggregate(_) | BoundExpr::AggregateRef(_) => true,
        BoundExpr::Column { .. } => false,
        _ => child_exprs(expr)
            .into_iter()
            .all(|child| grouped_expression_valid(child, group_exprs)),
    }
}

fn validate_grouped_references(
    output_exprs: &[BoundExpr],
    having: Option<&BoundExpr>,
    group_exprs: &[BoundExpr],
) -> Result<(), DbError> {
    if group_exprs.iter().any(contains_aggregate) {
        return Err(DbError::TypeMismatch(
            "GROUP BY expressions cannot contain aggregate functions".into(),
        ));
    }
    let invalid = output_exprs
        .iter()
        .chain(having)
        .any(|expr| !grouped_expression_valid(expr, group_exprs));
    if invalid {
        return Err(DbError::TypeMismatch(
            "column reference must appear in GROUP BY or inside an aggregate".into(),
        ));
    }
    Ok(())
}

/// Wrap the base relation in Oracle hierarchical-query execution. The
/// operator is fully generic over its input — joins included — because
/// Oracle defines the hierarchy over the FROM result exactly as the base
/// relation produces it here. Layout contract: rows entering the operator
/// are scan-width (ROWNUM enters rows physically only when the numbering
/// operator wraps above the filters), the operator appends LEVEL physically,
/// and the scope insertion below mirrors that position exactly — ahead of
/// the trailing ROWNUM entry — so every downstream index stays correct by
/// construction. LEVEL is hidden: `SELECT *` excludes pseudocolumns in
/// Oracle, while an explicit `LEVEL` reference still resolves.
fn wrap_connect_by(
    mut relation: PlannedRelation,
    clauses: &[ConnectByKind],
    ctx: &ReadContext<'_, '_>,
    binder: &mut Binder<'_>,
) -> Result<PlannedRelation, DbError> {
    let mut relationships: Vec<Expr> = Vec::new();
    let mut nocycle = false;
    let mut start_with: Option<Expr> = None;
    for clause in clauses {
        match clause {
            ConnectByKind::ConnectBy {
                nocycle: nc,
                relationships: rels,
                ..
            } => {
                if !relationships.is_empty() {
                    return Err(DbError::Unsupported(
                        "multiple CONNECT BY clauses are not valid".into(),
                    ));
                }
                nocycle = *nc;
                relationships.extend(rels.iter().cloned());
            }
            ConnectByKind::StartWith { condition, .. } => {
                if start_with.is_some() {
                    return Err(DbError::Unsupported(
                        "multiple START WITH clauses are not valid".into(),
                    ));
                }
                start_with = Some((**condition).clone());
            }
        }
    }
    if relationships.is_empty() {
        return Err(DbError::Unsupported(
            "CONNECT BY requires a join condition".into(),
        ));
    }

    // Width of rows physically entering the operator: the trailing hidden
    // ROWNUM scope entry has no physical slot yet (the numbering operator
    // appends it above the filters), so scan width is its position.
    let scan_width = relation
        .scope
        .columns
        .iter()
        .position(|column| column.name == "ROWNUM")
        .unwrap_or(relation.scope.columns.len());
    let scan_scope = crate::expr::Scope {
        columns: relation.scope.columns[..scan_width].to_vec(),
    };
    // The condition's candidate-child scope: base columns plus the hidden
    // LEVEL pseudocolumn, whose value inside the condition is the child's
    // prospective level. The parent half of the concatenated evaluation row
    // begins at scan_width + 1 — the binder shifts PRIOR references there.
    let mut child_columns = scan_scope.columns.clone();
    child_columns.push(crate::expr::ScopeColumn::new(
        "LEVEL",
        None,
        DataType::Int64,
        true,
    ));
    let child_scope = crate::expr::Scope {
        columns: child_columns,
    };

    let start_bound = start_with
        .as_ref()
        .map(|expr| binder.bind(expr, &scan_scope))
        .transpose()?;

    // Several relationship expressions conjoin, exactly like the join
    // condition list Oracle parses them as.
    let combined = relationships
        .into_iter()
        .reduce(|left, right| Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        })
        .expect("non-empty checked");
    binder.prior_scope = Some((child_scope.clone(), scan_width + 1));
    let bound_result = binder.bind(&combined, &child_scope);
    binder.prior_scope = None;
    let condition = bound_result?;

    // Oracle activates loop detection only when the condition references
    // PRIOR (XE 11-verified; see the operator's documentation).
    let mut has_prior = false;
    let _ = visit_expressions(&combined, |expr| {
        if matches!(expr, Expr::Prior(_)) {
            has_prior = true;
        }
        std::ops::ControlFlow::<(), ()>::Continue(())
    });

    relation.exec = Box::new(
        crate::executor::ConnectByExec::new(
            relation.exec,
            condition,
            start_bound,
            nocycle,
            has_prior,
            scan_width,
        )
        .with_limits(crate::executor::OperatorLimits::new(
            ctx.cancel.clone(),
            ctx.config.operator_budget_bytes,
        )),
    );
    relation.scope.columns.insert(
        scan_width,
        crate::expr::ScopeColumn::new("LEVEL", None, DataType::Int64, true),
    );
    Ok(relation)
}

fn append_rownum(mut relation: PlannedRelation) -> PlannedRelation {
    relation
        .scope
        .columns
        .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
    relation
}

fn cross_join(
    left: PlannedRelation,
    right: PlannedRelation,
    limits: crate::executor::OperatorLimits,
) -> Result<PlannedRelation, DbError> {
    let scope = left.scope.merge(&right.scope);
    let mut enforced_conjuncts = left.enforced_conjuncts.clone();
    enforced_conjuncts.extend(right.enforced_conjuncts.iter().cloned());
    Ok(PlannedRelation {
        exec: Box::new(
            JoinExec::new(left.exec, right.exec, JoinType::Cross, None).with_limits(limits),
        ),
        scope,
        filter: None,
        enforced_conjuncts,
            scan_ordering: None,
    })
}

/// How a table factor participates in the query's selection semantics
/// (D3.2): scan ownership of the whole selection, ROWNUM visibility, and
/// whether this factor's scope covers every column of the query are
/// independent concerns that were previously conflated in one boolean.
#[derive(Clone, Copy)]
struct ScanSelectionMode {
    /// The factor is the query's only table, so its scope resolves every
    /// column reference in the selection.
    whole_selection_in_scope: bool,
    /// The scan owns the whole selection physically (Oracle ROWNUM coupling).
    owns_selection: bool,
    /// Oracle ROWNUM numbering is visible in this scan's scope.
    needs_rownum: bool,
    /// The query's ORDER BY is all-DESC and never references ROWNUM, so a
    /// reverse scan may eliminate the sort entirely. ROWNUM observability
    /// is decided syntactically before this mode is built.
    desc_order_hint: bool,
}

fn plan_table_with_joins<'t>(
    table: &sqlparser::ast::TableWithJoins,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    mode: ScanSelectionMode,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedRelation, DbError> {
    let scan_selection = selection.filter(|_| {
        table.joins.iter().all(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Join(_) | JoinOperator::Inner(_) | JoinOperator::CrossJoin(_)
            )
        })
    });
    let mut left = plan_table_factor(
        &table.relation,
        ctx,
        binder,
        scan_selection,
        mode,
        column_usage,
    )?;
    for join in &table.joins {
        let (join_type, constraint) = match &join.join_operator {
            JoinOperator::Join(constraint) | JoinOperator::Inner(constraint) => {
                (JoinType::Inner, constraint)
            }
            JoinOperator::Left(constraint) | JoinOperator::LeftOuter(constraint) => {
                (JoinType::Left, constraint)
            }
            JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint) => {
                (JoinType::Right, constraint)
            }
            JoinOperator::FullOuter(constraint) => (JoinType::Full, constraint),
            JoinOperator::CrossJoin(constraint) => (JoinType::Cross, constraint),
            other => {
                return Err(DbError::Unsupported(format!(
                    "join operator `{other:?}` is not supported"
                )));
            }
        };
        // Ordered merge join (J3): when forced and eligible, both inputs
        // stream in proven key order — no probes, no grouping, no outer
        // materialization. A forced-but-ineligible shape is an error inside
        // compile_merge_join, never a silent fallback.
        if let Some(plan) =
            compile_merge_join(&left, &join.relation, constraint, join_type, ctx, binder)?
        {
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
            // Full-index scan: the merge opens the right side at the first
            // entry and streams forward; tighter bounds need statistics the
            // planner does not have yet, and correctness never depends on
            // them — unmatched right keys simply advance past.
            let start = trixdb_storage::key_codec::index_prefix(plan.table.id, index.id);
            let end = trixdb_storage::key_codec::prefix_successor(&start)
                .unwrap_or_else(|| trixdb_storage::key_codec::row_prefix_end(plan.table.id));
            let needed_columns =
                needed_columns_for_table(&plan.table, &plan.qualifier, column_usage);
            let output_reachable =
                output_reachability_for_table(&plan.table, &plan.qualifier, column_usage);
            let scan = crate::rowstore::LazyScan::with_covering_layout(
                std::sync::Arc::clone(ctx.frozen),
                std::sync::Arc::clone(&plan.table),
                partitions,
                crate::rowstore::AccessDecision::IndexRange {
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
            let right_exec: Box<dyn Executor> = Box::new(crate::rowstore::ScanExec::new(
                scan,
                right_schema,
                ctx.cancel.clone(),
            ));
            let domain = crate::numeric::NumericDomain::join(
                crate::numeric::NumericDomain::for_type(
                    &left.scope.columns[left_key].data_type,
                ),
                crate::numeric::NumericDomain::for_type(
                    &plan.table.columns[right_key].data_type,
                ),
            )
            .expect("merge eligibility proved a numeric domain");
            let schema = plan.merged_scope.column_meta(true);
            let exec: Box<dyn Executor> = Box::new(
                crate::executor::MergeJoinExec::new(
                    left.exec,
                    right_exec,
                    left_key,
                    right_key,
                    domain,
                    plan.residual,
                    schema,
                )
                .with_limits(crate::executor::OperatorLimits::new(
                    ctx.cancel.clone(),
                    ctx.config.operator_budget_bytes,
                )),
            );
            let enforced_conjuncts = left.enforced_conjuncts.clone();
            left = PlannedRelation {
                exec,
                scope: plan.merged_scope,
                filter: None,
                enforced_conjuncts,
                    scan_ordering: None,
            };
            continue;
        }
        // Batched indexed nested loop (P3.3): eligible inner equalities
        // probe the right table per distinct left key in bounded chunks —
        // no scan restriction cutoff, no right-side scan at all.
        if let Some(plan) =
            compile_indexed_nested_loop(&left, &join.relation, constraint, join_type, ctx, binder)
        {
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
            let needed_columns =
                needed_columns_for_table(&plan.table, &plan.qualifier, column_usage);
            let output_reachable =
                output_reachability_for_table(&plan.table, &plan.qualifier, column_usage);
            let left_key_types: Vec<DataType> = plan
                .left_keys
                .iter()
                .map(|index| left.scope.columns[*index].data_type.clone())
                .collect();
            let schema = plan.merged_scope.column_meta(true);
            let exec: Box<dyn Executor> = Box::new(
                crate::executor::IndexedNestedLoopExec::new(
                    left.exec,
                    std::sync::Arc::clone(ctx.frozen),
                    plan.table,
                    partitions,
                    plan.left_keys,
                    plan.right_keys,
                    plan.residual,
                    schema,
                    needed_columns,
                    ctx.instr.clone(),
                    &left_key_types,
                    Some(output_reachable),
                )
                .with_limits(crate::executor::OperatorLimits::new(
                    ctx.cancel.clone(),
                    ctx.config.operator_budget_bytes,
                )),
            );
            let enforced_conjuncts = left.enforced_conjuncts.clone();
            left = PlannedRelation {
                exec,
                scope: plan.merged_scope,
                filter: None,
                enforced_conjuncts,
                    scan_ordering: None,
            };
            continue;
        }
        let right = plan_table_factor(
            &join.relation,
            ctx,
            binder,
            scan_selection,
            ScanSelectionMode {
                whole_selection_in_scope: false,
                owns_selection: false,
                needs_rownum: false,
                // Joined scans never reverse: the ordering claim cannot
                // survive the join anyway, and reversal would be pure noise.
                desc_order_hint: false,
            },
            column_usage,
        )?;
        let left_width = left.scope.columns.len();
        let right_width = right.scope.columns.len();
        let mut merged_scope = left.scope.merge(&right.scope);
        // Shared key columns of a USING/NATURAL join, in USING order or
        // left-to-right natural discovery order.
        let using_columns: Vec<String> = match constraint {
            JoinConstraint::Using(columns) => columns
                .iter()
                .filter_map(|object| {
                    object_name_parts(object, &crate::config::SessionConfig::oracle())
                        .ok()
                        .and_then(|mut parts| parts.pop())
                })
                .collect(),
            JoinConstraint::Natural => left
                .scope
                .columns
                .iter()
                .filter(|column| !column.hidden)
                .filter(|column| {
                    right
                        .scope
                        .columns
                        .iter()
                        .any(|right| !right.hidden && right.name == column.name)
                })
                .map(|column| column.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        let predicate = match constraint {
            JoinConstraint::On(expr) => Some(binder.bind(expr, &merged_scope)?),
            JoinConstraint::None => None,
            JoinConstraint::Using(_) | JoinConstraint::Natural => {
                if using_columns.is_empty() {
                    None
                } else {
                    Some(build_using_predicate(
                        &using_columns
                            .iter()
                            .map(|name| ObjectName::from(vec![sqlparser::ast::Ident::new(name)]))
                            .collect::<Vec<_>>(),
                        &left.scope,
                        &right.scope,
                        left_width,
                    )?)
                }
            }
        };
        // Oracle exposes the common key once: the right copy is hidden for
        // every join type, so star expansion and unqualified resolution see
        // exactly one output column while qualified references still reach
        // both physical copies. For outer joins the visible left slot only
        // carries the correct common value because the executor coalesces
        // the hidden right copy into it on null-extended rows — see
        // UsingCoalesceExec (finding E).
        let mut coalesce_pairs: Vec<(usize, usize)> = Vec::new();
        for name in &using_columns {
            let right_index = right
                .scope
                .columns
                .iter()
                .position(|column| column.name == *name);
            let left_index = left
                .scope
                .columns
                .iter()
                .position(|column| column.name == *name);
            if let (Some(left_index), Some(right_index)) = (left_index, right_index) {
                let merged_index = left_width + right_index;
                coalesce_pairs.push((left_index, merged_index));
            }
        }
        if !coalesce_pairs.is_empty() {
            // Oracle exposes each common key once — unqualified, at the left
            // input's position — while qualified references keep reaching the
            // physical copies. The values genuinely differ on unmatched
            // outer rows, so the common column is an inserted computed slot
            // (UsingCoalesceExec mirrors this exact layout in row space) and
            // BOTH physical copies are hidden: star expansion and unqualified
            // resolution see only the common column.
            let insert_before: std::collections::BTreeMap<usize, (usize, usize)> =
                coalesce_pairs.iter().map(|(l, r)| (*l, (*l, *r))).collect();
            let mut columns = Vec::with_capacity(merged_scope.columns.len() + coalesce_pairs.len());
            for index in 0..merged_scope.columns.len() {
                if let Some((left_index, _)) = insert_before.get(&index) {
                    let mut common = merged_scope.columns[*left_index].clone();
                    common.qualifier = None;
                    common.hidden = false;
                    columns.push(common);
                }
                let mut physical = merged_scope.columns[index].clone();
                if insert_before.contains_key(&index)
                    || coalesce_pairs.iter().any(|(_, r)| *r == index)
                {
                    physical.hidden = true;
                }
                columns.push(physical);
            }
            merged_scope.columns = columns;
        }
        debug_assert_eq!(
            merged_scope.columns.len(),
            left_width + right_width + coalesce_pairs.len()
        );
        let hash_join = if join_type == JoinType::Cross {
            None
        } else {
            predicate
                .as_ref()
                .and_then(|predicate| extract_hash_join(predicate, left_width))
        };
        let exec: Box<dyn Executor> = if let Some((left_keys, right_keys, residual)) = hash_join {
            Box::new(
                HashJoinExec::new(
                    left.exec, right.exec, join_type, left_keys, right_keys, residual,
                )
                .with_limits(crate::executor::OperatorLimits::new(
                    ctx.cancel.clone(),
                    ctx.config.operator_budget_bytes,
                )),
            )
        } else {
            Box::new(
                JoinExec::new(left.exec, right.exec, join_type, predicate).with_limits(
                    crate::executor::OperatorLimits::new(
                        ctx.cancel.clone(),
                        ctx.config.operator_budget_bytes,
                    ),
                ),
            )
        };
        let exec = if coalesce_pairs.is_empty() {
            exec
        } else {
            Box::new(crate::executor::UsingCoalesceExec::new(
                exec,
                &coalesce_pairs,
                left_width + right_width,
            )) as Box<dyn Executor>
        };
        let enforced_conjuncts = left.enforced_conjuncts.clone();
        left = PlannedRelation {
            exec,
            scope: merged_scope,
            filter: None,
            enforced_conjuncts,
            scan_ordering: None,
        };
    }
    Ok(left)
}

/// Analysis result for the batched indexed nested loop operator (P3.3).
struct NestedLoopPlan {
    table: std::sync::Arc<crate::catalog::TableDef>,
    qualifier: String,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    residual: Option<BoundExpr>,
    merged_scope: Scope,
}

/// Decide whether an INNER join can run as a batched indexed nested loop.
/// Eligibility per spec: compatible equality, a right base-table index on
/// at least one leading equality slot, unpartitioned right table. The
/// operator re-verifies every key in domain space, so correctness never
/// depends on which conjuncts the probe access path can use — the probe
/// is a narrowing restriction exactly like the hash join's key match.
/// Ordered-merge eligibility analysis (J3). The merge requires everything
/// the indexed loop does plus ordering proofs on both inputs: the left
/// scan must arrive ascending by the join key with the key unique (the
/// single-column-pk ordering claim is both proofs at once), and the right
/// table needs an ascending index whose first column is the join key so a
/// full index scan arrives in key order by construction. v1 restricts to
/// one exact-integer-or-decimal equality pair and single-partition inputs;
/// anything else returns None and the ordinary planners take over.
fn compile_merge_join(
    left: &PlannedRelation,
    factor: &TableFactor,
    constraint: &JoinConstraint,
    join_type: JoinType,
    ctx: &ReadContext<'_, '_>,
    binder: &Binder<'_>,
) -> Result<Option<NestedLoopPlan>, DbError> {
    let forced = ctx
        .instr
        .as_ref()
        .is_some_and(|instr| instr.controls.force_merge_join);
    if !forced {
        return Ok(None);
    }
    let reject = |reason: &str| -> Result<Option<NestedLoopPlan>, DbError> {
        Err(DbError::Unsupported(format!(
            "forced merge join rejected: {reason}"
        )))
    };
    if join_type != JoinType::Inner || ctx.explain_only {
        return reject("merge join supports inner joins only");
    }
    let JoinConstraint::On(expr) = constraint else {
        return reject("merge join requires an ON equality constraint");
    };
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return reject("merge right input must be a base table");
    };
    if args.is_some()
        || !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return reject("merge right input uses unsupported table syntax");
    }
    let parts = object_name_parts(name, ctx.config)?;
    let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
    let Some(table) = ctx.catalog.table(&schema, &table_name) else {
        return reject("merge right table not found");
    };
    if table.partition.is_some() {
        return reject("merge right table is partitioned");
    }
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect))
        .unwrap_or_else(|| table.name.clone());
    let right_scope = table.scope(Some(qualifier.clone()));
    let merged_scope = left.scope.merge(&right_scope);
    let left_width = left.scope.columns.len();
    let bound = binder.clone().bind(expr, &merged_scope)?;
    let Some((left_keys, right_keys, residual)) = extract_hash_join(&bound, left_width) else {
        return reject("no equality join keys");
    };
    if left_keys.len() != 1 {
        return reject("merge v1 requires exactly one equality key pair");
    }
    let left_key = left_keys[0];
    let right_key = right_keys[0];
    // Left ordering proof: the scan ordering claim must be exactly the join
    // key column — a single-column primary-key ordering, which is also the
    // uniqueness proof. Anything broader says nothing about this key.
    let ordered_unique = left
        .scan_ordering
        .as_ref()
        .is_some_and(|(ordering, desc)| !desc && ordering.len() == 1 && ordering[0] == left_key);
    if !ordered_unique {
        return reject("left input is not proven ascending-unique by the join key");
    }
    // Numeric domain: the merge compares keys in one shared domain whose
    // order must agree with the encoded scan order.
    let left_type = &left.scope.columns[left_key].data_type;
    let right_type = &table.columns[right_key].data_type;
    if !lookup_types_exactly_compatible(left_type, right_type) {
        return reject("join key types are not exactly compatible");
    }
    let domain = crate::numeric::NumericDomain::join(
        crate::numeric::NumericDomain::for_type(left_type),
        crate::numeric::NumericDomain::for_type(right_type),
    );
    if !matches!(
        domain,
        Some(crate::numeric::NumericDomain::Int | crate::numeric::NumericDomain::Decimal)
    ) {
        return reject("merge v1 requires exact integer or decimal key domains");
    }
    // Right ordering by construction: an ascending index whose first
    // column is the join key. A full scan over it arrives in key order.
    let has_key_index = table.physical_indexes().any(|index| {
        index
            .columns
            .first()
            .is_some_and(|column| column.column_idx == right_key && !column.desc)
    });
    if !has_key_index {
        return reject("right table has no ascending index led by the join key");
    }
    Ok(Some(NestedLoopPlan {
        table,
        qualifier,
        left_keys,
        right_keys,
        residual,
        merged_scope,
    }))
}

fn compile_indexed_nested_loop(
    left: &PlannedRelation,
    factor: &TableFactor,
    constraint: &JoinConstraint,
    join_type: JoinType,
    ctx: &ReadContext<'_, '_>,
    binder: &Binder<'_>,
) -> Option<NestedLoopPlan> {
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
    let JoinConstraint::On(expr) = constraint else {
        return None;
    };
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return None;
    };
    if args.is_some()
        || !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return None;
    }
    let parts = object_name_parts(name, ctx.config).ok()?;
    let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
    let table = ctx.catalog.table(&schema, &table_name)?;
    if table.partition.is_some() {
        return None;
    }
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect))
        .unwrap_or_else(|| table.name.clone());
    let right_scope = table.scope(Some(qualifier.clone()));
    let merged_scope = left.scope.merge(&right_scope);
    let left_width = left.scope.columns.len();
    let bound = binder.clone().bind(expr, &merged_scope).ok()?;
    let (left_keys, right_keys, residual) = extract_hash_join(&bound, left_width)?;
    if left_keys.is_empty() {
        return None;
    }
    let mut any_indexed = false;
    for (left_key, right_key) in left_keys.iter().zip(&right_keys) {
        if !hash_join_types_compatible(
            &left.scope.columns[*left_key].data_type,
            &table.columns[*right_key].data_type,
        ) {
            return None;
        }
        if ordered_lookup_access(&table, *right_key)
            && lookup_types_exactly_compatible(
                &left.scope.columns[*left_key].data_type,
                &table.columns[*right_key].data_type,
            )
        {
            any_indexed = true;
        }
    }
    if !any_indexed {
        return None;
    }
    Some(NestedLoopPlan {
        table,
        qualifier,
        left_keys,
        right_keys,
        residual,
        merged_scope,
    })
}

fn lookup_types_exactly_compatible(left: &DataType, right: &DataType) -> bool {
    // Exact numeric pairs: K2 canonical keys make every representation of one
    // numeric value share key bytes, and convert_probe_value enforces exact
    // cross-type probe conversion (fractional decimal probing an integer
    // column yields no probe at all), so integer/decimal join keys in any
    // combination prove coverage. FLOAT involvement stays excluded: SQL
    // floating-point equality and key ordering deliberately differ.
    let exact_numeric = |ty: &DataType| matches!(ty, DataType::Int64 | DataType::Decimal { .. });
    if exact_numeric(left) && exact_numeric(right) {
        return true;
    }
    matches!(
        (left, right),
        (DataType::Float64, DataType::Float64)
            | (DataType::Varchar { .. }, DataType::Varchar { .. })
            | (DataType::Timestamp, DataType::Timestamp)
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp, DataType::Date)
            | (DataType::Date, DataType::Timestamp)
            | (DataType::Bytes, DataType::Bytes)
            | (DataType::Bool, DataType::Bool)
    )
}

fn ordered_lookup_access(table: &crate::catalog::TableDef, column_idx: usize) -> bool {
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
    let BoundExpr::Column { index, data_type } = expr else {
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
            | (DataType::Timestamp, DataType::Timestamp)
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp, DataType::Date)
            | (DataType::Date, DataType::Timestamp)
            | (DataType::Bytes, DataType::Bytes)
            | (DataType::Bool, DataType::Bool)
    )
}

fn collect_conjuncts<'a>(expr: &'a BoundExpr, out: &mut Vec<&'a BoundExpr>) {
    if let BoundExpr::Binary {
        left,
        op: BinaryOperator::And,
        right,
    } = expr
    {
        collect_conjuncts(left, out);
        collect_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

/// Extract direct column equi-join keys from a predicate bound against the
/// merged left+right scope. Non-key conjuncts are returned as the residual
/// predicate. Expression equalities intentionally remain residual: the hash
/// operator is for the common relational equi-key shape, not expression
/// memoization.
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
            op: BinaryOperator::Eq,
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

fn build_using_predicate(
    columns: &[ObjectName],
    left: &Scope,
    right: &Scope,
    left_width: usize,
) -> Result<BoundExpr, DbError> {
    let mut predicate: Option<BoundExpr> = None;
    for object in columns {
        let name = object_name_parts(object, &crate::config::SessionConfig::oracle())?
            .pop()
            .ok_or_else(|| DbError::Syntax("empty USING column".into()))?;
        let l = left.resolve(None, &name)?;
        let r = right.resolve(None, &name)? + left_width;
        let equality = BoundExpr::Binary {
            left: Box::new(BoundExpr::Column {
                index: l,
                data_type: left.columns[l].data_type.clone(),
            }),
            op: BinaryOperator::Eq,
            right: Box::new(BoundExpr::Column {
                index: r,
                data_type: right.columns[r - left_width].data_type.clone(),
            }),
        };
        predicate = Some(match predicate {
            None => equality,
            Some(existing) => BoundExpr::Binary {
                left: Box::new(existing),
                op: BinaryOperator::And,
                right: Box::new(equality),
            },
        });
    }
    predicate.ok_or_else(|| DbError::Syntax("empty USING column list".into()))
}

/// Present definition/binding failures while expanding an existing view as an
/// invalid view, matching Oracle's ORA-04063 behavior. Operational storage and
/// concurrency failures are not definition errors and propagate unchanged.
fn invalid_view_error(view: &ViewDef, error: DbError) -> DbError {
    match error {
        DbError::InvalidObject(_)
        | DbError::Storage(_)
        | DbError::Internal(_)
        | DbError::SerializationConflict
        | DbError::Partition(_) => error,
        definition_error => DbError::InvalidObject(format!(
            "{} has errors: {definition_error}",
            view.qualified_name()
        )),
    }
}

/// Validate that re-planning a stored view still produces the column shape
/// captured when the view was created or replaced. TrixDB does not yet track
/// fine-grained dependencies, so positional count/type agreement is the safety
/// boundary that prevents a dropped/recreated base object from silently
/// changing the wire metadata of an existing view.
fn validate_view_runtime_shape(view: &ViewDef, runtime: &[ColumnMeta]) -> Result<(), DbError> {
    let shape_changed = runtime.len() != view.columns.len()
        || runtime
            .iter()
            .zip(&view.columns)
            .any(|(runtime, stored)| runtime.data_type != stored.data_type);
    if shape_changed {
        return Err(DbError::InvalidObject(format!(
            "{} column shape changed; recreate the view",
            view.qualified_name()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub(crate) struct QueryColumnUsage {
    all_columns: bool,
    unqualified: HashSet<String>,
    qualified: HashSet<(String, String)>,
    /// References outside every join constraint (J1). Join-constraint
    /// consumption is comparison-only — equality/ordering in the comparison
    /// domain — so a canonically decoded numeric key is sound there. A
    /// column referenced nowhere else provably never reaches output or
    /// scale-sensitive arithmetic, which is exactly the permission covering
    /// index reconstruction needs for decimal/float columns.
    output_unqualified: HashSet<String>,
    output_qualified: HashSet<(String, String)>,
}

/// Collect every column reference in the query before binding. The scan uses
/// this only as a conservative CPU optimization: any uncertainty marks more
/// columns as needed, never fewer. Wildcards conservatively require all columns.
pub(crate) fn analyze_query_column_usage(
    query: &Query,
    dialect: crate::Dialect,
) -> QueryColumnUsage {
    let mut usage = QueryColumnUsage::default();
    if let SetExpr::Select(select) = query.body.as_ref() {
        usage.all_columns = select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        });
        // NATURAL join keys are the shared column names of the inputs, which
        // are not computable without catalog access at this analysis stage.
        // Keep conservative full decoding for NATURAL shapes (roadmap Q1
        // explicitly permits full decode for unsupported shapes). USING keys
        // are different: the constraint lists them explicitly in the AST, so
        // the visitor below registers them precisely and projected decoding
        // stays enabled for USING joins.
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
        // USING equated columns never appear as expressions in the AST, so
        // the usage visitor cannot see them through ordinary identifier
        // collection. Register them as unqualified uses — conservative across
        // tables sharing the column name, exact for the join dependency.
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
                    // USING entries are object names; the join key is the
                    // terminal identifier part.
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
            Expr::Identifier(ident) => {
                usage.unqualified.insert(normalize_ident(ident, dialect));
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
                usage.qualified.insert((full, column.clone()));
                usage.qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    // Output-sensitive usage: the same analysis over a clone whose join
    // constraints are blanked to `TRUE`. Any reference surviving there is
    // outside join machinery — projection, selection, grouping, ordering,
    // HAVING, subqueries — where representation details are observable.
    // Join constraints themselves only ever compare, so blanking them never
    // hides a representation-sensitive use. Blanked joins still constrain
    // usage conservatively through the USING-key rule above applying to the
    // full usage only; the output pass ignores USING keys entirely because
    // coalescing is join machinery — a projected USING column references
    // the name in the projection, which survives blanking.
    let has_joins = matches!(query.body.as_ref(), SetExpr::Select(select) if select
        .from
        .iter()
        .any(|table| !table.joins.is_empty()));
    // The clone exists only to blank join constraints; a join-free query
    // visits the original tree unchanged and pays no clone at all.
    let mut blanked;
    let output_tree = if has_joins {
        blanked = query.clone();
        if let SetExpr::Select(select) = blanked.body.as_mut() {
            for table in &mut select.from {
                for join in &mut table.joins {
                    use sqlparser::ast::{JoinConstraint, JoinOperator};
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

/// Output-reachability mask for one table under the same qualifier rules as
/// [`needed_columns_for_table`]: `true` at a position means the column is
/// referenced outside join constraints, so a scale-shifted canonical
/// reconstruction would be SQL-visible. The mask is conservative — any
/// doubt marks reachable — because the covering decision fails closed to
/// base-row probes.
fn output_reachability_for_table(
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
            usage.output_unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .output_qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>()
}

fn needed_columns_for_table(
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
            usage.unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>();
    Some(needed)
}

fn collect_ast_conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = expr
    {
        collect_ast_conjuncts(left, out);
        collect_ast_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

/// Rebuild a selection minus the conjuncts scans provably enforce exactly
/// (J4). Enforcement is a per-scan fact: every row the scan yields satisfies
/// the conjunct, so every joined row does too and re-evaluating it above the
/// join is pure cost — including blocking exact count propagation. Matching
/// is structural within one query's scope, where identical AST expressions
/// bind identically; multiset semantics consume one enforcement fact per
/// dropped copy so duplicated conjuncts never over-drop.
fn drop_enforced_conjuncts(selection: &Expr, enforced: &[Expr]) -> Option<Expr> {
    if enforced.is_empty() {
        return Some(selection.clone());
    }
    let mut conjuncts = Vec::new();
    collect_ast_conjuncts(selection, &mut conjuncts);
    let mut remaining: Vec<&Expr> = enforced.iter().collect();
    let mut kept: Option<Expr> = None;
    for conjunct in conjuncts {
        if let Some(position) = remaining.iter().position(|candidate| **candidate == *conjunct) {
            remaining.remove(position);
            continue;
        }
        kept = combine_ast_conjunct(kept, conjunct.clone());
    }
    kept
}

fn ast_column_belongs_to_qualifier(expr: &Expr, qualifier: &str, dialect: crate::Dialect) -> bool {
    let Expr::CompoundIdentifier(parts) = expr else {
        return false;
    };
    let normalized = parts
        .iter()
        .map(|part| normalize_ident(part, dialect))
        .collect::<Vec<_>>();
    match normalized.as_slice() {
        [candidate, _] => candidate == qualifier,
        [_, candidate, _] => candidate == qualifier,
        _ => false,
    }
}

fn constant_ast_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Value(_) | Expr::TypedString(_) => true,
        Expr::Nested(inner) => constant_ast_expr(inner),
        Expr::UnaryOp { expr, .. } => constant_ast_expr(expr),
        _ => false,
    }
}

fn simple_local_scan_predicate(expr: &Expr, qualifier: &str, dialect: crate::Dialect) -> bool {
    match expr {
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Eq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq,
            right,
        } => {
            (ast_column_belongs_to_qualifier(left, qualifier, dialect) && constant_ast_expr(right))
                || (constant_ast_expr(left)
                    && ast_column_belongs_to_qualifier(right, qualifier, dialect))
        }
        Expr::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            ast_column_belongs_to_qualifier(expr, qualifier, dialect)
                && constant_ast_expr(low)
                && constant_ast_expr(high)
        }
        _ => false,
    }
}

fn combine_ast_conjunct(left: Option<Expr>, right: Expr) -> Option<Expr> {
    match left {
        None => Some(right),
        Some(left) => Some(Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(right),
        }),
    }
}

/// Conservative single-table WHERE extraction for scan access paths. The full
/// predicate remains in the executor; this cloned subset only narrows the KV
/// range. Qualified direct column/literal comparisons are intentionally the
/// boundary so placeholders, coercion, and outer-join semantics stay simple.
fn extract_scan_pushdown(
    selection: &Expr,
    qualifier: &str,
    dialect: crate::Dialect,
) -> Option<Expr> {
    let mut conjuncts = Vec::new();
    collect_ast_conjuncts(selection, &mut conjuncts);
    let mut extracted = None;
    for conjunct in conjuncts {
        if simple_local_scan_predicate(conjunct, qualifier, dialect) {
            extracted = combine_ast_conjunct(extracted, conjunct.clone());
        }
    }
    extracted
}

fn plan_table_factor<'t>(
    factor: &TableFactor,
    ctx: &ReadContext<'_, 't>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    mode: ScanSelectionMode,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedRelation, DbError> {
    // Derived tables: the subquery plans recursively through the ordinary
    // query planner and its executor becomes the relation's row source —
    // joins, filters and projection then treat it exactly like a base scan.
    // LATERAL correlation of
    // a FROM item against its siblings has no Oracle analogue before 12c
    // and stays honest unsupported. The outer-scope chain passes unchanged:
    // references to query levels ABOVE the enclosing one are legal inside
    // the derived query, sibling FROM items are not — matching Oracle.
    if let TableFactor::Derived {
        subquery,
        alias,
        lateral,
        ..
    } = factor
    {
        if *lateral {
            return Err(DbError::Unsupported(
                "LATERAL derived tables are not supported".into(),
            ));
        }
        // Oracle permits aliasless derived tables (`SELECT * FROM (SELECT
        // ...)`) — columns are simply unqualified then. Column-list aliases
        // (`dt(a, b)`) have no Oracle analogue and stay unsupported.
        let qualifier = match alias {
            Some(alias) => {
                if !alias.columns.is_empty() {
                    return Err(DbError::Unsupported(
                        "derived-table column aliases are not supported".into(),
                    ));
                }
                Some(normalize_ident(&alias.name, ctx.config.dialect))
            }
            None => None,
        };
        let planned = plan_query(subquery, ctx)?;
        if planned.deferred.is_some() {
            return Err(DbError::Unsupported(
                "sequence pseudocolumns in derived-table projections are not supported".into(),
            ));
        }
        // Column names arrive as the inner projection produced them; the
        // scope normalizes exactly like table columns so unquoted
        // references resolve through dialect folding. Oracle duplicate/
        // expression-derived names stay as-is — resolution errors on
        // ambiguity naturally, matching Oracle.
        let mut scope = Scope::default();
        for column in planned.exec.schema() {
            scope.columns.push(ScopeColumn::new(
                normalize_derived_column_name(&column.name, ctx.config.dialect),
                qualifier.clone(),
                column.data_type.clone(),
                false,
            ));
        }
        return Ok(PlannedRelation {
            exec: planned.exec,
            scope,
            filter: None,
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
        });
    }

    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = factor
    else {
        return Err(DbError::Unsupported(format!(
            "unsupported FROM factor `{factor}`"
        )));
    };
    if args.is_some() || !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty()
    {
        return Err(DbError::Unsupported(
            "table functions, hints, and partition selection are not supported".into(),
        ));
    }
    let parts = object_name_parts(name, ctx.config)?;
    let (schema, table_name) = resolve_schema_name(&parts, ctx.config);
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, ctx.config.dialect))
        .unwrap_or_else(|| table_name.clone());
    // `owns_selection` and `needs_rownum` are independent concerns (D3.2):
    // scan ownership of the whole selection exists because ROWNUM numbering
    // must observe rows before any filter, while ROWNUM itself is Oracle-only
    // syntax. MySQL scans therefore use ordinary pushdown even for simple
    // tables, and WHERE still applies exactly once either way.
    let extracted_selection = if mode.owns_selection {
        None
    } else {
        selection.and_then(|expr| extract_scan_pushdown(expr, &qualifier, ctx.config.dialect))
    };
    let scan_selection = if mode.owns_selection {
        selection
    } else {
        extracted_selection.as_ref()
    };

    if let Some(table) = ctx.catalog.table(&schema, &table_name) {
        let mut scope = table.scope(Some(qualifier.clone()));
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let scan_bound = scan_selection
            .map(|expr| bind_preserving(binder, expr, &scope))
            .transpose()?;
        // Correctness rule (D3.2): extraction splits the selection for
        // physical access only. The logical filter is always the whole
        // original selection, dropped only when the scan provably enforces
        // every row visibility decision in it — otherwise rows filtering
        // depends on which conjuncts extraction happened to understand.
        // The whole logical selection can only bind in this per-table scope
        // when the query is a single-table scan — joined queries reference
        // columns of sibling factors, which this scope cannot resolve. Join
        // mode therefore keeps the extraction piece as the scan-local filter
        // and lets the post-join filter apply the whole selection (D3.2).
        let bound_filter = if mode.owns_selection {
            scan_bound.clone()
        } else if mode.whole_selection_in_scope {
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_bound.clone()
        };
        let scan_predicate = scan_bound.as_ref();
        let partition_list = crate::rowstore::partitions_for_scan_controlled(
            ctx.txn,
            ctx.catalog,
            &table,
            scan_predicate,
            ctx.instr.as_deref(),
        )?;
        if let Some(trace) = ctx.partition_trace {
            let total_partitions = if table.partition.is_some() {
                scan_partitions_visible(ctx.txn, ctx.catalog, table.id)?.len()
            } else {
                1
            };
            trace
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(PartitionScanTrace {
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                    selected_partition_ids: partition_list
                        .iter()
                        .map(|partition| partition.id)
                        .collect(),
                    selected_partition_names: partition_list
                        .iter()
                        .map(|partition| partition.name.clone())
                        .collect(),
                    selected_partitions: partition_list.len(),
                    total_partitions,
                });
        }
        let needed_columns = needed_columns_for_table(&table, &qualifier, column_usage);
        let mut lazy_scan = None;
        // Lazy streaming scan (P3.3/E5): rows pull through the storage
        // visitor in bounded chunks for EVERY table input — join outer sides
        // included. Planning never produces user rows; short-circuiting
        // downstream operators (LIMIT, ROWNUM, early cursor close) never
        // touch the remainder of the range. The scan reverses only when the
        // query's ORDER BY is all-DESC and ROWNUM numbering cannot observe
        // production order (P3.1.3) — elimination re-validates the match
        // after binding, so a wrong hint degrades to the ordinary sort.
        if !ctx.explain_only {
            let reverse = mode.desc_order_hint;
            lazy_scan = Some(crate::rowstore::LazyScan::with_direction(
                std::sync::Arc::clone(ctx.frozen),
                std::sync::Arc::clone(&table),
                partition_list.clone(),
                scan_predicate,
                needed_columns.clone(),
                ctx.instr.clone(),
                reverse,
            ));
        }
        let mut scan_schema = scope.column_meta(true);
        if mode.needs_rownum {
            // ROWNUM is a logical scope entry at this stage; the numbering
            // operator is inserted only after non-ROWNUM filters have run.
            scan_schema.pop();
        }
        // The residual may be dropped only when the scan provably enforces
        // the whole logical filter — which requires the scan to own that
        // entire selection physically. In the extraction path the scan uses
        // only the pushed conjuncts for access decisions, so non-extracted
        // conjuncts would silently lose row visibility if the remainder were
        // dropped: correctness requires re-evaluation (D3.2).
        let residual_filter = match bound_filter {
            Some(predicate)
                if mode.owns_selection
                    && crate::rowstore::scan_exactly_enforces(
                        &predicate,
                        &table,
                        ctx.instr.as_deref(),
                    ) =>
            {
                None
            }
            other => other,
        };
        let has_lazy_scan = lazy_scan.is_some();
        let row_order_access = lazy_scan
            .as_ref()
            .is_some_and(|scan| scan.produces_row_order());
        let scan_desc = lazy_scan.as_ref().is_some_and(|scan| scan.is_desc());
        // The ordering proof is about physical row arrival order, which is
        // identical whether the scan streams lazily or materialized eagerly
        // — join outer sides are eager by design, so the proof recomputes
        // the same deterministic access decision here when no lazy scan
        // exists. force_base controls alter the decision, so they feed the
        // recomputation exactly as the scan consumed them.
        let pk_order_proof = lazy_scan
            .as_ref()
            .and_then(|scan| scan.equality_pk_ordering())
            .or_else(|| {
                let force_base = ctx
                    .instr
                    .as_ref()
                    .is_some_and(|instr| instr.controls.force_base_scan);
                let access =
                    crate::rowstore::decide_access(&table, scan_predicate, force_base);
                crate::rowstore::equality_pk_ordering_of(&access, &table)
            });
        let exec: Box<dyn Executor + '_> = if let Some(scan) = lazy_scan {
            Box::new(crate::rowstore::ScanExec::new(
                scan,
                scan_schema,
                ctx.cancel.clone(),
            ))
        } else {
            // explain_only: planning produces no rows, ever.
            Box::new(VecExec::new(scan_schema, Vec::new()))
        };
        // Ordering claim (P3.3): a lazy scan over exactly one partition in
        // row order yields rows ascending by physical key — the primary-key
        // columns in key order — so a matching ORDER BY needs no blocking
        // sort. Index scans produce index order, not row order, and point
        // lookups are trivially ordered; multi-partition scans concatenate
        // independent orderings and cannot claim one.
        // The claim requires the scan to physically produce row-key order:
        // row-range and point scans do; secondary-index scans produce index
        // order (key columns major, pk suffix minor), which coincides with
        // row order only by accident and must never eliminate a sort.
        // Merge/sort ordering claim sources: a row-order scan physically
        // yields ascending pk order, and a single-column index scan over
        // exactly one equality class yields ascending pk-suffix order
        // (J3 proof in rowstore). Both are unique orderings over the same
        // primary-key columns, so the same claim shape serves sort
        // elimination and merge ordering proofs. Reverse scans claim their
        // descending order honestly in the same tuple: sort elimination
        // matches directions exactly, and merge proofs reject descending
        // claims explicitly, so neither consumer can be misled.
        // The claim needs a scan whose rows physically arrive in access
        // order: lazy scans stream in order, eager full-range scans
        // materialize in the same order — but keyed join-lookup probes
        // gather rows per outer key and never claim. Row-order lazy scans
        // keep the historical claim path; the pk-suffix equality proof
        // extends it to both lazy and eager index scans.
        let arrives_in_access_order = has_lazy_scan || pk_order_proof.is_some();
        let scan_ordering = if arrives_in_access_order
            && (row_order_access || pk_order_proof.is_some())
            && partition_list.len() == 1
            && !table.primary_key.is_empty()
            && table
                .primary_key
                .iter()
                .all(|position| !table.columns[*position].nullable)
        {
            Some((table.primary_key.clone(), scan_desc))
        } else {
            None
        };
        // Enforcement facts (J4): when the extraction pushed exactly one
        // conjunct into this scan and the scan's access path enforces it
        // exactly, every row the scan yields satisfies it — the post-join
        // filter may drop it. Only the single-conjunct exact shape is
        // tracked; anything richer stays conservatively filtered above.
        let enforced_conjuncts = match extracted_selection.as_ref() {
            Some(extracted) if !mode.owns_selection => {
                let mut conjuncts = Vec::new();
                collect_ast_conjuncts(extracted, &mut conjuncts);
                let exactly_enforced = conjuncts.len() == 1
                    && scan_predicate.is_some_and(|predicate| {
                        crate::rowstore::scan_exactly_enforces(
                            predicate,
                            &table,
                            ctx.instr.as_deref(),
                        )
                    });
                if exactly_enforced {
                    conjuncts.into_iter().cloned().collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        return Ok(PlannedRelation {
            exec,
            scope,
            filter: residual_filter,
            enforced_conjuncts,
            scan_ordering,
        });
    }

    if let Some(view) = ctx.catalog.view(&schema, &table_name) {
        let key = (schema.clone(), table_name.clone());
        if ctx.view_path.contains(&key) {
            return Err(DbError::InvalidObject(format!(
                "recursive view reference {}",
                view.qualified_name()
            )));
        }
        // The stored query text re-parses under the view's own creation
        // context (D3.5): dialect preprocessing, builtin resolution and
        // schema resolution inside the view never depend on the caller's
        // session language.
        let view_config = view.creation.binding_config();
        let parsed = crate::parser::parse_statement(&view.query_sql, view_config.dialect)
            .map_err(|error| invalid_view_error(&view, error))?;
        let sqlparser::ast::Statement::Query(query) = parsed.statement else {
            return Err(DbError::InvalidObject(format!(
                "view {} does not contain a SELECT query",
                view.qualified_name()
            )));
        };
        let mut view_path = ctx.view_path.to_vec();
        view_path.push(key);
        let child_ctx = ReadContext {
            txn: ctx.txn,
            frozen: ctx.frozen,
            catalog: ctx.catalog,
            config: &view_config,
            binds: ctx.binds,
            layout: &parsed.bind_layout,
            partition_trace: ctx.partition_trace,
            explain_only: ctx.explain_only,
            view_path: &view_path,
            instr: ctx.instr.clone(),
            cancel: ctx.cancel.clone(),
            subquery_outer: None,
            outer_used_out: None,
            storage: ctx.storage.clone(),
            catalog_pin: ctx.catalog_pin.clone(),
        };
        let planned =
            plan_query(&query, &child_ctx).map_err(|error| invalid_view_error(&view, error))?;
        if planned.deferred.is_some() {
            return Err(DbError::Unsupported(
                "sequence references are not supported in view definitions".into(),
            ));
        }
        let exec = planned.exec;
        validate_view_runtime_shape(&view, exec.schema())?;

        let mut scope = view.scope(Some(qualifier));
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = if mode.owns_selection {
            scan_selection
                .map(|expr| binder.bind(expr, &scope))
                .transpose()?
        } else if mode.whole_selection_in_scope {
            // Logical filter is the whole selection; extraction-fed scan
            // pieces are physical-only here too.
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_selection
                .map(|expr| binder.clone().bind(expr, &scope))
                .transpose()?
        };
        return Ok(PlannedRelation {
            exec,
            scope,
            filter: bound_filter,
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
        });
    }

    // System relations resolve through the session dialect's provider
    // (architecture invariant 1). Every naming rule — Oracle's PUBLIC
    // synonym fallback and SYS ownership, MySQL's information_schema
    // qualification — lives inside the provider modules; the planner only
    // knows the framework contract, so no dictionary relation names or
    // vendor-specific lookup logic exist here. Reaching this fallback means
    // no user object shadowed the name.
    if let Some(resolved) = crate::sysrel::resolve(ctx.config.dialect, &parts, ctx.config) {
        let columns = resolved.relation.columns();
        let mut scope = Scope {
            columns: columns
                .iter()
                .map(|column| {
                    ScopeColumn::new(
                        column.name.clone(),
                        Some(qualifier.clone()),
                        column.data_type.clone(),
                        false,
                    )
                })
                .collect(),
        };
        if mode.needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = if mode.owns_selection {
            scan_selection
                .map(|expr| binder.bind(expr, &scope))
                .transpose()?
        } else if mode.whole_selection_in_scope {
            selection
                .map(|expr| bind_preserving(binder, expr, &scope))
                .transpose()?
        } else {
            scan_selection
                .map(|expr| binder.clone().bind(expr, &scope))
                .transpose()?
        };
        // Scan initiation happens at plan time, which is statement start —
        // the same frozen read position execution would see. Rows stream
        // through the ordinary executor interface, so cancellation and
        // budgets apply exactly as for storage scans. Projection pushdown
        // is not yet computed by the planner for any scan; the framework
        // contract carries it for when column-usage analysis lands here.
        let scan_ctx = crate::sysrel::ScanContext {
            catalog: ctx.catalog,
            txn: ctx.txn,
            session: ctx.config,
        };
        let rows = resolved.relation.scan(&scan_ctx, None)?;
        let exec: Box<dyn Executor> =
            Box::new(crate::sysrel::SystemRelationExec::new(columns, rows));
        return Ok(PlannedRelation {
            exec,
            scope,
            filter: bound_filter,
            enforced_conjuncts: Vec::new(),
            scan_ordering: None,
        });
    }

    Err(DbError::TableNotFound(format!("{schema}.{table_name}")))
}

pub fn object_name_parts(
    name: &ObjectName,
    config: &SessionConfig,
) -> Result<Vec<String>, DbError> {
    object_name_parts_for_dialect(name, config.dialect)
}

pub fn object_name_parts_for_dialect(
    name: &ObjectName,
    dialect: crate::Dialect,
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

fn expand_projection(
    projection: &[SelectItem],
    scope: &Scope,
    binder: &mut Binder<'_>,
) -> Result<Vec<(BoundExpr, String)>, DbError> {
    let mut out = Vec::new();
    for item in projection {
        match item {
            SelectItem::Wildcard(_) => {
                for (index, column) in scope.columns.iter().enumerate() {
                    if column.hidden {
                        continue;
                    }
                    out.push((
                        BoundExpr::Column {
                            index,
                            data_type: column.data_type.clone(),
                        },
                        column.name.clone(),
                    ));
                }
            }
            SelectItem::QualifiedWildcard(kind, _) => {
                let qualifier = match kind {
                    SelectItemQualifiedWildcardKind::ObjectName(object) => {
                        object_name_parts_for_dialect(object, binder.dialect())?
                            .last()
                            .cloned()
                            .unwrap_or_default()
                    }
                    SelectItemQualifiedWildcardKind::Expr(_) => {
                        return Err(DbError::Unsupported(
                            "expression qualified wildcards are not supported".into(),
                        ));
                    }
                };
                let mut matched = false;
                for (index, column) in scope.columns.iter().enumerate() {
                    if column.hidden || column.qualifier.as_deref() != Some(qualifier.as_str()) {
                        continue;
                    }
                    matched = true;
                    out.push((
                        BoundExpr::Column {
                            index,
                            data_type: column.data_type.clone(),
                        },
                        column.name.clone(),
                    ));
                }
                if !matched {
                    return Err(DbError::TableNotFound(format!(
                        "wildcard qualifier `{qualifier}`"
                    )));
                }
            }
            SelectItem::UnnamedExpr(expr) => {
                let name = infer_expression_name(expr, binder.dialect());
                out.push((binder.bind(expr, scope)?, name));
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let name = normalize_ident(alias, binder.dialect());
                out.push((binder.bind(expr, scope)?, name));
            }
            SelectItem::ExprWithAliases { .. } => {
                return Err(DbError::Unsupported(
                    "multi-column expression aliases are not supported".into(),
                ));
            }
        }
    }
    if out.is_empty() {
        return Err(DbError::Syntax("SELECT projection is empty".into()));
    }
    Ok(out)
}

fn infer_expression_name(expr: &Expr, dialect: crate::Dialect) -> String {
    match expr {
        Expr::Identifier(ident) => normalize_ident(ident, dialect),
        Expr::CompoundIdentifier(parts) => parts
            .last()
            .map(|part| normalize_ident(part, dialect))
            .unwrap_or_else(|| "EXPR".into()),
        other => fold_unquoted(&other.to_string(), dialect),
    }
}

fn scope_from_meta(meta: &[ColumnMeta]) -> Scope {
    Scope {
        columns: meta
            .iter()
            .map(|column| {
                ScopeColumn::new(column.name.clone(), None, column.data_type.clone(), false)
            })
            .collect(),
    }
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
/// the pre-projection rows plus the deferred projection for the async caller;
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

/// Resolve an ORDER BY key expression to the scan column position it reads,
/// or `None` when it is not a bare column reference. Output-scope positions
/// resolve through the projection when the projection entry is itself a bare
/// input column; positions in the input-carry region map back by subtracting
/// the output width.
fn resolve_scan_position(
    expr: &BoundExpr,
    projection: &[BoundExpr],
    output_width: usize,
) -> Option<usize> {
    let BoundExpr::Column { index, .. } = expr else {
        return None;
    };
    if *index < output_width {
        if index < &projection.len() {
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
    // Input-carry region: positions after the user-visible projection are
    // input columns in scope order.
    Some(index - output_width)
}
