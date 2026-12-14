//! Minimal procedural execution for Oracle anonymous PL/SQL blocks (P7a).
//!
//! This is a real procedural subsystem in formation, not string matching:
//! a lexical analyzer, a recursive parser for the block grammar and a
//! sequential executor with variable scope. The implemented subset is the
//! general driver/IDE idiom:
//!
//! ```text
//! DECLARE
//!   in_owner varchar2(256) := null;
//!   xyzzy SYS_REFCURSOR;
//! BEGIN
//!   in_owner := :1;
//!   open xyzzy for SELECT ... ;
//!   :4 := xyzzy;
//! END;
//! ```
//!
//! Variable references inside the SELECT of an `OPEN ... FOR` resolve to
//! in-scope PL/SQL variables (host-variable semantics) by AST substitution
//! before ordinary binding. Documented inversion of Oracle precedence: a
//! variable wins over a same-named column — Oracle resolves the column
//! first. Driver-style distinct variable names are unaffected; the inversion
//! is recorded in review/oracle/COMPATIBILITY.md and lifted when the binder
//! gains a variable scope layer.
//!
//! Everything outside the subset — control flow, exceptions, stored program
//! units, DML statements in blocks — fails with honest unsupported errors.

use trixdb_core::{DbError, Value};

/// One lexical token of a PL/SQL block.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    /// `:1` / `:name` host bind reference (the digits/name after the colon).
    Bind(String),
    /// string literal content (quotes stripped, '' unescaped)
    Str(String),
    Number(String),
    Assign,   // :=
    Semicolon,
    LParen,
    RParen,
    Comma,
    Other(char),
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte == b'#'
}

/// Lex the block, skipping whitespace and `--` / `/* */` comments. Strings
/// are never tokenized as words. Byte-oriented ASCII scanning; UTF-8
/// continuation bytes only occur inside strings/identifiers and are copied
/// with their token.
fn lex(sql: &str) -> Result<Vec<Tok>, DbError> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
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
            b'\'' => {
                i += 1;
                let mut text = String::new();
                loop {
                    if i >= bytes.len() {
                        return Err(DbError::Syntax("unterminated string in PL/SQL block".into()));
                    }
                    if bytes[i] == b'\'' {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            text.push('\'');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        // Char boundary safety: multi-byte UTF-8 is copied
                        // wholesale because continuation bytes never equal '\''.
                        let ch_len = utf8_len(bytes[i]);
                        text.push_str(&sql[i..(i + ch_len).min(sql.len())]);
                        i += ch_len;
                    }
                }
                out.push(Tok::Str(text));
            }
            b':' if i + 1 < bytes.len() && bytes[i + 1] != b'=' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_word_byte(bytes[end]) {
                    end += 1;
                }
                if end == start {
                    return Err(DbError::Syntax("lone `:` in PL/SQL block".into()));
                }
                out.push(Tok::Bind(sql[start..end].to_string()));
                i = end;
            }
            b':' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                out.push(Tok::Assign);
                i += 2;
            }
            b';' => {
                out.push(Tok::Semicolon);
                i += 1;
            }
            b'(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            b',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            _ if is_word_byte(byte) => {
                let start = i;
                while i < bytes.len() && is_word_byte(bytes[i]) {
                    i += 1;
                }
                let text = &sql[start..i];
                if text.chars().next().is_some_and(|c| c.is_ascii_digit()) && !text.contains('_') {
                    out.push(Tok::Number(text.to_string()));
                } else {
                    out.push(Tok::Word(text.to_uppercase()));
                }
            }
            other => {
                out.push(Tok::Other(other as char));
                i += 1;
            }
        }
    }
    Ok(out)
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else if first >= 0xC0 {
        2
    } else {
        1
    }
}

