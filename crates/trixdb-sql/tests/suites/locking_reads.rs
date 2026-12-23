//! Which rows `SELECT ... FOR UPDATE` holds when the query is more than one
//! table. A second session asks with `NOWAIT`, so nothing here waits.

use trixdb_core::{DbError, Dialect, Rule, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn is_mysql(config: fn() -> SessionConfig) -> bool {
    config().dialect == Dialect::MySql
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn ids(session: &mut Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .outcome
    else {
        panic!("{sql}: expected rows");
    };
    cursor
        .into_rows()
        .unwrap()
        .iter()
        .map(|row| row.values[0].as_i64_lossless().unwrap())
        .collect()
}

/// The ids of `table` another session cannot lock now.
fn held(other: &mut Session, table: &str) -> Vec<i64> {
    (1..=3)
        .filter(|id| {
            let sql = format!("SELECT id FROM {table} WHERE id = {id} FOR UPDATE NOWAIT");
            match other.execute(&sql, &[]) {
                Ok(_) => false,
                Err(DbError::ResourceBusy(_)) => true,
                Err(error) => panic!("{sql}: {error:?}"),
            }
        })
        .collect()
}

/// `a` and `b` with three rows each, `b.a_id` pointing at `a`, and two
/// sessions in a transaction.
fn world(config: fn() -> SessionConfig) -> (Engine, Session, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut one = engine.session(config());
    run(&mut one, "CREATE TABLE a (id INT PRIMARY KEY, x INT)");
    run(
        &mut one,
        "CREATE TABLE b (id INT PRIMARY KEY, a_id INT, y INT)",
    );
    for id in 1..=3 {
        run(&mut one, &format!("INSERT INTO a VALUES ({id}, {id})"));
    }
    run(&mut one, "INSERT INTO b VALUES (1, 1, 1)");
    run(&mut one, "INSERT INTO b VALUES (2, 1, 2)");
    run(&mut one, "INSERT INTO b VALUES (3, 2, 3)");
    run(&mut one, "COMMIT");
    let two = engine.session(config());
    (engine, one, two)
}

/// Run `sql` in a transaction and return what it holds of `a` and of `b`.
fn holds(config: fn() -> SessionConfig, sql: &str) -> (Vec<i64>, Vec<i64>) {
    let (_engine, mut one, mut two) = world(config);
    if is_mysql(config) {
        run(&mut one, "START TRANSACTION");
        run(&mut two, "START TRANSACTION");
    }
    run(&mut one, sql);
    let held_rows = (held(&mut two, "a"), held(&mut two, "b"));
    run(&mut two, "ROLLBACK");
    run(&mut one, "ROLLBACK");
    assert_eq!(
        (held(&mut two, "a"), held(&mut two, "b")),
        (vec![], vec![]),
        "{sql}: released at the end of the transaction"
    );
    held_rows
}

#[test]
fn a_join_holds_the_joined_rows_of_every_table() {
    for config in [SessionConfig::oracle, SessionConfig::mysql] {
        assert_eq!(
            holds(
                config,
                "SELECT a.id FROM a JOIN b ON b.a_id = a.id WHERE b.id = 2 FOR UPDATE"
            ),
            (vec![1], vec![2])
        );
        assert_eq!(
            holds(
                config,
                "SELECT a.id FROM a LEFT JOIN b ON b.a_id = a.id WHERE a.id = 3 FOR UPDATE"
            ),
            (vec![3], vec![]),
            "an unmatched side has no row to hold"
        );
        assert_eq!(
            holds(
                config,
                "SELECT x.id FROM a x JOIN a y ON y.id = x.id + 1 WHERE x.id = 1 FOR UPDATE"
            ),
            (vec![1, 2], vec![]),
            "both readings of one table count"
        );
        assert_eq!(
            holds(
                config,
                "SELECT id FROM a WHERE id IN (SELECT a_id FROM b WHERE id = 3) FOR UPDATE"
            ),
            (vec![2], vec![]),
            "a subquery's rows stay free"
        );
    }
}

#[test]
fn of_chooses_tables_in_mysql_and_columns_in_oracle() {
    let join = "SELECT a.id FROM a JOIN b ON b.a_id = a.id WHERE b.id = 3";
    let of = |config, of: &str| holds(config, &format!("{join} FOR UPDATE OF {of}"));
    assert_eq!(of(SessionConfig::mysql, "a"), (vec![2], vec![]));
    assert_eq!(of(SessionConfig::mysql, "a, b"), (vec![2], vec![3]));
    assert_eq!(of(SessionConfig::oracle, "b.y"), (vec![], vec![3]));
    assert_eq!(of(SessionConfig::oracle, "y"), (vec![], vec![3]));
    assert_eq!(of(SessionConfig::oracle, "a.x, b.y"), (vec![2], vec![3]));

    let (_engine, mut mysql, _) = world(SessionConfig::mysql);
    for (clause, rule) in [
        ("FOR UPDATE OF zz", Rule::LockTableUnknown("ZZ".into())),
        (
            "FOR UPDATE OF a FOR SHARE OF a",
            Rule::LockTableRepeated("A".into()),
        ),
    ] {
        let error = mysql.execute(&format!("{join} {clause}"), &[]).unwrap_err();
        assert!(
            matches!(&error, DbError::Rule(found) if *found == rule),
            "{clause}: {error:?}"
        );
    }
    let (_engine, mut oracle, _) = world(SessionConfig::oracle);
    let error = oracle
        .execute(&format!("{join} FOR UPDATE OF a"), &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::oracle::code(&error), 904, "{error:?}");
}

#[test]
fn a_view_locks_its_tables_and_an_inline_view_only_in_oracle() {
    for (config, inline) in [
        (SessionConfig::oracle as fn() -> SessionConfig, vec![2]),
        (SessionConfig::mysql, vec![]),
    ] {
        let (_engine, mut one, mut two) = world(config);
        run(
            &mut one,
            "CREATE VIEW v AS SELECT id, x FROM a WHERE id < 3",
        );
        if is_mysql(config) {
            run(&mut one, "START TRANSACTION");
            run(&mut two, "START TRANSACTION");
        }
        run(&mut one, "SELECT id FROM v WHERE x > 0 FOR UPDATE");
        assert_eq!(held(&mut two, "a"), [1, 2]);
        run(&mut one, "ROLLBACK");
        run(&mut two, "ROLLBACK");
        assert_eq!(
            holds(
                config,
                "SELECT id FROM (SELECT id, x FROM a WHERE id = 2) d FOR UPDATE"
            )
            .0,
            inline
        );
    }
}

#[test]
fn rows_that_are_not_table_rows() {
    let (_engine, mut oracle, _) = world(SessionConfig::oracle);
    run(
        &mut oracle,
        "CREATE VIEW g AS SELECT x, COUNT(*) AS c FROM a GROUP BY x",
    );
    for (sql, code) in [
        ("SELECT DISTINCT x FROM a FOR UPDATE", 1786),
        ("SELECT COUNT(*) FROM a FOR UPDATE", 1786),
        ("SELECT x FROM a GROUP BY x FOR UPDATE", 1786),
        ("SELECT id FROM a UNION SELECT id FROM b FOR UPDATE", 1786),
        ("SELECT * FROM g FOR UPDATE", 2014),
    ] {
        let error = oracle.execute(sql, &[]).unwrap_err();
        assert_eq!(trixdb_sql::oracle::code(&error), code, "{sql}: {error:?}");
    }
    // MySQL holds what such a query reads, and after a set operation what its
    // last branch reads.
    assert_eq!(
        holds(SessionConfig::mysql, "SELECT COUNT(*) FROM a FOR UPDATE"),
        (vec![1, 2, 3], vec![])
    );
    assert_eq!(
        holds(
            SessionConfig::mysql,
            "SELECT id FROM a UNION SELECT id FROM b FOR UPDATE"
        ),
        (vec![], vec![1, 2, 3])
    );
}

#[test]
fn skip_locked_takes_the_next_row_of_a_queue() {
    for config in [SessionConfig::oracle, SessionConfig::mysql] {
        let (_engine, mut one, mut two) = world(config);
        if is_mysql(config) {
            run(&mut one, "START TRANSACTION");
            run(&mut two, "START TRANSACTION");
        }
        let next = if is_mysql(config) {
            "SELECT id FROM a ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED"
        } else {
            "SELECT id FROM a WHERE ROWNUM <= 1 FOR UPDATE SKIP LOCKED"
        };
        assert_eq!(ids(&mut one, next), [1]);
        let joined = "SELECT a.id FROM a JOIN b ON b.a_id = a.id ORDER BY b.id \
                      FOR UPDATE SKIP LOCKED";
        assert_eq!(
            ids(&mut two, joined),
            [2],
            "a joined row goes when any of its rows is held"
        );
        if is_mysql(config) {
            run(&mut two, "ROLLBACK");
            assert_eq!(ids(&mut two, next), [2]);
        }
    }
}

fn gap_world() -> (Engine, Session, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(&mut setup, "CREATE TABLE iso_t (id INT PRIMARY KEY, v INT)");
    run(
        &mut setup,
        "INSERT INTO iso_t VALUES (1, 10), (2, 20), (5, 50)",
    );
    run(&mut setup, "COMMIT");
    let holder = engine.session(SessionConfig::mysql());
    let mut waiter = engine.session(SessionConfig::mysql());
    run(&mut waiter, "SET SESSION innodb_lock_wait_timeout = 1");
    (engine, holder, waiter)
}

#[test]
fn mysql_repeatable_read_range_gap_lock_blocks_insert_and_releases() {
    let (_engine, mut holder, mut waiter) = gap_world();
    run(&mut holder, "START TRANSACTION");
    run(
        &mut holder,
        "SELECT * FROM iso_t WHERE id BETWEEN 2 AND 5 FOR UPDATE",
    );
    let error = waiter
        .execute("INSERT INTO iso_t VALUES (3, 30)", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    assert_eq!(
        ids(&mut waiter, "SELECT id FROM iso_t ORDER BY id"),
        [1, 2, 5]
    );

    // A row outside the locked range is not blocked.
    run(&mut waiter, "INSERT INTO iso_t VALUES (6, 60)");
    run(&mut waiter, "DELETE FROM iso_t WHERE id = 6");
    run(&mut holder, "ROLLBACK");
    run(&mut waiter, "INSERT INTO iso_t VALUES (3, 30)");
    assert_eq!(
        ids(&mut waiter, "SELECT id FROM iso_t ORDER BY id"),
        [1, 2, 3, 5]
    );
}

#[test]
fn mysql_repeatable_read_missing_key_gap_lock_blocks_insert_in_gap() {
    let (_engine, mut holder, mut waiter) = gap_world();
    run(&mut holder, "START TRANSACTION");
    run(&mut holder, "SELECT * FROM iso_t WHERE id = 3 FOR UPDATE");
    let error = waiter
        .execute("INSERT INTO iso_t VALUES (4, 40)", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    run(&mut holder, "ROLLBACK");
    run(&mut waiter, "INSERT INTO iso_t VALUES (4, 40)");
    assert_eq!(
        ids(&mut waiter, "SELECT id FROM iso_t ORDER BY id"),
        [1, 2, 4, 5]
    );
}

#[test]
fn mysql_repeatable_read_existing_key_lock_leaves_other_gaps_free() {
    let (_engine, mut holder, mut waiter) = gap_world();
    run(&mut holder, "START TRANSACTION");
    run(&mut holder, "SELECT * FROM iso_t WHERE id = 2 FOR UPDATE");
    run(&mut waiter, "INSERT INTO iso_t VALUES (3, 30)");
    run(&mut holder, "ROLLBACK");
    assert_eq!(
        ids(&mut waiter, "SELECT id FROM iso_t ORDER BY id"),
        [1, 2, 3, 5]
    );
}

#[test]
fn a_table_without_a_key_and_a_changed_row() {
    let (_engine, mut one, mut two) = world(SessionConfig::oracle);
    run(&mut one, "CREATE TABLE k (id INT, x INT)");
    run(&mut one, "INSERT INTO k VALUES (1, 1)");
    run(&mut one, "INSERT INTO k VALUES (2, 1)");
    run(&mut one, "COMMIT");
    run(
        &mut one,
        "SELECT k.id FROM k JOIN a ON a.id = k.id WHERE k.id = 2 FOR UPDATE",
    );
    assert_eq!(held(&mut two, "k"), [2]);
    run(&mut two, "ROLLBACK");
    run(&mut one, "UPDATE k SET x = 5 WHERE id = 2");
    run(&mut one, "COMMIT");
    let Outcome::Rows(cursor) = two
        .execute(
            "SELECT k.x FROM k JOIN a ON a.id = k.id ORDER BY k.id FOR UPDATE",
            &[],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    let seen: Vec<Value> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values[0].clone())
        .collect();
    assert_eq!(seen, [Value::Int64(1), Value::Int64(5)]);
}

#[test]
fn mysql_secondary_ranges_protect_inserts_moves_and_residual_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE secondary_locks (id INT PRIMARY KEY, k INT, v INT, INDEX ix_k (k))",
    );
    run(
        &mut setup,
        "INSERT INTO secondary_locks VALUES (1, 10, 0), (2, 20, 1), (3, 40, 0)",
    );
    let mut holder = engine.session(SessionConfig::mysql());
    let mut writer = engine.session(SessionConfig::mysql());
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut writer,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    );
    run(&mut holder, "START TRANSACTION");
    run(
        &mut holder,
        "SELECT id FROM secondary_locks WHERE k BETWEEN 10 AND 25 AND v = 1 FOR UPDATE",
    );
    for sql in [
        "INSERT INTO secondary_locks VALUES (4, 15, 1)",
        "UPDATE secondary_locks SET k = 15 WHERE id = 3",
        "UPDATE secondary_locks SET v = 1 WHERE id = 1",
        "DELETE FROM secondary_locks WHERE id = 2",
    ] {
        let err = writer.execute(sql, &[]).unwrap_err();
        assert!(matches!(err, DbError::LockWaitTimeout), "{sql}: {err:?}");
    }
    run(&mut writer, "INSERT INTO secondary_locks VALUES (5, 50, 1)");
    run(&mut holder, "ROLLBACK");
    run(&mut writer, "INSERT INTO secondary_locks VALUES (4, 15, 1)");
}

#[test]
fn mysql_unique_secondary_hit_leaves_other_keys_free_but_miss_protects_gap() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE unique_locks (id INT PRIMARY KEY, k INT UNIQUE)",
    );
    run(
        &mut setup,
        "INSERT INTO unique_locks VALUES (1, 10), (2, 20)",
    );
    let mut holder = engine.session(SessionConfig::mysql());
    let mut writer = engine.session(SessionConfig::mysql());
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(&mut holder, "START TRANSACTION");
    run(
        &mut holder,
        "SELECT id FROM unique_locks WHERE k = 10 FOR UPDATE",
    );
    run(&mut writer, "INSERT INTO unique_locks VALUES (3, 11)");
    run(
        &mut holder,
        "SELECT id FROM unique_locks WHERE k = 15 FOR UPDATE",
    );
    let err = writer
        .execute("INSERT INTO unique_locks VALUES (4, 15)", &[])
        .unwrap_err();
    assert!(matches!(err, DbError::LockWaitTimeout), "{err:?}");
    run(&mut holder, "ROLLBACK");
    run(&mut writer, "INSERT INTO unique_locks VALUES (4, 15)");
}

