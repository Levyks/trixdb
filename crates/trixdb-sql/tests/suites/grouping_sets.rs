//! GROUP BY WITH ROLLUP, grouping sets and GROUPING() regressions.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, Outcome, Session, SessionConfig, SpillPolicy};

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql} failed: {error}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn int(value: i64) -> Value {
    Value::Int64(value)
}

fn text(value: &str) -> Value {
    Value::Varchar(value.to_string())
}

fn mysql_fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, team_id INT)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO people VALUES (1, 'Ada', 1), (2, 'Grace', 1), (3, 'Linus', 2), (4, 'Margaret', NULL)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE sales (year INT NOT NULL, country VARCHAR(20), product VARCHAR(20), profit INT)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO sales VALUES (2000, 'USA', 'A', 10), (2000, 'USA', 'B', 5), (2000, 'Canada', 'A', 4), (2001, 'USA', 'A', 7)",
            &[],
        )
        .unwrap();
    session
}

#[test]
fn mysql_rollup_adds_superaggregate_null_row() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT team_id, COUNT(*) FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Null, int(1)],
            vec![Value::Null, int(4)],
            vec![int(1), int(2)],
            vec![int(2), int(1)],
        ]
    );
}

#[test]
fn mysql_grouping_distinguishes_null_groups_from_rollup() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT team_id, GROUPING(team_id), COUNT(*) FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Null, int(0), int(1)],
            vec![Value::Null, int(1), int(4)],
            vec![int(1), int(0), int(2)],
            vec![int(2), int(0), int(1)],
        ]
    );
}

#[test]
fn mysql_rollup_multiple_columns_and_grouping_bitmask() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT year, country, product, COUNT(*), GROUPING(year), GROUPING(country), GROUPING(product), GROUPING(year, country, product) \
         FROM sales GROUP BY year, country, product WITH ROLLUP",
    );
    let mut got = rows;
    let mut expected = vec![
        vec![
            Value::Null,
            Value::Null,
            Value::Null,
            int(4),
            int(1),
            int(1),
            int(1),
            int(7),
        ],
        vec![
            int(2000),
            Value::Null,
            Value::Null,
            int(3),
            int(0),
            int(1),
            int(1),
            int(3),
        ],
        vec![
            int(2000),
            text("Canada"),
            Value::Null,
            int(1),
            int(0),
            int(0),
            int(1),
            int(1),
        ],
        vec![
            int(2000),
            text("Canada"),
            text("A"),
            int(1),
            int(0),
            int(0),
            int(0),
            int(0),
        ],
        vec![
            int(2000),
            text("USA"),
            Value::Null,
            int(2),
            int(0),
            int(0),
            int(1),
            int(1),
        ],
        vec![
            int(2000),
            text("USA"),
            text("A"),
            int(1),
            int(0),
            int(0),
            int(0),
            int(0),
        ],
        vec![
            int(2000),
            text("USA"),
            text("B"),
            int(1),
            int(0),
            int(0),
            int(0),
            int(0),
        ],
        vec![
            int(2001),
            Value::Null,
            Value::Null,
            int(1),
            int(0),
            int(1),
            int(1),
            int(3),
        ],
        vec![
            int(2001),
            text("USA"),
            Value::Null,
            int(1),
            int(0),
            int(0),
            int(1),
            int(1),
        ],
        vec![
            int(2001),
            text("USA"),
            text("A"),
            int(1),
            int(0),
            int(0),
            int(0),
            int(0),
        ],
    ];
    // Compare as multisets using a stable string key; without ORDER BY the
    // query has no guaranteed output order.
    let key = |row: &Vec<Value>| format!("{:?}|{:?}|{:?}|{:?}", row[0], row[1], row[2], &row[4..]);
    got.sort_by_key(key);
    expected.sort_by_key(key);
    assert_eq!(got, expected);
}

