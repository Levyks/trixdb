p = 'crates/trixdb-sql/src/planner.rs'
s = open(p, encoding='utf-8').read()

# 1. plan_table_factor: split with_rownum into owns_selection + needs_rownum
old = '''fn plan_table_factor(
    factor: &TableFactor,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    with_rownum: bool,
    column_usage: &QueryColumnUsage,
    scan_directives: TableScanDirectives,
) -> Result<PlannedRelation, DbError> {'''
new = '''fn plan_table_factor(
    factor: &TableFactor,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    owns_selection: bool,
    needs_rownum: bool,
    column_usage: &QueryColumnUsage,
    scan_directives: TableScanDirectives,
) -> Result<PlannedRelation, DbError> {'''
assert old in s, "sig"
s = s.replace(old, new, 1)

old = '''    let extracted_selection = if with_rownum {
        None
    } else {
        selection.and_then(|expr| extract_scan_pushdown(expr, &qualifier, ctx.config.dialect))
    };
    let scan_selection = if with_rownum {
        selection
    } else {
        extracted_selection.as_ref()
    };'''
new = '''    // `owns_selection` and `needs_rownum` are independent concerns (D3.2):
    // scan ownership of the whole selection exists because ROWNUM numbering
    // must observe rows before any filter, while ROWNUM itself is Oracle-only
    // syntax. MySQL scans therefore use ordinary pushdown even for simple
    // tables, and WHERE still applies exactly once either way.
    let extracted_selection = if owns_selection {
        None
    } else {
        selection.and_then(|expr| extract_scan_pushdown(expr, &qualifier, ctx.config.dialect))
    };
    let scan_selection = if owns_selection {
        selection
    } else {
        extracted_selection.as_ref()
    };'''
assert old in s, "selection split"
s = s.replace(old, new, 1)

# the two remaining uses inside plan_table_factor: scope injection + binder + scan_schema pop
old = '''        let mut scope = table.scope(Some(qualifier.clone()));
        if with_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = scan_selection
            .map(|expr| {
                if with_rownum {
                    binder.bind(expr, &scope)
                } else {
                    binder.clone().bind(expr, &scope)
                }
            })
            .transpose()?;'''
new = '''        let mut scope = table.scope(Some(qualifier.clone()));
        if needs_rownum {
            scope
                .columns
                .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        }
        let bound_filter = scan_selection
            .map(|expr| {
                if owns_selection {
                    binder.bind(expr, &scope)
                } else {
                    binder.clone().bind(expr, &scope)
                }
            })
            .transpose()?;'''
assert old in s, "scope inject"
s = s.replace(old, new, 1)

old = '''        let mut scan_schema = scope.column_meta(true);
        if with_rownum {
            // ROWNUM is a logical scope entry at this stage; the numbering
            // operator is inserted only after non-ROWNUM filters have run.
            scan_schema.pop();
        }'''
new = '''        let mut scan_schema = scope.column_meta(true);
        if needs_rownum {
            // ROWNUM is a logical scope entry at this stage; the numbering
            // operator is inserted only after non-ROWNUM filters have run.
            scan_schema.pop();
        }'''
assert old in s, "scan schema"
s = s.replace(old, new, 1)

# 2. call sites — plan_table_with_joins passes through; signature gains needs_rownum
old = '''fn plan_table_with_joins(
    table: &sqlparser::ast::TableWithJoins,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    simple_with_rownum: bool,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedRelation, DbError> {'''
new = '''fn plan_table_with_joins(
    table: &sqlparser::ast::TableWithJoins,
    ctx: &ReadContext<'_>,
    binder: &mut Binder<'_>,
    selection: Option<&Expr>,
    simple_owns_selection: bool,
    simple_needs_rownum: bool,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedRelation, DbError> {'''
assert old in s, "twj sig"
s = s.replace(old, new, 1)

old = '''    let mut left = plan_table_factor(
        &table.relation,
        ctx,
        binder,
        scan_selection,
        simple_with_rownum,
        column_usage,
        TableScanDirectives {
            preserve_rows: !table.joins.is_empty(),
            lookup: None,
        },
    )?;'''
new = '''    let mut left = plan_table_factor(
        &table.relation,
        ctx,
        binder,
        scan_selection,
        simple_owns_selection,
        simple_needs_rownum,
        column_usage,
        TableScanDirectives {
            preserve_rows: !table.joins.is_empty(),
            lookup: None,
        },
    )?;'''
assert old in s, "left call"
s = s.replace(old, new, 1)

# join relations: never own selection, never rownum
old = '''        let right = plan_table_factor(
            &join.relation,
            ctx,
            binder,
            scan_selection,
            false,
            column_usage,
            TableScanDirectives {
                preserve_rows: false,
                lookup,
            },
        )?;'''
new = '''        let right = plan_table_factor(
            &join.relation,
            ctx,
            binder,
            scan_selection,
            false,
            false,
            column_usage,
            TableScanDirectives {
                preserve_rows: false,
                lookup,
            },
        )?;'''
assert old in s, "right call"
s = s.replace(old, new, 1)

# 3. plan_select: dialect-aware derivation
old = '''    let simple_table = select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(select.from[0].relation, TableFactor::Table { .. });'''
new = '''    let simple_table = select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(select.from[0].relation, TableFactor::Table { .. });
    // ROWNUM is Oracle-only syntax (D3.2): numbering exists only for Oracle
    // simple-table scans and multi-table Oracle queries. Scan ownership of the
    // selection is the coupled Oracle behavior; MySQL always uses ordinary
    // pushdown, which applies WHERE exactly once through extraction plus the
    // residual filter.
    let oracle = matches!(ctx.config.dialect, crate::config::Dialect::Oracle);
    let simple_needs_rownum = simple_table && oracle;
    let simple_owns_selection = simple_table && oracle;'''
assert old in s, "plan_select derivation"
s = s.replace(old, new, 1)

# no-FROM rownum injection gated
old = '''    let mut relation = if select.from.is_empty() {
        let exec: Box<dyn Executor> =
            Box::new(VecExec::new(Vec::new(), vec![Row::new(Vec::new())]));
        let mut scope = Scope::default();
        scope
            .columns
            .push(ScopeColumn::new("ROWNUM", None, DataType::Int64, true));
        PlannedRelation {
            exec,
            scope,
            filter: None,
            materialized_rows: None,
        }
    } else {'''
new = '''    let mut relation = if select.from.is_empty() {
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
            materialized_rows: None,
        }
    } else {'''
assert old in s, "nofrom"
s = s.replace(old, new, 1)

# plan_table_with_joins call site
old = '''            let one = plan_table_with_joins(
                table_with_joins,
                ctx,
                binder,
                select.selection.as_ref(),
                simple_table,
                column_usage,
            )?;'''
new = '''            let one = plan_table_with_joins(
                table_with_joins,
                ctx,
                binder,
                select.selection.as_ref(),
                simple_owns_selection,
                simple_needs_rownum,
                column_usage,
            )?;'''
assert old in s, "twj call"
s = s.replace(old, new, 1)

# append_rownum gated to oracle
old = '''        let mut relation = planned.expect("from list checked non-empty");
        if !simple_table {
            relation = append_rownum(relation);
        }
        relation'''
new = '''        let mut relation = planned.expect("from list checked non-empty");
        if !simple_table && oracle {
            relation = append_rownum(relation);
        }
        relation'''
assert old in s, "append"
s = s.replace(old, new, 1)

open(p, 'w', encoding='utf-8').write(s)
print('rownum split written')