#[test]
fn mysql_exclusive_gap_locks_coexist_but_block_inserts() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE gap_t (id INT PRIMARY KEY, k INT UNIQUE)",
    );
    run(&mut setup, "INSERT INTO gap_t VALUES (1, 10), (2, 20)");
    let mut one = engine.session(SessionConfig::mysql());
    let mut two = engine.session(SessionConfig::mysql());
    for session in [&mut one, &mut two] {
        run(session, "SET SESSION innodb_lock_wait_timeout = 0");
        run(session, "START TRANSACTION");
        assert!(ids(session, "SELECT id FROM gap_t WHERE k = 15 FOR UPDATE").is_empty());
    }
    run(&mut setup, "SET SESSION innodb_lock_wait_timeout = 0");
    let err = setup
        .execute("INSERT INTO gap_t VALUES (3, 15)", &[])
        .unwrap_err();
    assert!(matches!(err, DbError::LockWaitTimeout), "{err:?}");
    run(&mut one, "ROLLBACK");
    let err = setup
        .execute("INSERT INTO gap_t VALUES (3, 15)", &[])
        .unwrap_err();
    assert!(matches!(err, DbError::LockWaitTimeout), "{err:?}");
    run(&mut two, "ROLLBACK");
    run(&mut setup, "INSERT INTO gap_t VALUES (3, 15)");
}

