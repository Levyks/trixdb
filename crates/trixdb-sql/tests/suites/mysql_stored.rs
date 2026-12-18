//! MySQL stored-program semantics: trigger errors and rollback, stored
//! function DML during a query, and user-variable descriptor propagation.

use trixdb_core::{ColumnMeta, DataType, DbError, FaultContext, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn session() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    // The differential profile negotiates this collation; trigger row values
    // must still compare with literals under it.
    run(&mut session, "SET NAMES utf8mb4 COLLATE utf8mb4_general_ci");
    session
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut rows = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        rows.push(row.values);
    }
    rows
}

fn rows_and_schema(session: &mut Session, sql: &str) -> (Vec<ColumnMeta>, Vec<Vec<Value>>) {
    let Outcome::Rows(mut cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let schema = cursor.schema().to_vec();
    let mut rows = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        rows.push(row.values);
    }
    (schema, rows)
}

fn mysql_error(error: &DbError) -> (u32, Option<String>, String) {
    let diagnostic =
        trixdb_sql::mysql::diagnose(error, &FaultContext::default(), &Default::default());
    (
        diagnostic.code,
        diagnostic.state.map(|state| state.into_owned()),
        diagnostic.text,
    )
}

#[test]
fn trigger_signal_uses_raised_condition_and_undoes_statement() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE tg_t (id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(10), n INT NOT NULL DEFAULT 3)",
    );
    run(
        &mut s,
        "CREATE TABLE tg_l (seq INT AUTO_INCREMENT PRIMARY KEY, m VARCHAR(60))",
    );
    run(
        &mut s,
        "INSERT INTO tg_t VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3)",
    );
    run(
        &mut s,
        "CREATE TRIGGER tg BEFORE INSERT ON tg_t FOR EACH ROW BEGIN \
         INSERT INTO tg_l (m) VALUES (NEW.v); \
         IF NEW.v = 'bad' THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'no'; END IF; END",
    );
    let error = s
        .execute("INSERT INTO tg_t (v) VALUES ('ok'), ('bad')", &[])
        .unwrap_err();
    assert_eq!(
        mysql_error(&error),
        (1644, Some("45000".into()), "no".into()),
        "{error:?}"
    );
    assert_eq!(
        rows(&mut s, "SELECT id, v, n FROM tg_t ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Varchar("a".into()), Value::Int64(1)],
            vec![Value::Int64(2), Value::Varchar("b".into()), Value::Int64(2)],
            vec![Value::Int64(3), Value::Varchar("c".into()), Value::Int64(3)],
        ]
    );
    assert!(rows(&mut s, "SELECT * FROM tg_l").is_empty());

    // A trigger failure from an ordinary condition still reports that
    // condition and rolls the row back.
    run(&mut s, "CREATE TABLE tg_u (id INT PRIMARY KEY)");
    run(&mut s, "CREATE TABLE tg_sink (m INT PRIMARY KEY)");
    run(&mut s, "INSERT INTO tg_sink VALUES (1)");
    run(
        &mut s,
        "CREATE TRIGGER tg_dup BEFORE INSERT ON tg_u FOR EACH ROW \
         INSERT INTO tg_sink VALUES (1)",
    );
    let error = s.execute("INSERT INTO tg_u VALUES (2)", &[]).unwrap_err();
    let (code, _, _) = mysql_error(&error);
    assert_eq!(code, 1062, "{error:?}");
    assert!(rows(&mut s, "SELECT id FROM tg_u").is_empty());
}

