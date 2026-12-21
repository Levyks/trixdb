//! One Oracle statement, from client text to tree, extensions, bind layout and
//! classification (G14.B).

use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Statement};
use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Span, Token, TokenWithSpan};
use trixdb_core::{DbError, Release};
use crate::frontend::bind::{BindLayout, reject_reserved_markers, scan_statement};
use crate::frontend::classify::{Classification, Effects};
use crate::frontend::origin::relocate_message;
use crate::frontend::shape;
use crate::frontend::walk;

use crate::dialect::oracle::account::AccountStatement;
use crate::dialect::oracle::ddl::{OracleCreateHints, OracleDdlCommand};
use crate::dialect::oracle::grammar;
use trixdb_compiler_port::schema::Partitioning;

/// What `sqlparser` cannot represent; the statement tree is then a placeholder
/// that nothing executes.
#[derive(Debug, Clone)]
pub enum StatementExtension {
    Ddl(OracleDdlCommand),
    /// Multitable `INSERT ALL` / `INSERT FIRST`, parsed again by its executor.
    InsertAll(crate::dialect::oracle::insert_all::MultiTableInsertAst),
}

/// A parsed Oracle statement.
#[derive(Debug)]
pub struct OracleStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub partition_clause: Option<Partitioning>,
    /// Seconds of `FOR UPDATE ... WAIT <n>`.
    pub for_update_wait: Option<u64>,
    pub extension: Option<Box<StatementExtension>>,
    /// Set for the account and session statements of the native grammar.
    pub account: Option<Box<AccountStatement>>,
    /// `CREATE TABLE` clauses the sqlparser tree has no place for.
    pub create_hints: OracleCreateHints,
    pub class: Classification,
}

impl OracleStatement {
    fn placeholder(bind_layout: BindLayout, class: Classification) -> Self {
        Self {
            statement: Statement::Discard {
                object_type: sqlparser::ast::DiscardObject::ALL,
            },
            bind_layout,
            partition_clause: None,
            for_update_wait: None,
            extension: None,
            account: None,
            create_hints: Default::default(),
            class,
        }
    }

    fn extended(
        bind_layout: BindLayout,
        extension: StatementExtension,
        class: Classification,
    ) -> Self {
        Self {
            extension: Some(Box::new(extension)),
            ..Self::placeholder(bind_layout, class)
        }
    }
}

fn schema_change() -> Classification {
    Classification {
        effects: Effects::schema(),
        ..Classification::default()
    }
}

fn account_class(account: &AccountStatement) -> Classification {
    if matches!(account, AccountStatement::AlterSession(_)) {
        Classification {
            session_state: true,
            ..Classification::default()
        }
    } else {
        schema_change()
    }
}

/// Parse `sql` as a single query statement.
pub fn parse_select_query(sql: &str) -> Result<Query, DbError> {
    // Stored expressions were checked when their statement was parsed.
    let statement = parse(sql, Release::Current)?.statement;
    let Statement::Query(query) = statement else {
        return Err(DbError::Internal("expected a query statement".into()));
    };
    Ok(*query)
}

/// Oracle's `u'...'` / `U'...'` Unicode string literal (23ai) has national
/// character set semantics like `N'...'`: `\hhhh` denotes one UTF-16 unit and
/// `\\` a backslash. The SQL parser has no token for it, so merge the adjacent
/// word and quoted-string tokens into the national literal token the rest of
/// the frontend already handles.
fn rewrite_unicode_literals(tokens: Vec<TokenWithSpan>) -> Result<Vec<TokenWithSpan>, DbError> {
    // Most statements have no `u` word: nothing to merge.
    if !tokens.iter().any(|token| {
        matches!(&token.token, Token::Word(word) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("u"))
    }) {
        return Ok(tokens);
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        let unicode_prefix = match &token.token {
            Token::Word(word) => word.quote_style.is_none() && word.value.eq_ignore_ascii_case("u"),
            _ => false,
        };
        // Token spans are half-open: the word's end is the string's start only
        // when no whitespace or comment separates them.
        let adjacent_string = tokens.peek().is_some_and(|next| {
            token.span.end == next.span.start && matches!(next.token, Token::SingleQuotedString(_))
        });
        if unicode_prefix && adjacent_string {
            let literal = tokens.next().expect("peeked string token");
            let Token::SingleQuotedString(raw) = &literal.token else {
                unreachable!("peeked string token");
            };
            let decoded = decode_unicode_literal(raw)?;
            out.push(TokenWithSpan::new(
                Token::NationalStringLiteral(decoded),
                Span::new(token.span.start, literal.span.end),
            ));
        } else {
            out.push(token);
        }
    }
    Ok(out)
}

