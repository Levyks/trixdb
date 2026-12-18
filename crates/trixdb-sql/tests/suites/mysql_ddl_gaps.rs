//! MySQL 8.4 DDL and schema semantics from the differential baseline gaps.

use trixdb_core::{DbError, FaultContext, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn session() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL)",
        "INSERT INTO teams VALUES (1, 'Engineering'), (2, 'Sales'), (3, 'Marketing')",
        "USE `default`",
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

fn error(session: &mut Session, sql: &str) -> DbError {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: succeeded"),
        Err(error) => error,
    }
}

fn code(session: &mut Session, sql: &str) -> u16 {
    trixdb_sql::mysql::code(&error(session, sql))
}

fn mysql_text(error: &DbError) -> String {
    trixdb_sql::mysql::diagnose(error, &FaultContext::default(), &Default::default()).text
}

fn text(value: &Value) -> &str {
    match value {
        Value::Varchar(text) => text,
        other => panic!("text expected, got {other:?}"),
    }
}

#[test]
fn ctas_keeps_source_not_null_and_reports_1048() {
    let mut s = session();
    s.execute(
        "CREATE TABLE ddl_ctas6 AS SELECT id, name, id + 1 AS n FROM teams",
        &[],
    )
    .unwrap();
    let nullable: Vec<(String, String)> = rows(
        &mut s,
        "SELECT COLUMN_NAME, IS_NULLABLE FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = 'ddl_ctas6' ORDER BY ORDINAL_POSITION",
    )
    .into_iter()
    .map(|row| (text(&row[0]).to_string(), text(&row[1]).to_string()))
    .collect();
    assert_eq!(
        nullable,
        vec![
            ("id".to_string(), "NO".to_string()),
            ("name".to_string(), "NO".to_string()),
            ("n".to_string(), "NO".to_string()),
        ]
    );
    let failure = error(&mut s, "INSERT INTO ddl_ctas6 (name, n) VALUES (NULL, 1)");
    assert_eq!(trixdb_sql::mysql::code(&failure), 1048);
    assert_eq!(mysql_text(&failure), "Column 'name' cannot be null");
    run(
        &mut s,
        "INSERT INTO ddl_ctas6 (id, name, n) VALUES (4, 'Ops', 5)",
    );
    assert_eq!(
        rows(&mut s, "SELECT id, name, n FROM ddl_ctas6 ORDER BY id"),
        vec![
            vec![
                Value::Int64(1),
                Value::Varchar("Engineering".into()),
                Value::Int64(2),
            ],
            vec![
                Value::Int64(2),
                Value::Varchar("Sales".into()),
                Value::Int64(3),
            ],
            vec![
                Value::Int64(3),
                Value::Varchar("Marketing".into()),
                Value::Int64(4),
            ],
            vec![
                Value::Int64(4),
                Value::Varchar("Ops".into()),
                Value::Int64(5),
            ],
        ]
    );
}

#[test]
fn alter_add_default_current_timestamp_uses_the_statement_clock() {
    let mut s = session();
    run(&mut s, "SET timestamp = 1700000000");
    run(
        &mut s,
        "ALTER TABLE teams ADD COLUMN created_at DATETIME DEFAULT CURRENT_TIMESTAMP",
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT COUNT(*) FROM teams WHERE created_at = '2023-11-14 22:13:20'"
        ),
        vec![vec![Value::Int64(3)]]
    );
    run(&mut s, "SET timestamp = 1700000100");
    run(&mut s, "INSERT INTO teams (id, name) VALUES (4, 'Ops')");
    assert_eq!(
        rows(&mut s, "SELECT created_at FROM teams WHERE id = 4"),
        vec![vec![Value::Timestamp(1_700_000_100_000_000)]]
    );
}

