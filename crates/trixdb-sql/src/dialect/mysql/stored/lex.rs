//! The tokens of stored code with their place in the text, and the cursor the
//! block parser reads them through.

use sqlparser::tokenizer::{Token, Tokenizer};
use trixdb_core::{DbError, SqlModes};
use crate::frontend::bind::LineIndex;

#[derive(Debug, Clone)]
pub struct Lexeme {
    pub token: Token,
    pub start: usize,
    pub end: usize,
}

/// The significant tokens of `text`, written under `modes`.
pub fn lex(text: &str, modes: SqlModes) -> Result<Vec<Lexeme>, DbError> {
    let tokens = Tokenizer::new(crate::dialect::mysql::lexical::grammar(modes), text)
        .tokenize_with_location()
        .map_err(|error| DbError::Syntax(error.to_string()))?;
    let index = LineIndex::new(text);
    tokens
        .into_iter()
        .filter(|token| !matches!(token.token, Token::Whitespace(_) | Token::EOF))
        .map(|token| {
            let offset = |location| {
                index
                    .byte_offset(text, location)
                    .ok_or_else(|| DbError::Internal("token outside its text".into()))
            };
            Ok(Lexeme {
                start: offset(token.span.start)?,
                end: offset(token.span.end)?,
                token: token.token,
            })
        })
        .collect()
}

/// ER_PARSE_ERROR at the text from `near` on.
pub fn syntax_error(text: &str, near: usize) -> DbError {
    let rest: String = text.get(near..).unwrap_or("").chars().take(80).collect();
    let line = text[..near.min(text.len())].matches('\n').count() + 1;
    DbError::Syntax(format!(
        "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{rest}' at line {line}"
    ))
}

/// A position in the tokens of one text.
#[derive(Clone)]
pub struct Cursor<'a> {
    pub text: &'a str,
    pub lexemes: &'a [Lexeme],
    pub at: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(text: &'a str, lexemes: &'a [Lexeme]) -> Self {
        Self {
            text,
            lexemes,
            at: 0,
        }
    }

    pub fn peek(&self) -> Option<&'a Token> {
        self.lexemes.get(self.at).map(|lexeme| &lexeme.token)
    }

    pub fn peek_at(&self, ahead: usize) -> Option<&'a Token> {
        self.lexemes
            .get(self.at + ahead)
            .map(|lexeme| &lexeme.token)
    }

    pub fn done(&self) -> bool {
        self.at >= self.lexemes.len()
    }

    /// Where the next token starts in the text.
    pub fn offset(&self) -> usize {
        self.lexemes
            .get(self.at)
            .map_or(self.text.len(), |lexeme| lexeme.start)
    }

    /// The text of the tokens from `from` up to the cursor.
    pub fn span(&self, from: usize) -> (usize, usize) {
        match (self.lexemes.get(from), self.at.checked_sub(1)) {
            (Some(first), Some(last)) if last >= from => (first.start, self.lexemes[last].end),
            _ => (self.offset(), self.offset()),
        }
    }

    pub fn error(&self) -> DbError {
        syntax_error(self.text, self.offset())
    }

    /// The upper-cased unquoted word `ahead` tokens on.
    pub fn word_at(&self, ahead: usize) -> Option<String> {
        match self.peek_at(ahead)? {
            Token::Word(word) if word.quote_style.is_none() => {
                Some(word.value.to_ascii_uppercase())
            }
            _ => None,
        }
    }

    pub fn is_word(&self, ahead: usize, wanted: &str) -> bool {
        matches!(self.peek_at(ahead), Some(Token::Word(word))
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(wanted))
    }

    pub fn take_word(&mut self, wanted: &str) -> bool {
        let found = self.is_word(0, wanted);
        if found {
            self.at += 1;
        }
        found
    }

    /// Take all of `wanted`, or nothing.
    pub fn take_words(&mut self, wanted: &[&str]) -> bool {
        let found = wanted
            .iter()
            .enumerate()
            .all(|(ahead, word)| self.is_word(ahead, word));
        if found {
            self.at += wanted.len();
        }
        found
    }

    pub fn expect_word(&mut self, wanted: &str) -> Result<(), DbError> {
        if self.take_word(wanted) {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    pub fn take(&mut self, wanted: &Token) -> bool {
        let found = self.peek() == Some(wanted);
        if found {
            self.at += 1;
        }
        found
    }

    pub fn expect(&mut self, wanted: &Token) -> Result<(), DbError> {
        if self.take(wanted) {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    /// A name that is not a user variable.
    pub fn name(&mut self) -> Result<String, DbError> {
        match self.peek() {
            Some(Token::Word(word))
                if word.quote_style.is_some() || !word.value.starts_with('@') =>
            {
                self.at += 1;
                Ok(word.value.clone())
            }
            _ => Err(self.error()),
        }
    }

    /// `name` or `schema.name`.
    pub fn qualified_name(&mut self) -> Result<Vec<String>, DbError> {
        let mut parts = vec![self.name()?];
        if self.take(&Token::Period) {
            parts.push(self.name()?);
        }
        Ok(parts)
    }

    pub fn string(&mut self) -> Result<String, DbError> {
        match self.peek() {
            Some(Token::SingleQuotedString(text) | Token::DoubleQuotedString(text)) => {
                self.at += 1;
                Ok(text.clone())
            }
            _ => Err(self.error()),
        }
    }

    /// Advance to the first token outside parentheses and `CASE ... END` that
    /// `stop` accepts, or to the end.
    pub fn skip_until(&mut self, stop: impl Fn(&Cursor<'_>) -> bool) {
        let mut depth = 0usize;
        let mut cases = 0usize;
        while let Some(token) = self.peek() {
            if depth == 0 && cases == 0 && stop(self) {
                return;
            }
            match token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
                Token::Word(word) if word.quote_style.is_none() => {
                    let after_period = self
                        .at
                        .checked_sub(1)
                        .is_some_and(|at| self.lexemes[at].token == Token::Period);
                    if !after_period && word.value.eq_ignore_ascii_case("CASE") {
                        cases += 1;
                    } else if !after_period && cases > 0 && word.value.eq_ignore_ascii_case("END") {
                        cases -= 1;
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
    }
}
