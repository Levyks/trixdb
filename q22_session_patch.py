import re

p = 'crates/trixdb-sql/src/session.rs'
s = open(p, encoding='utf-8').read()

# 1. remove rewrite dispatch in execute
old = '''        let is_create_table = matches!(initially_parsed.statement, Statement::CreateTable(_));
        let is_create_view = matches!(initially_parsed.statement, Statement::CreateView(_));
        let is_explain = matches!(initially_parsed.statement, Statement::Explain { .. });
        let parsed = if is_create_table || is_create_view || is_explain {
            initially_parsed
        } else if let Some(rewritten) = self.rewrite_sequence_references(&statements[0]).await? {
            Arc::new(parse_statement(&rewritten, self.config.dialect)?)
        } else {
            initially_parsed
        };'''
new = '''        // Sequence pseudocolumn references no longer rewrite the SQL text:
        // they bind as typed references and allocate per row at the async
        // statement boundary (Q2.2).
        let parsed = initially_parsed;'''
assert old in s, "rewrite dispatch"
s = s.replace(old, new, 1)

# 2. main select path — deferred-aware collection
old = '''                let plan = if let Some(usage) = prepared_query.column_usage {
                    plan_query_with_column_usage(query, &ctx, usage)?
                } else {
                    plan_query(query, &ctx)?
                };
                let (schema, rows) = collect(plan)?;
                Ok((ExecResult::Rows(QueryResult::new(schema, rows)), Vec::new()))'''
new = '''                let planned = if let Some(usage) = prepared_query.column_usage {
                    plan_query_with_column_usage(query, &ctx, usage)?
                } else {
                    plan_query(query, &ctx)?
                };
                let (schema, rows) = if let Some(deferred) = &planned.deferred {
                    let (_, input_rows) = collect(planned.exec)?;
                    let rows = crate::seqproj::evaluate_deferred_projection(
                        &engine.inner.storage,
                        engine.inner.catalog.as_ref(),
                        deferred,
                        input_rows,
                        sequence_currval,
                    )
                    .await?;
                    (deferred.schema.clone(), rows)
                } else {
                    collect(planned.exec)?
                };
                Ok((ExecResult::Rows(QueryResult::new(schema, rows)), Vec::new()))'''
assert old in s, "select path"
s = s.replace(old, new, 1)

# 3. currval type migration — session struct field and execute_statement param
s = s.replace('sequence_currval: HashMap<(String, String), i64>,', 'sequence_currval: crate::seqproj::SequenceCurrval,')
s = s.replace('sequence_currval: HashMap::new(),', 'sequence_currval: crate::seqproj::SequenceCurrval::new(),')

open(p, 'w', encoding='utf-8').write(s)
print('session stage 1 done')
