//! What a statement or batch reports about the rows it wrote: counts, generated
//! keys, and what a failed or undone part of it leaves in the report. Expected
//! values follow the vendors' documentation of `mysql_insert_id()`,
//! `LAST_INSERT_ID()` and `RETURNING`, never a first run of this engine.

use std::num::NonZeroUsize;

use trixdb_core::{DbError, Value};
use trixdb_sql::{
    BatchMode, Engine, EngineExt as _, KeyColumns, MutationResult, Outcome, Receipts, Session,
    SessionConfig,
};

fn mysql() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::mysql());
    (engine, session)
}

fn oracle() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::oracle());
    (engine, session)
}

#[track_caller]
fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

#[track_caller]
fn write(session: &mut Session, sql: &str) -> MutationResult {
    match session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    {
        Outcome::Mutation(result) => result,
        other => panic!("{sql}: {other:?}"),
    }
}

#[track_caller]
fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    match session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    {
        Outcome::Rows(cursor) => cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|row| row.values)
            .collect(),
        other => panic!("{sql}: {other:?}"),
    }
}

#[track_caller]
fn one(session: &mut Session, sql: &str) -> Value {
    rows(session, sql).remove(0).remove(0)
}

fn keyed(session: &mut Session, keys: KeyColumns, sql: &str) -> Receipts {
    let (result, receipts) =
        session.with_receipts(Some(keys), |session| session.execute(sql, &[]).map(drop));
    result.unwrap_or_else(|error| panic!("{sql}: {error}"));
    receipts
}

fn ints(values: &[i64]) -> Vec<Vec<Value>> {
    values.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

/// Integers whatever numeric type their dialect gives them.
fn as_ints(rows: &[Vec<Value>]) -> Vec<Vec<i64>> {
    rows.iter()
        .map(|row| row.iter().map(|v| v.as_i64_lossless().unwrap()).collect())
        .collect()
}

const AUTO: &str = "CREATE TABLE t (id BIGINT AUTO_INCREMENT PRIMARY KEY, n INT, UNIQUE KEY (n))";

#[test]
fn an_auto_increment_receipt_names_the_first_row_that_was_stored() {
    let (_engine, mut s) = mysql();
    run(&mut s, AUTO);
    let first = write(&mut s, "INSERT INTO t (n) VALUES (1), (2), (3)");
    assert_eq!((first.affected, first.generated_id), (3, Some(1)));
    assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), Value::Int64(1));

    // The first row duplicates n = 1 and is skipped: the id it consumed was
    // never stored, so the receipt names the next one.
    let ignored = write(&mut s, "INSERT IGNORE INTO t (n) VALUES (1), (10)");
    let stored = one(&mut s, "SELECT id FROM t WHERE n = 10");
    assert_eq!(ignored.affected, 1);
    assert_eq!(
        ignored.generated_id.map(|id| Value::Int64(id as i64)),
        Some(stored.clone())
    );
    assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), stored);

    // Nothing stored: nothing generated, and the session keeps its last id.
    let skipped = write(&mut s, "INSERT IGNORE INTO t (n) VALUES (1)");
    assert_eq!((skipped.affected, skipped.generated_id), (0, None));
    assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), stored);

    let updated = write(
        &mut s,
        "INSERT INTO t (n) VALUES (1) ON DUPLICATE KEY UPDATE n = 100",
    );
    assert_eq!((updated.affected, updated.generated_id), (2, None));
    assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), stored);
}

#[test]
fn supplied_keys_are_reported_apart_from_generated_ones() {
    let (_engine, mut s) = mysql();
    run(&mut s, AUTO);
    write(&mut s, "INSERT INTO t (n) VALUES (1)");
    let supplied = write(&mut s, "INSERT INTO t (id, n) VALUES (40, 2), (50, 3)");
    assert_eq!(
        (supplied.generated_id, supplied.supplied_id),
        (None, Some(50))
    );
    // LAST_INSERT_ID() only knows generated values.
    assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), Value::Int64(1));
    // NULL and 0 both ask for a generated value; the counter passed 50.
    let mixed = write(
        &mut s,
        "INSERT INTO t (id, n) VALUES (60, 4), (NULL, 5), (0, 6)",
    );
    assert_eq!(mixed.generated_id, Some(61));
    let receipts = keyed(
        &mut s,
        KeyColumns::Identity,
        "INSERT INTO t (id, n) VALUES (NULL, 7), (80, 8), (NULL, 9)",
    );
    assert_eq!(receipts.keys.rows, ints(&[63, 80, 81]));
    assert_eq!(receipts.keys.columns[0].name.to_lowercase(), "id");
}

