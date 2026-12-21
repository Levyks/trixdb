//! Oracle grammar beyond sqlparser: source preprocessing, fallback parsers and
//! the retry ladder. Nothing here runs for another frontend.

use sqlparser::ast::{Expr, Ident, ObjectName, Statement};
use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;
use trixdb_core::sqltext::{
    INTERVAL_DS_TYPE, INTERVAL_YM_TYPE, LOCAL_TIMESTAMP_TYPE, LONG_RAW_TYPE, NEGATIVE_SCALE_TYPE,
    STAR_NUMBER_TYPE,
};

use crate::dialect::oracle::json_clause;
use crate::dialect::oracle::partition::{extract_partition_clause, skip_ws, word_at};
use trixdb_compiler_port::schema::Partitioning;

/// What the Oracle grammar read from one statement. `L` is whatever the
/// caller's tokenizer produced alongside the parse (the bind layout).
pub struct OracleParse<L> {
    pub statements: Vec<Statement>,
    pub layout: L,
    pub partition_clause: Option<Partitioning>,
    pub for_update_wait: Option<u64>,
}

/// Parse one Oracle statement, stripping or respelling the clauses sqlparser
/// cannot represent. `parse_with` tokenizes and parses one text variant;
/// `layout_of` only tokenizes, for the fallback that does not use sqlparser's
/// statement parser. `plain` is [`is_plain_statement`] of the source text.
pub fn parse_statements<L>(
    sql: &str,
    plain: bool,
    parse_with: impl Fn(&str) -> Result<(Vec<Statement>, L), DbError>,
    layout_of: impl Fn(&str) -> Result<L, DbError>,
) -> Result<OracleParse<L>, DbError> {
    let (base_sql, partition_clause, for_update_wait) = if plain {
        (
            json_clause::fold_constructor_keys(&json_clause::fold(&preprocess_hidden_rowid(sql)))
                .into_owned(),
            None,
            None,
        )
    } else {
        let sql = normalize_explain_plan_for(sql);
        let sql =
            json_clause::fold_constructor_keys(&json_clause::fold(&preprocess_hidden_rowid(&sql)))
                .into_owned();
        let sql = blank_cascade_constraints(&sql)?.unwrap_or(sql);
        let (base_sql, partition_clause) = extract_partition_clause(&sql)?;
        let (base_sql, for_update_wait) = extract_for_update_wait(&base_sql)?;
        (base_sql, partition_clause, for_update_wait)
    };
    // Interval types are rewritten only after sqlparser has rejected the text.
    let mut attempt = parse_with(&base_sql);
    let mut interval_text = None;
    if attempt.is_err()
        && let Some(rewritten) = rewrite_type_spellings(&base_sql)
    {
        attempt = parse_with(&rewritten);
        interval_text = Some(rewritten);
    }
    let mut keep_text = None;
    if attempt.is_err()
        && let Some(rewritten) = rewrite_keep_clauses(interval_text.as_deref().unwrap_or(&base_sql))
    {
        attempt = parse_with(&rewritten);
        keep_text = Some(rewritten);
    }
    let base_sql: &str = keep_text
        .as_deref()
        .or(interval_text.as_deref())
        .unwrap_or(&base_sql);
    let (statements, layout) = match attempt {
        Ok(pair) => pair,
        Err(first_error) => {
            // Constraint states (`NOT NULL ENABLE` et al.) are beyond
            // sqlparser 0.62: blank the no-op states position-preservingly and
            // retry once. Enforcement-changing states fail inside the
            // neutralizer with an explicit error.
            let head = base_sql.trim_start().to_uppercase();
            let table_ddl = head.starts_with("CREATE") || head.starts_with("ALTER");
            let identity_text = table_ddl
                .then(|| reorder_identity_options(base_sql))
                .flatten();
            let base_sql = identity_text.as_deref().unwrap_or(base_sql);
            let constraint_text = if table_ddl {
                neutralize_constraint_states(base_sql)?
            } else {
                None
            };
            if let Some(neutralized) = constraint_text {
                parse_with(&neutralized)?
            } else if let Some(statement) = parse_oracle_partition_ddl(base_sql) {
                // The fallback parser bypasses sqlparser but the layout still
                // comes from the same token scan of the same text.
                (vec![statement], layout_of(base_sql)?)
            } else if head.starts_with("CREATE SEQUENCE")
                && let Some(normalized) = reorder_start_before_increment(base_sql)
            {
                // Sequence clauses in Oracle's order and spelling.
                parse_with(&normalized)?
            } else if identity_text.is_some() {
                parse_with(base_sql)?
            } else {
                return Err(first_error);
            }
        }
    };
    Ok(OracleParse {
        statements,
        layout,
        partition_clause,
        for_update_wait,
    })
}

pub(crate) fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'#')
}

/// Whether `text`, ignoring trailing whitespace, ends with the word `word`.
fn ends_with_word(text: &[u8], word: &[u8]) -> bool {
    let text = text.trim_ascii_end();
    text.len() >= word.len()
        && text[text.len() - word.len()..].eq_ignore_ascii_case(word)
        && (text.len() == word.len() || !is_ident_byte(text[text.len() - word.len() - 1]))
}

/// Whether `text`, ignoring leading whitespace, starts with the word `word`.
fn starts_with_word(text: &[u8], word: &[u8]) -> bool {
    let text = text.trim_ascii_start();
    text.len() >= word.len()
        && text[..word.len()].eq_ignore_ascii_case(word)
        && text.get(word.len()).is_none_or(|b| !is_ident_byte(*b))
}

