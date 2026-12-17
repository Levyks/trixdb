//! MySQL JSON documents: parsing, normalization, printing, order and paths.
//!
//! A document travels between calls as its normalized text. Object members are
//! unique and ordered by the length of their names, then by their bytes.

use std::cmp::Ordering;

use trixdb_core::{Decimal, Value};

use super::convert::{self, Int, double_text};
use super::temporal::{Fields, Kind};
use super::{Class, Env, Ty, error};
use trixdb_core::DbError;

type Result<T> = std::result::Result<T, DbError>;

/// The deepest nesting of a document.
const MAX_DEPTH: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Double(f64),
    /// With the decimals it is written with.
    Decimal(Decimal, u8),
    Str(String),
    Temporal(Fields, u8),
    /// Bytes and the protocol number of their type.
    Opaque(u8, Vec<u8>),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Why and where a text is no document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    pub reason: &'static str,
    pub at: usize,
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

    fn fail<T>(&self, reason: &'static str) -> std::result::Result<T, Malformed> {
        Err(Malformed {
            reason,
            at: self.at,
        })
    }

    fn value(&mut self, depth: usize) -> std::result::Result<Json, Malformed> {
        if depth > MAX_DEPTH {
            return self.fail("The JSON document exceeds the maximum depth.");
        }
        self.space();
        match self.peek() {
            None => self.fail("The document is empty."),
            Some(b'{') => {
                self.at += 1;
                let mut members = Vec::new();
                self.space();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(Json::Object(members));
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
                            return Ok(Json::object(members));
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
                    return Ok(Json::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => {
                            return self.fail("Missing a comma or ']' after an array element.");
                        }
                    }
                }
            }
            Some(b'"') => self.string().map(Json::Str),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => {
                for (word, value) in [
                    ("true", Json::Bool(true)),
                    ("false", Json::Bool(false)),
                    ("null", Json::Null),
                ] {
                    if self.text[self.at..].starts_with(word) {
                        self.at += word.len();
                        return Ok(value);
                    }
                }
                self.fail("Invalid value.")
            }
        }
    }

    fn string(&mut self) -> std::result::Result<String, Malformed> {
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

    fn unicode(&mut self) -> std::result::Result<char, Malformed> {
        let unit = |parser: &mut Self| -> std::result::Result<u32, Malformed> {
            let digits = parser.text.get(parser.at..parser.at + 4);
            match digits.and_then(|digits| u32::from_str_radix(digits, 16).ok()) {
                Some(unit) => {
                    parser.at += 4;
                    Ok(unit)
                }
                None => parser.fail("Incorrect hex digit after \\u escape in string."),
            }
        };
        let first = unit(self)?;
        let code = if (0xD800..0xDC00).contains(&first) {
            if !self.text[self.at..].starts_with("\\u") {
                return self.fail("The surrogate pair in string is invalid.");
            }
            self.at += 2;
            let second = unit(self)?;
            if !(0xDC00..0xE000).contains(&second) {
                return self.fail("The surrogate pair in string is invalid.");
            }
            0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00)
        } else {
            first
        };
        match char::from_u32(code) {
            Some(c) => Ok(c),
            None => self.fail("The surrogate pair in string is invalid."),
        }
    }

    fn number(&mut self) -> std::result::Result<Json, Malformed> {
        let start = self.at;
        let bytes = self.text.as_bytes();
        let digits = |parser: &mut Self| {
            let from = parser.at;
            while parser.peek().is_some_and(|b| b.is_ascii_digit()) {
                parser.at += 1;
            }
            parser.at - from
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
        } else if digits(self) == 0 {
            return self.fail("Invalid value.");
        }
        let mut whole = true;
        if self.peek() == Some(b'.') {
            whole = false;
            self.at += 1;
            if digits(self) == 0 {
                return self.fail("Miss fraction part in number.");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            whole = false;
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return self.fail("Miss exponent in number.");
            }
        }
        let _ = bytes;
        let text = &self.text[start..self.at];
        if whole {
            if let Ok(value) = text.parse::<i64>() {
                return Ok(Json::Int(value));
            }
            if let Ok(value) = text.parse::<u64>() {
                return Ok(Json::UInt(value));
            }
        }
        let value: f64 = text.parse().unwrap_or(f64::INFINITY);
        if value.is_infinite() {
            self.at = start;
            return self.fail("Number too big to be stored in double.");
        }
        Ok(Json::Double(value))
    }
}

