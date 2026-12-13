p = 'crates/trixdb-sql/src/planner.rs'
s = open(p, encoding='utf-8').read()

# fix resolve recursion: proper transitive rewrite
old = '''fn resolve_sequence_identities(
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
new = '''fn resolve_sequence_identities(
    exprs: Vec<BoundExpr>,
    catalog: &Catalog,
) -> Result<Vec<BoundExpr>, DbError> {
    fn resolve(expr: BoundExpr, catalog: &Catalog) -> Result<BoundExpr, DbError> {
        match expr {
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
            other => map_bound_children(other, |child| resolve(child, catalog)),
        }
    }
    exprs.into_iter().map(|expr| resolve(expr, catalog)).collect()
}'''
assert old in s, "resolve fix"
s = s.replace(old, new, 1)

# ---- plan_select signature gains allow_sequences ----
old = '''fn plan_select(
    select: &Select,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    carry_input_for_order: bool,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedSelect, DbError> {'''
new = '''fn plan_select(
    select: &Select,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    carry_input_for_order: bool,
    column_usage: &QueryColumnUsage,
    allow_sequences: bool,
) -> Result<PlannedSelect, DbError> {'''
assert old in s, "plan_select sig"
s = s.replace(old, new, 1)

# scoped flag around expand_projection + deferred construction
old = '''    let raw_projection = expand_projection(&select.projection, &input_scope, binder)?;
    let mut output_exprs = Vec::with_capacity(raw_projection.len());
    let mut output_names = Vec::with_capacity(raw_projection.len());
    for (expr, name) in raw_projection {
        output_exprs.push(expr);
        output_names.push(name);
    }'''
new = '''    // Sequence pseudocolumn references may bind only in the outermost
    // projection of a top-level query (Q2.2). The flag is scoped exactly to
    // this expansion: predicates, grouping, ordering, joins and every nested
    // context keep rejecting them at bind time.
    binder.allow_sequence_refs = allow_sequences;
    let raw_projection = expand_projection(&select.projection, &input_scope, binder);
    binder.allow_sequence_refs = false;
    let raw_projection = raw_projection?;
    let mut output_exprs = Vec::with_capacity(raw_projection.len());
    let mut output_names = Vec::with_capacity(raw_projection.len());
    for (expr, name) in raw_projection {
        output_exprs.push(expr);
        output_names.push(name);
    }
    let projection_has_sequences = output_exprs.iter().any(crate::expr::contains_sequence_ref);'''
assert old in s, "projection binding"
s = s.replace(old, new, 1)

# reject grouped/distinct sequence contexts; skip physical projection when deferred
old = '''    let output_schema: Vec<ColumnMeta>;
    if has_aggregates {'''
new = '''    if projection_has_sequences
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
            distinct: false,
            deferred_projection: Some(output_exprs),
        });
    }
    if has_aggregates {'''
assert old in s, "deferred construction"
s = s.replace(old, new, 1)

# PlannedSelect struct field
old = '''struct PlannedSelect {
    exec: Box<dyn Executor>,
    /// User-visible projection schema, without internal ORDER BY carry columns.
    output_schema: Vec<ColumnMeta>,
    /// Pre-projection input row scope. In carried rows these values are
    /// positioned after all user-visible projection values.
    input_scope: Scope,
    distinct: bool,
}'''
new = '''struct PlannedSelect {
    exec: Box<dyn Executor>,
    /// User-visible projection schema, without internal ORDER BY carry columns.
    output_schema: Vec<ColumnMeta>,
    /// Pre-projection input row scope. In carried rows these values are
    /// positioned after all user-visible projection values.
    input_scope: Scope,
    distinct: bool,
    /// Sequence-carrying projection expressions over input-layout rows, when
    /// the outermost projection uses pseudocolumns. `exec` then yields input
    /// rows and no physical projection has been applied.
    deferred_projection: Option<Vec<BoundExpr>>,
}'''
assert old in s, "plannedselect struct"
s = s.replace(old, new, 1)

open(p, 'w', encoding='utf-8').write(s)
print('planner stage 2 written')
