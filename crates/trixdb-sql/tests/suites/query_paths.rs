//! The optimized read paths (filtering scans, ordered index scans, bounded
//! top-N sorts, unique-lookup joins, hash semi-joins) must answer exactly as
//! the plain ones. Expected results are computed here from the same rows.

#[allow(unused_imports)]
use std::collections::HashSet;

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, Session, SessionConfig};

fn text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Decimal(v) => v.to_string(),
        other => format!("{other:?}"),
    }
}

fn query(session: &mut Session, sql: &str) -> Vec<Vec<String>> {
    let outcome = session.execute(sql, &[]).unwrap().outcome;
    rows_of(outcome, sql)
}

fn rows_of(outcome: Outcome, sql: &str) -> Vec<Vec<String>> {
    let Outcome::Rows(mut rows) = outcome else {
        panic!("{sql}: expected rows");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values.iter().map(text).collect());
    }
    out
}

fn ids(session: &mut Session, sql: &str) -> Vec<i64> {
    query(session, sql)
        .into_iter()
        .map(|row| row[0].parse().unwrap())
        .collect()
}

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

#[test]
fn offset_skips_decoding_only_for_plain_unfiltered_columns() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    run(
        &mut session,
        "CREATE TABLE page_items (id INT PRIMARY KEY, v INT, extra INT)",
    );
    for id in 1..=40 {
        run(
            &mut session,
            &format!("INSERT INTO page_items VALUES ({id}, {id}, 0)"),
        );
    }

    session.reset_plan_stats();
    assert_eq!(
        ids(
            &mut session,
            "SELECT id, v FROM page_items m WHERE 1=1 ORDER BY m.id LIMIT 3 OFFSET 12"
        ),
        vec![13, 14, 15]
    );
    let stats = session.plan_stats();
    assert_eq!(
        stats.projected_row_decodes + stats.full_row_decodes,
        3,
        "{stats:?}"
    );

    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM page_items ORDER BY id DESC LIMIT 3 OFFSET 12"
        ),
        vec![28, 27, 26]
    );
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM page_items WHERE id % 2 = 0 ORDER BY id LIMIT 3 OFFSET 12"
        ),
        vec![26, 28, 30]
    );
    assert_eq!(
        query(
            &mut session,
            "SELECT id, id + 1 FROM page_items ORDER BY id LIMIT 2 OFFSET 12"
        ),
        vec![
            vec!["13".to_owned(), "14".to_owned()],
            vec!["14".to_owned(), "15".to_owned()]
        ]
    );
    assert!(
        ids(
            &mut session,
            "SELECT id FROM page_items ORDER BY id LIMIT 3 OFFSET 100"
        )
        .is_empty()
    );

    run(&mut session, "START TRANSACTION");
    run(&mut session, "DELETE FROM page_items WHERE id = 13");
    run(&mut session, "INSERT INTO page_items VALUES (41, 41, 0)");
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM page_items ORDER BY id LIMIT 3 OFFSET 12"
        ),
        vec![14, 15, 16]
    );
    run(&mut session, "ROLLBACK");
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM page_items ORDER BY id LIMIT 3 OFFSET 12"
        ),
        vec![13, 14, 15]
    );
}

#[test]
fn offset_discards_rows_before_read_ahead() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    run(
        &mut session,
        "CREATE TABLE page_cost (id INT PRIMARY KEY, v VARCHAR(80))",
    );
    run(&mut session, "START TRANSACTION");
    for id in 1..=1300 {
        run(
            &mut session,
            &format!("INSERT INTO page_cost VALUES ({id}, 'payload')"),
        );
    }
    run(&mut session, "COMMIT");

    for (order, expected) in [
        ("ASC", vec![1026, 1027, 1028]),
        ("DESC", vec![275, 274, 273]),
    ] {
        session.reset_plan_stats();
        assert_eq!(
            ids(
                &mut session,
                &format!("SELECT id, v FROM page_cost ORDER BY id {order} LIMIT 3 OFFSET 1025")
            ),
            expected
        );
        let stats = session.plan_stats();
        assert!(stats.scan_buffered_rows > 0, "{stats:?}");
        assert!(stats.scan_buffered_rows <= 256, "{stats:?}");
        assert_eq!(
            stats.projected_row_decodes + stats.full_row_decodes,
            3,
            "{stats:?}"
        );
    }
}

fn sql_number(value: Option<i64>) -> String {
    value.map_or_else(|| "NULL".to_string(), |v| v.to_string())
}

#[derive(Clone, Copy)]
struct Item {
    id: i64,
    a: Option<i64>,
    b: Option<i64>,
}

/// Small value ranges so ties and NULLs are common.
fn items(n: i64) -> Vec<Item> {
    (0..n)
        .map(|id| Item {
            id,
            a: (id % 11 != 3).then_some((id * 37) % 23),
            b: (id % 7 != 2).then_some((id * 13) % 5),
        })
        .collect()
}

fn insert_item(session: &mut Session, item: Item) {
    let sql = format!(
        "INSERT INTO items (id, a, b, c) VALUES ({}, {}, {}, {})",
        item.id,
        sql_number(item.a),
        sql_number(item.b),
        sql_number(item.b),
    );
    run(session, &sql);
}

/// Order by one nullable column, then `id`, the way Oracle places NULLs.
fn sorted(
    items: &[Item],
    key: impl Fn(&Item) -> Option<i64>,
    desc: bool,
    nulls_first: bool,
    keep: impl Fn(&Item) -> bool,
) -> Vec<i64> {
    let mut selected: Vec<Item> = items.iter().copied().filter(|i| keep(i)).collect();
    selected.sort_by(|x, y| {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let by_key = match (key(x), key(y)) {
            (None, None) => Equal,
            (None, _) => {
                if nulls_first {
                    Less
                } else {
                    Greater
                }
            }
            (_, None) => {
                if nulls_first {
                    Greater
                } else {
                    Less
                }
            }
            (Some(x), Some(y)) => {
                if desc {
                    y.cmp(&x)
                } else {
                    x.cmp(&y)
                }
            }
        };
        by_key.then(x.id.cmp(&y.id))
    });
    selected.into_iter().map(|i| i.id).collect()
}

