p = 'crates/trixdb-sql/src/dml.rs'
s = open(p, encoding='utf-8').read()

# ---------- insert() caller: evaluate exprs per row ----------
old = '''    let target_columns = insert_target_columns(&table, insert, config)?;
    let rows = insert_input_rows(
        txn,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
    )?;'''
new = '''    let target_columns = insert_target_columns(&table, insert, config)?;
    let input_rows = insert_input_rows(
        txn,
        storage,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
        sequence_currval,
    )
    .await?;
    // VALUES expressions evaluate here — once per row at the async boundary —
    // so sequence references allocate exactly once per inserted row in
    // first-use order (Q2.2). INSERT SELECT rows arrive already evaluated by
    // the deferred projection of their source query.
    let rows: Vec<Vec<InputCell>> = match input_rows {
        InsertInputRows::Values(rows) => rows,
        InsertInputRows::Exprs(rows) => {
            let empty_row = Row::new(Vec::new());
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let exprs: Vec<crate::expr::BoundExpr> = row
                    .iter()
                    .filter_map(|cell| match cell {
                        ValuesCell::Expr(expr) => Some(expr.clone()),
                        ValuesCell::Default => None,
                    })
                    .collect();
                let materialized = crate::seqproj::allocate_for_row_exprs(
                    storage,
                    catalog,
                    &exprs,
                    sequence_currval,
                )
                .await?;
                let mut expr_iter = materialized.iter();
                let mut cells = Vec::with_capacity(row.len());
                for cell in &row {
                    match cell {
                        ValuesCell::Default => cells.push(InputCell::DefaultKeyword),
                        ValuesCell::Expr(_) => {
                            let expr = expr_iter.next().expect("one materialized per expr");
                            cells.push(InputCell::Supplied(expr.eval(&empty_row, None)?));
                        }
                    }
                }
                out.push(cells);
            }
            out
        }
    };'''
assert old in s, "insert caller"
s = s.replace(old, new, 1)

# hmm — zip pairing: materialized order must match expr order; filter_map order
# preserved and expr_iter aligns because allocate returns one per input expr.
# but `expr_iter` types: materialized is Vec<BoundExpr>, iter yields &BoundExpr — eval fine.

# ---------- prepare_insert_row input type already InputCell — unchanged ----------

# ---------- defaults: uniform sequence-aware evaluation ----------
old = '''            InputCell::Omitted | InputCell::DefaultKeyword => {
                if let Some(default_sql) = &column.default_sql {
                    let expr = parse_default_expr(default_sql, config)?;
                    let value = if let Some(value) = evaluate_direct_sequence_default(
                        storage,
                        catalog,
                        config,
                        &expr,
                        sequence_currval,
                    )
                    .await?
                    {
                        value
                    } else {
                        let mut binder =
                            Binder::new(&[], config, crate::params::BindLayout::empty());
                        binder
                            .bind(&expr, &crate::expr::Scope::default())?
                            .eval(&Row::new(Vec::new()), None)?
                    };
                    row[index] = coerce_value(value, &column.data_type)?;
                }
            }'''
new = '''            InputCell::Omitted | InputCell::DefaultKeyword => {
                if let Some(default_sql) = &column.default_sql {
                    let expr = parse_default_expr(default_sql, config)?;
                    let mut binder =
                        Binder::new(&[], config, crate::params::BindLayout::empty());
                    binder.allow_sequence_refs = true;
                    let bound = binder.bind(&expr, &crate::expr::Scope::default())?;
                    let bound = crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?;
                    let materialized = crate::seqproj::allocate_for_row_exprs(
                        storage,
                        catalog,
                        &bound,
                        sequence_currval,
                    )
                    .await?;
                    let value = materialized
                        .into_iter()
                        .next()
                        .expect("one in one out")
                        .eval(&Row::new(Vec::new()), None)?;
                    row[index] = coerce_value(value, &column.data_type)?;
                }
            }'''
assert old in s, "defaults"
s = s.replace(old, new, 1)

# ---------- delete evaluate_direct_sequence_default ----------
start = s.find('/// Evaluate a DDL-captured default that is exactly `seq.NEXTVAL` or')
if start > 0:
    # find end of the function — next top-level `fn ` after start or end of impl region
    fn_start = s.find('async fn evaluate_direct_sequence_default(', start)
    assert fn_start > 0, "fn start"
    # scan braces
    i = s.find('{', fn_start)
    depth = 0
    end = None
    while i < len(s):
        c = s[i]
        if c == '{':
            depth += 1
        elif c == '}':
            depth -= 1
            if depth == 0:
                end = i + 1
                break
        i += 1
    assert end, "fn end"
    # include trailing blank line
    while end < len(s) and s[end] == '\n':
        end += 1
    s = s[:start] + s[end:]
    print('direct sequence default deleted')
else:
    print('WARN: default evaluator comment not found')

# ---------- update: allocate per row for assignment exprs ----------
old = '''    let (table, scope) = single_write_table(&update.table, catalog, config)?;
    let mut binder = Binder::new(binds, config, layout);
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = object_name_parts(object, config)?;
        let name = parts.last().cloned().unwrap_or_default();
        let column_idx = table
            .column_index(&name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        let expr = binder.bind(&assignment.value, &scope)?;
        assignments.push((column_idx, expr));
    }
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;'''
new = '''    let (table, scope) = single_write_table(&update.table, catalog, config)?;
    let mut binder = Binder::new(binds, config, layout);
    binder.allow_sequence_refs = true;
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = object_name_parts(object, config)?;
        let name = parts.last().cloned().unwrap_or_default();
        let column_idx = table
            .column_index(&name)
            .filter(|index| !table.columns[*index].hidden)
            .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
        let expr = binder.bind(&assignment.value, &scope)?;
        assignments.push((column_idx, expr));
    }
    binder.allow_sequence_refs = false;
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    // Resolve sequence identities in assignment values once per statement.
    let assignments = assignments
        .into_iter()
        .map(|(column_idx, expr)| {
            Ok::<(usize, crate::expr::BoundExpr), DbError>((
                column_idx,
                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out"),
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;'''
assert old in s, "update binding"
s = s.replace(old, new, 1)

# update row loop: allocate+materialize per row
old = '''        let mut new_values = located.values.clone();
        for (column_idx, expr) in &assignments {
            let value = expr.eval(&original, None)?;
            new_values[*column_idx] = coerce_value(value, &table.columns[*column_idx].data_type)?;
        }'''
new = '''        let mut new_values = located.values.clone();
        let exprs: Vec<crate::expr::BoundExpr> =
            assignments.iter().map(|(_, expr)| expr.clone()).collect();
        let materialized = crate::seqproj::allocate_for_row_exprs(
            storage,
            catalog,
            &exprs,
            sequence_currval,
        )
        .await?;
        for ((column_idx, _), expr) in assignments.iter().zip(&materialized) {
            let value = expr.eval(&original, None)?;
            new_values[*column_idx] = coerce_value(value, &table.columns[*column_idx].data_type)?;
        }'''
assert old in s, "update loop"
s = s.replace(old, new, 1)

# ---------- update fn signature: needs sequence_currval param ----------
open(p, 'w', encoding='utf-8').write(s)
print('dml stage 2 done')
