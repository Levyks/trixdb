//! MySQL script splitting and the lexical entry into stored code.

use trixdb_core::DbError;
use trixdb_core::sqltext::skip_leading_comments;
use crate::frontend::script::{ScriptLexis, split};

const LEXIS: ScriptLexis = ScriptLexis {
    q_quotes: false,
    backticks: true,
    backslash_escapes: true,
    hash_comments: true,
};

/// Whether this creates a stored routine, trigger or event, whose body's
/// semicolons do not end the statement.
pub fn is_program_unit_ddl(sql: &str) -> bool {
    crate::dialect::mysql::stored::is_definition(skip_leading_comments(sql))
}

/// Split a script into its statements. A definition with a compound body ends
/// where its outermost block does.
pub fn split_statements(sql: &str) -> Result<Vec<String>, DbError> {
    let mut statements = Vec::new();
    let mut rest = sql;
    loop {
        rest = skip_leading_comments(rest);
        while let Some(after) = rest.strip_prefix(';') {
            rest = skip_leading_comments(after);
        }
        if rest.is_empty() {
            return Ok(statements);
        }
        if is_program_unit_ddl(rest) {
            let end = crate::dialect::mysql::stored::definition_end(rest)?;
            statements.push(rest[..end].trim_end().to_string());
            rest = &rest[end..];
            continue;
        }
        // Everything up to the next definition is split lexically; a statement
        // that starts one is found again at the top of the loop.
        let parts = split(rest, LEXIS)?;
        let Some(first) = parts.first() else {
            return Ok(statements);
        };
        let at = rest
            .find(first.as_str())
            .ok_or_else(|| DbError::Internal("a statement outside its script".into()))?;
        statements.push(first.clone());
        rest = &rest[at + first.len()..];
        if !parts.iter().skip(1).any(|part| is_program_unit_ddl(part)) {
            statements.extend(parts.into_iter().skip(1));
            return Ok(statements);
        }
    }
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
    fn a_definition_ends_with_its_outermost_block() {
        let parts = split_statements(
            "CREATE TABLE t (a INT); \
             CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT CASE 1 WHEN 1 THEN 2 END; END IF; END; \
             CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1; \
             SELECT 'end; '",
        )
        .unwrap();
        assert_eq!(parts.len(), 4, "{parts:?}");
        assert!(parts[1].ends_with("END"));
        assert!(parts[2].ends_with("NEW.a = 1"));
    }
}