#[test]
fn an_unsigned_key_above_the_signed_range_is_exact_and_ends_the_counter() {
    let (_engine, mut s) = mysql();
    run(
        &mut s,
        "CREATE TABLE u (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, n INT)",
    );
    let top = write(
        &mut s,
        "INSERT INTO u (id, n) VALUES (18446744073709551610, 1)",
    );
    assert_eq!(top.supplied_id, Some(18_446_744_073_709_551_610));
    let receipts = keyed(
        &mut s,
        KeyColumns::Identity,
        "INSERT INTO u (id, n) VALUES (18446744073709551611, 2)",
    );
    assert_eq!(
        receipts.keys.rows,
        [[Value::Decimal("18446744073709551611".parse().unwrap())]]
    );
    // Starting over at 1 would hand out keys below rows already stored.
    assert!(s.execute("INSERT INTO u (n) VALUES (3)", &[]).is_err());
    assert_eq!(one(&mut s, "SELECT COUNT(*) FROM u"), Value::Int64(2));
}

#[test]
fn identity_and_trigger_keys_are_reported_as_stored() {
    let (_engine, mut s) = oracle();
    run(
        &mut s,
        "CREATE TABLE i (id NUMBER GENERATED BY DEFAULT AS IDENTITY \
         (START WITH -5 INCREMENT BY -1) PRIMARY KEY, n NUMBER)",
    );
    let receipts = keyed(
        &mut s,
        KeyColumns::Identity,
        "INSERT INTO i (n) SELECT LEVEL FROM dual CONNECT BY LEVEL <= 2",
    );
    assert_eq!(as_ints(&receipts.keys.rows), [[-5], [-6]]);

    run(&mut s, "CREATE SEQUENCE sq START WITH 100");
    run(
        &mut s,
        "CREATE TABLE g (id NUMBER PRIMARY KEY, n NUMBER, tag VARCHAR2(10) DEFAULT 'd')",
    );
    run(
        &mut s,
        "CREATE TRIGGER g_bi BEFORE INSERT ON g FOR EACH ROW BEGIN \
         IF :new.id IS NULL THEN :new.id := sq.NEXTVAL; END IF; END;",
    );
    let receipts = keyed(
        &mut s,
        KeyColumns::Named(vec!["tag".into(), "ID".into()]),
        "INSERT INTO g (n) VALUES (1)",
    );
    assert_eq!(
        receipts
            .keys
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["TAG", "ID"]
    );
    assert_eq!(receipts.keys.rows[0][0], Value::Varchar("d".into()));
    assert_eq!(receipts.keys.rows[0][1].as_i64_lossless(), Some(100));
    let by_position = keyed(
        &mut s,
        KeyColumns::Positions(vec![1]),
        "INSERT INTO g (n) VALUES (2)",
    );
    assert_eq!(as_ints(&by_position.keys.rows), [[101]]);
    run(
        &mut s,
        "BEGIN INSERT INTO g (id, n) VALUES (500, sq.CURRVAL); END;",
    );
    assert_eq!(
        one(&mut s, "SELECT n FROM g WHERE id = 500").as_i64_lossless(),
        Some(101)
    );
    // The table has no identity column, so there is nothing to report.
    assert!(
        keyed(&mut s, KeyColumns::Identity, "INSERT INTO g (n) VALUES (3)")
            .keys
            .rows
            .is_empty()
    );

    for keys in [
        KeyColumns::Named(vec!["nope".into()]),
        KeyColumns::Positions(vec![4]),
        KeyColumns::Positions(vec![0]),
    ] {
        let (result, receipts) = s.with_receipts(Some(keys), |s| {
            s.execute("INSERT INTO g (n) VALUES (9)", &[]).map(drop)
        });
        assert!(
            matches!(result, Err(DbError::ColumnNotFound(_))),
            "{result:?}"
        );
        assert!(receipts.keys.rows.is_empty());
    }
    assert_eq!(
        one(&mut s, "SELECT COUNT(*) FROM g WHERE n = 9").as_i64_lossless(),
        Some(0)
    );
    // Without the trigger's value the key is still mandatory.
    run(&mut s, "DROP TRIGGER g_bi");
    let missing = s
        .execute("INSERT INTO g (n) VALUES (9)", &[])
        .err()
        .unwrap();
    assert_eq!(trixdb_sql::oracle::code(&missing), 1400, "{missing}");
}