fn decode_unicode_literal(raw: &str) -> Result<String, DbError> {
    let mut units = Vec::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut buf = [0u16; 2];
            units.extend_from_slice(ch.encode_utf16(&mut buf));
            continue;
        }
        match chars.next() {
            Some('\\') => units.push(u16::from(b'\\')),
            Some(first) => {
                let mut value = first.to_digit(16).ok_or_else(|| {
                    DbError::Syntax(
                        "Unicode escape in u'...' literal needs '\\' or four hexadecimal digits"
                            .into(),
                    )
                })?;
                for _ in 0..3 {
                    let digit = chars.next().and_then(|c| c.to_digit(16)).ok_or_else(|| {
                        DbError::Syntax(
                            "Unicode escape in u'...' literal needs four hexadecimal digits".into(),
                        )
                    })?;
                    value = value * 16 + digit;
                }
                units.push(value as u16);
            }
            None => {
                return Err(DbError::Syntax(
                    "unterminated Unicode escape in u'...' literal".into(),
                ));
            }
        }
    }
    String::from_utf16(&units).map_err(|_| {
        DbError::Syntax("u'...' literal contains an invalid Unicode code unit sequence".into())
    })
}

/// sqlparser's `FETCH` parser only accepts a single literal after `FIRST` or
/// `NEXT`; Oracle accepts an expression. Replace every present quantity with a
/// literal the parser accepts, keeping the original expression tokens to
/// restore after the parse.
fn rewrite_fetch_quantities(
    tokens: Vec<sqlparser::tokenizer::TokenWithSpan>,
) -> Result<(Vec<sqlparser::tokenizer::TokenWithSpan>, Vec<Expr>), DbError> {
    fn word(token: &Token, wanted: &str) -> bool {
        matches!(token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(wanted))
    }
    fn significant(token: &Token) -> bool {
        !matches!(token, Token::Whitespace(_))
    }
    // Without a FETCH there is nothing to rewrite or copy.
    if !tokens.iter().any(|token| word(&token.token, "FETCH")) {
        return Ok((tokens, Vec::new()));
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut quantities = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if !word(&tokens[i].token, "FETCH") {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        }
        let Some(first) = (i + 1..tokens.len()).find(|&at| significant(&tokens[at].token)) else {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        };
        if !(word(&tokens[first].token, "FIRST") || word(&tokens[first].token, "NEXT")) {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        }
        let Some(quantity_start) =
            (first + 1..tokens.len()).find(|&at| significant(&tokens[at].token))
        else {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        };
        if word(&tokens[quantity_start].token, "ROW") || word(&tokens[quantity_start].token, "ROWS")
        {
            out.extend(tokens[i..quantity_start].iter().cloned());
            i = quantity_start;
            continue;
        }
        // The quantity ends before PERCENT / ROW / ROWS at parenthesis depth 0.
        let mut depth = 0usize;
        let mut terminator = None;
        for (at, token) in tokens.iter().enumerate().skip(quantity_start) {
            match &token.token {
                Token::LParen => depth += 1,
                Token::RParen => depth = depth.saturating_sub(1),
                token
                    if depth == 0
                        && (word(token, "PERCENT")
                            || word(token, "ROW")
                            || word(token, "ROWS")) =>
                {
                    terminator = Some(at);
                    break;
                }
                _ => {}
            }
        }
        let Some(terminator) = terminator else {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        };
        let mut parser = Parser::new(&OracleDialect {})
            .with_tokens_with_locations(tokens[quantity_start..terminator].to_vec());
        let quantity = parser
            .parse_expr()
            .map_err(|error| DbError::Syntax(error.to_string()))?;
        quantities.push(quantity);
        out.extend(tokens[i..quantity_start].iter().cloned());
        out.push(sqlparser::tokenizer::TokenWithSpan::new(
            Token::Number("1".to_string(), false),
            sqlparser::tokenizer::Span::new(
                tokens[quantity_start].span.start,
                tokens[terminator - 1].span.end,
            ),
        ));
        i = terminator;
    }
    Ok((out, quantities))
}

