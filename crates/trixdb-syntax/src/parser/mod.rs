//! Recursive descent over the tokens of one text.

mod ddl;
mod dml;
mod expr;
mod query;
mod statement;
mod types;

use smallvec::SmallVec;
use smol_str::SmolStr;
use trixdb_core::DbError;

use crate::ast::{Ident, ObjectName, Span, Value};
use crate::keyword::Kw;
use crate::lexer::{self, Dialect, Tk, Token};

pub(crate) type Result<T> = std::result::Result<T, DbError>;

/// How many levels a tree may have. A level costs a few kilobytes of stack
/// while it is compiled, and threads of one megabyte run statements.
pub const MAX_DEPTH: usize = 128;

/// Chains of an associative operator up to this length stay as written; longer
/// ones become balanced trees over the same operands in the same order.
const SHORT_CHAIN: usize = 16;

pub fn too_deep() -> DbError {
    DbError::ResourceExceeded(format!(
        "expression is too complex: more than {MAX_DEPTH} nested operations"
    ))
}

/// A cursor over the tokens of `sql` that builds trees.
#[derive(Clone)]
pub struct Parser<'a> {
    sql: &'a str,
    dialect: Dialect,
    tokens: Vec<Token>,
    at: usize,
    /// The bind parameters read so far, as [`Value::Bind`] counts them.
    binds: Vec<Span>,
    /// The levels of the highest tree completed inside the node being built.
    height: usize,
    /// Calls open around the cursor.
    nesting: usize,
    /// Inside `CONNECT BY`, where `PRIOR` is an operator.
    connect_by: bool,
}

impl<'a> Parser<'a> {
    pub fn new(sql: &'a str, dialect: Dialect) -> Result<Self> {
        Ok(Self {
            sql,
            dialect,
            tokens: lexer::lex(sql, dialect)?,
            at: 0,
            binds: Vec::new(),
            height: 0,
            nesting: 0,
            connect_by: false,
        })
    }

    /// A parser over some tokens of `sql`, which another cursor has read.
    pub fn over(sql: &'a str, dialect: Dialect, tokens: &[Token]) -> Self {
        let end = tokens.last().map_or(0, |token| token.end);
        let mut tokens = tokens.to_vec();
        tokens.push(Token {
            kind: Tk::End,
            kw: Kw::None,
            start: end,
            end,
        });
        Self {
            sql,
            dialect,
            tokens,
            at: 0,
            binds: Vec::new(),
            height: 0,
            nesting: 0,
            connect_by: false,
        }
    }

    pub fn sql(&self) -> &'a str {
        self.sql
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// The places of the bind parameters of what was parsed, in text order.
    pub fn take_binds(&mut self) -> Vec<Span> {
        std::mem::take(&mut self.binds)
    }

    /// The tokens from the cursor on, the end included.
    pub fn rest(&self) -> &[Token] {
        &self.tokens[self.at..]
    }

    pub fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    /// The index of the next token.
    pub fn position(&self) -> usize {
        self.at
    }

    /// Go back to `position`, forgetting the binds read since.
    pub fn rewind(&mut self, position: usize) {
        self.at = position;
        let start = self.tokens[position].start;
        self.binds.retain(|bind| bind.start < start);
    }

    pub fn peek(&self) -> Token {
        self.tokens[self.at]
    }

    /// The token `ahead` places after the next one.
    pub fn nth(&self, ahead: usize) -> Token {
        let last = self.tokens.len() - 1;
        self.tokens[(self.at + ahead).min(last)]
    }

    pub fn kind(&self) -> Tk {
        self.peek().kind
    }

    pub fn kw(&self) -> Kw {
        self.peek().kw
    }

    pub fn is_kw(&self, kw: Kw) -> bool {
        self.peek().kw == kw
    }

    /// Whether the next tokens are the words `words`.
    pub fn are_kw(&self, words: &[Kw]) -> bool {
        words
            .iter()
            .enumerate()
            .all(|(ahead, kw)| self.nth(ahead).kw == *kw)
    }

    /// Whether the next token is the unquoted word `word`.
    pub fn is_word(&self, word: &str) -> bool {
        self.peek().is_word(self.sql, word)
    }

