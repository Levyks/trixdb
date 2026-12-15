//! SQL statement splitting, sqlparser integration, and Oracle clause extensions.

use std::sync::Arc;

use sqlparser::ast::{BinaryOperator, Expr, Ident, ObjectName, Statement, Value};
use sqlparser::dialect::{MySqlDialect, OracleDialect};
use sqlparser::parser::Parser;
use trixdb_core::{DbError, IntervalUnit};
use trixdb_core::sqltext::OriginMap;

use trixdb_core::Dialect;
use trixdb_core::datetime::parse_timestamp;
use trixdb_core::sqltext::{INTERVAL_DS_TYPE, INTERVAL_YM_TYPE, LOCAL_TIMESTAMP_TYPE, skip_leading_comments};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPartitionClause {
    pub name: String,
    /// Exclusive upper transition bound in UTC microseconds. The first
    /// explicit range partition covers `( -inf, high_bound )` and each later
    /// one starts at the preceding partition's high bound.
    pub high_bound: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionClause {
    pub column: String,
    pub interval_unit: IntervalUnit,
    pub interval_count: u32,
    pub retention: Option<(IntervalUnit, u32)>,
    pub initial_partitions: Vec<InitialPartitionClause>,
}

#[derive(Debug, Clone)]
pub struct ParsedStatement {
    pub statement: Statement,
    pub partition_clause: Option<PartitionClause>,
    /// Immutable original source text as sent (after leading comments), never
    /// rewritten or reconstructed from a formatted AST (G14.C).
    pub original_sql: Arc<str>,
    /// Byte-accurate origin map from frontend nodes/extensions to the original
    /// source spans (G14.A/C).
    pub origin: OriginMap,
    /// Lexical bind-slot assignment fixed at parse time. Every placeholder
    /// occurrence in `statement` is an internal occurrence token resolvable
    /// through this layout; slots can never depend on visitation order.
    pub bind_layout: crate::params::BindLayout,
    /// Set for the account and session statements sqlparser cannot read;
    /// `statement` is then a placeholder that nothing executes.
    pub account: Option<Box<crate::account::AccountStatement>>,
    /// Seconds specified in Oracle `FOR UPDATE ... WAIT <n>` (extracted
    /// pre-parse because `sqlparser` 0.62 only parses `NOWAIT`/`SKIP LOCKED`).
    pub for_update_wait: Option<u64>,
    /// Set for Oracle statements sqlparser cannot represent; `statement` is
    /// then a placeholder that nothing executes.
    pub extension: Option<Box<StatementExtension>>,
    /// Oracle `CREATE TABLE` clauses the sqlparser AST has no place for.
    pub create_hints: crate::ddl::OracleCreateHints,
    /// What the statement can do, classified once when it is built.
    effects: crate::effects::Effects,
}

#[derive(Debug, Clone)]
pub enum StatementExtension {
    Ddl(crate::ddl::OracleDdlCommand),
    /// Multitable `INSERT ALL` / `INSERT FIRST`, parsed again by its executor.
    InsertAll,
}

impl ParsedStatement {
    pub fn is_ddl(&self) -> bool {
        match self.extension.as_deref() {
            Some(StatementExtension::Ddl(_)) => true,
            Some(StatementExtension::InsertAll) => false,
            None => matches!(
                self.statement,
                Statement::CreateTable(_)
                    | Statement::CreateView(_)
                    | Statement::CreateIndex(_)
                    | Statement::CreateSequence { .. }
                    | Statement::CreateDatabase { .. }
                    | Statement::CreateSchema { .. }
                    | Statement::Drop { .. }
                    | Statement::AlterTable(_)
                    | Statement::Truncate(_)
                    | Statement::Analyze(_)
            ),
        }
    }

    /// Whether the statement controls transaction boundaries (`COMMIT`, `ROLLBACK`,
    /// `START TRANSACTION`, `SET TRANSACTION`, `SAVEPOINT`, `RELEASE SAVEPOINT`).
    pub fn is_tx_control(&self) -> bool {
        matches!(
            self.statement,
            Statement::Commit { .. }
                | Statement::Rollback { .. }
                | Statement::StartTransaction { .. }
                | Statement::Savepoint { .. }
                | Statement::ReleaseSavepoint { .. }
                | Statement::Set(sqlparser::ast::Set::SetTransaction { .. })
        )
    }

    /// Whether the statement mutates session-wide state (`USE`, `SET autocommit`, `ALTER SESSION`).
    pub fn is_session_state(&self) -> bool {
        if matches!(
            self.account.as_deref(),
            Some(crate::account::AccountStatement::AlterSession(_))
        ) {
            return true;
        }
        match &self.statement {
            Statement::Use(_) => true,
            Statement::Set(sqlparser::ast::Set::SingleAssignment { variable, .. }) => variable
                .0
                .last()
                .and_then(|p| p.as_ident())
                .is_some_and(|id| id.value.eq_ignore_ascii_case("autocommit")),
            _ => false,
        }
    }

    /// Whether the statement reports a row count.
    pub fn is_dml(&self) -> bool {
        matches!(
            self.extension.as_deref(),
            Some(StatementExtension::InsertAll)
        ) || matches!(
            self.statement,
            Statement::Insert(_)
                | Statement::Update(_)
                | Statement::Delete(_)
                | Statement::Merge(_)
        )
    }

    /// What the statement can do: reads, writes, definition changes, sequence
    /// allocation, row locks and code it may run. Computed once.
    pub fn effects(&self) -> crate::effects::Effects {
        self.effects
    }

    /// Whether a read-only session may run the statement.
    pub fn is_read_only(&self) -> bool {
        !self.effects.refused_by_read_only_session()
    }

    /// Classify the statement; every constructor ends here.
    fn finish(mut self) -> Self {
        self.effects = if let Some(account) = &self.account {
            if matches!(
                account.as_ref(),
                crate::account::AccountStatement::AlterSession(_)
            ) {
                crate::effects::Effects::NONE
            } else {
                crate::effects::Effects::schema()
            }
        } else {
            match self.extension.as_deref() {
                Some(StatementExtension::Ddl(_)) => crate::effects::Effects::schema(),
                Some(StatementExtension::InsertAll) => crate::effects::Effects {
                    reads: true,
                    writes: true,
                    invokes_code: true,
                    allocates_sequence: self.original_sql.to_ascii_uppercase().contains("NEXTVAL"),
                    ..crate::effects::Effects::NONE
                },
                None => crate::effects::classify(&self.statement),
            }
        };
        self
    }

    /// A statement a session command builds itself instead of parsing text.
    pub(crate) fn synthetic(statement: Statement, sql: &str) -> Self {
        Self {
            statement,
            ..Self::placeholder(sql, Default::default(), None)
        }
        .finish()
    }

    fn placeholder(
        sql: &str,
        bind_layout: crate::params::BindLayout,
        extension: Option<StatementExtension>,
    ) -> Self {
        let mut origin = OriginMap::default();
        let _ = origin.record(0, 0, sql.len(), sql.len());
        Self {
            statement: Statement::Discard {
                object_type: sqlparser::ast::DiscardObject::ALL,
            },
            partition_clause: None,
            original_sql: Arc::from(sql),
            origin,
            bind_layout,
            account: None,
            for_update_wait: None,
            extension: extension.map(Box::new),
            create_hints: Default::default(),
            effects: crate::effects::Effects::NONE,
        }
    }
}

/// Split input at top-level semicolons while respecting strings, quoted
/// identifiers, and line/block comments. Comments before a statement are
/// dropped, so nothing but comments is no statement at all.
/// Is this `CREATE [OR REPLACE] PROCEDURE|FUNCTION|PACKAGE|TRIGGER ...`? Such
/// a statement carries a body whose semicolons do not end it.
pub fn is_program_unit_ddl(sql: &str) -> bool {
    let rest = skip_leading_comments(sql);
    let mut words = rest.split_whitespace().map(str::to_ascii_uppercase);
    if words.next().as_deref() != Some("CREATE") {
        return false;
    }
    let mut next = words.next();
    if next.as_deref() == Some("OR") {
        words.next();
        next = words.next();
    }
    if matches!(next.as_deref(), Some("EDITIONABLE" | "NONEDITIONABLE")) {
        next = words.next();
    }
    // The routine name may follow immediately, as in `PROCEDURE p(x NUMBER)`.
    matches!(
        next.as_deref(),
        Some("PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER")
    )
}

pub fn split_statements(sql: &str) -> Result<Vec<String>, DbError> {
    if is_program_unit_ddl(sql) {
        let body = sql.trim().trim_end_matches('/').trim();
        return Ok(vec![body.to_string()]);
    }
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
                if chars.peek() == Some(&'\'')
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
            '`' => {
                backtick = true;
                current.push(ch);
            }
            '-' if chars.peek() == Some(&'-') => {
                line_comment = true;
                current.push(ch);
                current.push(chars.next().expect("peeked dash"));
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

/// Consume the delimiter and body of a `q'` literal, appending it as `'...'`.
#[allow(dead_code)]
fn push_quote_delimited(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
) -> Result<(), DbError> {
    let unterminated = || DbError::Syntax("unterminated string or comment".into());
    let closer = match chars.next().ok_or_else(unterminated)? {
        '[' => ']',
        '{' => '}',
        '(' => ')',
        '<' => '>',
        other => other,
    };
    out.push('\'');
    loop {
        match chars.next().ok_or_else(unterminated)? {
            ch if ch == closer && chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
                return Ok(());
            }
            '\'' => out.push_str("''"),
            ch => out.push(ch),
        }
    }
}

fn is_identifier_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '#')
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
fn preprocess_hidden_rowid(sql: &str) -> String {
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
    String::from_utf8(out).expect("preprocessing only removes ASCII `_rowid` bytes")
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

/// Oracle constraint-state keywords that spell exactly this engine's only
/// behavior — constraints are always enforced and always validated — so they
/// can be blanked without semantic change.
const CONSTRAINT_STATE_NOOP: &[&str] = &["ENABLE", "VALIDATE"];

/// Constraint states that change enforcement or validation timing. These
/// must fail honestly rather than be silently accepted.
const CONSTRAINT_STATE_UNSUPPORTED: &[&str] = &[
    "DISABLE",
    "NOVALIDATE",
    "DEFERRABLE",
    "NORELY",
    "RELY",
];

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
                    "Oracle constraint state `{}` changes enforcement or validation and is not implemented: constraints are always enforced (ENABLE VALIDATE)",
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
                && upper.get(at + word.len()).is_none_or(|b| !is_ident_byte(*b))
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
        let Some(open) = (0..=call_close).rev().find(|&i| {
            masked[i] == b'(' && matching_close(i) == Some(call_close)
        }) else {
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
/// [`crate::values::convert_data_type`] understands. An interval literal has a
/// string between `INTERVAL` and its qualifier, so it never matches. Returns
/// `None` when there is no interval type.
fn rewrite_interval_types(sql: &str) -> Option<String> {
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

/// sqlparser reads `doc->>'$.a' = 1` as `doc->>('$.a' = 1)`, and `1 = doc->'$.a'`
/// as `(1 = doc)->'$.a'`. The arrow takes a column on its left and a path on
/// its right, so move whatever else it captured back outside.
fn regroup_json_arrow(expr: &mut Expr) {
    let Expr::BinaryOp { left, op, right } = expr else {
        return;
    };
    if !matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        return;
    }
    let op = op.clone();
    if leftmost(right).is_some() {
        let mut outer = std::mem::replace(right.as_mut(), Expr::value(Value::Null));
        let slot = leftmost(&mut outer).expect("checked above");
        let path = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: left.clone(),
            op,
            right: Box::new(path),
        };
        *expr = outer;
        // The new arrow may still hold a comparison on its left.
        if let Some(inner) = leftmost(expr) {
            regroup_json_arrow(inner);
        }
    } else if matches!(left.as_ref(), Expr::BinaryOp { .. }) {
        let path = right.clone();
        let mut outer = std::mem::replace(left.as_mut(), Expr::value(Value::Null));
        let mut slot = &mut outer;
        while let Expr::BinaryOp { right, .. } = slot {
            slot = right;
        }
        let column = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: Box::new(column),
            op,
            right: path,
        };
        *expr = outer;
    }
}

/// The leftmost operand of a predicate or arithmetic expression, if `expr` is
/// one.
fn leftmost(expr: &mut Expr) -> Option<&mut Expr> {
    let inner = match expr {
        Expr::BinaryOp { left, .. } => left,
        Expr::Like { expr, .. }
        | Expr::InList { expr, .. }
        | Expr::InSubquery { expr, .. }
        | Expr::Between { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr) => expr,
        _ => return None,
    };
    if is_operator(inner) {
        leftmost(inner)
    } else {
        Some(inner)
    }
}

fn is_operator(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::BinaryOp { .. }
            | Expr::Like { .. }
            | Expr::InList { .. }
            | Expr::InSubquery { .. }
            | Expr::Between { .. }
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
    )
}

