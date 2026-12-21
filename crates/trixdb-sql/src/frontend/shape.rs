//! The depth of a syntax tree.
//!
//! sqlparser limits how deeply a text may nest, but reads `a OR b OR c ...` in
//! a loop that makes the tree one level deeper for every term. Everything after
//! the parser walks trees recursively, so a long enough chain would exhaust the
//! stack and end the process. This is the one place that bounds the depth: a
//! chain whose operator is associative becomes a balanced tree, with the same
//! terms in the same order, and any other tree that is too deep is refused.

use crate::frontend::walk;
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, Expr, Query, Select, SetExpr, SetOperator, SetQuantifier, Statement, Value,
    ValueWithSpan, Values, VisitorMut,
};
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Span, Token, TokenWithSpan};
use trixdb_core::DbError;

/// How many levels a tree may have. A level costs a few kilobytes of stack
/// while it is compiled, and threads of one megabyte run statements.
pub const MAX_DEPTH: usize = 128;

/// Chains up to this length keep the shape the parser gave them.
const SHORT_CHAIN: usize = 16;

/// More operators than any statement needs; see [`parse_with`].
const MAX_OPERATORS: usize = 2_000_000;

pub fn too_deep() -> DbError {
    DbError::ResourceExceeded(format!(
        "expression is too complex: more than {MAX_DEPTH} nested operations"
    ))
}

/// Whether `token` can add a level to a tree without nesting in the text.
fn links(token: &Token) -> bool {
    match token {
        Token::Word(word) => matches!(
            word.keyword,
            Keyword::AND
                | Keyword::OR
                | Keyword::XOR
                | Keyword::DIV
                | Keyword::MOD
                | Keyword::IS
                | Keyword::IN
                | Keyword::LIKE
                | Keyword::BETWEEN
                | Keyword::COLLATE
                | Keyword::UNION
                | Keyword::EXCEPT
                | Keyword::INTERSECT
                | Keyword::MINUS
        ),
        Token::Plus
        | Token::Minus
        | Token::Mul
        | Token::Div
        | Token::Mod
        | Token::StringConcat
        | Token::Pipe
        | Token::Ampersand
        | Token::Caret
        | Token::ShiftLeft
        | Token::ShiftRight
        | Token::Eq
        | Token::DoubleEq
        | Token::Neq
        | Token::Lt
        | Token::Gt
        | Token::LtEq
        | Token::GtEq
        | Token::Spaceship
        | Token::DoubleColon
        | Token::Arrow
        | Token::LongArrow => true,
        _ => false,
    }
}

/// Parse `tokens` with `parse` and bound the depth of what it returns.
///
/// The parser's result, or what a syntax error makes it drop, may still be as
/// deep as the text has operators. Dropping a tree recurses too, so a text with
/// many of them is parsed on a stack of its own.
pub fn parse_with(
    tokens: Vec<TokenWithSpan>,
    parse: impl FnOnce(Vec<TokenWithSpan>) -> Result<Vec<Statement>, DbError>,
) -> Result<Vec<Statement>, DbError> {
    const DROPPED_LEVEL: usize = 512;
    const PLENTY: usize = 1024;

    let tokens = split_lock_lists(tokens);
    let operators = tokens.iter().filter(|token| links(&token.token)).count();
    let run = move || {
        let mut statements = parse(tokens)?;
        statements.iter_mut().try_for_each(bound)?;
        Ok(statements)
    };
    if operators <= PLENTY {
        return run();
    }
    if operators > MAX_OPERATORS {
        return Err(too_deep());
    }
    stacker::grow(operators * DROPPED_LEVEL + (1 << 20), run)
}

/// `FOR UPDATE OF a, b` as `FOR UPDATE OF a FOR UPDATE OF b`: the parser takes
/// one name per clause and any number of clauses. What follows the last name
/// governs the whole list, so it is the last clause that carries it.
fn split_lock_lists(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let word = |token: &TokenWithSpan, text: &str| matches!(&token.token, Token::Word(word) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(text));
    // Only a locking clause has a list to split.
    if !tokens.iter().any(|token| word(token, "OF")) {
        return tokens;
    }
    let significant: Vec<usize> = (0..tokens.len())
        .filter(|index| !matches!(tokens[*index].token, Token::Whitespace(_)))
        .collect();
    let mut commas = Vec::new();
    for (at, window) in significant.windows(3).enumerate() {
        let [lock, kind, of] = [window[0], window[1], window[2]];
        if !(word(&tokens[lock], "FOR")
            && (word(&tokens[kind], "UPDATE") || word(&tokens[kind], "SHARE"))
            && word(&tokens[of], "OF"))
        {
            continue;
        }
        let mut next = at + 3;
        let mut expects_name = true;
        while let Some(&index) = significant.get(next) {
            match &tokens[index].token {
                Token::Word(_) if expects_name => expects_name = false,
                Token::Period if !expects_name => expects_name = true,
                Token::Comma if !expects_name => {
                    commas.push((index, [lock, kind, of]));
                    expects_name = true;
                }
                _ => break,
            }
            next += 1;
        }
    }
    if commas.is_empty() {
        return tokens;
    }
    let mut split = Vec::with_capacity(tokens.len() + 2 * commas.len());
    for (index, token) in tokens.iter().enumerate() {
        match commas.iter().find(|(comma, _)| *comma == index) {
            // The words keep the place of the comma, for messages.
            Some((_, words)) => split.extend(words.iter().map(|word| TokenWithSpan {
                token: tokens[*word].token.clone(),
                span: token.span,
            })),
            None => split.push(token.clone()),
        }
    }
    split
}