/// Quote Oracle's hidden `_rowid` pseudo-column before invoking sqlparser.
/// sqlparser's Oracle tokenizer does not accept identifiers beginning with
/// `_`, while unquoted Oracle references normalize to `_ROWID`.
fn preprocess_hidden_rowid(sql: &str) -> std::borrow::Cow<'_, str> {
    // The text changes only where one of the rewritten spellings occurs.
    if !["_rowid", "siblings", "dbms_lob.substr"]
        .iter()
        .any(|needle| json_clause::contains_ignore_ascii_case(sql, needle))
    {
        return std::borrow::Cow::Borrowed(sql);
    }
    let bytes = sql.as_bytes();
    // Copy bytes rather than widening each byte to a `char`. UTF-8 continuation
    // bytes never collide with the ASCII quotes/comments/`_rowid` token being
    // scanned here, and byte-for-byte copying preserves non-ASCII SQL exactly.
    let mut out = Vec::with_capacity(sql.len() + 8);
    let mut i = 0usize;
    let mut single = false;
    let mut double = false;
    let mut line_comment = false;
    let mut block_comment = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if line_comment {
            out.push(byte);
            if byte == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment {
            out.push(byte);
            if byte == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                out.push(b'/');
                i += 1;
                block_comment = false;
            }
            i += 1;
            continue;
        }
        if single {
            out.push(byte);
            if byte == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    out.push(b'\'');
                    i += 1;
                } else {
                    single = false;
                }
            }
            i += 1;
            continue;
        }
        if double {
            out.push(byte);
            if byte == b'"' {
                double = false;
            }
            i += 1;
            continue;
        }
        if byte == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            line_comment = true;
            out.push(byte);
            i += 1;
            continue;
        }
        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_comment = true;
            out.push(byte);
            i += 1;
            continue;
        }
        match byte {
            b'\'' => {
                single = true;
                out.push(byte);
                i += 1;
            }
            b'"' => {
                double = true;
                out.push(byte);
                i += 1;
            }
            // `ORDER SIBLINGS BY` has no place in sqlparser's AST: it travels
            // as a marker key that heads an ordinary ORDER BY.
            b's' | b'S'
                if i >= 1
                    && !is_ident_byte(bytes[i - 1])
                    && bytes.len() > i + 8
                    && bytes[i..i + 8].eq_ignore_ascii_case(b"siblings")
                    && !is_ident_byte(bytes[i + 8])
                    && ends_with_word(&out, b"order")
                    && starts_with_word(&bytes[i + 8..], b"by") =>
            {
                let by = i + 8 + bytes[i + 8..].len() - bytes[i + 8..].trim_ascii_start().len();
                out.extend_from_slice(b"BY \"TRIXDB$SIBLINGS\",");
                i = by + 2;
            }
            // `SUBSTR` is a keyword to sqlparser, also after a package name.
            b'd' | b'D'
                if bytes.len() >= i + 15
                    && bytes[i..i + 15].eq_ignore_ascii_case(b"dbms_lob.substr") =>
            {
                out.extend_from_slice(b"DBMS_LOB.\"SUBSTR\"");
                i += 15;
            }
            b'_' if i + 6 <= bytes.len() && bytes[i..i + 6].eq_ignore_ascii_case(b"_rowid") => {
                let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
                let after = i + 6;
                let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
                if before_ok && after_ok {
                    out.extend_from_slice(b"\"_ROWID\"");
                    i += 6;
                } else {
                    out.push(byte);
                    i += 1;
                }
            }
            _ => {
                out.push(byte);
                i += 1;
            }
        }
    }
    std::borrow::Cow::Owned(
        String::from_utf8(out).expect("preprocessing only removes ASCII `_rowid` bytes"),
    )
}

/// A lexical word in DDL text: byte span plus whether it was double-quoted.
/// Strings and comments never produce words; quoted identifiers never count
/// as keywords.
#[derive(Debug, Clone)]
struct DdlWord {
    start: usize,
    end: usize,
    upper: String,
    quoted: bool,
    rparen: bool,
    lparen: bool,
    comma: bool,
}

/// Lex SQL text into significant words/punctuation, skipping whitespace,
/// string literals and both comment styles. Byte-oriented like
/// [`preprocess_hidden_rowid`]: UTF-8 continuation bytes never collide with
/// the ASCII structural characters being scanned.
fn lex_ddl_words(sql: &str) -> Vec<DdlWord> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                // String literal: skip, honoring '' escapes.
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'"' => {
                // Quoted identifier: emit a quoted word; never a keyword.
                let start = i;
                i += 1;
                let content_start = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let content_end = i;
                i = (i + 1).min(bytes.len());
                out.push(DdlWord {
                    start,
                    end: i,
                    upper: sql[content_start..content_end].to_string(),
                    quoted: true,
                    rparen: false,
                    lparen: false,
                    comma: false,
                });
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'(' | b')' | b',' => {
                out.push(DdlWord {
                    start: i,
                    end: i + 1,
                    upper: String::new(),
                    quoted: false,
                    rparen: bytes[i] == b')',
                    lparen: bytes[i] == b'(',
                    comma: bytes[i] == b',',
                });
                i += 1;
            }
            byte if is_ident_byte(byte) => {
                let start = i;
                while i < bytes.len() && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                out.push(DdlWord {
                    start,
                    end: i,
                    upper: sql[start..i].to_uppercase(),
                    quoted: false,
                    rparen: false,
                    lparen: false,
                    comma: false,
                });
            }
            _ => {
                i += 1;
            }
        }
    }
    out
}

