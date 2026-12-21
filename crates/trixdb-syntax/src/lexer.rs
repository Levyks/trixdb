//! Text to tokens.
//!
//! A token is its kind and its place in the text: nothing is copied while
//! lexing. What a literal or a quoted name denotes is decoded when the parser
//! puts it in the tree.

use smol_str::{SmolStr, SmolStrBuilder};
use trixdb_core::{DbError, SqlModes};

use crate::keyword::Kw;

/// Whose SQL a text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Oracle,
    /// MySQL under the session's modes, of which only the lexical ones matter.
    MySql(SqlModes),
}

impl Dialect {
    pub fn is_mysql(self) -> bool {
        matches!(self, Dialect::MySql(_))
    }

    pub fn is_oracle(self) -> bool {
        self == Dialect::Oracle
    }

    pub fn has(self, mode: u64) -> bool {
        matches!(self, Dialect::MySql(modes) if modes.has(mode))
    }
}

/// The version a `/*!NNNNN ... */` comment is compared with.
pub const MYSQL_VERSION_ID: u32 = 80_413;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tk {
    /// An unquoted word; [`Token::kw`] tells whether the grammar knows it.
    Word,
    QuotedName,
    Number,
    String,
    /// `N'...'`
    National,
    /// `q'[...]'`
    Quoting,
    /// `Nq'[...]'`
    NationalQuoting,
    /// `u'...'`
    Unicode,
    /// `x'...'`, `0x...`
    Hex,
    /// `b'...'`, `0b...`
    Bits,
    /// A bind parameter with its mark: `?`, `:1`, `:name`, `$name`.
    Bind,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Period,
    Semicolon,
    Colon,
    /// `:=`
    Assign,
    Eq,
    Ne,
    Lt,
    LtEq,
    Gt,
    GtEq,
    /// `<=>`
    NullSafeEq,
    /// `=>`
    FatArrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    /// `||`
    Concat,
    /// `&&`
    AndAnd,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    ShiftLeft,
    ShiftRight,
    /// `->`
    Arrow,
    /// `->>`
    LongArrow,
    At,
    /// A character no token starts with.
    Other,
    End,
}

/// One token: what it is and which bytes of the text it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: Tk,
    pub kw: Kw,
    pub start: u32,
    pub end: u32,
}

impl Token {
    pub fn text(self, sql: &str) -> &str {
        &sql[self.start as usize..self.end as usize]
    }

    pub fn is(self, kw: Kw) -> bool {
        self.kw == kw
    }

    /// Whether this is the unquoted word `word`, whatever the grammar knows.
    pub fn is_word(self, sql: &str, word: &str) -> bool {
        self.kind == Tk::Word && self.text(sql).eq_ignore_ascii_case(word)
    }
}

/// The tokens of `sql`, an [`Tk::End`] last.
pub fn lex(sql: &str, dialect: Dialect) -> Result<Vec<Token>, DbError> {
    if u32::try_from(sql.len()).is_err() {
        return Err(DbError::ResourceExceeded(
            "statement text is too long".into(),
        ));
    }
    let mut lexer = Lexer {
        sql,
        bytes: sql.as_bytes(),
        at: 0,
        dialect,
        // About one token every five bytes; a short text needs no regrowth.
        out: Vec::with_capacity(sql.len() / 5 + 8),
        versioned: 0,
    };
    lexer.run()?;
    Ok(lexer.out)
}

struct Lexer<'a> {
    sql: &'a str,
    bytes: &'a [u8],
    at: usize,
    dialect: Dialect,
    out: Vec<Token>,
    /// Open `/*! ... */`, whose contents are read as part of the statement.
    versioned: u32,
}

fn is_word_start(dialect: Dialect, c: char) -> bool {
    c.is_alphabetic()
        || dialect.is_mysql()
            && (matches!(c, '_' | '$' | '@') || !c.is_ascii() && !c.is_whitespace())
}

fn is_word_part(dialect: Dialect, c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '$' | '@')
        || c == '#' && dialect.is_oracle()
        || dialect.is_mysql() && !c.is_ascii() && !c.is_whitespace()
}

