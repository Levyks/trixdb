//! A cursor over the tokens of one schema statement. Expressions, data types
//! and names are read by `sqlparser`; this module only knows where they start
//! and end, and keeps the text a definition stores exactly as written.

use sqlparser::ast::{DataType, Expr, Ident, ObjectName, Query};
use sqlparser::dialect::OracleDialect;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};
use trixdb_core::DbError;
use trixdb_frontend_support::bind::LineIndex;

use crate::raise;

static DIALECT: OracleDialect = OracleDialect {};

/// An expression a definition stores, with its text as the client wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredExpr {
    pub text: String,
    pub expr: Expr,
}

pub(super) struct Reader<'a> {
    source: &'a str,
    lines: LineIndex,
    tokens: Vec<TokenWithSpan>,
    pos: usize,
}

impl<'a> Reader<'a> {
    /// `None` when the text is not made of SQL tokens, which is for the caller
    /// of the ordinary parser to report.
    pub(super) fn new(source: &'a str) -> Option<Self> {
        // Types sqlparser cannot spell are replaced by markers of the same
        // length, so positions hold in both texts.
        let spelled = crate::grammar::rewrite_type_spellings(source);
        let tokens = Tokenizer::new(&DIALECT, spelled.as_deref().unwrap_or(source))
            .tokenize_with_location()
            .ok()?
            .into_iter()
            .filter(|token| !matches!(token.token, Token::Whitespace(_) | Token::EOF))
            .collect();
        Some(Self {
            source,
            lines: LineIndex::new(source),
            tokens,
            pos: 0,
        })
    }

    pub(super) fn tokens(&self) -> &[TokenWithSpan] {
        &self.tokens
    }

    pub(super) fn position(&self) -> usize {
        self.pos
    }

    pub(super) fn rewind(&mut self, position: usize) {
        self.pos = position;
    }

