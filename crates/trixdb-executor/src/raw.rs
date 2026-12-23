//! Predicates decided on the stored bytes of a row, before it is decoded.

use std::cmp::Ordering;

use trixdb_core::{CollationId, DataType, DbError, Decimal, Domain, Value};
use trixdb_ir::CompareOp;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprList, ExprRef};
use trixdb_storage::row_codec::{RawCol, RawRow};

/// What the stored bytes say about a predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawTruth {
    True,
    /// False or unknown: either way the row is not selected.
    NotTrue,
    /// The bytes do not decide it; the predicate runs on the decoded row.
    Undecided,
}

/// Whether a column of `data_type` is compared with `value` by
/// [`compare_raw`], and not by the conversion rules of unlike types.
pub fn compares_raw(data_type: &DataType, value: &Value) -> bool {
    match value {
        Value::Int64(_) | Value::Decimal(_) => {
            matches!(data_type, DataType::Int64 | DataType::Decimal { .. })
        }
        Value::Timestamp(_) => matches!(data_type, DataType::Timestamp { .. } | DataType::Date),
        Value::Varchar(_) => matches!(data_type, DataType::Varchar { .. } | DataType::Text(_)),
        Value::Bool(_) => matches!(data_type, DataType::Bool),
        Value::Float64(value) => matches!(data_type, DataType::Float64) && value.is_finite(),
        _ => false,
    }
}

/// Order the stored column `at` against `value`, which [`compares_raw`]
/// accepted for the column's type.
#[inline]
pub fn compare_raw(
    row: &RawRow<'_>,
    at: usize,
    value: &Value,
) -> Result<RawCol<Ordering>, DbError> {
    fn ordered<T>(
        column: RawCol<T>,
        order: impl FnOnce(T) -> Option<Ordering>,
    ) -> RawCol<Ordering> {
        match column {
            RawCol::Null => RawCol::Null,
            RawCol::Value(value) => order(value).map_or(RawCol::Fallback, RawCol::Value),
            RawCol::Fallback => RawCol::Fallback,
        }
    }
    Ok(match value {
        Value::Int64(value) => match row.col_i64(at)? {
            RawCol::Fallback => ordered(row.col_decimal(at)?, |stored| {
                Some(stored.cmp(&Decimal::from(*value)))
            }),
            stored => ordered(stored, |stored| Some(stored.cmp(value))),
        },
        Value::Decimal(value) => match row.col_i64(at)? {
            RawCol::Fallback => ordered(row.col_decimal(at)?, |stored| Some(stored.cmp(value))),
            stored => ordered(stored, |stored| Some(Decimal::from(stored).cmp(value))),
        },
        Value::Timestamp(value) => {
            ordered(row.col_timestamp(at)?, |stored| Some(stored.cmp(value)))
        }
        Value::Varchar(value) => {
            ordered(row.col_str(at)?, |stored| Some(stored.cmp(value.as_str())))
        }
        Value::Bool(value) => ordered(row.col_bool(at)?, |stored| Some(stored.cmp(value))),
        Value::Float64(value) => ordered(row.col_f64(at)?, |stored| stored.partial_cmp(value)),
        _ => RawCol::Fallback,
    })
}

#[derive(Debug, Clone)]
enum RawTest {
    Never,
    IsNull {
        column: usize,
        negated: bool,
    },
    Compare {
        column: usize,
        op: CompareOp,
        value: Value,
    },
    /// `IN` a list of integers, sorted.
    InIntegers {
        column: usize,
        values: Vec<i64>,
        /// The list has a NULL, so a row that matches nothing is unknown.
        has_null: bool,
        negated: bool,
    },
    /// `IN` a list of texts, as the sorted keys the column's collation equates
    /// them by.
    InTexts {
        column: usize,
        collation: CollationId,
        keys: Vec<Vec<u8>>,
        has_null: bool,
        negated: bool,
    },
    Like {
        column: usize,
        pattern: String,
        escape: Option<char>,
        negated: bool,
    },
}

/// The leading conjuncts of a predicate that stored bytes decide.
#[derive(Debug, Clone)]
pub(crate) struct RawFilter {
    tests: Vec<RawTest>,
    /// Whether the tests are the entire predicate.
    whole: bool,
}