/// Oracle constraint-state keywords that sqlparser 0.62 has no representation
/// for, so they are blanked and their meaning is carried or refused elsewhere.
/// `DEFERRABLE`/`INITIALLY` are absent: sqlparser parses those constraint
/// characteristics natively, and blanking them would silently catalog an
/// ALTER-added deferrable constraint as not deferrable or accept an
/// INITIALLY DEFERRED one the lowering is supposed to refuse.
const CONSTRAINT_STATE_NOOP: &[&str] = &["ENABLE", "VALIDATE", "DISABLE", "NOVALIDATE"];

/// Constraint modes sqlparser cannot represent and this engine does not
/// implement; they fail honestly rather than being silently accepted.
const CONSTRAINT_STATE_UNSUPPORTED: &[&str] = &["NORELY", "RELY"];

/// Does this comma-separated DDL item contain a constraint the state suffix
/// can attach to?
fn ddl_item_has_constraint_anchor(words: &[&DdlWord]) -> bool {
    let mut i = 0usize;
    while i < words.len() {
        let w = words[i];
        if !w.quoted {
            match w.upper.as_str() {
                "CONSTRAINT" | "UNIQUE" | "CHECK" | "REFERENCES" | "FOREIGN" => return true,
                "NOT" if words.get(i + 1).is_some_and(|n| n.upper == "NULL") => return true,
                "NULL" => return true,
                "PRIMARY" if words.get(i + 1).is_some_and(|n| n.upper == "KEY") => return true,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

/// Neutralize Oracle constraint-state suffixes in CREATE/ALTER DDL that
/// sqlparser 0.62 cannot parse (`NOT NULL ENABLE`, `... ENABLE VALIDATE`).
/// No-op states are blanked in place — byte positions are preserved so error
/// positions after the blanked span remain accurate. Enforcement-changing
/// states produce an explicit unsupported error. Returns `None` when no
/// constraint-state keyword appears, leaving the original parse failure to
/// the caller.
///
/// Only comma-separated items carrying a constraint anchor (NOT NULL,
/// PRIMARY KEY, UNIQUE, CHECK, REFERENCES, FOREIGN KEY, CONSTRAINT) are
/// examined, so the same words in any other position are left alone and the
/// statement fails exactly as before.
fn neutralize_constraint_states(sql: &str) -> Result<Option<String>, DbError> {
    let words = lex_ddl_words(sql);
    let has_state_word = words.iter().any(|w| {
        !w.quoted
            && (CONSTRAINT_STATE_NOOP.contains(&w.upper.as_str())
                || CONSTRAINT_STATE_UNSUPPORTED.contains(&w.upper.as_str()))
    });
    if !has_state_word {
        return Ok(None);
    }
    // Split the token stream into items at commas of paren depth <= 1: the
    // column/constraint list of CREATE TABLE lives at depth 1, ALTER actions
    // at depth 0. Anchors are evaluated per item.
    let mut depth = 0i32;
    let mut items: Vec<Vec<&DdlWord>> = Vec::new();
    let mut current: Vec<&DdlWord> = Vec::new();
    for w in &words {
        if w.comma && depth <= 1 {
            items.push(std::mem::take(&mut current));
            continue;
        }
        if w.lparen {
            depth += 1;
        } else if w.rparen {
            depth -= 1;
        }
        current.push(w);
    }
    if !current.is_empty() {
        items.push(current);
    }
    let mut bytes: Vec<u8> = sql.as_bytes().to_vec();
    let mut blanked = false;
    for item in &items {
        if !ddl_item_has_constraint_anchor(item) {
            continue;
        }
        // An unnamed `NOT NULL DISABLE` is no constraint at all: blank the
        // whole clause so the column is simply nullable.
        let has_name = item.iter().any(|w| !w.quoted && w.upper == "CONSTRAINT");
        let mut disabled_not_null: Vec<usize> = Vec::new();
        if !has_name {
            for pair in item.windows(3) {
                if !pair[0].quoted
                    && pair[0].upper == "NOT"
                    && !pair[1].quoted
                    && pair[1].upper == "NULL"
                    && !pair[2].quoted
                    && pair[2].upper == "DISABLE"
                {
                    disabled_not_null.push(pair[2].start);
                    for w in pair {
                        for byte in bytes.iter_mut().take(w.end).skip(w.start) {
                            *byte = b' ';
                        }
                    }
                    blanked = true;
                }
            }
        }
        for w in item {
            if w.quoted || disabled_not_null.contains(&w.start) {
                continue;
            }
            if CONSTRAINT_STATE_NOOP.contains(&w.upper.as_str()) {
                for byte in bytes.iter_mut().take(w.end).skip(w.start) {
                    *byte = b' ';
                }
                blanked = true;
            } else if CONSTRAINT_STATE_UNSUPPORTED.contains(&w.upper.as_str()) {
                return Err(DbError::Unsupported(format!(
                    "Oracle constraint mode `{}` is not implemented",
                    w.upper
                )));
            }
        }
    }
    if !blanked {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| DbError::Internal("constraint-state blanking produced invalid UTF-8".into()))
}

/// `agg(x) KEEP (DENSE_RANK FIRST|LAST ORDER BY k)` is Oracle syntax
/// sqlparser 0.62 cannot read. Respell it as the equivalent
/// `KEEP_FIRST_AGG(x) WITHIN GROUP (ORDER BY k)` call, which the binder
/// turns into a KEEP aggregate. Returns `None` when there is no such clause.
fn rewrite_keep_clauses(sql: &str) -> Option<String> {
    // The same text with string and quoted-identifier contents blanked, so
    // structure can be found without tripping over literals.
    let bytes = sql.as_bytes();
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
    let upper: Vec<u8> = masked.iter().map(u8::to_ascii_uppercase).collect();
    let find_word = |from: usize, word: &[u8]| -> Option<usize> {
        let mut at = from;
        while at + word.len() <= upper.len() {
            if &upper[at..at + word.len()] == word
                && (at == 0 || !is_ident_byte(upper[at - 1]))
                && upper
                    .get(at + word.len())
                    .is_none_or(|b| !is_ident_byte(*b))
            {
                return Some(at);
            }
            at += 1;
        }
        None
    };
    let matching_close = |open: usize| -> Option<usize> {
        let mut depth = 0i32;
        for (i, b) in masked.iter().enumerate().skip(open) {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        None
    };
    let mut out = String::with_capacity(sql.len() + 32);
    let mut copied = 0usize;
    let mut search = 0usize;
    let mut changed = false;
    while let Some(keep) = find_word(search, b"KEEP") {
        search = keep + 4;
        // `) KEEP (DENSE_RANK FIRST|LAST ORDER BY ... )`
        let before = upper[..keep].trim_ascii_end();
        if !before.ends_with(b")") {
            continue;
        }
        let call_close = before.len() - 1;
        let Some(open) = (0..=call_close)
            .rev()
            .find(|&i| masked[i] == b'(' && matching_close(i) == Some(call_close))
        else {
            continue;
        };
        let name_end = upper[..open].trim_ascii_end().len();
        let name_start = (0..name_end)
            .rev()
            .take_while(|&i| is_ident_byte(upper[i]))
            .last()
            .unwrap_or(name_end);
        let Some(clause_open) = upper[keep + 4..]
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map(|p| keep + 4 + p)
            .filter(|&p| upper[p] == b'(')
        else {
            continue;
        };
        let Some(clause_close) = matching_close(clause_open) else {
            continue;
        };
        let body = &upper[clause_open + 1..clause_close];
        let body_text = String::from_utf8_lossy(body).to_string();
        let words: Vec<&str> = body_text.split_whitespace().collect();
        if words.len() < 5
            || words[0] != "DENSE_RANK"
            || !matches!(words[1], "FIRST" | "LAST")
            || words[2] != "ORDER"
            || words[3] != "BY"
        {
            continue;
        }
        let first = words[1] == "FIRST";
        let Some(order_at) = find_word(clause_open + 1, b"ORDER") else {
            continue;
        };
        if name_start >= name_end || order_at > clause_close {
            continue;
        }
        out.push_str(&sql[copied..name_start]);
        out.push_str(if first { "KEEP_FIRST_" } else { "KEEP_LAST_" });
        out.push_str(&sql[name_start..=call_close]);
        out.push_str(" WITHIN GROUP (");
        out.push_str(&sql[order_at..clause_close]);
        out.push(')');
        copied = clause_close + 1;
        search = clause_close + 1;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&sql[copied..]);
    Some(out)
}

/// sqlparser 0.62 reads interval qualifiers only for PostgreSQL, and never
/// with Oracle's precisions (`INTERVAL DAY(2) TO SECOND(6)`). Rewrite each
/// such type to an internal custom type of the same byte length, which
/// the engine's type conversion understands. An interval literal has a
/// string between `INTERVAL` and its qualifier, so it never matches. The same
/// goes for `LONG RAW` and for a `NUMBER` with `*` or a negative scale. Returns
/// `None` when there is no such type.
fn rewrite_type_spellings(sql: &str) -> Option<String> {
    let words = lex_ddl_words(sql);
    let is = |index: usize, word: &str| {
        words
            .get(index)
            .is_some_and(|w| !w.quoted && w.upper == word)
    };
    // An optional `( n )` starting at `index`: the digits and the next index.
    let precision = |index: usize| -> (Option<&str>, usize) {
        match (words.get(index), words.get(index + 1), words.get(index + 2)) {
            (Some(open), Some(digits), Some(close))
                if open.lparen
                    && close.rparen
                    && digits.upper.len() == 1
                    && digits.upper.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (Some(digits.upper.as_str()), index + 3)
            }
            _ => (None, index),
        }
    };
    let mut bytes = sql.as_bytes().to_vec();
    let mut rewritten = false;
    for index in 0..words.len() {
        if is(index, "TIMESTAMP") {
            let (digits, next) = precision(index + 1);
            if is(next, "WITH")
                && is(next + 1, "LOCAL")
                && is(next + 2, "TIME")
                && is(next + 3, "ZONE")
            {
                let name = format!("{LOCAL_TIMESTAMP_TYPE}({})", digits.unwrap_or("6"));
                let span = &mut bytes[words[index].start..words[next + 3].end];
                span.fill(b' ');
                span[..name.len()].copy_from_slice(name.as_bytes());
                rewritten = true;
            }
            continue;
        }
        if is(index, "LONG") && is(index + 1, "RAW") {
            let span = &mut bytes[words[index].start..words[index + 1].end];
            span.fill(b' ');
            span[..LONG_RAW_TYPE.len()].copy_from_slice(LONG_RAW_TYPE.as_bytes());
            rewritten = true;
            continue;
        }
        if is(index, "NUMBER")
            && let Some((name, end)) = respelled_number(sql, &words, index)
        {
            let span = &mut bytes[words[index].start..end];
            span.fill(b' ');
            span[..name.len()].copy_from_slice(name.as_bytes());
            rewritten = true;
            continue;
        }
        if !is(index, "INTERVAL") {
            continue;
        }
        let year_month = is(index + 1, "YEAR");
        if !year_month && !is(index + 1, "DAY") {
            continue;
        }
        let (leading, next) = precision(index + 2);
        if !is(next, "TO") || !is(next + 1, if year_month { "MONTH" } else { "SECOND" }) {
            continue;
        }
        let leading = leading.unwrap_or("2");
        let (name, last) = if year_month {
            (format!("{INTERVAL_YM_TYPE}({leading})"), next + 1)
        } else {
            let (fraction, after) = precision(next + 2);
            let fraction = fraction.unwrap_or("6");
            (
                format!("{INTERVAL_DS_TYPE}({leading},{fraction})"),
                after - 1,
            )
        };
        let span = &mut bytes[words[index].start..words[last].end];
        span.fill(b' ');
        span[..name.len()].copy_from_slice(name.as_bytes());
        rewritten = true;
    }
    if !rewritten {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// The marker type of a `NUMBER` whose modifiers sqlparser cannot read, and
/// where the written type ends.
fn respelled_number(sql: &str, words: &[DdlWord], index: usize) -> Option<(String, usize)> {
    let open = words.get(index + 1).filter(|word| word.lparen)?;
    let close = words[index + 2..].iter().find(|word| word.rparen)?;
    let inner: String = sql[open.end..close.start]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let (precision, scale) = inner.split_once(',').unwrap_or((&inner, "0"));
    let number = |text: &str| {
        (!text.is_empty() && text.len() <= 3 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.to_string())
    };
    let star = precision == "*";
    let precision = if star { "0".into() } else { number(precision)? };
    let (name, scale) = match scale.strip_prefix('-') {
        Some(magnitude) => (NEGATIVE_SCALE_TYPE, number(magnitude)?),
        // `NUMBER(*)` has no scale either.
        None if star && !inner.contains(',') => return Some(("NUMBER".into(), close.end)),
        None if star => (STAR_NUMBER_TYPE, number(scale)?),
        None => return None,
    };
    let name = format!("{name}({precision},{scale})");
    (name.len() <= close.end - words[index].start).then_some((name, close.end))
}

/// sqlparser accepts SQLite/Postgres-style `EXPLAIN SELECT ...` but not
/// Oracle's spelling `EXPLAIN PLAN FOR SELECT ...`. Normalize only that
/// leading utility-statement prefix; the inner query text is left untouched.
fn normalize_explain_plan_for(sql: &str) -> String {
    let mut pos = skip_ws(sql, 0);
    if !word_at(sql, pos, "EXPLAIN") {
        return sql.to_string();
    }
    pos += "EXPLAIN".len();
    pos = skip_ws(sql, pos);
    if !word_at(sql, pos, "PLAN") {
        return sql.to_string();
    }
    pos += "PLAN".len();
    pos = skip_ws(sql, pos);
    if !word_at(sql, pos, "FOR") {
        return sql.to_string();
    }
    pos += "FOR".len();
    format!("EXPLAIN{}", &sql[pos..])
}

/// A statement that starts with `SELECT`, `WITH`, `UPDATE`, `DELETE` or a
/// single-table `INSERT INTO` and mentions no lock `WAIT`. It still goes
/// through the lexical hidden-rowid rewrites.
pub fn is_plain_statement(sql: &str) -> bool {
    let mut words = sql
        .split(|c: char| c.is_ascii_whitespace() || c == '(')
        .filter(|word| !word.is_empty());
    let Some(first) = words.next() else {
        return false;
    };
    let starts_plain = ["SELECT", "WITH", "UPDATE", "DELETE"]
        .iter()
        .any(|keyword| first.eq_ignore_ascii_case(keyword))
        || (first.eq_ignore_ascii_case("INSERT")
            && words
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case("INTO")));
    starts_plain
        && !sql
            .as_bytes()
            .windows(4)
            .any(|window| window.eq_ignore_ascii_case(b"wait"))
}

/// Extract Oracle's `FOR UPDATE ... WAIT <n>` timeout (outside literals/comments)
/// and blank the `WAIT <n>` clause so `sqlparser` 0.62 parses `FOR UPDATE`.
fn extract_for_update_wait(sql: &str) -> Result<(String, Option<u64>), DbError> {
    let Some(tokens) = lex_wait_tokens(sql) else {
        return Ok((sql.to_string(), None));
    };
    let mut for_idx = None;
    for i in 0..tokens.len().saturating_sub(1) {
        if !tokens[i].quoted
            && !tokens[i + 1].quoted
            && tokens[i].text.eq_ignore_ascii_case("FOR")
            && tokens[i + 1].text.eq_ignore_ascii_case("UPDATE")
        {
            for_idx = Some(i);
        }
    }
    let Some(start_idx) = for_idx else {
        return Ok((sql.to_string(), None));
    };
    let mut wait_idx = None;
    for (idx, tok) in tokens.iter().enumerate().skip(start_idx + 2) {
        if !tok.quoted && tok.text.eq_ignore_ascii_case("WAIT") {
            wait_idx = Some(idx);
            break;
        }
    }
    let Some(w) = wait_idx else {
        return Ok((sql.to_string(), None));
    };
    let Some(num_tok) = tokens.get(w + 1) else {
        return Err(DbError::Syntax("expected wait seconds after WAIT".into()));
    };
    if num_tok.quoted {
        return Err(DbError::Syntax(
            "expected numeric seconds after WAIT".into(),
        ));
    }
    let seconds: u64 = num_tok
        .text
        .parse()
        .map_err(|_| DbError::Syntax(format!("invalid WAIT seconds `{}`", num_tok.text)))?;
    let mut out = sql.as_bytes().to_vec();
    for b in &mut out[tokens[w].start..num_tok.end] {
        *b = b' ';
    }
    let rewritten = String::from_utf8(out)
        .map_err(|_| DbError::Internal("WAIT preprocessing broke UTF-8".into()))?;
    Ok((rewritten, Some(seconds)))
}

struct WaitSpanToken {
    text: String,
    quoted: bool,
    start: usize,
    end: usize,
}

fn lex_wait_tokens(sql: &str) -> Option<Vec<WaitSpanToken>> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            let q = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    if bytes.get(i + 1) == Some(&q) {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push(WaitSpanToken {
                text: sql[start..i].to_string(),
                quoted: true,
                start,
                end: i,
            });
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(WaitSpanToken {
                text: sql[start..i].to_string(),
                quoted: false,
                start,
                end: i,
            });
            continue;
        }
        let ch = sql[i..].chars().next()?;
        let start = i;
        i += ch.len_utf8();
        out.push(WaitSpanToken {
            text: ch.to_string(),
            quoted: false,
            start,
            end: i,
        });
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PartitionDdlToken {
    text: String,
    quoted: bool,
}

fn lex_partition_ddl_tokens(sql: &str) -> Option<Vec<PartitionDdlToken>> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if byte == b'"' {
            i += 1;
            let mut value = String::new();
            loop {
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        value.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = sql.get(i..)?.chars().next()?;
                    value.push(ch);
                    i += ch.len_utf8();
                }
            }
            out.push(PartitionDdlToken {
                text: value,
                quoted: true,
            });
            continue;
        }
        if byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$' | b'#') {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            out.push(PartitionDdlToken {
                text: sql[start..i].to_string(),
                quoted: false,
            });
            continue;
        }
        if matches!(byte, b'.' | b',' | b'(' | b')') {
            out.push(PartitionDdlToken {
                text: (byte as char).to_string(),
                quoted: false,
            });
            i += 1;
            continue;
        }
        return None;
    }
    Some(out)
}

