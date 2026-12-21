//! MySQL result column headings and `FROM DUAL`.

use sqlparser::ast::{Expr, Statement};
use trixdb_core::sqltext::select_item_sources;
use crate::frontend::walk;

/// MySQL heads a result column with the text the client wrote: a column
/// reference keeps its spelling, an expression is its source text. The
/// engine's resolution keys are case-folded, so pin the written heading as an
/// alias (quoted, hence kept exactly).
pub fn pin_headings(statement: &mut Statement, sql: &str) {
    drop_from_dual(statement);
    match statement {
        Statement::Query(query) => pin_query_headings(query, select_item_sources(sql)),
        // A view or `CREATE TABLE ... AS` names its columns after the
        // headings of the query that defines it.
        Statement::CreateView(view) => {
            pin_query_headings(&mut view.query, select_item_sources(sql));
        }
        Statement::CreateTable(create) => {
            if let Some(query) = create.query.as_mut() {
                pin_query_headings(query, select_item_sources(sql));
            }
        }
        _ => {}
    }
}

fn pin_query_headings(query: &mut sqlparser::ast::Query, sources: Option<Vec<String>>) {
    pin_current_headings(query, sources);
    // Derived tables, CTEs and expression subqueries head their columns the
    // same way, from the text they hold (or their column names).
    use sqlparser::ast::{Query, VisitorMut};
    struct Nested;
    impl VisitorMut for Nested {
        type Break = ();
        fn pre_visit_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<()> {
            pin_current_headings(query, None);
            std::ops::ControlFlow::Continue(())
        }
    }
    let _ = walk::visit_mut(query, &mut Nested);
}

/// MySQL keeps result headings in utf8mb3 metadata, so characters outside the
/// BMP are shown as `?` even though the row value itself keeps the character.
fn heading_text(text: &str) -> String {
    text.chars()
        .map(|c| if (c as u32) > 0xFFFF { '?' } else { c })
        .collect()
}

/// Pin one query's own select-list headings. `sources` is the client text of
/// its select list when the query is the outer statement.
fn pin_current_headings(query: &mut sqlparser::ast::Query, sources: Option<Vec<String>>) {
    use sqlparser::ast::{Ident, Select, SelectItem, SetExpr};
    // A CTE's columns keep the spelling its body gave them.
    if let Some(with) = query.with.as_mut() {
        for cte in &mut with.cte_tables {
            pin_query_headings(&mut cte.query, None);
        }
    }
    let mut aliases: Vec<String> = Vec::new();
    let mut first = true;
    fn pin_select(
        select: &mut Select,
        sources: Option<&Vec<String>>,
        info_schema: bool,
        aliases: &mut Vec<String>,
        first_branch: bool,
    ) {
        let sources = sources.filter(|items| items.len() == select.projection.len());
        for (at, item) in select.projection.iter_mut().enumerate() {
            if let SelectItem::ExprWithAlias { alias, .. } = item {
                // The alias as written; `ORDER BY` below is respelled to match.
                // MySQL preserves the declared case whether or not the alias
                // was backtick-quoted, so pin it as an exact alias.
                alias.value = heading_text(&alias.value);
                if alias.quote_style != Some('"') {
                    if first_branch {
                        aliases.push(alias.value.clone());
                    }
                    alias.quote_style = Some('"');
                }
                continue;
            }
            let SelectItem::UnnamedExpr(expr) = item else {
                continue;
            };
            let heading = match expr {
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) if info_schema => continue,
                Expr::Identifier(ident) => ident.value.clone(),
                Expr::CompoundIdentifier(parts) => {
                    if parts
                        .first()
                        .is_some_and(|first| first.value.starts_with('@'))
                    {
                        sources
                            .as_ref()
                            .map(|items| strip_trailing_comment(&items[at]))
                            .filter(|source| !source.is_empty())
                            .unwrap_or_else(|| {
                                parts
                                    .iter()
                                    .map(|part| part.value.clone())
                                    .collect::<Vec<_>>()
                                    .join(".")
                            })
                    } else {
                        match parts.last() {
                            Some(last) => last.value.clone(),
                            None => continue,
                        }
                    }
                }
                // A string literal heads its column with its own text.
                Expr::Value(literal)
                    if matches!(
                        &literal.value,
                        sqlparser::ast::Value::SingleQuotedString(_)
                            | sqlparser::ast::Value::DoubleQuotedString(_)
                    ) =>
                {
                    match &literal.value {
                        sqlparser::ast::Value::SingleQuotedString(text)
                        | sqlparser::ast::Value::DoubleQuotedString(text) => text.clone(),
                        _ => continue,
                    }
                }
                // An introducer before a string literal is not part of the heading.
                Expr::Function(func)
                    if func.name.0.len() == 1
                        && func.name.to_string()
                            == format!("{}INTRODUCED", crate::dialect::mysql::lexical::FORM) =>
                {
                    let sqlparser::ast::FunctionArguments::List(list) = &func.args else {
                        continue;
                    };
                    let Some(sqlparser::ast::FunctionArg::Unnamed(
                        sqlparser::ast::FunctionArgExpr::Expr(Expr::Value(literal)),
                    )) = list.args.get(1)
                    else {
                        continue;
                    };
                    match &literal.value {
                        sqlparser::ast::Value::SingleQuotedString(text)
                        | sqlparser::ast::Value::DoubleQuotedString(text) => text.clone(),
                        _ => continue,
                    }
                }
                _ => match sources
                    .as_ref()
                    .map(|items| strip_trailing_comment(&items[at]))
                {
                    Some(source) if !source.is_empty() => source,
                    _ => continue,
                },
            };
            let heading = heading_text(&heading);
            if first_branch {
                aliases.push(heading.clone());
            }
            *item = SelectItem::ExprWithAlias {
                expr: expr.clone(),
                alias: Ident::with_quote('"', heading),
            };
        }
    }
    fn pin_set(
        body: &mut SetExpr,
        sources: Option<&Vec<String>>,
        first: &mut bool,
        aliases: &mut Vec<String>,
    ) {
        match body {
            SetExpr::Select(select) => {
                let info_schema = select.from.iter().any(|from| {
                    std::iter::once(&from.relation)
                        .chain(from.joins.iter().map(|join| &join.relation))
                        .any(|relation| {
                            matches!(relation, sqlparser::ast::TableFactor::Table { name, .. }
                                if name.0.len() == 2
                                    && name.0[0].to_string().eq_ignore_ascii_case("information_schema"))
                        })
                });
                let own_sources = if *first { sources } else { None };
                let first_branch = *first;
                pin_select(select, own_sources, info_schema, aliases, first_branch);
                *first = false;
            }
            SetExpr::SetOperation { left, right, .. } => {
                pin_set(left, sources, first, aliases);
                pin_set(right, None, first, aliases);
            }
            SetExpr::Query(inner) => {
                let own = if *first { sources.cloned() } else { None };
                pin_current_headings(inner, own);
                *first = false;
            }
            _ => {}
        }
    }
    let body = query.body.as_mut();
    pin_set(body, sources.as_ref(), &mut first, &mut aliases);
    // `ORDER BY alias` names the alias whatever its case.
    if let Some(order_by) = query.order_by.as_mut()
        && let sqlparser::ast::OrderByKind::Expressions(exprs) = &mut order_by.kind
    {
        for order in exprs {
            if let Expr::Identifier(ident) = &mut order.expr
                && ident.quote_style.is_none()
                && let Some(alias) = aliases
                    .iter()
                    .find(|a| a.eq_ignore_ascii_case(&ident.value))
            {
                *ident = Ident::with_quote('"', alias.clone());
            }
        }
    }
}

