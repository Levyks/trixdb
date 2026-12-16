//! MySQL script splitting and the lexical entry into stored code.

use trixdb_core::DbError;
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_frontend_support::script::{ProceduralEntry, ScriptLexis, split};

const LEXIS: ScriptLexis = ScriptLexis {
    q_quotes: false,
    backticks: true,
    backslash_escapes: true,
    hash_comments: true,
};

/// Whether this creates a stored routine or trigger, whose body's semicolons
/// do not end the statement.
pub fn is_program_unit_ddl(sql: &str) -> bool {
    let mut words = skip_leading_comments(sql)
        .split_whitespace()
        .map(str::to_ascii_uppercase);
    if words.next().as_deref() != Some("CREATE") {
        return false;
    }
    let mut next = words.next();
    if next.as_deref() == Some("OR") {
        words.next();
        next = words.next();
    }
    matches!(next.as_deref(), Some("PROCEDURE" | "FUNCTION" | "TRIGGER"))
}

pub fn split_statements(sql: &str) -> Result<Vec<String>, DbError> {
    if is_program_unit_ddl(sql) {
        let body = sql.trim().trim_end_matches('/').trim();
        return Ok(vec![body.to_string()]);
    }
    split(sql, LEXIS)
}

/// MySQL `CALL [schema.]name[(args)]` as the block that runs the same call,
/// with the catalog key of the callee. Arguments are read as PL/SQL
/// expressions. `None` for any other statement or name.
pub fn procedural_entry(sql: &str) -> Option<ProceduralEntry<'_>> {
    let rest = trixdb_core::sqltext::skip_leading_comments(sql).trim_end();
    let rest = rest.trim_end_matches(';').trim_end();
    let word_end = rest.find(char::is_whitespace)?;
    if !rest[..word_end].eq_ignore_ascii_case("CALL") {
        return None;
    }
    let call = rest[word_end..].trim_start();
    let name_end = call
        .find(|c: char| c == '(' || c.is_whitespace())
        .unwrap_or(call.len());
    let mut parts = Vec::new();
    for part in call[..name_end].split('.') {
        let part = part.trim_matches('`');
        let plain = !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#'));
        if !plain {
            return None;
        }
        parts.push(part.to_uppercase());
    }
    let name = parts.join(".");
    let block = format!("BEGIN {name}{}; END;", &call[name_end..]);
    Some(ProceduralEntry::StoredCall {
        block,
        callee: name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminators_inside_mysql_quoting_do_not_split() {
        let parts = split_statements("select 'a\\';b', `c;d` # e;f\n; select 2").unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn call_is_procedural_only_for_a_stored_unit() {
        assert_eq!(
            procedural_entry("CALL `db`.p(1)"),
            Some(ProceduralEntry::StoredCall {
                block: "BEGIN DB.P(1); END;".into(),
                callee: "DB.P".into(),
            })
        );
        assert_eq!(procedural_entry("BEGIN"), None);
    }
}