/// sqlparser reads `op ANY (subquery)` but not Oracle's value-list form
/// `op ANY (1, 3)`: it takes the parentheses as the arithmetic grouping around
/// one expression. Give the list its own inner parentheses so the parser
/// produces the tuple the binder already turns into ORed comparisons. Applies
/// to `ANY`, `SOME` and `ALL` lists on every release.
fn rewrite_quantified_lists(
    tokens: Vec<sqlparser::tokenizer::TokenWithSpan>,
) -> Vec<sqlparser::tokenizer::TokenWithSpan> {
    fn significant(token: &Token) -> bool {
        !matches!(token, Token::Whitespace(_))
    }
    fn comparison(token: &Token) -> bool {
        matches!(
            token,
            Token::Eq | Token::Neq | Token::Lt | Token::LtEq | Token::Gt | Token::GtEq
        )
    }
    // Only ANY, SOME or ALL after a comparison is rewritten.
    if !tokens.iter().any(|token| {
        matches!(&token.token, Token::Word(word) if word.value.eq_ignore_ascii_case("ANY")
            || word.value.eq_ignore_ascii_case("SOME")
            || word.value.eq_ignore_ascii_case("ALL"))
    }) {
        return tokens;
    }
    let significant_at: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| significant(&token.token))
        .map(|(at, _)| at)
        .collect();
    let mut open_after = vec![false; tokens.len()];
    let mut close_before = vec![false; tokens.len()];
    for position in 1..significant_at.len() {
        let word_at = significant_at[position];
        let Token::Word(word) = &tokens[word_at].token else {
            continue;
        };
        if word.quote_style.is_some()
            || !(word.value.eq_ignore_ascii_case("ANY")
                || word.value.eq_ignore_ascii_case("SOME")
                || word.value.eq_ignore_ascii_case("ALL"))
            || !comparison(&tokens[significant_at[position - 1]].token)
        {
            continue;
        }
        let Some(&lparen_at) = significant_at.get(position + 1) else {
            continue;
        };
        if !matches!(tokens[lparen_at].token, Token::LParen) {
            continue;
        }
        let mut depth = 0usize;
        let mut has_list_comma = false;
        let mut first_inside = None;
        let mut rparen_at = None;
        for &at in &significant_at[position + 1..] {
            if first_inside.is_none() && at != lparen_at {
                first_inside = Some(at);
            }
            match &tokens[at].token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        rparen_at = Some(at);
                        break;
                    }
                }
                Token::Comma if depth == 1 && at != lparen_at => has_list_comma = true,
                _ => {}
            }
        }
        let (Some(rparen_at), true) = (rparen_at, has_list_comma) else {
            continue;
        };
        let Some(first_at) = first_inside else {
            continue;
        };
        match &tokens[first_at].token {
            // A subquery keeps its own parentheses; an already grouped tuple
            // needs no extra grouping.
            Token::LParen => continue,
            Token::Word(first)
                if first.quote_style.is_none()
                    && (first.value.eq_ignore_ascii_case("SELECT")
                        || first.value.eq_ignore_ascii_case("WITH")) =>
            {
                continue;
            }
            _ => {}
        }
        open_after[lparen_at] = true;
        close_before[rparen_at] = true;
    }
    if !open_after.iter().any(|flag| *flag) && !close_before.iter().any(|flag| *flag) {
        return tokens;
    }
    let mut out = Vec::with_capacity(tokens.len() + 16);
    for (at, token) in tokens.into_iter().enumerate() {
        let span = token.span;
        if close_before[at] {
            out.push(sqlparser::tokenizer::TokenWithSpan::new(
                Token::RParen,
                span,
            ));
        }
        out.push(token);
        if open_after[at] {
            out.push(sqlparser::tokenizer::TokenWithSpan::new(
                Token::LParen,
                span,
            ));
        }
    }
    out
}

struct FetchQuantities {
    quantities: std::collections::VecDeque<Expr>,
}

impl sqlparser::ast::VisitorMut for FetchQuantities {
    type Break = ();

    fn post_visit_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<Self::Break> {
        if let Some(quantity) = query
            .fetch
            .as_mut()
            .and_then(|fetch| fetch.quantity.as_mut())
            && let Some(expr) = self.quantities.pop_front()
        {
            *quantity = expr;
        }
        std::ops::ControlFlow::Continue(())
    }
}

/// Parse one scalar SQL expression by wrapping it in a single-item select,
/// rejecting trailing clause tokens that would parse as an alias.
pub fn parse_scalar_expression(sql: &str) -> Result<Expr, DbError> {
    let query = parse_select_query(&format!("SELECT ({sql})"))?;
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(DbError::Internal("default did not parse as SELECT".into()));
    };
    let Some(SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
        select.projection.first()
    else {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    };
    if select.projection.len() != 1 {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    }
    Ok(match expr {
        Expr::Nested(inner) => inner.as_ref().clone(),
        other => other.clone(),
    })
}

