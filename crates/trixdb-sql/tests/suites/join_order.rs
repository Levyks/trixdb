//! Inner joins run in the order their inputs call for, and give the rows the
//! written order would.

use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt as _, Session, SessionConfig};

fn mysql(engine: &Engine) -> Session {
    engine.session(SessionConfig::mysql())
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let result = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows");
    };
    let rows = rows.into_rows().unwrap();
    rows.into_iter().map(|row| row.values).collect()
}

fn ints(rows: Vec<Vec<Value>>) -> Vec<Vec<Option<i64>>> {
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| match value {
                    Value::Int64(value) => Some(value),
                    Value::Null => None,
                    other => panic!("not an integer: {other:?}"),
                })
                .collect()
        })
        .collect()
}

/// `customers` <- `orders` <- `lines`, 3000 rows each: their product would
/// never finish.
fn shop(engine: &Engine) -> Session {
    let mut session = mysql(engine);
    for sql in [
        "CREATE TABLE customers (id BIGINT PRIMARY KEY, name BIGINT NOT NULL)",
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer BIGINT NOT NULL)",
        "CREATE TABLE lines_ (id BIGINT PRIMARY KEY, order_id BIGINT NOT NULL)",
        "CREATE INDEX orders_customer ON orders (customer)",
        "CREATE INDEX lines_order ON lines_ (order_id)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for start in (1..=3000).step_by(500) {
        for (table, other) in [("customers", 7), ("orders", 1), ("lines_", 1)] {
            let values: Vec<String> = (start..start + 500)
                .map(|id| format!("({id},{})", id * other))
                .collect();
            session
                .execute(
                    &format!("INSERT INTO {table} VALUES {}", values.join(",")),
                    &[],
                )
                .unwrap();
        }
    }
    session.commit().unwrap();
    session
}

#[test]
fn tables_joined_by_where_are_not_multiplied() {
    let engine = Engine::in_memory().unwrap();
    let mut session = shop(&engine);
    assert_eq!(
        ints(rows(
            &mut session,
            "SELECT COUNT(*) FROM lines_ l, customers c, orders o \
             WHERE o.id = l.order_id AND c.id = o.customer",
        ))[0][0],
        Some(3000)
    );
    // The columns stay where the query put them.
    assert_eq!(
        ints(rows(
            &mut session,
            "SELECT * FROM lines_ l, orders o, customers c \
             WHERE o.id = l.order_id AND customer = c.id AND c.id = 9",
        )),
        [[9, 9, 9, 9, 9, 63].map(Some)]
    );
}

#[test]
fn a_selected_row_drives_the_join_without_statistics() {
    let engine = Engine::in_memory().unwrap();
    let mut session = shop(&engine);
    for sql in [
        "EXPLAIN SELECT l.id FROM lines_ l JOIN orders o ON o.id = l.order_id \
         JOIN customers c ON c.id = o.customer WHERE c.id = 9",
        "EXPLAIN SELECT l.id FROM lines_ l, orders o, customers c \
         WHERE o.id = l.order_id AND c.id = o.customer AND c.id = 9",
    ] {
        let plan = format!("{:?}", rows(&mut session, sql)).to_uppercase();
        let at = |table: &str| {
            plan.find(table)
                .unwrap_or_else(|| panic!("{table} is not in {plan}"))
        };
        assert!(
            at("CUSTOMERS") < at("ORDERS") && at("ORDERS") < at("LINES_"),
            "{sql}: {plan}"
        );
    }
}

#[test]
fn a_key_of_another_table_is_still_sorted_by() {
    let engine = Engine::in_memory().unwrap();
    let mut session = mysql(&engine);
    for sql in [
        "CREATE TABLE big (id BIGINT PRIMARY KEY, small_id BIGINT NOT NULL)",
        "CREATE TABLE small (id BIGINT PRIMARY KEY, k BIGINT NOT NULL, UNIQUE KEY (k))",
        "CREATE INDEX big_small ON big (small_id)",
        "INSERT INTO small VALUES (1, 30), (2, 20), (3, 10)",
        "INSERT INTO big VALUES (1, 3), (2, 2), (3, 1), (4, 3)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for (order, expected) in [
        ("b.id", vec![1, 2, 3, 4]),
        ("s.id, b.id", vec![3, 2, 1, 4]),
        ("s.k, b.id", vec![1, 4, 2, 3]),
    ] {
        let sql = format!(
            "SELECT b.id FROM big b JOIN small s ON s.id = b.small_id \
             WHERE s.id BETWEEN 1 AND 3 ORDER BY {order}"
        );
        let got: Vec<i64> = ints(rows(&mut session, &sql))
            .into_iter()
            .map(|row| row[0].unwrap())
            .collect();
        assert_eq!(got, expected, "{sql}");
    }
}

