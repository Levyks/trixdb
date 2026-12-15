//! The clauses of Oracle `JSON_VALUE`, `JSON_QUERY` and `JSON_EXISTS`
//! (`RETURNING`, wrappers, `ON ERROR`, `ON EMPTY`), which sqlparser cannot
//! read. Before parsing, a call that carries clauses has them folded into one
//! string literal argument (`'TRIX$JSON:<clause text>'`); the binder parses
//! that text into a [`Spec`]. The clause text is kept verbatim so a column
//! heading can show what the client wrote ([`unfold_heading`]).

use trixdb_core::DbError;

/// Marks the folded clause argument.
pub(crate) const MARK: &str = "TRIX$JSON:";

const FUNCTIONS: [&str; 3] = ["JSON_VALUE", "JSON_QUERY", "JSON_EXISTS"];
const CLAUSE_WORDS: [&str; 9] = [
    "RETURNING", "DEFAULT", "ERROR", "NULL", "EMPTY", "TRUE", "FALSE", "WITH", "WITHOUT",
];

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#')
}

/// `text` with string literals and quoted identifiers blanked.
fn mask(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut masked = bytes.to_vec();
    let mut quote: Option<u8> = None;
    for (i, byte) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if *byte == q {
                    quote = None;
                } else {
                    masked[i] = b' ';
                }
            }
            None if *byte == b'\'' || *byte == b'"' => quote = Some(*byte),
            None => {}
        }
    }
    masked
}

/// Fold the clauses of every JSON call in `sql`. Returns the text unchanged
/// when no call has clauses.
pub(crate) fn fold(sql: &str) -> String {
    if !sql.to_ascii_uppercase().contains("JSON_") {
        return sql.to_string();
    }
    let masked = mask(sql);
    let upper: Vec<u8> = masked.iter().map(u8::to_ascii_uppercase).collect();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut copied = 0usize;
    let mut at = 0usize;
    'calls: while at < upper.len() {
        let Some(name) = FUNCTIONS.iter().find(|name| {
            let name = name.as_bytes();
            upper[at..].starts_with(name)
                && (at == 0 || !(is_ident_byte(upper[at - 1]) || upper[at - 1] == b'.'))
                && !upper.get(at + name.len()).is_some_and(|b| is_ident_byte(*b))
        }) else {
            at += 1;
            continue;
        };
        let after_name = at + name.len();
        let Some(open) = (after_name..upper.len()).find(|&i| !upper[i].is_ascii_whitespace())
        else {
            break;
        };
        if upper[open] != b'(' {
            at = after_name;
            continue;
        }
        // The matching parenthesis and the top-level commas.
        let (mut depth, mut close, mut first_comma) = (0i32, None, None);
        for (i, b) in upper.iter().enumerate().skip(open) {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                b',' if depth == 1 && first_comma.is_none() => first_comma = Some(i),
                _ => {}
            }
        }
        let (Some(close), Some(comma)) = (close, first_comma) else {
            at = open + 1;
            continue;
        };
        // The clauses start at the first top-level clause word after the
        // path expression.
        let region = &upper[comma + 1..close];
        let mut depth = 0i32;
        let mut clause_at = None;
        let mut seen_path = false;
        let mut i = 0usize;
        while i < region.len() {
            let b = region[i];
            match b {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            if depth == 0 && is_ident_byte(b) && (i == 0 || !is_ident_byte(region[i - 1])) {
                let end = (i..region.len())
                    .find(|&j| !is_ident_byte(region[j]))
                    .unwrap_or(region.len());
                let word = &region[i..end];
                if word == b"PASSING" {
                    at = close + 1;
                    continue 'calls;
                }
                if seen_path && CLAUSE_WORDS.iter().any(|w| w.as_bytes() == word) {
                    clause_at = Some(comma + 1 + i);
                    break;
                }
                seen_path = true;
                i = end;
                continue;
            }
            if !b.is_ascii_whitespace() && b != b'(' && b != b')' {
                seen_path = true;
            }
            i += 1;
        }
        let Some(clause_at) = clause_at else {
            at = open + 1;
            continue;
        };
        // The whitespace before the first clause word becomes the comma's lead.
        out.push_str(sql[copied..clause_at].trim_end());
        let clauses = sql[clause_at..close].trim_end();
        out.push_str(&format!(", '{MARK}{}'", clauses.replace('\'', "''")));
        copied = close;
        at = close;
    }
    if copied == 0 {
        return sql.to_string();
    }
    out.push_str(&sql[copied..]);
    out
}