impl Json {
    /// Read a document written by a client.
    pub fn read(text: &str) -> std::result::Result<Self, Malformed> {
        let mut parser = Parser { text, at: 0 };
        let value = parser.value(1)?;
        parser.space();
        if parser.at < text.len() {
            return parser.fail("The document root must not be followed by other values.");
        }
        Ok(value)
    }

    /// Read a document this engine wrote. A number that is not the shortest
    /// text of its double came from a decimal and stays one.
    pub fn parse(text: &str) -> std::result::Result<Self, Malformed> {
        let mut json = Self::read(text)?;
        if text.contains('.') {
            json.restore_decimals(text, &mut 0);
        }
        Ok(json)
    }

    /// Walk the document in print order beside its text, finding the numbers.
    fn restore_decimals(&mut self, text: &str, at: &mut usize) {
        match self {
            Self::Array(items) => {
                for item in items {
                    item.restore_decimals(text, at);
                }
            }
            Self::Object(members) => {
                for (name, value) in members {
                    let mut quoted = String::new();
                    quote(name, &mut quoted);
                    *at += text[*at..].find(&quoted).map_or(0, |p| p + quoted.len());
                    value.restore_decimals(text, at);
                }
            }
            Self::Str(value) => {
                let mut quoted = String::new();
                quote(value, &mut quoted);
                *at += text[*at..].find(&quoted).map_or(0, |p| p + quoted.len());
            }
            Self::Double(_) | Self::Int(_) | Self::UInt(_) => {
                let Some(start) = text[*at..].find(|c: char| c == '-' || c.is_ascii_digit()) else {
                    return;
                };
                let start = *at + start;
                let end = text[start..]
                    .find(|c: char| {
                        !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                    })
                    .map_or(text.len(), |p| start + p);
                *at = end;
                let written = &text[start..end];
                if let Self::Double(value) = self
                    && !written.contains(['e', 'E'])
                    && json_double(*value) != written
                    && let Ok(number) = trixdb_core::numeric::parse_exact_decimal(written)
                {
                    let decimals = written.split_once('.').map_or(0, |(_, f)| f.len());
                    *self = Self::Decimal(number, decimals.min(30) as u8);
                }
            }
            _ => {}
        }
    }