#[test]
fn mysql_repeatable_read_dml_locks_empty_secondary_ranges() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE dml_gap (id INT PRIMARY KEY, k INT, v INT, INDEX ix_k (k))",
    );
    run(
        &mut setup,
        "INSERT INTO dml_gap VALUES (1, 10, 0), (2, 20, 0), (3, 40, 0)",
    );
    let mut holder = engine.session(SessionConfig::mysql());
    let mut writer = engine.session(SessionConfig::mysql());
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut writer,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    );
    for statement in [
        "UPDATE dml_gap SET v = 1 WHERE k BETWEEN 12 AND 18",
        "DELETE FROM dml_gap WHERE k BETWEEN 12 AND 18",
    ] {
        run(&mut holder, "START TRANSACTION");
        run(&mut holder, statement);
        let error = writer
            .execute("INSERT INTO dml_gap VALUES (4, 15, 0)", &[])
            .unwrap_err();
        assert!(
            matches!(error, DbError::LockWaitTimeout),
            "{statement}: {error:?}"
        );
        run(&mut holder, "ROLLBACK");
    }
    run(&mut writer, "INSERT INTO dml_gap VALUES (4, 15, 0)");
}

#[test]
fn mysql_full_locking_scan_protects_the_end_gap() {
    let (engine, mut reader, mut writer) = world(SessionConfig::mysql);
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(&mut reader, "START TRANSACTION");
    assert_eq!(ids(&mut reader, "SELECT id FROM a FOR UPDATE"), [1, 2, 3]);
    let error = writer
        .execute("INSERT INTO a VALUES (4, 4)", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    run(&mut reader, "ROLLBACK");
    run(&mut writer, "INSERT INTO a VALUES (4, 4)");
    run(&mut reader, "START TRANSACTION");
    assert!(ids(&mut reader, "SELECT id FROM a WHERE x = 99 FOR UPDATE").is_empty());
    let error = writer
        .execute("INSERT INTO a VALUES (5, 99)", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    run(&mut reader, "ROLLBACK");
    drop(engine);
}

#[test]
fn mysql_serializable_locks_plain_reads_only_in_a_transaction() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE serial_t (id INT PRIMARY KEY, k INT, v INT, INDEX ix_k (k))",
    );
    run(
        &mut setup,
        "INSERT INTO serial_t VALUES (1, 10, 0), (2, 20, 0), (3, 40, 0)",
    );
    let mut reader = engine.session(SessionConfig::mysql());
    let mut writer = engine.session(SessionConfig::mysql());
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
    );
    assert_eq!(
        ids(&mut reader, "SELECT id FROM serial_t WHERE id = 1"),
        [1]
    );
    // A single autocommit SELECT releases any transaction resources immediately.
    run(&mut writer, "UPDATE serial_t SET v = 1 WHERE id = 1");
    run(&mut reader, "START TRANSACTION");
    assert_eq!(
        ids(
            &mut reader,
            "SELECT id FROM serial_t WHERE k BETWEEN 10 AND 25 ORDER BY id"
        ),
        [1, 2]
    );
    for sql in [
        "UPDATE serial_t SET v = 2 WHERE id = 1",
        "INSERT INTO serial_t VALUES (4, 15, 0)",
        "UPDATE serial_t SET k = 15 WHERE id = 3",
        "DELETE FROM serial_t WHERE id = 2",
    ] {
        let err = writer.execute(sql, &[]).unwrap_err();
        assert!(matches!(err, DbError::LockWaitTimeout), "{sql}: {err:?}");
    }
    run(&mut writer, "INSERT INTO serial_t VALUES (5, 50, 0)");
    run(&mut reader, "COMMIT");
    run(&mut writer, "INSERT INTO serial_t VALUES (4, 15, 0)");
    run(&mut reader, "SET autocommit = 0");
    assert_eq!(
        ids(&mut reader, "SELECT id FROM serial_t WHERE id = 1"),
        [1]
    );
    let error = writer
        .execute("UPDATE serial_t SET v = 7 WHERE id = 1", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    run(&mut reader, "ROLLBACK");
    run(&mut writer, "UPDATE serial_t SET v = 7 WHERE id = 1");
}