/// Put the clauses back in a heading built from a folded call.
pub(crate) fn unfold_heading(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    let mut rest = heading;
    let needle = format!(",'{MARK}");
    while let Some(at) = rest.find(&needle) {
        out.push_str(&rest[..at]);
        let body = &rest[at + needle.len()..];
        // The literal ends at the first single quote not doubled.
        let bytes = body.as_bytes();
        let mut end = None;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                end = Some(i);
                break;
            }
            i += 1;
        }
        let Some(end) = end else {
            out.push_str(&rest[at..]);
            return out;
        };
        out.push_str(&body[..end].replace("''", "'"));
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Act {
    #[default]
    Unset,
    Null,
    Error,
    Default,
    EmptyArray,
    EmptyObject,
    True,
    False,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Wrapper {
    #[default]
    Unset,
    Without,
    Unconditional,
    Conditional,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Spec {
    /// The `RETURNING` data type, as written.
    pub returning: Option<String>,
    pub wrapper: Wrapper,
    pub on_empty: Act,
    pub on_error: Act,
    pub default_empty: Option<String>,
    pub default_error: Option<String>,
}

enum Token {
    Word(String),
    /// A string literal, a parenthesised group or a symbol.
    Other,
}

fn tokens(text: &str) -> Vec<(Token, usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if is_ident_byte(b) {
            let end = (i..bytes.len()).find(|&j| !is_ident_byte(bytes[j])).unwrap_or(bytes.len());
            out.push((Token::Word(text[i..end].to_ascii_uppercase()), i, end));
            i = end;
        } else if b == b'\'' || b == b'"' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b {
                    if bytes.get(j + 1) == Some(&b) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            out.push((Token::Other, i, (j + 1).min(bytes.len())));
            i = j + 1;
        } else if b == b'(' {
            let mut depth = 0i32;
            let mut j = i;
            while j < bytes.len() {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            out.push((Token::Other, i, (j + 1).min(bytes.len())));
            i = j + 1;
        } else {
            out.push((Token::Other, i, i + 1));
            i += 1;
        }
    }
    out
}

fn syntax(clause: &str) -> DbError {
    DbError::Syntax(format!("unrecognized JSON clause `{clause}`"))
}

/// Read the folded clause text.
pub(crate) fn parse(text: &str) -> Result<Spec, DbError> {
    let toks = tokens(text);
    let word = |i: usize| match toks.get(i) {
        Some((Token::Word(w), ..)) => Some(w.as_str()),
        _ => None,
    };
    let mut spec = Spec::default();
    let mut i = 0usize;
    while i < toks.len() {
        match word(i) {
            Some("RETURNING") => {
                let first = i + 1;
                i = first;
                while i < toks.len()
                    && !matches!(
                        word(i),
                        Some(
                            "WITH" | "WITHOUT" | "ERROR" | "NULL" | "DEFAULT" | "EMPTY" | "TRUE"
                                | "FALSE" | "TRUNCATE"
                        )
                    )
                {
                    i += 1;
                }
                if i == first {
                    return Err(syntax(text));
                }
                spec.returning = Some(text[toks[first].1..toks[i - 1].2].to_string());
                if word(i) == Some("TRUNCATE") {
                    i += 1;
                }
            }
            Some(w @ ("WITH" | "WITHOUT")) => {
                let mut kind = if w == "WITH" { Wrapper::Unconditional } else { Wrapper::Without };
                i += 1;
                while let Some(next) = word(i) {
                    i += 1;
                    match next {
                        "CONDITIONAL" => kind = Wrapper::Conditional,
                        "UNCONDITIONAL" | "ARRAY" => {}
                        "WRAPPER" => break,
                        _ => return Err(syntax(text)),
                    }
                }
                spec.wrapper = kind;
            }
            Some(first @ ("ERROR" | "NULL" | "TRUE" | "FALSE" | "EMPTY" | "DEFAULT")) => {
                let mut default_text = None;
                let act = match first {
                    "ERROR" => Act::Error,
                    "NULL" => Act::Null,
                    "TRUE" => Act::True,
                    "FALSE" => Act::False,
                    "EMPTY" => match word(i + 1) {
                        Some("ARRAY") => {
                            i += 1;
                            Act::EmptyArray
                        }
                        Some("OBJECT") => {
                            i += 1;
                            Act::EmptyObject
                        }
                        _ => Act::EmptyArray,
                    },
                    _ => {
                        let start = i + 1;
                        let mut end = start;
                        while end < toks.len() && word(end) != Some("ON") {
                            end += 1;
                        }
                        if end == start || end >= toks.len() {
                            return Err(syntax(text));
                        }
                        default_text = Some(text[toks[start].1..toks[end - 1].2].to_string());
                        i = end - 1;
                        Act::Default
                    }
                };
                if word(i + 1) != Some("ON") {
                    return Err(syntax(text));
                }
                match word(i + 2) {
                    Some("ERROR") => {
                        spec.on_error = act;
                        spec.default_error = default_text;
                    }
                    Some("EMPTY") => {
                        spec.on_empty = act;
                        spec.default_empty = default_text;
                    }
                    Some("MISMATCH") => {}
                    _ => return Err(syntax(text)),
                }
                i += 3;
            }
            _ => return Err(syntax(text)),
        }
    }
    Ok(spec)
}

impl Spec {
    /// The compact form the evaluator reads back: `wrapper|empty|error`.
    pub(crate) fn encode(&self) -> String {
        let act = |act: Act| match act {
            Act::Unset => 'U',
            Act::Null => 'N',
            Act::Error => 'E',
            Act::Default => 'D',
            Act::EmptyArray => 'A',
            Act::EmptyObject => 'O',
            Act::True => 'T',
            Act::False => 'F',
        };
        let wrapper = match self.wrapper {
            Wrapper::Unset => 'U',
            Wrapper::Without => 'W',
            Wrapper::Unconditional => 'A',
            Wrapper::Conditional => 'C',
        };
        format!("{MARK}{wrapper}{}{}", act(self.on_empty), act(self.on_error))
    }
}

/// Read an encoded spec: wrapper, empty action, error action.
pub(crate) fn decode(encoded: &str) -> Option<(Wrapper, Act, Act)> {
    let body = encoded.strip_prefix(MARK)?;
    let mut chars = body.chars();
    let wrapper = match chars.next()? {
        'W' => Wrapper::Without,
        'A' => Wrapper::Unconditional,
        'C' => Wrapper::Conditional,
        _ => Wrapper::Unset,
    };
    let act = |c: char| match c {
        'N' => Act::Null,
        'E' => Act::Error,
        'D' => Act::Default,
        'A' => Act::EmptyArray,
        'O' => Act::EmptyObject,
        'T' => Act::True,
        'F' => Act::False,
        _ => Act::Unset,
    };
    Some((wrapper, act(chars.next()?), act(chars.next()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_unfolds_clauses() {
        let sql = "SELECT JSON_VALUE(d, '$.a' RETURNING NUMBER DEFAULT 0 ON EMPTY), x FROM t";
        let folded = fold(sql);
        assert_eq!(
            folded,
            "SELECT JSON_VALUE(d, '$.a', 'TRIX$JSON:RETURNING NUMBER DEFAULT 0 ON EMPTY'), x FROM t"
        );
        assert_eq!(fold("SELECT JSON_VALUE(d, '$.a') FROM t"), "SELECT JSON_VALUE(d, '$.a') FROM t");
    }

    #[test]
    fn parses_clauses() {
        let spec = parse("RETURNING NUMBER DEFAULT 0 ON EMPTY ERROR ON ERROR").unwrap();
        assert_eq!(spec.returning.as_deref(), Some("NUMBER"));
        assert_eq!(spec.on_empty, Act::Default);
        assert_eq!(spec.default_empty.as_deref(), Some("0"));
        assert_eq!(spec.on_error, Act::Error);
        let spec = parse("WITH CONDITIONAL ARRAY WRAPPER EMPTY ARRAY ON ERROR").unwrap();
        assert_eq!(spec.wrapper, Wrapper::Conditional);
        assert_eq!(spec.on_error, Act::EmptyArray);
        assert!(parse("BOGUS").is_err());
    }

    #[test]
    fn heading_shows_the_original_clauses() {
        let heading = "JSON_VALUE(D,'$.A','TRIX$JSON:DEFAULT''x''ONEMPTY')";
        assert_eq!(unfold_heading(heading), "JSON_VALUE(D,'$.A'DEFAULT'x'ONEMPTY)");
    }
}
