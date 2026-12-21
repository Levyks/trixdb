//! Oracle partition `CREATE TABLE` suffix, which sqlparser cannot read.
//!
//! Supports native Oracle `PARTITION BY RANGE` (static and interval), `LIST`
//! and `HASH` clauses. The base `CREATE TABLE` is parsed by sqlparser; this
//! small parser extracts the partition clause first and lowers it to the
//! compiler's typed partitioning contract.

use trixdb_compiler_port::schema::{
    FixedPartitionDefinitions, HashPartitioning, InitialPartition, ListPartition,
    PartitionKeyInput, PartitionRangeBound, Partitioning, RangePartition,
};
use trixdb_core::datetime::{parse_timestamp, parse_timestamp_with_format};
use trixdb_core::numeric::parse_rounded_decimal;
use trixdb_core::{DbError, IntervalUnit, PartitionMethod, Value};

use crate::grammar::is_ident_byte;

/// Remove and parse an Oracle `PARTITION BY RANGE|LIST|HASH` suffix. sqlparser
/// does not understand this Oracle DDL form, so the base `CREATE TABLE` is
/// parsed by sqlparser and this clause is parsed here.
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
    let partitioning = parse_partition_suffix(suffix)?;
    Ok((base, Some(partitioning)))
}

pub(crate) fn row_movement(sql: &str) -> Result<Option<bool>, DbError> {
    let Some(start) = find_top_level_partition_by(sql) else {
        return Ok(None);
    };
    let tokens = lex_clause(&sql[start..])?;
    let end = tokens.len() - usize::from(matches!(tokens.last(), Some(Token::Semicolon)));
    if end >= 3 && peek_word(&tokens, end - 2, "ROW") && peek_word(&tokens, end - 1, "MOVEMENT") {
        if peek_word(&tokens, end - 3, "ENABLE") {
            return Ok(Some(true));
        }
        if peek_word(&tokens, end - 3, "DISABLE") {
            return Ok(Some(false));
        }
    }
    Ok(None)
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
                    return Some(i);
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
    Semicolon,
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
        if byte == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(DbError::Syntax(
                    "unterminated comment in partition clause".into(),
                ));
            }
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
            b';' => {
                out.push(Token::Semicolon);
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
                        let ch = text[i..]
                            .chars()
                            .next()
                            .expect("byte index remains on a UTF-8 boundary");
                        value.push(ch);
                        i += ch.len_utf8();
                    }
                }
                out.push(Token::Str(value));
            }
            b'"' => {
                i += 1;
                let mut value = String::new();
                loop {
                    if i >= bytes.len() {
                        return Err(DbError::Syntax("unterminated quoted identifier".into()));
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
                        let ch = text[i..]
                            .chars()
                            .next()
                            .expect("byte index remains on a UTF-8 boundary");
                        value.push(ch);
                        i += ch.len_utf8();
                    }
                }
                out.push(Token::QuotedWord(value));
            }
            b'0'..=b'9' => {
                let start = i;
                i = scan_number(bytes, i);
                out.push(Token::Number(text[start..i].to_string()));
            }
            b'+' | b'-'
                if bytes.get(i + 1).is_some_and(|next| next.is_ascii_digit())
                    || (bytes.get(i + 1) == Some(&b'.')
                        && bytes.get(i + 2).is_some_and(|next| next.is_ascii_digit())) =>
            {
                let start = i;
                i = scan_number(bytes, i + 1);
                out.push(Token::Number(text[start..i].to_string()));
            }
            b'.' if bytes.get(i + 1).is_some_and(|next| next.is_ascii_digit()) => {
                let start = i;
                i = scan_number(bytes, i);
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

fn scan_number(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut cursor = i + 1;
        if matches!(bytes.get(cursor), Some(b'+' | b'-')) {
            cursor += 1;
        }
        if bytes.get(cursor).is_some_and(|b| b.is_ascii_digit()) {
            i = cursor;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    i
}

fn parse_partition_suffix(suffix: &str) -> Result<Partitioning, DbError> {
    let tokens = lex_clause(suffix)?;
    let mut pos = 0usize;
    expect_word(&tokens, &mut pos, "PARTITION")?;
    expect_word(&tokens, &mut pos, "BY")?;
    let partitioning = if peek_word(&tokens, pos, "RANGE") {
        pos += 1;
        parse_range_clause(&tokens, &mut pos)?
    } else if peek_word(&tokens, pos, "LIST") {
        pos += 1;
        parse_list_clause(&tokens, &mut pos)?
    } else if peek_word(&tokens, pos, "HASH") {
        pos += 1;
        parse_hash_clause(&tokens, &mut pos)?
    } else {
        let method = match tokens.get(pos) {
            Some(Token::Word(word)) => word.clone(),
            _ => "missing".to_string(),
        };
        return Err(DbError::Unsupported(format!(
            "unsupported Oracle partitioning method {method}"
        )));
    };
    if peek_word(&tokens, pos, "ENABLE") || peek_word(&tokens, pos, "DISABLE") {
        pos += 1;
        expect_word(&tokens, &mut pos, "ROW")?;
        expect_word(&tokens, &mut pos, "MOVEMENT")?;
    }
    if matches!(tokens.get(pos), Some(Token::Semicolon)) {
        pos += 1;
    }
    if pos != tokens.len() {
        return Err(DbError::Syntax(
            "unexpected trailing text in partition clause".into(),
        ));
    }
    Ok(partitioning)
}

fn key_inputs(columns: Vec<String>) -> Vec<PartitionKeyInput> {
    columns
        .into_iter()
        .map(|column| PartitionKeyInput {
            column,
            function: None,
        })
        .collect()
}

fn parse_range_clause(tokens: &[Token], pos: &mut usize) -> Result<Partitioning, DbError> {
    // RANGE COLUMNS ... INTERVAL is the cross-dialect interval extension
    // used by shared schemas. Native Oracle RANGE syntax remains unchanged.
    let columns_extension = peek_word(tokens, *pos, "COLUMNS");
    if columns_extension {
        *pos += 1;
    }
    let mut columns = parse_key_columns(tokens, pos)?;
    if columns_extension && !peek_word(tokens, *pos, "INTERVAL") {
        return Err(DbError::Syntax("RANGE COLUMNS requires INTERVAL".into()));
    }
    if peek_word(tokens, *pos, "INTERVAL") {
        if columns.len() != 1 {
            return Err(DbError::Unsupported(
                "Oracle interval partitioning requires exactly one key column".into(),
            ));
        }
        *pos += 1;
        let (interval_count, interval_unit) = if columns_extension {
            parse_interval_span(tokens, pos)?
        } else {
            parse_interval_function(tokens, pos)?
        };

        // Oracle places the optional explicit range-partition list after the
        // INTERVAL clause. TrixDB's RETENTION extension may appear either
        // before or after that list; accepting both keeps the extension
        // unambiguous because the list always starts with `(` and retention
        // with a word.
        let mut initial_partitions = Vec::new();
        let mut retention = None;
        loop {
            if matches!(tokens.get(*pos), Some(Token::LParen)) {
                if !initial_partitions.is_empty() {
                    return Err(DbError::Syntax(
                        "duplicate initial partition list in partition clause".into(),
                    ));
                }
                initial_partitions = parse_initial_partition_list(tokens, pos)?;
                continue;
            }
            if peek_word(tokens, *pos, "RETENTION") {
                if retention.is_some() {
                    return Err(DbError::Syntax(
                        "duplicate RETENTION clause in partition clause".into(),
                    ));
                }
                *pos += 1;
                retention = Some(if columns_extension {
                    parse_interval_span(tokens, pos)?
                } else {
                    parse_interval_function(tokens, pos)?
                });
                continue;
            }
            break;
        }
        return Ok(Partitioning::Interval {
            column: columns.remove(0),
            interval_unit,
            interval_count,
            retention: retention.map(|(count, unit)| (unit, count)),
            initial: initial_partitions
                .into_iter()
                .map(|partition| InitialPartition {
                    name: partition.name,
                    high_bound: partition.high_bound,
                })
                .collect(),
        });
    }

    if !matches!(tokens.get(*pos), Some(Token::LParen)) {
        return Err(DbError::Syntax(
            "PARTITION BY RANGE requires a partition list or INTERVAL clause".into(),
        ));
    }
    let partitions = parse_range_partition_list(tokens, pos)?;
    Ok(Partitioning::Fixed {
        method: PartitionMethod::Range,
        key: key_inputs(columns),
        partitions: FixedPartitionDefinitions::Range(partitions),
    })
}

fn parse_list_clause(tokens: &[Token], pos: &mut usize) -> Result<Partitioning, DbError> {
    let columns = parse_key_columns(tokens, pos)?;
    let key_len = columns.len();
    expect_token(tokens, pos, &Token::LParen)?;
    let mut partitions = Vec::new();
    loop {
        expect_word(tokens, pos, "PARTITION")?;
        let name = partition_identifier(tokens.get(*pos), "partition name")?;
        *pos += 1;
        expect_word(tokens, pos, "VALUES")?;
        expect_token(tokens, pos, &Token::LParen)?;
        let mut values = Vec::new();
        let mut default = false;
        if peek_word(tokens, *pos, "DEFAULT") {
            *pos += 1;
            default = true;
            expect_token(tokens, pos, &Token::RParen)?;
        } else if key_len == 1 {
            loop {
                values.push(vec![parse_value_literal(tokens, pos)?]);
                if matches!(tokens.get(*pos), Some(Token::Comma)) {
                    *pos += 1;
                    continue;
                }
                expect_token(tokens, pos, &Token::RParen)?;
                break;
            }
        } else if matches!(tokens.get(*pos), Some(Token::LParen)) {
            // Oracle spells multi-column list entries as row values:
            // `VALUES ((1, 'x'), (2, 'y'))`.
            loop {
                expect_token(tokens, pos, &Token::LParen)?;
                let mut tuple = Vec::new();
                loop {
                    tuple.push(parse_value_literal(tokens, pos)?);
                    if matches!(tokens.get(*pos), Some(Token::Comma)) {
                        *pos += 1;
                        continue;
                    }
                    expect_token(tokens, pos, &Token::RParen)?;
                    break;
                }
                if tuple.len() != key_len {
                    return Err(DbError::Syntax(format!(
                        "multi-column LIST partition tuple has {} values for {key_len} key columns",
                        tuple.len()
                    )));
                }
                values.push(tuple);
                if matches!(tokens.get(*pos), Some(Token::Comma)) {
                    *pos += 1;
                    continue;
                }
                expect_token(tokens, pos, &Token::RParen)?;
                break;
            }
        } else {
            // Oracle also accepts one row value without the inner parentheses:
            // `VALUES ('NY', 'D')` for a two-column key. Without those
            // parentheses there is no delimiter between successive tuples, so
            // exactly one complete tuple is representable in this spelling.
            let mut tuple = Vec::new();
            loop {
                tuple.push(parse_value_literal(tokens, pos)?);
                if matches!(tokens.get(*pos), Some(Token::Comma)) {
                    *pos += 1;
                    continue;
                }
                expect_token(tokens, pos, &Token::RParen)?;
                break;
            }
            if tuple.len() != key_len {
                return Err(DbError::Syntax(format!(
                    "multi-column LIST partition tuple has {} values for {key_len} key columns",
                    tuple.len()
                )));
            }
            values.push(tuple);
        }
        partitions.push(ListPartition {
            name,
            values,
            default,
        });
        if matches!(tokens.get(*pos), Some(Token::Comma)) {
            *pos += 1;
            continue;
        }
        expect_token(tokens, pos, &Token::RParen)?;
        break;
    }
    if partitions.is_empty() {
        return Err(DbError::Syntax("partition list cannot be empty".into()));
    }
    Ok(Partitioning::Fixed {
        method: PartitionMethod::List,
        key: key_inputs(columns),
        partitions: FixedPartitionDefinitions::List(partitions),
    })
}

fn parse_hash_clause(tokens: &[Token], pos: &mut usize) -> Result<Partitioning, DbError> {
    let columns = parse_key_columns(tokens, pos)?;
    let hash = if matches!(tokens.get(*pos), Some(Token::LParen)) {
        *pos += 1;
        let mut names = Vec::new();
        loop {
            expect_word(tokens, pos, "PARTITION")?;
            names.push(partition_identifier(tokens.get(*pos), "partition name")?);
            *pos += 1;
            if matches!(tokens.get(*pos), Some(Token::Comma)) {
                *pos += 1;
                continue;
            }
            expect_token(tokens, pos, &Token::RParen)?;
            break;
        }
        if names.is_empty() {
            return Err(DbError::Syntax("partition list cannot be empty".into()));
        }
        HashPartitioning {
            partition_names: Some(names),
            partition_count: None,
        }
    } else if peek_word(tokens, *pos, "PARTITIONS") {
        *pos += 1;
        let Some(Token::Number(number)) = tokens.get(*pos) else {
            return Err(DbError::Syntax(
                "PARTITIONS requires a positive integer".into(),
            ));
        };
        *pos += 1;
        let count = number
            .parse::<u32>()
            .ok()
            .filter(|count| *count > 0)
            .ok_or_else(|| DbError::Syntax("PARTITIONS requires a positive integer".into()))?;
        HashPartitioning {
            partition_names: None,
            partition_count: Some(count),
        }
    } else {
        return Err(DbError::Syntax(
            "PARTITION BY HASH requires PARTITIONS n or a partition-name list".into(),
        ));
    };
    Ok(Partitioning::Fixed {
        method: PartitionMethod::Hash,
        key: key_inputs(columns),
        partitions: FixedPartitionDefinitions::Hash(hash),
    })
}

fn parse_key_columns(tokens: &[Token], pos: &mut usize) -> Result<Vec<String>, DbError> {
    expect_token(tokens, pos, &Token::LParen)?;
    let mut columns = Vec::new();
    loop {
        columns.push(partition_identifier(tokens.get(*pos), "partition column")?);
        *pos += 1;
        if matches!(tokens.get(*pos), Some(Token::Comma)) {
            *pos += 1;
            continue;
        }
        expect_token(tokens, pos, &Token::RParen)?;
        break;
    }
    if columns.is_empty() {
        return Err(DbError::Syntax(
            "partitioning requires at least one key column".into(),
        ));
    }
    if columns.len() > 16 {
        return Err(DbError::Unsupported(
            "Oracle partitioning supports at most 16 key columns".into(),
        ));
    }
    Ok(columns)
}

fn parse_range_partition_list(
    tokens: &[Token],
    pos: &mut usize,
) -> Result<Vec<RangePartition>, DbError> {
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
        let mut upper = Vec::new();
        loop {
            let bound = if peek_word(tokens, *pos, "MAXVALUE") {
                *pos += 1;
                PartitionRangeBound::MaxValue
            } else {
                PartitionRangeBound::Value(parse_value_literal(tokens, pos)?)
            };
            upper.push(bound);
            if matches!(tokens.get(*pos), Some(Token::Comma)) {
                *pos += 1;
                continue;
            }
            expect_token(tokens, pos, &Token::RParen)?;
            break;
        }
        out.push(RangePartition { name, upper });
        if matches!(tokens.get(*pos), Some(Token::Comma)) {
            *pos += 1;
            continue;
        }
        expect_token(tokens, pos, &Token::RParen)?;
        break;
    }
    if out.is_empty() {
        return Err(DbError::Syntax("partition list cannot be empty".into()));
    }
    Ok(out)
}

fn parse_value_literal(tokens: &[Token], pos: &mut usize) -> Result<Value, DbError> {
    let Some(token) = tokens.get(*pos) else {
        return Err(DbError::Syntax(
            "missing partition boundary value in partition clause".into(),
        ));
    };
    match token {
        Token::Number(text) => {
            let decimal = parse_rounded_decimal(text)?;
            *pos += 1;
            Ok(Value::Decimal(decimal))
        }
        Token::Str(text) => {
            let value = text.clone();
            *pos += 1;
            Ok(Value::Varchar(value))
        }
        Token::Word(word) if matches!(word.as_str(), "DATE" | "TIMESTAMP") => {
            *pos += 1;
            let Some(Token::Str(text)) = tokens.get(*pos) else {
                return Err(DbError::Syntax(
                    "partition boundary must be a DATE or TIMESTAMP literal".into(),
                ));
            };
            let value = parse_timestamp(text)?;
            *pos += 1;
            Ok(Value::Timestamp(value))
        }
        Token::Word(word) if matches!(word.as_str(), "TO_DATE" | "TO_TIMESTAMP") => {
            *pos += 1;
            expect_token(tokens, pos, &Token::LParen)?;
            let Some(Token::Str(text)) = tokens.get(*pos) else {
                return Err(DbError::Syntax(
                    "temporal partition conversion requires a string literal".into(),
                ));
            };
            let text = text.clone();
            *pos += 1;
            let mut format = None;
            if matches!(tokens.get(*pos), Some(Token::Comma)) {
                *pos += 1;
                let Some(Token::Str(format_text)) = tokens.get(*pos) else {
                    return Err(DbError::Syntax(
                        "temporal partition conversion format must be a string literal".into(),
                    ));
                };
                let mut format_text = format_text.clone();
                // The dictionary spells positive DATE high values through
                // SYYYY, whose sign position is blank. The timestamp parser
                // already trims that blank, so the remaining model is YYYY.
                if format_text
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("SYYYY"))
                {
                    format_text.remove(0);
                }
                format = Some(format_text);
                *pos += 1;
                if matches!(tokens.get(*pos), Some(Token::Comma)) {
                    *pos += 1;
                    let Some(Token::Str(nls)) = tokens.get(*pos) else {
                        return Err(DbError::Syntax(
                            "temporal partition conversion NLS parameter must be a string literal"
                                .into(),
                        ));
                    };
                    if !nls.eq_ignore_ascii_case("NLS_CALENDAR=GREGORIAN") {
                        return Err(DbError::Unsupported(format!(
                            "unsupported NLS parameter `{nls}` in temporal partition literal"
                        )));
                    }
                    *pos += 1;
                }
            }
            expect_token(tokens, pos, &Token::RParen)?;
            Ok(Value::Timestamp(parse_timestamp_with_format(
                &text,
                format.as_deref(),
            )?))
        }
        Token::Word(word) if word == "NULL" => {
            *pos += 1;
            Ok(Value::Null)
        }
        _ => Err(DbError::Syntax(
            "partition boundary must be a number, string, DATE/TIMESTAMP literal, NULL or MAXVALUE"
                .into(),
        )),
    }
}

