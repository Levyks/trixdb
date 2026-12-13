p = 'crates/trixdb-sql/src/planner.rs'
s = open(p, encoding='utf-8').read()

# ---------- 1. PlannedQuery/DeferredProjection types + plan_query return type ----------
old = '''pub fn plan_query(query: &Query, ctx: &ReadContext<'_>) -> Result<Box<dyn Executor>, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect);
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) fn plan_query_with_column_usage(
    query: &Query,
    ctx: &ReadContext<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<Box<dyn Executor>, DbError> {'''
new = '''/// A sequence-carrying final projection evaluated after the synchronous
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

pub fn plan_query(query: &Query, ctx: &ReadContext<'_>) -> Result<PlannedQuery, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect);
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) fn plan_query_with_column_usage(
    query: &Query,
    ctx: &ReadContext<'_>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {'''
assert old in s, "plan_query sig"
s = s.replace(old, new, 1)

# ---------- 2. plan_select call gains allow_sequences=true at top level ----------
old = '''    let planned = plan_select(
        select,
        ctx,
        &mut binder,
        carry_input_for_order,
        column_usage,
    )?;
    let output_width = planned.output_schema.len();
    let mut exec = planned.exec;'''
new = '''    let planned = plan_select(
        select,
        ctx,
        &mut binder,
        carry_input_for_order,
        column_usage,
        true,
    )?;
    let output_width = planned.output_schema.len();
    let mut exec = planned.exec;
    let deferred_exprs = planned.deferred_projection.as_ref();'''
assert old in s, "top plan_select call"
s = s.replace(old, new, 1)

# ---------- 3. ORDER BY handling: substitution in deferred mode ----------
old = '''        if !expressions.is_empty() {
            let output_scope = scope_from_meta(&planned.output_schema);
            let mut keys = Vec::with_capacity(expressions.len());
            for order in expressions {
                let expr = bind_order_expr(
                    order_expr_as_usize(&order.expr, output_width),
                    &order.expr,
                    &mut binder,
                    &output_scope,
                    (carry_input_for_order && !planned.distinct).then_some(&planned.input_scope),
                )?;
                keys.push(SortKey {
                    expr,
                    desc: order.options.asc == Some(false),
                    nulls_first: order.options.nulls_first,
                });
            }
            exec = Box::new(SortExec::new(exec, keys));
        }
    }'''
new = '''        if !expressions.is_empty() {
            let output_scope = scope_from_meta(&planned.output_schema);
            let mut keys = Vec::with_capacity(expressions.len());
            for order in expressions {
                let bound = bind_order_expr(
                    order_expr_as_usize(&order.expr, output_width),
                    &order.expr,
                    &mut binder,
                    &output_scope,
                    (carry_input_for_order && !planned.distinct).then_some(&planned.input_scope),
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
                keys.push(SortKey {
                    expr,
                    desc: order.options.asc == Some(false),
                    nulls_first: order.options.nulls_first,
                });
            }
            exec = Box::new(SortExec::new(exec, keys));
        }
    }'''
assert old in s, "order by"
s = s.replace(old, new, 1)

# ---------- 4. strip-exec skip in deferred mode + final return ----------
old = '''    if carry_input_for_order {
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
    Ok(exec)
}'''
new = '''    if carry_input_for_order && deferred_exprs.is_none() {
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
        other => map_bound_children(other, |child| rebase_order_key(child, projection, output_width)),
    }
}

/// Rewrite children of a bound expression with a recursive transform,
/// preserving node structure. Shared by ORDER BY rebasing; sequence
/// references have no children and pass through unchanged.
fn map_bound_children(
    expr: BoundExpr,
    transform: impl Fn(BoundExpr) -> Result<BoundExpr, DbError> + Copy,
) -> Result<BoundExpr, DbError> {
    let t = transform;
    Ok(match expr {
        BoundExpr::Literal(_) | BoundExpr::Column { .. } | BoundExpr::SequenceRef { .. }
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
    catalog: &Catalog,
) -> Result<Vec<BoundExpr>, DbError> {
    exprs
        .into_iter()
        .map(|expr| {
            map_bound_children(expr, |node| match node {
                BoundExpr::SequenceRef {
                    sequence_id: None,
                    schema,
                    name,
                    op,
                } => {
                    let sequence = catalog.sequence(&schema, &name).ok_or_else(|| {
                        DbError::TableNotFound(format!("sequence {schema}.{name}"))
                    })?;
                    Ok(BoundExpr::SequenceRef {
                        sequence_id: Some(sequence.id),
                        schema,
                        name,
                        op,
                    })
                }
                other => Ok(other),
            })
        })
        .collect()
}'''
assert old in s, "return restructure"
s = s.replace(old, new, 1)

# hmm — map_bound_children only rewrites ONE level for resolve since transform is
# applied to children but recursion is driven inside; the transform recursion is
# complete because map_bound_children applies t to every child recursively? No —
# it applies t once per child, not transitively. Fix: make the resolve transform
# recursive by having t itself recurse. Patch below in separate step.
open(p, 'w', encoding='utf-8').write(s)
print('planner stage 1 written')