fn ddl_token_is(tokens: &[PartitionDdlToken], index: usize, word: &str) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| !token.quoted && token.text.eq_ignore_ascii_case(word))
}

fn parse_ddl_object_name(tokens: &[PartitionDdlToken], pos: &mut usize) -> Option<ObjectName> {
    let mut idents = Vec::new();
    loop {
        let token = tokens.get(*pos)?;
        if token.quoted {
            idents.push(Ident::with_quote('"', token.text.clone()));
        } else if token
            .text
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || matches!(ch, '_' | '$' | '#'))
        {
            idents.push(Ident::new(token.text.clone()));
        } else {
            return None;
        }
        *pos += 1;
        if ddl_token_is(tokens, *pos, ".") {
            *pos += 1;
            continue;
        }
        return Some(ObjectName::from(idents));
    }
}

fn parse_ddl_partition_list(tokens: &[PartitionDdlToken], pos: &mut usize) -> Option<Vec<Expr>> {
    let parenthesized = ddl_token_is(tokens, *pos, "(");
    if parenthesized {
        *pos += 1;
    }
    let mut partitions = Vec::new();
    loop {
        let token = tokens.get(*pos)?;
        if token
            .text
            .chars()
            .next()
            .is_none_or(|ch| !(ch.is_ascii_alphabetic() || matches!(ch, '_' | '$' | '#')))
            && !token.quoted
        {
            return None;
        }
        let ident = if token.quoted {
            Ident::with_quote('"', token.text.clone())
        } else {
            Ident::new(token.text.clone())
        };
        partitions.push(Expr::Identifier(ident));
        *pos += 1;
        if ddl_token_is(tokens, *pos, ",") {
            *pos += 1;
            continue;
        }
        break;
    }
    if parenthesized {
        if !ddl_token_is(tokens, *pos, ")") {
            return None;
        }
        *pos += 1;
    }
    (!partitions.is_empty()).then_some(partitions)
}

