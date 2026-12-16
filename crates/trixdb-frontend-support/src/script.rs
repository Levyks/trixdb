//! Statement splitting and procedural entry, driven by the lexical rules each
//! frontend declares.

use std::borrow::Cow;

use trixdb_core::DbError;
use trixdb_core::sqltext::skip_leading_comments;

/// The quoting and comment forms that can hide a statement terminator.
#[derive(Debug, Clone, Copy)]
pub struct ScriptLexis {
    /// `q'[...]'` literals.
    pub q_quotes: bool,
    /// Backtick-quoted names.
    pub backticks: bool,
    /// A backslash escapes inside quotes.
    pub backslash_escapes: bool,
    /// `#` starts a line comment.
    pub hash_comments: bool,
}

/// A statement a frontend runs as a procedural block without reading it as SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProceduralEntry<'a> {
    /// Block text, or a call that is always procedural.
    Block {
        block: Cow<'a, str>,
        /// The catalog key of the unit a call statement names.
        callee: Option<String>,
    },
    /// A call that is procedural only when `callee` names a stored unit.
    StoredCall { block: String, callee: String },
}

/// Split `sql` at top-level semicolons while respecting strings, quoted
/// identifiers and line and block comments. Comments before a statement are
/// dropped, so nothing but comments is no statement at all.
pub fn split(sql: &str, lexis: ScriptLexis) -> Result<Vec<String>, DbError> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut chars = sql.chars().peekable();
    let mut single = false;
    let mut double = false;
    let mut backtick = false;
    let mut line_comment = false;
    let mut block_comment = false;

    while let Some(ch) = chars.next() {
        if line_comment {
            current.push(ch);
            if ch == '\n' {
                line_comment = false;
            }
            continue;
        }
        if block_comment {
            current.push(ch);
            if ch == '*' && chars.peek() == Some(&'/') {
                current.push(chars.next().expect("peeked slash"));
                block_comment = false;
            }
            continue;
        }
        if (single || double) && ch == '\\' && lexis.backslash_escapes {
            current.push(ch);
            if let Some(escaped) = chars.next() {
                current.push(escaped);
            }
            continue;
        }
        if single {
            current.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    current.push(chars.next().expect("peeked quote"));
                } else {
                    single = false;
                }
            }
            continue;
        }
        if double {
            current.push(ch);
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    current.push(chars.next().expect("peeked quote"));
                } else {
                    double = false;
                }
            }
            continue;
        }
        if backtick {
            current.push(ch);
            if ch == '`' {
                backtick = false;
            }
            continue;
        }

        match ch {
            // A `q'[...]'` literal is copied through whole: its body may hold
            // quotes and semicolons the splitter must not read, and the
            // statement keeps the text the client wrote.
            'q' | 'Q'
                if lexis.q_quotes
                    && chars.peek() == Some(&'\'')
                    && !current
                        .strip_suffix(['n', 'N'])
                        .unwrap_or(&current)
                        .ends_with(is_identifier_continue) =>
            {
                current.push(ch);
                chars.next();
                current.push('\'');
                copy_quote_delimited(&mut chars, &mut current)?;
            }
            '\'' => {
                single = true;
                current.push(ch);
            }
            '"' => {
                double = true;
                current.push(ch);
            }
            '`' if lexis.backticks => {
                backtick = true;
                current.push(ch);
            }
            '-' if chars.peek() == Some(&'-') => {
                line_comment = true;
                current.push(ch);
                current.push(chars.next().expect("peeked dash"));
            }
            '#' if lexis.hash_comments => {
                line_comment = true;
                current.push(ch);
            }
            '/' if chars.peek() == Some(&'*') => {
                block_comment = true;
                current.push(ch);
                current.push(chars.next().expect("peeked star"));
            }
            ';' => {
                let trimmed = skip_leading_comments(&current).trim_end();
                if !trimmed.is_empty() {
                    statements.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if single || double || backtick || block_comment {
        return Err(DbError::Syntax("unterminated string or comment".into()));
    }
    let trimmed = skip_leading_comments(&current).trim_end();
    if !trimmed.is_empty() {
        statements.push(trimmed.to_string());
    }
    Ok(statements)
}

/// Copy the delimiter and body of a `q'` literal through unchanged, up to and
/// including the closing `<delimiter>'`.
fn copy_quote_delimited(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
) -> Result<(), DbError> {
    let unterminated = || DbError::Syntax("unterminated string or comment".into());
    let open = chars.next().ok_or_else(unterminated)?;
    let closer = match open {
        '[' => ']',
        '{' => '}',
        '(' => ')',
        '<' => '>',
        other => other,
    };
    out.push(open);
    loop {
        let ch = chars.next().ok_or_else(unterminated)?;
        out.push(ch);
        if ch == closer && chars.peek() == Some(&'\'') {
            out.push(chars.next().ok_or_else(unterminated)?);
            return Ok(());
        }
    }
}

fn is_identifier_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '#')
}