fn page(ids: Vec<i64>, offset: usize, limit: usize) -> Vec<i64> {
    ids.into_iter().skip(offset).take(limit).collect()
}

fn check_ordering(session: &mut Session, items: &[Item], context: &str) {
    // `a` is indexed, `b` is indexed together with `a`, `c` mirrors `b`
    // without an index so it always sorts.
    type Key = fn(&Item) -> Option<i64>;
    let columns: [(&str, Key); 3] = [("a", |i| i.a), ("b", |i| i.b), ("c", |i| i.b)];
    for (column, key) in columns {
        // (ORDER BY suffix, descending, NULLs first); Oracle's default puts
        // NULLs last ascending and first descending.
        for (suffix, desc, nulls_first) in [
            ("", false, false),
            (" DESC", true, true),
            (" NULLS FIRST", false, true),
            (" DESC NULLS LAST", true, false),
        ] {
            for (offset, limit) in [(0, 1), (0, 10), (7, 5), (0, 1000), (250, 100)] {
                let sql = format!(
                    "SELECT id FROM items ORDER BY {column}{suffix}, id \
                     OFFSET {offset} ROWS FETCH FIRST {limit} ROWS ONLY"
                );
                assert_eq!(
                    ids(session, &sql),
                    page(
                        sorted(items, key, desc, nulls_first, |_| true),
                        offset,
                        limit
                    ),
                    "{context}: {sql}"
                );
                let sql = format!(
                    "SELECT id FROM items WHERE a BETWEEN 4 AND 15 AND id > 20 \
                     ORDER BY {column}{suffix}, id \
                     OFFSET {offset} ROWS FETCH FIRST {limit} ROWS ONLY"
                );
                let keep = |i: &Item| i.a.is_some_and(|a| (4..=15).contains(&a)) && i.id > 20;
                assert_eq!(
                    ids(session, &sql),
                    page(sorted(items, key, desc, nulls_first, keep), offset, limit),
                    "{context}: {sql}"
                );
                let sql = format!(
                    "SELECT id FROM items WHERE a = 9 ORDER BY {column}{suffix}, id \
                     OFFSET {offset} ROWS FETCH FIRST {limit} ROWS ONLY"
                );
                assert_eq!(
                    ids(session, &sql),
                    page(
                        sorted(items, key, desc, nulls_first, |i| i.a == Some(9)),
                        offset,
                        limit
                    ),
                    "{context}: {sql}"
                );
            }
        }
    }
}

#[test]
fn top_n_and_ordered_index_scans_match_a_full_sort() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE items (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER, c INTEGER)",
    );
    run(&mut session, "CREATE INDEX items_a ON items (a)");
    run(&mut session, "CREATE INDEX items_b ON items (b, a DESC)");
    let mut rows = items(600);
    for item in &rows {
        insert_item(&mut session, *item);
    }
    run(&mut session, "COMMIT");
    check_ordering(&mut session, &rows, "committed");

    // The same answers must include this transaction's own writes.
    run(&mut session, "DELETE FROM items WHERE id BETWEEN 30 AND 60");
    rows.retain(|i| !(30..=60).contains(&i.id));
    run(&mut session, "UPDATE items SET a = 9 WHERE id = 100");
    for item in &mut rows {
        if item.id == 100 {
            item.a = Some(9);
        }
    }
    for id in 1000..1010 {
        let item = Item {
            id,
            a: Some(id % 3 * 9),
            b: None,
        };
        insert_item(&mut session, item);
        rows.push(item);
    }
    check_ordering(&mut session, &rows, "uncommitted");
}

#[test]
fn ordering_over_partitions_and_contradictory_ranges() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE p (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, v INTEGER) \
         PARTITION BY RANGE (ts) INTERVAL (NUMTODSINTERVAL(1, 'DAY')) \
         (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2024-01-01 00:00:00'))",
    );
    for id in 0..100 {
        run(
            &mut session,
            &format!(
                "INSERT INTO p VALUES ({id}, TIMESTAMP '2024-01-0{} 12:00:00', {})",
                1 + id % 5,
                id % 9
            ),
        );
    }
    let mut expected: Vec<(i64, i64)> = (0..100).map(|id| (id % 9, id)).collect();
    expected.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)));
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM p ORDER BY v DESC, id FETCH FIRST 12 ROWS ONLY"
        ),
        expected.iter().take(12).map(|e| e.1).collect::<Vec<_>>()
    );
    assert_eq!(
        ids(&mut session, "SELECT id FROM p WHERE id > 40 AND id < 20"),
        Vec::<i64>::new()
    );
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM p WHERE id > 40 AND id < 20 ORDER BY id DESC"
        ),
        Vec::<i64>::new()
    );
}

/// `(id, customer, amount)`.
type Order = (i64, Option<i64>, i64);
/// `(id, code, region)`.
type Customer = (i64, i64, i64);

