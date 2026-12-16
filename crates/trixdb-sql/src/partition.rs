//! SQL AST partition-pruning extraction (parser-facing).
//! Pure chrono bucket/naming/retention runtime lives in 	rixdb-rowstore::partition_runtime (T10).

use chrono::{DateTime, Datelike, Months, Utc};
use sqlparser::ast::{
    BinaryOperator, DataType as SqlDataType, Expr, UnaryOperator, Value as SqlValue,
};
use trixdb_core::{DbError, IntervalUnit, PartitionMeta};
use trixdb_ir::CompareOp;
pub use trixdb_rowstore::partition_runtime::*;

/// Extracts safe partition-pruning bounds from a complete WHERE expression.
///
/// Only top-level `AND` conjuncts are considered. `OR` expressions,
/// nonconstant predicates, unrelated columns, and unsupported predicates are
/// ignored. Ignoring a conjunct can only widen the result, never narrow it,
/// so the returned bounds are safe for pruning. Both `column OP literal` and
/// `literal OP column` forms are supported, as is non-negated `BETWEEN`.
pub fn extract_partition_bounds(expr: &Expr, partition_column: &str) -> RangeBounds {
    let comparisons = extract_timestamp_comparisons(expr, partition_column);
    bounds_from_comparisons(&comparisons)
}

/// Extracts safe partition-pruning bounds from already-split top-level WHERE
/// conjuncts.
///
/// Each conjunct is still inspected for nested parentheses and additional
/// top-level `AND` nodes, but `OR` branches are never descended into.
pub fn extract_partition_bounds_from_conjuncts<'a, I>(
    conjuncts: I,
    partition_column: &str,
) -> RangeBounds
where
    I: IntoIterator<Item = &'a Expr>,
{
    let mut comparisons = Vec::new();
    for conjunct in conjuncts {
        collect_comparisons(conjunct, partition_column, &mut comparisons);
    }
    bounds_from_comparisons(&comparisons)
}

/// Best-effort extraction of constant timestamp comparisons from a WHERE AST.
/// The returned operators are normalized so the partition column is always
/// the left-hand side of the comparison.
pub fn extract_timestamp_comparisons(
    expr: &Expr,
    partition_column: &str,
) -> Vec<TimestampComparison> {
    let mut comparisons = Vec::new();
    collect_comparisons(expr, partition_column, &mut comparisons);
    comparisons
}

fn collect_comparisons(
    expr: &Expr,
    partition_column: &str,
    comparisons: &mut Vec<TimestampComparison>,
) {
    match expr {
        Expr::Nested(inner) => collect_comparisons(inner, partition_column, comparisons),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_comparisons(left, partition_column, comparisons);
            collect_comparisons(right, partition_column, comparisons);
        }
        Expr::BinaryOp { left, op, right } => {
            if let Some(comparison) = comparison_from_binary(left, op, right, partition_column) {
                comparisons.push(comparison);
            }
        }
        Expr::Between {
            expr: subject,
            negated: false,
            low,
            high,
        } if is_partition_column(subject, partition_column) => {
            if let Some(low) = constant_timestamp_micros(low) {
                comparisons.push(TimestampComparison::new(CompareOp::GtEq, low));
            }
            if let Some(high) = constant_timestamp_micros(high) {
                comparisons.push(TimestampComparison::new(CompareOp::LtEq, high));
            }
        }
        _ => {}
    }
}

fn comparison_from_binary(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    partition_column: &str,
) -> Option<TimestampComparison> {
    let comparison_op = match op {
        BinaryOperator::Eq => CompareOp::Eq,
        BinaryOperator::Gt => CompareOp::Gt,
        BinaryOperator::GtEq => CompareOp::GtEq,
        BinaryOperator::Lt => CompareOp::Lt,
        BinaryOperator::LtEq => CompareOp::LtEq,
        _ => return None,
    };

    if is_partition_column(left, partition_column) {
        let micros = constant_timestamp_micros(right)?;
        return Some(TimestampComparison::new(comparison_op, micros));
    }
    if is_partition_column(right, partition_column) {
        let micros = constant_timestamp_micros(left)?;
        return Some(TimestampComparison::new(
            comparison_op.flip(),
            micros,
        ));
    }
    None
}

