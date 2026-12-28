//! Splits what a person would paste: a file for `mysql` or for SQL*Plus.

use trixdb::{DbError, Dialect};
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_sql::dialect::{mysql, oracle};

pub fn statements(dialect: Dialect, sql: &str) -> Result<Vec<String>, DbError> {
    let sql = sql.replace("\r\n", "\n");
    match dialect {
        Dialect::MySql => delimited(&sql),
        Dialect::Oracle => slashed(&sql),
    }
}

/// `DELIMITER` belongs to the client. Between two of them its text is the end
/// of a statement, and outside of them the engine finds the ends itself.
fn delimited(sql: &str) -> Result<Vec<String>, DbError> {
    let mut found = Vec::new();
    let mut end = ";".to_owned();
    let mut part = String::new();
    let mut finish = |part: &mut String, end: &str| -> Result<(), DbError> {
        let text = std::mem::take(part);
        if end == ";" {
            found.extend(mysql::script::split_statements(&text)?);
        } else {
            let pieces = text
                .split(end)
                .map(|piece| skip_leading_comments(piece).trim());
            found.extend(pieces.filter(|piece| !piece.is_empty()).map(str::to_owned));
        }
        Ok(())
    };
    for line in sql.lines() {
        let mut words = line.split_whitespace();
        if words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("DELIMITER"))
        {
            finish(&mut part, &end)?;
            end = words.next().unwrap_or(";").to_owned();
        } else {
            part.push_str(line);
            part.push('\n');
        }
    }
    finish(&mut part, &end)?;
    Ok(found)
}

/// A block or a program unit ends at a line with only `/`, and everything else
/// at its semicolon.
fn slashed(sql: &str) -> Result<Vec<String>, DbError> {
    let mut found = Vec::new();
    let mut rest = sql;
    loop {
        rest = skip_leading_comments(rest);
        while let Some(after) = rest.strip_prefix([';', '/']) {
            rest = skip_leading_comments(after);
        }
        if rest.is_empty() {
            return Ok(found);
        }
        if oracle::script::is_plsql_block(rest) || oracle::script::is_program_unit_ddl(rest) {
            let mut end = 0;
            for line in rest.split_inclusive('\n') {
                if line.trim() == "/" {
                    break;
                }
                end += line.len();
            }
            found.push(rest[..end].trim_end().to_owned());
            rest = &rest[end..];
            continue;
        }
        let parts = oracle::script::split_statements(rest)?;
        let Some(first) = parts.first() else {
            return Ok(found);
        };
        let at = rest
            .find(first.as_str())
            .ok_or_else(|| DbError::Internal("a statement outside its script".into()))?;
        // Some end only with their slash.
        let first = first.split("\n/\n").next().unwrap_or(first).trim_end();
        rest = &rest[at + first.len()..];
        found.push(first.to_owned());
    }
}
