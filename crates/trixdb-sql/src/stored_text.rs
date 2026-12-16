//! Source text for stored definitions (G14.C).
//!
//! Defaults, checks, generated columns, expression indexes and views are stored
//! as the client wrote them, not as the parsed tree formats. The text of one
//! definition is cut from the original statement at token boundaries and
//! accepted only when the frontend reads it back to the same tree as the one
//! the statement was executed from, so a cut can never change meaning.

use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Statement};
use sqlparser::dialect::{MySqlDialect, OracleDialect};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};
use trixdb_core::Dialect;

use crate::config::LanguageState;
use crate::params::LineIndex;
use crate::parser::parse_statement;

/// One significant token of the original statement.
struct Lexeme {
    token: Token,
    start: usize,
    end: usize,
}

impl Lexeme {
    fn is_word(&self, word: &str) -> bool {
        matches!(&self.token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(word))
    }
}

/// Significant tokens of `source`, without whitespace and comments. `None`
/// when the text does not tokenize under this dialect.
fn lex(source: &str, dialect: Dialect) -> Option<Vec<Lexeme>> {
    let tokens: Vec<TokenWithSpan> = match dialect {
        Dialect::Oracle => Tokenizer::new(&OracleDialect {}, source).tokenize_with_location(),
        Dialect::MySql => Tokenizer::new(&MySqlDialect {}, source).tokenize_with_location(),
    }
    .ok()?;
    let index = LineIndex::new(source);
    tokens
        .into_iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_) | Token::EOF))
        .map(|t| {
            Some(Lexeme {
                start: index.byte_offset(source, t.span.start)?,
                end: index.byte_offset(source, t.span.end)?,
                token: t.token,
            })
        })
        .collect()
}

/// End offsets of every parenthesis-balanced run that starts at `from` and
/// stays inside the enclosing list item, longest first.
fn balanced_ends(lexemes: &[Lexeme], from: usize) -> Vec<usize> {
    let mut depth = 0usize;
    let mut ends = Vec::new();
    for lexeme in &lexemes[from..] {
        match lexeme.token {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => break,
            Token::RParen => depth -= 1,
            Token::Comma | Token::SemiColon if depth == 0 => break,
            _ => {}
        }
        if depth == 0 {
            ends.push(lexeme.end);
        }
    }
    ends.reverse();
    ends
}

/// The position of the item `name` introduces: a column in a definition list
/// or `ADD`/`MODIFY` clause, or a named constraint. Zero when not found.
fn anchor(lexemes: &[Lexeme], name: Option<&str>) -> usize {
    let Some(name) = name else { return 0 };
    (1..lexemes.len())
        .find(|&i| {
            let named = matches!(&lexemes[i].token, Token::Word(w) if w.value.eq_ignore_ascii_case(name));
            let before = &lexemes[i - 1];
            named
                && (matches!(before.token, Token::LParen | Token::Comma)
                    || ["ADD", "MODIFY", "COLUMN", "ALTER", "CONSTRAINT", "CHANGE"]
                        .iter()
                        .any(|word| before.is_word(word)))
        })
        .unwrap_or(0)
}

/// Whether an expression plausibly starts at `at`: after `DEFAULT [ON NULL]`,
/// or inside the parentheses of `CHECK` or `AS`.
fn follows_keyword(lexemes: &[Lexeme], at: usize) -> bool {
    let word = |back: usize, text: &str| at >= back && lexemes[at - back].is_word(text);
    let opens = |back: usize| at >= back && lexemes[at - back].token == Token::LParen;
    word(1, "DEFAULT")
        || (word(1, "NULL") && word(2, "ON"))
        || (opens(1) && (word(2, "CHECK") || word(2, "AS")))
        || word(1, "CHECK")
        || word(1, "AS")
}

/// Whether the expression starts an item of a parenthesised list, as in an
/// index column list.
fn starts_item(lexemes: &[Lexeme], at: usize) -> bool {
    at > 0 && matches!(lexemes[at - 1].token, Token::LParen | Token::Comma)
}

/// The text of `expr` as written in `source`, looked for from the item `name`
/// introduces. The formatted tree is returned when the statement holds no such
/// text (a definition the engine built itself).
pub(crate) fn expression(
    source: &str,
    name: Option<&str>,
    expr: &Expr,
    config: &LanguageState,
) -> String {
    written_expression(source, name, expr, config).unwrap_or_else(|| expr.to_string())
}

