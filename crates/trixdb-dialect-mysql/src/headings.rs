//! MySQL result column headings, `FROM DUAL` and the infix `MOD` spelling
//! (G14.B).

use sqlparser::ast::{Expr, Statement};
use trixdb_core::sqltext::select_item_sources;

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
    use sqlparser::ast::{Ident, SelectItem, SetExpr};
    // A CTE's columns keep the spelling its body gave them.
    if let Some(with) = query.with.as_mut() {
        for cte in &mut with.cte_tables {
            pin_query_headings(&mut cte.query, None);
        }
    }
    let mut body = query.body.as_mut();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left.as_mut();
    }
    let SetExpr::Select(select) = body else {
        return;
    };
    let sources = sources.filter(|items| items.len() == select.projection.len());
    // `information_schema` columns head a result with their own (upper-case)
    // names, whatever case the client wrote.
    let info_schema = select.from.iter().any(|from| {
        std::iter::once(&from.relation)
            .chain(from.joins.iter().map(|join| &join.relation))
            .any(|relation| {
                matches!(relation, sqlparser::ast::TableFactor::Table { name, .. }
                    if name.0.len() == 2
                        && name.0[0].to_string().eq_ignore_ascii_case("information_schema"))
            })
    });
    let mut aliases: Vec<String> = Vec::new();
    for (at, item) in select.projection.iter_mut().enumerate() {
        if let SelectItem::ExprWithAlias { alias, .. } = item {
            // The alias as written; `ORDER BY` below is respelled to match.
            if alias.quote_style.is_none() {
                aliases.push(alias.value.clone());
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
            Expr::CompoundIdentifier(parts) => match parts.last() {
                Some(last) => last.value.clone(),
                None => continue,
            },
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
            _ => match sources
                .as_ref()
                .map(|items| strip_trailing_comment(&items[at]))
            {
                Some(source) if !source.is_empty() => source,
                _ => continue,
            },
        };
        *item = SelectItem::ExprWithAlias {
            expr: expr.clone(),
            alias: Ident::with_quote('"', heading),
        };
    }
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
            b'-' if bytes.get(i + 1) == Some(&b'-') => return item[..i].trim().to_string(),
            b'#' => return item[..i].trim().to_string(),
            b'/' if bytes.get(i + 1) == Some(&b'*') => return item[..i].trim().to_string(),
            _ => i += 1,
        }
    }
    item.trim().to_string()
}

/// `MOD` used as an infix operator (not the `MOD(a, b)` call) respelled `%`.
pub fn respell_mod(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut out = bytes.to_vec();
    let mut changed = false;
    let mut i = 0;
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$');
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
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b if word(b) => {
                let start = i;
                while i < bytes.len() && word(bytes[i]) {
                    i += 1;
                }
                if sql[start..i].eq_ignore_ascii_case("MOD") && start > 0 {
                    let next = sql[i..].trim_start().bytes().next();
                    let previous = sql[..start].trim_end().bytes().last();
                    // An operator sits between two operands.
                    if next.is_some_and(|n| n != b'(' && n != b',' && n != b')')
                        && previous
                            .is_some_and(|p| word(p) || matches!(p, b')' | b'\'' | b'"' | b'`'))
                    {
                        out[start..i].copy_from_slice(b"%  ");
                        changed = true;
                    }
                }
            }
            _ => i += 1,
        }
    }
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

/// MySQL accepts `FROM DUAL` as the absence of a table, but only where a
/// column list does not need one (`SELECT * FROM DUAL` is still an error), so
/// the clause is dropped from every select whose only source is `DUAL`.
fn drop_from_dual(statement: &mut Statement) {
    use sqlparser::ast::{SetExpr, TableFactor, VisitMut, VisitorMut};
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
    let _ = statement.visit(&mut Dual);
}