#[test]
fn rows_written_by_triggers_do_not_enter_the_receipt() {
    let (_engine, mut s) = oracle();
    let identity = "id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, n NUMBER";
    run(&mut s, &format!("CREATE TABLE t ({identity})"));
    run(&mut s, &format!("CREATE TABLE log ({identity})"));
    write(
        &mut s,
        "INSERT INTO log (n) SELECT LEVEL FROM dual CONNECT BY LEVEL <= 4",
    );
    run(
        &mut s,
        "CREATE TRIGGER t_ai AFTER INSERT ON t FOR EACH ROW BEGIN \
         INSERT INTO log (n) VALUES (:new.n); END;",
    );
    let receipts = keyed(&mut s, KeyColumns::Identity, "INSERT INTO t (n) VALUES (1)");
    assert_eq!(as_ints(&receipts.keys.rows), [[1]]);
    assert_eq!(
        write(&mut s, "INSERT INTO t (n) VALUES (2)").generated_id,
        Some(2)
    );
    assert_eq!(
        one(&mut s, "SELECT MAX(id) FROM log").as_i64_lossless(),
        Some(6)
    );
}

#[test]
fn a_batch_reports_each_input_and_every_key() {
    let (_engine, mut s) = mysql();
    run(&mut s, AUTO);
    let insert = s.prepare("INSERT INTO t (n) VALUES (?)").unwrap();
    let inputs: Vec<Vec<Value>> = (1..=4).map(|n| vec![Value::Int64(n)]).collect();
    let (result, receipts) = s.with_receipts(Some(KeyColumns::Identity), |s| {
        s.execute_many(&insert, &inputs)
    });
    let result = result.unwrap();
    assert_eq!((result.affected, result.generated_id), (4, Some(1)));
    assert_eq!(receipts.counts, [1, 1, 1, 1]);
    assert_eq!(receipts.keys.rows, ints(&[1, 2, 3, 4]));

    // Neither order can be told from the total of two.
    run(&mut s, "CREATE TABLE g (k INT PRIMARY KEY, grp INT)");
    run(&mut s, "INSERT INTO g VALUES (1, 1), (2, 1), (3, 2)");
    let update = s.prepare("UPDATE g SET grp = ? WHERE grp = ?").unwrap();
    let pair = |to, from| vec![Value::Int64(to), Value::Int64(from)];
    let (_, receipts) = s.with_receipts(None, |s| {
        s.execute_many(&update, &[pair(9, 7), pair(9, 1)]).unwrap()
    });
    assert_eq!(receipts.counts, [0, 2]);
    let (_, receipts) = s.with_receipts(None, |s| {
        s.execute_many(&update, &[pair(1, 9), pair(9, 7)]).unwrap()
    });
    assert_eq!(receipts.counts, [2, 0]);
    assert!(receipts.keys.columns.is_empty());
}