/// Refuse a text whose expressions could be too deep, for grammars that hand
/// parsed pieces on one by one. Terms are counted between the words and commas
/// that separate expressions.
pub fn refuse_long_chains(tokens: &[TokenWithSpan]) -> Result<(), DbError> {
    let mut chain = 0;
    for token in tokens {
        match &token.token {
            Token::Comma => chain = 0,
            Token::Word(word)
                if matches!(
                    word.keyword,
                    Keyword::WHEN
                        | Keyword::THEN
                        | Keyword::INTO
                        | Keyword::VALUES
                        | Keyword::SELECT
                        | Keyword::FROM
                        | Keyword::WHERE
                        | Keyword::ADD
                        | Keyword::MODIFY
                ) =>
            {
                chain = 0;
            }
            token if links(token) => chain += 1,
            _ => {}
        }
        if chain > MAX_DEPTH {
            return Err(too_deep());
        }
    }
    Ok(())
}

/// Balance the associative chains of `statement` and refuse it when it stays
/// too deep.
pub fn bound(statement: &mut Statement) -> Result<(), DbError> {
    let mut bounder = Bounder { depth: 0 };
    match walk::visit_mut(statement, &mut bounder) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(too_deep()),
    }
}

struct Bounder {
    depth: usize,
}

impl Bounder {
    fn enter(&mut self, levels: usize) -> ControlFlow<()> {
        self.depth += levels;
        if self.depth > MAX_DEPTH {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

impl VisitorMut for Bounder {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        if let Expr::BinaryOp { op, .. } = expr
            && matches!(op, BinaryOperator::And | BinaryOperator::Or)
        {
            let op = op.clone();
            balance(
                expr,
                |node| match node {
                    Expr::BinaryOp {
                        left,
                        op: found,
                        right,
                    } if *found == op => Some((left, right)),
                    _ => None,
                },
                || {
                    Expr::Value(ValueWithSpan {
                        value: Value::Null,
                        span: Span::empty(),
                    })
                },
                |left, right| Expr::BinaryOp {
                    left,
                    op: op.clone(),
                    right,
                },
            );
        }
        self.enter(1)
    }

    fn post_visit_expr(&mut self, _: &mut Expr) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        // A chain of one `UNION` is found below other operators as well. Both
        // kinds are associative: duplicates go once or not at all.
        let mut body = &mut *query.body;
        loop {
            if let SetExpr::SetOperation {
                op: SetOperator::Union,
                set_quantifier:
                    quantifier @ (SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None),
                ..
            } = body
            {
                let quantifier = *quantifier;
                balance(
                    body,
                    |node| match node {
                        SetExpr::SetOperation {
                            left,
                            op: SetOperator::Union,
                            set_quantifier,
                            right,
                        } if *set_quantifier == quantifier => Some((left, right)),
                        _ => None,
                    },
                    || {
                        SetExpr::Values(Values {
                            explicit_row: false,
                            value_keyword: false,
                            rows: Vec::new(),
                        })
                    },
                    |left, right| SetExpr::SetOperation {
                        left,
                        op: SetOperator::Union,
                        set_quantifier: quantifier,
                        right,
                    },
                );
            }
            match body {
                SetExpr::SetOperation { left, .. } => body = left,
                _ => break,
            }
        }
        self.enter(1 + spine(&query.body))
    }

    fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        self.depth -= 1 + spine(&query.body);
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        self.enter(joins(select))
    }

    fn post_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        self.depth -= joins(select);
        ControlFlow::Continue(())
    }
}

/// Joins of `select`, each of which becomes a level of the plan.
fn joins(select: &Select) -> usize {
    let written: usize = select.from.iter().map(|table| table.joins.len()).sum();
    written + select.from.len().saturating_sub(1)
}