#[test]
fn mysql_rollup_having_alternative_syntax_and_expression_keys() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT year, COUNT(*) FROM sales GROUP BY ROLLUP(year) HAVING GROUPING(year) = 1",
    );
    assert_eq!(rows, vec![vec![Value::Null, int(4)]]);

    assert_eq!(
        rows_of(
            &mut session,
            "SELECT team_id, COUNT(*) FROM people GROUP BY ROLLUP(team_id) ORDER BY team_id",
        ),
        rows_of(
            &mut session,
            "SELECT team_id, COUNT(*) FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id",
        )
    );

    // A computed grouping expression whose input is NOT NULL still becomes
    // NULL in the super-aggregate row.
    let rows = rows_of(
        &mut session,
        "SELECT year + 1, GROUPING(year + 1), COUNT(*) FROM sales GROUP BY year + 1 WITH ROLLUP ORDER BY year + 1",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Null, int(1), int(4)],
            vec![int(2001), int(0), int(3)],
            vec![int(2002), int(0), int(1)],
        ]
    );
}

#[test]
fn mysql_rollup_with_window_uses_grouped_rows() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT team_id, COUNT(*), COUNT(*) OVER () FROM people GROUP BY team_id WITH ROLLUP ORDER BY team_id",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Null, int(1), int(4)],
            vec![Value::Null, int(4), int(4)],
            vec![int(1), int(2), int(4)],
            vec![int(2), int(1), int(4)],
        ]
    );
}

#[test]
fn mysql_order_by_grouping_and_validation_errors() {
    let mut session = mysql_fixture();
    let rows = rows_of(
        &mut session,
        "SELECT year, COUNT(*) FROM sales GROUP BY year WITH ROLLUP ORDER BY GROUPING(year) DESC, year",
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Null, int(4)],
            vec![int(2000), int(3)],
            vec![int(2001), int(1)],
        ]
    );

    let error = session
        .execute(
            "SELECT GROUPING(country) FROM sales GROUP BY year WITH ROLLUP",
            &[],
        )
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 3580, "{error:?}");

    let error = session
        .execute("SELECT GROUPING(year) FROM sales GROUP BY year", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1111, "{error:?}");

    let error = session
        .execute(
            "SELECT GROUPING(1) FROM sales GROUP BY year WITH ROLLUP",
            &[],
        )
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1210, "{error:?}");

    let error = session
        .execute(
            "SELECT country, COUNT(*) FROM sales GROUP BY year WITH ROLLUP",
            &[],
        )
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1055, "{error:?}");
}

#[test]
fn mysql_rollup_spill_path_matches_in_memory() {
    let temp = tempfile::tempdir().unwrap();
    let mut policy = SpillPolicy::new(temp.path());
    policy.max_file_bytes = 180;
    policy.max_total_bytes = 1_000_000;
    policy.max_files = 128;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::mysql();
    config.operator_budget_bytes = 512;
    config.spill = Some(policy);
    let mut spilled = Engine::in_memory().unwrap().session(config);
    spilled
        .execute("CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT)", &[])
        .unwrap();
    spilled
        .execute(
            "INSERT INTO t VALUES (1, 1, 10), (2, 1, 20), (3, 2, 30), (4, NULL, 40), (5, 2, 50)",
            &[],
        )
        .unwrap();
    let got = rows_of(
        &mut spilled,
        "SELECT k, GROUPING(k), COUNT(*) FROM t GROUP BY k WITH ROLLUP ORDER BY k",
    );
    let expected = vec![
        vec![Value::Null, int(0), int(1)],
        vec![Value::Null, int(1), int(5)],
        vec![int(1), int(0), int(2)],
        vec![int(2), int(0), int(2)],
    ];
    assert_eq!(got, expected);
}

#[test]
fn oracle_group_by_cube_and_grouping_sets_use_same_engine() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t (a NUMBER, b NUMBER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 10), (1, 20), (2, 10)", &[])
        .unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT a, b, COUNT(*) FROM t GROUP BY CUBE(a, b)",
    );
    // Three detail groups, the (a), (b) and () grouping sets: 3+2+2+1 rows.
    assert_eq!(rows.len(), 8, "{rows:?}");
    let rows = rows_of(
        &mut session,
        "SELECT a, b, COUNT(*) FROM t GROUP BY GROUPING SETS ((a, b), (a), ())",
    );
    // Detail rows (1,10), (1,20), (2,10); the two a-only groups; grand total.
    assert_eq!(rows.len(), 6, "{rows:?}");
}