    pub(super) fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|token| &token.token)
    }

    fn word_at(&self, at: usize) -> Option<&str> {
        match self.tokens.get(at).map(|token| &token.token) {
            Some(Token::Word(word)) if word.quote_style.is_none() => Some(&word.value),
            _ => None,
        }
    }

    /// Whether the keywords start at the cursor.
    pub(super) fn at(&self, words: &str) -> bool {
        words.split(' ').enumerate().all(|(offset, word)| {
            self.word_at(self.pos + offset)
                .is_some_and(|found| found.eq_ignore_ascii_case(word))
        })
    }

    pub(super) fn at_token(&self, token: &Token) -> bool {
        self.peek() == Some(token)
    }

    /// Consume the keywords if they come next.
    pub(super) fn eat(&mut self, words: &str) -> bool {
        let found = self.at(words);
        if found {
            self.pos += words.split(' ').count();
        }
        found
    }

    pub(super) fn eat_token(&mut self, token: &Token) -> bool {
        let found = self.at_token(token);
        self.pos += usize::from(found);
        found
    }

    pub(super) fn expect(&mut self, words: &str) -> Result<(), DbError> {
        if self.eat(words) {
            Ok(())
        } else {
            Err(self.unexpected(words))
        }
    }

    pub(super) fn open(&mut self) -> Result<(), DbError> {
        if self.eat_token(&Token::LParen) {
            Ok(())
        } else {
            Err(raise::missing_left_parenthesis())
        }
    }

    pub(super) fn close(&mut self) -> Result<(), DbError> {
        if self.eat_token(&Token::RParen) {
            Ok(())
        } else {
            Err(raise::missing_right_parenthesis())
        }
    }

    pub(super) fn at_end(&self) -> bool {
        matches!(self.peek(), None | Some(Token::SemiColon))
    }

    pub(super) fn finish(&self) -> Result<(), DbError> {
        if self.at_end() {
            Ok(())
        } else {
            Err(raise::invalid_option())
        }
    }

    pub(super) fn unexpected(&self, wanted: &str) -> DbError {
        let found = self
            .peek()
            .map_or_else(|| "the end of the statement".into(), Token::to_string);
        DbError::Syntax(format!("expected {wanted}, found {found}"))
    }

    /// A comma-separated list of at least one item.
    pub(super) fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> Result<T, DbError>,
    ) -> Result<Vec<T>, DbError> {
        let mut items = vec![item(self)?];
        while self.eat_token(&Token::Comma) {
            items.push(item(self)?);
        }
        Ok(items)
    }

    /// The same in parentheses.
    pub(super) fn parenthesized<T>(
        &mut self,
        item: impl FnMut(&mut Self) -> Result<T, DbError>,
    ) -> Result<Vec<T>, DbError> {
        self.open()?;
        let items = self.list(item)?;
        self.close()?;
        Ok(items)
    }

    pub(super) fn name(&mut self) -> Result<Ident, DbError> {
        match self.peek() {
            Some(Token::Word(word)) => {
                let name = word.to_ident(self.tokens[self.pos].span);
                self.pos += 1;
                Ok(name)
            }
            _ => Err(raise::missing_identifier()),
        }
    }

    pub(super) fn names(&mut self) -> Result<Vec<Ident>, DbError> {
        self.parenthesized(Self::name)
    }

    pub(super) fn object_name(&mut self) -> Result<ObjectName, DbError> {
        let mut parts = vec![self.name()?];
        while self.eat_token(&Token::Period) {
            parts.push(self.name()?);
        }
        Ok(ObjectName::from(parts))
    }

    /// A whole number with an optional sign.
    pub(super) fn integer(&mut self) -> Result<i128, DbError> {
        let negative = self.eat_token(&Token::Minus);
        if !negative {
            self.eat_token(&Token::Plus);
        }
        let Some(Token::Number(digits, _)) = self.peek() else {
            return Err(raise::invalid_number_syntax());
        };
        let value: i128 = digits
            .parse()
            .map_err(|_| raise::missing_or_invalid_integer())?;
        self.pos += 1;
        Ok(if negative { -value } else { value })
    }

    pub(super) fn at_number(&self) -> bool {
        matches!(self.peek(), Some(Token::Number(..)))
    }

    pub(super) fn string(&mut self) -> Result<String, DbError> {
        match self.peek() {
            Some(
                Token::SingleQuotedString(text)
                | Token::NationalStringLiteral(text)
                | Token::QuoteDelimitedStringLiteral(sqlparser::ast::QuoteDelimitedString {
                    value: text,
                    ..
                }),
            ) => {
                let text = text.clone();
                self.pos += 1;
                Ok(text)
            }
            _ => Err(raise::missing_string()),
        }
    }

    /// Byte offset where the token at `at` starts, or the end of the text.
    fn start_of(&self, at: usize) -> usize {
        self.tokens
            .get(at)
            .and_then(|token| self.lines.byte_offset(self.source, token.span.start))
            .unwrap_or(self.source.len())
    }

    fn end_of(&self, at: usize) -> usize {
        self.tokens
            .get(at)
            .and_then(|token| self.lines.byte_offset(self.source, token.span.end))
            .unwrap_or(self.source.len())
    }

    /// The source of the tokens `from..to`.
    pub(super) fn text(&self, from: usize, to: usize) -> &'a str {
        if from >= to {
            return "";
        }
        &self.source[self.start_of(from)..self.end_of(to - 1)]
    }

    /// Where the item at the cursor ends: at a comma or parenthesis of the list
    /// it is in, or at the end of the statement.
    fn item_end(&self) -> usize {
        let mut depth = 0usize;
        for (at, token) in self.tokens.iter().enumerate().skip(self.pos) {
            match &token.token {
                Token::LParen => depth += 1,
                Token::RParen if depth == 0 => return at,
                Token::RParen => depth -= 1,
                Token::Comma | Token::SemiColon if depth == 0 => return at,
                _ => {}
            }
        }
        self.tokens.len()
    }

    fn delegate<T>(
        &mut self,
        end: usize,
        read: impl FnOnce(&mut Parser<'_>) -> Result<T, ParserError>,
    ) -> Result<T, DbError> {
        let mut parser =
            Parser::new(&DIALECT).with_tokens_with_locations(self.tokens[self.pos..end].to_vec());
        let value = read(&mut parser).map_err(|error| DbError::Syntax(error.to_string()))?;
        self.pos += parser.index();
        Ok(value)
    }

    pub(super) fn data_type(&mut self) -> Result<DataType, DbError> {
        let end = self.item_end();
        self.delegate(end, Parser::parse_data_type)
    }

    /// An expression without parentheses around it, which ends where its
    /// grammar does.
    pub(super) fn expr(&mut self) -> Result<StoredExpr, DbError> {
        let end = self.item_end();
        // `x NOT NULL` is a predicate to the expression grammar, and a value
        // followed by a constraint here.
        let end = (self.pos + 1..end)
            .find(|at| {
                let word = |at: usize, text: &str| {
                    self.word_at(at)
                        .is_some_and(|found| found.eq_ignore_ascii_case(text))
                };
                word(*at, "NOT") && word(*at + 1, "NULL") && !word(*at - 1, "IS")
            })
            .unwrap_or(end);
        let from = self.pos;
        let expr = self.delegate(end, Parser::parse_expr)?;
        Ok(StoredExpr {
            text: self.text(from, self.pos).to_string(),
            expr,
        })
    }

    /// `( expression )`; the text is what the parentheses hold.
    pub(super) fn enclosed(&mut self) -> Result<StoredExpr, DbError> {
        let text = self.enclosed_text()?;
        Ok(StoredExpr {
            expr: crate::statement::parse_scalar_expression(text)?,
            text: text.to_string(),
        })
    }

    /// The source between the parenthesis at the cursor and its match.
    pub(super) fn enclosed_text(&mut self) -> Result<&'a str, DbError> {
        self.open()?;
        let from = self.pos;
        self.skip_enclosed()?;
        Ok(self.text(from, self.pos - 1))
    }

    /// Step over what the open parenthesis before the cursor holds.
    pub(super) fn skip_enclosed(&mut self) -> Result<(), DbError> {
        let mut depth = 1usize;
        while depth > 0 {
            match self.peek() {
                None => return Err(raise::missing_right_parenthesis()),
                Some(Token::LParen) => depth += 1,
                Some(Token::RParen) => depth -= 1,
                Some(_) => {}
            }
            self.pos += 1;
        }
        Ok(())
    }

    /// The query that is the rest of the statement, with its text.
    pub(super) fn query(&mut self) -> Result<(String, Query), DbError> {
        let text = self.text(self.pos, self.tokens.len());
        let text = text.trim_end().trim_end_matches(';').trim_end();
        self.pos = self.tokens.len();
        Ok((
            text.to_string(),
            crate::statement::parse_select_query(text)?,
        ))
    }
}