fn consume_update_indexes(tokens: &[PartitionDdlToken], pos: &mut usize) -> bool {
    if ddl_token_is(tokens, *pos, "UPDATE") && ddl_token_is(tokens, *pos + 1, "INDEXES") {
        *pos += 2;
        return true;
    }
    false
}

/// Parse Oracle's manual partition maintenance forms that sqlparser does not
/// tokenize as Oracle syntax:
///
/// * `ALTER TABLE t DROP PARTITION p [UPDATE INDEXES]`
/// * `ALTER TABLE t TRUNCATE PARTITION p [DROP|REUSE STORAGE] [UPDATE INDEXES]`
///
/// The result is still the normal sqlparser AST (`AlterTable`/`Truncate`), so
/// execution continues to operate on typed AST nodes rather than SQL strings.
fn parse_oracle_partition_ddl(sql: &str) -> Option<Statement> {
    let tokens = lex_partition_ddl_tokens(sql)?;
    let mut pos = 0usize;
    if !ddl_token_is(&tokens, pos, "ALTER") {
        return None;
    }
    pos += 1;
    if !ddl_token_is(&tokens, pos, "TABLE") {
        return None;
    }
    pos += 1;
    let table_name = parse_ddl_object_name(&tokens, &mut pos)?;

    if ddl_token_is(&tokens, pos, "DROP") {
        pos += 1;
        if !ddl_token_is(&tokens, pos, "PARTITION") {
            return None;
        }
        pos += 1;
        if ddl_token_is(&tokens, pos, "IF") {
            return None;
        }
        let partitions = parse_ddl_partition_list(&tokens, &mut pos)?;
        consume_update_indexes(&tokens, &mut pos);
        if pos != tokens.len() {
            return None;
        }
        let partition_sql = partitions
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let normalized = format!("ALTER TABLE {table_name} DROP PARTITION ({partition_sql})");
        return Parser::parse_sql(&OracleDialect {}, &normalized)
            .ok()?
            .into_iter()
            .next();
    }

    if ddl_token_is(&tokens, pos, "TRUNCATE") {
        pos += 1;
        if !ddl_token_is(&tokens, pos, "PARTITION") {
            return None;
        }
        pos += 1;
        let partitions = parse_ddl_partition_list(&tokens, &mut pos)?;
        if (ddl_token_is(&tokens, pos, "DROP") || ddl_token_is(&tokens, pos, "REUSE"))
            && ddl_token_is(&tokens, pos + 1, "STORAGE")
        {
            pos += 2;
        }
        consume_update_indexes(&tokens, &mut pos);
        if pos != tokens.len() {
            return None;
        }
        let partition_sql = partitions
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let normalized = format!("TRUNCATE TABLE {table_name} PARTITION ({partition_sql})");
        return Parser::parse_sql(&OracleDialect {}, &normalized)
            .ok()?
            .into_iter()
            .next();
    }

    None
}