#[test]
fn skipped_rows_of_a_batch_add_up_as_warnings() {
    let (_engine, mut s) = mysql();
    run(&mut s, AUTO);
    run(&mut s, "INSERT INTO t (n) VALUES (1), (2)");
    let insert = s.prepare("INSERT IGNORE INTO t (n) VALUES (?)").unwrap();
    let inputs = [1, 3, 2].map(|n| vec![Value::Int64(n)]);
    let (result, receipts) = s.with_receipts(Some(KeyColumns::Identity), |s| {
        s.execute_many(&insert, &inputs)
    });
    let stored = one(&mut s, "SELECT id FROM t WHERE n = 3");
    assert_eq!(result.unwrap().affected, 1);
    assert_eq!(receipts.counts, [0, 1, 0]);
    assert_eq!(receipts.keys.rows, [[stored]]);
}

#[test]
fn a_failed_atomic_batch_reports_what_ran_and_keeps_nothing() {
    for in_transaction in [false, true] {
        let (_engine, mut s) = mysql();
        run(&mut s, AUTO);
        if in_transaction {
            run(&mut s, "START TRANSACTION");
        }
        run(&mut s, "INSERT INTO t (n) VALUES (100)");
        let insert = s.prepare("INSERT INTO t (n) VALUES (?)").unwrap();
        let inputs = [1, 2, 100, 3].map(|n| vec![Value::Int64(n)]);
        let (result, receipts) = s.with_receipts(Some(KeyColumns::Identity), |s| {
            s.execute_many(&insert, &inputs)
        });
        let failure = result.unwrap_err();
        assert_eq!((failure.row, failure.committed_rows), (2, 0));
        assert!(
            matches!(failure.error, DbError::UniqueViolation { .. }),
            "{:?}",
            failure.error
        );
        assert_eq!(receipts.counts, [1, 1]);
        assert!(
            receipts.keys.rows.is_empty(),
            "keys of rows that were undone"
        );
        assert_eq!(s.in_transaction(), in_transaction);
        // The row before the batch stays, as does its id.
        assert_eq!(one(&mut s, "SELECT COUNT(*) FROM t"), Value::Int64(1));
        assert_eq!(one(&mut s, "SELECT LAST_INSERT_ID()"), Value::Int64(1));
    }
}

#[test]
fn a_chunked_batch_reports_exactly_the_committed_chunks() {
    let (engine, mut s) = mysql();
    run(&mut s, AUTO);
    let insert = s.prepare("INSERT INTO t (n) VALUES (?)").unwrap();
    let inputs = [1, 2, 3, 4, 5, 1, 7].map(|n| Ok(vec![Value::Int64(n)]));
    let mode = BatchMode::ChunkCommit {
        max_rows: NonZeroUsize::new(2).unwrap(),
    };
    let (result, receipts) = s.with_receipts(Some(KeyColumns::Identity), |s| {
        s.execute_many_stream(&insert, inputs, mode)
    });
    let failure = result.unwrap_err();
    // The third chunk holds inputs 4 and 5; input 5 repeats n = 1.
    assert_eq!((failure.row, failure.committed_rows), (5, 4));
    assert_eq!(receipts.counts, [1, 1, 1, 1]);
    assert_eq!(receipts.keys.rows, ints(&[1, 2, 3, 4]));
    let mut other = engine.session(SessionConfig::mysql());
    assert_eq!(one(&mut other, "SELECT COUNT(*) FROM t"), Value::Int64(4));
}

#[test]
fn receipts_of_nested_scopes_do_not_mix() {
    let (_engine, mut s) = mysql();
    run(&mut s, AUTO);
    let ((), outer) = s.with_receipts(Some(KeyColumns::Identity), |s| {
        run(s, "INSERT INTO t (n) VALUES (1)");
        let ((), inner) = s.with_receipts(Some(KeyColumns::Identity), |s| {
            run(s, "INSERT INTO t (n) VALUES (2)");
        });
        assert_eq!(inner.keys.rows, ints(&[2]));
        run(s, "INSERT INTO t (n) VALUES (3)");
    });
    assert_eq!(outer.keys.rows, ints(&[1, 3]));
    // Without a request nothing is collected.
    let ((), none) = s.with_receipts(None, |s| run(s, "INSERT INTO t (n) VALUES (4)"));
    assert!(none.keys.columns.is_empty() && none.keys.rows.is_empty());
}

