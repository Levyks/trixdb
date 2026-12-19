//! Replacing the literals of a simple query by binds, so that texts which differ
//! only in them share one statement.

use trixdb_core::Value;

/// Conservatively parameterizes literal-only single `SELECT ... WHERE` equality/range
/// predicates into positional binds (`:1` / `?`) so varying literal predicates
/// share one parsed statement, column-usage analysis, `DirectPlan`, and
/// `QueryProgram`. Returns `None` for any construct whose semantics could
/// depend on literal form (e.g. `ORDER BY 1`, arithmetic, typed literals, subqueries).
pub(crate) fn literals(
    sql: &str,
    dialect: trixdb_core::Dialect,
    modes: trixdb_core::SqlModes,
    empty_string_as_null: bool,
) -> Option<(String, Vec<Value>)> {
    if sql.len() > 8192 {
        return None;
    }
    // A comment or `q'...'` literal shapes the column heading, which the
    // normalized text would lose.
    if sql.contains("/*") || sql.contains("--") || sql.to_ascii_lowercase().contains("q'") {
        return None;
    }
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if n - i < 7
        || !bytes[i..i + 6].eq_ignore_ascii_case(b"SELECT")
        || !bytes[i + 6].is_ascii_whitespace()
    {
        return None;
    }

    let mut out = String::with_capacity(sql.len() + 8);
    let mut binds: Vec<Value> = Vec::new();
    let mut select_count: u8 = 0;
    let mut in_where = false;
    let mut expect_rhs_literal = false;
    out.push_str(&sql[..i]);

    let is_word_cont = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#');
    let next_is_conj_or_end = |pos: usize| -> bool {
        let mut p = pos;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p == n || bytes[p] == b')' {
            return true;
        }
        if !bytes[p].is_ascii_alphabetic() {
            return false;
        }
        let start = p;
        while p < n && is_word_cont(bytes[p]) {
            p += 1;
        }
        let word = &bytes[start..p];
        word.eq_ignore_ascii_case(b"AND") || word.eq_ignore_ascii_case(b"OR")
    };

    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b >= 0x80 || matches!(b, b';' | b':' | b'?' | b'$') {
            return None;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return None;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            return None;
        }
        if b == b'\'' {
            let start = i;
            i += 1;
            let mut has_backslash = false;
            let mut has_escaped_quote = false;
            while i < n {
                if bytes[i] == b'\\' {
                    has_backslash = true;
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        has_escaped_quote = true;
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            if i >= n {
                return None;
            }
            let content_end = i;
            i += 1; // consume closing '\''
            if expect_rhs_literal
                && in_where
                && !(crate::dialect::semantics_for(dialect).backslash_escapes
                    && !modes.has(trixdb_core::SqlModes::NO_BACKSLASH_ESCAPES)
                    && has_backslash)
                && next_is_conj_or_end(i)
            {
                let raw = &sql[start + 1..content_end];
                let unescaped = if has_escaped_quote {
                    raw.replace("''", "'")
                } else {
                    raw.to_string()
                };
                let val = if empty_string_as_null && unescaped.is_empty() {
                    Value::Null
                } else {
                    Value::Varchar(unescaped)
                };
                binds.push(val);
                if binds.len() > 32 {
                    return None;
                }
                if crate::dialect::semantics_for(dialect).numbered_binds {
                    use std::fmt::Write;
                    let _ = write!(&mut out, ":{}", binds.len());
                } else {
                    out.push('?');
                }
            } else {
                out.push_str(&sql[start..i]);
            }
            expect_rhs_literal = false;
            continue;
        }
        if b == b'"' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < n && bytes[i] != quote {
                i += 1;
            }
            if i >= n {
                return None;
            }
            i += 1;
            out.push_str(&sql[start..i]);
            expect_rhs_literal = false;
            continue;
        }
        if matches!(b, b'=' | b'<' | b'>') || (b == b'!' && bytes.get(i + 1) == Some(&b'=')) {
            if b == b'=' && bytes.get(i + 1) == Some(&b'>') {
                return None;
            }
            let start = i;
            i += 1;
            if i < n && matches!(bytes[i], b'=' | b'>') && !(b == b'=' && bytes[i] == b'=') {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            expect_rhs_literal = in_where;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < n && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let integer_only =
                i == n || (!matches!(bytes[i], b'.' | b'e' | b'E') && !is_word_cont(bytes[i]));
            if expect_rhs_literal
                && in_where
                && integer_only
                && next_is_conj_or_end(i)
                && let Ok(num) = sql[start..i].parse::<i64>()
            {
                binds.push(Value::Int64(num));
                if binds.len() > 32 {
                    return None;
                }
                if crate::dialect::semantics_for(dialect).numbered_binds {
                    use std::fmt::Write;
                    let _ = write!(&mut out, ":{}", binds.len());
                } else {
                    out.push('?');
                }
            } else {
                out.push_str(&sql[start..i]);
            }
            expect_rhs_literal = false;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && is_word_cont(bytes[i]) {
                i += 1;
            }
            let word = &sql[start..i];
            // Keywords are short ASCII words: uppercase into a stack buffer.
            // A longer word is no keyword and matches nothing below.
            let mut buffer = [0u8; 24];
            let upper = match buffer.get_mut(..word.len()) {
                Some(slot) => {
                    slot.copy_from_slice(word.as_bytes());
                    slot.make_ascii_uppercase();
                    std::str::from_utf8(slot).unwrap_or("")
                }
                None => "",
            };
            match upper {
                "SELECT" => {
                    select_count += 1;
                    if select_count > 1 {
                        return None;
                    }
                }
                "WHERE" => in_where = true,
                "ORDER" | "GROUP" | "LIMIT" | "OFFSET" | "FETCH" | "HAVING" | "WITH" | "UNION"
                | "INTERSECT" | "EXCEPT" | "MINUS" | "CONNECT" | "START" | "PIVOT" | "UNPIVOT"
                | "FOR" | "INTO" | "CASE" | "CAST" | "INTERVAL" | "DATE" | "TIMESTAMP" | "TIME"
                | "ROWNUM" | "ROWID" | "LEVEL" | "NEXTVAL" | "CURRVAL" | "SYSDATE"
                | "SYSTIMESTAMP" | "NOW" | "CURRENT_TIMESTAMP" | "LOCALTIMESTAMP" | "OVER"
                | "LIKE" | "ILIKE" | "ESCAPE" | "IN" | "BETWEEN" | "NOT" | "EXISTS" => return None,
                _ => {}
            }
            out.push_str(word);
            expect_rhs_literal = false;
            continue;
        }
        out.push(b as char);
        i += 1;
        expect_rhs_literal = false;
    }
    if binds.is_empty() {
        return None;
    }
    Some((out, binds))
}
