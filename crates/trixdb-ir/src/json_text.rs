//! JSON text. One reader builds the documents of both vendors, each with its
//! own numbers, member order and nesting limit. [`Json`] keeps a document as it
//! was written, for Oracle and `JSON_TABLE`. The MySQL one normalizes it.

use std::fmt::{self, Write as _};

use indexmap::IndexMap;

/// Why and where a text is no document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    pub reason: &'static str,
    pub at: usize,
}

type Read<T> = Result<T, Malformed>;

/// What the reader builds.
pub trait Document: Sized {
    /// The deepest value, the document itself being at 1.
    const MAX_DEPTH: usize;
    /// The deepest array or object.
    const MAX_NESTING: usize;

    fn null() -> Self;
    fn bool(value: bool) -> Self;
    fn string(text: String) -> Self;
    fn array(items: Vec<Self>) -> Self;
    /// The members as written, repeated names included.
    fn object(members: Vec<(String, Self)>) -> Self;
    /// `text` follows the grammar of a JSON number.
    fn number(text: &str) -> Result<Self, &'static str>;
}

/// Read a whole text as one document.
pub fn read<D: Document>(text: &str) -> Read<D> {
    let mut parser = Parser { text, at: 0 };
    let value = parser.value(1)?;
    parser.space();
    if parser.at < text.len() {
        return parser.fail("The document root must not be followed by other values.");
    }
    Ok(value)
}

/// Read the string literal whose quotation mark is at `at`, and where it ends.
pub fn read_string(text: &str, at: usize) -> Read<(String, usize)> {
    let mut parser = Parser { text, at };
    let string = parser.string()?;
    Ok((string, parser.at))
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn fail<T>(&self, reason: &'static str) -> Read<T> {
        Err(Malformed {
            reason,
            at: self.at,
        })
    }

    fn value<D: Document>(&mut self, depth: usize) -> Read<D> {
        const TOO_DEEP: &str = "The JSON document exceeds the maximum depth.";
        if depth > D::MAX_DEPTH {
            return self.fail(TOO_DEEP);
        }
        self.space();
        match self.peek() {
            None => self.fail("The document is empty."),
            Some(b'{' | b'[') if depth > D::MAX_NESTING => self.fail(TOO_DEEP),
            Some(b'{') => {
                self.at += 1;
                let mut members = Vec::new();
                self.space();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(D::object(members));
                }
                loop {
                    self.space();
                    if self.peek() != Some(b'"') {
                        return self.fail("Missing a name for object member.");
                    }
                    let name = self.string()?;
                    self.space();
                    if self.peek() != Some(b':') {
                        return self.fail("Missing a colon after a name of object member.");
                    }
                    self.at += 1;
                    let value = self.value(depth + 1)?;
                    members.push((name, value));
                    self.space();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(D::object(members));
                        }
                        _ => {
                            return self.fail("Missing a comma or '}' after an object member.");
                        }
                    }
                }
            }
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(D::array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(D::array(items));
                        }
                        _ => {
                            return self.fail("Missing a comma or ']' after an array element.");
                        }
                    }
                }
            }
            Some(b'"') => self.string().map(D::string),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => {
                let rest = &self.text.as_bytes()[self.at..];
                let (len, value) = if rest.starts_with(b"true") {
                    (4, D::bool(true))
                } else if rest.starts_with(b"false") {
                    (5, D::bool(false))
                } else if rest.starts_with(b"null") {
                    (4, D::null())
                } else {
                    return self.fail("Invalid value.");
                };
                self.at += len;
                Ok(value)
            }
        }
    }

    fn string(&mut self) -> Read<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.at..];
            let Some(stop) = rest.find(['"', '\\']) else {
                return self.fail("Missing a closing quotation mark in string.");
            };
            let plain = &rest[..stop];
            if let Some(control) = plain.bytes().position(|b| b < 0x20) {
                self.at += control;
                return self.fail("Invalid encoding in string.");
            }
            out.push_str(plain);
            self.at += stop + 1;
            if rest.as_bytes()[stop] == b'"' {
                return Ok(out);
            }
            let escape = self.peek();
            self.at += 1;
            out.push(match escape {
                Some(b'"') => '"',
                Some(b'\\') => '\\',
                Some(b'/') => '/',
                Some(b'b') => '\u{8}',
                Some(b'f') => '\u{c}',
                Some(b'n') => '\n',
                Some(b'r') => '\r',
                Some(b't') => '\t',
                Some(b'u') => self.unicode()?,
                _ => {
                    self.at -= 1;
                    return self.fail("Invalid escape character in string.");
                }
            });
        }
    }

    /// The four hexadecimal digits of a `\u` escape.
    fn unit(&mut self) -> Read<u32> {
        let digits = self.text.as_bytes().get(self.at..self.at + 4);
        let unit = digits.and_then(|digits| {
            digits.iter().try_fold(0, |unit, digit| {
                Some(unit * 16 + char::from(*digit).to_digit(16)?)
            })
        });
        match unit {
            Some(unit) => {
                self.at += 4;
                Ok(unit)
            }
            None => self.fail("Incorrect hex digit after \\u escape in string."),
        }
    }

    fn unicode(&mut self) -> Read<char> {
        const UNPAIRED: &str = "The surrogate pair in string is invalid.";
        let first = self.unit()?;
        let code = if (0xD800..0xDC00).contains(&first) {
            if !self.text.as_bytes()[self.at..].starts_with(b"\\u") {
                return self.fail(UNPAIRED);
            }
            self.at += 2;
            let second = self.unit()?;
            if !(0xDC00..0xE000).contains(&second) {
                return self.fail(UNPAIRED);
            }
            0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00)
        } else {
            first
        };
        match char::from_u32(code) {
            Some(c) => Ok(c),
            None => self.fail(UNPAIRED),
        }
    }

    fn digits(&mut self) -> usize {
        let from = self.at;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        self.at - from
    }

    fn number<D: Document>(&mut self) -> Read<D> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
        } else if self.digits() == 0 {
            return self.fail("Invalid value.");
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return self.fail("Miss fraction part in number.");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return self.fail("Miss exponent in number.");
            }
        }
        match D::number(&self.text[start..self.at]) {
            Ok(number) => Ok(number),
            Err(reason) => {
                self.at = start;
                self.fail(reason)
            }
        }
    }
}

