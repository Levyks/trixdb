//! MySQL fixed table partitioning: the clause that follows the table options
//! of `CREATE TABLE`.

use std::collections::HashSet;

use trixdb_compiler_port::schema::{
    FixedPartitionDefinitions, HashPartitioning, ListPartition, PartitionKeyInput,
    PartitionRangeBound, Partitioning, RangePartition,
};
use trixdb_core::{DbError, IntervalUnit, PartitionKeyFunction, PartitionMethod, Value};
use trixdb_ir::mysql::temporal::{self, Kind};
use trixdb_syntax::ast::Ident;
use trixdb_syntax::{Kw, Parser, Tk};

/// The `PARTITION BY` clause at the cursor, if one stands there.
pub fn parse(parser: &mut Parser<'_>) -> Result<Option<Partitioning>, DbError> {
    if !parser.are_kw(&[Kw::Partition, Kw::By]) {
        return Ok(None);
    }
    let first = parser.position();
    let partitioning = clause(&mut Cursor { parser })?;
    if parser.tokens()[first..parser.position()]
        .iter()
        .any(|token| token.kind == Tk::Bind)
    {
        return Err(DbError::Unsupported(
            "bind parameters are not supported in a partition clause".into(),
        ));
    }
    Ok(Some(partitioning))
}

/// The shared cursor with the diagnostics of this clause.
struct Cursor<'p, 'a> {
    parser: &'p mut Parser<'a>,
}

impl Cursor<'_, '_> {
    fn at(&self, kind: Tk) -> bool {
        self.parser.kind() == kind
    }

    fn peek_word(&self, wanted: &str) -> bool {
        self.parser.is_word(wanted)
    }

    fn eat_word(&mut self, wanted: &str) -> bool {
        self.parser.eat_word(wanted)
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
        self.parser.eat(Tk::LParen)
    }

    fn expect_lparen(&mut self, what: &str) -> Result<(), DbError> {
        if self.eat_lparen() {
            Ok(())
        } else {
            Err(DbError::Syntax(format!("expected `(` before {what}")))
        }
    }

    fn eat_rparen(&mut self) -> bool {
        self.parser.eat(Tk::RParen)
    }

    fn expect_rparen(&mut self, what: &str) -> Result<(), DbError> {
        if self.eat_rparen() {
            Ok(())
        } else {
            Err(DbError::Syntax(format!("expected `)` after {what}")))
        }
    }

    fn eat_comma(&mut self) -> bool {
        self.parser.eat(Tk::Comma)
    }

    /// The digits at the cursor.
    fn number(&mut self) -> Option<&str> {
        let token = self.parser.peek();
        (token.kind == Tk::Number).then(|| {
            self.parser.advance();
            self.parser.text(token)
        })
    }
}

