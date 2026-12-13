p = 'crates/trixdb-sql/src/dml.rs'
s = open(p, encoding='utf-8').read()

# ---------- type migration ----------
s = s.replace('sequence_currval: &mut HashMap<(String, String), i64>,',
              'sequence_currval: &mut crate::seqproj::SequenceCurrval,')

# ---------- insert: input rows carry bound exprs for VALUES ----------
old = '''fn insert_input_rows(
    txn: &Transaction,
    catalog: &Catalog,
    config: &SessionConfig,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    insert: &Insert,
    width: usize,
) -> Result<Vec<Vec<InputCell>>, DbError> {'''
new = '''/// One cell of an INSERT VALUES row: either the DEFAULT keyword or a bound
/// value expression. Expressions stay unevaluated until the per-row async
/// boundary so sequence references allocate exactly once per row (Q2.2).
pub enum ValuesCell {
    Default,
    Expr(crate::expr::BoundExpr),
}

pub enum InsertInputRows {
    Exprs(Vec<Vec<ValuesCell>>),
    Values(Vec<Vec<InputCell>>),
}

#[allow(clippy::too_many_arguments)]
async fn insert_input_rows(
    txn: &Transaction,
    storage: &Storage,
    catalog: &Catalog,
    config: &SessionConfig,
    binds: &[Value],
    layout: &crate::params::BindLayout,
    insert: &Insert,
    width: usize,
    sequence_currval: &mut crate::seqproj::SequenceCurrval,
) -> Result<InsertInputRows, DbError> {'''
assert old in s, "input rows sig"
s = s.replace(old, new, 1)

# VALUES path: bind with sequences allowed, produce exprs
old = '''            let mut binder = Binder::new(binds, config, layout);
            let empty_scope = crate::expr::Scope::default();
            let empty_row = Row::new(Vec::new());
            let mut rows = Vec::with_capacity(values.rows.len());
            for row in &values.rows {
                if row.content.len() != width {
                    return Err(DbError::TypeMismatch(format!(
                        "INSERT row has {} values but target expects {width}",
                        row.content.len()
                    )));
                }
                let mut cells = Vec::with_capacity(width);
                for expr in &row.content {
                    // sqlparser surfaces the DEFAULT keyword as a bare
                    // identifier; in Oracle `DEFAULT` is reserved and can
                    // never be a column reference, so the keyword meaning is
                    // unambiguous in this scope-free position.
                    if let Expr::Identifier(ident) = expr
                        && ident.quote_style.is_none()
                        && ident.value.eq_ignore_ascii_case("DEFAULT")
                    {
                        cells.push(InputCell::DefaultKeyword);
                        continue;
                    }
                    cells.push(InputCell::Supplied(
                        binder.bind(expr, &empty_scope)?.eval(&empty_row, None)?,
                    ));
                }
                rows.push(cells);
            }
            Ok(rows)
        }'''
new = '''            let mut binder = Binder::new(binds, config, layout);
            binder.allow_sequence_refs = true;
            let empty_scope = crate::expr::Scope::default();
            let mut rows = Vec::with_capacity(values.rows.len());
            for row in &values.rows {
                if row.content.len() != width {
                    return Err(DbError::TypeMismatch(format!(
                        "INSERT row has {} values but target expects {width}",
                        row.content.len()
                    )));
                }
                let mut cells = Vec::with_capacity(width);
                for expr in &row.content {
                    // sqlparser surfaces the DEFAULT keyword as a bare
                    // identifier; in Oracle `DEFAULT` is reserved and can
                    // never be a column reference, so the keyword meaning is
                    // unambiguous in this scope-free position.
                    if let Expr::Identifier(ident) = expr
                        && ident.quote_style.is_none()
                        && ident.value.eq_ignore_ascii_case("DEFAULT")
                    {
                        cells.push(ValuesCell::Default);
                        continue;
                    }
                    cells.push(ValuesCell::Expr(binder.bind(expr, &empty_scope)?));
                }
                rows.push(cells);
            }
            // Resolve sequence catalog identities once per statement, not per
            // row.
            let rows = rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|cell| match cell {
                            ValuesCell::Default => Ok(ValuesCell::Default),
                            ValuesCell::Expr(expr) => Ok(ValuesCell::Expr(
                                crate::seqproj::resolve_dml_sequence_refs(vec![expr], catalog)?
                                    .into_iter()
                                    .next()
                                    .expect("one in one out"),
                            )),
                        })
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            Ok(InsertInputRows::Exprs(rows))
        }'''
assert old in s, "values path"
s = s.replace(old, new, 1)

# INSERT SELECT path: deferred-aware
old = '''            let (schema, rows) = collect_planned(source, &ctx)?;
            if schema.len() != width {
                return Err(DbError::TypeMismatch(format!(
                    "INSERT source has {} columns but target expects {width}",
                    schema.len()
                )));
            }
            Ok(rows
                .into_iter()
                .map(|row| row.values.into_iter().map(InputCell::Supplied).collect())
                .collect())
        }
    }
}'''
new = '''            let (schema, rows, deferred) = collect_planned_maybe_deferred(source, &ctx)?;
            if schema.len() != width {
                return Err(DbError::TypeMismatch(format!(
                    "INSERT source has {} columns but target expects {width}",
                    schema.len()
                )));
            }
            let rows = match deferred {
                Some(deferred) => crate::seqproj::evaluate_deferred_projection(
                    storage,
                    catalog,
                    &deferred,
                    rows,
                    sequence_currval,
                )
                .await?,
                None => rows,
            };
            Ok(InsertInputRows::Values(
                rows.into_iter()
                    .map(|row| row.values.into_iter().map(InputCell::Supplied).collect())
                    .collect(),
            ))
        }
    }
}'''
assert old in s, "select path"
s = s.replace(old, new, 1)
s = s.replace('use crate::planner::{ReadContext, collect_planned, object_name_parts, resolve_schema_name};',
              'use crate::planner::{ReadContext, collect_planned_maybe_deferred, object_name_parts, resolve_schema_name};', 1)

open(p, 'w', encoding='utf-8').write(s)
print('dml stage 1 done')