/// A statement that starts with `SELECT`, `WITH`, `UPDATE`, `DELETE` or a
/// single-table `INSERT INTO` and mentions no lock `WAIT`. It still goes
/// through the lexical rewrites of [`preprocess_hidden_rowid`].
fn is_plain_statement(sql: &str) -> bool {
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

pub fn parse_statement(sql: &str, dialect: Dialect) -> Result<ParsedStatement, DbError> {
    let sql = skip_leading_comments(sql);
    // Closed frontend dispatch happens once here, at statement compilation
    // entry (G14.B). The rest of parsing and binding receives one frontend.
    let frontend = crate::dialect::Frontend::for_dialect(dialect);
    if frontend.supports_account_statements()
        && let Some(account) = crate::account::parse(sql)
    {
        return Ok(ParsedStatement {
            account: Some(Box::new(account?)),
            ..ParsedStatement::placeholder(sql, Default::default(), None)
        }
        .finish());
    }
    let original = sql;
    let mut create_hints = crate::ddl::OracleCreateHints::default();
    let mut rewritten_ddl = None;
    // The Oracle preprocessing passes below each lex the whole statement, to
    // find DDL, multitable inserts or clauses a plain query or DML statement
    // cannot contain.
    let plain = dialect == Dialect::Oracle && is_plain_statement(sql);
    if dialect == Dialect::Oracle && !plain {
        if let Some(command) = crate::ddl::parse_oracle_ddl_statement(sql, dialect)? {
            return Ok(ParsedStatement::placeholder(
                sql,
                Default::default(),
                Some(StatementExtension::Ddl(command)),
            )
            .finish());
        }
        if let Some(layout) = crate::dml::scan_insert_all(sql, dialect)? {
            return Ok(ParsedStatement::placeholder(
                sql,
                layout,
                Some(StatementExtension::InsertAll),
            )
            .finish());
        }
        if let Some(preprocessed) = crate::ddl::preprocess_oracle_ddl(sql, dialect)? {
            create_hints = preprocessed.hints;
            rewritten_ddl = Some(preprocessed.sql);
        }
    }
    let sql = rewritten_ddl.as_deref().unwrap_or(original);
    // Oracle-only preprocessing is dispatched before any transformation runs
    // (D3.2): EXPLAIN PLAN normalization, hidden ROWID rewriting, interval
    // partition extraction, partition-DDL fallback and sequence clause
    // reordering are Oracle syntax and must never shape MySQL statements,
    // even when sqlparser's MySQL dialect would accept pieces of them.
    let (sql, partition_clause, for_update_wait) = match dialect {
        Dialect::Oracle if plain => (
            crate::json_clause::fold(&preprocess_hidden_rowid(sql)),
            None,
            None,
        ),
        Dialect::Oracle => {
            let sql = normalize_explain_plan_for(sql);
            let sql = crate::json_clause::fold(&preprocess_hidden_rowid(&sql));
            let (base_sql, partition_clause) = extract_partition_clause(&sql, dialect)?;
            let (base_sql, for_update_wait) = extract_for_update_wait(&base_sql)?;
            (base_sql, partition_clause, for_update_wait)
        }
        Dialect::MySql => {
            // No Oracle transforms; the partition extension does not exist in
            // this dialect at all.
            (sql.to_string(), None, None)
        }
    };
    let base_sql = &sql;
    // Tokenize once per text variant, rewriting every placeholder occurrence
    // into an internal occurrence token and fixing its slot lexically before
    // the planner ever visits an expression.
    let parse_with = |text: &str| -> Result<(Vec<Statement>, crate::params::BindLayout), DbError> {
        let scanned = crate::params::scan_statement(text, dialect)?;
        let parsed = match &frontend {
            crate::dialect::Frontend::Oracle(_) => Parser::new(&OracleDialect {})
                .with_tokens_with_locations(scanned.tokens)
                .parse_statements(),
            crate::dialect::Frontend::MySql(_) => Parser::new(&MySqlDialect {})
                .with_tokens_with_locations(scanned.tokens)
                .parse_statements(),
        };
        parsed
            .map(|statements| (statements, scanned.layout))
            .map_err(|error| DbError::Syntax(error.to_string()))
    };
    // Interval types are rewritten only after sqlparser has rejected the text.
    let mut attempt = parse_with(base_sql);
    let mut interval_text = None;
    if attempt.is_err()
        && dialect == Dialect::Oracle
        && let Some(rewritten) = rewrite_interval_types(base_sql)
    {
        attempt = parse_with(&rewritten);
        interval_text = Some(rewritten);
    }
    let mut keep_text = None;
    if attempt.is_err()
        && dialect == Dialect::Oracle
        && let Some(rewritten) = rewrite_keep_clauses(interval_text.as_deref().unwrap_or(base_sql))
    {
        attempt = parse_with(&rewritten);
        keep_text = Some(rewritten);
    }
    let base_sql: &str = keep_text
        .as_deref()
        .or(interval_text.as_deref())
        .unwrap_or(base_sql);
    let (mut statements, bind_layout) = match attempt {
        Ok(pair) => pair,
        Err(first_error) => {
            // Oracle DDL constraint states (`NOT NULL ENABLE` et al.) are
            // beyond sqlparser 0.62: blank the no-op states
            // position-preservingly and retry once. Enforcement-changing
            // states fail inside the neutralizer with an explicit error.
            let constraint_text: Option<String> = if dialect == Dialect::Oracle {
                let head = base_sql.trim_start().to_uppercase();
                if head.starts_with("CREATE") || head.starts_with("ALTER") {
                    neutralize_constraint_states(base_sql)?
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(neutralized) = constraint_text {
                parse_with(&neutralized)?
            } else if dialect == Dialect::MySql
                && let Some(respelled) = respell_mysql_mod(base_sql)
            {
                // `a MOD b` is MySQL's spelling of `a % b`; sqlparser reads
                // the keyword as an alias. Same-width respelling keeps the
                // error positions and the bind layout.
                parse_with(&respelled)?
            } else if dialect == Dialect::Oracle
                && let Some(statement) = parse_oracle_partition_ddl(base_sql)
            {
                // The fallback parser bypasses sqlparser but the layout still
                // comes from the same token scan of the same text.
                let scanned = crate::params::scan_statement(base_sql, dialect)?;
                (vec![statement], scanned.layout)
            } else {
                // sqlparser 0.62 accepts `INCREMENT n` but not Oracle's canonical
                // `INCREMENT BY n` in CREATE SEQUENCE. Normalize only that exact
                // clause spelling and retry; no SQL-dialect translation is involved
                // in execution.
                let upper = base_sql.to_uppercase();
                if upper.trim_start().starts_with("CREATE SEQUENCE") {
                    if let Some(normalized) = reorder_start_before_increment(base_sql) {
                        parse_with(&normalized)?
                    } else {
                        return Err(first_error);
                    }
                } else {
                    return Err(first_error);
                }
            }
        }
    };
    if dialect == Dialect::MySql && sql.contains("->") {
        let _: std::ops::ControlFlow<()> =
            sqlparser::ast::visit_expressions_mut(&mut statements, |expr| {
                regroup_json_arrow(expr);
                std::ops::ControlFlow::Continue(())
            });
    }
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    match &frontend {
        crate::dialect::Frontend::Oracle(_) => pin_source_headings(&mut statement, original),
        crate::dialect::Frontend::MySql(_) => pin_mysql_headings(&mut statement, original),
    }
    let mut origin = OriginMap::default();
    origin.record(0, 0, original.len(), original.len())?;
    Ok(ParsedStatement {
        statement,
        partition_clause,
        original_sql: Arc::from(original),
        origin,
        bind_layout,
        account: None,
        for_update_wait,
        extension: None,
        create_hints,
        effects: crate::effects::Effects::NONE,
    }
    .finish())
}

/// The source text of each item in the select list of the outermost query of
/// `sql`, or `None` when the text is not a plain `SELECT` this scan can
/// split. Literals, quoted names, `q'...'` literals and comments are skipped
/// over; a comment after an item is part of it (Oracle heads the column with
/// it), one before it is not.
fn select_item_sources(sql: &str) -> Option<Vec<String>> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut items: Vec<String> = Vec::new();
    let mut item_start: Option<usize> = None;
    let mut in_list = false;
    let word_at = |at: usize, word: &str| {
        bytes.len() >= at + word.len()
            && bytes[at..at + word.len()].eq_ignore_ascii_case(word.as_bytes())
            && (at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || matches!(bytes[at - 1], b'_' | b'$' | b'#')))
            && bytes
                .get(at + word.len())
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#')))
    };
    let finish = |items: &mut Vec<String>, start: Option<usize>, end: usize| {
        if let Some(start) = start {
            items.push(sql[start..end].trim().to_string());
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        // Comments.
        if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let end = sql[i..].find('\n').map_or(bytes.len(), |n| i + n);
            if in_list && item_start.is_none() {
                i = end;
                continue;
            }
            i = end;
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = sql[i + 2..].find("*/").map_or(bytes.len(), |n| i + 2 + n + 2);
            // A hint right after SELECT is not part of the first heading.
            if in_list && item_start.is_none() {
                i = end;
                continue;
            }
            i = end;
            continue;
        }
        // Literals and quoted identifiers.
        if matches!(c, b'q' | b'Q' | b'n' | b'N') && bytes.get(i + 1) == Some(&b'\'') || (matches!(c, b'n' | b'N') && matches!(bytes.get(i + 1), Some(b'q' | b'Q')) && bytes.get(i + 2) == Some(&b'\'')) {
            let quote = if bytes[i + 1] == b'\'' { i + 1 } else { i + 2 };
            let is_q = matches!(c, b'q' | b'Q') || quote == i + 2;
            if is_q && let Some(&open) = bytes.get(quote + 1) {
                let close = match open {
                    b'[' => b']',
                    b'{' => b'}',
                    b'(' => b')',
                    b'<' => b'>',
                    other => other,
                };
                let mut j = quote + 2;
                while j + 1 < bytes.len() && !(bytes[j] == close && bytes[j + 1] == b'\'') {
                    j += 1;
                }
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
                i = (j + 2).min(bytes.len());
                continue;
            }
        }
        if c == b'\'' || c == b'"' {
            if in_list && item_start.is_none() {
                item_start = Some(i);
            }
            i += 1;
            while i < bytes.len() {
                if bytes[i] == c {
                    if bytes.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        match c {
            b'(' => {
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
                depth += 1;
            }
            b')' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b',' if in_list && depth == 0 => {
                finish(&mut items, item_start.take(), i);
                i += 1;
                continue;
            }
            b';' if depth == 0 => break,
            _ if c.is_ascii_whitespace() => {}
            _ => {
                if depth == 0 && !in_list && word_at(i, "SELECT") {
                    in_list = true;
                    i += 6;
                    // DISTINCT / UNIQUE / ALL.
                    loop {
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if word_at(i, "DISTINCT") {
                            i += 8;
                        } else if word_at(i, "UNIQUE") {
                            i += 6;
                        } else if word_at(i, "ALL") {
                            i += 3;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
                if in_list && depth == 0 && (word_at(i, "FROM") || word_at(i, "UNION") || word_at(i, "INTERSECT") || word_at(i, "MINUS")) {
                    finish(&mut items, item_start.take(), i);
                    return Some(items);
                }
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
            }
        }
        i += 1;
    }
    if in_list {
        finish(&mut items, item_start.take(), bytes.len());
        return Some(items);
    }
    None
}

/// Head every unaliased expression column of the outermost query with the
/// text the client wrote, as Oracle does; the lowering and respelling passes
/// would otherwise leave the rewritten form.
fn pin_source_headings(statement: &mut Statement, sql: &str) {
    use sqlparser::ast::{SelectItem, SetExpr};
    let Statement::Query(query) = statement else {
        return;
    };
    let mut body = query.body.as_mut();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left.as_mut();
    }
    let SetExpr::Select(select) = body else {
        return;
    };
    if !select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::UnnamedExpr(expr) if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))))
    {
        return;
    }
    let Some(items) = select_item_sources(sql) else {
        return;
    };
    if items.len() != select.projection.len() {
        return;
    }
    for (item, source) in select.projection.iter_mut().zip(items) {
        // Only text the parsed expression cannot reproduce needs pinning: a
        // comment, which the lexer drops, or a `q'...'` literal, which is
        // respelled. Anything else heads the same from the expression, and an
        // alias would hide the item from the plan shortcuts that read it bare.
        let lossy = source.contains("/*")
            || source.contains("--")
            || source.to_ascii_lowercase().contains("q'");
        if lossy
            && let SelectItem::UnnamedExpr(expr) = item
            && !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
            && !source.is_empty()
        {
            let heading = crate::planner::oracle_heading_of(&source);
            *item = SelectItem::ExprWithAlias {
                expr: expr.clone(),
                alias: sqlparser::ast::Ident::with_quote('"', heading),
            };
        }
    }
}

/// MySQL heads a result column with the text the client wrote: a column
/// reference keeps its spelling, an expression is its source text. The
/// engine's resolution keys are case-folded, so pin the written heading as an
/// alias (quoted, hence kept exactly).
fn pin_mysql_headings(statement: &mut Statement, sql: &str) {
    drop_from_dual(statement);
    match statement {
        Statement::Query(query) => pin_query_headings(query, select_item_sources(sql)),
        // A view or `CREATE TABLE ... AS` names its columns after the
        // headings of the query that defines it.
        Statement::CreateView(view) => {
            pin_query_headings(&mut view.query, select_item_sources(sql));
        }
        Statement::CreateTable(create) => {
            if let Some(query) = create.query.as_mut() {
                pin_query_headings(query, select_item_sources(sql));
            }
        }
        _ => {}
    }
}

fn pin_query_headings(query: &mut sqlparser::ast::Query, sources: Option<Vec<String>>) {
    use sqlparser::ast::{Ident, SelectItem, SetExpr};
    // A CTE's columns keep the spelling its body gave them.
    if let Some(with) = query.with.as_mut() {
        for cte in &mut with.cte_tables {
            pin_query_headings(&mut cte.query, None);
        }
    }
    let mut body = query.body.as_mut();
    while let SetExpr::SetOperation { left, .. } = body {
        body = left.as_mut();
    }
    let SetExpr::Select(select) = body else {
        return;
    };
    let sources = sources.filter(|items| items.len() == select.projection.len());
    // `information_schema` columns head a result with their own (upper-case)
    // names, whatever case the client wrote.
    let info_schema = select.from.iter().any(|from| {
        std::iter::once(&from.relation)
            .chain(from.joins.iter().map(|join| &join.relation))
            .any(|relation| {
                matches!(relation, sqlparser::ast::TableFactor::Table { name, .. }
                    if name.0.len() == 2
                        && name.0[0].to_string().eq_ignore_ascii_case("information_schema"))
            })
    });
    let mut aliases: Vec<String> = Vec::new();
    for (at, item) in select.projection.iter_mut().enumerate() {
        if let SelectItem::ExprWithAlias { alias, .. } = item {
            // The alias as written; `ORDER BY` below is respelled to match.
            if alias.quote_style.is_none() {
                aliases.push(alias.value.clone());
                alias.quote_style = Some('"');
            }
            continue;
        }
        let SelectItem::UnnamedExpr(expr) = item else {
            continue;
        };
        let heading = match expr {
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) if info_schema => continue,
            Expr::Identifier(ident) => ident.value.clone(),
            Expr::CompoundIdentifier(parts) => match parts.last() {
                Some(last) => last.value.clone(),
                None => continue,
            },
            // A string literal heads its column with its own text.
            Expr::Value(literal)
                if matches!(
                    &literal.value,
                    sqlparser::ast::Value::SingleQuotedString(_)
                        | sqlparser::ast::Value::DoubleQuotedString(_)
                ) =>
            {
                match &literal.value {
                    sqlparser::ast::Value::SingleQuotedString(text)
                    | sqlparser::ast::Value::DoubleQuotedString(text) => text.clone(),
                    _ => continue,
                }
            }
            _ => match sources.as_ref().map(|items| strip_trailing_comment(&items[at])) {
                Some(source) if !source.is_empty() => source,
                _ => continue,
            },
        };
        *item = SelectItem::ExprWithAlias {
            expr: expr.clone(),
            alias: Ident::with_quote('"', heading),
        };
    }
    // `ORDER BY alias` names the alias whatever its case.
    if let Some(order_by) = query.order_by.as_mut()
        && let sqlparser::ast::OrderByKind::Expressions(exprs) = &mut order_by.kind
    {
        for order in exprs {
            if let Expr::Identifier(ident) = &mut order.expr
                && ident.quote_style.is_none()
                && let Some(alias) = aliases.iter().find(|a| a.eq_ignore_ascii_case(&ident.value))
            {
                *ident = Ident::with_quote('"', alias.clone());
            }
        }
    }
}

/// The heading text of a select item without a trailing `-- ...` or
/// `/* ... */` comment.
fn strip_trailing_comment(item: &str) -> String {
    let bytes = item.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if bytes[i] == b'\\' && quote != b'`' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => return item[..i].trim().to_string(),
            b'#' => return item[..i].trim().to_string(),
            b'/' if bytes.get(i + 1) == Some(&b'*') => return item[..i].trim().to_string(),
            _ => i += 1,
        }
    }
    item.trim().to_string()
}