fn join_fixture(session: &mut Session) -> (Vec<Order>, Vec<Customer>) {
    run(
        session,
        "CREATE TABLE cust (id NUMBER(10) PRIMARY KEY, code INTEGER NOT NULL, region INTEGER)",
    );
    run(session, "CREATE UNIQUE INDEX cust_code ON cust (code)");
    run(
        session,
        "CREATE TABLE ord (id INTEGER PRIMARY KEY, cust_id INTEGER, amount INTEGER)",
    );
    let custs: Vec<Customer> = (0..40).map(|id| (id, id * 10, id % 4)).collect();
    for (id, code, region) in &custs {
        run(
            session,
            &format!("INSERT INTO cust VALUES ({id}, {code}, {region})"),
        );
    }
    // Some customers are NULL, some do not exist.
    let orders: Vec<Order> = (0..300)
        .map(|id| (id, (id % 13 != 5).then_some((id * 7) % 55), (id * 31) % 101))
        .collect();
    for (id, cust, amount) in &orders {
        run(
            session,
            &format!(
                "INSERT INTO ord VALUES ({id}, {}, {amount})",
                sql_number(*cust)
            ),
        );
    }
    (orders, custs)
}

/// The outer statement never names the columns a view, derived table or
/// `WITH` query reads internally; the join must still decode them.
#[test]
fn joins_inside_views_and_subqueries_keep_their_columns() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    join_fixture(&mut session);
    for on in ["c.id = o.cust_id", "c.code = o.cust_id"] {
        for join in ["JOIN", "LEFT JOIN"] {
            let body = format!(
                "SELECT o.id AS order_id, c.region AS area FROM ord o {join} cust c ON {on}"
            );
            let expected = query(
                &mut session,
                &format!("SELECT o.id, c.region FROM ord o {join} cust c ON {on} ORDER BY o.id"),
            );
            assert!(
                expected.iter().any(|row| row[1] != "NULL"),
                "{join} {on}: the fixture must match something"
            );
            run(
                &mut session,
                &format!("CREATE OR REPLACE VIEW order_area AS {body}"),
            );
            for wrapped in [
                "SELECT order_id, area FROM order_area ORDER BY order_id".to_string(),
                format!("SELECT order_id, area FROM ({body}) ORDER BY order_id"),
                format!("WITH q AS ({body}) SELECT order_id, area FROM q ORDER BY order_id"),
            ] {
                assert_eq!(query(&mut session, &wrapped), expected, "{wrapped}");
            }
        }
    }
}

#[test]
fn unique_lookup_joins_match_a_nested_loop() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let (orders, custs) = join_fixture(&mut session);
    let region_of = |cust: Option<i64>| {
        cust.and_then(|c| custs.iter().find(|x| x.0 == c))
            .map(|x| x.2)
    };
    let cell = |v: Option<i64>| v.map_or_else(|| "NULL".to_string(), |v| v.to_string());

    for (join, keep_unmatched) in [("JOIN", false), ("LEFT JOIN", true)] {
        // By primary key, filtering the outer side, then limiting.
        let got = query(
            &mut session,
            &format!(
                "SELECT o.id, c.region FROM ord o {join} cust c ON c.id = o.cust_id \
                 WHERE o.amount > 50 ORDER BY o.id DESC FETCH FIRST 25 ROWS ONLY"
            ),
        );
        let expected: Vec<Vec<String>> = orders
            .iter()
            .rev()
            .filter(|o| o.2 > 50)
            .filter(|o| keep_unmatched || region_of(o.1).is_some())
            .take(25)
            .map(|o| vec![o.0.to_string(), cell(region_of(o.1))])
            .collect();
        assert_eq!(got, expected, "{join} by primary key");

        // By unique index, with a filter on the inner side.
        let got = query(
            &mut session,
            &format!(
                "SELECT o.id, c.id FROM ord o {join} cust c ON c.code = o.cust_id \
                 WHERE c.region = 2 OR c.region IS NULL ORDER BY o.id"
            ),
        );
        let expected: Vec<Vec<String>> = orders
            .iter()
            .filter_map(|o| {
                let found = o.1.and_then(|c| custs.iter().find(|x| x.1 == c));
                match found {
                    Some(c) if c.2 == 2 => Some(vec![o.0.to_string(), c.0.to_string()]),
                    None if keep_unmatched => Some(vec![o.0.to_string(), "NULL".to_string()]),
                    _ => None,
                }
            })
            .collect();
        assert_eq!(got, expected, "{join} by unique index");

        // A residual ON condition keeps unmatched outer rows in a left join.
        let got = query(
            &mut session,
            &format!(
                "SELECT o.id, c.region FROM ord o {join} cust c \
                 ON c.id = o.cust_id AND c.region > 0 AND o.amount < 40 ORDER BY o.id"
            ),
        );
        let expected: Vec<Vec<String>> = orders
            .iter()
            .filter_map(|o| {
                let matched = region_of(o.1).filter(|r| *r > 0 && o.2 < 40);
                (keep_unmatched || matched.is_some()).then(|| vec![o.0.to_string(), cell(matched)])
            })
            .collect();
        assert_eq!(got, expected, "{join} with residual");
    }

    // Own uncommitted writes are visible to the probes.
    run(&mut session, "COMMIT");
    run(&mut session, "UPDATE cust SET region = 9 WHERE id = 7");
    run(&mut session, "DELETE FROM cust WHERE id = 14");
    assert_eq!(
        query(
            &mut session,
            "SELECT DISTINCT o.cust_id, c.region FROM ord o LEFT JOIN cust c ON c.id = o.cust_id \
             WHERE o.cust_id IN (7, 14) ORDER BY o.cust_id"
        ),
        vec![
            vec!["7".to_string(), "9".to_string()],
            vec!["14".to_string(), "NULL".to_string()]
        ]
    );
}

