//! The tokens of stored code with their place in the text, and the cursor the
//! block parser reads them through.

use trixdb_core::{DbError, SqlModes};
use trixdb_syntax::SmolStr;
use trixdb_syntax::{Dialect, Tk, Token, lexer};

/// The tokens of `text`, written under `modes`, without the end.
pub fn lex(text: &str, modes: SqlModes) -> Result<Vec<Token>, DbError> {
    let mut tokens = lexer::lex(text, Dialect::MySql(modes))?;
    tokens.pop();
    Ok(tokens)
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
    pub lexemes: &'a [Token],
    pub at: usize,
    modes: SqlModes,
}

impl<'a> Cursor<'a> {
    pub fn new(text: &'a str, lexemes: &'a [Token], modes: SqlModes) -> Self {
        Self {
            text,
            lexemes,
            at: 0,
            modes,
        }
    }

    /// Another cursor at `at` that ends before the token `to`.
    pub fn within(&self, at: usize, to: usize) -> Self {
        Self {
            at,
            lexemes: &self.lexemes[..to],
            ..*self
        }
    }

    pub fn peek(&self) -> Option<Tk> {
        self.peek_at(0)
    }

    pub fn peek_at(&self, ahead: usize) -> Option<Tk> {
        self.lexemes.get(self.at + ahead).map(|token| token.kind)
    }

    /// The name `token` is, quoted or not.
    pub fn name_of(&self, token: Token) -> Option<SmolStr> {
        match token.kind {
            Tk::Word => Some(token.text(self.text).into()),
            Tk::QuotedName => self.decode(token),
            _ => None,
        }
    }

    /// The text of the string `token` is.
    pub fn string_of(&self, token: Token) -> Option<SmolStr> {
        (token.kind == Tk::String)
            .then(|| self.decode(token))
            .flatten()
    }

    fn decode(&self, token: Token) -> Option<SmolStr> {
        lexer::decode(self.text, token, Dialect::MySql(self.modes)).ok()
    }

    /// The unquoted word `ahead` tokens on, as written.
    pub fn written(&self, ahead: usize) -> Option<&'a str> {
        let token = self.lexemes.get(self.at + ahead)?;
        (token.kind == Tk::Word).then(|| token.text(self.text))
    }

    /// The name `ahead` tokens on, quoted or not.
    pub fn name_at(&self, ahead: usize) -> Option<SmolStr> {
        self.name_of(*self.lexemes.get(self.at + ahead)?)
    }

    pub fn done(&self) -> bool {
        self.at >= self.lexemes.len()
    }

    /// Where the next token starts in the text.
    pub fn offset(&self) -> usize {
        self.lexemes
            .get(self.at)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    /// The text of the tokens from `from` up to the cursor.
    pub fn span(&self, from: usize) -> (usize, usize) {
        match (self.lexemes.get(from), self.at.checked_sub(1)) {
            (Some(first), Some(last)) if last >= from => {
                (first.start as usize, self.lexemes[last].end as usize)
            }
            _ => (self.offset(), self.offset()),
        }
    }

    pub fn error(&self) -> DbError {
        syntax_error(self.text, self.offset())
    }

    /// The upper-cased unquoted word `ahead` tokens on.
    pub fn word_at(&self, ahead: usize) -> Option<String> {
        self.written(ahead).map(str::to_ascii_uppercase)
    }

    pub fn is_word(&self, ahead: usize, wanted: &str) -> bool {
        self.written(ahead)
            .is_some_and(|word| word.eq_ignore_ascii_case(wanted))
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

    pub fn take(&mut self, wanted: Tk) -> bool {
        let found = self.peek() == Some(wanted);
        if found {
            self.at += 1;
        }
        found
    }

    pub fn expect(&mut self, wanted: Tk) -> Result<(), DbError> {
        if self.take(wanted) {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    /// A name that is not a user variable.
    pub fn name(&mut self) -> Result<String, DbError> {
        if self.written(0).is_some_and(|word| word.starts_with('@')) {
            return Err(self.error());
        }
        let name = self.name_at(0).ok_or_else(|| self.error())?;
        self.at += 1;
        Ok(name.into())
    }

    /// `name` or `schema.name`.
    pub fn qualified_name(&mut self) -> Result<Vec<String>, DbError> {
        let mut parts = vec![self.name()?];
        if self.take(Tk::Period) {
            parts.push(self.name()?);
        }
        Ok(parts)
    }

    pub fn string(&mut self) -> Result<String, DbError> {
        let text = self
            .lexemes
            .get(self.at)
            .and_then(|token| self.string_of(*token))
            .ok_or_else(|| self.error())?;
        self.at += 1;
        Ok(text.into())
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
                Tk::LParen => depth += 1,
                Tk::RParen => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
                Tk::Word => {
                    let after_period = self
                        .at
                        .checked_sub(1)
                        .is_some_and(|at| self.lexemes[at].kind == Tk::Period);
                    if !after_period && self.is_word(0, "CASE") {
                        cases += 1;
                    } else if !after_period && cases > 0 && self.is_word(0, "END") {
                        cases -= 1;
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
    }
}