#[test]
fn column_on_update_current_timestamp_refreshes_only_changed_rows() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE ddl_ts (id INT PRIMARY KEY, v INT, \
         at TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)",
    );
    run(
        &mut s,
        "INSERT INTO ddl_ts VALUES (1, 1, '2024-01-01 00:00:00')",
    );
    run(&mut s, "SET timestamp = 1700000000");
    run(&mut s, "UPDATE ddl_ts SET v = 2 WHERE id = 1");
    assert_eq!(
        rows(&mut s, "SELECT at FROM ddl_ts WHERE id = 1"),
        vec![vec![Value::Timestamp(1_700_000_000_000_000)]]
    );
    // A statement that changes nothing leaves the automatic value alone.
    run(&mut s, "SET timestamp = 1700000100");
    run(&mut s, "UPDATE ddl_ts SET v = 2 WHERE id = 1");
    assert_eq!(
        rows(&mut s, "SELECT at FROM ddl_ts WHERE id = 1"),
        vec![vec![Value::Timestamp(1_700_000_000_000_000)]]
    );
    // An explicit assignment to the column suppresses the automatic one.
    run(&mut s, "SET timestamp = 1700000200");
    run(
        &mut s,
        "UPDATE ddl_ts SET v = 3, at = '2023-01-01 00:00:00' WHERE id = 1",
    );
    assert_eq!(
        rows(&mut s, "SELECT at FROM ddl_ts WHERE id = 1"),
        vec![vec![Value::Timestamp(
            trixdb_core::datetime::parse_timestamp("2023-01-01 00:00:00").unwrap()
        )]]
    );
}

#[test]
fn invisible_index_metadata_and_show_create() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE ddl_inv (a INT, INDEX ix_inv (a) INVISIBLE)",
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT INDEX_NAME, IS_VISIBLE FROM information_schema.statistics \
             WHERE table_schema = DATABASE() AND table_name = 'ddl_inv'"
        ),
        vec![vec![
            Value::Varchar("ix_inv".into()),
            Value::Varchar("NO".into()),
        ]]
    );
    let Outcome::Rows(cursor) = run(&mut s, "SHOW CREATE TABLE ddl_inv") else {
        panic!("rows expected");
    };
    let ddl = cursor.into_rows().unwrap()[0].values[1].clone();
    assert!(
        text(&ddl).contains("/*!80000 INVISIBLE */"),
        "{}",
        text(&ddl)
    );

    run(&mut s, "CREATE TABLE ddl_inv2 (a INT)");
    run(
        &mut s,
        "CREATE INDEX ix_standalone ON ddl_inv2 (a) INVISIBLE",
    );
    run(&mut s, "CREATE INDEX ix_visible ON ddl_inv2 (a)");
    assert_eq!(
        rows(
            &mut s,
            "SELECT INDEX_NAME, IS_VISIBLE FROM information_schema.statistics \
             WHERE table_name = 'ddl_inv2' ORDER BY INDEX_NAME"
        ),
        vec![
            vec![
                Value::Varchar("ix_standalone".into()),
                Value::Varchar("NO".into()),
            ],
            vec![
                Value::Varchar("ix_visible".into()),
                Value::Varchar("YES".into()),
            ],
        ]
    );
}