#[test]
fn pushed_down_join_filters_match_filtering_after_the_join() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let (orders, _) = join_fixture(&mut session);
    // No unique key on the join column of either side: a hash join.
    let got = query(
        &mut session,
        "SELECT a.id, b.id FROM ord a JOIN ord b ON a.cust_id = b.cust_id \
         WHERE a.amount < 10 AND b.amount BETWEEN 90 AND 100 AND a.id <> b.id \
         ORDER BY a.id, b.id",
    );
    let mut expected = Vec::new();
    for a in orders.iter().filter(|o| o.2 < 10 && o.1.is_some()) {
        for b in orders.iter().filter(|o| (90..=100).contains(&o.2)) {
            if a.1 == b.1 && a.0 != b.0 {
                expected.push(vec![a.0.to_string(), b.0.to_string()]);
            }
        }
    }
    assert_eq!(got, expected);
    // A filter on the nullable side of a left join must not move below it.
    let got = ids(
        &mut session,
        "SELECT a.id FROM ord a LEFT JOIN ord b ON a.cust_id = b.id AND b.amount > 1000 \
         WHERE b.amount IS NULL ORDER BY a.id",
    );
    assert_eq!(got, orders.iter().map(|o| o.0).collect::<Vec<_>>());
}

#[test]
fn semi_joins_match_per_row_evaluation() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let (orders, custs) = join_fixture(&mut session);
    let amounts_of = |cust: i64| {
        orders
            .iter()
            .filter(move |o| o.1 == Some(cust))
            .map(|o| o.2)
    };

    // Correlated through a column with no index, and through the primary key.
    for (negated, word) in [(false, "EXISTS"), (true, "NOT EXISTS")] {
        let got = ids(
            &mut session,
            &format!(
                "SELECT c.id FROM cust c WHERE {word} \
                 (SELECT 1 FROM ord o WHERE o.cust_id = c.id AND o.amount > 60) ORDER BY c.id"
            ),
        );
        let expected: Vec<i64> = custs
            .iter()
            .filter(|c| amounts_of(c.0).any(|a| a > 60) != negated)
            .map(|c| c.0)
            .collect();
        assert_eq!(got, expected, "{word}");

        let got = ids(
            &mut session,
            &format!(
                "SELECT o.id FROM ord o WHERE {word} \
                 (SELECT 1 FROM cust c WHERE c.id = o.cust_id AND c.region = 1) ORDER BY o.id"
            ),
        );
        let expected: Vec<i64> = orders
            .iter()
            .filter(|o| {
                o.1.is_some_and(|c| custs.iter().any(|x| x.0 == c && x.2 == 1)) != negated
            })
            .map(|o| o.0)
            .collect();
        assert_eq!(got, expected, "{word} by primary key");
    }

    // Uncorrelated IN / NOT IN with NULLs on the needle side.
    let in_set: HashSet<i64> = orders
        .iter()
        .filter(|o| o.2 > 80)
        .filter_map(|o| o.1)
        .collect();
    for (negated, word) in [(false, "IN"), (true, "NOT IN")] {
        let got = ids(
            &mut session,
            &format!(
                "SELECT o.id FROM ord o WHERE o.cust_id {word} \
                 (SELECT p.cust_id FROM ord p WHERE p.amount > 80 AND p.cust_id IS NOT NULL) \
                 ORDER BY o.id"
            ),
        );
        let expected: Vec<i64> = orders
            .iter()
            .filter(|o| o.1.is_some_and(|c| in_set.contains(&c) != negated))
            .map(|o| o.0)
            .collect();
        assert_eq!(got, expected, "{word}");
    }
    // A NULL in the list makes every NOT IN unknown; an empty list makes it
    // true even for a NULL needle.
    assert_eq!(
        ids(
            &mut session,
            "SELECT o.id FROM ord o WHERE o.cust_id NOT IN (SELECT p.cust_id FROM ord p)"
        ),
        Vec::<i64>::new()
    );
    assert_eq!(
        ids(
            &mut session,
            "SELECT o.id FROM ord o WHERE o.cust_id NOT IN \
             (SELECT p.cust_id FROM ord p WHERE p.amount > 1000) ORDER BY o.id"
        ),
        orders.iter().map(|o| o.0).collect::<Vec<_>>()
    );
    // Correlated IN.
    let got = ids(
        &mut session,
        "SELECT o.id FROM ord o WHERE o.amount IN \
         (SELECT p.amount FROM ord p WHERE p.cust_id = o.cust_id AND p.id <> 0 AND p.amount < 30) \
         ORDER BY o.id",
    );
    let expected: Vec<i64> = orders
        .iter()
        .filter(|o| {
            o.1.is_some_and(|c| {
                orders
                    .iter()
                    .any(|p| p.1 == Some(c) && p.0 != 0 && p.2 < 30 && p.2 == o.2)
            })
        })
        .map(|o| o.0)
        .collect();
    assert_eq!(got, expected, "correlated IN");
}

#[test]
fn prepared_statements_run_subqueries() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let (orders, custs) = join_fixture(&mut session);
    let sql = "SELECT c.id FROM cust c WHERE EXISTS \
               (SELECT 1 FROM ord o WHERE o.cust_id = c.id AND o.amount > :1) ORDER BY c.id";
    let prepared = session.prepare(sql).unwrap();
    for floor in [10i64, 95, 1000] {
        let outcome = session
            .execute_prepared(&prepared, &[Value::Int64(floor)])
            .unwrap()
            .outcome;
        let got: Vec<i64> = rows_of(outcome, sql)
            .into_iter()
            .map(|row| row[0].parse().unwrap())
            .collect();
        let expected: Vec<i64> = custs
            .iter()
            .filter(|c| orders.iter().any(|o| o.1 == Some(c.0) && o.2 > floor))
            .map(|c| c.0)
            .collect();
        assert_eq!(got, expected, "floor {floor}");
    }
}