/// Is this statement text an anonymous PL/SQL block? Oracle dialect only;
/// the leading significant word decides.
pub fn is_plsql_block(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    // skip whitespace and comments
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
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
            _ => break,
        }
    }
    let rest = sql.get(i..).unwrap_or("");
    let upper = rest.to_uppercase();
    for keyword in ["DECLARE", "BEGIN"] {
        if let Some(after) = upper.strip_prefix(keyword) {
            // The keyword must end at a word boundary; DECLAREX is not a block.
            return match after.chars().next() {
                None => true,
                Some(c) => !is_word_byte(c as u8) || !c.is_ascii(),
            };
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct Declaration {
    pub name: String,
    /// Declared type text, uppercased (`VARCHAR2(256)`, `SYS_REFCURSOR`, ...).
    /// Values are dynamically typed; the declaration text is retained for
    /// cursor-ness detection and future enforcement.
    pub type_text: String,
    pub is_refcursor: bool,
    pub default: Option<PlsqlSource>,
}

#[derive(Debug, Clone)]
pub enum PlsqlSource {
    Var(String),
    Bind(String),
    StringLit(String),
    NumberLit(String),
    Null,
}

#[derive(Debug, Clone)]
pub enum PlsqlTarget {
    Var(String),
    Bind(String),
}

#[derive(Debug, Clone)]
pub enum PlsqlStatement {
    Assign { target: PlsqlTarget, source: PlsqlSource },
    OpenFor { var: String, select_sql: String },
    /// `name(args...);` — a procedure invocation. Arguments are consumed
    /// with balanced-paren validation but not interpreted: the only honest
    /// executions today are whitelisted no-ops whose arguments cannot
    /// change engine state either way.
    ProcedureCall { name: String },
    Null,
}

#[derive(Debug, Clone)]
pub struct PlsqlBlock {
    pub declarations: Vec<Declaration>,
    pub statements: Vec<PlsqlStatement>,
}

fn parse_source(tokens: &[Tok], pos: &mut usize) -> Result<PlsqlSource, DbError> {
    let tok = tokens.get(*pos).ok_or_else(|| {
        DbError::Syntax("unexpected end of PL/SQL block in assignment".into())
    })?;
    *pos += 1;
    Ok(match tok {
        Tok::Word(w) if w == "NULL" => PlsqlSource::Null,
        Tok::Word(w) => PlsqlSource::Var(w.clone()),
        Tok::Bind(b) => PlsqlSource::Bind(b.clone()),
        Tok::Str(s) => PlsqlSource::StringLit(s.clone()),
        Tok::Number(n) => PlsqlSource::NumberLit(n.clone()),
        other => {
            return Err(DbError::Unsupported(format!(
                "PL/SQL expression forms beyond plain variable/bind/literal sources are not implemented (found {other:?})"
            )));
        }
    })
}

/// Parse an anonymous block into the procedural AST. The SELECT text of an
/// `OPEN ... FOR` is preserved verbatim — it re-parses through the ordinary
/// SQL parser at execution time, so the full query grammar applies inside.
pub fn parse_block(sql: &str) -> Result<PlsqlBlock, DbError> {
    let tokens = lex(sql)?;
    let mut pos = 0usize;
    let mut declarations = Vec::new();
    let mut statements = Vec::new();

    let peek_word = |pos: usize| -> Option<&str> {
        match tokens.get(pos) {
            Some(Tok::Word(w)) => Some(w.as_str()),
            _ => None,
        }
    };

    if peek_word(pos) == Some("DECLARE") {
        pos += 1;
        loop {
            let name = match tokens.get(pos) {
                Some(Tok::Word(w)) => w.clone(),
                other => {
                    return Err(DbError::Syntax(format!(
                        "expected variable name in DECLARE, found {other:?}"
                    )));
                }
            };
            pos += 1;
            // type text: words/parens/numbers/commas up to `:=` or `;`
            let mut type_parts = Vec::new();
            let mut is_refcursor = false;
            loop {
                match tokens.get(pos) {
                    Some(Tok::Assign) | Some(Tok::Semicolon) | None => break,
                    Some(Tok::Word(w)) => {
                        if w == "SYS_REFCURSOR" || w == "REF CURSOR" {
                            is_refcursor = true;
                        }
                        type_parts.push(w.clone());
                        pos += 1;
                    }
                    Some(Tok::LParen) => {
                        type_parts.push("(".into());
                        pos += 1;
                    }
                    Some(Tok::RParen) => {
                        type_parts.push(")".into());
                        pos += 1;
                    }
                    Some(Tok::Comma) => {
                        type_parts.push(",".into());
                        pos += 1;
                    }
                    Some(Tok::Number(n)) => {
                        type_parts.push(n.clone());
                        pos += 1;
                    }
                    Some(other) => {
                        return Err(DbError::Unsupported(format!(
                            "unsupported token in PL/SQL type declaration: {other:?}"
                        )));
                    }
                }
            }
            if type_parts.iter().any(|p| p == "REFCURSOR" || p == "SYS_REFCURSOR")
                || (type_parts.iter().any(|p| p == "REF") && type_parts.iter().any(|p| p == "CURSOR"))
            {
                is_refcursor = true;
            }
            let default = if matches!(tokens.get(pos), Some(Tok::Assign)) {
                pos += 1;
                Some(parse_source(&tokens, &mut pos)?)
            } else {
                None
            };
            if !matches!(tokens.get(pos), Some(Tok::Semicolon)) {
                return Err(DbError::Syntax(
                    "expected `;` after PL/SQL declaration".into(),
                ));
            }
            pos += 1;
            declarations.push(Declaration {
                name,
                type_text: type_parts.join(""),
                is_refcursor,
                default,
            });
            if peek_word(pos) == Some("BEGIN") {
                break;
            }
        }
    }

    if peek_word(pos) != Some("BEGIN") {
        return Err(DbError::Syntax(
            "anonymous PL/SQL block requires BEGIN".into(),
        ));
    }
    pos += 1;

    loop {
        let word = peek_word(pos).map(str::to_string);
        match tokens.get(pos) {
            Some(Tok::Word(w)) if w == "END" => {
                pos += 1;
                break;
            }
            Some(Tok::Word(w)) if w == "NULL" => {
                pos += 1;
                if !matches!(tokens.get(pos), Some(Tok::Semicolon)) {
                    return Err(DbError::Syntax("expected `;` after NULL statement".into()));
                }
                pos += 1;
                statements.push(PlsqlStatement::Null);
            }
            Some(Tok::Word(w)) if w == "OPEN" => {
                pos += 1;
                let var = match tokens.get(pos) {
                    Some(Tok::Word(v)) => v.clone(),
                    other => {
                        return Err(DbError::Syntax(format!(
                            "expected cursor variable after OPEN, found {other:?}"
                        )));
                    }
                };
                pos += 1;
                if peek_word(pos) != Some("FOR") {
                    return Err(DbError::Unsupported(
                        "only OPEN <cursor> FOR <query> is implemented".into(),
                    ));
                }
                pos += 1;
                // The SELECT runs to the next `;` at top level. Tokens after
                // FOR are re-rendered: preserve original keywords/punctuation
                // spacing-insensitively — re-parsing normalizes anyway.
                let mut sql_text = String::new();
                let mut depth = 0i32;
                loop {
                    match tokens.get(pos) {
                        Some(Tok::Semicolon) if depth == 0 => {
                            pos += 1;
                            break;
                        }
                        Some(Tok::Semicolon) => {
                            return Err(DbError::Syntax(
                                "unexpected `;` inside OPEN FOR query".into(),
                            ));
                        }
                        Some(Tok::LParen) => {
                            depth += 1;
                            sql_text.push('(');
                            pos += 1;
                        }
                        Some(Tok::RParen) => {
                            depth -= 1;
                            sql_text.push(')');
                            pos += 1;
                        }
                        Some(Tok::Comma) => {
                            sql_text.push(',');
                            pos += 1;
                        }
                        Some(Tok::Word(w)) => {
                            sql_text.push(' ');
                            sql_text.push_str(w);
                            pos += 1;
                        }
                        Some(Tok::Str(s)) => {
                            sql_text.push(' ');
                            sql_text.push('\'');
                            sql_text.push_str(&s.replace('\'', "''"));
                            sql_text.push('\'');
                            pos += 1;
                        }
                        Some(Tok::Number(n)) => {
                            sql_text.push(' ');
                            sql_text.push_str(n);
                            pos += 1;
                        }
                        Some(Tok::Other(c)) => {
                            sql_text.push(*c);
                            pos += 1;
                        }
                        Some(Tok::Bind(b)) => {
                            // Host binds inside the OPEN query pass through as
                            // ordinary engine binds.
                            sql_text.push_str(" :");
                            sql_text.push_str(b);
                            pos += 1;
                        }
                        Some(Tok::Assign) => {
                            return Err(DbError::Syntax(
                                "unexpected := inside OPEN FOR query".into(),
                            ));
                        }
                        None => {
                            return Err(DbError::Syntax(
                                "unterminated OPEN FOR query in PL/SQL block".into(),
                            ));
                        }
                    }
                }
                statements.push(PlsqlStatement::OpenFor {
                    var,
                    select_sql: sql_text.trim().to_string(),
                });
            }
            Some(Tok::Word(w)) if word.is_some() => {
                // Distinguish `var := source ;` assignments from procedure
                // invocations `name(...)` / `pkg.name(...)` by the token
                // following the (possibly dotted) leading word.
                let is_procedure = matches!(tokens.get(pos + 1), Some(Tok::LParen))
                    || (matches!(tokens.get(pos + 1), Some(Tok::Other('.')))
                        && matches!(tokens.get(pos + 2), Some(Tok::Word(_))));
                if is_procedure {
                    let mut name = w.clone();
                    pos += 1;
                    while matches!(tokens.get(pos), Some(Tok::Other('.'))) {
                        pos += 1;
                        match tokens.get(pos) {
                            Some(Tok::Word(part)) => {
                                name.push('.');
                                name.push_str(part);
                                pos += 1;
                            }
                            other => {
                                return Err(DbError::Syntax(format!(
                                    "expected identifier after `.` in procedure name, found {other:?}"
                                )));
                            }
                        }
                    }
                    if !matches!(tokens.get(pos), Some(Tok::LParen)) {
                        return Err(DbError::Syntax(format!(
                            "expected `(` after procedure name `{name}`"
                        )));
                    }
                    // Consume the argument list with balanced-paren
                    // validation. String literals are lexed atoms, so parens
                    // inside strings never affect the depth.
                    let mut depth = 0i32;
                    loop {
                        match tokens.get(pos) {
                            Some(Tok::LParen) => {
                                depth += 1;
                                pos += 1;
                            }
                            Some(Tok::RParen) => {
                                depth -= 1;
                                pos += 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            Some(_) => pos += 1,
                            None => {
                                return Err(DbError::Syntax(
                                    "unterminated procedure call argument list".into(),
                                ));
                            }
                        }
                    }
                    if !matches!(tokens.get(pos), Some(Tok::Semicolon)) {
                        return Err(DbError::Syntax(format!(
                            "expected `;` after procedure call `{name}`"
                        )));
                    }
                    pos += 1;
                    statements.push(PlsqlStatement::ProcedureCall { name });
                    continue;
                }
                // var := source ;
                let target = PlsqlTarget::Var(w.clone());
                pos += 1;
                if !matches!(tokens.get(pos), Some(Tok::Assign)) {
                    return Err(DbError::Unsupported(format!(
                        "PL/SQL statement forms beyond assignments, procedure calls and OPEN FOR are not implemented (near `{w}`)"
                    )));
                }
                pos += 1;
                let source = parse_source(&tokens, &mut pos)?;
                if !matches!(tokens.get(pos), Some(Tok::Semicolon)) {
                    return Err(DbError::Unsupported(
                        "PL/SQL expressions beyond plain variable/bind/literal sources are not implemented".into(),
                    ));
                }
                pos += 1;
                statements.push(PlsqlStatement::Assign { target, source });
            }
            Some(Tok::Bind(b)) => {
                let target = PlsqlTarget::Bind(b.clone());
                pos += 1;
                if !matches!(tokens.get(pos), Some(Tok::Assign)) {
                    return Err(DbError::Syntax(
                        "expected := after PL/SQL out bind target".into(),
                    ));
                }
                pos += 1;
                let source = parse_source(&tokens, &mut pos)?;
                if !matches!(tokens.get(pos), Some(Tok::Semicolon)) {
                    return Err(DbError::Syntax(
                        "expected `;` after PL/SQL assignment".into(),
                    ));
                }
                pos += 1;
                statements.push(PlsqlStatement::Assign { target, source });
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported PL/SQL statement token {other:?}"
                )));
            }
        }
    }
    // optional trailing semicolon after END
    if matches!(tokens.get(pos), Some(Tok::Semicolon)) {
        pos += 1;
    }
    if tokens.get(pos).is_some() {
        return Err(DbError::Syntax(
            "unexpected tokens after END of PL/SQL block".into(),
        ));
    }
    Ok(PlsqlBlock {
        declarations,
        statements,
    })
}