#[derive(Debug)]
struct SequenceToken {
    start: usize,
    end: usize,
    text: String,
}

fn lex_sequence_tokens(sql: &str) -> Vec<SequenceToken> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if ch == '"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'"' {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
        } else if ch == '\'' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
        } else if ch.is_ascii_alphabetic() || matches!(ch, '_' | '$' | '#') {
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else if !ch.is_ascii() {
            // Part of a wider character: an identifier or inside no token here.
            i += 1;
            while i < bytes.len() && !bytes[i].is_ascii() {
                i += 1;
            }
        } else if ch.is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
                i += 1;
            }
        } else {
            i += 1;
        }
        tokens.push(SequenceToken {
            start,
            end: i,
            text: sql[start..i].to_string(),
        });
    }
    tokens
}

fn sequence_token_is(tokens: &[SequenceToken], index: usize, word: &str) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token.text.eq_ignore_ascii_case(word))
}

fn sequence_number_end(tokens: &[SequenceToken], mut index: usize) -> Option<usize> {
    if sequence_token_is(tokens, index, "+") || sequence_token_is(tokens, index, "-") {
        index += 1;
    }
    let token = tokens.get(index)?;
    token
        .text
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_digit())
        .then_some(index + 1)
}

fn parse_sequence_clause(
    sql: &str,
    tokens: &[SequenceToken],
    index: usize,
) -> Option<(usize, String, usize)> {
    let numeric = |keyword_end: usize| -> Option<(String, usize)> {
        let end = sequence_number_end(tokens, keyword_end)?;
        let start = if sequence_token_is(tokens, keyword_end, "+")
            || sequence_token_is(tokens, keyword_end, "-")
        {
            tokens[keyword_end].start
        } else {
            tokens[end - 1].start
        };
        Some((sql[start..tokens[end - 1].end].trim().to_string(), end))
    };
    if sequence_token_is(tokens, index, "INCREMENT") {
        let mut cursor = index + 1;
        if sequence_token_is(tokens, cursor, "BY") {
            cursor += 1;
        }
        let (number, end) = numeric(cursor)?;
        return Some((0, format!("INCREMENT BY {number}"), end));
    }
    if sequence_token_is(tokens, index, "MINVALUE") {
        let (number, end) = numeric(index + 1)?;
        return Some((1, format!("MINVALUE {number}"), end));
    }
    if sequence_token_is(tokens, index, "MAXVALUE") {
        let (number, end) = numeric(index + 1)?;
        return Some((2, format!("MAXVALUE {number}"), end));
    }
    if sequence_token_is(tokens, index, "START") {
        let mut cursor = index + 1;
        if sequence_token_is(tokens, cursor, "WITH") {
            cursor += 1;
        }
        let (number, end) = numeric(cursor)?;
        return Some((3, format!("START WITH {number}"), end));
    }
    if sequence_token_is(tokens, index, "CACHE") {
        let (number, end) = numeric(index + 1)?;
        return Some((4, format!("CACHE {number}"), end));
    }
    if sequence_token_is(tokens, index, "NOCACHE") {
        return Some((4, String::new(), index + 1));
    }
    if sequence_token_is(tokens, index, "CYCLE") {
        return Some((5, "CYCLE".into(), index + 1));
    }
    if sequence_token_is(tokens, index, "NOCYCLE") {
        return Some((5, "NO CYCLE".into(), index + 1));
    }
    if sequence_token_is(tokens, index, "NOMINVALUE") {
        return Some((1, "NO MINVALUE".into(), index + 1));
    }
    if sequence_token_is(tokens, index, "NOMAXVALUE") {
        return Some((2, "NO MAXVALUE".into(), index + 1));
    }
    if sequence_token_is(tokens, index, "NO") {
        if sequence_token_is(tokens, index + 1, "MINVALUE") {
            return Some((1, "NO MINVALUE".into(), index + 2));
        }
        if sequence_token_is(tokens, index + 1, "MAXVALUE") {
            return Some((2, "NO MAXVALUE".into(), index + 2));
        }
        if sequence_token_is(tokens, index + 1, "CACHE") {
            return Some((4, String::new(), index + 2));
        }
        if sequence_token_is(tokens, index + 1, "CYCLE") {
            return Some((5, "NO CYCLE".into(), index + 2));
        }
    }
    None
}