/// A function-based index is maintained by every write, enforces
/// uniqueness over its expression, and the expression still evaluates
/// correctly when a predicate is answered through the index.
#[test]
fn function_based_index_is_maintained_and_enforces_uniqueness() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE fbi_t (id NUMBER PRIMARY KEY, email VARCHAR2(40))",
    );
    run(&mut session, "INSERT INTO fbi_t VALUES (1, 'Ada@X.com')");
    run(&mut session, "INSERT INTO fbi_t VALUES (2, 'Bob@X.com')");
    run(
        &mut session,
        "CREATE UNIQUE INDEX fbi_email ON fbi_t (LOWER(email))",
    );
    run(&mut session, "INSERT INTO fbi_t VALUES (3, 'Cy@X.com')");
    assert_eq!(
        query(
            &mut session,
            "SELECT id FROM fbi_t WHERE LOWER(email) = 'cy@x.com'"
        ),
        vec![vec!["3".to_string()]]
    );
    assert!(
        session
            .execute("INSERT INTO fbi_t VALUES (4, 'ADA@x.com')", &[])
            .is_err(),
        "a case-variant duplicate must violate the unique function-based index"
    );
    run(
        &mut session,
        "UPDATE fbi_t SET email = 'Zed@X.com' WHERE id = 1",
    );
    assert_eq!(
        query(
            &mut session,
            "SELECT id FROM fbi_t WHERE LOWER(email) = 'zed@x.com'"
        ),
        vec![vec!["1".to_string()]]
    );
    assert!(
        query(
            &mut session,
            "SELECT id FROM fbi_t WHERE LOWER(email) = 'ada@x.com'"
        )
        .is_empty()
    );
    run(&mut session, "INSERT INTO fbi_t VALUES (4, 'ADA@x.com')");
}

/// A disabled NOT NULL constraint is not enforced; an enabled one still is.
#[test]
fn disabled_not_null_is_not_enforced() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE nn_t (id NUMBER, a VARCHAR2(8) NOT NULL ENABLE, b VARCHAR2(8) NOT NULL DISABLE)",
    );
    run(
        &mut session,
        "INSERT INTO nn_t (id, a, b) VALUES (1, 'x', NULL)",
    );
    assert!(
        session
            .execute("INSERT INTO nn_t (id, a, b) VALUES (2, NULL, 'y')", &[])
            .is_err()
    );
}

/// Named IANA regions are valid session zones; unknown ones are ORA-01882.
#[test]
fn session_time_zone_accepts_named_regions() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'",
    );
    assert_eq!(
        query(&mut session, "SELECT SESSIONTIMEZONE FROM DUAL"),
        vec![vec!["Varchar(\"America/Sao_Paulo\")".to_string()]]
    );
    assert!(
        session
            .execute("ALTER SESSION SET TIME_ZONE = 'Mars/Olympus'", &[])
            .is_err()
    );
    run(&mut session, "ALTER SESSION SET TIME_ZONE = '-05:00'");
    assert_eq!(
        query(&mut session, "SELECT SESSIONTIMEZONE FROM DUAL"),
        vec![vec!["Varchar(\"-05:00\")".to_string()]]
    );
    let at = query(
        &mut session,
        "SELECT TO_CHAR(TIMESTAMP '2026-01-15 12:00:00 +00:00' AT TIME ZONE 'America/Sao_Paulo', 'HH24:MI') FROM DUAL",
    );
    // 12:00 UTC is 09:00 in Sao Paulo (UTC-3, no DST in January 2026).
    assert_eq!(at, vec![vec!["Varchar(\"09:00\")".to_string()]]);
}

/// `KEEP (DENSE_RANK FIRST|LAST ORDER BY ...)` aggregates over only the rows
/// ranking first/last, per group, with ties all contributing.
#[test]
fn keep_dense_rank_aggregates() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE kp (g NUMBER, d NUMBER, v NUMBER, s VARCHAR2(8))",
    );
    for row in [
        "(1, 1, 10, 'a')",
        "(1, 1, 20, 'b')",
        "(1, 2, 30, 'c')",
        "(2, 5, 7, 'x')",
        "(2, 3, 9, 'y')",
    ] {
        run(&mut session, &format!("INSERT INTO kp VALUES {row}"));
    }
    let rows = query(
        &mut session,
        "SELECT g, SUM(v) KEEP (DENSE_RANK FIRST ORDER BY d), \
                MAX(s) KEEP (DENSE_RANK LAST ORDER BY d), \
                COUNT(v) KEEP (DENSE_RANK FIRST ORDER BY d DESC) \
         FROM kp GROUP BY g ORDER BY g",
    );
    assert_eq!(rows.len(), 2);
    assert!(
        rows[0][1].contains("30"),
        "first rank of g=1 sums 10+20: {rows:?}"
    );
    assert!(
        rows[0][2].contains("\"c\""),
        "last rank of g=1 is d=2: {rows:?}"
    );
    assert!(rows[0][3].contains('1'), "{rows:?}");
    assert!(rows[1][1].contains('9'), "{rows:?}");
}