impl RawFilter {
    /// `None` when not even the first conjunct can be decided. Conjuncts past
    /// the first unsupported one are left out: that one may raise an error,
    /// and does so before the ones after it are looked at.
    pub(crate) fn compile(predicate: &BoundExpr) -> Option<Self> {
        let mut tests = Vec::new();
        let whole = collect(predicate.as_ref(), &mut tests);
        (!tests.is_empty()).then_some(Self { tests, whole })
    }

    #[inline]
    pub(crate) fn test(&self, row: &RawRow<'_>) -> Result<RawTruth, DbError> {
        for test in &self.tests {
            match test.holds(row)? {
                Some(true) => {}
                Some(false) => return Ok(RawTruth::NotTrue),
                None => return Ok(RawTruth::Undecided),
            }
        }
        Ok(if self.whole {
            RawTruth::True
        } else {
            RawTruth::Undecided
        })
    }
}

impl RawTest {
    #[inline]
    fn holds(&self, row: &RawRow<'_>) -> Result<Option<bool>, DbError> {
        Ok(match self {
            Self::Never => Some(false),
            Self::IsNull { column, negated } => Some(row.col_is_null(*column)? != *negated),
            Self::Compare { column, op, value } => match compare_raw(row, *column, value)? {
                RawCol::Null => Some(false),
                RawCol::Value(ordering) => Some(op.holds(ordering)),
                RawCol::Fallback => None,
            },
            Self::InIntegers {
                column,
                values,
                has_null,
                negated,
            } => match row.col_i64(*column)? {
                RawCol::Null => Some(false),
                RawCol::Value(value) => {
                    let found = values.binary_search(&value).is_ok();
                    Some(found != *negated && (found || !has_null))
                }
                RawCol::Fallback => None,
            },
            Self::InTexts {
                column,
                collation,
                keys,
                has_null,
                negated,
            } => match row.col_str(*column)? {
                RawCol::Null => Some(false),
                RawCol::Value(text) => {
                    let key = collation.group_key(text);
                    let found = keys
                        .binary_search_by(|known| known.as_slice().cmp(key.as_ref()))
                        .is_ok();
                    Some(found != *negated && (found || !has_null))
                }
                RawCol::Fallback => None,
            },
            Self::Like {
                column,
                pattern,
                escape,
                negated,
            } => match row.col_str(*column)? {
                RawCol::Null => Some(false),
                RawCol::Value(text) => {
                    Some(trixdb_ir::like::like(text, pattern, *escape) != *negated)
                }
                RawCol::Fallback => None,
            },
        })
    }
}

/// Add the conjuncts of `expr` in order; `false` once one cannot be added.
fn collect(expr: ExprRef<'_>, out: &mut Vec<RawTest>) -> bool {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: trixdb_ir::BinaryOp::And,
            right,
        } => collect(left, out) && collect(right, out),
        ExprKind::Binary { left, op, right } => {
            let Some(op) = op.comparison() else {
                return false;
            };
            compare(left, op, right, out) || compare(right, op.flip(), left, out)
        }
        ExprKind::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            let known = out.len();
            let added = compare(expr, CompareOp::GtEq, low, out)
                && compare(expr, CompareOp::LtEq, high, out);
            if !added {
                out.truncate(known);
            }
            added
        }
        ExprKind::IsNull { expr, negated } => {
            let Some((column, _)) = column(expr) else {
                return false;
            };
            out.push(RawTest::IsNull {
                column,
                negated: *negated,
            });
            true
        }
        ExprKind::InList {
            expr,
            list,
            negated,
        } => {
            let Some((column, data_type)) = column(expr) else {
                return false;
            };
            if !matches!(data_type, DataType::Int64 | DataType::Decimal { .. }) {
                let Some(test) = in_texts(column, data_type, list, *negated) else {
                    return false;
                };
                out.push(test);
                return true;
            }
            let mut values = Vec::with_capacity(list.len());
            let mut has_null = false;
            for item in list {
                match item.node() {
                    ExprKind::Literal(Value::Int64(value)) => values.push(*value),
                    ExprKind::Literal(Value::Null) => has_null = true,
                    _ => return false,
                }
            }
            values.sort_unstable();
            out.push(RawTest::InIntegers {
                column,
                values,
                has_null,
                negated: *negated,
            });
            true
        }
        ExprKind::Like {
            expr,
            negated,
            pattern,
            case_insensitive: false,
            escape_char,
        } => {
            let (
                Some((column, DataType::Varchar { .. } | DataType::Text(_))),
                ExprKind::Literal(pattern),
            ) = (column(expr), pattern.node())
            else {
                return false;
            };
            match pattern {
                Value::Null => out.push(RawTest::Never),
                Value::Varchar(pattern) => out.push(RawTest::Like {
                    column,
                    pattern: pattern.clone(),
                    escape: *escape_char,
                    negated: *negated,
                }),
                _ => return false,
            }
            true
        }
        _ => false,
    }
}

