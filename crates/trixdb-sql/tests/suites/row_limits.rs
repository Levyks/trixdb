//! `LIMIT`, `OFFSET` and `FETCH` with every kind of value on every path that
//! applies them, literal and bound, against a model that slices a vector.

use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

const ROWS: i64 = 7;

fn ids(
    session: &mut Session,
    sql: &str,
    binds: &[Value],
    prepared: bool,
) -> Result<Vec<i64>, DbError> {
    let execution = if prepared {
        let statement = session.prepare(sql)?;
        session.execute_prepared(&statement, binds)
    } else {
        session.execute(sql, binds)
    }?;
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("{sql} returned no rows");
    };
    Ok(cursor
        .into_rows()?
        .iter()
        .map(|row| row.values[0].as_i64_lossless().unwrap())
        .collect())
}

fn seed(config: SessionConfig) -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(config);
    s.execute("CREATE TABLE t (id INT PRIMARY KEY, n INT, m INT)", &[])
        .unwrap();
    s.execute("CREATE INDEX t_m ON t (m)", &[]).unwrap();
    for id in 1..=ROWS {
        s.execute(&format!("INSERT INTO t VALUES ({id}, {}, {id})", -id), &[])
            .unwrap();
    }
    s
}

/// Queries that yield 1 to 7 in order once `{}` is gone: a key walk, an index
/// range, a sort, a derived table, a set operation, a grouped query and a
/// subquery. The first two read one row by its key.
const PATHS: [&str; 9] = [
    "SELECT id FROM t WHERE id = 1 {}",
    "SELECT id FROM t WHERE m = 1 AND id = 1 {}",
    "SELECT id FROM t WHERE m >= 1 ORDER BY m {}",
    "SELECT id FROM t ORDER BY id {}",
    "SELECT id FROM t ORDER BY n DESC {}",
    "SELECT id FROM (SELECT id, n FROM t ORDER BY n DESC {}) d ORDER BY id",
    "SELECT id FROM t WHERE id <= 3 UNION ALL SELECT id FROM t WHERE id > 3 ORDER BY 1 {}",
    "SELECT id, COUNT(*) FROM t GROUP BY id ORDER BY id {}",
    "SELECT id FROM t WHERE id IN (SELECT id FROM t ORDER BY n DESC {}) ORDER BY id",
];

fn values() -> Vec<(Value, &'static str)> {
    let big = |text: &str| Value::Decimal(text.parse().unwrap());
    vec![
        (Value::Null, "NULL"),
        (Value::Int64(-3), "-3"),
        (Value::Int64(0), "0"),
        (Value::Int64(2), "2"),
        (Value::Int64(ROWS), "7"),
        (Value::Int64(i64::MAX), "9223372036854775807"),
        (big("18446744073709551615"), "18446744073709551615"),
        (big("99999999999999999999999"), "99999999999999999999999"),
    ]
}

/// Rows `skip..skip + count`, or `None` where the dialect refuses the value.
/// Oracle reads a negative number as zero and returns nothing for NULL; MySQL
/// takes an unsigned 64-bit count and nothing else.
fn model(mysql: bool, skip: &Value, count: &Value) -> Option<Vec<i64>> {
    let whole = |value: &Value| -> Option<Option<u64>> {
        let number: i128 = match value {
            Value::Null if mysql => return None,
            Value::Null => return Some(None),
            Value::Int64(number) => i128::from(*number),
            Value::Decimal(number) => number.to_string().parse().unwrap(),
            other => panic!("{other:?}"),
        };
        match u64::try_from(number) {
            Ok(number) => Some(Some(number)),
            Err(_) if mysql => None,
            Err(_) if number < 0 => Some(Some(0)),
            Err(_) => Some(Some(u64::MAX)),
        }
    };
    let (skip, count) = (whole(skip)?, whole(count)?);
    let (Some(skip), Some(count)) = (skip, count) else {
        return Some(Vec::new());
    };
    Some(
        (1..=ROWS)
            .filter(|id| {
                let before = *id as u128 - 1;
                before >= u128::from(skip) && before < u128::from(skip) + u128::from(count)
            })
            .collect(),
    )
}

/// `path` finds the first of the rows only.
fn by_key(path: &str) -> bool {
    path.contains("id = 1 ")
}