/// LATERAL re-plans the subquery per left row: aggregates, top-N per row,
/// LEFT padding when it yields nothing, and an ON condition.
#[test]
fn lateral_joins_correlate_per_row() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE lt_c (id NUMBER PRIMARY KEY, name VARCHAR2(8))",
    );
    run(
        &mut session,
        "CREATE TABLE lt_o (id NUMBER PRIMARY KEY, c NUMBER, amt NUMBER)",
    );
    for row in ["(1, 'ann')", "(2, 'bob')", "(3, 'cy')"] {
        run(&mut session, &format!("INSERT INTO lt_c VALUES {row}"));
    }
    for row in ["(1, 1, 5)", "(2, 1, 9)", "(3, 1, 7)", "(4, 2, 4)"] {
        run(&mut session, &format!("INSERT INTO lt_o VALUES {row}"));
    }
    let top2 = query(
        &mut session,
        "SELECT c.name, x.amt FROM lt_c c CROSS JOIN LATERAL \
         (SELECT amt FROM lt_o o WHERE o.c = c.id ORDER BY amt DESC FETCH FIRST 2 ROWS ONLY) x \
         ORDER BY c.name, x.amt DESC",
    );
    assert_eq!(top2.len(), 3, "ann has two, bob one, cy none: {top2:?}");
    assert!(top2[0][1].contains('9') && top2[1][1].contains('7') && top2[2][1].contains('4'));
    let padded = query(
        &mut session,
        "SELECT c.name, x.amt FROM lt_c c LEFT JOIN LATERAL \
         (SELECT MAX(amt) amt FROM lt_o o WHERE o.c = c.id) x ON 1 = 1 ORDER BY c.name",
    );
    assert_eq!(padded.len(), 3, "{padded:?}");
    assert_eq!(padded[2][1], "NULL");
    let filtered = query(
        &mut session,
        "SELECT c.name FROM lt_c c LEFT JOIN LATERAL \
         (SELECT amt FROM lt_o o WHERE o.c = c.id) x ON x.amt > 6 ORDER BY c.name",
    );
    assert_eq!(
        filtered.len(),
        4,
        "ann x2, bob padded, cy padded: {filtered:?}"
    );
}

/// A materialized view holds a snapshot until `DBMS_MVIEW.REFRESH` rebuilds
/// it from the stored defining query; dropping it removes the table.
#[test]
fn materialized_view_snapshot_and_refresh() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE mv_src (id NUMBER PRIMARY KEY, n VARCHAR2(8), k NUMBER)",
    );
    run(&mut session, "INSERT INTO mv_src VALUES (1, 'a', 1)");
    run(&mut session, "INSERT INTO mv_src VALUES (2, 'b', 2)");
    run(
        &mut session,
        "CREATE MATERIALIZED VIEW mv_k1 AS SELECT id, n FROM mv_src WHERE k = 1",
    );
    run(&mut session, "INSERT INTO mv_src VALUES (3, 'c', 1)");
    assert_eq!(
        query(&mut session, "SELECT id FROM mv_k1 ORDER BY id").len(),
        1
    );
    run(&mut session, "BEGIN DBMS_MVIEW.REFRESH('MV_K1'); END;");
    assert_eq!(
        query(&mut session, "SELECT id FROM mv_k1 ORDER BY id").len(),
        2
    );
    run(&mut session, "DROP MATERIALIZED VIEW mv_k1");
    assert!(session.execute("SELECT id FROM mv_k1", &[]).is_err());
}

/// Stored procedures and functions: stored in the catalog, run from blocks
/// and `CALL`, with IN/OUT parameters, defaults, named arguments, recursion
/// and `RETURN` values.
#[test]
fn stored_procedures_and_functions_run_from_blocks() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(&mut session, "CREATE TABLE sp_log (msg VARCHAR2(100))");
    run(
        &mut session,
        "CREATE OR REPLACE FUNCTION sp_fact(n NUMBER) RETURN NUMBER IS BEGIN \
         IF n <= 1 THEN RETURN 1; END IF; RETURN n * sp_fact(n - 1); END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE PROCEDURE sp_log_it(p VARCHAR2, suffix VARCHAR2 DEFAULT '!') IS \
         BEGIN INSERT INTO sp_log (msg) VALUES (p || suffix); END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE PROCEDURE sp_double(x IN NUMBER, y OUT NUMBER) IS BEGIN y := x * 2; END;",
    );
    run(
        &mut session,
        "DECLARE r NUMBER; d NUMBER; BEGIN r := sp_fact(5); sp_log_it('fact=' || r); \
         sp_log_it(suffix => '?', p => 'named'); sp_double(21, d); sp_log_it('d=' || d); END;",
    );
    run(&mut session, "CALL sp_log_it('called')");
    let rows = query(&mut session, "SELECT msg FROM sp_log ORDER BY msg");
    let msgs: Vec<String> = rows.iter().map(|r| r[0].clone()).collect();
    assert_eq!(
        msgs,
        [
            "Varchar(\"called!\")",
            "Varchar(\"d=42!\")",
            "Varchar(\"fact=120!\")",
            "Varchar(\"named?\")",
        ]
    );
    // A procedure cannot be used as a function, and a dropped unit is gone.
    run(&mut session, "DROP PROCEDURE sp_double");
    assert!(
        session
            .execute("BEGIN sp_double(1, :x); END;", &[])
            .is_err()
    );
}

/// A stored function called from SQL runs per row over the statement's own
/// read view, returns its declared type, and cannot modify data.
#[test]
fn stored_functions_are_callable_from_sql() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE sf_t (id NUMBER PRIMARY KEY, name VARCHAR2(20))",
    );
    run(&mut session, "INSERT INTO sf_t VALUES (1, 'ada')");
    run(&mut session, "INSERT INTO sf_t VALUES (2, 'grace')");
    run(
        &mut session,
        "CREATE OR REPLACE FUNCTION sf_add_one(p NUMBER) RETURN NUMBER IS BEGIN RETURN p + 1; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE FUNCTION sf_name(p_id sf_t.id%TYPE) RETURN VARCHAR2 IS \
         r VARCHAR2(100); BEGIN SELECT UPPER(name) INTO r FROM sf_t WHERE id = p_id; RETURN r; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE FUNCTION sf_bad(p NUMBER) RETURN NUMBER IS BEGIN \
         INSERT INTO sf_t VALUES (99, 'x'); RETURN p; END;",
    );
    assert_eq!(
        query(&mut session, "SELECT sf_add_one(41) FROM DUAL")[0][0],
        "42"
    );
    let rows = query(
        &mut session,
        "SELECT id, sf_name(id), sf_add_one(id) FROM sf_t ORDER BY id",
    );
    assert_eq!(rows[1][1], "Varchar(\"GRACE\")");
    assert_eq!(rows[1][2], "3");
    // Usable in a predicate.
    assert_eq!(
        query(&mut session, "SELECT id FROM sf_t WHERE sf_add_one(id) = 3").len(),
        1
    );
    // DML inside a function called from a query is refused.
    let error = session
        .execute("SELECT sf_bad(1) FROM DUAL", &[])
        .and_then(|exec| match exec.outcome {
            Outcome::Rows(mut cursor) => {
                while cursor.next_row()?.is_some() {}
                Ok(())
            }
            _ => Ok(()),
        });
    assert!(error.is_err(), "{error:?}");
    assert_eq!(query(&mut session, "SELECT COUNT(*) FROM sf_t")[0][0], "2");
}

