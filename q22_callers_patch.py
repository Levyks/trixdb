p = 'crates/trixdb-sql/src/planner.rs'
s = open(p, encoding='utf-8').read()

# 1. normal PlannedSelect return
old = '''    Ok(PlannedSelect {
        exec: relation.exec,
        output_schema,
        input_scope,
        distinct: matches!(select.distinct, Some(Distinct::Distinct)),
    })
}'''
new = '''    Ok(PlannedSelect {
        exec: relation.exec,
        output_schema,
        input_scope,
        distinct: matches!(select.distinct, Some(Distinct::Distinct)),
        deferred_projection: None,
    })
}'''
assert old in s, "plannedselect ret"
s = s.replace(old, new, 1)

# 2. view path — views can never carry sequences (binder flag off in nested
# contexts), so a deferred projection here is an internal error.
old = '''        let exec =
            plan_query(&query, &child_ctx).map_err(|error| invalid_view_error(&view, error))?;
        validate_view_runtime_shape(&view, exec.schema())?;'''
new = '''        let planned =
            plan_query(&query, &child_ctx).map_err(|error| invalid_view_error(&view, error))?;
        if planned.deferred.is_some() {
            return Err(DbError::Unsupported(
                "sequence references are not supported in view definitions".into(),
            ));
        }
        let exec = planned.exec;
        validate_view_runtime_shape(&view, exec.schema())?;'''
assert old in s, "view path"
s = s.replace(old, new, 1)

# 3. collect_planned — keep sync for non-sequence queries, error otherwise;
# the sequence-aware INSERT SELECT path uses the async variant.
old = '''pub fn collect_planned(
    query: &Query,
    ctx: &ReadContext<'_>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    collect(plan_query(query, ctx)?)
}'''
new = '''pub fn collect_planned(
    query: &Query,
    ctx: &ReadContext<'_>,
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
pub fn collect_planned_maybe_deferred(
    query: &Query,
    ctx: &ReadContext<'_>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>, Option<crate::planner::DeferredProjection>), DbError> {
    let planned = plan_query(query, ctx)?;
    let schema = match &planned.deferred {
        Some(deferred) => deferred.schema.clone(),
        None => planned.exec.schema().to_vec(),
    };
    let (_, rows) = collect(planned.exec)?;
    Ok((schema, rows, planned.deferred))
}'''
assert old in s, "collect_planned"
s = s.replace(old, new, 1)

open(p, 'w', encoding='utf-8').write(s)

# 4. ddl.rs CTAS — explicit rejection
p = 'crates/trixdb-sql/src/ddl.rs'
s = open(p, encoding='utf-8').read()
old = '''        let executor = plan_query(&create.query, &ctx)?;
        executor.schema().to_vec()'''
new = '''        let planned = plan_query(&create.query, &ctx)?;
        if planned.deferred.is_some() {
            return Err(DbError::Unsupported(
                "sequence references are not supported in CREATE TABLE AS".into(),
            ));
        }
        planned.exec.schema().to_vec()'''
assert old in s, "ctas"
s = s.replace(old, new, 1)
# hmm — closure return type: the enclosing block returns Result; verify shape at compile
open(p, 'w', encoding='utf-8').write(s)
print('planner+ddl callers patched')