#[test]
fn every_value_means_the_same_on_every_path() {
    for (config, clause) in [
        (SessionConfig::mysql(), "LIMIT {c} OFFSET {o}"),
        (
            SessionConfig::oracle(),
            "OFFSET {o} ROWS FETCH NEXT {c} ROWS ONLY",
        ),
    ] {
        let mysql = config.dialect == trixdb_core::Dialect::MySql;
        let mut s = seed(config);
        for path in PATHS {
            for (skip, skip_text) in values() {
                for (count, count_text) in values() {
                    let mut expected = model(mysql, &skip, &count);
                    if let Some(rows) = &mut expected
                        && by_key(path)
                    {
                        rows.retain(|id| *id == 1);
                    }
                    let literal = clause.replace("{c}", count_text).replace("{o}", skip_text);
                    let bound = clause.replace("{c}", "?").replace("{o}", "?");
                    let binds = if mysql {
                        [count.clone(), skip.clone()]
                    } else {
                        [skip.clone(), count.clone()]
                    };
                    let label = format!("{path} offset {skip_text} count {count_text}");
                    for (text, binds, prepared) in [
                        (literal.as_str(), &[][..], false),
                        (bound.as_str(), &binds[..], false),
                        (bound.as_str(), &binds[..], true),
                    ] {
                        // The parser reads only a plain number after FETCH.
                        if !mysql && text == literal && matches!(count_text, "NULL" | "-3") {
                            continue;
                        }
                        let found = ids(&mut s, &path.replace("{}", text), binds, prepared);
                        match &expected {
                            Some(rows) => assert_eq!(
                                found.as_ref().ok(),
                                Some(rows),
                                "{label} ({text}): {found:?}"
                            ),
                            None => assert!(found.is_err(), "{label} ({text}): {found:?}"),
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn one_prepared_statement_takes_each_window_in_turn() {
    for (config, clause, swap) in [
        (SessionConfig::mysql(), "LIMIT ? OFFSET ?", false),
        (
            SessionConfig::oracle(),
            "OFFSET ? ROWS FETCH NEXT ? ROWS ONLY",
            true,
        ),
    ] {
        let mut s = seed(config);
        for path in PATHS {
            let statement = s.prepare(&path.replace("{}", clause)).unwrap();
            for (count, skip) in [(2, 0), (7, 0), (0, 0), (3, 5), (1, 6), (1, 7), (2, 1)] {
                let mut binds = [Value::Int64(count), Value::Int64(skip)];
                if swap {
                    binds.reverse();
                }
                let opened = s.execute_prepared(&statement, &binds).unwrap();
                let Outcome::Rows(cursor) = opened.outcome else {
                    panic!("{path}");
                };
                let found: Vec<i64> = cursor
                    .into_rows()
                    .unwrap()
                    .iter()
                    .map(|row| row.values[0].as_i64_lossless().unwrap())
                    .collect();
                let expected: Vec<i64> = (1..=ROWS)
                    .filter(|id| *id > skip && *id <= skip + count)
                    .filter(|id| !by_key(path) || *id == 1)
                    .collect();
                assert_eq!(found, expected, "{path} {count} {skip}");
            }
        }
    }
}

/// A limit that is a parameter reads by key as directly as a constant one.
#[test]
fn a_bound_limit_keeps_the_direct_path() {
    for (config, limit, offset) in [
        (SessionConfig::mysql(), "LIMIT ?", None),
        (
            SessionConfig::oracle(),
            "FETCH FIRST ? ROWS ONLY",
            Some("OFFSET ? ROWS"),
        ),
    ] {
        let mut s = seed(config);
        for path in &PATHS[..3] {
            let statement = s.prepare(&path.replace("{}", limit)).unwrap();
            let before = s.plan_stats().program_executions;
            let found = s
                .execute_prepared(&statement, &[Value::Int64(1)])
                .unwrap()
                .outcome;
            assert!(matches!(found, Outcome::Rows(_)));
            drop(found);
            assert_eq!(s.plan_stats().program_executions, before + 1, "{path}");
        }
        if let Some(offset) = offset {
            for (path, skip, expected) in [
                (PATHS[0], 0, vec![1]),
                (PATHS[0], 1, vec![]),
                (PATHS[2], 5, vec![6, 7]),
                (PATHS[2], 0, (1..=ROWS).collect()),
            ] {
                let sql = path.replace("{}", offset);
                let found = ids(&mut s, &sql, &[Value::Int64(skip)], true).unwrap();
                assert_eq!(found, expected, "{sql} {skip}");
            }
        }
    }
}