/// Row and statement triggers fire inside the triggering statement: BEFORE
/// triggers rewrite `:NEW`, AFTER triggers run more DML, WHEN filters, and a
/// raised error undoes the statement.
#[test]
fn row_triggers_fire_in_the_statement() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE tg_people (id NUMBER(10), name VARCHAR2(50), team_id NUMBER(10))",
    );
    run(&mut session, "CREATE TABLE tg_audit (op VARCHAR2(50))");
    run(
        &mut session,
        "CREATE OR REPLACE TRIGGER tg_upper BEFORE INSERT OR UPDATE ON tg_people \
         FOR EACH ROW BEGIN :NEW.name := UPPER(:NEW.name); \
         IF :NEW.team_id IS NULL THEN :NEW.team_id := 0; END IF; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE TRIGGER tg_aud AFTER INSERT OR DELETE ON tg_people FOR EACH ROW \
         BEGIN IF INSERTING THEN INSERT INTO tg_audit (op) VALUES ('inserted ' || :NEW.id); \
         ELSE INSERT INTO tg_audit (op) VALUES ('deleted ' || :OLD.id); END IF; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE TRIGGER tg_guard BEFORE UPDATE ON tg_people FOR EACH ROW \
         WHEN (OLD.team_id = 7) BEGIN :NEW.team_id := :OLD.team_id; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE TRIGGER tg_no_del BEFORE DELETE ON tg_people FOR EACH ROW \
         WHEN (OLD.id = 4) BEGIN RAISE_APPLICATION_ERROR(-20001, 'deletes disabled'); END;",
    );
    run(
        &mut session,
        "INSERT INTO tg_people (id, name) VALUES (1, 'alice')",
    );
    run(
        &mut session,
        "INSERT INTO tg_people (id, name, team_id) VALUES (3, 'carl', 7)",
    );
    run(
        &mut session,
        "INSERT INTO tg_people (id, name) VALUES (4, 'dora')",
    );
    assert_eq!(
        query(
            &mut session,
            "SELECT name, team_id FROM tg_people WHERE id = 1"
        )[0],
        ["Varchar(\"ALICE\")", "0"]
    );
    assert_eq!(
        query(&mut session, "SELECT COUNT(*) FROM tg_audit")[0][0],
        "3"
    );
    run(
        &mut session,
        "UPDATE tg_people SET team_id = 99 WHERE id IN (1, 3)",
    );
    assert_eq!(
        query(&mut session, "SELECT team_id FROM tg_people WHERE id = 1")[0][0],
        "99"
    );
    assert_eq!(
        query(&mut session, "SELECT team_id FROM tg_people WHERE id = 3")[0][0],
        "7"
    );
    // A raised error fails the statement and keeps the row.
    let error = session.execute("DELETE FROM tg_people WHERE id IN (1, 4)", &[]);
    assert!(error.is_err());
    assert!(
        format!("{error:?}").contains("deletes disabled"),
        "{error:?}"
    );
    assert_eq!(
        query(&mut session, "SELECT COUNT(*) FROM tg_people")[0][0],
        "3"
    );
    run(&mut session, "DROP TRIGGER tg_no_del");
    run(&mut session, "DELETE FROM tg_people WHERE id = 4");
    assert_eq!(
        query(&mut session, "SELECT COUNT(*) FROM tg_people")[0][0],
        "2"
    );
    assert_eq!(
        query(
            &mut session,
            "SELECT op FROM tg_audit WHERE op LIKE 'deleted%'"
        )[0][0],
        "Varchar(\"deleted 4\")"
    );
}

/// An INSTEAD OF INSERT trigger turns an insert into a view into whatever its
/// body does, and the dictionary lists stored units and triggers.
#[test]
fn instead_of_trigger_and_dictionary_views() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE TABLE io_base (id NUMBER, name VARCHAR2(30))",
    );
    run(
        &mut session,
        "CREATE VIEW io_v AS SELECT id, name FROM io_base",
    );
    run(
        &mut session,
        "CREATE OR REPLACE TRIGGER io_trg INSTEAD OF INSERT ON io_v FOR EACH ROW \
         BEGIN INSERT INTO io_base (id, name) VALUES (:NEW.id, UPPER(:NEW.name)); END;",
    );
    run(
        &mut session,
        "INSERT INTO io_v (id, name) VALUES (1, 'ada')",
    );
    assert_eq!(
        query(&mut session, "SELECT name FROM io_base WHERE id = 1")[0][0],
        "Varchar(\"ADA\")"
    );
    run(
        &mut session,
        "CREATE OR REPLACE FUNCTION io_f RETURN NUMBER IS BEGIN RETURN 1; END;",
    );
    let triggers = query(
        &mut session,
        "SELECT trigger_name, trigger_type, triggering_event, table_name, status FROM user_triggers",
    );
    assert_eq!(
        triggers,
        [[
            "Varchar(\"IO_TRG\")",
            "Varchar(\"INSTEAD OF\")",
            "Varchar(\"INSERT\")",
            "Varchar(\"IO_V\")",
            "Varchar(\"ENABLED\")"
        ]]
    );
    let objects = query(
        &mut session,
        "SELECT object_name, object_type FROM user_objects WHERE object_type IN ('FUNCTION', 'TRIGGER') ORDER BY 1",
    );
    assert_eq!(objects.len(), 2);
    assert!(
        !query(
            &mut session,
            "SELECT text FROM user_source WHERE name = 'IO_F'"
        )
        .is_empty()
    );
    // Dropping the table drops its triggers; a view's trigger goes with DROP TRIGGER.
    run(&mut session, "DROP TRIGGER io_trg");
    assert!(
        session
            .execute("INSERT INTO io_v (id, name) VALUES (2, 'x')", &[])
            .is_err()
    );
}