/// Parse the one statement `sql` holds, without leading comments.
pub fn parse(sql: &str, release: Release) -> Result<OracleStatement, DbError> {
    if let Some(account) = crate::dialect::oracle::account::parse(sql) {
        let account = account?;
        let class = account_class(&account);
        return Ok(OracleStatement {
            account: Some(Box::new(account)),
            ..OracleStatement::placeholder(Default::default(), class)
        });
    }
    let original = sql;
    reject_reserved_markers(original, &OracleDialect {})?;
    crate::dialect::oracle::release::check(original, release)?;
    let sql = without_returning_into(sql)?;
    let text = sql;
    let mut create_hints = Default::default();
    let mut rewritten_ddl = None;
    // Every clause pass lexes the whole statement, to find DDL, multitable
    // inserts or clauses a plain query or DML statement cannot contain.
    let plain = grammar::is_plain_statement(sql);
    if !plain {
        if let Some(command) = crate::dialect::oracle::ddl::parse_oracle_ddl_statement(sql)? {
            let class = match &command {
                OracleDdlCommand::LockTable { .. } => Classification {
                    effects: Effects {
                        locks_rows: true,
                        ..Effects::NONE
                    },
                    ..Classification::default()
                },
                _ => Classification {
                    ddl: true,
                    ..schema_change()
                },
            };
            return Ok(OracleStatement::extended(
                Default::default(),
                StatementExtension::Ddl(command),
                class,
            ));
        }
        if let Some((insert, layout)) = crate::dialect::oracle::insert_all::parse(sql)? {
            return Ok(OracleStatement::extended(
                layout,
                StatementExtension::InsertAll(insert),
                Classification {
                    effects: Effects {
                        reads: true,
                        writes: true,
                        invokes_code: true,
                        allocates_sequence: original.to_ascii_uppercase().contains("NEXTVAL"),
                        ..Effects::NONE
                    },
                    dml: true,
                    ..Classification::default()
                },
            ));
        }
        if let Some(preprocessed) = crate::dialect::oracle::ddl::preprocess_oracle_ddl(sql)? {
            create_hints = preprocessed.hints;
            rewritten_ddl = Some(preprocessed.sql);
        }
    }
    let sql = rewritten_ddl.as_deref().unwrap_or(text);
    // Tokenize once per text variant, rewriting every placeholder occurrence
    // into an internal occurrence token and fixing its slot lexically before
    // the planner ever visits an expression.
    let parse_with = |text: &str| -> Result<(Vec<Statement>, BindLayout), DbError> {
        let scanned = scan_statement(text, &OracleDialect {}, &crate::dialect::oracle::binds::RULES)?;
        let tokens = rewrite_unicode_literals(scanned.tokens)?;
        let (tokens, fetch_quantities) = rewrite_fetch_quantities(tokens)?;
        let tokens = rewrite_quantified_lists(tokens);
        let statements = shape::parse_with(tokens, |tokens| {
            let mut statements = Parser::new(&OracleDialect {})
                .with_tokens_with_locations(tokens)
                .parse_statements()
                .map(crate::dialect::oracle::set_order::as_written)
                .map_err(|error| {
                    // Positions name the text the client sent, not the rewritten one.
                    DbError::Syntax(relocate_message(error.to_string(), text, original))
                })?;
            if !fetch_quantities.is_empty() {
                let mut restore = FetchQuantities {
                    quantities: fetch_quantities.into_iter().collect(),
                };
                for statement in &mut statements {
                    let _ = walk::visit_mut(statement, &mut restore);
                }
            }
            Ok(statements)
        })?;
        Ok((statements, scanned.layout))
    };
    let parsed = grammar::parse_statements(sql, plain, parse_with, |text| {
        Ok(scan_statement(text, &OracleDialect {}, &crate::dialect::oracle::binds::RULES)?.layout)
    })?;
    if parsed.partition_clause.is_some() {
        create_hints.row_movement = crate::dialect::oracle::partition::row_movement(sql)?;
    }
    let mut statements = parsed.statements;
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    // Database and bare-schema DDL is MySQL namespace management; Oracle
    // rejects it before any implicit DDL commit or session state change.
    if matches!(
        statement,
        Statement::CreateDatabase { .. } | Statement::CreateSchema { .. }
    ) {
        return Err(DbError::Unsupported(
            "CREATE DATABASE/SCHEMA is not supported in Oracle mode".into(),
        ));
    }
    crate::dialect::oracle::headings::pin_headings(&mut statement, original);
    let class = Classification::of(&statement);
    Ok(OracleStatement {
        statement,
        bind_layout: parsed.layout,
        partition_clause: parsed.partition_clause,
        for_update_wait: parsed.for_update_wait,
        extension: None,
        account: None,
        create_hints,
        class,
    })
}