fn is_partition_column(expr: &Expr, partition_column: &str) -> bool {
    match expr {
        Expr::Identifier(ident) => ident_matches(ident, partition_column),
        Expr::CompoundIdentifier(idents) => idents
            .last()
            .is_some_and(|ident| ident_matches(ident, partition_column)),
        Expr::Nested(inner) => is_partition_column(inner, partition_column),
        _ => false,
    }
}

fn ident_matches(ident: &sqlparser::ast::Ident, wanted: &str) -> bool {
    if ident.quote_style.is_some() {
        ident.value == wanted
    } else {
        ident.value.eq_ignore_ascii_case(wanted)
    }
}

fn constant_timestamp_micros(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Nested(inner) => constant_timestamp_micros(inner),
        Expr::Value(value) => sql_value_timestamp_micros(&value.value),
        Expr::TypedString(typed) if is_timestamp_data_type(&typed.data_type) => {
            sql_value_timestamp_micros(&typed.value.value)
        }
        Expr::Cast {
            expr: inner,
            data_type,
            ..
        } if is_timestamp_data_type(data_type) => constant_timestamp_micros(inner),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => numeric_literal_micros(inner)?.checked_neg(),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => numeric_literal_micros(inner),
        _ => None,
    }
}

fn numeric_literal_micros(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Nested(inner) => numeric_literal_micros(inner),
        Expr::Value(value) => match &value.value {
            SqlValue::Number(number, _) => number.parse::<i64>().ok(),
            _ => None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => numeric_literal_micros(inner)?.checked_neg(),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => numeric_literal_micros(inner),
        _ => None,
    }
}

fn sql_value_timestamp_micros(value: &SqlValue) -> Option<i64> {
    match value {
        SqlValue::Number(number, _) => number.parse::<i64>().ok(),
        SqlValue::SingleQuotedString(text)
        | SqlValue::EscapedStringLiteral(text)
        | SqlValue::UnicodeStringLiteral(text)
        | SqlValue::NationalStringLiteral(text) => parse_timestamp_literal_micros(text),
        _ => None,
    }
}

fn is_timestamp_data_type(data_type: &SqlDataType) -> bool {
    matches!(
        data_type,
        SqlDataType::Date
            | SqlDataType::Date32
            | SqlDataType::Datetime(_)
            | SqlDataType::Timestamp(..)
            | SqlDataType::TimestampNtz(_)
    )
}