/// One explicit range partition listed after `INTERVAL`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InitialPartitionClause {
    pub name: String,
    /// Exclusive upper transition bound in UTC microseconds. The first
    /// explicit range partition covers `( -inf, high_bound )` and each later
    /// one starts at the preceding partition's high bound.
    pub high_bound: i64,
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

/// Shared RANGE COLUMNS interval syntax, e.g. `1 MONTH`.
fn parse_interval_span(tokens: &[Token], pos: &mut usize) -> Result<(u32, IntervalUnit), DbError> {
    let count = match tokens.get(*pos) {
        Some(Token::Number(number)) => number.parse::<u32>().ok().filter(|n| *n > 0),
        _ => None,
    }
    .ok_or_else(|| DbError::Syntax("interval count must be a positive integer".into()))?;
    *pos += 1;
    let unit = if peek_word(tokens, *pos, "HOUR") {
        IntervalUnit::Hour
    } else if peek_word(tokens, *pos, "DAY") {
        IntervalUnit::Day
    } else if peek_word(tokens, *pos, "MONTH") {
        IntervalUnit::Month
    } else if peek_word(tokens, *pos, "YEAR") {
        IntervalUnit::Year
    } else {
        return Err(DbError::Syntax("expected HOUR, DAY, MONTH or YEAR".into()));
    };
    *pos += 1;
    Ok((count, unit))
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

    #[test]
    fn extracts_static_range_with_multi_column_bounds() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (a NUMBER, b NUMBER) PARTITION BY RANGE (a, b) \
             (PARTITION p1 VALUES LESS THAN (10, 20), \
              PARTITION pm VALUES LESS THAN (MAXVALUE, MAXVALUE))",
        )
        .unwrap();
        let Partitioning::Fixed {
            method,
            key,
            partitions: FixedPartitionDefinitions::Range(partitions),
        } = clause.unwrap()
        else {
            panic!("expected static range partitioning");
        };
        assert_eq!(method, PartitionMethod::Range);
        assert_eq!(
            key.iter()
                .map(|part| part.column.as_str())
                .collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert_eq!(partitions.len(), 2);
        assert_eq!(partitions[0].upper.len(), 2);
        assert!(
            partitions[1]
                .upper
                .iter()
                .all(|bound| matches!(bound, PartitionRangeBound::MaxValue))
        );
    }

    #[test]
    fn extracts_static_range_temporal_string_and_numeric_literals() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (d DATE, n NUMBER, s VARCHAR2(10)) PARTITION BY RANGE (d, n, s) \
             (PARTITION p1 VALUES LESS THAN (DATE '2020-01-01', -.5, 'abc'), \
              PARTITION p2 VALUES LESS THAN (TO_TIMESTAMP('2021-01-01 00:00:00','YYYY-MM-DD HH24:MI:SS'), 2e2, 'def'))",
        )
        .unwrap();
        let Partitioning::Fixed {
            partitions: FixedPartitionDefinitions::Range(partitions),
            ..
        } = clause.unwrap()
        else {
            panic!("expected static range partitioning");
        };
        assert!(matches!(
            partitions[0].upper[0],
            PartitionRangeBound::Value(Value::Timestamp(_))
        ));
        assert!(matches!(
            partitions[1].upper[0],
            PartitionRangeBound::Value(Value::Timestamp(_))
        ));
        let PartitionRangeBound::Value(Value::Decimal(number)) = &partitions[0].upper[1] else {
            panic!("expected decimal range bound");
        };
        assert_eq!(number.to_string(), "-0.5");
    }

    #[test]
    fn extracts_dictionary_spelled_to_date_bound() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (d DATE) PARTITION BY RANGE (d) \
             (PARTITION p VALUES LESS THAN (TO_DATE(' 2024-02-01 00:00:00', \
              'SYYYY-MM-DD HH24:MI:SS', 'NLS_CALENDAR=GREGORIAN')))",
        )
        .unwrap();
        let Partitioning::Fixed {
            partitions: FixedPartitionDefinitions::Range(partitions),
            ..
        } = clause.unwrap()
        else {
            panic!("expected static range partitioning");
        };
        assert_eq!(
            partitions[0].upper[0],
            PartitionRangeBound::Value(Value::Timestamp(
                parse_timestamp("2024-02-01 00:00:00").unwrap()
            ))
        );
    }

    #[test]
    fn extracts_static_list_with_null_and_default() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (region VARCHAR2(10)) PARTITION BY LIST (region) \
             (PARTITION p1 VALUES ('a', NULL, 'it''s'), PARTITION pd VALUES (DEFAULT))",
        )
        .unwrap();
        let Partitioning::Fixed {
            method,
            partitions: FixedPartitionDefinitions::List(partitions),
            ..
        } = clause.unwrap()
        else {
            panic!("expected list partitioning");
        };
        assert_eq!(method, PartitionMethod::List);
        assert_eq!(partitions.len(), 2);
        assert_eq!(partitions[0].values[1], vec![Value::Null]);
        assert_eq!(partitions[0].values[2], vec![Value::Varchar("it's".into())]);
        assert!(partitions[1].default);
    }

    #[test]
    fn extracts_multi_column_list_tuple_values() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (a NUMBER, b VARCHAR2(10)) PARTITION BY LIST (a, b)              (PARTITION p1 VALUES ((1, 'x'), (NULL, 'y')), PARTITION pf VALUES (2, 'z'), PARTITION pd VALUES (DEFAULT))",
        )
        .unwrap();
        let Partitioning::Fixed {
            method,
            key,
            partitions: FixedPartitionDefinitions::List(partitions),
        } = clause.unwrap()
        else {
            panic!("expected list partitioning");
        };
        assert_eq!(method, PartitionMethod::List);
        assert_eq!(key.len(), 2);
        assert_eq!(partitions[0].values.len(), 2);
        assert!(partitions[0].values.iter().all(|tuple| tuple.len() == 2));
        assert_eq!(partitions[0].values[1][0], Value::Null);
        assert_eq!(partitions[0].values[1][1], Value::Varchar("y".into()));
        assert_eq!(partitions.len(), 3);
        assert!(matches!(partitions[1].values[0][0], Value::Decimal(_)));
        assert_eq!(partitions[1].values[0][1], Value::Varchar("z".into()));
        assert!(partitions[2].default);
    }

    #[test]
    fn extracts_hash_count_multi_column_and_explicit_names() {
        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (a NUMBER, b NUMBER) PARTITION BY HASH (a, b) PARTITIONS 4",
        )
        .unwrap();
        let Partitioning::Fixed {
            method,
            key,
            partitions: FixedPartitionDefinitions::Hash(hash),
        } = clause.unwrap()
        else {
            panic!("expected hash partitioning");
        };
        assert_eq!(method, PartitionMethod::Hash);
        assert_eq!(key.len(), 2);
        assert_eq!(hash.partition_count, Some(4));
        assert!(hash.partition_names.is_none());

        let (_, clause) = extract_partition_clause(
            "CREATE TABLE t (id NUMBER) PARTITION BY HASH (id) (PARTITION pa, PARTITION pb)",
        )
        .unwrap();
        let Partitioning::Fixed {
            partitions: FixedPartitionDefinitions::Hash(hash),
            ..
        } = clause.unwrap()
        else {
            panic!("expected hash partitioning");
        };
        assert_eq!(
            hash.partition_names,
            Some(vec!["PA".to_string(), "PB".to_string()])
        );
        assert_eq!(hash.partition_count, None);
    }

    #[test]
    fn malformed_and_unsupported_partition_clauses_are_explicit_errors() {
        for sql in [
            "CREATE TABLE t (id NUMBER) PARTITION BY HASH (id)",
            "CREATE TABLE t (id NUMBER) PARTITION BY LIST (id)",
            "CREATE TABLE t (a NUMBER, b NUMBER) PARTITION BY LIST (a, b) (PARTITION p VALUES ((1)))",
            "CREATE TABLE t (c1 NUMBER) PARTITION BY HASH (c1,c2,c3,c4,c5,c6,c7,c8,c9,c10,c11,c12,c13,c14,c15,c16,c17) PARTITIONS 2",
            "CREATE TABLE t (id NUMBER) PARTITION BY REFERENCE (fk)",
            "CREATE TABLE t (id NUMBER) PARTITION BY RANGE (id) (PARTITION p VALUES LESS THAN (10)) trailing",
        ] {
            assert!(
                extract_partition_clause(sql).is_err(),
                "{sql} must not be ignored"
            );
        }
    }
}