/// The heading text of a select item without a trailing `-- ...` or
/// `/* ... */` comment.
fn strip_trailing_comment(item: &str) -> String {
    let bytes = item.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if bytes[i] == b'\\' && quote != b'`' {
                        2
                    } else {
                        1
                    };
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-')
                && bytes
                    .get(i + 2)
                    .is_none_or(|b| b.is_ascii_whitespace() || b.is_ascii_control()) =>
            {
                return item[..i].trim().to_string();
            }
            b'#' => return item[..i].trim().to_string(),
            b'/' if bytes.get(i + 1) == Some(&b'*') => return item[..i].trim().to_string(),
            _ => i += 1,
        }
    }
    item.trim().to_string()
}

/// MySQL accepts `FROM DUAL` as the absence of a table, but only where a
/// column list does not need one (`SELECT * FROM DUAL` is still an error), so
/// the clause is dropped from every select whose only source is `DUAL`.
fn drop_from_dual(statement: &mut Statement) {
    use sqlparser::ast::{SetExpr, TableFactor, VisitorMut};
    struct Dual;
    impl VisitorMut for Dual {
        type Break = ();
        fn post_visit_query(
            &mut self,
            query: &mut sqlparser::ast::Query,
        ) -> std::ops::ControlFlow<()> {
            fn walk(set: &mut SetExpr) {
                match set {
                    SetExpr::Select(select) => {
                        let only_dual = matches!(
                            select.from.as_slice(),
                            [from] if from.joins.is_empty()
                                && matches!(&from.relation, TableFactor::Table { name, alias: None, .. }
                                    if name.0.len() == 1
                                        && name.to_string().eq_ignore_ascii_case("DUAL"))
                        );
                        let star = select.projection.iter().any(|item| {
                            matches!(
                                item,
                                sqlparser::ast::SelectItem::Wildcard(_)
                                    | sqlparser::ast::SelectItem::QualifiedWildcard(..)
                            )
                        });
                        if only_dual && !star {
                            select.from.clear();
                        }
                    }
                    SetExpr::SetOperation { left, right, .. } => {
                        walk(left);
                        walk(right);
                    }
                    _ => {}
                }
            }
            walk(&mut query.body);
            std::ops::ControlFlow::Continue(())
        }
    }
    let _ = walk::visit_mut(statement, &mut Dual);
}