    pub fn text(&self, token: Token) -> &'a str {
        token.text(self.sql)
    }

    /// Take the next token. The end is never passed.
    pub fn advance(&mut self) -> Token {
        let token = self.peek();
        if token.kind != Tk::End {
            self.at += 1;
        }
        token
    }

    pub fn eat(&mut self, kind: Tk) -> bool {
        let found = self.kind() == kind;
        if found {
            self.advance();
        }
        found
    }

    pub fn eat_kw(&mut self, kw: Kw) -> bool {
        let found = self.is_kw(kw);
        if found {
            self.at += 1;
        }
        found
    }

    /// Take the words `words` if all of them follow.
    pub fn eat_kws(&mut self, words: &[Kw]) -> bool {
        let found = self.are_kw(words);
        if found {
            self.at += words.len();
        }
        found
    }

    pub fn eat_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        if found {
            self.at += 1;
        }
        found
    }

    pub fn expect(&mut self, kind: Tk) -> Result<Token> {
        if self.kind() == kind {
            return Ok(self.advance());
        }
        Err(self.expected(symbol(kind)))
    }

    pub fn expect_kw(&mut self, kw: Kw) -> Result<()> {
        if self.eat_kw(kw) {
            return Ok(());
        }
        Err(self.expected(kw.text()))
    }

    pub fn expect_kws(&mut self, words: &[Kw]) -> Result<()> {
        words.iter().try_for_each(|kw| self.expect_kw(*kw))
    }

    pub fn expect_word(&mut self, word: &str) -> Result<()> {
        if self.eat_word(word) {
            return Ok(());
        }
        Err(self.expected(word))
    }

    /// The error of finding the next token where `what` belongs.
    pub fn expected(&self, what: &str) -> DbError {
        self.expected_at(what, self.peek())
    }

    pub fn expected_at(&self, what: &str, token: Token) -> DbError {
        let found = match token.kind {
            Tk::End => "EOF",
            _ => self.text(token),
        };
        lexer::syntax_at(
            self.sql,
            token.start as usize,
            &format!("Expected: {what}, found: {found}"),
        )
    }

    pub fn at_end(&self) -> bool {
        self.kind() == Tk::End
    }

    /// Refuse anything but semicolons after the statement.
    pub fn finish(&mut self) -> Result<()> {
        while self.eat(Tk::Semicolon) {}
        if self.at_end() {
            return Ok(());
        }
        Err(self.expected("end of statement"))
    }

    /// The text from token `first` to the last one taken.
    pub fn span_from(&self, first: usize) -> Span {
        let start = self.tokens[first].start;
        let end = match self.at.checked_sub(1) {
            Some(last) if last >= first => self.tokens[last].end,
            _ => start,
        };
        Span { start, end }
    }

    pub fn text_from(&self, first: usize) -> &'a str {
        self.span_from(first).text(self.sql)
    }

    fn decode(&self, token: Token) -> Result<SmolStr> {
        lexer::decode(self.sql, token, self.dialect)
    }

    /// A name: any word, or a quoted one.
    pub fn parse_ident(&mut self) -> Result<Ident> {
        let token = self.peek();
        let name = match token.kind {
            Tk::Word => Ident {
                start: token.start,
                ..Ident::new(self.text(token))
            },
            Tk::QuotedName => self.quoted_name(token)?,
            _ => return Err(self.expected("identifier")),
        };
        self.at += 1;
        Ok(name)
    }

    fn quoted_name(&self, token: Token) -> Result<Ident> {
        // MySQL compares a name the same way whatever quotes it.
        let quote = if self.dialect.is_mysql() { '`' } else { '"' };
        Ok(Ident {
            value: self.decode(token)?,
            quote_style: Some(quote),
            start: token.start,
        })
    }

    fn names(&self) -> bool {
        matches!(self.kind(), Tk::Word | Tk::QuotedName)
    }

    pub fn parse_object_name(&mut self) -> Result<ObjectName> {
        let mut parts = SmallVec::from_buf([self.parse_ident()?]);
        while self.eat(Tk::Period) {
            parts.push(self.parse_ident()?);
        }
        Ok(ObjectName(parts))
    }

    /// The value of a character literal of the database's own set.
    pub fn parse_string(&mut self) -> Result<SmolStr> {
        let token = self.peek();
        if !matches!(token.kind, Tk::String | Tk::Quoting) {
            return Err(self.expected("string literal"));
        }
        self.at += 1;
        self.decode(token)
    }

    pub fn parse_uint(&mut self) -> Result<u64> {
        let token = self.peek();
        if token.kind == Tk::Number
            && let Ok(number) = self.text(token).parse()
        {
            self.at += 1;
            return Ok(number);
        }
        Err(self.expected("literal int"))
    }

    /// A literal or bind parameter.
    pub fn parse_value(&mut self) -> Result<Value> {
        let token = self.peek();
        let value = match token.kind {
            Tk::Number => Value::Number(SmolStr::new(self.text(token))),
            Tk::String | Tk::Quoting => Value::String(self.decode(token)?),
            Tk::National | Tk::NationalQuoting | Tk::Unicode => {
                Value::National(self.decode(token)?)
            }
            Tk::Hex => Value::Hex(self.decode(token)?),
            Tk::Bits => Value::Bits(self.decode(token)?),
            Tk::Bind => {
                self.binds.push(Span {
                    start: token.start,
                    end: token.end,
                });
                Value::Bind(self.binds.len() as u32 - 1)
            }
            Tk::Word => match token.kw {
                Kw::Null => Value::Null,
                Kw::True => Value::Boolean(true),
                Kw::False => Value::Boolean(false),
                _ => return Err(self.expected("a value")),
            },
            _ => return Err(self.expected("a value")),
        };
        self.at += 1;
        Ok(value)
    }

    /// `item, item, ...`
    pub fn comma_separated<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.eat(Tk::Comma) {
            items.push(item(self)?);
        }
        Ok(items)
    }

    /// `(item, item, ...)`
    pub fn parenthesized<T>(&mut self, item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        self.expect(Tk::LParen)?;
        let items = self.comma_separated(item)?;
        self.expect(Tk::RParen)?;
        Ok(items)
    }

    /// `(name, name, ...)`
    pub fn parse_names(&mut self) -> Result<Vec<Ident>> {
        self.parenthesized(Self::parse_ident)
    }

    /// [`Self::parse_names`], or nothing when no parenthesis follows.
    fn optional_names(&mut self) -> Result<Vec<Ident>> {
        if self.kind() == Tk::LParen {
            self.parse_names()
        } else {
            Ok(Vec::new())
        }
    }

    /// The offset of the token after the parenthesis that closes the one
    /// `ahead` places on.
    fn after_group(&self, ahead: usize) -> usize {
        let mut depth = 0usize;
        for (index, token) in self.rest()[ahead..].iter().enumerate() {
            match token.kind {
                Tk::LParen => depth += 1,
                Tk::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return ahead + index + 1;
                    }
                }
                _ => {}
            }
        }
        self.rest().len() - 1
    }

    /// Run `parse` one call deeper, on a stack that has room for it.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        const RED_ZONE: usize = 64 << 10;
        const SEGMENT: usize = 1 << 20;
        if self.nesting >= MAX_DEPTH {
            return Err(too_deep());
        }
        self.nesting += 1;
        let parsed = stacker::maybe_grow(RED_ZONE, SEGMENT, || parse(self));
        self.nesting -= 1;
        parsed
    }

    /// Set the height of the node just built.
    fn rise(&mut self, height: usize) -> Result<()> {
        if height > MAX_DEPTH {
            return Err(too_deep());
        }
        self.height = height;
        Ok(())
    }
}

