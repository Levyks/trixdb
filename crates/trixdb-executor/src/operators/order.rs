//! In-memory ordering of rows by their sort keys.

use std::cmp::Ordering;

use trixdb_core::{DbError, Domain, Row, Value};
use trixdb_ir::expr::SortKey;

use super::compare_keys_for_sort;
use crate::volcano::VolcanoExpr;

/// Which way one key sorts.
#[derive(Clone, Copy)]
pub(crate) struct Direction {
    pub(crate) desc: bool,
    pub(crate) nulls_first: bool,
}

/// The sort keys of `rows`: read where they are when each is a column, and
/// evaluated ahead, once per row, otherwise.
pub(crate) struct RowKeys<'a> {
    rows: &'a [Row],
    columns: Vec<usize>,
    computed: Option<Vec<Value>>,
}

impl<'a> RowKeys<'a> {
    pub(crate) fn new<E: VolcanoExpr>(rows: &'a [Row], keys: &[&E]) -> Result<Self, DbError> {
        if u32::try_from(rows.len()).is_err() {
            return Err(DbError::ResourceExceeded(
                "sort of more than 2^32 rows".into(),
            ));
        }
        let columns: Option<Vec<usize>> = keys.iter().map(|key| key.column_index()).collect();
        if let Some(columns) = columns {
            let width = columns.iter().max().map_or(0, |last| last + 1);
            if rows.iter().any(|row| row.values.len() < width) {
                return Err(DbError::Internal(format!(
                    "sort key column {} out of bounds",
                    width - 1
                )));
            }
            return Ok(Self {
                rows,
                columns,
                computed: None,
            });
        }
        let mut values = Vec::with_capacity(rows.len() * keys.len());
        for row in rows {
            for key in keys {
                values.push(key.eval_row(row)?);
            }
        }
        Ok(Self {
            rows,
            columns: (0..keys.len()).collect(),
            computed: Some(values),
        })
    }

    pub(crate) fn value(&self, row: u32, position: usize) -> &Value {
        let row = row as usize;
        match &self.computed {
            Some(values) => &values[row * self.columns.len() + position],
            None => &self.rows[row].values[self.columns[position]],
        }
    }
}

/// One row's place in the order: its first keys as words that order as the
/// keys do, each led by where NULL goes. Most comparisons end here, without
/// touching the rows.
struct Item<const WORDS: usize> {
    words: [u64; WORDS],
    classes: [u8; WORDS],
    row: u32,
}

/// The rows in the order of their keys; those with equal keys keep the order
/// they are in.
pub(crate) fn sorted_order(
    keys: &RowKeys<'_>,
    directions: &[Direction],
    domains: &[Option<Domain>],
) -> Vec<u32> {
    match directions.len() {
        0 => (0..keys.rows.len() as u32).collect(),
        1 => order_by_words::<1>(keys, directions, domains),
        _ => order_by_words::<2>(keys, directions, domains),
    }
}

