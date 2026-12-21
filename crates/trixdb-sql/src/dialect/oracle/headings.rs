//! Oracle result column headings (G14.B).

use sqlparser::ast::{Expr, SelectItem, SetExpr, Statement};
use trixdb_core::sqltext::select_item_sources;
use crate::frontend::bind::{BindLabel, BindLayout};

/// Head every unaliased expression column of the outermost query with the
/// text the client wrote, as Oracle does; the lowering and respelling passes
/// would otherwise leave the rewritten form. `heading` renders source text as
/// Oracle heads a column with it.
pub fn pin_headings(statement: &mut Statement, sql: &str) {
    let heading = |text: &str| heading(text, &BindLayout::default());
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
        let lower = source.to_ascii_lowercase();
        let lossy = source.contains("/*")
            || source.contains("--")
            || lower.contains("q'")
            || lower.contains("u'");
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

/// Oracle heads an unaliased expression column with its text, upper-cased and
/// without white space; only quoted identifiers keep theirs.
pub fn heading(text: &str, layout: &BindLayout) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut literal, mut quoted) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !quoted => literal = !literal,
            '"' if !literal => quoted = !quoted,
            // A placeholder token stands for the bind as written.
            '\u{1}' => {
                let mut id = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    id.push(digit);
                }
                match id.parse().ok().and_then(|id| layout.occurrence(id)) {
                    Some(occurrence) => match &occurrence.label {
                        BindLabel::Numbered(n) => out.push_str(&format!(":{n}")),
                        BindLabel::Named { spelling, .. } => {
                            out.push(':');
                            out.push_str(spelling);
                        }
                        BindLabel::Anonymous => out.push('?'),
                    },
                    None => out.push('?'),
                }
                continue;
            }
            _ => {}
        }
        if quoted {
            out.push(c);
        } else if !c.is_whitespace() {
            out.extend(c.to_uppercase());
        }
    }
    // Interval types were respelled for the parser; head them as Oracle does.
    for (token, spelled) in [
        (
            trixdb_core::sqltext::INTERVAL_DS_TYPE,
            "INTERVALDAYTOSECOND",
        ),
        (
            trixdb_core::sqltext::INTERVAL_YM_TYPE,
            "INTERVALYEARTOMONTH",
        ),
    ] {
        while let Some(at) = out.find(token) {
            let end = out[at..]
                .find(')')
                .map_or(out.len(), |close| at + close + 1);
            out.replace_range(at..end, spelled);
        }
    }
    for (token, sign) in [
        (trixdb_core::sqltext::STAR_NUMBER_TYPE, ""),
        (trixdb_core::sqltext::NEGATIVE_SCALE_TYPE, "-"),
    ] {
        while let Some(at) = out.find(token) {
            let open = at + token.len() + 1;
            let Some(close) = out[open..].find(')').map(|close| open + close) else {
                break;
            };
            let (precision, scale) = out[open..close].split_once(',').unwrap_or(("0", "0"));
            let precision = if precision == "0" { "*" } else { precision };
            let written = format!("NUMBER({precision},{sign}{scale})");
            out.replace_range(at..=close, &written);
        }
    }
    out = out.replace("DBMS_LOB.\"SUBSTR\"", "DBMS_LOB.SUBSTR");
    out = crate::dialect::oracle::json_clause::unfold_heading(&out);
    unspell_keep(&out)
}

/// Undo the parser's respelling of `agg(x) KEEP (DENSE_RANK FIRST ORDER BY k)`
/// as `KEEP_FIRST_AGG(x) WITHIN GROUP (ORDER BY k)`, in an already
/// white-space-free heading.
fn unspell_keep(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    let mut rest = heading;
    'scan: while let Some(at) = rest.find("KEEP_") {
        let tail = &rest[at + 5..];
        let (rank, tail) = if let Some(t) = tail.strip_prefix("FIRST_") {
            ("FIRST", t)
        } else if let Some(t) = tail.strip_prefix("LAST_") {
            ("LAST", t)
        } else {
            out.push_str(&rest[..at + 5]);
            rest = &rest[at + 5..];
            continue;
        };
        let word_start = at == 0
            || !rest.as_bytes()[at - 1].is_ascii_alphanumeric() && rest.as_bytes()[at - 1] != b'_';
        let Some(open) = tail.find('(') else { break };
        let close_of = |text: &str, open: usize| -> Option<usize> {
            let mut depth = 0i32;
            let (mut literal, mut quoted) = (false, false);
            for (i, c) in text.char_indices().skip_while(|(i, _)| *i < open) {
                match c {
                    '\'' if !quoted => literal = !literal,
                    '"' if !literal => quoted = !quoted,
                    '(' if !literal && !quoted => depth += 1,
                    ')' if !literal && !quoted => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            None
        };
        if let (true, Some(call_close)) = (word_start, close_of(tail, open)) {
            let after = &tail[call_close + 1..];
            if let Some(order) = after.strip_prefix("WITHINGROUP(")
                && let Some(clause_close) = close_of(after, "WITHINGROUP".len())
                && let Some(key) =
                    order[..clause_close - "WITHINGROUP(".len()].strip_prefix("ORDERBY")
            {
                out.push_str(&rest[..at]);
                out.push_str(&tail[..=call_close]);
                out.push_str(&format!("KEEP(DENSE_RANK{rank}ORDERBY{key})"));
                rest = &after[clause_close + 1..];
                continue 'scan;
            }
        }
        out.push_str(&rest[..at + 5]);
        rest = &rest[at + 5..];
    }
    out.push_str(rest);
    out
}
