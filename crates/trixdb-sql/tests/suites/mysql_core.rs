//! MySQL core SQL and DML semantics verified against MySQL 8.4.

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn session() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL)",
        "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL, team_id INT, FOREIGN KEY (team_id) REFERENCES teams(id))",
        "INSERT INTO teams VALUES (1, 'Engineering'), (2, 'Sales')",
        "INSERT INTO people VALUES (1, 'Ada', 1), (2, 'Grace', 1), (3, 'Linus', 2)",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    session
}

fn run(session: &mut Session, sql: &str) -> Outcome {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = run(session, sql) else {
        panic!("rows expected for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn code(session: &mut Session, sql: &str) -> u16 {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: succeeded"),
        Err(error) => trixdb_sql::mysql::code(&error),
    }
}

#[test]
fn mysql_utf8mb3_headings_and_date_text() {
    let mut s = session();
    let Outcome::Rows(cursor) = run(&mut s, "SELECT '😀', LENGTH('😀')") else {
        panic!("rows expected");
    };
    assert_eq!(cursor.schema()[0].name, "?");
    assert_eq!(cursor.schema()[1].name, "LENGTH('?')");
    assert_eq!(
        rows(
            &mut s,
            "SELECT DATE '2024-01-02' AS d UNION SELECT 'x' ORDER BY d"
        ),
        vec![
            vec![Value::Varchar("2024-01-02".into())],
            vec![Value::Varchar("x".into())],
        ]
    );
}

#[test]
fn mysql_binary_literals_and_quoted_interval() {
    let mut s = session();
    assert_eq!(
        rows(&mut s, "SELECT 0b1010 = b'1010', B'1010', HEX(0b1010)"),
        vec![vec![
            Value::Bool(true),
            Value::Bytes(vec![10]),
            Value::Varchar("0A".into()),
        ]]
    );
    // The prefix of `0b1010` is lower case; `0B1010` is a name.
    assert_eq!(code(&mut s, "SELECT 0B1010"), 1054);
    assert_eq!(code(&mut s, "SELECT `INTERVAL`(5, 1, 3, 7)"), 1630);
}

#[test]
fn mysql_dual_star_and_order_by_aggregate_errors() {
    let mut s = session();
    assert_eq!(code(&mut s, "SELECT * FROM dual"), 1096);
    assert_eq!(
        code(&mut s, "SELECT 1 AS one FROM people ORDER BY COUNT(*)"),
        3029
    );
}

#[test]
fn mysql_distinct_order_and_parenthesized_union() {
    let mut s = session();
    assert_eq!(
        rows(
            &mut s,
            "SELECT DISTINCT team_id FROM people ORDER BY team_id + 1"
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)],]
    );
    assert_eq!(
        rows(
            &mut s,
            "(SELECT id FROM teams) UNION (SELECT team_id FROM people WHERE team_id IS NOT NULL) ORDER BY id LIMIT 3"
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)],]
    );
}

#[test]
fn mysql_straight_join_and_unknown_schema_table_codes() {
    let mut s = session();
    assert_eq!(
        rows(
            &mut s,
            "SELECT t.id FROM teams t STRAIGHT_JOIN people p ON p.team_id = t.id ORDER BY p.id LIMIT 2"
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(1)]]
    );
    assert_eq!(code(&mut s, "SELECT * FROM missing_schema.t"), 1049);
    assert_eq!(
        code(&mut s, "SELECT * FROM information_schema.no_such_table"),
        1109
    );
}

#[test]
fn mysql_ctas_null_is_1048_and_replace_parent_fk_is_1451() {
    let mut s = session();
    run(&mut s, "CREATE TABLE ctas AS SELECT id, name FROM teams");
    assert_eq!(
        code(&mut s, "INSERT INTO ctas (name, id) VALUES (NULL, 4)"),
        1048
    );
    assert_eq!(
        code(&mut s, "REPLACE INTO teams VALUES (1, 'Replaced')"),
        1451
    );
    assert_eq!(
        rows(&mut s, "SELECT name FROM teams WHERE id = 1"),
        vec![vec![Value::Varchar("Engineering".into())]]
    );
}