/// `text` as a JSON string literal.
pub fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A document as written: numbers keep their digits and objects the order of
/// their members. The last of equal names wins, in the place of the first.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Its text, with the exponent as `e+n` or `e-n`.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(IndexMap<String, Json>),
}

impl Document for Json {
    const MAX_DEPTH: usize = 128;
    const MAX_NESTING: usize = 127;

    fn null() -> Self {
        Self::Null
    }

    fn bool(value: bool) -> Self {
        Self::Bool(value)
    }

    fn string(text: String) -> Self {
        Self::String(text)
    }

    fn array(items: Vec<Self>) -> Self {
        Self::Array(items)
    }

    fn object(members: Vec<(String, Self)>) -> Self {
        Self::Object(members.into_iter().collect())
    }

    fn number(text: &str) -> Result<Self, &'static str> {
        Ok(Self::Number(match text.split_once(['e', 'E']) {
            None => text.to_string(),
            Some((mantissa, exponent)) => {
                let sign = if exponent.starts_with(['+', '-']) {
                    ""
                } else {
                    "+"
                };
                format!("{mantissa}e{sign}{exponent}")
            }
        }))
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        self.print(&mut out);
        f.write_str(&out)
    }
}

impl Json {
    fn print(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Number(text) => out.push_str(text),
            Self::String(text) => quote(text, out),
            Self::Array(items) => {
                out.push('[');
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    item.print(out);
                }
                out.push(']');
            }
            Self::Object(members) => {
                out.push('{');
                for (at, (name, value)) in members.iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    quote(name, out);
                    out.push(':');
                    value.print(out);
                }
                out.push('}');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(text: &str) -> Option<String> {
        read::<Json>(text).ok().map(|document| document.to_string())
    }

    #[test]
    fn a_document_keeps_its_numbers_and_the_order_of_its_members() {
        for (text, expected) in [
            (
                r#"{"b" : 1.10, "a":[ -0, 1e999 ]}"#,
                r#"{"b":1.10,"a":[-0,1e+999]}"#,
            ),
            ("[1E5, 1e-05, 2.50e+3]", "[1e+5,1e-05,2.50e+3]"),
            (
                "123456789012345678901234567890.0",
                "123456789012345678901234567890.0",
            ),
            (r#"{"a":1,"b":2,"\u0061":3}"#, r#"{"a":3,"b":2}"#),
            (
                r#""\u00e9\ud83d\ude00\/\u001f\t""#,
                "\"\u{e9}\u{1f600}/\\u001f\\t\"",
            ),
        ] {
            assert_eq!(written(text).as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn a_text_that_is_no_document_is_refused() {
        for text in [
            "",
            "01",
            "1.",
            "+1",
            ".5",
            "1e",
            "tru",
            "[1,]",
            "{a:1}",
            "1 2",
            "'a'",
            "\"\t\"",
            r#""\x""#,
            r#""\ud83d""#,
            r#""\ude00""#,
            r#""\u+123""#,
            "\u{a0}1",
        ] {
            assert_eq!(written(text), None, "{text}");
        }
    }

    #[test]
    fn nesting_is_limited() {
        let nested = |depth: usize, inner: &str| {
            written(&format!(
                "{}{inner}{}",
                "[".repeat(depth),
                "]".repeat(depth)
            ))
            .is_some()
        };
        assert!(nested(127, "") && nested(127, "1"));
        assert!(!nested(128, "") && !nested(100_000, ""));
    }
}