/// sqlparser accepts sequence options only in PostgreSQL's fixed order, while
/// Oracle permits the clauses in any order and also spells `NO CACHE`,
/// `NOCACHE`, `NOMAXVALUE`, and `NOCYCLE` compactly. Tokenize the simple
/// numeric clauses and re-emit them in sqlparser's order. This is lexical DDL
/// normalization only; sequence execution still uses the parsed AST directly.
fn reorder_start_before_increment(sql: &str) -> Option<String> {
    let tokens = lex_sequence_tokens(sql);
    let mut cursor = 0usize;
    if !sequence_token_is(&tokens, cursor, "CREATE") {
        return None;
    }
    cursor += 1;
    if sequence_token_is(&tokens, cursor, "TEMPORARY") || sequence_token_is(&tokens, cursor, "TEMP")
    {
        cursor += 1;
    }
    if !sequence_token_is(&tokens, cursor, "SEQUENCE") {
        return None;
    }
    cursor += 1;
    if sequence_token_is(&tokens, cursor, "IF")
        && sequence_token_is(&tokens, cursor + 1, "NOT")
        && sequence_token_is(&tokens, cursor + 2, "EXISTS")
    {
        cursor += 3;
    }
    cursor += 1; // first object-name token
    while sequence_token_is(&tokens, cursor, ".") && tokens.get(cursor + 1).is_some() {
        cursor += 2;
    }
    if cursor >= tokens.len() || sequence_token_is(&tokens, cursor, "AS") {
        return None;
    }
    let prefix_end = tokens.get(cursor.wrapping_sub(1))?.end;
    let clauses = ordered_sequence_clauses(sql, &tokens, cursor, tokens.len())?;
    Some(format!("{} {clauses}", sql[..prefix_end].trim_end()))
}