/// A client's `RETURNING <items> INTO <binds>` without its `INTO` list. The
/// OUT binds take no input value: the statement's rows carry one column per
/// OUT bind, in order. Other text, stored program bodies included, is returned
/// unchanged.
fn without_returning_into(sql: &str) -> Result<&str, DbError> {
    let verb: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(verb.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        || !sql.to_ascii_uppercase().contains("RETURNING")
    {
        return Ok(sql);
    }
    let scanned = scan_statement(sql, &OracleDialect {}, &crate::dialect::oracle::binds::RULES)?;
    let mut depth = 0usize;
    let mut returning = false;
    let mut items = 1usize;
    let mut into = false;
    let mut targets = 0usize;
    for token in &scanned.tokens {
        match &token.token {
            Token::Whitespace(_) | Token::SemiColon | Token::EOF => {}
            Token::Word(word)
                if depth == 0
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("RETURNING") =>
            {
                returning = true;
                items = 1;
                into = false;
            }
            Token::Word(word)
                if depth == 0
                    && returning
                    && !into
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("INTO") =>
            {
                into = true;
            }
            Token::Placeholder(_) if into => targets += 1,
            Token::Comma if into => {}
            _ if into => return Ok(sql),
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Comma if returning && depth == 0 => items += 1,
            _ => {}
        }
    }
    if !into || targets == 0 {
        return Ok(sql);
    }
    if targets != items {
        return Err(DbError::Syntax(format!(
            "RETURNING names {items} expressions but INTO names {targets} binds"
        )));
    }
    let occurrences = &scanned.layout.occurrences;
    let Some(first) = occurrences.get(occurrences.len().saturating_sub(targets)) else {
        return Ok(sql);
    };
    // Only whitespace separates `INTO` from the first OUT bind.
    let head = sql[..first.byte_start].trim_end();
    let cut = head.len().saturating_sub("INTO".len());
    match head.get(cut..) {
        Some(word) if word.eq_ignore_ascii_case("INTO") => Ok(head[..cut].trim_end()),
        _ => Ok(sql),
    }
}

#[cfg(test)]
mod unicode_literal_tests {
    use super::*;

    #[test]
    fn unicode_literal_decodes_escapes_and_backslashes() {
        assert_eq!(
            decode_unicode_literal("a\\00f1\\20ac\\65e5").unwrap(),
            "a\u{f1}\u{20ac}\u{65e5}"
        );
        assert_eq!(decode_unicode_literal("a\\\\b").unwrap(), "a\\b");
        assert_eq!(decode_unicode_literal("\\D83D\\DE00").unwrap(), "\u{1f600}");
        assert_eq!(decode_unicode_literal("").unwrap(), "");
        assert!(decode_unicode_literal("\\00g0").is_err());
        assert!(decode_unicode_literal("\\00e").is_err());
        assert!(decode_unicode_literal("\\").is_err());
    }

    #[test]
    fn u_literal_parses_as_a_national_string_literal() {
        let parsed = parse(
            "INSERT INTO ty_nat VALUES (u'\\00e9', u'a\\00f1\\20ac\\65e5')",
            Release::Current,
        )
        .unwrap();
        let sqlparser::ast::Statement::Insert(insert) = parsed.statement else {
            panic!("expected INSERT");
        };
        let source = insert.source.expect("INSERT has a source");
        let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
            panic!("expected VALUES");
        };
        let row = &values.rows[0];
        assert!(matches!(
            &row[0],
            Expr::Value(v)
                if matches!(&v.value, sqlparser::ast::Value::NationalStringLiteral(s) if s == "\u{e9}")
        ));
        assert!(matches!(
            &row[1],
            Expr::Value(v)
                if matches!(&v.value, sqlparser::ast::Value::NationalStringLiteral(s) if s == "a\u{f1}\u{20ac}\u{65e5}")
        ));
    }
}