impl Lexer<'_> {
    fn byte(&self, ahead: usize) -> u8 {
        self.bytes.get(self.at + ahead).copied().unwrap_or(0)
    }

    fn char(&self) -> Option<char> {
        self.sql[self.at..].chars().next()
    }

    fn push(&mut self, kind: Tk, start: usize) {
        self.push_word(kind, Kw::None, start);
    }

    fn push_word(&mut self, kind: Tk, kw: Kw, start: usize) {
        self.out.push(Token {
            kind,
            kw,
            start: start as u32,
            end: self.at as u32,
        });
    }

    fn error(&self, what: &str, at: usize) -> DbError {
        syntax_at(self.sql, at, what)
    }

    fn run(&mut self) -> Result<(), DbError> {
        while self.at < self.bytes.len() {
            self.token()?;
        }
        if self.versioned > 0 {
            return Err(self.error(UNCLOSED_COMMENT, self.at));
        }
        let at = self.at;
        self.push(Tk::End, at);
        Ok(())
    }

    fn token(&mut self) -> Result<(), DbError> {
        let start = self.at;
        let mysql = self.dialect.is_mysql();
        let byte = self.bytes[start];
        let (kind, len) = match byte {
            b' ' | b'\t' | b'\r' | b'\n' => {
                self.at += 1;
                return Ok(());
            }
            b'-' if self.byte(1) == b'-' && self.starts_line_comment() => return self.line(),
            b'#' if mysql => return self.line(),
            b'/' if self.byte(1) == b'*' => return self.block(),
            b'*' if self.versioned > 0 && self.byte(1) == b'/' => {
                self.versioned -= 1;
                self.at += 2;
                return Ok(());
            }
            b'\'' => return self.quoted(Tk::String, 0),
            b'"' if mysql && !self.dialect.has(SqlModes::ANSI_QUOTES) => {
                return self.quoted(Tk::String, 0);
            }
            b'"' => return self.quoted(Tk::QuotedName, 0),
            b'`' if mysql => return self.quoted(Tk::QuotedName, 0),
            b'0'..=b'9' => return self.number_or_word(),
            b'.' if self.byte(1).is_ascii_digit() && !self.after_name() => return self.number(),
            b'(' => (Tk::LParen, 1),
            b')' => (Tk::RParen, 1),
            b'{' => (Tk::LBrace, 1),
            b'}' => (Tk::RBrace, 1),
            b'[' => (Tk::LBracket, 1),
            b']' => (Tk::RBracket, 1),
            b',' => (Tk::Comma, 1),
            b'.' => (Tk::Period, 1),
            b';' => (Tk::Semicolon, 1),
            b'?' => (Tk::Bind, 1),
            b':' if self.byte(1) == b'=' => (Tk::Assign, 2),
            b':' => return self.colon(),
            b'=' if self.byte(1) == b'>' => (Tk::FatArrow, 2),
            b'=' => (Tk::Eq, 1),
            b'!' if self.byte(1) == b'=' => (Tk::Ne, 2),
            b'!' => (Tk::Bang, 1),
            b'<' if mysql && self.byte(1) == b'=' && self.byte(2) == b'>' => (Tk::NullSafeEq, 3),
            b'<' => match self.byte(1) {
                b'=' => (Tk::LtEq, 2),
                b'>' => (Tk::Ne, 2),
                b'<' => (Tk::ShiftLeft, 2),
                _ => (Tk::Lt, 1),
            },
            b'>' => match self.byte(1) {
                b'=' => (Tk::GtEq, 2),
                b'>' => (Tk::ShiftRight, 2),
                _ => (Tk::Gt, 1),
            },
            b'+' => (Tk::Plus, 1),
            b'-' if mysql && self.byte(1) == b'>' => {
                if self.byte(2) == b'>' {
                    (Tk::LongArrow, 3)
                } else {
                    (Tk::Arrow, 2)
                }
            }
            b'-' => (Tk::Minus, 1),
            b'*' => (Tk::Star, 1),
            b'/' => (Tk::Slash, 1),
            b'%' => (Tk::Percent, 1),
            b'|' if self.byte(1) == b'|' => (Tk::Concat, 2),
            b'|' => (Tk::Pipe, 1),
            b'&' if self.byte(1) == b'&' => (Tk::AndAnd, 2),
            b'&' => (Tk::Amp, 1),
            b'^' if !mysql && self.byte(1) == b'=' => (Tk::Ne, 2),
            b'^' => (Tk::Caret, 1),
            b'~' => (Tk::Tilde, 1),
            b'$' if !mysql && self.name_follows(1) => {
                self.at += 1;
                self.take_word();
                (Tk::Bind, 0)
            }
            _ => return self.word(),
        };
        self.at += len;
        self.push(kind, start);
        Ok(())
    }

    /// `--` starts a comment in MySQL only before white space or a control
    /// character: `1--1` is a subtraction.
    fn starts_line_comment(&self) -> bool {
        !self.dialect.is_mysql() || self.byte(2) <= b' '
    }

    fn line(&mut self) -> Result<(), DbError> {
        let rest = &self.bytes[self.at..];
        self.at += rest
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(rest.len(), |found| found + 1);
        Ok(())
    }

    fn block(&mut self) -> Result<(), DbError> {
        if self.dialect.is_mysql() && self.byte(2) == b'!' {
            let digits = self.bytes[self.at + 3..]
                .iter()
                .take(6)
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let version = &self.sql[self.at + 3..self.at + 3 + digits];
            // Fewer digits belong to the contents.
            let known = digits < 5
                || version
                    .parse::<u32>()
                    .is_ok_and(|version| version <= MYSQL_VERSION_ID);
            if known {
                self.at += 3 + if digits < 5 { 0 } else { digits };
                self.versioned += 1;
                return Ok(());
            }
        }
        let body = self.at + 2;
        match self.sql[body..].find("*/") {
            Some(found) => {
                self.at = body + found + 2;
                Ok(())
            }
            None => Err(self.error(UNCLOSED_COMMENT, self.bytes.len())),
        }
    }

    /// Whether the text up to here is a name a period can qualify.
    fn after_name(&self) -> bool {
        self.out.last().is_some_and(|token| {
            token.end as usize == self.at && matches!(token.kind, Tk::Word | Tk::QuotedName)
        })
    }

    fn name_follows(&self, ahead: usize) -> bool {
        self.sql[self.at + ahead..]
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_alphanumeric())
    }

    /// A string or quoted name, `prefix` bytes before its opening quote.
    fn quoted(&mut self, kind: Tk, prefix: usize) -> Result<(), DbError> {
        let start = self.at;
        let open = start + prefix;
        let quote = self.bytes[open];
        let escapes = kind != Tk::QuotedName
            && self.dialect.is_mysql()
            && !self.dialect.has(SqlModes::NO_BACKSLASH_ESCAPES);
        let mut at = open + 1;
        loop {
            match self.bytes.get(at) {
                None => {
                    let what = if kind == Tk::QuotedName {
                        "unterminated quoted name"
                    } else {
                        "unterminated string literal"
                    };
                    return Err(self.error(what, open));
                }
                Some(byte) if *byte == quote => {
                    if self.bytes.get(at + 1) != Some(&quote) {
                        break;
                    }
                    at += 2;
                }
                Some(b'\\') if escapes => at += 2,
                Some(_) => at += 1,
            }
        }
        self.at = at + 1;
        self.push(kind, start);
        Ok(())
    }

    /// `q'[...]'`, `prefix` bytes before its quote.
    fn quoting(&mut self, kind: Tk, prefix: usize) -> Result<(), DbError> {
        let start = self.at;
        let body = start + prefix + 1;
        let delimiter = self.sql[body..].chars().next();
        let Some(open) = delimiter.filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n')) else {
            return Err(self.error("a q'' literal needs a delimiter", start));
        };
        let mut close = [0; 5];
        let len = closing(open).encode_utf8(&mut close).len();
        close[len] = b'\'';
        let text = body + open.len_utf8();
        let found = self.bytes[text..]
            .windows(len + 1)
            .position(|window| *window == close[..=len])
            .ok_or_else(|| self.error("unterminated string literal", start))?;
        self.at = text + found + len + 1;
        self.push(kind, start);
        Ok(())
    }

    /// Digits that may start a name in MySQL: `1st`, `t.2`.
    fn number_or_word(&mut self) -> Result<(), DbError> {
        let start = self.at;
        if self.dialect.is_mysql() {
            let radix = |byte: u8| match self.byte(1) {
                b'x' => byte.is_ascii_hexdigit(),
                _ => matches!(byte, b'0' | b'1'),
            };
            if self.bytes[start] == b'0' && matches!(self.byte(1), b'x' | b'b') {
                let digits = self.bytes[start + 2..]
                    .iter()
                    .take_while(|byte| radix(**byte))
                    .count();
                let after = self.sql[start + 2 + digits..].chars().next();
                if digits > 0 && !after.is_some_and(|c| is_word_part(self.dialect, c)) {
                    let kind = if self.byte(1) == b'x' {
                        Tk::Hex
                    } else {
                        Tk::Bits
                    };
                    self.at += 2 + digits;
                    self.push(kind, start);
                    return Ok(());
                }
            }
            let qualified = self
                .out
                .last()
                .is_some_and(|token| token.kind == Tk::Period && token.end as usize == start);
            let digits = self.bytes[start..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let rest = &self.sql[start + digits..];
            let word = rest
                .chars()
                .next()
                .is_some_and(|c| is_word_part(self.dialect, c))
                && !is_exponent(rest.as_bytes());
            if qualified || word {
                self.take_word();
                self.push(Tk::Word, start);
                return Ok(());
            }
        }
        self.number()
    }

    fn number(&mut self) -> Result<(), DbError> {
        let start = self.at;
        self.digits();
        if self.byte(0) == b'.' && self.byte(1) != b'.' {
            self.at += 1;
            self.digits();
        }
        if is_exponent(&self.bytes[self.at..]) {
            self.at += 2;
            self.digits();
        }
        self.push(Tk::Number, start);
        Ok(())
    }

    fn digits(&mut self) {
        while self.byte(0).is_ascii_digit() {
            self.at += 1;
        }
    }

    /// `:1`, `:name` and `:"Name"`. A colon with anything else after it, or
    /// before a fraction, is only a colon.
    fn colon(&mut self) -> Result<(), DbError> {
        let start = self.at;
        self.at += 1;
        if self.dialect.is_oracle() {
            let bind = match self.byte(0) {
                b'0'..=b'9' => {
                    self.digits();
                    let whole = self.byte(0) != b'.' && !is_exponent(&self.bytes[self.at..]);
                    whole && self.sql[start + 1..self.at].parse::<u32>().is_ok()
                }
                b'"' => {
                    self.quoted(Tk::QuotedName, 0)?;
                    self.out.pop();
                    true
                }
                _ => {
                    let named = self.char().is_some_and(|c| is_word_start(self.dialect, c));
                    if named {
                        self.take_word();
                    }
                    named
                }
            };
            if bind {
                self.push(Tk::Bind, start);
                return Ok(());
            }
            self.at = start + 1;
        }
        self.push(Tk::Colon, start);
        Ok(())
    }

    fn take_word(&mut self) {
        while let Some(byte) = self.bytes.get(self.at) {
            if byte.is_ascii_alphanumeric() || *byte == b'_' {
                self.at += 1;
                continue;
            }
            match self.char() {
                Some(c) if is_word_part(self.dialect, c) => self.at += c.len_utf8(),
                _ => return,
            }
        }
    }

    fn word(&mut self) -> Result<(), DbError> {
        let start = self.at;
        let Some(c) = self.char() else {
            return Ok(());
        };
        if c.is_whitespace() {
            self.at += c.len_utf8();
            return Ok(());
        }
        let mysql = self.dialect.is_mysql();
        // A letter that turns the string right behind it into another literal.
        if matches!(c, 'n' | 'N' | 'q' | 'Q' | 'u' | 'U' | 'x' | 'X' | 'b' | 'B') {
            let next = self.byte(1);
            match (c.to_ascii_lowercase(), next) {
                ('n', b'\'') => return self.quoted(Tk::National, 1),
                ('x', b'\'') => return self.quoted(Tk::Hex, 1),
                ('b', b'\'') if mysql => return self.quoted(Tk::Bits, 1),
                ('u', b'\'') if !mysql => return self.quoted(Tk::Unicode, 1),
                ('q', b'\'') if !mysql => return self.quoting(Tk::Quoting, 1),
                ('n', b'q' | b'Q') if !mysql && self.byte(2) == b'\'' => {
                    return self.quoting(Tk::NationalQuoting, 2);
                }
                _ => {}
            }
        }
        // Oracle names start with a letter; the engine's own `_rowid` is the
        // one exception.
        let hidden = c == '_'
            && !mysql
            && self.sql[start..]
                .get(..6)
                .is_some_and(|word| word.eq_ignore_ascii_case("_rowid"))
            && !self.sql[start + 6..]
                .chars()
                .next()
                .is_some_and(|c| is_word_part(self.dialect, c));
        if !hidden && !is_word_start(self.dialect, c) {
            self.at += c.len_utf8();
            self.push(if c == '@' { Tk::At } else { Tk::Other }, start);
            return Ok(());
        }
        self.at += c.len_utf8();
        self.take_word();
        let kw = Kw::of(&self.sql[start..self.at]);
        self.push_word(Tk::Word, kw, start);
        Ok(())
    }
}