fn clause(cursor: &mut Cursor<'_, '_>) -> Result<Partitioning, DbError> {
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
            vec![parse_key_expression(cursor)?],
        )
    } else if cursor.eat_word("KEY") {
        if cursor.peek_word("ALGORITHM") {
            return Err(DbError::Unsupported(
                "KEY partitioning ALGORITHM is not supported".into(),
            ));
        }
        let key = if cursor.at(Tk::LParen) {
            parse_column_list(cursor, true)?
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
                parse_column_list(cursor, false)?,
            )
        } else {
            (
                PartitionMethod::Range,
                vec![parse_key_expression(cursor)?],
            )
        }
    } else if cursor.eat_word("LIST") {
        if cursor.eat_word("COLUMNS") {
            (
                PartitionMethod::ListColumns,
                parse_column_list(cursor, false)?,
            )
        } else {
            (
                PartitionMethod::List,
                vec![parse_key_expression(cursor)?],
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
        let (interval_count, interval_unit) = parse_time_span(cursor)?;
        let retention = if cursor.eat_word("RETENTION") {
            let (count, unit) = parse_time_span(cursor)?;
            Some((unit, count))
        } else {
            None
        };
        return Ok(Partitioning::Interval {
            column: key[0].column.clone(),
            interval_count,
            interval_unit,
            retention,
            initial: Vec::new(),
        });
    }

    let partition_count = if cursor.eat_word("PARTITIONS") {
        Some(parse_partition_count(cursor)?)
    } else {
        None
    };
    if cursor.peek_word("SUBPARTITION") || cursor.peek_word("SUBPARTITIONS") {
        return Err(DbError::Unsupported(
            "MySQL subpartitioning is not supported".into(),
        ));
    }
    let definitions = if cursor.at(Tk::LParen) {
        Some(parse_partition_definitions(cursor, method)?)
    } else {
        None
    };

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

    Ok(Partitioning::Fixed {
        method,
        key,
        partitions,
    })
}

fn normalized_column(name: &Ident) -> String {
    name.value.to_uppercase()
}

fn identifier(cursor: &mut Cursor<'_, '_>, what: &str) -> Result<Ident, DbError> {
    if !matches!(cursor.parser.kind(), Tk::Word | Tk::QuotedName) {
        return Err(DbError::Syntax(format!(
            "{what} must be an identifier in partition clause"
        )));
    }
    cursor.parser.parse_ident()
}

fn parse_column_list(
    cursor: &mut Cursor<'_, '_>,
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

fn parse_key_expression(cursor: &mut Cursor<'_, '_>) -> Result<PartitionKeyInput, DbError> {
    cursor.expect_lparen("the partitioning expression")?;
    let word = identifier(cursor, "partition key column")?;
    let column = normalized_column(&word);
    let input = if cursor.at(Tk::LParen) {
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
        if cursor.at(Tk::Period) {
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

fn parse_time_span(cursor: &mut Cursor<'_, '_>) -> Result<(u32, IntervalUnit), DbError> {
    let count = cursor
        .number()
        .and_then(|text| text.parse::<u32>().ok())
        .filter(|n| *n > 0)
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

fn parse_partition_count(cursor: &mut Cursor<'_, '_>) -> Result<u32, DbError> {
    match cursor.number() {
        Some(text) => text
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

fn partition_name(cursor: &mut Cursor<'_, '_>) -> Result<String, DbError> {
    let word = identifier(cursor, "partition name")?;
    Ok(word.value.into())
}

fn parse_partition_definitions(
    cursor: &mut Cursor<'_, '_>,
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
fn parse_partition_options(cursor: &mut Cursor<'_, '_>) -> Result<(), DbError> {
    loop {
        if matches!(
            cursor.parser.kind(),
            Tk::End | Tk::Semicolon | Tk::Comma | Tk::RParen
        ) {
            return Ok(());
        }
        let storage = cursor.eat_word("STORAGE");
        if cursor.eat_word("ENGINE") {
            let _ = cursor.parser.eat(Tk::Eq);
            let value = match cursor.parser.kind() {
                Tk::Word | Tk::QuotedName => cursor.parser.parse_ident()?.value,
                Tk::String => cursor.parser.parse_string()?,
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
        let shown = cursor.parser.text(cursor.parser.peek());
        return Err(DbError::Unsupported(format!(
            "partition attribute `{shown}` is not supported"
        )));
    }
}

fn parse_range_bounds(cursor: &mut Cursor<'_, '_>) -> Result<Vec<PartitionRangeBound>, DbError> {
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

fn parse_list_values(cursor: &mut Cursor<'_, '_>) -> Result<Vec<Vec<Value>>, DbError> {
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

fn parse_literal(cursor: &mut Cursor<'_, '_>) -> Result<Value, DbError> {
    let negative = cursor.parser.eat(Tk::Minus);
    let _ = !negative && cursor.parser.eat(Tk::Plus);
    let token = cursor.parser.peek();
    let text = cursor.parser.text(token);
    match token.kind {
        Tk::End => Err(DbError::Syntax(
            "missing literal in partition definition".into(),
        )),
        Tk::Number => {
            cursor.parser.advance();
            number_literal(text, negative)
        }
        Tk::String | Tk::National if !negative => {
            Ok(Value::Varchar(cursor.parser.parse_string()?.into()))
        }
        Tk::Word if !negative => {
            cursor.parser.advance();
            let upper = text.to_ascii_uppercase();
            match upper.as_str() {
                "NULL" => Ok(Value::Null),
                "TRUE" => Ok(Value::Bool(true)),
                "FALSE" => Ok(Value::Bool(false)),
                "DATE" | "DATETIME" | "TIMESTAMP" => {
                    if !cursor.at(Tk::String) {
                        return Err(DbError::Syntax(format!(
                            "{upper} partition literal must be followed by a string"
                        )));
                    }
                    temporal_literal(&upper, &cursor.parser.parse_string()?)
                }
                _ => Err(DbError::Unsupported(format!(
                    "partition literal `{upper}` is not supported"
                ))),
            }
        }
        Tk::Bind => Err(DbError::Unsupported(
            "bind parameters are not supported in partition definitions".into(),
        )),
        _ => Err(DbError::Syntax(format!(
            "expected a literal in partition definition, found {text}"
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
    use trixdb_ir::mysql::SqlModes;

    fn clause_of(sql: &str) -> Result<Option<Partitioning>, DbError> {
        crate::dialect::mysql::statement::parse(sql, SqlModes::DEFAULT)
            .map(|parsed| parsed.partition_clause)
    }

    #[test]
    fn extracts_range_columns_after_table_options() {
        let partitioning = clause_of(
            "CREATE TABLE t (a INT, b INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 \
             PARTITION BY RANGE COLUMNS(a, b) (PARTITION p0 VALUES LESS THAN (10, 'x'), \
             PARTITION p1 VALUES LESS THAN (MAXVALUE, MAXVALUE))",
        ).unwrap();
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
    }

    #[test]
    fn extracts_temporal_range_key_and_hash_count() {
        let range = clause_of(
            "CREATE TABLE tr (d DATE) PARTITION BY RANGE (TO_DAYS(d)) \
             (PARTITION p0 VALUES LESS THAN (730000))",
        ).unwrap();
        let Some(Partitioning::Fixed { key, .. }) = range else {
            panic!("expected fixed partitioning");
        };
        assert_eq!(key[0].function, Some(PartitionKeyFunction::ToDays));

        let hash = clause_of("CREATE TABLE h (id INT) PARTITION BY HASH(id) PARTITIONS 2").unwrap();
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
        let partitioning = clause_of("CREATE TABLE h (id INT) PARTITION BY HASH(id)").unwrap();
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
        let partitioning = clause_of(
            "CREATE TABLE l (a INT, b INT) PARTITION BY LIST COLUMNS(a, b) \
             (PARTITION p0 VALUES IN ((1, -2), (NULL, 3), (4, 'x')))",
        ).unwrap();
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
            assert!(clause_of(sql).is_err(), "{sql}");
        }
    }
}