#[test]
fn mysql_serializable_aggregates_subqueries_and_joins_lock_base_rows() {
    let (_engine, mut reader, mut writer) = world(SessionConfig::mysql);
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
    );
    for (query, write) in [
        (
            "SELECT COUNT(*) FROM a WHERE id BETWEEN 1 AND 2",
            "UPDATE a SET x = 9 WHERE id = 1",
        ),
        (
            "SELECT id FROM a WHERE id IN (SELECT a_id FROM b WHERE id = 3)",
            "UPDATE b SET y = 9 WHERE id = 3",
        ),
        (
            "SELECT a.id FROM a JOIN b ON a.id = b.a_id WHERE b.id = 1",
            "UPDATE b SET y = 9 WHERE id = 1",
        ),
    ] {
        run(&mut reader, "START TRANSACTION");
        run(&mut reader, query);
        let err = writer.execute(write, &[]).unwrap_err();
        assert!(matches!(err, DbError::LockWaitTimeout), "{query}: {err:?}");
        run(&mut reader, "ROLLBACK");
        run(&mut writer, write);
    }
}

#[test]
fn mysql_serializable_join_protects_both_inputs_from_read_committed_writers() {
    let (_engine, mut reader, mut writer) = world(SessionConfig::mysql);
    run(
        &mut writer,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    );
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
    );
    run(&mut reader, "START TRANSACTION");
    assert_eq!(
        ids(
            &mut reader,
            "SELECT a.id FROM a JOIN b ON a.id = b.a_id WHERE b.id = 1"
        ),
        [1]
    );
    for sql in [
        "UPDATE a SET x = 8 WHERE id = 1",
        "UPDATE b SET y = 8 WHERE id = 1",
    ] {
        let error = writer.execute(sql, &[]).unwrap_err();
        assert!(
            matches!(error, DbError::LockWaitTimeout),
            "{sql}: {error:?}"
        );
    }
    run(&mut reader, "ROLLBACK");
    run(&mut writer, "UPDATE a SET x = 8 WHERE id = 1");
    run(&mut writer, "UPDATE b SET y = 8 WHERE id = 1");
    run(&mut reader, "START TRANSACTION");
    run(
        &mut reader,
        "SELECT a.id FROM a JOIN b ON a.id = b.a_id WHERE b.id = 1 FOR UPDATE OF a",
    );
    let error = writer
        .execute("UPDATE b SET y = 9 WHERE id = 1", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::LockWaitTimeout), "{error:?}");
    run(&mut reader, "ROLLBACK");
    run(&mut writer, "UPDATE b SET y = 9 WHERE id = 1");
}