fn written_expression(
    source: &str,
    name: Option<&str>,
    expr: &Expr,
    config: &LanguageState,
) -> Option<String> {
    let lexemes = lex(source, config.dialect)?;
    let from = anchor(&lexemes, name);
    let reads_back = |text: &str| {
        crate::dml::parse_default_expr(text, config).is_ok_and(|parsed| parsed == *expr)
    };
    for starts in [follows_keyword, starts_item] {
        for at in (from..lexemes.len()).filter(|&at| starts(&lexemes, at)) {
            for end in balanced_ends(&lexemes, at) {
                let text = source.get(lexemes[at].start..end)?;
                if reads_back(text) {
                    return Some(text.to_string());
                }
            }
        }
    }
    None
}

/// The defining query of a `CREATE ... VIEW ... AS <query>` as written, or the
/// formatted tree when `source` holds no such text.
pub(crate) fn view_query(source: &str, query: &Query, dialect: Dialect) -> String {
    written_query(source, query, dialect).unwrap_or_else(|| query.to_string())
}

fn written_query(source: &str, query: &Query, dialect: Dialect) -> Option<String> {
    let lexemes = lex(source, dialect)?;
    let wanted = unpinned(query.clone());
    for at in 1..lexemes.len() {
        if !lexemes[at - 1].is_word("AS") {
            continue;
        }
        // A query may end before a trailing view option, so every balanced
        // end is a candidate, longest first.
        for end in balanced_ends_of_statement(&lexemes, at) {
            let text = source.get(lexemes[at].start..end)?;
            if let Ok(parsed) = parse_statement(text, dialect)
                && let Statement::Query(parsed) = parsed.statement
                && unpinned(*parsed) == wanted
            {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Like [`balanced_ends`], but commas separate select items rather than end
/// the query.
fn balanced_ends_of_statement(lexemes: &[Lexeme], from: usize) -> Vec<usize> {
    let mut depth = 0usize;
    let mut ends = Vec::new();
    for lexeme in &lexemes[from..] {
        match lexeme.token {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => break,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => break,
            _ => {}
        }
        if depth == 0 {
            ends.push(lexeme.end);
        }
    }
    ends.reverse();
    ends
}

/// The query without the heading aliases a frontend pins from source text, so
/// the same query read from two texts compares equal.
fn unpinned(mut query: Query) -> Query {
    let mut body = query.body.as_mut();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left.as_mut();
    }
    if let SetExpr::Select(select) = body {
        for item in &mut select.projection {
            if let SelectItem::ExprWithAlias { expr, alias } = item
                && alias.quote_style == Some('"')
            {
                *item = SelectItem::UnnamedExpr(expr.clone());
            }
        }
    }
    query
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(source: &str, name: Option<&str>, expr_sql: &str, config: &LanguageState) -> String {
        let expr = crate::dml::parse_default_expr(expr_sql, config).unwrap();
        expression(source, name, &expr, config)
    }

    #[test]
    fn defaults_and_checks_keep_the_written_text() {
        let config = LanguageState::oracle();
        let sql = "CREATE TABLE t (a NUMBER DEFAULT 1  +  /* one */ 2 NOT NULL, \
                   b NUMBER DEFAULT 1+2, CONSTRAINT c CHECK (a>0   AND b>0))";
        assert_eq!(
            written(sql, Some("A"), "1 + 2", &config),
            "1  +  /* one */ 2"
        );
        assert_eq!(written(sql, Some("B"), "1 + 2", &config), "1+2");
        assert_eq!(
            written(sql, Some("C"), "a > 0 AND b > 0", &config),
            "a>0   AND b>0"
        );
    }

    #[test]
    fn view_text_is_the_written_query() {
        let parsed = parse_statement(
            "CREATE VIEW v (x) AS select   'é',  q'[;]' /* kept */ from dual",
            Dialect::Oracle,
        )
        .unwrap();
        let Statement::CreateView(view) = &parsed.statement else {
            panic!("expected a view");
        };
        assert_eq!(
            view_query(&parsed.original_sql, &view.query, Dialect::Oracle),
            "select   'é',  q'[;]' /* kept */ from dual"
        );
    }

    #[test]
    fn a_definition_absent_from_the_text_is_formatted() {
        let config = LanguageState::oracle();
        assert_eq!(written("ALTER TABLE t ADD a NUMBER", None, "7", &config), "7");
    }
}