    /// An object of `members`, the last of equal names winning.
    pub fn object(members: Vec<(String, Json)>) -> Self {
        let mut sorted: Vec<(String, Json)> = Vec::with_capacity(members.len());
        for (name, value) in members {
            match sorted.binary_search_by(|(known, _)| name_order(known, &name)) {
                Ok(at) => sorted[at].1 = value,
                Err(at) => sorted.insert(at, (name, value)),
            }
        }
        Self::Object(sorted)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "NULL",
            Self::Bool(_) => "BOOLEAN",
            Self::Int(_) => "INTEGER",
            Self::UInt(_) => "UNSIGNED INTEGER",
            Self::Double(_) => "DOUBLE",
            Self::Decimal(..) => "DECIMAL",
            Self::Str(_) => "STRING",
            Self::Temporal(fields, _) => match fields.kind {
                Kind::Date => "DATE",
                Kind::Time => "TIME",
                Kind::DateTime => "DATETIME",
            },
            Self::Opaque(16, _) => "BIT",
            Self::Opaque(249..=252, _) => "BLOB",
            Self::Opaque(..) => "OPAQUE",
            Self::Array(_) => "ARRAY",
            Self::Object(_) => "OBJECT",
        }
    }

    pub fn is_scalar(&self) -> bool {
        !matches!(self, Self::Array(_) | Self::Object(_))
    }

    /// `JSON_LENGTH`.
    pub fn length(&self) -> usize {
        match self {
            Self::Array(items) => items.len(),
            Self::Object(members) => members.len(),
            _ => 1,
        }
    }

    pub fn depth(&self) -> usize {
        1 + match self {
            Self::Array(items) => items.iter().map(Self::depth).max().unwrap_or(0),
            Self::Object(members) => members.iter().map(|(_, v)| v.depth()).max().unwrap_or(0),
            _ => 0,
        }
    }

    fn print(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Int(value) => out.push_str(&value.to_string()),
            Self::UInt(value) => out.push_str(&value.to_string()),
            Self::Double(value) => out.push_str(&json_double(*value)),
            Self::Decimal(value, scale) => out.push_str(&convert::decimal_text(value, *scale)),
            Self::Str(value) => quote(value, out),
            Self::Temporal(..) | Self::Opaque(..) => quote(&self.clone().into_text(), out),
            Self::Array(items) => {
                out.push('[');
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        out.push_str(", ");
                    }
                    item.print(out);
                }
                out.push(']');
            }
            Self::Object(members) => {
                out.push('{');
                for (at, (name, value)) in members.iter().enumerate() {
                    if at > 0 {
                        out.push_str(", ");
                    }
                    quote(name, out);
                    out.push_str(": ");
                    value.print(out);
                }
                out.push('}');
            }
        }
    }

    /// `JSON_PRETTY`.
    pub fn pretty(&self, indent: usize, out: &mut String) {
        let line = |out: &mut String, indent: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(indent));
        };
        match self {
            Self::Array(items) if !items.is_empty() => {
                out.push('[');
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    line(out, indent + 1);
                    item.pretty(indent + 1, out);
                }
                line(out, indent);
                out.push(']');
            }
            Self::Object(members) if !members.is_empty() => {
                out.push('{');
                for (at, (name, value)) in members.iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    line(out, indent + 1);
                    quote(name, out);
                    out.push_str(": ");
                    value.pretty(indent + 1, out);
                }
                line(out, indent);
                out.push('}');
            }
            _ => self.print(out),
        }
    }

    /// The document of a SQL value of type `ty`.
    pub fn of(value: &Value, ty: &Ty) -> Result<Self> {
        Ok(match value {
            Value::Null => Self::Null,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Varchar(text) if ty.class == Class::Json => {
                Self::parse(text).map_err(|e| invalid_document(1, "cast_as_json", &e))?
            }
            Value::Varchar(text) => Self::Str(text.clone()),
            Value::Bytes(bytes) if ty.class == Class::Geometry => {
                Self::Str(convert::bytes_text(bytes))
            }
            Value::Bytes(bytes) => {
                Self::Opaque(if ty.len > 65_535 { 252 } else { 253 }, bytes.clone())
            }
            Value::Int64(v) if ty.class == Class::Bit => {
                Self::Opaque(16, convert::bit_bytes(*v as u64, ty))
            }
            Value::Int64(v) if ty.class == Class::Decimal => {
                Self::Decimal(Decimal::from(*v), ty.dec)
            }
            Value::Int64(v) if ty.unsigned => Self::UInt(*v as u64),
            Value::Int64(v) => Self::Int(*v),
            Value::Decimal(v) if ty.class != Class::Decimal => match v.to_u64() {
                Some(v) => Self::UInt(v),
                None => Self::Decimal(*v, v.scale().clamp(0, 30) as u8),
            },
            Value::Decimal(v) => Self::Decimal(*v, ty.dec),
            Value::Float64(v) if ty.class == Class::Float => {
                Self::Double(convert::float_text(*v).parse().unwrap_or(*v))
            }
            Value::Float64(v) => Self::Double(*v),
            _ => match convert::fields(value, ty) {
                Some(fields) => Self::Temporal(fields, 6),
                None => Self::Str(convert::to_text(value, ty).unwrap_or_default()),
            },
        })
    }

    /// The text `JSON_UNQUOTE` gives.
    pub fn into_text(self) -> String {
        match self {
            Self::Str(value) => value,
            Self::Temporal(fields, decimals) => fields.text(decimals),
            Self::Opaque(kind, bytes) => {
                format!("base64:type{kind}:{}", super::crypto::base64(&bytes, false))
            }
            other => other.to_string(),
        }
    }

    /// A number under a warning, for a scalar that is not one.
    fn scalar_text(&self) -> String {
        self.to_string()
    }

    pub fn to_double(&self, env: &Env) -> Result<f64> {
        Ok(match self {
            Self::Bool(v) => f64::from(u8::from(*v)),
            Self::Int(v) => *v as f64,
            Self::UInt(v) => *v as f64,
            Self::Double(v) => *v,
            Self::Decimal(v, _) => v.to_f64(),
            Self::Str(text) => {
                let numeral = convert::numeral(text, true);
                if !numeral.whole {
                    self.invalid_cast("DOUBLE", env)?;
                }
                numeral.text.parse().unwrap_or(0.0)
            }
            _ => {
                self.invalid_cast("DOUBLE", env)?;
                0.0
            }
        })
    }

    pub fn to_int(&self, env: &Env) -> Result<Int> {
        Ok(match self {
            Self::Bool(v) => Int::from(*v),
            Self::Int(v) => Int::from(*v),
            Self::UInt(v) => Int::from(*v),
            Self::Double(v) => convert::double_to_int(*v, env)?,
            Self::Decimal(v, _) => convert::decimal_to_int(v, env)?,
            Self::Str(text) => {
                let numeral = convert::numeral(text, false);
                if !numeral.whole || numeral.text.contains('.') {
                    self.invalid_cast("INTEGER", env)?;
                }
                let whole = numeral.text.split('.').next().unwrap_or("");
                whole.parse().unwrap_or(0)
            }
            _ => {
                self.invalid_cast("INTEGER", env)?;
                0
            }
        })
    }

    pub fn to_decimal(&self, env: &Env) -> Result<Decimal> {
        Ok(match self {
            Self::Bool(v) => Decimal::from(i64::from(*v)),
            Self::Int(v) => Decimal::from(*v),
            Self::UInt(v) => Decimal::from(*v),
            Self::Double(v) => convert::double_to_decimal(*v, env)?,
            Self::Decimal(v, _) => *v,
            Self::Str(text) if convert::numeral(text, true).whole => {
                convert::text_to_decimal(text, env)?
            }
            _ => {
                self.invalid_cast("DECIMAL", env)?;
                Decimal::ZERO
            }
        })
    }

    fn invalid_cast(&self, target: &str, env: &Env) -> Result<()> {
        let _ = self.scalar_text();
        env.warn(
            3156,
            format!("Invalid JSON value for CAST to {target} from column json at row 1"),
        )
    }

    /// Rank of a type in the order of documents, lowest first.
    fn rank(&self) -> u8 {
        match self {
            Self::Null => 0,
            Self::Int(_) | Self::UInt(_) | Self::Double(_) | Self::Decimal(..) => 1,
            Self::Str(_) => 2,
            Self::Object(_) => 3,
            Self::Array(_) => 4,
            Self::Bool(_) => 5,
            Self::Temporal(fields, _) => match fields.kind {
                Kind::Date => 6,
                Kind::Time => 7,
                Kind::DateTime => 8,
            },
            Self::Opaque(16, _) => 9,
            Self::Opaque(249..=252, _) => 10,
            Self::Opaque(..) => 11,
        }
    }

    pub fn order(&self, other: &Self) -> Ordering {
        let numeric = |json: &Self| -> Option<(Option<Decimal>, f64)> {
            Some(match json {
                Self::Int(v) => (Some(Decimal::from(*v)), *v as f64),
                Self::UInt(v) => (Some(Decimal::from(*v)), *v as f64),
                Self::Decimal(v, _) => (Some(*v), v.to_f64()),
                Self::Double(v) => (
                    trixdb_core::numeric::parse_exact_decimal(&double_text(*v)).ok(),
                    *v,
                ),
                _ => return None,
            })
        };
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Str(a), Self::Str(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Self::Temporal(a, _), Self::Temporal(b, _)) if a.kind == b.kind => {
                a.packed().cmp(&b.packed())
            }
            (Self::Opaque(a, x), Self::Opaque(b, y)) if self.rank() == other.rank() => {
                a.cmp(b).then_with(|| x.cmp(y))
            }
            (Self::Array(a), Self::Array(b)) => a
                .iter()
                .zip(b)
                .map(|(x, y)| x.order(y))
                .find(|ordering| ordering.is_ne())
                .unwrap_or_else(|| a.len().cmp(&b.len())),
            (Self::Object(a), Self::Object(b)) => a.len().cmp(&b.len()).then_with(|| {
                a.iter()
                    .zip(b)
                    .map(|((n, x), (m, y))| name_order(n, m).then_with(|| x.order(y)))
                    .find(|ordering| ordering.is_ne())
                    .unwrap_or(Ordering::Equal)
            }),
            _ => match (numeric(self), numeric(other)) {
                (Some((Some(a), _)), Some((Some(b), _))) => a.cmp(&b),
                (Some((_, a)), Some((_, b))) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
                _ => self.rank().cmp(&other.rank()),
            },
        }
    }

    /// `JSON_CONTAINS(self, candidate)`.
    pub fn contains(&self, candidate: &Self) -> bool {
        match (self, candidate) {
            (Self::Object(target), Self::Object(wanted)) => wanted.iter().all(|(name, value)| {
                member(target, name).is_some_and(|found| found.contains(value))
            }),
            (Self::Array(target), Self::Array(wanted)) => wanted
                .iter()
                .all(|value| target.iter().any(|item| item.contains(value))),
            (Self::Array(target), _) => target.iter().any(|item| {
                if candidate.is_scalar() && matches!(item, Self::Array(_)) {
                    return item.contains(candidate);
                }
                item.contains(candidate)
            }),
            _ => self.order(candidate) == Ordering::Equal,
        }
    }

    /// `JSON_OVERLAPS`.
    pub fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => a
                .iter()
                .any(|x| b.iter().any(|y| x.order(y) == Ordering::Equal)),
            (Self::Array(items), one) | (one, Self::Array(items)) => {
                items.iter().any(|x| x.order(one) == Ordering::Equal)
            }
            (Self::Object(a), Self::Object(b)) => a.iter().any(|(name, value)| {
                member(b, name).is_some_and(|other| value.order(other) == Ordering::Equal)
            }),
            _ => self.order(other) == Ordering::Equal,
        }
    }

    /// `JSON_MERGE_PATCH`.
    pub fn patched(self, patch: Self) -> Self {
        let Self::Object(changes) = patch else {
            return patch;
        };
        let mut members = match self {
            Self::Object(members) => members,
            _ => Vec::new(),
        };
        for (name, value) in changes {
            let at = members.binary_search_by(|(known, _)| name_order(known, &name));
            match (at, value) {
                (Ok(at), Self::Null) => {
                    members.remove(at);
                }
                (Err(_), Self::Null) => {}
                (Ok(at), value) => {
                    let old = std::mem::replace(&mut members[at].1, Self::Null);
                    members[at].1 = old.patched(value);
                }
                (Err(at), value) => members.insert(at, (name, Self::Null.patched(value))),
            }
        }
        Self::Object(members)
    }

    /// `JSON_MERGE_PRESERVE`.
    pub fn merged(self, other: Self) -> Self {
        match (self, other) {
            (Self::Object(mut a), Self::Object(b)) => {
                for (name, value) in b {
                    match a.binary_search_by(|(known, _)| name_order(known, &name)) {
                        Ok(at) => {
                            let old = std::mem::replace(&mut a[at].1, Self::Null);
                            a[at].1 = old.merged(value);
                        }
                        Err(at) => a.insert(at, (name, value)),
                    }
                }
                Self::Object(a)
            }
            (a, b) => {
                let into_items = |json| match json {
                    Self::Array(items) => items,
                    other => vec![other],
                };
                let mut items = into_items(a);
                items.extend(into_items(b));
                Self::Array(items)
            }
        }
    }
}

impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        self.print(&mut out);
        f.write_str(&out)
    }
}

fn name_order(a: &str, b: &str) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

pub fn member<'a>(members: &'a [(String, Json)], name: &str) -> Option<&'a Json> {
    members
        .binary_search_by(|(known, _)| name_order(known, name))
        .ok()
        .map(|at| &members[at].1)
}

/// A double always looks like one.
fn json_double(value: f64) -> String {
    let text = double_text(value);
    if text.contains(['.', 'e']) {
        text
    } else {
        text + ".0"
    }
}

/// `text` as a JSON string literal.
pub fn quote(text: &str, out: &mut String) {
    use std::fmt::Write;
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

/// The printed form of a stored document.
pub fn json_text(stored: &str) -> String {
    stored.to_string()
}

/// `ER_INVALID_JSON_TEXT_IN_PARAM`.
pub fn invalid_document(argument: usize, function: &str, why: &Malformed) -> DbError {
    error(
        3141,
        format!(
            "Invalid JSON text in argument {argument} to function {function}: \"{}\" at position {}.",
            why.reason, why.at
        ),
    )
}

/// An element position of a path, from either end of the array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Index {
    pub at: u32,
    pub from_end: bool,
}

impl Index {
    /// The position in an array of `len`, and whether it lies within it.
    pub fn resolve(self, len: usize) -> (usize, bool) {
        let at = self.at as usize;
        if self.from_end {
            match len.checked_sub(at + 1) {
                Some(position) => (position, true),
                None => (0, false),
            }
        } else {
            (at.min(len), at < len)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leg {
    Member(String),
    Element(Index),
    Range(Index, Index),
    AnyMember,
    AnyElement,
    /// `**`
    Ellipsis,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Path(pub Vec<Leg>);

impl Path {
    pub fn parse(text: &str) -> Result<Self> {
        let fail = |at: usize| {
            error(
                3143,
                format!(
                    "Invalid JSON path expression. The error is around character position {at}."
                ),
            )
        };
        let bytes = text.as_bytes();
        let space = |mut at: usize| {
            while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            at
        };
        let mut at = space(0);
        if bytes.get(at) != Some(&b'$') {
            return Err(fail(at));
        }
        at = space(at + 1);
        let mut legs = Vec::new();
        while at < bytes.len() {
            match bytes[at] {
                b'.' => {
                    at = space(at + 1);
                    match bytes.get(at) {
                        Some(b'*') => {
                            legs.push(Leg::AnyMember);
                            at += 1;
                        }
                        Some(b'"') => {
                            let mut parser = Parser { text, at };
                            let name = parser.string().map_err(|e| fail(e.at))?;
                            at = parser.at;
                            legs.push(Leg::Member(name));
                        }
                        _ => {
                            let rest = &text[at..];
                            let end = rest
                                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$')))
                                .unwrap_or(rest.len());
                            if end == 0 || rest.starts_with(|c: char| c.is_ascii_digit()) {
                                return Err(fail(at));
                            }
                            legs.push(Leg::Member(rest[..end].to_string()));
                            at += end;
                        }
                    }
                }
                b'*' if bytes.get(at + 1) == Some(&b'*') => {
                    at += 2;
                    if space(at) >= bytes.len() || bytes.get(space(at)) == Some(&b'*') {
                        return Err(fail(at));
                    }
                    legs.push(Leg::Ellipsis);
                }
                b'[' => {
                    at = space(at + 1);
                    if bytes.get(at) == Some(&b'*') {
                        at = space(at + 1);
                        legs.push(Leg::AnyElement);
                    } else {
                        let index = |at: &mut usize| -> Result<Index> {
                            let number = |at: &mut usize| -> Result<u32> {
                                let start = *at;
                                while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
                                    *at += 1;
                                }
                                text[start..*at].parse().map_err(|_| fail(start))
                            };
                            if text[*at..].starts_with("last") {
                                *at = space(*at + 4);
                                let mut back = 0;
                                if bytes.get(*at) == Some(&b'-') {
                                    *at = space(*at + 1);
                                    back = number(at)?;
                                }
                                return Ok(Index {
                                    at: back,
                                    from_end: true,
                                });
                            }
                            Ok(Index {
                                at: number(at)?,
                                from_end: false,
                            })
                        };
                        let first = index(&mut at)?;
                        let after = space(at);
                        if after > at && text[after..].starts_with("to") {
                            let from = after;
                            at = space(after + 2);
                            let last = index(&mut at)?;
                            if first.from_end == last.from_end
                                && (first.from_end && last.at > first.at
                                    || !first.from_end && last.at < first.at)
                            {
                                return Err(fail(from));
                            }
                            legs.push(Leg::Range(first, last));
                        } else {
                            legs.push(Leg::Element(first));
                        }
                        at = space(at);
                    }
                    if bytes.get(at) != Some(&b']') {
                        return Err(fail(at));
                    }
                    at += 1;
                }
                _ => return Err(fail(at)),
            }
            at = space(at);
        }
        Ok(Self(legs))
    }

    /// Whether the path can name more than one place.
    pub fn is_wild(&self) -> bool {
        self.0
            .iter()
            .any(|leg| !matches!(leg, Leg::Member(_) | Leg::Element(_)))
    }

    /// The places the path names, in document order.
    pub fn find<'a>(&self, document: &'a Json) -> Vec<&'a Json> {
        let mut found = vec![document];
        for leg in &self.0 {
            let mut next: Vec<&Json> = Vec::new();
            for json in found {
                step(json, leg, &mut next);
            }
            // An ellipsis reaches a place once for each way there.
            let mut seen = std::collections::HashSet::new();
            next.retain(|json| seen.insert(std::ptr::from_ref(*json)));
            found = next;
        }
        found
    }

    pub fn find_one<'a>(&self, document: &'a Json) -> Option<&'a Json> {
        self.find(document).into_iter().next()
    }

    /// The place itself, for changing it. Only for a path without wildcards.
    pub fn find_mut<'a>(&self, document: &'a mut Json) -> Option<&'a mut Json> {
        let mut at = document;
        for leg in &self.0 {
            at = match (leg, at) {
                (Leg::Member(name), Json::Object(members)) => {
                    let place = members
                        .binary_search_by(|(known, _)| name_order(known, name))
                        .ok()?;
                    &mut members[place].1
                }
                (Leg::Element(index), Json::Array(items)) => {
                    let (place, within) = index.resolve(items.len());
                    if !within {
                        return None;
                    }
                    &mut items[place]
                }
                // A value that is no array stands for an array of itself.
                (Leg::Element(index), other) if index.resolve(1) == (0, true) => other,
                _ => return None,
            };
        }
        Some(at)
    }

    /// The path of the enclosing value, and the last leg.
    pub fn split_last(&self) -> Option<(Self, &Leg)> {
        let (last, rest) = self.0.split_last()?;
        Some((Self(rest.to_vec()), last))
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("$")?;
        for leg in &self.0 {
            match leg {
                Leg::Member(name) => {
                    let plain = !name.is_empty()
                        && !name.starts_with(|c: char| c.is_ascii_digit())
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'));
                    if plain {
                        write!(f, ".{name}")?;
                    } else {
                        let mut quoted = String::new();
                        quote(name, &mut quoted);
                        write!(f, ".{quoted}")?;
                    }
                }
                Leg::Element(index) => write!(f, "[{}]", index.at)?,
                _ => f.write_str("[*]")?,
            }
        }
        Ok(())
    }
}