#[test]
fn mysql_serializable_set_branches_and_views_lock_their_base_rows() {
    let (_engine, mut reader, mut writer) = world(SessionConfig::mysql);
    run(
        &mut writer,
        "CREATE VIEW serial_view AS SELECT id, x FROM a",
    );
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
    );
    for (query, writes) in [
        (
            "SELECT id FROM a WHERE id = 1 UNION ALL SELECT id FROM b WHERE id = 3",
            vec![
                "UPDATE a SET x = 8 WHERE id = 1",
                "UPDATE b SET y = 8 WHERE id = 3",
            ],
        ),
        (
            "SELECT id FROM serial_view WHERE id = 2",
            vec!["UPDATE a SET x = 8 WHERE id = 2"],
        ),
        (
            "WITH q AS (SELECT id FROM a WHERE id = 3) SELECT id FROM q",
            vec!["UPDATE a SET x = 8 WHERE id = 3"],
        ),
    ] {
        run(&mut reader, "START TRANSACTION");
        run(&mut reader, query);
        for sql in &writes {
            let error = writer.execute(sql, &[]).unwrap_err();
            assert!(
                matches!(error, DbError::LockWaitTimeout),
                "{query}: {sql}: {error:?}"
            );
        }
        run(&mut reader, "ROLLBACK");
        for sql in writes {
            run(&mut writer, sql);
        }
    }
}

