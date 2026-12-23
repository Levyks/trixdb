//! `IN` lists on a one-column primary key read one point per key instead of
//! every row. Each result is checked against the same predicate spelled as
//! `OR`ed equalities, which takes no list path, so the expectation is
//! independent of the access chosen.

use trixdb_core::Value;
use trixdb_engine::result::Execution;
use trixdb_sql::{Engine, EngineExt, Outcome, Session, SessionConfig};

const ROWS: i64 = 1000;

fn fixture(config: SessionConfig, int_type: &str) -> (Engine, Session) {
    let mysql = int_type == "INT";
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config);
    for ddl in [
        format!("CREATE TABLE items (id {int_type} PRIMARY KEY, v {int_type})"),
        format!(
            "CREATE TABLE pairs (a {int_type}, b {int_type}, v {int_type}, PRIMARY KEY (a, b))"
        ),
    ] {
        session.execute(&ddl, &[]).unwrap();
    }
    if mysql {
        session.execute("START TRANSACTION", &[]).unwrap();
    }
    let insert = session
        .prepare("INSERT INTO items (id, v) VALUES (?, ?)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (0..ROWS)
        .map(|id| vec![Value::Int64(id), Value::Int64(id * 2)])
        .collect();
    session.execute_many(&insert, &rows).unwrap();
    let insert = session
        .prepare("INSERT INTO pairs (a, b, v) VALUES (?, ?, ?)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (0..50)
        .flat_map(|a| {
            (0..4).map(move |b| vec![Value::Int64(a), Value::Int64(b), Value::Int64(a * 10 + b)])
        })
        .collect();
    session.execute_many(&insert, &rows).unwrap();
    session.execute("COMMIT", &[]).unwrap();
    (engine, session)
}

fn dialects() -> Vec<(SessionConfig, &'static str)> {
    vec![
        (SessionConfig::oracle(), "NUMBER"),
        (SessionConfig::mysql(), "INT"),
    ]
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn query(session: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    rows(session.execute(sql, binds).unwrap())
}

/// `items` spelled as `OR`ed equalities: `id IN (a, b)` becomes
/// `(id = a OR id = b)`.
fn or_spelling(items: &[&str]) -> String {
    let terms: Vec<String> = items.iter().map(|item| format!("id = {item}")).collect();
    format!("({})", terms.join(" OR "))
}

#[test]
fn literal_lists_match_or_spelling_and_read_points() {
    let lists: &[&[&str]] = &[
        &["5", "3", "5", "2000", "7"],
        &["999", "0"],
        &["NULL", "4"],
        &["-1"],
        &["1", "1", "1"],
        &["'5'", "6"],
        &["42.0", "43"],
    ];
    for (config, int_type) in dialects() {
        let (_engine, mut session) = fixture(config, int_type);
        for items in lists {
            for order in ["", " ORDER BY id", " ORDER BY id DESC"] {
                let listed = format!(
                    "SELECT id, v FROM items WHERE id IN ({}){order}",
                    items.join(", ")
                );
                let spelled = format!(
                    "SELECT id, v FROM items WHERE {}{order}",
                    or_spelling(items)
                );
                let full_before = session.plan_stats().full_scans;
                let mut got = query(&mut session, &listed, &[]);
                let full_scans = session.plan_stats().full_scans - full_before;
                let mut expected = query(&mut session, &spelled, &[]);
                if order.is_empty() {
                    got.sort_by_key(|row| format!("{row:?}"));
                    expected.sort_by_key(|row| format!("{row:?}"));
                }
                assert_eq!(got, expected, "{listed}");
                if items
                    .iter()
                    .all(|item| item.parse::<i64>().is_ok() || *item == "NULL")
                {
                    assert_eq!(full_scans, 0, "{listed} read every row");
                }
            }
        }
    }
}

#[test]
fn bound_lists_match_or_spelling_and_read_points() {
    let cases: Vec<Vec<Value>> = vec![
        vec![Value::Int64(9), Value::Int64(1), Value::Null],
        vec![Value::Int64(500), Value::Int64(500), Value::Int64(501)],
        vec![Value::Int64(-5), Value::Int64(5000), Value::Int64(3)],
        vec![Value::Null, Value::Null, Value::Null],
        vec![Value::Varchar("7".into()), Value::Int64(8), Value::Int64(9)],
    ];
    for (config, int_type) in dialects() {
        let (_engine, mut session) = fixture(config, int_type);
        let listed = session
            .prepare("SELECT id, v FROM items WHERE id IN (?, ?, ?) ORDER BY id")
            .unwrap();
        let spelled = session
            .prepare("SELECT id, v FROM items WHERE (id = ? OR id = ? OR id = ?) ORDER BY id")
            .unwrap();
        for binds in &cases {
            let full_before = session.plan_stats().full_scans;
            let got = rows(session.execute_prepared(&listed, binds).unwrap());
            let full_scans = session.plan_stats().full_scans - full_before;
            let expected = rows(session.execute_prepared(&spelled, binds).unwrap());
            assert_eq!(got, expected, "{binds:?}");
            if binds.iter().all(|value| matches!(value, Value::Int64(_))) {
                assert_eq!(full_scans, 0, "{binds:?} read every row");
            }
        }
    }
}

#[test]
fn lists_combine_with_other_predicates_writes_and_locks() {
    for (config, int_type) in dialects() {
        let (_engine, mut session) = fixture(config, int_type);
        assert_eq!(
            query(
                &mut session,
                "SELECT id FROM items WHERE id IN (1, 2, 3) AND v > 2 ORDER BY id",
                &[]
            ),
            vec![vec![Value::Int64(2)], vec![Value::Int64(3)]]
        );
        // A list on part of a composite key is no point list; still correct.
        let mut pairs = query(
            &mut session,
            "SELECT a, b FROM pairs WHERE a IN (3, 1) AND b = 2",
            &[],
        );
        pairs.sort_by_key(|row| format!("{row:?}"));
        assert_eq!(
            pairs,
            vec![
                vec![Value::Int64(1), Value::Int64(2)],
                vec![Value::Int64(3), Value::Int64(2)]
            ]
        );
        let update = session
            .execute("UPDATE items SET v = 0 WHERE id IN (10, 11, 10, 5000)", &[])
            .unwrap();
        let Outcome::Mutation(result) = update.outcome else {
            panic!("expected a mutation")
        };
        assert_eq!(result.affected, 2);
        assert_eq!(
            query(
                &mut session,
                "SELECT id FROM items WHERE id IN (11, 10) FOR UPDATE",
                &[]
            ),
            vec![vec![Value::Int64(10)], vec![Value::Int64(11)]]
        );
        let delete = session
            .execute("DELETE FROM items WHERE id IN (12, 13)", &[])
            .unwrap();
        let Outcome::Mutation(result) = delete.outcome else {
            panic!("expected a mutation")
        };
        assert_eq!(result.affected, 2);
        assert_eq!(
            query(
                &mut session,
                "SELECT id, v FROM items WHERE id IN (10, 12, 14) ORDER BY id DESC",
                &[]
            ),
            vec![
                vec![Value::Int64(14), Value::Int64(28)],
                vec![Value::Int64(10), Value::Int64(0)],
            ]
        );
    }
}

/// A text list finds the rows its `OR` spelling does, by key or by filter.
#[test]
fn long_text_lists_match_or_spelling() {
    for (config, collation) in [
        (SessionConfig::oracle(), ""),
        (SessionConfig::mysql(), ""),
        (SessionConfig::mysql(), " COLLATE utf8mb4_bin"),
    ] {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(config);
        for sql in [
            format!(
                "CREATE TABLE t (id VARCHAR(20){collation} PRIMARY KEY, tag VARCHAR(20){collation})"
            ),
            format!(
                "CREATE TABLE pair (a VARCHAR(20){collation}, b INT, tag VARCHAR(20){collation}, PRIMARY KEY (a, b))"
            ),
        ] {
            session.execute(&sql, &[]).unwrap();
        }
        for n in 0..60 {
            let tag = if n % 7 == 0 {
                "NULL".to_string()
            } else {
                format!("'Tag{n}'")
            };
            for sql in [
                format!("INSERT INTO t VALUES ('Key{n}', {tag})"),
                format!("INSERT INTO pair VALUES ('Key{}', {n}, {tag})", n / 2),
            ] {
                session.execute(&sql, &[]).unwrap();
            }
        }
        let mut long: Vec<Value> = (20..50)
            .map(|n| {
                let prefix = if n % 2 == 0 { "KEY" } else { "Key" };
                Value::Varchar(format!("{prefix}{n}"))
            })
            .collect();
        long.extend(["Tag3", "TAG4", "Key21", "absent"].map(|text| Value::Varchar(text.into())));
        let mut with_null = long.clone();
        with_null.push(Value::Null);
        for binds in [long, with_null, vec![Value::Null, Value::Null]] {
            for (table, column) in [("t", "id"), ("t", "tag"), ("pair", "a"), ("pair", "tag")] {
                for negated in [false, true] {
                    for rest in ["", " AND tag <> 'Tag23'"] {
                        let marks = vec!["?"; binds.len()].join(", ");
                        let equal = vec![format!("{column} = ?"); binds.len()].join(" OR ");
                        let not = if negated { "NOT " } else { "" };
                        let listed =
                            format!("SELECT * FROM {table} WHERE {column} {not}IN ({marks}){rest}");
                        let spelled = format!("SELECT * FROM {table} WHERE {not}({equal}){rest}");
                        let sorted = |mut rows: Vec<Vec<Value>>| {
                            rows.sort_by_key(|row| format!("{row:?}"));
                            rows
                        };
                        assert_eq!(
                            sorted(query(&mut session, &listed, &binds)),
                            sorted(query(&mut session, &spelled, &binds)),
                            "{listed} {collation}"
                        );
                    }
                }
            }
        }
    }
}