/// The test of a text column against a list of texts and NULLs.
fn in_texts(
    column: usize,
    data_type: &DataType,
    list: ExprList<'_>,
    negated: bool,
) -> Option<RawTest> {
    if matches!(data_type, DataType::Enum { .. } | DataType::Set { .. }) {
        return None;
    }
    let Ok(Domain::Text { collation, .. }) = Domain::from_data_type(data_type) else {
        return None;
    };
    let mut keys = Vec::with_capacity(list.len());
    let mut has_null = false;
    for item in list {
        match item.typed_bind().unwrap_or(item).node() {
            ExprKind::Literal(Value::Varchar(text)) => {
                keys.push(collation.group_key(text).into_owned());
            }
            ExprKind::Literal(Value::Null) => has_null = true,
            _ => return None,
        }
    }
    keys.sort_unstable();
    Some(RawTest::InTexts {
        column,
        collation,
        keys,
        has_null,
        negated,
    })
}

fn column<'a>(expr: ExprRef<'a>) -> Option<(usize, &'a DataType)> {
    match expr.node() {
        ExprKind::Column {
            index, data_type, ..
        } => Some((*index, data_type)),
        _ => None,
    }
}

fn compare(left: ExprRef<'_>, op: CompareOp, right: ExprRef<'_>, out: &mut Vec<RawTest>) -> bool {
    let (Some((column, data_type)), ExprKind::Literal(value)) = (column(left), right.node()) else {
        return false;
    };
    if value.is_null() {
        out.push(RawTest::Never);
        return true;
    }
    if !compares_raw(data_type, value) {
        return false;
    }
    out.push(RawTest::Compare {
        column,
        op,
        value: value.clone(),
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::{Row, TextKind, TextType};
    use trixdb_ir::BinaryOp;
    use trixdb_storage::row_codec;

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse().unwrap())
    }

    fn text(value: &str) -> Value {
        Value::Varchar(value.into())
    }

    fn column(at: usize, data_type: &DataType) -> BoundExpr {
        BoundExpr::column(at, data_type.clone(), "C".into())
    }

    fn check(predicate: &BoundExpr, row: &Row) -> RawTruth {
        let bytes = row_codec::encode_row(&row.values).unwrap();
        let raw = RawRow::parse(&bytes).unwrap();
        RawFilter::compile(predicate).unwrap().test(&raw).unwrap()
    }

    /// Whatever the bytes decide is what the predicate says of the row.
    #[test]
    fn stored_bytes_and_decoded_rows_agree() {
        let numbers = vec![
            Value::Null,
            Value::Int64(0),
            Value::Int64(-7),
            Value::Int64(i64::MAX),
            Value::Int64(i64::MIN),
            decimal("7.0"),
            decimal("7.25"),
            decimal("-0.001"),
            decimal("9223372036854775808"),
            decimal("123456789012345678901234567890.5"),
        ];
        let texts = vec![
            Value::Null,
            text("a"),
            text("a%b"),
            text("abc"),
            text("ação"),
            text("%"),
        ];
        let families = [
            (DataType::Int64, numbers[..5].to_vec(), numbers.clone()),
            (DataType::number(), numbers.clone(), numbers.clone()),
            (
                DataType::Varchar { max_len: None },
                texts.clone(),
                texts.clone(),
            ),
            (
                DataType::Text(TextType::new(TextKind::Char, Some(8), false)),
                texts.clone(),
                texts.clone(),
            ),
            (
                DataType::Collated {
                    max_len: Some(8),
                    collation: CollationId::UTF8MB4_0900_AI_CI,
                },
                texts.clone(),
                vec![],
            ),
            (
                DataType::Bool,
                vec![Value::Null, Value::Bool(false), Value::Bool(true)],
                vec![Value::Null, Value::Bool(true)],
            ),
            (
                DataType::Float64,
                [-1.5, -0.0, 0.0, 1e300].map(Value::Float64).to_vec(),
                [0.0, 2.0].map(Value::Float64).to_vec(),
            ),
            (
                DataType::Date,
                vec![Value::Null, Value::Timestamp(-1), Value::Timestamp(5)],
                vec![Value::Null, Value::Timestamp(5)],
            ),
        ];
        let mut decided = 0;
        for (data_type, stored, literals) in &families {
            let mut predicates = Vec::new();
            for negated in [false, true] {
                predicates.push(BoundExpr::is_null(column(1, data_type), negated));
                for literal in literals {
                    if matches!(literal, Value::Varchar(_) | Value::Null)
                        && matches!(data_type, DataType::Varchar { .. } | DataType::Text(_))
                    {
                        for escape in [None, Some('%')] {
                            predicates.push(BoundExpr::like(
                                column(1, data_type),
                                negated,
                                BoundExpr::literal(literal.clone()),
                                false,
                                escape,
                            ));
                        }
                    }
                }
            }
            for literal in literals {
                let literal = BoundExpr::literal(literal.clone());
                for op in [
                    BinaryOp::Eq,
                    BinaryOp::NotEq,
                    BinaryOp::Lt,
                    BinaryOp::LtEq,
                    BinaryOp::Gt,
                    BinaryOp::GtEq,
                ] {
                    predicates.push(BoundExpr::binary(column(1, data_type), op, literal.clone()));
                    predicates.push(BoundExpr::binary(literal.clone(), op, column(1, data_type)));
                }
                for high in literals {
                    predicates.push(BoundExpr::between(
                        column(1, data_type),
                        false,
                        literal.clone(),
                        BoundExpr::literal(high.clone()),
                    ));
                }
            }
            if matches!(data_type, DataType::Int64 | DataType::Decimal { .. }) {
                for list in [
                    vec![Value::Int64(7), Value::Int64(-7), Value::Int64(0)],
                    vec![Value::Int64(i64::MAX), Value::Null],
                    vec![Value::Null],
                ] {
                    for negated in [false, true] {
                        let list = list.iter().cloned().map(BoundExpr::literal).collect();
                        predicates.push(BoundExpr::in_list(column(1, data_type), list, negated));
                    }
                }
            }
            if matches!(
                data_type,
                DataType::Varchar { .. } | DataType::Text(_) | DataType::Collated { .. }
            ) {
                for list in [
                    vec![text("abc"), text("A%B"), text("a "), text("zz")],
                    vec![text("AÇÃO"), Value::Null],
                    vec![Value::Null],
                ] {
                    for negated in [false, true] {
                        let list = list.iter().cloned().map(BoundExpr::literal).collect();
                        predicates.push(BoundExpr::in_list(column(1, data_type), list, negated));
                    }
                }
            }
            for value in stored {
                let row = Row::new(vec![text("before"), value.clone(), Value::Int64(1)]);
                for predicate in &predicates {
                    let expected = predicate.eval(&row).unwrap().truthy() == Some(true);
                    match check(predicate, &row) {
                        RawTruth::Undecided => {}
                        truth => {
                            decided += 1;
                            assert_eq!(truth == RawTruth::True, expected, "{predicate:?} {row:?}");
                        }
                    }
                }
            }
        }
        assert!(decided > 1000, "{decided}");
    }

    /// Conjuncts are decided from the left, up to the first the bytes cannot
    /// decide, and passing them leaves the rest to be evaluated.
    #[test]
    fn unsupported_conjuncts_are_left_to_the_predicate() {
        let id = || column(0, &DataType::Int64);
        let compare = |op, value| BoundExpr::binary(id(), op, BoundExpr::literal(value));
        let supported = compare(BinaryOp::Gt, Value::Int64(5));
        let other = BoundExpr::binary(id(), BinaryOp::Eq, id());
        let row = |value| Row::new(vec![Value::Int64(value)]);

        let first = BoundExpr::binary(supported.clone(), BinaryOp::And, other.clone());
        assert_eq!(check(&first, &row(5)), RawTruth::NotTrue);
        assert_eq!(check(&first, &row(6)), RawTruth::Undecided);

        let last = BoundExpr::binary(other, BinaryOp::And, supported);
        assert!(RawFilter::compile(&last).is_none());
    }
}
