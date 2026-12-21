//! MySQL fixed table partitioning, which sqlparser does not read.
//!
//! The clause follows the table options in `CREATE TABLE`. It is parsed from
//! the original token stream here and then hidden as whitespace before the
//! shared parser reads the base statement, so token locations and the lexical
//! bind layout still belong to the client's text.

use std::collections::HashSet;

use sqlparser::tokenizer::{Token, TokenWithSpan, Whitespace, Word};
use trixdb_compiler_port::schema::{
    FixedPartitionDefinitions, HashPartitioning, ListPartition, PartitionKeyInput,
    PartitionRangeBound, Partitioning, RangePartition,
};
use trixdb_core::{DbError, IntervalUnit, PartitionKeyFunction, PartitionMethod, Value};
use trixdb_ir::mysql::temporal::{self, Kind};

fn significant(tokens: &[TokenWithSpan]) -> Vec<usize> {
    (0..tokens.len())
        .filter(|at| !matches!(tokens[*at].token, Token::Whitespace(_) | Token::EOF))
        .collect()
}

fn unquoted_word(token: &Token) -> Option<&str> {
    match token {
        Token::Word(Word {
            value,
            quote_style: None,
            ..
        }) => Some(value.as_str()),
        _ => None,
    }
}

fn word_is(token: &Token, wanted: &str) -> bool {
    unquoted_word(token).is_some_and(|word| word.eq_ignore_ascii_case(wanted))
}

/// Remove and parse a top-level MySQL `PARTITION BY` clause from a
/// `CREATE TABLE` token stream. Only a successful parse is hidden from
/// sqlparser; malformed input is reported before anything is discarded.
pub fn extract_partition_clause(
    tokens: &mut [TokenWithSpan],
) -> Result<Option<Partitioning>, DbError> {
    let significant = significant(tokens);
    if !is_create_table(tokens, &significant) {
        return Ok(None);
    }
    let Some(start) = find_partition_by(tokens, &significant) else {
        return Ok(None);
    };
    let (partitioning, end) = parse_clause(tokens, &significant, start)?;
    let first = significant[start];
    let last = significant[end - 1];
    if tokens[first..=last]
        .iter()
        .any(|token| matches!(token.token, Token::Placeholder(_)))
    {
        return Err(DbError::Unsupported(
            "bind parameters are not supported in a partition clause".into(),
        ));
    }
    for token in &mut tokens[first..=last] {
        token.token = Token::Whitespace(Whitespace::Space);
    }
    Ok(Some(partitioning))
}

fn is_create_table(tokens: &[TokenWithSpan], significant: &[usize]) -> bool {
    let word_at = |position: usize| {
        significant
            .get(position)
            .and_then(|at| unquoted_word(&tokens[*at].token))
            .map(str::to_ascii_uppercase)
    };
    word_at(0).as_deref() == Some("CREATE")
        && (word_at(1).as_deref() == Some("TABLE")
            || word_at(1).as_deref() == Some("TEMPORARY") && word_at(2).as_deref() == Some("TABLE"))
}

fn find_partition_by(tokens: &[TokenWithSpan], significant: &[usize]) -> Option<usize> {
    let mut depth = 0usize;
    for (position, at) in significant.iter().enumerate() {
        match &tokens[*at].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            token if depth == 0 && word_is(token, "PARTITION") => {
                let next = significant
                    .get(position + 1)
                    .map(|next| &tokens[*next].token);
                if next.is_some_and(|next| word_is(next, "BY")) {
                    return Some(position);
                }
            }
            _ => {}
        }
    }
    None
}