fn step<'a>(json: &'a Json, leg: &Leg, out: &mut Vec<&'a Json>) {
    match leg {
        Leg::Member(name) => {
            if let Json::Object(members) = json {
                out.extend(member(members, name));
            }
        }
        Leg::AnyMember => {
            if let Json::Object(members) = json {
                out.extend(members.iter().map(|(_, value)| value));
            }
        }
        Leg::Element(index) => match json {
            Json::Array(items) => {
                let (at, within) = index.resolve(items.len());
                if within {
                    out.push(&items[at]);
                }
            }
            other if index.resolve(1) == (0, true) => out.push(other),
            _ => {}
        },
        Leg::Range(first, last) => match json {
            Json::Array(items) => {
                let (from, from_within) = first.resolve(items.len());
                let (to, to_within) = last.resolve(items.len());
                // An end before the array selects nothing of it.
                if last.from_end && !to_within {
                    return;
                }
                let from = if first.from_end && !from_within {
                    0
                } else {
                    from
                };
                let to = if to_within { to + 1 } else { items.len() };
                if from < to {
                    out.extend(&items[from..to]);
                }
            }
            other => {
                let (from, within) = first.resolve(1);
                if within && from == 0 && !(last.from_end && last.at > 0) {
                    out.push(other);
                }
            }
        },
        Leg::AnyElement => {
            if let Json::Array(items) = json {
                out.extend(items);
            }
        }
        Leg::Ellipsis => {
            out.push(json);
            match json {
                Json::Array(items) => items.iter().for_each(|item| step(item, leg, out)),
                Json::Object(members) => {
                    members.iter().for_each(|(_, value)| step(value, leg, out))
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_are_normalized() {
        let text = |source: &str| Json::read(source).unwrap().to_string();
        assert_eq!(
            text(r#"{"bb":1,"a":[1,2.50,"xA"],"bb":2}"#),
            r#"{"a": [1, 2.5, "xA"], "bb": 2}"#
        );
        assert_eq!(text("1.0"), "1.0");
        assert_eq!(text("1e3"), "1000.0");
        assert_eq!(text("18446744073709551615"), "18446744073709551615");
        assert!(Json::read("{a:1}").is_err());
        assert!(Json::read("[1,]").is_err());
        assert!(Json::read("01").is_err());
    }

    #[test]
    fn a_decimal_member_keeps_its_digits() {
        let json = Json::parse(r#"{"a": 1.50, "b": 1.5}"#).unwrap();
        let Json::Object(members) = &json else {
            panic!()
        };
        assert!(matches!(members[0].1, Json::Decimal(_, 2)));
        assert!(matches!(members[1].1, Json::Double(_)));
        assert_eq!(json.to_string(), r#"{"a": 1.50, "b": 1.5}"#);
    }

    #[test]
    fn paths_select() {
        let document = Json::read(r#"{"a":[1,2,3,{"b":4}],"c":{"b":5}}"#).unwrap();
        let find = |path: &str| -> Vec<String> {
            Path::parse(path)
                .unwrap()
                .find(&document)
                .into_iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(find("$.a[0]"), ["1"]);
        assert_eq!(find("$.a[last]"), [r#"{"b": 4}"#]);
        assert_eq!(find("$.a[last-1]"), ["3"]);
        assert_eq!(find("$.a[1 to 2]"), ["2", "3"]);
        assert_eq!(find("$**.b"), ["4", "5"]);
        assert_eq!(find("$.c.*"), ["5"]);
        assert_eq!(find("$.c[0].b"), ["5"]);
        assert!(find("$.z").is_empty());
        assert!(Path::parse("$.").is_err());
        assert!(Path::parse("a").is_err());
        assert!(Path::parse("$**").is_err());
    }

    #[test]
    fn documents_order_by_type_then_value() {
        let order = |a: &str, b: &str| Json::read(a).unwrap().order(&Json::read(b).unwrap());
        assert_eq!(order("1", "1.0"), Ordering::Equal);
        assert_eq!(order("null", "0"), Ordering::Less);
        assert_eq!(order("\"a\"", "1"), Ordering::Greater);
        assert_eq!(order("true", "[1]"), Ordering::Greater);
        assert_eq!(order("[1,2]", "[1,3]"), Ordering::Less);
        assert_eq!(order("{\"a\":1}", "{\"b\":1}"), Ordering::Less);
    }
}