/// The sequence clauses of `tokens[from..to]` in sqlparser's order, or `None`
/// when there are none or something else is among them.
fn ordered_sequence_clauses(
    sql: &str,
    tokens: &[SequenceToken],
    from: usize,
    to: usize,
) -> Option<String> {
    let mut cursor = from;
    let mut clauses = Vec::new();
    while cursor < to {
        let (rank, clause, end) = parse_sequence_clause(sql, tokens, cursor)?;
        clauses.push((rank, clause));
        cursor = end;
    }
    if clauses.is_empty() || cursor != to {
        return None;
    }
    clauses.sort_by_key(|(rank, _)| *rank);
    Some(
        clauses
            .into_iter()
            .filter(|(_, clause)| !clause.is_empty())
            .map(|(_, clause)| clause)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// The options of `AS IDENTITY (...)` columns in sqlparser's order. They are
/// the clauses of `CREATE SEQUENCE`, in any order.
fn reorder_identity_options(sql: &str) -> Option<String> {
    let tokens = lex_sequence_tokens(sql);
    let mut out = String::new();
    let mut copied = 0;
    let mut cursor = 0;
    while cursor < tokens.len() {
        cursor += 1;
        if !(sequence_token_is(&tokens, cursor - 1, "AS")
            && sequence_token_is(&tokens, cursor, "IDENTITY")
            && sequence_token_is(&tokens, cursor + 1, "("))
        {
            continue;
        }
        let from = cursor + 2;
        let to = (from..tokens.len()).find(|at| tokens[*at].text == ")")?;
        if let Some(clauses) = ordered_sequence_clauses(sql, &tokens, from, to) {
            out.push_str(&sql[copied..tokens[from - 1].end]);
            out.push_str(&clauses);
            copied = tokens[to].start;
        }
        cursor = to;
    }
    (copied > 0).then(|| out + &sql[copied..])
}

/// Blank the second word of `DROP TABLE t CASCADE CONSTRAINTS`, which
/// sqlparser reads as a plain `CASCADE`. Without that word the clause is not
/// Oracle's, and sqlparser would accept it all the same.
fn blank_cascade_constraints(sql: &str) -> Result<Option<String>, DbError> {
    let dropped = sql.trim_start();
    if !starts_with_word(dropped.as_bytes(), b"DROP") {
        return Ok(None);
    }
    let tokens = lex_sequence_tokens(sql);
    if !["TABLE", "VIEW"]
        .iter()
        .any(|kind| sequence_token_is(&tokens, 1, kind))
    {
        return Ok(None);
    }
    // From the third token on: the first possible name may be any word.
    for at in 3..tokens.len() {
        if sequence_token_is(&tokens, at, "CASCADE") && tokens[at - 1].text != "." {
            let Some(word) = tokens
                .get(at + 1)
                .filter(|token| token.text.eq_ignore_ascii_case("CONSTRAINTS"))
            else {
                return Err(DbError::Syntax(
                    "missing keyword: CASCADE must be followed by CONSTRAINTS".into(),
                ));
            };
            let mut out = sql.to_string();
            out.replace_range(word.start..word.end, &" ".repeat(word.end - word.start));
            return Ok(Some(out));
        }
        if sequence_token_is(&tokens, at, "RESTRICT") && tokens[at - 1].text != "." {
            return Err(DbError::Syntax("RESTRICT is not a DROP option".into()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_rowid_preprocessing_preserves_utf8_exactly() {
        let sql = "select _rowid, 'café 🚀 ' as txt -- comentário 🚀\nfrom t";
        let out = preprocess_hidden_rowid(sql);
        assert!(out.contains("'café 🚀 '"));
        assert!(out.contains("-- comentário 🚀"));
        assert!(out.contains("\"_ROWID\""));
        assert!(!out.contains(" _rowid,"));
    }
}

#[cfg(test)]
mod ladder_tests {
    use super::*;
    use sqlparser::dialect::OracleDialect;
    use sqlparser::parser::Parser;

    fn parse(sql: &str) -> Result<(Vec<Statement>, ()), DbError> {
        Parser::parse_sql(&OracleDialect {}, sql)
            .map(|statements| (statements, ()))
            .map_err(|error| DbError::Syntax(error.to_string()))
    }

    #[test]
    fn oracle_clauses_leave_typed_side_results() {
        let parsed = parse_statements("SELECT id FROM t FOR UPDATE WAIT 5", false, parse, |_| {
            Ok(())
        })
        .unwrap();
        assert_eq!(parsed.for_update_wait, Some(5));
        assert!(parsed.partition_clause.is_none());
    }
}
