//! Oracle result column headings (G14.B).

use sqlparser::ast::{Expr, SelectItem, SetExpr, Statement};
use trixdb_core::sqltext::select_item_sources;

/// Head every unaliased expression column of the outermost query with the
/// text the client wrote, as Oracle does; the lowering and respelling passes
/// would otherwise leave the rewritten form. `heading` renders source text as
/// Oracle heads a column with it.
pub fn pin_headings(statement: &mut Statement, sql: &str, heading: impl Fn(&str) -> String) {
    let Statement::Query(query) = statement else {
        return;
    };
    let mut body = query.body.as_mut();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left.as_mut();
    }
    let SetExpr::Select(select) = body else {
        return;
    };
    if !select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::UnnamedExpr(expr) if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))))
    {
        return;
    }
    let Some(items) = select_item_sources(sql) else {
        return;
    };
    if items.len() != select.projection.len() {
        return;
    }
    for (item, source) in select.projection.iter_mut().zip(items) {
        // Only text the parsed expression cannot reproduce needs pinning: a
        // comment, which the lexer drops, or a `q'...'` literal, which is
        // respelled. Anything else heads the same from the expression, and an
        // alias would hide the item from the plan shortcuts that read it bare.
        let lossy = source.contains("/*")
            || source.contains("--")
            || source.to_ascii_lowercase().contains("q'");
        if lossy
            && let SelectItem::UnnamedExpr(expr) = item
            && !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
            && !source.is_empty()
        {
            let heading = heading(&source);
            *item = SelectItem::ExprWithAlias {
                expr: expr.clone(),
                alias: sqlparser::ast::Ident::with_quote('"', heading),
            };
        }
    }
}