#[test]
fn mysql_repeatable_read_plain_select_does_not_lock() {
    let (_engine, mut reader, mut writer) = world(SessionConfig::mysql);
    run(&mut writer, "SET SESSION innodb_lock_wait_timeout = 0");
    run(&mut reader, "START TRANSACTION");
    assert_eq!(
        ids(
            &mut reader,
            "SELECT id FROM a WHERE id BETWEEN 1 AND 2 ORDER BY id"
        ),
        [1, 2]
    );
    run(&mut writer, "UPDATE a SET x = 7 WHERE id = 1");
    run(&mut writer, "INSERT INTO a VALUES (4, 4)");
    assert_eq!(ids(&mut reader, "SELECT id FROM a ORDER BY id"), [1, 2, 3]);
    run(&mut reader, "ROLLBACK");
}

#[test]
fn mysql_serializable_shared_read_upgrade_detects_deadlock() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    run(
        &mut setup,
        "CREATE TABLE upgrade_t (id INT PRIMARY KEY, n INT NOT NULL)",
    );
    run(&mut setup, "INSERT INTO upgrade_t VALUES (1, 0)");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let mut starts = Vec::new();
    let mut threads = Vec::new();
    for _ in 0..2 {
        let engine = engine.clone();
        let ready = ready_tx.clone();
        let (start_tx, start_rx) = std::sync::mpsc::channel();
        starts.push(start_tx);
        threads.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::mysql());
            run(
                &mut session,
                "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            );
            run(&mut session, "SET SESSION innodb_lock_wait_timeout = 3");
            run(&mut session, "START TRANSACTION");
            assert_eq!(
                ids(&mut session, "SELECT id FROM upgrade_t WHERE id = 1"),
                [1]
            );
            ready.send(()).unwrap();
            start_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            match session.execute("UPDATE upgrade_t SET n = n + 1 WHERE id = 1", &[]) {
                Ok(_) => {
                    run(&mut session, "COMMIT");
                    true
                }
                Err(DbError::DeadlockDetected) => {
                    run(&mut session, "ROLLBACK");
                    false
                }
                Err(error) => panic!("unexpected upgrade error: {error:?}"),
            }
        }));
    }
    drop(ready_tx);
    for _ in 0..2 {
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }
    for start in starts {
        start.send(()).unwrap();
    }
    let committed = threads
        .into_iter()
        .map(|t| t.join().unwrap() as usize)
        .sum::<usize>();
    assert_eq!(committed, 1);
    assert_eq!(ids(&mut setup, "SELECT n FROM upgrade_t WHERE id = 1"), [1]);
}