/// Parses a best-effort SQL date/timestamp literal into UTC microseconds.
///
/// Accepted forms include `YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.ffffff]`, the
/// same forms with a `T` separator, and an optional trailing `Z` or numeric
/// `+HH[:MM]` / `-HH[:MM]` UTC offset. Fractional seconds must be exactly
/// representable at microsecond precision; otherwise `None` is returned.
///
/// This helper intentionally does not implement every database-specific
/// coercion rule. Full type coercion can layer on top of the lower-level
/// [`bounds_from_comparisons`] API.
pub fn parse_timestamp_literal_micros(text: &str) -> Option<i64> {
    let bytes = text.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }

    let mut pos = 0;
    let (year, next) = parse_fixed_digits(bytes, pos, 4)?;
    pos = next;
    pos = consume_byte(bytes, pos, b'-')?;
    let (month, next) = parse_fixed_digits(bytes, pos, 2)?;
    pos = next;
    pos = consume_byte(bytes, pos, b'-')?;
    let (day, next) = parse_fixed_digits(bytes, pos, 2)?;
    pos = next;

    let year = i64::try_from(year).ok()?;
    let month = u32::try_from(month).ok()?;
    let day = u32::try_from(day).ok()?;
    if !valid_date(year, month, day) {
        return None;
    }

    let mut hour = 0_u32;
    let mut minute = 0_u32;
    let mut second = 0_u32;
    let mut fraction_micros = 0_u32;

    if pos < bytes.len() {
        match bytes.get(pos) {
            Some(b'T') | Some(b't') => pos += 1,
            Some(b' ') => {
                pos = skip_ascii_whitespace(bytes, pos);
            }
            _ => return None,
        }

        let (parsed_hour, next) = parse_fixed_digits(bytes, pos, 2)?;
        pos = next;
        pos = consume_byte(bytes, pos, b':')?;
        let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
        pos = next;
        hour = u32::try_from(parsed_hour).ok()?;
        minute = u32::try_from(parsed_minute).ok()?;

        if bytes.get(pos) == Some(&b':') {
            pos += 1;
            let (parsed_second, next) = parse_fixed_digits(bytes, pos, 2)?;
            pos = next;
            second = u32::try_from(parsed_second).ok()?;
        }

        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            let mut digits_seen = 0_usize;
            let mut trailing_nonzero = false;
            while let Some(digit) = bytes.get(pos).and_then(|byte| digit_value(*byte)) {
                digits_seen += 1;
                if digits_seen <= 6 {
                    fraction_micros = fraction_micros * 10 + digit;
                } else if digit != 0 {
                    trailing_nonzero = true;
                }
                pos += 1;
            }
            if digits_seen == 0 || trailing_nonzero {
                return None;
            }
            while digits_seen < 6 {
                fraction_micros *= 10;
                digits_seen += 1;
            }
        }

        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }

    pos = skip_ascii_whitespace(bytes, pos);
    let mut offset_seconds = 0_i64;
    if pos < bytes.len() {
        match bytes.get(pos) {
            Some(b'Z') | Some(b'z') => {
                pos += 1;
                if pos != bytes.len() {
                    return None;
                }
            }
            Some(b'+') | Some(b'-') => {
                let negative = bytes.get(pos) == Some(&b'-');
                pos += 1;
                let (offset_hour, next) = parse_fixed_digits(bytes, pos, 2)?;
                pos = next;
                let mut offset_minute = 0_u64;
                if bytes.get(pos) == Some(&b':') {
                    pos += 1;
                    let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
                    offset_minute = parsed_minute;
                    pos = next;
                } else if bytes.len().saturating_sub(pos) == 2
                    && bytes.get(pos).is_some_and(|byte| byte.is_ascii_digit())
                {
                    let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
                    offset_minute = parsed_minute;
                    pos = next;
                }
                if pos != bytes.len() || offset_hour > 23 || offset_minute > 59 {
                    return None;
                }
                offset_seconds = (i64::try_from(offset_hour).ok()? * 3_600)
                    + i64::try_from(offset_minute).ok()? * 60;
                if negative {
                    offset_seconds = -offset_seconds;
                }
            }
            _ => return None,
        }
    }

    let days = days_from_civil(year, month, day);
    let micros_of_day = i64::from(hour) * MICROS_PER_HOUR
        + i64::from(minute) * MICROS_PER_MINUTE
        + i64::from(second) * MICROS_PER_SECOND
        + i64::from(fraction_micros);
    let local_micros = days
        .checked_mul(MICROS_PER_DAY)?
        .checked_add(micros_of_day)?;
    local_micros.checked_sub(offset_seconds * MICROS_PER_SECOND)
}

fn parse_fixed_digits(bytes: &[u8], pos: usize, len: usize) -> Option<(u64, usize)> {
    if pos.checked_add(len)? > bytes.len() {
        return None;
    }
    let mut value = 0_u64;
    for offset in 0..len {
        let byte = *bytes.get(pos + offset)?;
        let digit = digit_value(byte)?;
        value = value.checked_mul(10)?.checked_add(u64::from(digit))?;
    }
    Some((value, pos + len))
}

fn consume_byte(bytes: &[u8], pos: usize, expected: u8) -> Option<usize> {
    if bytes.get(pos) == Some(&expected) {
        pos.checked_add(1)
    } else {
        None
    }
}

fn digit_value(byte: u8) -> Option<u32> {
    if byte.is_ascii_digit() {
        Some(u32::from(byte - b'0'))
    } else {
        None
    }
}

fn skip_ascii_whitespace(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    pos
}

fn valid_date(year: i64, month: u32, day: u32) -> bool {
    if !(1..=9_999).contains(&year) || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    day <= days_in_month(year, month)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