#[test]
fn stored_function_dml_runs_with_statement_atomicity_and_visibility() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(20))",
    );
    run(&mut s, "INSERT INTO teams VALUES (1, 'a'), (2, 'b')");
    run(
        &mut s,
        "CREATE FUNCTION sf_w() RETURNS INT DETERMINISTIC BEGIN \
         INSERT INTO teams VALUES (80, 'w'); RETURN 1; END",
    );
    assert_eq!(rows(&mut s, "SELECT sf_w()"), vec![vec![Value::Int64(1)]]);
    assert_eq!(
        rows(&mut s, "SELECT id FROM teams ORDER BY id"),
        vec![
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(80)]
        ]
    );

    // Each call sees the writes of earlier calls in the same statement.
    run(&mut s, "CREATE TABLE fsrc (id INT PRIMARY KEY)");
    run(
        &mut s,
        "CREATE TABLE fdst (id INT PRIMARY KEY, tag VARCHAR(20))",
    );
    run(&mut s, "INSERT INTO fsrc VALUES (1), (2), (3)");
    run(
        &mut s,
        "CREATE FUNCTION sf_dst(x INT) RETURNS INT DETERMINISTIC BEGIN \
         INSERT INTO fdst VALUES (100 + x, CONCAT('v', x)); \
         RETURN (SELECT COUNT(*) FROM fdst); END",
    );
    assert_eq!(
        rows(&mut s, "SELECT id, sf_dst(id) FROM fsrc ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Int64(2)],
            vec![Value::Int64(3), Value::Int64(3)],
        ]
    );
    assert_eq!(
        rows(&mut s, "SELECT id, tag FROM fdst ORDER BY id"),
        vec![
            vec![Value::Int64(101), Value::Varchar("v1".into())],
            vec![Value::Int64(102), Value::Varchar("v2".into())],
            vec![Value::Int64(103), Value::Varchar("v3".into())],
        ]
    );

    // A failure later in the query undoes every function write made earlier
    // by the same statement.
    run(&mut s, "CREATE TABLE fsrc2 (id INT PRIMARY KEY)");
    run(&mut s, "CREATE TABLE fdst2 (id INT PRIMARY KEY)");
    run(&mut s, "INSERT INTO fsrc2 VALUES (1), (2), (3)");
    run(
        &mut s,
        "CREATE FUNCTION sf_fail(x INT) RETURNS INT DETERMINISTIC BEGIN \
         INSERT INTO fdst2 VALUES (x); \
         IF x = 2 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'stop'; END IF; \
         RETURN x; END",
    );
    let error = s
        .execute("SELECT id, sf_fail(id) FROM fsrc2 ORDER BY id", &[])
        .unwrap_err();
    assert_eq!(
        mysql_error(&error),
        (1644, Some("45000".into()), "stop".into())
    );
    assert!(rows(&mut s, "SELECT id FROM fdst2").is_empty());

    // In an explicit transaction the writes belong to it and roll back with it.
    run(&mut s, "START TRANSACTION");
    run(&mut s, "INSERT INTO fsrc2 VALUES (10)");
    assert_eq!(
        rows(&mut s, "SELECT sf_fail(10) FROM fsrc2 WHERE id = 10"),
        vec![vec![Value::Int64(10)]]
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM fdst2 ORDER BY id"),
        vec![vec![Value::Int64(10)]]
    );
    run(&mut s, "ROLLBACK");
    assert!(rows(&mut s, "SELECT id FROM fdst2").is_empty());

    // A function may not change a table the invoking statement already uses.
    let error = s
        .execute("SELECT id, sf_w() FROM teams ORDER BY id", &[])
        .unwrap_err();
    let (code, state, text) = mysql_error(&error);
    assert_eq!((code, state.as_deref()), (1442, Some("HY000")));
    assert!(text.contains("already used by statement"), "{text}");
    assert_eq!(
        rows(&mut s, "SELECT id FROM teams ORDER BY id"),
        vec![
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(80)]
        ]
    );

    // Triggers fire for rows the function writes, and DML expressions may
    // call a function that writes another table.
    run(&mut s, "CREATE TABLE fdst4 (id INT PRIMARY KEY)");
    run(&mut s, "CREATE TABLE flog4 (m VARCHAR(30))");
    run(
        &mut s,
        "CREATE TRIGGER ftrg AFTER INSERT ON fdst4 FOR EACH ROW \
         INSERT INTO flog4 VALUES (CONCAT('ins', NEW.id))",
    );
    run(
        &mut s,
        "CREATE FUNCTION sf_trg() RETURNS INT DETERMINISTIC BEGIN \
         INSERT INTO fdst4 VALUES (7); RETURN 1; END",
    );
    assert_eq!(rows(&mut s, "SELECT sf_trg()"), vec![vec![Value::Int64(1)]]);
    assert_eq!(
        rows(&mut s, "SELECT m FROM flog4"),
        vec![vec![Value::Varchar("ins7".into())]]
    );
    run(&mut s, "CREATE TABLE src_t (id INT PRIMARY KEY, v INT)");
    run(
        &mut s,
        "CREATE FUNCTION sf_side(x INT) RETURNS INT DETERMINISTIC BEGIN \
         INSERT INTO fdst2 VALUES (x); RETURN x + 1; END",
    );
    run(&mut s, "INSERT INTO src_t VALUES (1, sf_side(5))");
    assert_eq!(
        rows(&mut s, "SELECT v FROM src_t WHERE id = 1"),
        vec![vec![Value::Int64(6)]]
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM fdst2 ORDER BY id"),
        vec![vec![Value::Int64(5)]]
    );
}