#[test]
fn mysql_serializable_waiting_range_read_rechecks_committed_insert() {
    let engine = Engine::in_memory().unwrap();
    let mut writer = engine.session(SessionConfig::mysql());
    run(
        &mut writer,
        "CREATE TABLE wait_t (id INT PRIMARY KEY, k INT, INDEX ix_k (k))",
    );
    run(&mut writer, "INSERT INTO wait_t VALUES (1, 10), (3, 30)");
    run(
        &mut writer,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    );
    run(&mut writer, "START TRANSACTION");
    run(&mut writer, "INSERT INTO wait_t VALUES (2, 20)");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let reader_engine = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut session = reader_engine.session(SessionConfig::mysql());
        run(
            &mut session,
            "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        );
        run(&mut session, "SET SESSION innodb_lock_wait_timeout = 5");
        run(&mut session, "START TRANSACTION");
        started_tx.send(()).unwrap();
        let rows = ids(
            &mut session,
            "SELECT id FROM wait_t WHERE k BETWEEN 15 AND 25 ORDER BY id",
        );
        result_tx.send(rows).unwrap();
        run(&mut session, "ROLLBACK");
    });
    started_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(matches!(
        result_rx.recv_timeout(std::time::Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    run(&mut writer, "COMMIT");
    assert_eq!(
        result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap(),
        [2]
    );
    reader.join().unwrap();
}

#[test]
fn mysql_locking_reads_recognize_own_writes_after_an_unrelated_commit() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::mysql());
    let mut other = engine.session(SessionConfig::mysql());
    run(
        &mut owner,
        "CREATE TABLE own_lock_t (id INT PRIMARY KEY, n INT)",
    );
    run(&mut owner, "INSERT INTO own_lock_t VALUES (1, 1)");
    run(&mut owner, "START TRANSACTION");
    run(&mut owner, "UPDATE own_lock_t SET n = 2 WHERE id = 1");
    run(&mut other, "INSERT INTO own_lock_t VALUES (2, 9)");
    assert_eq!(
        ids(
            &mut owner,
            "SELECT n FROM own_lock_t WHERE id = 1 FOR UPDATE"
        ),
        [2]
    );
    run(&mut owner, "UPDATE own_lock_t SET n = n + 1 WHERE id = 1");
    assert_eq!(
        ids(
            &mut owner,
            "SELECT n FROM own_lock_t WHERE id = 1 FOR UPDATE"
        ),
        [3]
    );
    run(&mut owner, "ROLLBACK");
    assert_eq!(
        ids(&mut other, "SELECT n FROM own_lock_t WHERE id = 1"),
        [1]
    );
    assert_eq!(
        ids(&mut other, "SELECT n FROM own_lock_t WHERE id = 2"),
        [9]
    );
}