#[test]
fn a_restarted_statement_reports_only_its_final_attempt() {
    let (engine, mut s) = mysql();
    run(&mut s, "CREATE TABLE src (id INT PRIMARY KEY, n INT)");
    run(
        &mut s,
        "CREATE TABLE dst (id BIGINT AUTO_INCREMENT PRIMARY KEY, n INT)",
    );
    run(&mut s, "INSERT INTO src VALUES (1, 1)");
    run(
        &mut s,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    );
    run(&mut s, "START TRANSACTION");
    let mut other = engine.session(SessionConfig::mysql());
    run(&mut other, "INSERT INTO src VALUES (2, 2)");
    let receipts = keyed(
        &mut s,
        KeyColumns::Identity,
        "INSERT INTO dst (n) SELECT n FROM src ORDER BY id",
    );
    run(&mut s, "COMMIT");
    let stored = rows(&mut s, "SELECT id FROM dst ORDER BY id");
    assert_eq!(stored.len(), 2);
    assert_eq!(receipts.keys.rows, stored);
}

#[test]
fn database_names_only_a_schema_the_client_selected() {
    let (_engine, mut s) = mysql();
    assert_eq!(one(&mut s, "SELECT DATABASE()"), Value::Null);
    run(&mut s, "CREATE TABLE here (id INT PRIMARY KEY)");
    run(&mut s, "CREATE DATABASE shop");
    run(&mut s, "USE shop");
    assert_eq!(
        one(&mut s, "SELECT DATABASE()"),
        Value::Varchar("shop".into())
    );
    run(&mut s, "DROP DATABASE shop");
    assert_eq!(one(&mut s, "SELECT SCHEMA()"), Value::Null);

    // The same namespace, now chosen. A statement compiled before the choice
    // may not answer for it.
    let stale = s.prepare("SELECT DATABASE()").unwrap();
    run(&mut s, "USE `default`");
    assert_eq!(
        one(&mut s, "SELECT DATABASE()"),
        Value::Varchar("default".into())
    );
    assert_eq!(one(&mut s, "SELECT COUNT(*) FROM here"), Value::Int64(0));
    assert!(s.execute_prepared(&stale, &[]).is_err());
    assert_eq!(
        one(
            &mut s,
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = 'here'"
        ),
        Value::Int64(1)
    );
    assert_eq!(rows(&mut s, "SHOW DATABASES LIKE 'default'").len(), 1);
    s.reset().unwrap();
    assert_eq!(one(&mut s, "SELECT DATABASE()"), Value::Null);

    // DEFAULT is a reserved word of MySQL: only the quoted name selects.
    let error = s.execute("USE DEFAULT", &[]).err().unwrap();
    assert!(matches!(error, DbError::Syntax(_)), "{error:?}");
    let error = s.execute("USE missing", &[]).err().unwrap();
    assert!(matches!(error, DbError::UnknownSchema(_)), "{error:?}");
}

#[test]
fn clock_defaults_are_one_instant_per_statement_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clock.trixdb");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session(SessionConfig::mysql());
        run(
            &mut s,
            "CREATE TABLE c (id INT PRIMARY KEY, at DATETIME(6) DEFAULT CURRENT_TIMESTAMP(6), \
             ts TIMESTAMP DEFAULT CURRENT_TIMESTAMP)",
        );
        run(&mut s, "INSERT INTO c (id) VALUES (1), (2)");
        assert_eq!(
            one(&mut s, "SELECT COUNT(DISTINCT at) FROM c"),
            Value::Int64(1)
        );
        engine.sync().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    std::thread::sleep(std::time::Duration::from_millis(2));
    run(&mut s, "INSERT INTO c (id) VALUES (3)");
    run(&mut s, "INSERT INTO c (id, at) VALUES (4, DEFAULT)");
    assert_eq!(
        one(
            &mut s,
            "SELECT COUNT(*) FROM c WHERE at IS NULL OR ts IS NULL"
        ),
        Value::Int64(0)
    );
    assert_eq!(
        one(
            &mut s,
            "SELECT COUNT(*) FROM c WHERE id > 2 AND at > (SELECT MAX(at) FROM c WHERE id <= 2)"
        ),
        Value::Int64(2)
    );
    let insert = s.prepare("INSERT INTO c (id) VALUES (?)").unwrap();
    s.execute_prepared(&insert, &[Value::Int64(5)]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    s.execute_prepared(&insert, &[Value::Int64(6)]).unwrap();
    assert_eq!(
        one(
            &mut s,
            "SELECT COUNT(DISTINCT at) FROM c WHERE id IN (5, 6)"
        ),
        Value::Int64(2),
        "a prepared default reads the clock of each execution"
    );
}