#[test]
fn rename_table_multi_entry_swap_is_sequential_and_atomic() {
    let mut s = session();
    for sql in [
        "CREATE TABLE ddl_ra (id INT PRIMARY KEY)",
        "CREATE TABLE ddl_rb (id INT PRIMARY KEY)",
        "INSERT INTO ddl_ra VALUES (1)",
        "INSERT INTO ddl_rb VALUES (2)",
    ] {
        run(&mut s, sql);
    }
    // MySQL 8.4 rejects a direct swap because the first target is occupied.
    let failure = error(&mut s, "RENAME TABLE ddl_ra TO ddl_rb, ddl_rb TO ddl_ra");
    assert_eq!(trixdb_sql::mysql::code(&failure), 1050);
    assert_eq!(mysql_text(&failure), "Table 'ddl_rb' already exists");
    assert_eq!(
        rows(&mut s, "SELECT id FROM ddl_ra"),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM ddl_rb"),
        vec![vec![Value::Int64(2)]]
    );

    // The temporary-name form frees every target before it is reused.
    run(
        &mut s,
        "RENAME TABLE ddl_ra TO ddl_tmp, ddl_rb TO ddl_ra, ddl_tmp TO ddl_rb",
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT (SELECT id FROM ddl_ra), (SELECT id FROM ddl_rb)"
        ),
        vec![vec![Value::Int64(2), Value::Int64(1)]]
    );

    // A failure after an earlier entry succeeded leaves every name unchanged.
    run(&mut s, "CREATE TABLE ddl_rc (id INT PRIMARY KEY)");
    run(&mut s, "INSERT INTO ddl_rc VALUES (3)");
    let failure = error(
        &mut s,
        "RENAME TABLE ddl_ra TO ddl_moved, ddl_rc TO ddl_moved",
    );
    assert_eq!(trixdb_sql::mysql::code(&failure), 1050);
    assert_eq!(
        rows(
            &mut s,
            "SELECT (SELECT id FROM ddl_ra), (SELECT id FROM ddl_rc)"
        ),
        vec![vec![Value::Int64(2), Value::Int64(3)]]
    );
    assert_eq!(code(&mut s, "SELECT * FROM ddl_moved"), 1146);

    // Duplicate sources fail on the second (now missing) source; direct
    // self-renames and missing targets keep MySQL's error codes.
    assert_eq!(
        code(&mut s, "RENAME TABLE ddl_ra TO ddl_x, ddl_ra TO ddl_y"),
        1146
    );
    assert_eq!(code(&mut s, "RENAME TABLE ddl_ra TO ddl_ra"), 1050);
    assert_eq!(code(&mut s, "RENAME TABLE ddl_missing TO ddl_x"), 1146);
    assert_eq!(
        code(&mut s, "RENAME TABLE ddl_ra TO no_such_db_zz.ddl_x"),
        1049
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM ddl_ra"),
        vec![vec![Value::Int64(2)]]
    );

    // Cross-database renames work when the target database exists.
    run(&mut s, "CREATE DATABASE ddl_other");
    run(&mut s, "RENAME TABLE ddl_ra TO ddl_other.ddl_ra2");
    assert_eq!(
        rows(&mut s, "SELECT id FROM ddl_other.ddl_ra2"),
        vec![vec![Value::Int64(2)]]
    );
    assert_eq!(code(&mut s, "SELECT * FROM ddl_ra"), 1146);
}

#[test]
fn drop_database_drops_nonempty_schema_and_unknown_database_is_1049() {
    let mut s = session();
    run(&mut s, "CREATE DATABASE ddl_db2");
    run(&mut s, "CREATE TABLE ddl_db2.t (a INT)");
    run(&mut s, "INSERT INTO ddl_db2.t VALUES (7)");
    run(&mut s, "DROP DATABASE ddl_db2");
    let failure = error(&mut s, "SELECT * FROM ddl_db2.t");
    assert_eq!(trixdb_sql::mysql::code(&failure), 1049);
    assert_eq!(mysql_text(&failure), "Unknown database 'ddl_db2'");
    assert_eq!(code(&mut s, "SELECT * FROM no_such_schema_zz.t"), 1049);
    assert_eq!(code(&mut s, "DROP DATABASE ddl_db2"), 1008);
    run(&mut s, "CREATE DATABASE ddl_db2");
    run(&mut s, "CREATE TABLE ddl_db2.t (a INT)");
    run(&mut s, "DROP DATABASE ddl_db2");
}

#[test]
fn temporary_tables_from_the_listed_corpus_cases() {
    let engine = Engine::in_memory().unwrap();
    let mut a = engine.session(SessionConfig::mysql());
    let mut b = engine.session(SessionConfig::mysql());
    run(&mut a, "CREATE TEMPORARY TABLE tmp (a INT)");
    run(&mut a, "INSERT INTO tmp VALUES (1)");
    assert_eq!(
        rows(&mut a, "SELECT * FROM tmp"),
        vec![vec![Value::Int64(1)]]
    );
    // Session-local: another session cannot see it.
    assert_eq!(code(&mut b, "SELECT * FROM tmp"), 1146);
    run(&mut a, "DROP TEMPORARY TABLE tmp");
    assert_eq!(code(&mut a, "SELECT * FROM tmp"), 1146);
}