fn order_by_words<const WORDS: usize>(
    keys: &RowKeys<'_>,
    directions: &[Direction],
    domains: &[Option<Domain>],
) -> Vec<u32> {
    let mut items: Vec<Item<WORDS>> = (0..keys.rows.len() as u32)
        .map(|row| Item {
            words: [0; WORDS],
            classes: [0; WORDS],
            row,
        })
        .collect();
    // Whether the words of a key decide it by themselves.
    let mut whole = [true; WORDS];
    let mut scratch = Vec::new();
    for position in 0..WORDS {
        let direction = directions[position];
        for at in 0..items.len() {
            let key = keys.value(items[at].row, position);
            let (class, word) = if key.is_null() {
                (if direction.nulls_first { 0 } else { 2 }, 0)
            } else {
                let Some((word, exact)) = domains[position]
                    .as_ref()
                    .and_then(|domain| leading_word(domain, key, &mut scratch))
                else {
                    // The domain does not order this value itself, so no word
                    // stands for any of them.
                    for item in &mut items {
                        item.words[position] = 0;
                        item.classes[position] = 0;
                    }
                    whole[position] = false;
                    break;
                };
                whole[position] &= exact;
                (1, if direction.desc { !word } else { word })
            };
            items[at].words[position] = word;
            items[at].classes[position] = class;
        }
    }
    items.sort_unstable_by(|a, b| {
        for position in 0..directions.len() {
            if position < WORDS {
                let ordering = (a.classes[position], a.words[position])
                    .cmp(&(b.classes[position], b.words[position]));
                if ordering.is_ne() {
                    return ordering;
                }
                if whole[position] {
                    continue;
                }
            }
            let ordering = compare_keys_for_sort(
                domains[position].as_ref(),
                keys.value(a.row, position),
                keys.value(b.row, position),
                directions[position].desc,
                directions[position].nulls_first,
            );
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        a.row.cmp(&b.row)
    });
    items.into_iter().map(|item| item.row).collect()
}

/// Sort `rows` by `keys`; rows with equal keys keep their arrival order.
///
/// Keys are evaluated once per row. An expression that fails fails the sort.
pub(crate) fn sort_rows(
    rows: &mut Vec<Row>,
    keys: &[SortKey],
    domains: &[Option<Domain>],
) -> Result<(), DbError> {
    if keys.is_empty() || rows.len() < 2 {
        return Ok(());
    }
    let exprs: Vec<_> = keys.iter().map(|key| &key.expr).collect();
    let directions: Vec<_> = keys
        .iter()
        .map(|key| Direction {
            desc: key.desc,
            nulls_first: key.nulls_first,
        })
        .collect();
    let order = sorted_order(&RowKeys::new(rows, &exprs)?, &directions, domains);
    *rows = order
        .into_iter()
        .map(|row| Row::new(std::mem::take(&mut rows[row as usize].values)))
        .collect();
    Ok(())
}

/// A word that orders as `value` does in `domain`, and whether equal words
/// mean equal values. `None` for a value the domain does not order itself.
fn leading_word(domain: &Domain, value: &Value, scratch: &mut Vec<u8>) -> Option<(u64, bool)> {
    let signed = |value: i64| value as u64 ^ (1 << 63);
    match (domain, value) {
        (
            Domain::Signed { .. }
            | Domain::Year { .. }
            | Domain::Decimal { .. }
            | Domain::Unsigned { .. },
            Value::Int64(value),
        ) => Some((signed(*value), true)),
        (Domain::Decimal { .. } | Domain::Unsigned { .. }, Value::Decimal(value)) => {
            Some(match value.to_i64() {
                Some(value) => (signed(value), true),
                None => match value.floor().to_i64() {
                    Some(value) => (signed(value), false),
                    None if value.is_sign_negative() => (0, false),
                    None => (u64::MAX, false),
                },
            })
        }
        (Domain::BinaryFloat { .. }, Value::Float64(value)) if !value.is_nan() => {
            let bits = if *value == 0.0 { 0 } else { value.to_bits() };
            let word = if bits >> 63 == 1 {
                !bits
            } else {
                bits | 1 << 63
            };
            Some((word, true))
        }
        (Domain::Text { collation, .. }, Value::Varchar(text)) => {
            let bytes = if collation.key_is_text() {
                text.as_bytes()
            } else {
                scratch.clear();
                collation.group_key_into(text, scratch);
                scratch
            };
            let size = bytes.len().min(8);
            let mut word = [0; 8];
            word[..size].copy_from_slice(&bytes[..size]);
            Some((u64::from_be_bytes(word), false))
        }
        (
            Domain::DateTime { .. } | Domain::CalendarDate,
            Value::Timestamp(value)
            | Value::TimestampTz {
                utc_micros: value, ..
            },
        ) => Some((signed(*value), true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operators::{compare_rows_for_sort, sort_domain};
    use trixdb_core::{CollationId, DataType};
    use trixdb_ir::expr::BoundExpr;

    /// Every pair of `values`, sorted by one key each way, against a sort that
    /// compares the values themselves.
    fn check(data_type: DataType, values: Vec<Value>) {
        let domain = vec![sort_domain(&data_type), sort_domain(&DataType::Int64)];
        for (desc, nulls_first) in [(false, false), (false, true), (true, false), (true, true)] {
            let keys = [
                SortKey {
                    expr: BoundExpr::column(0, data_type.clone(), String::new()),
                    desc,
                    nulls_first,
                },
                SortKey {
                    expr: BoundExpr::column(1, DataType::Int64, String::new()),
                    desc: false,
                    nulls_first: false,
                },
            ];
            let mut rows: Vec<Row> = (0..values.len() * 3)
                .map(|at| {
                    Row::new(vec![
                        values[at * 7 % values.len()].clone(),
                        Value::Int64((at % 2) as i64),
                        Value::Int64(at as i64),
                    ])
                })
                .collect();
            let mut expected = rows.clone();
            expected.sort_by(|a, b| compare_rows_for_sort(a, b, &keys, &domain).unwrap());
            sort_rows(&mut rows, &keys, &domain).unwrap();
            // By arrival number: a NaN does not equal itself.
            let arrivals = |rows: &[Row]| -> Vec<Value> {
                rows.iter().map(|row| row.values[2].clone()).collect()
            };
            assert_eq!(
                arrivals(&rows),
                arrivals(&expected),
                "{data_type:?} desc {desc}"
            );
        }
    }

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse().unwrap())
    }

    #[test]
    fn words_order_as_the_values_do() {
        check(
            DataType::Decimal {
                precision: None,
                scale: None,
            },
            vec![
                Value::Null,
                Value::Int64(-3),
                decimal("-2.5"),
                decimal("-2.25"),
                Value::Int64(0),
                decimal("0.5"),
                decimal("0.25"),
                Value::Int64(i64::MAX),
                decimal("9223372036854775807.5"),
                decimal("1e40"),
                decimal("-1e40"),
                decimal("-1e41"),
                Value::Int64(i64::MIN),
            ],
        );
        let floats = [
            0.0,
            -0.0,
            1.5,
            -1.5,
            1e300,
            -1e300,
            5e-324,
            -5e-324,
            f64::INFINITY,
        ];
        let float = floats.into_iter().map(Value::Float64);
        check(
            DataType::Float64,
            float.clone().chain([Value::Null]).collect(),
        );
        check(
            DataType::Float64,
            float.chain([Value::Float64(f64::NAN)]).collect(),
        );
        let texts = [
            "",
            "a",
            "B",
            "b",
            "ab",
            "abcdefgh",
            "abcdefghi",
            "abcdefgh\0",
            "é",
            "z",
        ];
        let text = |text: &&str| Value::Varchar((*text).into());
        check(
            DataType::Varchar { max_len: None },
            texts.iter().map(text).chain([Value::Null]).collect(),
        );
        for name in [
            "utf8mb4_general_ci",
            "utf8mb4_0900_ai_ci",
            "utf8mb4_unicode_ci",
        ] {
            check(
                DataType::Collated {
                    max_len: None,
                    collation: CollationId::from_name(name).unwrap(),
                },
                texts.iter().map(text).collect(),
            );
        }
        check(
            DataType::Timestamp { precision: 6 },
            [-1, 0, 1, i64::MIN, i64::MAX]
                .into_iter()
                .map(Value::Timestamp)
                .collect(),
        );
    }

    #[test]
    fn a_failing_key_fails_the_sort() {
        let keys = [SortKey {
            expr: BoundExpr::column(4, DataType::Int64, String::new()),
            desc: false,
            nulls_first: false,
        }];
        let mut rows = vec![
            Row::new(vec![Value::Int64(2)]),
            Row::new(vec![Value::Int64(1)]),
        ];
        assert!(sort_rows(&mut rows, &keys, &[sort_domain(&DataType::Int64)]).is_err());
        assert_eq!(rows.len(), 2);
    }
}