#[test]
fn clock_calls_read_one_instant_at_the_precision_asked_for() {
    let (_engine, mut s) = mysql();
    let clocks = rows(
        &mut s,
        "SELECT NOW(), CURRENT_TIMESTAMP, CURRENT_TIMESTAMP(), LOCALTIME, LOCALTIMESTAMP(0), \
         NOW(6), CURRENT_TIMESTAMP(6), NOW(3), CURRENT_DATE, CURDATE()",
    )
    .remove(0)
    .into_iter()
    .map(|value| match value {
        Value::Timestamp(micros) => micros,
        other => panic!("{other:?}"),
    })
    .collect::<Vec<_>>();
    let instant = clocks[5];
    let second = instant - instant.rem_euclid(1_000_000);
    assert_eq!(clocks[..5], [second; 5]);
    assert_eq!(clocks[6..8], [instant, instant - instant.rem_euclid(1_000)]);
    let day = instant - instant.rem_euclid(86_400_000_000);
    assert_eq!(clocks[8..], [day; 2]);
    for refused in ["SELECT NOW(7)", "SELECT NOW(NULL)", "SELECT NOW(1, 2)"] {
        assert!(s.execute(refused, &[]).is_err(), "{refused}");
    }
    // A default that no insert could evaluate is refused with the table.
    for refused in [
        "CREATE TABLE bad (id INT PRIMARY KEY, at DATETIME DEFAULT (NO_SUCH_CALL()))",
        "CREATE TABLE bad (id INT PRIMARY KEY, at DATETIME(6) DEFAULT CURRENT_TIMESTAMP(9))",
    ] {
        assert!(s.execute(refused, &[]).is_err(), "{refused}");
    }
    run(&mut s, "CREATE TABLE bad (id INT PRIMARY KEY)");
}

#[test]
fn drop_table_cascade_constraints_purge_releases_the_children() {
    let (_engine, mut s) = oracle();
    for sql in [
        "CREATE TABLE p (id NUMBER PRIMARY KEY)",
        "CREATE TABLE c (id NUMBER PRIMARY KEY, pid NUMBER REFERENCES p (id))",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (1, 1)",
        "COMMIT",
    ] {
        run(&mut s, sql);
    }
    for sql in ["DROP TABLE p", "DROP TABLE p PURGE"] {
        let error = s.execute(sql, &[]).err().unwrap();
        assert_eq!(trixdb_sql::oracle::code(&error), 2449, "{sql}: {error}");
    }
    run(&mut s, "DROP TABLE p CASCADE CONSTRAINTS PURGE");
    run(&mut s, "INSERT INTO c VALUES (2, 99)");
    assert_eq!(
        one(
            &mut s,
            "SELECT COUNT(*) FROM user_constraints WHERE table_name = 'C' AND constraint_type = 'R'"
        )
        .as_i64_lossless(),
        Some(0)
    );
    run(&mut s, "DROP TABLE c CASCADE CONSTRAINTS");
    for sql in [
        "DROP TABLE c PURGE CASCADE CONSTRAINTS",
        "DROP TABLE c CASCADE",
    ] {
        run(&mut s, "CREATE TABLE c (id NUMBER PRIMARY KEY)");
        let error = s
            .execute(sql, &[])
            .err()
            .unwrap_or_else(|| panic!("{sql} is not Oracle"));
        assert!(matches!(error, DbError::Syntax(_)), "{sql}: {error:?}");
        run(&mut s, "DROP TABLE c PURGE");
    }
}