/// The operands of a long associative chain, joined into a balanced tree.
/// Every operand comes with its height; a link adds `step`.
fn balance<T>(mut operands: Vec<(T, usize)>, step: usize, join: impl Fn(T, T) -> T) -> (T, usize) {
    let link =
        |(left, lh): (T, usize), (right, rh): (T, usize)| (join(left, right), lh.max(rh) + step);
    if operands.len() <= SHORT_CHAIN + 1 {
        return operands
            .into_iter()
            .reduce(link)
            .expect("a chain has operands");
    }
    while operands.len() > 1 {
        let mut halved = Vec::with_capacity(operands.len().div_ceil(2));
        let mut pairs = operands.into_iter();
        while let Some(left) = pairs.next() {
            halved.push(match pairs.next() {
                Some(right) => link(left, right),
                None => left,
            });
        }
        operands = halved;
    }
    operands.pop().expect("a chain has operands")
}

fn symbol(kind: Tk) -> &'static str {
    match kind {
        Tk::Word | Tk::QuotedName => "identifier",
        Tk::Number => "a number",
        Tk::String | Tk::National | Tk::Quoting | Tk::NationalQuoting | Tk::Unicode => {
            "string literal"
        }
        Tk::Hex | Tk::Bits => "a literal",
        Tk::Bind => "a bind parameter",
        Tk::LParen => "(",
        Tk::RParen => ")",
        Tk::LBrace => "{",
        Tk::RBrace => "}",
        Tk::LBracket => "[",
        Tk::RBracket => "]",
        Tk::Comma => ",",
        Tk::Period => ".",
        Tk::Semicolon => ";",
        Tk::Colon => ":",
        Tk::Assign => ":=",
        Tk::Eq => "=",
        Tk::Ne => "<>",
        Tk::Lt => "<",
        Tk::LtEq => "<=",
        Tk::Gt => ">",
        Tk::GtEq => ">=",
        Tk::NullSafeEq => "<=>",
        Tk::FatArrow => "=>",
        Tk::Plus => "+",
        Tk::Minus => "-",
        Tk::Star => "*",
        Tk::Slash => "/",
        Tk::Percent => "%",
        Tk::Concat => "||",
        Tk::AndAnd => "&&",
        Tk::Amp => "&",
        Tk::Pipe => "|",
        Tk::Caret => "^",
        Tk::Tilde => "~",
        Tk::Bang => "!",
        Tk::ShiftLeft => "<<",
        Tk::ShiftRight => ">>",
        Tk::Arrow => "->",
        Tk::LongArrow => "->>",
        Tk::At => "@",
        Tk::Other => "a token",
        Tk::End => "end of statement",
    }
}