const UNCLOSED_COMMENT: &str = "Unexpected EOF while in a multi-line comment";

/// Whether an exponent with digits starts here.
fn is_exponent(bytes: &[u8]) -> bool {
    matches!(
        bytes,
        [b'e' | b'E', b'0'..=b'9', ..] | [b'e' | b'E', b'+' | b'-', b'0'..=b'9', ..]
    )
}

fn closing(open: char) -> char {
    match open {
        '[' => ']',
        '{' => '}',
        '<' => '>',
        '(' => ')',
        other => other,
    }
}

/// `what` with the line and column of byte `at`.
pub fn syntax_at(sql: &str, at: usize, what: &str) -> DbError {
    let before = &sql[..sql.floor_char_boundary(at)];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    DbError::Syntax(format!("{what} at Line: {line}, Column: {column}"))
}

/// The value of a string, name or number token.
pub fn decode(sql: &str, token: Token, dialect: Dialect) -> Result<SmolStr, DbError> {
    let text = token.text(sql);
    match token.kind {
        Tk::QuotedName => Ok(undouble(text)),
        Tk::String => Ok(string(text, dialect)),
        Tk::National => Ok(string(&text[1..], dialect)),
        Tk::Hex | Tk::Bits => Ok(match text.as_bytes()[1] {
            b'\'' => SmolStr::new(&text[2..text.len() - 1]),
            _ => SmolStr::new(&text[2..]),
        }),
        Tk::Quoting | Tk::NationalQuoting => {
            let body = &text[text.find('\'').map_or(0, |at| at + 1)..text.len() - 1];
            let mut chars = body.chars();
            chars.next();
            chars.next_back();
            Ok(SmolStr::new(chars.as_str()))
        }
        Tk::Unicode => unicode(&undouble(&text[1..])),
        _ => Ok(SmolStr::new(text)),
    }
}