/// xorshift, so a failure can be run again.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

type Row = [Option<i64>; 3];

/// One condition, on table and column of each side.
#[derive(Clone, Copy)]
enum Condition {
    Columns((usize, usize), &'static str, (usize, usize)),
    Value((usize, usize), &'static str, i64),
}

impl Condition {
    fn sql(self) -> String {
        let column =
            |(table, column): (usize, usize)| format!("t{table}.{}", ["id", "a", "b"][column]);
        match self {
            Self::Columns(left, op, right) => format!("{} {op} {}", column(left), column(right)),
            Self::Value(left, op, value) => format!("{} {op} {value}", column(left)),
        }
    }

    fn last_table(self) -> usize {
        match self {
            Self::Columns(left, _, right) => left.0.max(right.0),
            Self::Value(left, ..) => left.0,
        }
    }

    fn holds(self, joined: &[Row]) -> bool {
        let (left, op, right) = match self {
            Self::Columns(left, op, right) => (left, op, joined[right.0][right.1]),
            Self::Value(left, op, value) => (left, op, Some(value)),
        };
        let (Some(left), Some(right)) = (joined[left.0][left.1], right) else {
            return false;
        };
        match op {
            "=" => left == right,
            "<" => left < right,
            _ => left >= right,
        }
    }
}

#[test]
fn any_order_gives_the_rows_of_the_written_one() {
    let engine = Engine::in_memory().unwrap();
    let mut session = mysql(&engine);
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut tables: Vec<Vec<Row>> = Vec::new();
    for table in 0..5 {
        session
            .execute(
                &format!("CREATE TABLE t{table} (id BIGINT PRIMARY KEY, a BIGINT, b BIGINT)"),
                &[],
            )
            .unwrap();
        if table % 2 == 0 {
            session
                .execute(&format!("CREATE INDEX t{table}_a ON t{table} (a)"), &[])
                .unwrap();
        }
        let content: Vec<Row> = (0..[12, 5, 9, 3, 7][table])
            .map(|id| {
                let mut value = || match random.below(8) {
                    0 => None,
                    value => Some(value as i64),
                };
                [Some(id), value(), value()]
            })
            .collect();
        for row in &content {
            let bind = |value: Option<i64>| value.map_or(Value::Null, Value::Int64);
            session
                .execute(
                    &format!("INSERT INTO t{table} VALUES (?, ?, ?)"),
                    &row.map(bind),
                )
                .unwrap();
        }
        tables.push(content);
    }
    for round in 0..600 {
        let count = 2 + random.below(4) as usize;
        let mut on: Vec<Vec<Condition>> = vec![Vec::new(); count];
        let mut filter = Vec::new();
        for (table, on) in on.iter_mut().enumerate().skip(1) {
            for _ in 0..1 + random.below(2) {
                let other = random.below(table as u64) as usize;
                let op = ["=", "=", "=", "<"][random.below(4) as usize];
                let condition = Condition::Columns(
                    (table, random.below(3) as usize),
                    op,
                    (other, random.below(3) as usize),
                );
                if random.below(2) == 0 {
                    on.push(condition);
                } else {
                    filter.push(condition);
                }
            }
        }
        for _ in 0..random.below(3) {
            filter.push(Condition::Value(
                (
                    random.below(count as u64) as usize,
                    random.below(3) as usize,
                ),
                ["=", ">="][random.below(2) as usize],
                random.below(8) as i64,
            ));
        }
        let outer = (random.below(4) == 0).then(|| 1 + random.below(count as u64 - 1) as usize);
        let list = |conditions: &[Condition]| {
            conditions
                .iter()
                .map(|condition| condition.sql())
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        let mut sql = "SELECT * FROM t0".to_string();
        for table in 1..count {
            sql += &if outer == Some(table) {
                let on = if on[table].is_empty() {
                    "1 = 1".into()
                } else {
                    list(&on[table])
                };
                format!(" LEFT JOIN t{table} ON {on}")
            } else if on[table].is_empty() {
                format!(" CROSS JOIN t{table}")
            } else {
                format!(" JOIN t{table} ON {}", list(&on[table]))
            };
        }
        if !filter.is_empty() {
            sql += &format!(" WHERE {}", list(&filter));
        }

        let mut expected: Vec<Vec<Row>> = tables[0].iter().map(|row| vec![*row]).collect();
        for table in 1..count {
            let mut next = Vec::new();
            for left in expected {
                let before = next.len();
                for right in &tables[table] {
                    let mut joined = left.clone();
                    joined.push(*right);
                    if on[table].iter().all(|condition| {
                        assert!(condition.last_table() <= table);
                        condition.holds(&joined)
                    }) {
                        next.push(joined);
                    }
                }
                if outer == Some(table) && next.len() == before {
                    let mut joined = left;
                    joined.push([None; 3]);
                    next.push(joined);
                }
            }
            expected = next;
        }
        expected.retain(|joined| filter.iter().all(|condition| condition.holds(joined)));
        let mut expected: Vec<Vec<Option<i64>>> =
            expected.into_iter().map(|joined| joined.concat()).collect();
        expected.sort();
        let mut got = ints(rows(&mut session, &sql));
        got.sort();
        assert_eq!(got, expected, "round {round}: {sql}");
    }
}

/// A semi-join over a whole table reads only the rows its few keys name.
fn narrowing(engine: &Engine) {
    let mut session = shop(engine);
    for sql in [
        "CREATE TABLE wanted (id BIGINT PRIMARY KEY, v BIGINT, w VARCHAR(20))",
        "INSERT INTO wanted VALUES (1, 40, 'x'), (2, 40, 'x'), (3, 2999, 'y'), (4, NULL, 'y'), (5, 70000, 'x')",
        "CREATE TABLE parts (a BIGINT, b BIGINT, c BIGINT, PRIMARY KEY (a, b))",
        "CREATE INDEX parts_c ON parts (c DESC, b)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for start in (0..2000).step_by(500) {
        let values: Vec<String> = (start..start + 500)
            .map(|id| format!("({},{},{})", id / 2, id % 2, id % 1000))
            .collect();
        session
            .execute(
                &format!("INSERT INTO parts VALUES {}", values.join(",")),
                &[],
            )
            .unwrap();
    }
    session.commit().unwrap();
    // Own uncommitted rows are seen too.
    session
        .execute("INSERT INTO orders VALUES (9000, 40)", &[])
        .unwrap();
    for (sql, narrowed, expected) in [
        (
            "SELECT id FROM orders WHERE id IN (SELECT v FROM wanted)",
            true,
            vec![40, 2999],
        ),
        (
            "SELECT id FROM orders WHERE customer IN (SELECT v FROM wanted)",
            true,
            vec![40, 2999, 9000],
        ),
        (
            "SELECT id FROM orders WHERE customer IN (SELECT v FROM wanted) AND id > 50 ORDER BY id DESC",
            true,
            vec![9000, 2999],
        ),
        (
            "SELECT o.id FROM orders o WHERE EXISTS (SELECT 1 FROM wanted w WHERE w.v = o.customer AND w.w = 'x')",
            true,
            vec![40, 9000],
        ),
        (
            "SELECT b FROM parts WHERE a IN (SELECT v FROM wanted) AND c < 500",
            true,
            vec![0, 1],
        ),
        (
            "SELECT a FROM parts WHERE c IN (SELECT v FROM wanted) AND b = 0",
            true,
            vec![20, 520],
        ),
        (
            "SELECT l.id FROM lines_ l LEFT JOIN orders o ON o.id = l.order_id \
             WHERE l.order_id IN (SELECT v FROM wanted)",
            true,
            vec![40, 2999],
        ),
        // Too many keys, no usable key, or the rows without a match.
        (
            "SELECT COUNT(*) FROM orders WHERE customer IN (SELECT id FROM customers)",
            false,
            vec![3001],
        ),
        (
            "SELECT COUNT(*) FROM customers WHERE name IN (SELECT v FROM wanted)",
            false,
            vec![0],
        ),
        (
            "SELECT COUNT(*) FROM orders WHERE customer NOT IN (SELECT v FROM wanted WHERE v IS NOT NULL)",
            false,
            vec![2998],
        ),
    ] {
        let before = session.plan_stats().narrowed_scans;
        let mut got: Vec<i64> = ints(rows(&mut session, sql))
            .into_iter()
            .map(|row| row[0].unwrap())
            .collect();
        let mut expected = expected;
        if !sql.contains("ORDER BY") {
            got.sort_unstable();
            expected.sort_unstable();
        }
        assert_eq!(got, expected, "{sql}");
        let used = session.plan_stats().narrowed_scans - before;
        assert_eq!(used, u64::from(narrowed), "{sql}");
    }
}

#[test]
fn a_semi_join_reads_only_the_index_that_holds_all_it_needs() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE wanted (v NUMBER(10))",
        "CREATE TABLE sales (id NUMBER(10) PRIMARY KEY, buyer NUMBER(10), kind NUMBER(10), note VARCHAR2(20))",
        "CREATE INDEX sales_other ON sales (buyer)",
        "CREATE INDEX sales_buyer ON sales (buyer DESC, kind)",
        "INSERT INTO wanted VALUES (5)",
        "INSERT INTO wanted VALUES (3)",
        "INSERT INTO wanted VALUES (77)",
        "INSERT INTO wanted VALUES (NULL)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 0..2000 {
        let buyer = if id % 7 == 0 {
            "NULL".into()
        } else {
            (id % 100).to_string()
        };
        session
            .execute(
                &format!(
                    "INSERT INTO sales VALUES ({id}, {buyer}, {}, 'n{id}')",
                    id % 2
                ),
                &[],
            )
            .unwrap();
    }
    session.commit().unwrap();
    // Own uncommitted changes are seen too.
    session
        .execute("DELETE FROM sales WHERE id = 105", &[])
        .unwrap();
    session
        .execute("DELETE FROM sales WHERE id = 103", &[])
        .unwrap();
    session
        .execute("INSERT INTO sales VALUES (2500, 3, 1, 'x')", &[])
        .unwrap();
    let matching: Vec<i64> = (0..2000)
        .filter(|id| id % 7 != 0 && [3, 5, 77].contains(&(id % 100)) && *id != 103)
        .chain([2500])
        .collect();
    for (sql, covered, expected) in [
        (
            "SELECT id FROM sales WHERE buyer IN (SELECT v FROM wanted)",
            true,
            matching.clone(),
        ),
        (
            "SELECT id FROM sales WHERE buyer IN (SELECT v FROM wanted) AND kind = 0",
            true,
            matching
                .iter()
                .copied()
                .filter(|id| id % 2 == 0 && *id != 2500)
                .collect(),
        ),
        (
            "SELECT COUNT(*) FROM sales WHERE buyer IN (SELECT v FROM wanted)",
            true,
            vec![matching.len() as i64],
        ),
        (
            "SELECT id FROM sales WHERE buyer IN (SELECT v FROM wanted) AND note <> 'n3'",
            false,
            matching.iter().copied().filter(|id| *id != 3).collect(),
        ),
    ] {
        let before = session.plan_stats();
        // In row order without being asked for it, as a whole scan is.
        let got: Vec<i64> = ints(rows(&mut session, sql))
            .into_iter()
            .map(|row| row[0].unwrap())
            .collect();
        assert_eq!(got, expected, "{sql}");
        let after = session.plan_stats();
        assert_eq!(after.narrowed_scans - before.narrowed_scans, 1, "{sql}");
        let used = after.covering_index_scans - before.covering_index_scans;
        assert_eq!(used, u64::from(covered), "{sql}");
    }
}

#[test]
fn a_semi_join_reads_the_rows_its_keys_name_in_memory() {
    narrowing(&Engine::in_memory().unwrap());
}

#[test]
fn a_semi_join_reads_the_rows_its_keys_name_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    narrowing(&Engine::open(dir.path().join("db")).unwrap());
}