/// A variable value during block execution. Cursor values hold the streaming
/// query cursor produced by OPEN FOR.
pub enum VarValue {
    Null,
    Scalar(Value),
    Cursor(crate::prepared::QueryCursor),
}

impl std::fmt::Debug for VarValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VarValue::Null => write!(f, "Null"),
            VarValue::Scalar(v) => write!(f, "Scalar({v:?})"),
            VarValue::Cursor(_) => write!(f, "Cursor(..)"),
        }
    }
}

/// One out-bind produced by the block, keyed by its 1-based positional or
/// named bind label exactly as the client sent it.
#[derive(Debug)]
pub struct PlsqlOutBind {
    pub label: String,
    pub value: VarValue,
}

/// Convenience wrapper: substitute scalar variables with no client binds.
/// See [`substitute_host_references`].
pub fn substitute_variables(
    statement: &mut sqlparser::ast::Statement,
    scalars: &std::collections::HashMap<String, Value>,
) {
    substitute_host_references(statement, scalars, &[]).expect("no binds, no placeholder errors");
}

/// Parse the SELECT of an `OPEN ... FOR` with sqlparser directly. The engine's
/// own `parse_statement` rewrites placeholders into internal occurrence tokens
/// that cannot survive re-rendering, so the block executor parses here,
/// substitutes host references in the AST and renders canonical SQL back out
/// for the ordinary execution path.
pub fn parse_open_query(sql: &str) -> Result<sqlparser::ast::Statement, DbError> {
    let dialect = sqlparser::dialect::OracleDialect {};
    let mut statements = sqlparser::parser::Parser::new(&dialect)
        .try_with_sql(sql)
        .map_err(|e| DbError::Syntax(format!("OPEN FOR query: {e}")))?
        .parse_statements()
        .map_err(|e| DbError::Syntax(format!("OPEN FOR query: {e}")))?;
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "OPEN FOR query must be one statement, parsed {}",
            statements.len()
        )));
    }
    Ok(statements.remove(0))
}