/// A point read under a lock holds what the same read through the operators
/// does, by primary key and by unique index.
#[test]
fn a_direct_point_read_locks_like_the_planned_one() {
    for config in [SessionConfig::oracle, SessionConfig::mysql] {
        for generic_only in [false, true] {
            let engine = Engine::in_memory().unwrap();
            let mut holder = engine.session(config());
            run(
                &mut holder,
                "CREATE TABLE t (id INT PRIMARY KEY, u INT, v INT, UNIQUE (u))",
            );
            for n in [1, 2, 4] {
                run(
                    &mut holder,
                    &format!("INSERT INTO t VALUES ({n}, {}, 0)", n * 10),
                );
            }
            run(&mut holder, "COMMIT");
            holder.set_plan_controls(trixdb_sql::controls::PlanControls {
                generic_only,
                ..Default::default()
            });
            let mysql = is_mysql(config);
            // The read, the rows it returns and the rows it holds. MySQL holds
            // what it visited, Oracle what it returned.
            let rejected = if mysql { vec![2] } else { vec![] };
            for (sql, returned, locked) in [
                ("SELECT id FROM t WHERE id = 2", vec![2], vec![2]),
                ("SELECT id FROM t WHERE u = 20", vec![2], vec![2]),
                (
                    "SELECT id FROM t WHERE id = 2 AND v = 1",
                    vec![],
                    rejected.clone(),
                ),
                ("SELECT id FROM t WHERE u = 20 AND v = 1", vec![], rejected),
                ("SELECT id FROM t WHERE id = 3", vec![], vec![]),
                ("SELECT id FROM t WHERE u = 30", vec![], vec![]),
            ] {
                for clause in ["FOR UPDATE", "FOR UPDATE NOWAIT", "FOR UPDATE SKIP LOCKED"] {
                    let sql = format!("{sql} {clause}");
                    run(&mut holder, if mysql { "BEGIN" } else { "COMMIT" });
                    holder.reset_plan_stats();
                    assert_eq!(ids(&mut holder, &sql), returned, "{sql} {generic_only}");
                    let direct = holder.plan_stats().simple_selects;
                    assert_eq!(direct, u64::from(!generic_only), "{sql}");
                    let mut other = engine.session(config());
                    assert_eq!(held(&mut other, "t"), locked, "{sql} {generic_only}");
                    run(&mut other, "ROLLBACK");
                    run(&mut holder, "ROLLBACK");
                    assert_eq!(held(&mut other, "t"), Vec::<i64>::new(), "{sql}");
                }
            }
            // A row another transaction holds.
            let mut other = engine.session(config());
            if mysql {
                run(&mut other, "BEGIN");
            }
            assert_eq!(
                ids(&mut other, "SELECT id FROM t WHERE id = 2 FOR UPDATE"),
                [2]
            );
            for key in ["id = 2", "u = 20"] {
                assert_eq!(
                    ids(
                        &mut holder,
                        &format!("SELECT id FROM t WHERE {key} FOR UPDATE SKIP LOCKED")
                    ),
                    Vec::<i64>::new()
                );
                let error = holder
                    .execute(
                        &format!("SELECT id FROM t WHERE {key} FOR UPDATE NOWAIT"),
                        &[],
                    )
                    .err()
                    .unwrap();
                assert!(
                    !matches!(error, DbError::Internal(_)),
                    "{key} {generic_only}: {error:?}"
                );
            }
        }
    }
}