struct Cursor<'a> {
    tokens: &'a [TokenWithSpan],
    significant: &'a [usize],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(tokens: &'a [TokenWithSpan], significant: &'a [usize], pos: usize) -> Self {
        Self {
            tokens,
            significant,
            pos,
        }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.significant
            .get(self.pos)
            .map(|at| &self.tokens[*at].token)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let token = self.peek()?;
        self.pos += 1;
        Some(token)
    }

    fn peek_word(&self, wanted: &str) -> bool {
        self.peek().is_some_and(|token| word_is(token, wanted))
    }

    fn eat_word(&mut self, wanted: &str) -> bool {
        if self.peek_word(wanted) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, wanted: &str) -> Result<(), DbError> {
        if self.eat_word(wanted) {
            Ok(())
        } else {
            Err(DbError::Syntax(format!(
                "expected {wanted} in partition clause"
            )))
        }
    }

    fn eat_lparen(&mut self) -> bool {
        if matches!(self.peek(), Some(Token::LParen)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_lparen(&mut self, what: &str) -> Result<(), DbError> {
        if self.eat_lparen() {
            Ok(())
        } else {
            Err(DbError::Syntax(format!("expected `(` before {what}")))
        }
    }

    fn eat_rparen(&mut self) -> bool {
        if matches!(self.peek(), Some(Token::RParen)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_rparen(&mut self, what: &str) -> Result<(), DbError> {
        if self.eat_rparen() {
            Ok(())
        } else {
            Err(DbError::Syntax(format!("expected `)` after {what}")))
        }
    }

    fn eat_comma(&mut self) -> bool {
        if matches!(self.peek(), Some(Token::Comma)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.significant.len()
    }
}

fn parse_clause(
    tokens: &[TokenWithSpan],
    significant: &[usize],
    start: usize,
) -> Result<(Partitioning, usize), DbError> {
    let mut cursor = Cursor::new(tokens, significant, start);
    cursor.expect_word("PARTITION")?;
    cursor.expect_word("BY")?;

    let linear = cursor.eat_word("LINEAR");
    let (method, key) = if cursor.eat_word("HASH") {
        (
            if linear {
                PartitionMethod::LinearHash
            } else {
                PartitionMethod::Hash
            },
            vec![parse_key_expression(&mut cursor)?],
        )
    } else if cursor.eat_word("KEY") {
        if cursor.peek_word("ALGORITHM") {
            return Err(DbError::Unsupported(
                "KEY partitioning ALGORITHM is not supported".into(),
            ));
        }
        let key = if matches!(cursor.peek(), Some(Token::LParen)) {
            parse_column_list(&mut cursor, true)?
        } else {
            Vec::new()
        };
        (
            if linear {
                PartitionMethod::LinearKey
            } else {
                PartitionMethod::Key
            },
            key,
        )
    } else if linear {
        return Err(DbError::Syntax(
            "LINEAR partitioning requires HASH or KEY".into(),
        ));
    } else if cursor.eat_word("RANGE") {
        if cursor.eat_word("COLUMNS") {
            (
                PartitionMethod::RangeColumns,
                parse_column_list(&mut cursor, false)?,
            )
        } else {
            (
                PartitionMethod::Range,
                vec![parse_key_expression(&mut cursor)?],
            )
        }
    } else if cursor.eat_word("LIST") {
        if cursor.eat_word("COLUMNS") {
            (
                PartitionMethod::ListColumns,
                parse_column_list(&mut cursor, false)?,
            )
        } else {
            (
                PartitionMethod::List,
                vec![parse_key_expression(&mut cursor)?],
            )
        }
    } else {
        return Err(DbError::Syntax(
            "expected RANGE, LIST, HASH or KEY after PARTITION BY".into(),
        ));
    };

    // TrixDB extension to MySQL RANGE COLUMNS. The interval creates buckets
    // on demand; a retention policy is optional and never implicit.
    if cursor.eat_word("INTERVAL") {
        if method != PartitionMethod::RangeColumns || key.len() != 1 || key[0].function.is_some() {
            return Err(DbError::Partition(
                "INTERVAL requires RANGE COLUMNS with one temporal column".into(),
            ));
        }
        let (interval_count, interval_unit) = parse_time_span(&mut cursor)?;
        let retention = if cursor.eat_word("RETENTION") {
            let (count, unit) = parse_time_span(&mut cursor)?;
            Some((unit, count))
        } else {
            None
        };
        return Ok((
            Partitioning::Interval {
                column: key[0].column.clone(),
                interval_count,
                interval_unit,
                retention,
                initial: Vec::new(),
            },
            cursor.pos,
        ));
    }

    let partition_count = if cursor.eat_word("PARTITIONS") {
        Some(parse_partition_count(&mut cursor)?)
    } else {
        None
    };
    if cursor.peek_word("SUBPARTITION") || cursor.peek_word("SUBPARTITIONS") {
        return Err(DbError::Unsupported(
            "MySQL subpartitioning is not supported".into(),
        ));
    }
    let definitions = if matches!(cursor.peek(), Some(Token::LParen)) {
        Some(parse_partition_definitions(&mut cursor, method)?)
    } else {
        None
    };
    let end = cursor.pos;

    let partitions = match method {
        PartitionMethod::Range | PartitionMethod::RangeColumns => {
            let Some(definitions) = definitions else {
                return Err(DbError::Syntax(
                    "RANGE partitioning requires a partition definition list".into(),
                ));
            };
            let partitions = definitions
                .into_iter()
                .map(|definition| match definition {
                    PartitionDefinition::Range(partition) => Ok(partition),
                    _ => Err(DbError::Internal(
                        "range partition parser returned another definition kind".into(),
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(count) = partition_count
                && count as usize != partitions.len()
            {
                return Err(DbError::Partition(
                    "PARTITIONS count does not match the number of partition definitions".into(),
                ));
            }
            FixedPartitionDefinitions::Range(partitions)
        }
        PartitionMethod::List | PartitionMethod::ListColumns => {
            let Some(definitions) = definitions else {
                return Err(DbError::Syntax(
                    "LIST partitioning requires a partition definition list".into(),
                ));
            };
            let partitions = definitions
                .into_iter()
                .map(|definition| match definition {
                    PartitionDefinition::List(partition) => Ok(partition),
                    _ => Err(DbError::Internal(
                        "list partition parser returned another definition kind".into(),
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(count) = partition_count
                && count as usize != partitions.len()
            {
                return Err(DbError::Partition(
                    "PARTITIONS count does not match the number of partition definitions".into(),
                ));
            }
            FixedPartitionDefinitions::List(partitions)
        }
        PartitionMethod::Hash
        | PartitionMethod::LinearHash
        | PartitionMethod::Key
        | PartitionMethod::LinearKey => {
            let names = definitions
                .map(|definitions| {
                    definitions
                        .into_iter()
                        .map(|definition| match definition {
                            PartitionDefinition::HashName(name) => Ok(name),
                            _ => Err(DbError::Internal(
                                "hash partition parser returned another definition kind".into(),
                            )),
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
            // MySQL defaults HASH and KEY partitioning to one partition when
            // neither PARTITIONS nor an explicit name list supplies a count.
            let partition_count = partition_count.or(names.is_none().then_some(1));
            FixedPartitionDefinitions::Hash(HashPartitioning {
                partition_names: names,
                partition_count,
            })
        }
    };

    Ok((
        Partitioning::Fixed {
            method,
            key,
            partitions,
        },
        end,
    ))
}

fn normalized_column(word: &Word) -> String {
    if word.quote_style == Some('"') {
        word.value.clone()
    } else {
        word.value.to_uppercase()
    }
}

fn identifier(cursor: &mut Cursor<'_>, what: &str) -> Result<Word, DbError> {
    match cursor.next() {
        Some(Token::Word(word)) => Ok(word.clone()),
        _ => Err(DbError::Syntax(format!(
            "{what} must be an identifier in partition clause"
        ))),
    }
}

fn parse_column_list(
    cursor: &mut Cursor<'_>,
    empty_ok: bool,
) -> Result<Vec<PartitionKeyInput>, DbError> {
    cursor.expect_lparen("the partitioning column list")?;
    let mut columns = Vec::new();
    if empty_ok && cursor.eat_rparen() {
        return Ok(columns);
    }
    loop {
        let word = identifier(cursor, "partition column")?;
        columns.push(PartitionKeyInput {
            column: normalized_column(&word),
            function: None,
        });
        if cursor.eat_comma() {
            continue;
        }
        cursor.expect_rparen("the partitioning column list")?;
        break;
    }
    if columns.is_empty() {
        return Err(DbError::Syntax(
            "partitioning column list cannot be empty".into(),
        ));
    }
    Ok(columns)
}

fn parse_key_expression(cursor: &mut Cursor<'_>) -> Result<PartitionKeyInput, DbError> {
    cursor.expect_lparen("the partitioning expression")?;
    let word = identifier(cursor, "partition key column")?;
    let column = normalized_column(&word);
    let input = if matches!(cursor.peek(), Some(Token::LParen)) {
        let function = match word.value.to_ascii_uppercase().as_str() {
            "YEAR" => PartitionKeyFunction::Year,
            "MONTH" => PartitionKeyFunction::Month,
            "DAY" | "DAYOFMONTH" => PartitionKeyFunction::Day,
            "TO_DAYS" => PartitionKeyFunction::ToDays,
            other => {
                return Err(DbError::Unsupported(format!(
                    "partition key function {other} is not supported"
                )));
            }
        };
        cursor.expect_lparen("the partition function argument")?;
        let argument = identifier(cursor, "partition function argument")?;
        cursor.expect_rparen("the partition function argument")?;
        PartitionKeyInput {
            column: normalized_column(&argument),
            function: Some(function),
        }
    } else {
        if matches!(cursor.peek(), Some(Token::Period)) {
            return Err(DbError::Unsupported(
                "qualified partition key columns are not supported".into(),
            ));
        }
        PartitionKeyInput {
            column,
            function: None,
        }
    };
    if !cursor.eat_rparen() {
        return Err(DbError::Unsupported(
            "partition key expressions support only a column or YEAR/MONTH/DAY/TO_DAYS extraction"
                .into(),
        ));
    }
    Ok(input)
}

fn parse_time_span(cursor: &mut Cursor<'_>) -> Result<(u32, IntervalUnit), DbError> {
    let count = match cursor.next() {
        Some(Token::Number(text, _)) => text.parse::<u32>().ok().filter(|n| *n > 0),
        _ => None,
    }
    .ok_or_else(|| {
        DbError::Partition("interval and retention counts must be positive integers".into())
    })?;
    let unit = if cursor.eat_word("HOUR") {
        IntervalUnit::Hour
    } else if cursor.eat_word("DAY") {
        IntervalUnit::Day
    } else if cursor.eat_word("MONTH") {
        IntervalUnit::Month
    } else if cursor.eat_word("YEAR") {
        IntervalUnit::Year
    } else {
        return Err(DbError::Syntax("expected HOUR, DAY, MONTH or YEAR".into()));
    };
    Ok((count, unit))
}

fn parse_partition_count(cursor: &mut Cursor<'_>) -> Result<u32, DbError> {
    match cursor.next() {
        Some(Token::Number(text, _)) => text
            .parse::<u32>()
            .ok()
            .filter(|count| *count > 0)
            .ok_or_else(|| {
                DbError::Partition(
                    "invalid number of partitions specified in PARTITIONS clause".into(),
                )
            }),
        _ => Err(DbError::Syntax(
            "PARTITIONS must be followed by a positive integer".into(),
        )),
    }
}

enum PartitionDefinition {
    Range(RangePartition),
    List(ListPartition),
    HashName(String),
}

fn partition_name(cursor: &mut Cursor<'_>) -> Result<String, DbError> {
    let word = identifier(cursor, "partition name")?;
    Ok(word.value)
}

fn parse_partition_definitions(
    cursor: &mut Cursor<'_>,
    method: PartitionMethod,
) -> Result<Vec<PartitionDefinition>, DbError> {
    cursor.expect_lparen("the partition definitions")?;
    let mut definitions = Vec::new();
    let mut names = HashSet::new();
    loop {
        cursor.expect_word("PARTITION")?;
        let name = partition_name(cursor)?;
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(DbError::Partition(format!(
                "duplicate partition name {name}"
            )));
        }
        let definition = match method {
            PartitionMethod::Range | PartitionMethod::RangeColumns => {
                PartitionDefinition::Range(RangePartition {
                    name,
                    upper: parse_range_bounds(cursor)?,
                })
            }
            PartitionMethod::List | PartitionMethod::ListColumns => {
                PartitionDefinition::List(ListPartition {
                    name,
                    values: parse_list_values(cursor)?,
                    default: false,
                })
            }
            PartitionMethod::Hash
            | PartitionMethod::LinearHash
            | PartitionMethod::Key
            | PartitionMethod::LinearKey => {
                if cursor.peek_word("VALUES") {
                    return Err(DbError::Syntax(
                        "HASH and KEY partitions do not have VALUES clauses".into(),
                    ));
                }
                PartitionDefinition::HashName(name)
            }
        };
        definitions.push(definition);
        parse_partition_options(cursor)?;
        if cursor.eat_comma() {
            continue;
        }
        cursor.expect_rparen("the partition definitions")?;
        break;
    }
    Ok(definitions)
}

/// The only partition attribute with a meaning already fixed by this engine:
/// every partition is in the one InnoDB-shaped store. Accepting that spelling
/// lets MySQL's own SHOW CREATE form round-trip without pretending to store
/// independent per-partition engines or comments.
fn parse_partition_options(cursor: &mut Cursor<'_>) -> Result<(), DbError> {
    loop {
        if cursor.at_end() || matches!(cursor.peek(), Some(Token::Comma | Token::RParen)) {
            return Ok(());
        }
        let storage = cursor.eat_word("STORAGE");
        if cursor.eat_word("ENGINE") {
            if matches!(cursor.peek(), Some(Token::Eq)) {
                cursor.pos += 1;
            }
            let value = match cursor.next() {
                Some(Token::Word(word)) => word.value.clone(),
                Some(Token::SingleQuotedString(text)) | Some(Token::DoubleQuotedString(text)) => {
                    text.clone()
                }
                _ => {
                    return Err(DbError::Syntax(
                        "partition ENGINE must name a storage engine".into(),
                    ));
                }
            };
            if !value.eq_ignore_ascii_case("InnoDB") {
                return Err(DbError::Unsupported(format!(
                    "partition engine {value} is not supported"
                )));
            }
            continue;
        }
        if storage {
            return Err(DbError::Syntax(
                "expected ENGINE after STORAGE in partition definition".into(),
            ));
        }
        let shown = cursor
            .peek()
            .map_or("end of statement".to_string(), |token| token.to_string());
        return Err(DbError::Unsupported(format!(
            "partition attribute `{shown}` is not supported"
        )));
    }
}

fn parse_range_bounds(cursor: &mut Cursor<'_>) -> Result<Vec<PartitionRangeBound>, DbError> {
    cursor.expect_word("VALUES")?;
    cursor.expect_word("LESS")?;
    cursor.expect_word("THAN")?;
    if cursor.eat_word("MAXVALUE") {
        return Ok(vec![PartitionRangeBound::MaxValue]);
    }
    cursor.expect_lparen("the range partition bound")?;
    let mut bounds = Vec::new();
    loop {
        if cursor.eat_word("MAXVALUE") {
            bounds.push(PartitionRangeBound::MaxValue);
        } else {
            bounds.push(PartitionRangeBound::Value(parse_literal(cursor)?));
        }
        if cursor.eat_comma() {
            continue;
        }
        cursor.expect_rparen("the range partition bound")?;
        break;
    }
    Ok(bounds)
}

fn parse_list_values(cursor: &mut Cursor<'_>) -> Result<Vec<Vec<Value>>, DbError> {
    cursor.expect_word("VALUES")?;
    cursor.expect_word("IN")?;
    cursor.expect_lparen("the list partition values")?;
    let mut values = Vec::new();
    loop {
        if cursor.eat_lparen() {
            let mut tuple = Vec::new();
            loop {
                tuple.push(parse_literal(cursor)?);
                if cursor.eat_comma() {
                    continue;
                }
                cursor.expect_rparen("a list partition value tuple")?;
                break;
            }
            values.push(tuple);
        } else {
            values.push(vec![parse_literal(cursor)?]);
        }
        if cursor.eat_comma() {
            continue;
        }
        cursor.expect_rparen("the list partition values")?;
        break;
    }
    Ok(values)
}

fn parse_literal(cursor: &mut Cursor<'_>) -> Result<Value, DbError> {
    let negative = if matches!(cursor.peek(), Some(Token::Minus)) {
        cursor.pos += 1;
        true
    } else if matches!(cursor.peek(), Some(Token::Plus)) {
        cursor.pos += 1;
        false
    } else {
        false
    };
    let token = cursor
        .next()
        .ok_or_else(|| DbError::Syntax("missing literal in partition definition".into()))?;
    match token {
        Token::Number(text, _) => number_literal(text, negative),
        Token::SingleQuotedString(text) | Token::DoubleQuotedString(text) if !negative => {
            Ok(Value::Varchar(text.clone()))
        }
        Token::NationalStringLiteral(text) if !negative => Ok(Value::Varchar(text.clone())),
        Token::Word(word) if !negative => {
            let upper = word.value.to_ascii_uppercase();
            match upper.as_str() {
                "NULL" => Ok(Value::Null),
                "TRUE" => Ok(Value::Bool(true)),
                "FALSE" => Ok(Value::Bool(false)),
                "DATE" | "DATETIME" | "TIMESTAMP" => {
                    let text = match cursor.next() {
                        Some(Token::SingleQuotedString(text))
                        | Some(Token::DoubleQuotedString(text)) => text.clone(),
                        _ => {
                            return Err(DbError::Syntax(format!(
                                "{upper} partition literal must be followed by a string"
                            )));
                        }
                    };
                    temporal_literal(&upper, &text)
                }
                _ => Err(DbError::Unsupported(format!(
                    "partition literal `{upper}` is not supported"
                ))),
            }
        }
        Token::Placeholder(_) => Err(DbError::Unsupported(
            "bind parameters are not supported in partition definitions".into(),
        )),
        _ => Err(DbError::Syntax(format!(
            "expected a literal in partition definition, found {token}"
        ))),
    }
}

fn number_literal(text: &str, negative: bool) -> Result<Value, DbError> {
    let text = if negative {
        format!("-{text}")
    } else {
        text.to_string()
    };
    if text.contains(['e', 'E']) {
        let value: f64 = text
            .parse()
            .map_err(|_| DbError::Syntax(format!("`{text}` is no number")))?;
        if !value.is_finite() {
            return Err(DbError::Syntax(format!(
                "numeric partition literal `{text}` is out of range"
            )));
        }
        return Ok(Value::Float64(value));
    }
    if !text.contains('.')
        && let Ok(value) = text.parse::<i64>()
    {
        return Ok(Value::Int64(value));
    }
    let exact = text.trim_end_matches('.');
    match trixdb_core::numeric::parse_exact_decimal(exact) {
        Ok(value) => Ok(Value::Decimal(value)),
        Err(error) => Err(error),
    }
}

fn temporal_literal(kind: &str, text: &str) -> Result<Value, DbError> {
    let incorrect = || {
        DbError::TypeMismatch(format!(
            "incorrect {} partition literal `{text}`",
            if kind == "DATE" { "DATE" } else { "DATETIME" }
        ))
    };
    let parsed = temporal::parse_datetime(text).ok_or_else(incorrect)?;
    if parsed.truncated
        || parsed.fields.is_zero_date()
        || parsed.fields.has_zero_part()
        || parsed.fields.day > temporal::days_in_month(parsed.fields.year, parsed.fields.month)
    {
        return Err(incorrect());
    }
    if kind == "DATE" && parsed.fields.kind != Kind::Date {
        return Err(incorrect());
    }
    Ok(parsed.fields.to_value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::bind::scan_statement;
    use trixdb_ir::mysql::SqlModes;

    fn extracted(sql: &str) -> (Vec<Token>, Option<Partitioning>) {
        let grammar = crate::dialect::mysql::lexical::grammar(SqlModes::DEFAULT);
        let mut scanned = scan_statement(sql, grammar, &crate::dialect::mysql::binds::RULES).unwrap();
        let partitioning = extract_partition_clause(&mut scanned.tokens).unwrap();
        (
            scanned
                .tokens
                .into_iter()
                .map(|token| token.token)
                .collect(),
            partitioning,
        )
    }

    #[test]
    fn extracts_range_columns_after_table_options() {
        let (tokens, partitioning) = extracted(
            "CREATE TABLE t (a INT, b INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 \
             PARTITION BY RANGE COLUMNS(a, b) (PARTITION p0 VALUES LESS THAN (10, 'x'), \
             PARTITION p1 VALUES LESS THAN (MAXVALUE, MAXVALUE))",
        );
        let Some(Partitioning::Fixed {
            method,
            key,
            partitions,
        }) = partitioning
        else {
            panic!("expected fixed range columns partitioning");
        };
        assert_eq!(method, PartitionMethod::RangeColumns);
        assert_eq!(
            key,
            vec![
                PartitionKeyInput {
                    column: "A".into(),
                    function: None,
                },
                PartitionKeyInput {
                    column: "B".into(),
                    function: None,
                },
            ]
        );
        let FixedPartitionDefinitions::Range(partitions) = partitions else {
            panic!("expected range definitions");
        };
        assert_eq!(partitions.len(), 2);
        assert!(matches!(
            partitions[0].upper[1],
            PartitionRangeBound::Value(Value::Varchar(ref text)) if text == "x"
        ));
        assert!(!tokens.iter().any(|token| word_is(token, "PARTITION")));
    }

    #[test]
    fn extracts_temporal_range_key_and_hash_count() {
        let (_, range) = extracted(
            "CREATE TABLE tr (d DATE) PARTITION BY RANGE (TO_DAYS(d)) \
             (PARTITION p0 VALUES LESS THAN (730000))",
        );
        let Some(Partitioning::Fixed { key, .. }) = range else {
            panic!("expected fixed partitioning");
        };
        assert_eq!(key[0].function, Some(PartitionKeyFunction::ToDays));

        let (_, hash) = extracted("CREATE TABLE h (id INT) PARTITION BY HASH(id) PARTITIONS 2");
        let Some(Partitioning::Fixed { partitions, .. }) = hash else {
            panic!("expected fixed partitioning");
        };
        let FixedPartitionDefinitions::Hash(hash) = partitions else {
            panic!("expected hash definitions");
        };
        assert_eq!(hash.partition_count, Some(2));
        assert_eq!(hash.partition_names, None);
    }

    #[test]
    fn hash_without_count_defaults_to_one() {
        let (_, partitioning) = extracted("CREATE TABLE h (id INT) PARTITION BY HASH(id)");
        let Some(Partitioning::Fixed { partitions, .. }) = partitioning else {
            panic!("expected fixed partitioning");
        };
        let FixedPartitionDefinitions::Hash(hash) = partitions else {
            panic!("expected hash definitions");
        };
        assert_eq!(hash.partition_count, Some(1));
    }

    #[test]
    fn list_accepts_null_signed_numbers_strings_and_tuples() {
        let (_, partitioning) = extracted(
            "CREATE TABLE l (a INT, b INT) PARTITION BY LIST COLUMNS(a, b) \
             (PARTITION p0 VALUES IN ((1, -2), (NULL, 3), (4, 'x')))",
        );
        let Some(Partitioning::Fixed { partitions, .. }) = partitioning else {
            panic!("expected fixed partitioning");
        };
        let FixedPartitionDefinitions::List(partitions) = partitions else {
            panic!("expected list definitions");
        };
        assert_eq!(partitions[0].values.len(), 3);
        assert_eq!(partitions[0].values[0][1], Value::Int64(-2));
        assert_eq!(partitions[0].values[1][0], Value::Null);
    }

    #[test]
    fn unsupported_expressions_and_subpartitioning_fail_explicitly() {
        for sql in [
            "CREATE TABLE t (id INT) PARTITION BY RANGE(id + 1) (PARTITION p0 VALUES LESS THAN (10))",
            "CREATE TABLE t (id INT) PARTITION BY HASH(id) SUBPARTITION BY HASH(id)",
        ] {
            let grammar = crate::dialect::mysql::lexical::grammar(SqlModes::DEFAULT);
            let mut scanned = scan_statement(sql, grammar, &crate::dialect::mysql::binds::RULES).unwrap();
            assert!(
                extract_partition_clause(&mut scanned.tokens).is_err(),
                "{sql}"
            );
        }
    }
}