/// Substitute in-scope scalar variables AND numeric host placeholders (`:N`,
/// resolved against the client bind values of the block) into the query AST.
/// After substitution no placeholder may remain — the rendered query executes
/// with zero binds, so an unresolvable reference is a hard error here rather
/// than a misaligned bind downstream.
pub fn substitute_host_references(
    statement: &mut sqlparser::ast::Statement,
    scalars: &std::collections::HashMap<String, Value>,
    binds: &[Value],
) -> Result<(), DbError> {
    use sqlparser::ast::{Expr, Value as AstValue, ValueWithSpan, visit_expressions_mut};
    use sqlparser::tokenizer::Span;
    use std::ops::ControlFlow;
    fn lit(value: AstValue) -> Expr {
        Expr::Value(ValueWithSpan {
            value,
            span: Span::empty(),
        })
    }
    fn literal_of(value: &Value, lit: &dyn Fn(AstValue) -> Expr) -> Option<Expr> {
        Some(match value {
            Value::Null => lit(AstValue::Null),
            Value::Int64(n) => lit(AstValue::Number(n.to_string(), false)),
            Value::Decimal(d) => lit(AstValue::Number(d.to_string(), false)),
            Value::Varchar(s) => lit(AstValue::SingleQuotedString(s.replace('\'', "''"))),
            Value::Bool(b) => lit(AstValue::Boolean(*b)),
            // Temporal/binary/float values have no literal form in the
            // subset; leaving the reference in place would misalign binds,
            // so they are unsupported rather than coerced.
            _ => return None,
        })
    }
    let mut failure: Option<DbError> = None;
    let _ = visit_expressions_mut(statement, |expr| {
        if failure.is_some() {
            return ControlFlow::<()>::Continue(());
        }
        match expr {
            Expr::Identifier(ident) => {
                // Quoted identifiers are case-sensitive column references,
                // never variables. Unquoted single-part identifiers may be
                // host vars.
                if ident.quote_style.is_none() {
                    let key = ident.value.to_uppercase();
                    if let Some(value) = scalars.get(&key) {
                        match literal_of(value, &lit) {
                            Some(replacement) => *expr = replacement,
                            None => {
                                failure = Some(DbError::Unsupported(format!(
                                    "PL/SQL variable `{key}` of this type cannot be substituted into an OPEN FOR query yet"
                                )));
                            }
                        }
                    }
                }
            }
            Expr::Value(v) => {
                if let AstValue::Placeholder(text) = &v.value {
                    let digits = text.strip_prefix(':').unwrap_or(text.as_str());
                    match digits.parse::<usize>() {
                        Ok(n) if n >= 1 && n <= binds.len() => {
                            match literal_of(&binds[n - 1], &lit) {
                                Some(replacement) => *expr = replacement,
                                None => {
                                    failure = Some(DbError::Unsupported(format!(
                                        "bind :{n} of this type cannot be substituted into an OPEN FOR query yet"
                                    )));
                                }
                            }
                        }
                        _ => {
                            failure = Some(DbError::Unsupported(format!(
                                "host reference `{text}` in OPEN FOR query has no supplied block bind value"
                            )));
                        }
                    }
                }
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Evaluate an assignment source against the client binds and the variable
/// scope. Cursor sources may only feed out-bind targets (`allow_cursor_move`)
/// and MOVE out of the scope — Oracle's out-bind capture semantics; a cursor
/// variable is no longer open inside its block once captured.
pub fn eval_block_source(
    source: &PlsqlSource,
    binds: &[Value],
    vars: &mut std::collections::HashMap<String, VarValue>,
    allow_cursor_move: bool,
) -> Result<VarValue, DbError> {
    match source {
        PlsqlSource::Null => Ok(VarValue::Null),
        PlsqlSource::StringLit(s) => Ok(VarValue::Scalar(Value::Varchar(s.clone()))),
        PlsqlSource::NumberLit(n) => {
            if let Ok(int) = n.parse::<i64>() {
                Ok(VarValue::Scalar(Value::Int64(int)))
            } else {
                n.parse::<rust_decimal::Decimal>()
                    .map(Value::Decimal)
                    .map(VarValue::Scalar)
                    .map_err(|_| DbError::Syntax(format!("invalid numeric literal `{n}` in PL/SQL block")))
            }
        }
        PlsqlSource::Bind(label) => {
            let digits = label.strip_prefix(':').unwrap_or(label.as_str());
            match digits.parse::<usize>() {
                Ok(n) if n >= 1 && n <= binds.len() => {
                    Ok(VarValue::Scalar(binds[n - 1].clone()))
                }
                Ok(n) => Err(DbError::TypeMismatch(format!(
                    "PL/SQL block references bind :{n} but only {} values were supplied",
                    binds.len()
                ))),
                Err(_) => Err(DbError::Unsupported(format!(
                    "named PL/SQL bind `{label}` is not implemented; drivers use positional binds"
                ))),
            }
        }
        PlsqlSource::Var(name) => {
            let key = name.to_uppercase();
            match vars.get(&key) {
                Some(VarValue::Null) => Ok(VarValue::Null),
                Some(VarValue::Scalar(v)) => Ok(VarValue::Scalar(v.clone())),
                Some(VarValue::Cursor(_)) => {
                    if allow_cursor_move {
                        Ok(vars.remove(&key).expect("cursor present"))
                    } else {
                        Err(DbError::Unsupported(format!(
                            "cursor variable `{key}` cannot be read as a scalar value"
                        )))
                    }
                }
                None => Err(DbError::Syntax(format!(
                    "PL/SQL variable `{key}` is not declared"
                ))),
            }
        }
    }
}