/// Levels of the set operations from `body` down its left operands, which are
/// the only ones the parser chains. A set operation compiles both a query and
/// the operation, and counts double.
fn spine(mut body: &SetExpr) -> usize {
    let mut levels = 0;
    while let SetExpr::SetOperation { left, .. } = body {
        levels += 2;
        body = left;
    }
    levels
}

/// Rebuild a chain of one associative operator as a balanced tree over the same
/// operands in the same order. `split` recognizes a link of the chain; `hole`
/// stands in for a node while it is taken apart.
fn balance<T>(
    root: &mut T,
    split: impl Fn(&mut T) -> Option<(&mut Box<T>, &mut Box<T>)>,
    hole: impl Fn() -> T,
    join: impl Fn(Box<T>, Box<T>) -> T,
) {
    let mut length = 0;
    let mut node = &mut *root;
    while let Some((left, _)) = split(node) {
        length += 1;
        node = left;
    }
    if length <= SHORT_CHAIN {
        return;
    }
    // Taken from the top, so the last operand comes first.
    let mut operands = Vec::with_capacity(length + 1);
    let mut node = std::mem::replace(root, hole());
    while let Some((left, right)) = split(&mut node) {
        operands.push(std::mem::replace(&mut **right, hole()));
        node = std::mem::replace(&mut **left, hole());
    }
    operands.push(node);
    operands.reverse();
    while operands.len() > 1 {
        let mut halved = Vec::with_capacity(operands.len().div_ceil(2));
        let mut pairs = operands.into_iter();
        while let Some(left) = pairs.next() {
            halved.push(match pairs.next() {
                Some(right) => join(Box::new(left), Box::new(right)),
                None => left,
            });
        }
        operands = halved;
    }
    *root = operands.pop().expect("a chain has operands");
}

#[cfg(test)]
mod tests {
    use sqlparser::dialect::GenericDialect;
    use sqlparser::parser::Parser;
    use sqlparser::tokenizer::Tokenizer;

    use super::*;

    fn parse(sql: &str) -> Result<Vec<Statement>, DbError> {
        let tokens = Tokenizer::new(&GenericDialect {}, sql)
            .tokenize_with_location()
            .unwrap();
        parse_with(tokens, |tokens| {
            Parser::new(&GenericDialect {})
                .with_tokens_with_locations(tokens)
                .parse_statements()
                .map_err(|error| DbError::Syntax(error.to_string()))
        })
    }

    #[test]
    fn associative_chains_keep_their_terms_in_order() {
        for (first, link) in [
            ("SELECT a FROM t WHERE x = 0", " OR x = "),
            ("SELECT a FROM t WHERE x = 0", " AND x = "),
            ("SELECT 0", " UNION ALL SELECT "),
            ("SELECT 0", " UNION SELECT "),
        ] {
            for terms in [1, 2, 16, 17, 18, 100, 50_000] {
                let mut sql = String::from(first);
                for term in 1..=terms {
                    sql.push_str(link);
                    sql.push_str(&term.to_string());
                }
                let statement = parse(&sql).unwrap().remove(0);
                // A balanced tree prints without parentheses, as it was written.
                assert_eq!(statement.to_string(), sql);
            }
        }
    }

    #[test]
    fn other_chains_are_bounded_and_never_overflow() {
        let chain = |link: &str, terms: usize| format!("SELECT 1{}", link.repeat(terms));
        for link in [" + 1", " || 1", " = 1", " IS NULL", " EXCEPT SELECT 1"] {
            assert!(parse(&chain(link, MAX_DEPTH / 2 - 2)).is_ok(), "{link}");
            for terms in [MAX_DEPTH + 1, 20_000, 200_000] {
                let error = parse(&chain(link, terms)).unwrap_err();
                assert!(
                    matches!(error, DbError::ResourceExceeded(_)),
                    "{link} {terms}"
                );
            }
            // What the parser drops on an error is just as deep.
            let broken = format!("{})", chain(link, 200_000));
            assert!(matches!(parse(&broken), Err(DbError::Syntax(_))), "{link}");
        }
        let joined = |tables| format!("SELECT 1 FROM t{}", " JOIN t ON 1 = 1".repeat(tables));
        assert!(parse(&joined(60)).is_ok());
        assert!(parse(&joined(MAX_DEPTH + 1)).is_err());
        // Nesting multiplies with chains: what counts is the whole depth.
        let mut inner = String::from("1");
        for _ in 0..10 {
            inner = format!("({inner}{})", " + 1".repeat(20));
        }
        assert!(parse(&format!("SELECT {inner}")).is_err());
    }
}
