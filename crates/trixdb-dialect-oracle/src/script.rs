//! Oracle script splitting and the lexical entry into PL/SQL.

use std::borrow::Cow;

use trixdb_core::DbError;
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_frontend_support::script::{ProceduralEntry, ScriptLexis, split};

const LEXIS: ScriptLexis = ScriptLexis {
    q_quotes: true,
    backticks: false,
    backslash_escapes: false,
    hash_comments: false,
};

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
        Some("PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER" | "TYPE")
    )
}

pub fn split_statements(sql: &str) -> Result<Vec<String>, DbError> {
    if is_program_unit_ddl(sql) {
        let body = sql.trim().trim_end_matches('/').trim();
        return Ok(vec![body.to_string()]);
    }
    split(sql, LEXIS)
}

/// Is this statement text an anonymous PL/SQL block? The leading significant
/// word decides.
pub fn is_plsql_block(sql: &str) -> bool {
    let rest = skip_leading_comments(sql);
    ["DECLARE", "BEGIN"].iter().any(|keyword| {
        rest.get(..keyword.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(keyword))
            && !rest[keyword.len()..]
                // The keyword must end at a word boundary; DECLAREX is not a block.
                .starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'))
    })
}

/// Anonymous blocks, and `CALL name(args)` and `EXEC[UTE] name(args)` as the
/// block that runs the same call.
pub fn procedural_entry(sql: &str) -> Option<ProceduralEntry<'_>> {
    if is_plsql_block(sql) {
        return Some(ProceduralEntry {
            block: Cow::Borrowed(sql),
            callee: None,
        });
    }
    let rest = skip_leading_comments(sql).trim_end();
    let rest = rest.trim_end_matches(';').trim_end();
    let word_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if !["CALL", "EXEC", "EXECUTE"]
        .iter()
        .any(|word| rest[..word_end].eq_ignore_ascii_case(word))
    {
        return None;
    }
    let call = rest[word_end..].trim();
    (!call.is_empty()).then(|| ProceduralEntry {
        block: Cow::Owned(format!("BEGIN {call}; END;")),
        callee: call_target(call),
    })
}

/// The name a call text calls, as the catalog keys it (unquoted parts
/// upper-cased, quoted parts as written).
fn call_target(call: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    for c in call.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut part)),
            c if quoted => part.push(c),
            c if c.is_alphanumeric() || matches!(c, '_' | '$' | '#') => {
                part.extend(c.to_uppercase());
            }
            _ => break,
        }
    }
    parts.push(part);
    parts.retain(|part| !part.is_empty());
    (!parts.is_empty()).then(|| parts.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(
            split_statements("-- nothing\n/* here */")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn blocks_and_calls_enter_the_procedural_language() {
        assert!(is_plsql_block("-- x\n begin null; end;"));
        assert!(!is_plsql_block("BEGINX"));
        assert_eq!(
            procedural_entry("exec hr.\"p\"(1);"),
            Some(ProceduralEntry {
                block: Cow::Borrowed("BEGIN hr.\"p\"(1); END;"),
                callee: Some("HR.p".into()),
            })
        );
        assert_eq!(procedural_entry("SELECT 1 FROM dual"), None);
    }
}