#[test]
fn mysql_correlated_aggregate_metadata_and_lateral_not_null() {
    let mut s = session();
    let Outcome::Rows(cursor) = run(
        &mut s,
        "SELECT t.name, (SELECT COUNT(*) FROM people p WHERE p.team_id = t.id) AS c FROM teams t ORDER BY t.id",
    ) else {
        panic!("rows expected");
    };
    assert!(
        cursor.schema()[0].nullable,
        "MySQL marks outer column nullable"
    );
    let Outcome::Rows(cursor) = run(
        &mut s,
        "SELECT t.id, p.id AS pid, d.s FROM teams t, people p, LATERAL (SELECT t.id * 10 + p.id AS s FROM teams x WHERE x.id = 1) d WHERE p.team_id = t.id ORDER BY t.id, p.id",
    ) else {
        panic!("rows expected");
    };
    assert!(
        !cursor.schema()[2].nullable,
        "lateral expression keeps NOT NULL"
    );
}

#[test]
fn mysql_last_insert_id_expression_sets_session_in_snapshot_path() {
    let mut s = session();
    assert_eq!(
        rows(&mut s, "SELECT LAST_INSERT_ID(42)"),
        vec![vec![Value::Int64(42)]]
    );
    assert_eq!(
        rows(&mut s, "SELECT LAST_INSERT_ID()"),
        vec![vec![Value::Int64(42)]]
    );
}

#[test]
fn mysql_kill_and_file_transfer_refusals() {
    let mut s = session();
    assert_eq!(code(&mut s, "KILL 999999"), 1094);
    assert_eq!(
        code(
            &mut s,
            "LOAD DATA INFILE '/nonexistent/trixdb-load.txt' INTO TABLE teams"
        ),
        1290
    );
    assert_eq!(
        code(
            &mut s,
            "SELECT id, name FROM teams INTO OUTFILE '/nonexistent/trixdb-out.txt'"
        ),
        1290
    );
}

/// One prepared statement whose binds are compared with columns reuses its
/// plan across values of every width, and each execution still answers for
/// its own values: short and long integers in an IN list, a text key of any
/// length, and a projected bind, which keeps its own width.
#[test]
fn compared_binds_of_any_width_answer_for_their_values() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE wb (id BIGINT PRIMARY KEY, code VARCHAR(40), n INT)",
    );
    run(
        &mut s,
        "INSERT INTO wb VALUES (5, 'ab', 1), (12345, 'abcdefghij', 2), \
         (9876543210123, 'x', 3), (7, 'abcdefghijabcdefghij', 4)",
    );
    let prepared = s
        .prepare("SELECT id, ? FROM wb WHERE (id IN (?, ?) OR code = ?) AND n BETWEEN ? AND ? ORDER BY id")
        .unwrap();
    let run_with = |s: &mut Session, binds: Vec<Value>| -> Vec<Vec<Value>> {
        match s.execute_prepared(&prepared, &binds).unwrap().outcome {
            Outcome::Rows(cursor) => cursor
                .into_rows()
                .unwrap()
                .into_iter()
                .map(|row| row.values)
                .collect(),
            _ => panic!("rows expected"),
        }
    };
    let text = |text: &str| Value::Varchar(text.into());
    assert_eq!(
        run_with(
            &mut s,
            vec![
                text("p"),
                Value::Int64(5),
                Value::Int64(9876543210123),
                text("zz"),
                Value::Int64(0),
                Value::Int64(9)
            ]
        ),
        vec![
            vec![Value::Int64(5), text("p")],
            vec![Value::Int64(9876543210123), text("p")]
        ]
    );
    assert_eq!(
        run_with(
            &mut s,
            vec![
                text("projected"),
                Value::Int64(12345),
                Value::Int64(1),
                text("abcdefghijabcdefghij"),
                Value::Int64(2),
                Value::Int64(40)
            ]
        ),
        vec![
            vec![Value::Int64(7), text("projected")],
            vec![Value::Int64(12345), text("projected")]
        ]
    );
    assert_eq!(
        run_with(
            &mut s,
            vec![
                text("q"),
                Value::Int64(-1),
                Value::Int64(123456789012345),
                text("ab"),
                Value::Int64(1),
                Value::Int64(1)
            ]
        ),
        vec![vec![Value::Int64(5), text("q")]]
    );
}