/// `MOD` used as an infix operator (not the `MOD(a, b)` call) respelled `%`.
fn respell_mysql_mod(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut out = bytes.to_vec();
    let mut changed = false;
    let mut i = 0;
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$');
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if bytes[i] == b'\\' && quote != b'`' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b if word(b) => {
                let start = i;
                while i < bytes.len() && word(bytes[i]) {
                    i += 1;
                }
                if sql[start..i].eq_ignore_ascii_case("MOD") && start > 0 {
                    let next = sql[i..].trim_start().bytes().next();
                    let previous = sql[..start].trim_end().bytes().last();
                    // An operator sits between two operands.
                    if next.is_some_and(|n| n != b'(' && n != b',' && n != b')')
                        && previous.is_some_and(|p| word(p) || matches!(p, b')' | b'\'' | b'"' | b'`'))
                    {
                        out[start..i].copy_from_slice(b"%  ");
                        changed = true;
                    }
                }
            }
            _ => i += 1,
        }
    }
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

/// MySQL accepts `FROM DUAL` as the absence of a table, but only where a
/// column list does not need one (`SELECT * FROM DUAL` is still an error), so
/// the clause is dropped from every select whose only source is `DUAL`.
fn drop_from_dual(statement: &mut Statement) {
    use sqlparser::ast::{SetExpr, TableFactor, VisitMut, VisitorMut};
    struct Dual;
    impl VisitorMut for Dual {
        type Break = ();
        fn post_visit_query(&mut self, query: &mut sqlparser::ast::Query) -> std::ops::ControlFlow<()> {
            fn walk(set: &mut SetExpr) {
                match set {
                    SetExpr::Select(select) => {
                        let only_dual = matches!(
                            select.from.as_slice(),
                            [from] if from.joins.is_empty()
                                && matches!(&from.relation, TableFactor::Table { name, alias: None, .. }
                                    if name.0.len() == 1
                                        && name.to_string().eq_ignore_ascii_case("DUAL"))
                        );
                        let star = select.projection.iter().any(|item| {
                            matches!(
                                item,
                                sqlparser::ast::SelectItem::Wildcard(_)
                                    | sqlparser::ast::SelectItem::QualifiedWildcard(..)
                            )
                        });
                        if only_dual && !star {
                            select.from.clear();
                        }
                    }
                    SetExpr::SetOperation { left, right, .. } => {
                        walk(left);
                        walk(right);
                    }
                    _ => {}
                }
            }
            walk(&mut query.body);
            std::ops::ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Dual);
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
        return Err(DbError::Syntax("expected numeric seconds after WAIT".into()));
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
        } else if ch.is_ascii_alphabetic() || matches!(ch, '_' | '$' | '#') {
            i += 1;
            while i < bytes.len() && is_identifier_continue(bytes[i] as char) {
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
    let mut clauses = Vec::new();
    while cursor < tokens.len() {
        let (rank, clause, end) = parse_sequence_clause(sql, &tokens, cursor)?;
        clauses.push((rank, clause));
        cursor = end;
    }
    clauses.sort_by_key(|(rank, _)| *rank);
    if clauses.is_empty() {
        return None;
    }
    let mut out = sql[..prefix_end].trim_end().to_string();
    for (_, clause) in clauses.into_iter().filter(|(_, clause)| !clause.is_empty()) {
        out.push(' ');
        out.push_str(&clause);
    }
    Some(out)
}

/// Remove and parse an Oracle `PARTITION BY RANGE ... INTERVAL ... RETENTION`
/// suffix. sqlparser does not understand this Oracle DDL form, so the base
/// `CREATE TABLE` is parsed by sqlparser and this small clause is parsed here.
pub fn extract_partition_clause(
    sql: &str,
    dialect: Dialect,
) -> Result<(String, Option<PartitionClause>), DbError> {
    let upper = sql.to_uppercase();
    if !upper.trim_start().starts_with("CREATE") || !upper.contains("TABLE") {
        return Ok((sql.to_string(), None));
    }
    let Some(partition_pos) = find_top_level_partition_by(sql) else {
        return Ok((sql.to_string(), None));
    };
    let base = sql[..partition_pos].trim().to_string();
    let suffix = sql[partition_pos..].trim();
    let clause = parse_partition_suffix(suffix, dialect)?;
    Ok((base, Some(clause)))
}

fn find_top_level_partition_by(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    let mut single = false;
    let mut double = false;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if single {
            if ch == '\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 1;
                } else {
                    single = false;
                }
            }
            i += 1;
            continue;
        }
        if double {
            if ch == '"' {
                double = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' => single = true,
            '"' => double = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            'P' | 'p' if depth == 0 && word_at(sql, i, "PARTITION") => {
                let mut cursor = i + "PARTITION".len();
                cursor = skip_ws(sql, cursor);
                if word_at(sql, cursor, "BY") {
                    cursor += 2;
                    cursor = skip_ws(sql, cursor);
                    if word_at(sql, cursor, "RANGE") {
                        return Some(i);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn word_at(text: &str, pos: usize, word: &str) -> bool {
    let end = pos.saturating_add(word.len());
    if end > text.len() || !text[pos..end].eq_ignore_ascii_case(word) {
        return false;
    }
    let before_ok = pos == 0 || !is_ident_byte(text.as_bytes()[pos - 1]);
    let after_ok = end == text.len() || !is_ident_byte(text.as_bytes()[end]);
    before_ok && after_ok
}

fn skip_ws(text: &str, mut pos: usize) -> usize {
    while pos < text.len() && text.as_bytes()[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'#')
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    QuotedWord(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    Comma,
}

fn lex_clause(text: &str) -> Result<Vec<Token>, DbError> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match byte {
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
            }
            b'\'' => {
                i += 1;
                let mut value = String::new();
                loop {
                    if i >= bytes.len() {
                        return Err(DbError::Syntax(
                            "unterminated string in partition clause".into(),
                        ));
                    }
                    if bytes[i] == b'\'' {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            value.push('\'');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        value.push(bytes[i] as char);
                        i += 1;
                    }
                }
                out.push(Token::Str(value));
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                if i == bytes.len() {
                    return Err(DbError::Syntax("unterminated quoted identifier".into()));
                }
                out.push(Token::QuotedWord(text[start..i].to_string()));
                i += 1;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(Token::Number(text[start..i].to_string()));
            }
            _ if is_ident_byte(byte) => {
                let start = i;
                while i < bytes.len() && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                out.push(Token::Word(text[start..i].to_uppercase()));
            }
            other => {
                return Err(DbError::Syntax(format!(
                    "unexpected character `{}` in partition clause",
                    other as char
                )));
            }
        }
    }
    Ok(out)
}

fn parse_partition_suffix(suffix: &str, dialect: Dialect) -> Result<PartitionClause, DbError> {
    let tokens = lex_clause(suffix)?;
    let mut pos = 0usize;
    expect_word(&tokens, &mut pos, "PARTITION")?;
    expect_word(&tokens, &mut pos, "BY")?;
    expect_word(&tokens, &mut pos, "RANGE")?;
    expect_token(&tokens, &mut pos, &Token::LParen)?;
    let column_token = tokens
        .get(pos)
        .ok_or_else(|| DbError::Syntax("missing partition column in PARTITION BY RANGE".into()))?;
    pos += 1;
    let column = match column_token {
        Token::Word(word) => match dialect {
            Dialect::Oracle => word.to_uppercase(),
            Dialect::MySql => word.to_lowercase(),
        },
        Token::QuotedWord(word) => word.clone(),
        _ => {
            return Err(DbError::Syntax(
                "partition column must be an identifier".into(),
            ));
        }
    };
    expect_token(&tokens, &mut pos, &Token::RParen)?;
    expect_word(&tokens, &mut pos, "INTERVAL")?;
    let (interval_count, interval_unit) = parse_interval_function(&tokens, &mut pos)?;

    // Oracle places the optional explicit range-partition list after the
    // INTERVAL clause. TrixDB's RETENTION extension may appear either before
    // or after that list; accepting both keeps the extension unambiguous
    // because the list always starts with `(` and retention with a word.
    let mut initial_partitions = Vec::new();
    let mut retention = None;
    loop {
        if matches!(tokens.get(pos), Some(Token::LParen)) {
            if !initial_partitions.is_empty() {
                return Err(DbError::Syntax(
                    "duplicate initial partition list in partition clause".into(),
                ));
            }
            initial_partitions = parse_initial_partition_list(&tokens, &mut pos, dialect)?;
            continue;
        }
        if peek_word(&tokens, pos, "RETENTION") {
            if retention.is_some() {
                return Err(DbError::Syntax(
                    "duplicate RETENTION clause in partition clause".into(),
                ));
            }
            expect_word(&tokens, &mut pos, "RETENTION")?;
            retention = Some(parse_interval_function(&tokens, &mut pos)?);
            continue;
        }
        break;
    }
    if pos != tokens.len() {
        return Err(DbError::Syntax(
            "unexpected trailing text in partition clause".into(),
        ));
    }
    // `NUMTO...` parser returns `(count, unit)`.
    Ok(PartitionClause {
        column,
        interval_unit,
        interval_count,
        retention: retention.map(|(count, unit)| (unit, count)),
        initial_partitions,
    })
}

fn partition_identifier(
    token: Option<&Token>,
    dialect: Dialect,
    what: &str,
) -> Result<String, DbError> {
    match token {
        Some(Token::Word(word)) => Ok(match dialect {
            Dialect::Oracle => word.to_uppercase(),
            Dialect::MySql => word.to_lowercase(),
        }),
        Some(Token::QuotedWord(word)) => Ok(word.clone()),
        _ => Err(DbError::Syntax(format!(
            "{what} must be an identifier in partition clause"
        ))),
    }
}

fn parse_temporal_bound(tokens: &[Token], pos: &mut usize) -> Result<i64, DbError> {
    let typed = match tokens.get(*pos) {
        Some(Token::Word(word)) if matches!(word.as_str(), "TIMESTAMP" | "DATE") => {
            *pos += 1;
            true
        }
        _ => false,
    };
    let Some(Token::Str(text)) = tokens.get(*pos) else {
        return Err(DbError::Syntax(
            "partition boundary must be a DATE or TIMESTAMP literal".into(),
        ));
    };
    *pos += 1;
    let _ = typed;
    parse_timestamp(text)
}

fn parse_initial_partition_list(
    tokens: &[Token],
    pos: &mut usize,
    dialect: Dialect,
) -> Result<Vec<InitialPartitionClause>, DbError> {
    expect_token(tokens, pos, &Token::LParen)?;
    let mut out = Vec::new();
    loop {
        expect_word(tokens, pos, "PARTITION")?;
        let name = partition_identifier(tokens.get(*pos), dialect, "partition name")?;
        *pos += 1;
        expect_word(tokens, pos, "VALUES")?;
        expect_word(tokens, pos, "LESS")?;
        expect_word(tokens, pos, "THAN")?;
        expect_token(tokens, pos, &Token::LParen)?;
        let high_bound = parse_temporal_bound(tokens, pos)?;
        expect_token(tokens, pos, &Token::RParen)?;
        out.push(InitialPartitionClause { name, high_bound });
        if matches!(tokens.get(*pos), Some(Token::Comma)) {
            *pos += 1;
            continue;
        }
        expect_token(tokens, pos, &Token::RParen)?;
        break;
    }
    if out.is_empty() {
        return Err(DbError::Syntax(
            "initial partition list cannot be empty".into(),
        ));
    }
    Ok(out)
}

fn parse_interval_function(
    tokens: &[Token],
    pos: &mut usize,
) -> Result<(u32, IntervalUnit), DbError> {
    expect_token(tokens, pos, &Token::LParen)?;
    let function = expect_any_word(tokens, pos)?;
    expect_token(tokens, pos, &Token::LParen)?;
    let count_token = tokens
        .get(*pos)
        .ok_or_else(|| DbError::Syntax("missing interval count".into()))?;
    *pos += 1;
    let Token::Number(number) = count_token else {
        return Err(DbError::Syntax(
            "interval count must be a positive integer".into(),
        ));
    };
    let count = number
        .parse::<u32>()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| DbError::Syntax("interval count must be a positive integer".into()))?;
    expect_token(tokens, pos, &Token::Comma)?;
    let unit_token = tokens
        .get(*pos)
        .ok_or_else(|| DbError::Syntax("missing interval unit".into()))?;
    *pos += 1;
    let Token::Str(unit) = unit_token else {
        return Err(DbError::Syntax("interval unit must be a string".into()));
    };
    let unit_upper = unit.to_uppercase();
    let unit = match (function.as_str(), unit_upper.as_str()) {
        ("NUMTOYMINTERVAL", "YEAR") => IntervalUnit::Year,
        ("NUMTOYMINTERVAL", "MONTH") => IntervalUnit::Month,
        ("NUMTODSINTERVAL", "DAY") => IntervalUnit::Day,
        ("NUMTODSINTERVAL", "HOUR") => IntervalUnit::Hour,
        _ => {
            return Err(DbError::Unsupported(format!(
                "unsupported interval function/unit {function}(_, '{unit_upper}')"
            )));
        }
    };
    expect_token(tokens, pos, &Token::RParen)?;
    expect_token(tokens, pos, &Token::RParen)?;
    Ok((count, unit))
}

fn expect_word(tokens: &[Token], pos: &mut usize, expected: &str) -> Result<(), DbError> {
    if peek_word(tokens, *pos, expected) {
        *pos += 1;
        Ok(())
    } else {
        Err(DbError::Syntax(format!(
            "expected {expected} in partition clause"
        )))
    }
}

fn expect_any_word(tokens: &[Token], pos: &mut usize) -> Result<String, DbError> {
    match tokens.get(*pos) {
        Some(Token::Word(word)) => {
            *pos += 1;
            Ok(word.clone())
        }
        _ => Err(DbError::Syntax(
            "expected identifier in partition clause".into(),
        )),
    }
}

fn peek_word(tokens: &[Token], pos: usize, expected: &str) -> bool {
    matches!(tokens.get(pos), Some(Token::Word(word)) if word == expected)
}

fn expect_token(tokens: &[Token], pos: &mut usize, expected: &Token) -> Result<(), DbError> {
    if tokens.get(*pos) == Some(expected) {
        *pos += 1;
        Ok(())
    } else {
        Err(DbError::Syntax(format!(
            "expected {expected:?} in partition clause"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::Dialect;

    #[test]
    fn splits_semicolons_outside_strings() {
        let parts = split_statements("select ';'; select 2;").unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn splitting_drops_comments_around_statements_only() {
        let script = "-- one; not two\nselect 1 /* kept */ from dual; /* a */ -- b\n\
                      select '-- text' from dual;\n-- the end";
        assert_eq!(
            split_statements(script).unwrap(),
            [
                "select 1 /* kept */ from dual",
                "select '-- text' from dual"
            ]
        );
        assert!(split_statements("-- nothing\n/* here */").unwrap().is_empty());
    }

    #[test]
    fn hidden_rowid_preprocessing_preserves_utf8_exactly() {
        let sql = "select _rowid, 'café 🚀 ' as txt -- comentário 🚀\nfrom t";
        let out = preprocess_hidden_rowid(sql);
        assert!(out.contains("'café 🚀 '"));
        assert!(out.contains("-- comentário 🚀"));
        assert!(out.contains("\"_ROWID\""));
        assert!(!out.contains(" _rowid,"));
    }

    #[test]
    fn parse_statement_preserves_unicode_sql_text() {
        let sql = "select 'café 🚀 ' as txt from dual";
        let parsed = parse_statement(sql, Dialect::Oracle).unwrap();
        assert_eq!(&*parsed.original_sql, sql);
    }

    #[test]
    fn oracle_not_null_enable_parses_as_plain_not_null() {
        let parsed = parse_statement(
            "CREATE TABLE t (id NUMBER NOT NULL ENABLE, name VARCHAR2(30))",
            Dialect::Oracle,
        )
        .unwrap();
        let Statement::CreateTable(create) = &parsed.statement else {
            panic!("expected CREATE TABLE, got {:?}", parsed.statement);
        };
        let id = &create.columns[0];
        assert!(
            id.options
                .iter()
                .any(|o| matches!(o.option, sqlparser::ast::ColumnOption::NotNull))
        );
    }

    #[test]
    fn oracle_enable_validate_suffixes_blank_on_anchored_items() {
        for sql in [
            "CREATE TABLE t (id NUMBER PRIMARY KEY ENABLE)",
            "CREATE TABLE t (id NUMBER, CONSTRAINT pk_t PRIMARY KEY (id) ENABLE VALIDATE)",
            "CREATE TABLE t (id NUMBER UNIQUE ENABLE, c VARCHAR2(5) CHECK (c <> 'x') ENABLE)",
            "CREATE TABLE t (id NUMBER REFERENCES parent (id) ENABLE)",
            "ALTER TABLE t ADD CONSTRAINT ck_u UNIQUE (id) ENABLE",
        ] {
            parse_statement(sql, Dialect::Oracle).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }

    #[test]
    fn oracle_enforcement_changing_states_fail_honestly() {
        for (sql, state) in [
            ("CREATE TABLE t (id NUMBER PRIMARY KEY DISABLE VALIDATE)", "DISABLE"),
            ("CREATE TABLE t (id NUMBER, CONSTRAINT ck CHECK (id > 0) NOVALIDATE)", "NOVALIDATE"),
        ] {
            let err = parse_statement(sql, Dialect::Oracle).unwrap_err();
            let text = err.to_string();
            assert!(
                text.contains(state),
                "{sql}: expected `{state}` in error, got {text}"
            );
        }
    }

    #[test]
    fn unnamed_not_null_disable_parses_as_no_constraint() {
        parse_statement("CREATE TABLE t (id NUMBER NOT NULL DISABLE)", Dialect::Oracle).unwrap();
        // A named one still carries a state this engine cannot store.
        let err = parse_statement(
            "CREATE TABLE t (id NUMBER CONSTRAINT nn NOT NULL DISABLE)",
            Dialect::Oracle,
        )
        .unwrap_err();
        assert!(err.to_string().contains("DISABLE"), "{err}");
    }

    #[test]
    fn constraint_state_words_in_strings_and_quoted_idents_untouched() {
        // ENABLE inside a string literal or quoted identifier is not a state.
        let sql = "CREATE TABLE t (id NUMBER NOT NULL, note VARCHAR2(20) DEFAULT 'ENABLE')";
        parse_statement(sql, Dialect::Oracle).unwrap();
        let sql = "CREATE TABLE t (\"ENABLE\" NUMBER NOT NULL)";
        parse_statement(sql, Dialect::Oracle).unwrap();
    }

    #[test]
    fn non_constraint_enable_still_fails_as_before() {
        // No constraint anchor in the item: no blanking, original parse error.
        let err = parse_statement("CREATE TABLE t (id NUMBER ENABLE)", Dialect::Oracle).unwrap_err();
        assert!(matches!(err, DbError::Syntax(_)), "got {err}");
    }

    #[test]
    fn parses_oracle_explain_plan_for_as_explain() {
        let parsed =
            parse_statement("EXPLAIN PLAN FOR SELECT * FROM dual", Dialect::Oracle).unwrap();
        assert!(matches!(parsed.statement, Statement::Explain { .. }));
    }

    #[test]
    fn parses_oracle_manual_partition_ddl_as_ast() {
        let parsed = parse_statement(
            "ALTER TABLE events DROP PARTITION P_2020_01",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::AlterTable(_)));

        let parsed = parse_statement(
            "ALTER TABLE events TRUNCATE PARTITION P_2020_01 DROP STORAGE",
            Dialect::Oracle,
        )
        .unwrap();
        assert!(matches!(parsed.statement, Statement::Truncate(_)));
    }

    #[test]
    fn extracts_oracle_partition_clause_with_initial_partition() {
        let sql = "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2020-02-01 00:00:00'))              RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))";
        let (_, clause) = extract_partition_clause(sql, Dialect::Oracle).unwrap();
        let clause = clause.unwrap();
        assert_eq!(clause.initial_partitions.len(), 1);
        assert_eq!(clause.initial_partitions[0].name, "P0");
        assert_eq!(clause.retention, Some((IntervalUnit::Month, 6)));
    }

    #[test]
    fn extracts_oracle_partition_clause() {
        let sql = "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))";
        let (base, clause) = extract_partition_clause(sql, Dialect::Oracle).unwrap();
        assert!(!base.contains("PARTITION"));
        let clause = clause.unwrap();
        assert_eq!(clause.column, "TS");
        assert_eq!(clause.interval_unit, IntervalUnit::Month);
        assert_eq!(clause.retention, Some((IntervalUnit::Month, 6)));
    }
}

#[cfg(test)]
mod heading_scan_tests {
    use super::select_item_sources;

    #[test]
    fn splits_items() {
        assert_eq!(
            select_item_sources("SELECT q'[O'Reilly]' FROM DUAL"),
            Some(vec!["q'[O'Reilly]'".to_string()])
        );
        assert_eq!(
            select_item_sources("SELECT 1 /* it's */, f(a, b) x FROM DUAL"),
            Some(vec!["1 /* it's */".to_string(), "f(a, b) x".to_string()])
        );
    }
}