/// Packages: members are callable from blocks and SQL, siblings call each
/// other without a qualifier, and a body needs its specification.
#[test]
fn packages_expose_procedures_and_functions() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(&mut session, "CREATE TABLE pk_log (n NUMBER)");
    assert!(session
        .execute("CREATE PACKAGE BODY pk AS FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END; END pk;", &[])
        .is_err());
    run(
        &mut session,
        "CREATE OR REPLACE PACKAGE pk AS FUNCTION twice(x NUMBER) RETURN NUMBER; \
         PROCEDURE log_it(x NUMBER); END pk;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE PACKAGE BODY pk AS \
         FUNCTION twice(x NUMBER) RETURN NUMBER IS BEGIN RETURN x * 2; END twice; \
         PROCEDURE log_it(x NUMBER) IS BEGIN INSERT INTO pk_log SELECT twice(x) FROM DUAL; END log_it; \
         END pk;",
    );
    run(&mut session, "BEGIN pk.log_it(21); END;");
    assert_eq!(query(&mut session, "SELECT n FROM pk_log")[0][0], "42");
    assert_eq!(
        query(&mut session, "SELECT pk.twice(4) FROM DUAL")[0][0],
        "8"
    );
    run(&mut session, "CALL pk.log_it(1)");
    assert_eq!(
        query(&mut session, "SELECT COUNT(*) FROM pk_log")[0][0],
        "2"
    );
    run(&mut session, "DROP PACKAGE pk");
    assert!(session.execute("BEGIN pk.log_it(1); END;", &[]).is_err());
}

#[test]
fn zero_argument_package_function() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    run(
        &mut session,
        "CREATE OR REPLACE PACKAGE dbsaci_pkg AS FUNCTION answer RETURN NUMBER; END;",
    );
    run(
        &mut session,
        "CREATE OR REPLACE PACKAGE BODY dbsaci_pkg AS FUNCTION answer RETURN NUMBER AS BEGIN RETURN 42; END; END;",
    );
    assert_eq!(
        query(&mut session, "SELECT dbsaci_pkg.answer() FROM DUAL")[0][0],
        "42"
    );
}

#[test]
fn source_headings_keep_comments_and_q_literals() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let heading = |session: &mut trixdb_sql::Session, sql: &str| match session
        .execute(sql, &[])
        .unwrap()
        .outcome
    {
        Outcome::Rows(cursor) => cursor.schema()[0].name.clone(),
        _ => panic!("rows expected"),
    };
    assert_eq!(
        heading(&mut session, "SELECT q'[x]' AS \"AB\" FROM DUAL"),
        "AB"
    );
    assert_eq!(
        heading(&mut session, "SELECT q'[O'Reilly]' FROM DUAL"),
        "Q'[O'REILLY]'"
    );
    assert_eq!(
        heading(&mut session, "SELECT 1 /* it's */ FROM DUAL"),
        "1/*IT'S*/"
    );
}

#[test]
fn oracle_date_expressions_describe_as_date() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "SELECT CURRENT_DATE FROM DUAL",
        "SELECT SYSDATE FROM DUAL",
        "SELECT DATE '2024-01-02' FROM DUAL",
    ] {
        let Outcome::Rows(cursor) = session.execute(sql, &[]).unwrap().outcome else {
            panic!("rows expected");
        };
        assert_eq!(
            cursor.schema()[0].data_type,
            trixdb_core::DataType::Date,
            "{sql}"
        );
    }
}

use trixdb_sql::EngineExt as _;

#[test]
fn left_join_on_in_subquery_preserves_matching_right_rows() {
    // MySQL 8.4.13 with semijoin enabled returns extra matches for this shape.
    // Disabling semijoin agrees with the three-valued SQL predicate below.
    let mut session = Engine::in_memory().unwrap().session(SessionConfig::mysql());
    run(
        &mut session,
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(20))",
    );
    run(
        &mut session,
        "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(20), team_id INT)",
    );
    run(
        &mut session,
        "INSERT INTO teams VALUES (1,'Engineering'),(2,'Sales')",
    );
    run(
        &mut session,
        "INSERT INTO people VALUES (1,'Ada',1),(2,'Grace',1),(3,'Linus',2),(4,'Margaret',NULL)",
    );
    assert_eq!(
        query(
            &mut session,
            "SELECT p.name, t.name FROM people p LEFT JOIN teams t ON t.id=p.team_id AND t.id IN (SELECT q.team_id FROM people q WHERE q.id>2) ORDER BY p.name"
        ),
        vec![
            vec!["Varchar(\"Ada\")", "NULL"],
            vec!["Varchar(\"Grace\")", "NULL"],
            vec!["Varchar(\"Linus\")", "Varchar(\"Sales\")"],
            vec!["Varchar(\"Margaret\")", "NULL"],
        ]
    );
}