/// `text` without its quotes, doubled ones single.
fn undouble(text: &str) -> SmolStr {
    let quote = text.as_bytes()[0];
    let body = &text[1..text.len() - 1];
    if !body.as_bytes().contains(&quote) {
        return SmolStr::new(body);
    }
    let mut out = SmolStrBuilder::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == quote as char {
            chars.next();
        }
    }
    out.finish()
}

fn string(text: &str, dialect: Dialect) -> SmolStr {
    let escapes = dialect.is_mysql() && !dialect.has(SqlModes::NO_BACKSLASH_ESCAPES);
    if !escapes || !text.as_bytes().contains(&b'\\') {
        return undouble(text);
    }
    let quote = text.as_bytes()[0] as char;
    let mut out = SmolStrBuilder::new();
    let mut chars = text[1..text.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            if c == quote {
                chars.next();
            }
            continue;
        }
        match chars.next() {
            Some('0') => out.push('\0'),
            Some('b') => out.push('\u{8}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('Z') => out.push('\u{1a}'),
            // Kept for the pattern the string may become.
            Some(c @ ('%' | '_')) => {
                out.push('\\');
                out.push(c);
            }
            Some(c) => out.push(c),
            None => out.push('\\'),
        }
    }
    out.finish()
}

/// `u'...'`: `\hhhh` is one UTF-16 unit and `\\` a backslash.
fn unicode(raw: &str) -> Result<SmolStr, DbError> {
    let mut units = Vec::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            continue;
        }
        let first = chars.next().ok_or_else(|| {
            DbError::Syntax("unterminated Unicode escape in u'...' literal".into())
        })?;
        if first == '\\' {
            units.push(u16::from(b'\\'));
            continue;
        }
        let mut unit = first.to_digit(16).ok_or_else(|| {
            DbError::Syntax(
                "Unicode escape in u'...' literal needs '\\' or four hexadecimal digits".into(),
            )
        })?;
        for _ in 0..3 {
            let digit = chars.next().and_then(|c| c.to_digit(16)).ok_or_else(|| {
                DbError::Syntax(
                    "Unicode escape in u'...' literal needs four hexadecimal digits".into(),
                )
            })?;
            unit = unit * 16 + digit;
        }
        units.push(unit as u16);
    }
    String::from_utf16(&units).map(SmolStr::from).map_err(|_| {
        DbError::Syntax("u'...' literal contains an invalid Unicode code unit sequence".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MYSQL: Dialect = Dialect::MySql(SqlModes::DEFAULT);

    fn read(sql: &str, dialect: Dialect) -> Vec<(Tk, String)> {
        let mut out: Vec<_> = lex(sql, dialect)
            .unwrap()
            .into_iter()
            .map(|token| {
                let value = decode(sql, token, dialect).unwrap().to_string();
                (token.kind, value)
            })
            .collect();
        assert_eq!(out.pop().unwrap().0, Tk::End);
        out
    }

    fn values(sql: &str, dialect: Dialect) -> Vec<String> {
        read(sql, dialect)
            .into_iter()
            .map(|(_, value)| value)
            .collect()
    }

    #[test]
    fn a_token_is_small() {
        assert_eq!(size_of::<Token>(), 12);
    }

    #[test]
    fn literals_of_oracle() {
        assert_eq!(
            read(
                "'it''s' q'[a]b]' Q'!x'y!' N'n' nq'(z)' u'\\00e9' x'0F'",
                Dialect::Oracle
            ),
            [
                (Tk::String, "it's".into()),
                (Tk::Quoting, "a]b".into()),
                (Tk::Quoting, "x'y".into()),
                (Tk::National, "n".into()),
                (Tk::NationalQuoting, "z".into()),
                (Tk::Unicode, "é".into()),
                (Tk::Hex, "0F".into()),
            ]
        );
        assert_eq!(values("q'é€é'", Dialect::Oracle), ["€"]);
        for bad in ["'a", "\"a", "q'[a'", "q' a '", "q'", "/* a", "x'1"] {
            assert!(lex(bad, Dialect::Oracle).is_err(), "{bad}");
        }
    }

    #[test]
    fn literals_of_mysql_follow_the_modes() {
        assert_eq!(values(r#"'a\n\%\q\'' "d""q""#, MYSQL), ["a\n\\%q'", "d\"q"]);
        assert_eq!(
            read("0x1F 0b10 b'01' 0xZ 1st `a``b`", MYSQL),
            [
                (Tk::Hex, "1F".into()),
                (Tk::Bits, "10".into()),
                (Tk::Bits, "01".into()),
                (Tk::Word, "0xZ".into()),
                (Tk::Word, "1st".into()),
                (Tk::QuotedName, "a`b".into()),
            ]
        );
        let raw = Dialect::MySql(SqlModes(
            SqlModes::NO_BACKSLASH_ESCAPES | SqlModes::ANSI_QUOTES,
        ));
        assert_eq!(
            read(r#"'a\' "n""#, raw),
            [(Tk::String, "a\\".into()), (Tk::QuotedName, "n".into())]
        );
    }

    #[test]
    fn numbers_and_qualified_names() {
        let kinds = |sql, dialect| -> Vec<Tk> {
            read(sql, dialect)
                .into_iter()
                .map(|(kind, _)| kind)
                .collect()
        };
        assert_eq!(values("1 1.5 .5 1. 1e3 1.5E-2", Dialect::Oracle).len(), 6);
        assert_eq!(kinds("t.5", MYSQL), [Tk::Word, Tk::Period, Tk::Word]);
        assert_eq!(
            kinds("1..5", Dialect::Oracle),
            [Tk::Number, Tk::Period, Tk::Number]
        );
        assert_eq!(kinds("1ex", Dialect::Oracle), [Tk::Number, Tk::Word]);
    }

    #[test]
    fn comments() {
        assert_eq!(
            values("a /* 'x */ b -- 'c\n d", Dialect::Oracle),
            ["a", "b", "d"]
        );
        assert_eq!(values("1--1", MYSQL), ["1", "-", "-", "1"]);
        assert_eq!(values("1 # '\n 2 -- '", MYSQL), ["1", "2"]);
        assert_eq!(
            values("1 /*! + 1 */ /*!80000 + 2 */ /*!99999 'x */", MYSQL).len(),
            5
        );
        assert!(lex("1 /*! + 1", MYSQL).is_err());
    }

    #[test]
    fn binds() {
        let binds = |sql: &str, dialect| -> Vec<String> {
            read(sql, dialect)
                .into_iter()
                .filter(|(kind, _)| *kind == Tk::Bind)
                .map(|(_, value)| value)
                .collect()
        };
        assert_eq!(
            binds(
                ":a :1 ':b' ? : c :\"D e\" $f /* :g */ :1.5 a:=1",
                Dialect::Oracle
            ),
            [":a", ":1", "?", ":\"D e\"", "$f"]
        );
        assert_eq!(binds(":a ? $b '?'", MYSQL), ["?"]);
    }

    #[test]
    fn errors_name_the_line_and_column() {
        assert_eq!(
            lex("é\n é 'x", Dialect::Oracle).unwrap_err().to_string(),
            "syntax error: unterminated string literal at Line: 2, Column: 4"
        );
    }
}