#[test]
fn user_variable_descriptor_follows_declared_out_and_assignments() {
    let mut s = session();
    run(&mut s, "CREATE TABLE rc_t (v INT)");
    run(&mut s, "INSERT INTO rc_t VALUES (1), (2), (3)");
    run(
        &mut s,
        "CREATE PROCEDURE p_cur(OUT total INT) BEGIN \
         DECLARE v INT; DECLARE done INT DEFAULT 0; \
         DECLARE cur CURSOR FOR SELECT v FROM rc_t; \
         DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; \
         SET total = 0; OPEN cur; \
         read_loop: LOOP FETCH cur INTO v; \
         IF done = 1 THEN LEAVE read_loop; END IF; \
         SET total = total + v; END LOOP; CLOSE cur; END",
    );
    run(&mut s, "SET @total = 0");
    run(&mut s, "CALL p_cur(@total)");
    let (schema, values) = rows_and_schema(&mut s, "SELECT @total");
    assert_eq!(schema.len(), 1);
    assert_eq!(schema[0].data_type, DataType::Int64);
    assert_eq!(values, vec![vec![Value::Null]]);

    // Assigning NULL keeps the variable's current domain; an INT OUT
    // parameter replaces it with INT even when the value is NULL.
    run(&mut s, "SET @v = 1");
    run(&mut s, "SET @v = NULL");
    let (schema, values) = rows_and_schema(&mut s, "SELECT @v");
    assert_eq!(schema[0].data_type, DataType::Int64);
    assert_eq!(values, vec![vec![Value::Null]]);

    run(&mut s, "SET @v = 'abc'");
    run(
        &mut s,
        "CREATE PROCEDURE p_null(OUT x INT) BEGIN SET x = NULL; END",
    );
    run(&mut s, "CALL p_null(@v)");
    let (schema, values) = rows_and_schema(&mut s, "SELECT @v");
    assert_eq!(schema[0].data_type, DataType::Int64);
    assert_eq!(values, vec![vec![Value::Null]]);

    run(&mut s, "SELECT NULL INTO @v");
    let (schema, values) = rows_and_schema(&mut s, "SELECT @v");
    assert_eq!(schema[0].data_type, DataType::Int64);
    assert_eq!(values, vec![vec![Value::Null]]);
}
#[test]
fn before_insert_can_fill_mandatory_null_and_failure_rolls_back() {
    let mut s = session();
    run(
        &mut s,
        "CREATE TABLE trigger_null (id INT PRIMARY KEY, n INT NOT NULL)",
    );
    run(
        &mut s,
        "CREATE TRIGGER fill_n BEFORE INSERT ON trigger_null FOR EACH ROW SET NEW.n = 5",
    );
    run(&mut s, "INSERT INTO trigger_null VALUES (1, NULL)");
    assert_eq!(
        rows(&mut s, "SELECT n FROM trigger_null"),
        vec![vec![Value::Int64(5)]]
    );
    assert!(
        s.execute("INSERT INTO trigger_null VALUES (2, NULL), (1, NULL)", &[])
            .is_err()
    );
    assert_eq!(
        rows(&mut s, "SELECT id FROM trigger_null ORDER BY id"),
        vec![vec![Value::Int64(1)]]
    );
}

/// The value a function returns is assigned to its declared return type. In
/// MySQL's default strict mode a value that does not fit is error 1406 when
/// the row is fetched; without strict mode it is truncated with a warning.
#[test]
fn function_return_value_is_assigned_to_the_declared_type() {
    let mut session = session();
    run(
        &mut session,
        "CREATE FUNCTION sf_x() RETURNS VARCHAR(2) DETERMINISTIC RETURN 'abc'",
    );
    let fetched = session.execute("SELECT sf_x()", &[]).and_then(|execution| {
        let Outcome::Rows(mut cursor) = execution.outcome else {
            panic!("expected rows");
        };
        let mut rows = Vec::new();
        while let Some(row) = cursor.next_row()? {
            rows.push(row.values);
        }
        Ok(rows)
    });
    let error = fetched.expect_err("an over-long return value must fail in strict mode");
    let (code, state, text) = mysql_error(&error);
    assert_eq!((code, state.as_deref()), (1406, Some("22001")), "{text}");
    assert!(text.contains("sf_x()"), "{text}");

    run(&mut session, "SET SESSION sql_mode = ''");
    assert_eq!(
        rows(&mut session, "SELECT sf_x()"),
        vec![vec![Value::Varchar("ab".into())]]
    );
}
