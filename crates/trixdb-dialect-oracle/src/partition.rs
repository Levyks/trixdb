//! Oracle interval-partition `CREATE TABLE` suffix, which sqlparser cannot
//! read.

use trixdb_compiler_port::schema::{InitialPartition, Partitioning};
use trixdb_core::datetime::parse_timestamp;
use trixdb_core::{DbError, IntervalUnit};

use crate::grammar::is_ident_byte;

/// One explicit range partition listed after `INTERVAL`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InitialPartitionClause {
    pub name: String,
    /// Exclusive upper transition bound in UTC microseconds. The first
    /// explicit range partition covers `( -inf, high_bound )` and each later
    /// one starts at the preceding partition's high bound.
    pub high_bound: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PartitionClause {
    pub column: String,
    pub interval_unit: IntervalUnit,
    pub interval_count: u32,
    pub retention: Option<(IntervalUnit, u32)>,
    pub initial_partitions: Vec<InitialPartitionClause>,
}

/// Remove and parse an Oracle `PARTITION BY RANGE ... INTERVAL ... RETENTION`
/// suffix. sqlparser does not understand this Oracle DDL form, so the base
/// `CREATE TABLE` is parsed by sqlparser and this small clause is parsed here.
pub fn extract_partition_clause(sql: &str) -> Result<(String, Option<Partitioning>), DbError> {
    let upper = sql.to_uppercase();
    if !upper.trim_start().starts_with("CREATE") || !upper.contains("TABLE") {
        return Ok((sql.to_string(), None));
    }
    let Some(partition_pos) = find_top_level_partition_by(sql) else {
        return Ok((sql.to_string(), None));
    };
    let base = sql[..partition_pos].trim().to_string();
    let suffix = sql[partition_pos..].trim();
    let clause = parse_partition_suffix(suffix)?;
    let partitioning = Partitioning::Interval {
        column: clause.column,
        interval_unit: clause.interval_unit,
        interval_count: clause.interval_count,
        retention: clause.retention,
        initial: clause
            .initial_partitions
            .into_iter()
            .map(|partition| InitialPartition {
                name: partition.name,
                high_bound: partition.high_bound,
            })
            .collect(),
    };
    Ok((base, Some(partitioning)))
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

pub(crate) fn word_at(text: &str, pos: usize, word: &str) -> bool {
    let end = pos.saturating_add(word.len());
    if end > text.len()
        || !text.is_char_boundary(pos)
        || !text.is_char_boundary(end)
        || !text[pos..end].eq_ignore_ascii_case(word)
    {
        return false;
    }
    let before_ok = pos == 0 || !is_ident_byte(text.as_bytes()[pos - 1]);
    let after_ok = end == text.len() || !is_ident_byte(text.as_bytes()[end]);
    before_ok && after_ok
}

pub(crate) fn skip_ws(text: &str, mut pos: usize) -> usize {
    while pos < text.len() && text.as_bytes()[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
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

fn parse_partition_suffix(suffix: &str) -> Result<PartitionClause, DbError> {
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
        Token::Word(word) => word.to_uppercase(),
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
            initial_partitions = parse_initial_partition_list(&tokens, &mut pos)?;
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

fn partition_identifier(token: Option<&Token>, what: &str) -> Result<String, DbError> {
    match token {
        Some(Token::Word(word)) => Ok(word.to_uppercase()),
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
) -> Result<Vec<InitialPartitionClause>, DbError> {
    expect_token(tokens, pos, &Token::LParen)?;
    let mut out = Vec::new();
    loop {
        expect_word(tokens, pos, "PARTITION")?;
        let name = partition_identifier(tokens.get(*pos), "partition name")?;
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

    #[test]
    fn extracts_oracle_partition_clause_with_initial_partition() {
        let sql = "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2020-02-01 00:00:00'))              RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))";
        let (_, clause) = extract_partition_clause(sql).unwrap();
        let Partitioning::Interval {
            initial, retention, ..
        } = clause.unwrap()
        else {
            panic!("expected interval partitioning");
        };
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].name, "P0");
        assert_eq!(retention, Some((IntervalUnit::Month, 6)));
    }

    #[test]
    fn extracts_oracle_partition_clause() {
        let sql = "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))";
        let (base, clause) = extract_partition_clause(sql).unwrap();
        assert!(!base.contains("PARTITION"));
        let Partitioning::Interval {
            column,
            interval_unit,
            retention,
            ..
        } = clause.unwrap()
        else {
            panic!("expected interval partitioning");
        };
        assert_eq!(column, "TS");
        assert_eq!(interval_unit, IntervalUnit::Month);
        assert_eq!(retention, Some((IntervalUnit::Month, 6)));
    }
}
