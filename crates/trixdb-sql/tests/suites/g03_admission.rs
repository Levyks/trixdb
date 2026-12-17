//! G03: one admission boundary for every statement.
//!
//! No execution path may skip the session restrictions (read-only session,
//! READ ONLY transaction) or the privilege check. The optimized batch path and
//! the per-row path (forced here by an unrelated trigger) must refuse the same
//! things before any effect, and the MySQL database commands run through the
//! same boundary. Cases that read the admission recorder need `test-support`.

#[allow(unused_imports)]
use trixdb_sql::SessionTestControl as _;
use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, Session, SessionConfig};

use crate::support::rows;

// ---------------------------------------------------------------- helpers

fn oracle() -> SessionConfig {
    SessionConfig::oracle()
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The error of a statement that must fail. A query is lazy: it is read to
/// the end, because a stored function in it runs, and can be refused, only
/// when its rows are fetched.
fn fail(session: &mut Session, sql: &str) -> DbError {
    match session.execute(sql, &[]) {
        Ok(execution) => match execution.outcome {
            trixdb_engine::result::Outcome::Rows(cursor) => match cursor.into_rows() {
                Ok(_) => panic!("{sql}: succeeded"),
                Err(error) => error,
            },
            _ => panic!("{sql}: succeeded"),
        },
        Err(error) => error,
    }
}

fn values(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    rows(
        session
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}")),
    )
}

fn number(session: &mut Session, sql: &str) -> i64 {
    match &values(session, sql)[0][0] {
        Value::Int64(n) => *n,
        other => panic!("{sql}: expected an integer, got {other:?}"),
    }
}

fn count(session: &mut Session, sql: &str) -> usize {
    values(session, sql).len()
}

fn is_read_only_session(error: &DbError) -> bool {
    matches!(error, DbError::InsufficientPrivileges(message) if message == "connection is read-only")
}

fn is_read_only_transaction(error: &DbError) -> bool {
    matches!(error, DbError::ReadOnlyTransaction)
}

/// Whether the session has no open transaction: `SET TRANSACTION` is only
/// legal first in a transaction.
fn has_no_transaction(session: &mut Session) -> bool {
    session.execute("SET TRANSACTION READ ONLY", &[]).is_ok()
}

#[derive(Clone, Copy, Debug)]
enum Restriction {
    ReadOnlySession,
    ReadOnlyTransaction,
}

const RESTRICTIONS: [Restriction; 2] = [
    Restriction::ReadOnlySession,
    Restriction::ReadOnlyTransaction,
];

impl Restriction {
    fn applies(self, session: &mut Session) {
        match self {
            Restriction::ReadOnlySession => session.set_read_only(true),
            Restriction::ReadOnlyTransaction => run(session, "SET TRANSACTION READ ONLY"),
        }
    }

    fn matches(self, error: &DbError) -> bool {
        match self {
            Restriction::ReadOnlySession => is_read_only_session(error),
            Restriction::ReadOnlyTransaction => is_read_only_transaction(error),
        }
    }
}

/// `b (id, v)` has no primary key (so it draws hidden rowids) and `sq` feeds
/// `id`. With `trigger`, an unrelated trigger exists, which sends batches down
/// the per-row path.
fn setup(trigger: bool) -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(oracle());
    run(&mut admin, "CREATE TABLE b (id NUMBER, v NUMBER)");
    run(&mut admin, "CREATE SEQUENCE sq");
    if trigger {
        run(
            &mut admin,
            "CREATE OR REPLACE TRIGGER b_trg BEFORE INSERT ON b FOR EACH ROW BEGIN NULL; END;",
        );
    }
    admin.commit().unwrap();
    (engine, admin)
}

/// What the next insert of `admin` sees: the sequence value and the hidden
/// rowid it receives. A refused batch must leave both as on a fresh engine.
fn next_sequence_and_rowid(admin: &mut Session) -> (Value, Value) {
    run(admin, "INSERT INTO b VALUES (sq.NEXTVAL, 0)");
    let row = values(admin, "SELECT id, _rowid FROM b").remove(0);
    admin.rollback().unwrap();
    (row[0].clone(), row[1].clone())
}

fn batch_rows(n: i64) -> Vec<Vec<Value>> {
    (1..=n).map(|v| vec![Value::Int64(v)]).collect()
}

// ------------------------------------------------- batches under restrictions

#[test]
fn restricted_session_refuses_a_batch_before_any_effect_on_both_paths() {
    for restriction in RESTRICTIONS {
        for trigger in [false, true] {
            let label = format!("{restriction:?}, trigger={trigger}");
            let (engine, mut admin) = setup(trigger);
            let baseline = {
                let (_engine, mut fresh) = setup(trigger);
                next_sequence_and_rowid(&mut fresh)
            };
            let stmt = admin
                .prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)")
                .unwrap();
            admin.rollback().unwrap();

            let mut session = engine.session(oracle());
            restriction.applies(&mut session);
            let failure = session
                .execute_many(&stmt, &batch_rows(3))
                .expect_err(&label);
            assert_eq!(failure.row, 0, "{label}");
            assert!(
                restriction.matches(&failure.error),
                "{label}: {:?}",
                failure.error
            );

            assert_eq!(
                count(&mut admin, "SELECT id FROM b"),
                0,
                "{label}: rows written"
            );
            assert_eq!(
                next_sequence_and_rowid(&mut admin),
                baseline,
                "{label}: sequence or rowid was used"
            );
            // No transaction was opened, none committed, the restriction holds.
            assert!(
                has_no_transaction(&mut session),
                "{label}: a transaction was opened"
            );
            if let Restriction::ReadOnlyTransaction = restriction {
                let error = fail(&mut session, "INSERT INTO b VALUES (1, 1)");
                assert!(
                    is_read_only_transaction(&error),
                    "{label}: the READ ONLY transaction ended"
                );
            }
        }
    }
}

#[test]
fn read_only_session_batch_leaves_the_open_transaction_alone() {
    for trigger in [false, true] {
        let (engine, mut admin) = setup(trigger);
        run(&mut admin, "CREATE TABLE p (id NUMBER PRIMARY KEY)");
        let stmt = admin.prepare("INSERT INTO p VALUES (?)").unwrap();
        admin.rollback().unwrap();
        let mut session = engine.session(oracle());
        run(&mut session, "INSERT INTO p VALUES (100)");
        run(&mut session, "SAVEPOINT mark");
        session.set_read_only(true);
        let failure = session.execute_many(&stmt, &batch_rows(3)).unwrap_err();
        assert!(is_read_only_session(&failure.error));
        // The pending row and the savepoint survive the denial.
        run(&mut session, "ROLLBACK TO SAVEPOINT mark");
        assert_eq!(
            number(&mut session, "SELECT COUNT(*) FROM p"),
            1,
            "trigger={trigger}"
        );
        session.set_read_only(false);
        session.commit().unwrap();
        assert_eq!(number(&mut admin, "SELECT COUNT(*) FROM p"), 1);
    }
}

// ----------------------------------------------- read-only session statements

#[test]
fn read_only_session_refuses_every_effect_and_keeps_reading() {
    let (engine, mut admin) = setup(false);
    run(&mut admin, "CREATE VIEW bv AS SELECT id, v FROM b");
    admin.commit().unwrap();
    let mut ro = engine.session(oracle());
    ro.set_read_only(true);
    let refused = [
        "CREATE TABLE x (id NUMBER)",
        "DROP TABLE b",
        "TRUNCATE TABLE b",
        "INSERT INTO b VALUES (1, 1)",
        "INSERT INTO bv VALUES (1, 1)",
        "UPDATE b SET v = 1",
        "DELETE FROM b",
        "INSERT INTO b VALUES (1, 1) RETURNING id",
        "MERGE INTO b USING dual ON (b.id = 1) WHEN MATCHED THEN UPDATE SET v = 2",
        "INSERT ALL INTO b VALUES (1, 1) SELECT * FROM dual",
        "SELECT id FROM b FOR UPDATE",
        "SELECT 1 FROM dual WHERE EXISTS (SELECT 1 FROM b FOR UPDATE)",
        "SELECT sq.NEXTVAL FROM dual",
        "WITH w AS (INSERT INTO b VALUES (1, 1) RETURNING id) SELECT * FROM w",
        "EXPLAIN PLAN FOR INSERT INTO b VALUES (1, 1)",
        "CREATE USER nobody IDENTIFIED BY secret",
    ];
    for sql in refused {
        let error = fail(&mut ro, sql);
        assert!(is_read_only_session(&error), "{sql}: {error:?}");
    }
    // The prepared single path obeys it too.
    let insert = admin.prepare("INSERT INTO b VALUES (?, 1)").unwrap();
    admin.rollback().unwrap();
    let error = ro
        .execute_prepared(&insert, &[Value::Int64(1)])
        .unwrap_err();
    assert!(is_read_only_session(&error), "{error:?}");

    // Reads, transaction control and session settings still work.
    for sql in [
        "SELECT id FROM b",
        "SELECT * FROM bv",
        "SELECT 1 FROM dual",
        "EXPLAIN PLAN FOR SELECT id FROM b",
        "SAVEPOINT s1",
        "ROLLBACK TO SAVEPOINT s1",
        "COMMIT",
        "ROLLBACK",
        "SET TRANSACTION READ ONLY",
        "ALTER SESSION SET NLS_DATE_FORMAT = 'DD/MM/YYYY'",
    ] {
        run(&mut ro, sql);
    }
    // Nothing was written, no sequence value was drawn.
    assert_eq!(count(&mut admin, "SELECT id FROM b"), 0);
    assert_eq!(number(&mut admin, "SELECT sq.NEXTVAL FROM dual"), 1);
}

#[test]
fn read_only_transaction_refuses_writes_and_locks_but_not_nextval_or_ddl() {
    let (engine, mut admin) = setup(false);
    run(&mut admin, "INSERT INTO b VALUES (1, 1)");
    admin.commit().unwrap();
    let mut session = engine.session(oracle());
    run(&mut session, "SET TRANSACTION READ ONLY");
    for sql in [
        "INSERT INTO b VALUES (2, 2)",
        "UPDATE b SET v = 5",
        "DELETE FROM b",
        "SELECT id FROM b FOR UPDATE",
        "SELECT 1 FROM dual WHERE EXISTS (SELECT 1 FROM b FOR UPDATE)",
    ] {
        let error = fail(&mut session, sql);
        assert!(is_read_only_transaction(&error), "{sql}: {error:?}");
    }
    // Reads and NEXTVAL are allowed; NEXTVAL advances.
    assert_eq!(number(&mut session, "SELECT id FROM b"), 1);
    assert_eq!(number(&mut session, "SELECT sq.NEXTVAL FROM dual"), 1);
    assert_eq!(number(&mut session, "SELECT sq.NEXTVAL FROM dual"), 2);
    // Still read-only after the refusals and the reads.
    assert!(is_read_only_transaction(&fail(
        &mut session,
        "DELETE FROM b"
    )));
    // DDL is allowed, commits, and ends the READ ONLY transaction.
    run(&mut session, "CREATE TABLE made (id NUMBER)");
    run(&mut session, "INSERT INTO b VALUES (3, 3)");
    session.commit().unwrap();
    assert_eq!(count(&mut admin, "SELECT id FROM b"), 2);
}

// ------------------------------------------------------- MySQL database commands

fn mysql(autocommit: bool) -> SessionConfig {
    SessionConfig {
        autocommit,
        ..SessionConfig::mysql()
    }
}

#[test]
fn read_only_session_refuses_database_ddl_and_leaves_pending_work_pending() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(mysql(false));
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
    run(&mut s, "CREATE DATABASE keep");
    run(&mut s, "INSERT INTO t VALUES (1)");
    s.set_read_only(true);
    for sql in [
        "CREATE DATABASE fresh",
        "CREATE SCHEMA fresh2",
        "CREATE DATABASE IF NOT EXISTS keep",
        "DROP DATABASE keep",
        "DROP DATABASE IF EXISTS gone",
    ] {
        let error = fail(&mut s, sql);
        assert!(is_read_only_session(&error), "{sql}: {error:?}");
    }
    // The pending INSERT was not committed by any of them.
    run(&mut s, "ROLLBACK");
    assert_eq!(count(&mut s, "SELECT * FROM t"), 0);
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'fresh'"), 0);
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'fresh2'"), 0);
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'keep'"), 1);
    // Session settings and the other session commands still work.
    run(&mut s, "SET @x = 1");
    run(&mut s, "SHOW DATABASES");
    run(&mut s, "DESCRIBE t");
}

#[test]
fn multi_name_drop_database_is_a_syntax_error_and_commits_nothing() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(mysql(false));
    run(&mut s, "CREATE DATABASE a");
    run(&mut s, "CREATE DATABASE b");
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
    run(&mut s, "INSERT INTO t VALUES (1)");
    let error = fail(&mut s, "DROP DATABASE a, b");
    assert!(matches!(error, DbError::Syntax(_)), "{error:?}");
    run(&mut s, "ROLLBACK");
    assert_eq!(
        count(&mut s, "SELECT * FROM t"),
        0,
        "the pending INSERT was committed"
    );
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'a'"), 1);
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'b'"), 1);
}

#[test]
fn describe_keeps_quoted_names() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(mysql(true));
    run(
        &mut s,
        "CREATE TABLE `my table` (`select` INT PRIMARY KEY, `a b` INT)",
    );
    run(&mut s, "CREATE TABLE `order` (id INT PRIMARY KEY)");
    let fields: Vec<Value> = values(&mut s, "DESCRIBE `my table`")
        .into_iter()
        .map(|row| row[0].clone())
        .collect();
    assert_eq!(
        fields,
        vec![
            Value::Varchar("select".into()),
            Value::Varchar("a b".into())
        ]
    );
    assert_eq!(count(&mut s, "DESC `order`"), 1);
    assert_eq!(count(&mut s, "DESCRIBE `DEFAULT`.`my table`"), 2);
}

// ------------------------------------------------------- restricted principals

fn config(schema: &str) -> SessionConfig {
    SessionConfig {
        schema: schema.into(),
        ..oracle()
    }
}

/// SCOTT owns `emp`; BOB can only log in until granted something.
fn accounts(trigger: bool) -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(config("SCOTT"));
    for sql in [
        "CREATE TABLE emp (id INTEGER PRIMARY KEY, sal INTEGER)",
        "CREATE TABLE other (x INTEGER)",
        "INSERT INTO emp VALUES (1, 100)",
        "COMMIT",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
    ] {
        run(&mut admin, sql);
    }
    if trigger {
        run(
            &mut admin,
            "CREATE OR REPLACE TRIGGER emp_trg BEFORE INSERT ON emp FOR EACH ROW BEGIN NULL; END;",
        );
    }
    (engine, admin)
}

fn pairs(n: i64, first: i64) -> Vec<Vec<Value>> {
    (0..n)
        .map(|i| vec![Value::Int64(first + i), Value::Int64(1)])
        .collect()
}

#[test]
fn a_revoked_user_is_refused_the_same_way_on_both_batch_paths() {
    let mut errors = Vec::new();
    for trigger in [false, true] {
        let (engine, mut admin) = accounts(trigger);
        run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
        let mut bob = engine.login(config("BOB")).unwrap();
        let insert = bob
            .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
            .unwrap();
        bob.execute_many(&insert, &pairs(2, 10)).unwrap();
        bob.commit().unwrap();
        assert_eq!(count(&mut admin, "SELECT id FROM emp"), 3);

        // Between two batches the grant disappears.
        run(&mut admin, "REVOKE ALL ON emp FROM bob");
        let refused = bob.execute_many(&insert, &pairs(2, 20)).unwrap_err();
        assert_eq!(refused.row, 0);
        assert!(
            matches!(refused.error, DbError::TableNotFound(_)),
            "trigger={trigger}: {:?}",
            refused.error
        );
        errors.push(refused.error.to_string());
        bob.commit().unwrap();
        assert_eq!(
            count(&mut admin, "SELECT id FROM emp"),
            3,
            "trigger={trigger}"
        );
    }
    assert_eq!(errors[0], errors[1], "both paths give the same error");
}

#[test]
fn authorized_batches_and_statements_still_commit() {
    for trigger in [false, true] {
        let (engine, mut admin) = accounts(trigger);
        run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
        let mut bob = engine
            .login(SessionConfig {
                autocommit: true,
                ..config("BOB")
            })
            .unwrap();
        let insert = bob
            .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
            .unwrap();
        let done = bob.execute_many(&insert, &pairs(3, 10)).unwrap();
        assert_eq!(done.affected, 3);
        run(&mut bob, "INSERT INTO scott.emp VALUES (50, 5)");
        // Autocommit published both without a COMMIT from bob.
        assert_eq!(
            count(&mut admin, "SELECT id FROM emp"),
            5,
            "trigger={trigger}"
        );
    }
    // The unrestricted batch commits too, on both paths.
    for trigger in [false, true] {
        let (engine, mut admin) = setup(trigger);
        let mut session = engine.session(SessionConfig {
            autocommit: true,
            ..oracle()
        });
        let stmt = session
            .prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)")
            .unwrap();
        assert_eq!(
            session
                .execute_many(&stmt, &batch_rows(4))
                .unwrap()
                .affected,
            4
        );
        assert_eq!(
            count(&mut admin, "SELECT id FROM b"),
            4,
            "trigger={trigger}"
        );
    }
}

#[test]
fn ddl_refused_for_privilege_still_precommits_in_oracle() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    run(&mut bob, "INSERT INTO scott.emp VALUES (2, 2)");
    let error = fail(&mut bob, "CREATE TABLE mine (id INTEGER)");
    assert!(
        matches!(error, DbError::InsufficientPrivileges(_)),
        "{error:?}"
    );
    bob.rollback().unwrap();
    assert_eq!(
        count(&mut admin, "SELECT id FROM emp"),
        2,
        "the pending INSERT was not committed"
    );
}

/// BOB as a MySQL-dialect session; the principal itself comes from Oracle DDL.
fn mysql_bob(engine: &Engine, autocommit: bool) -> Session {
    engine
        .login(SessionConfig {
            schema: "BOB".into(),
            user: "BOB".into(),
            autocommit,
            ..SessionConfig::mysql()
        })
        .unwrap()
}

#[test]
fn restricted_mysql_user_needs_create_and_drop_user_for_database_ddl() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT CREATE TABLE TO bob");
    let mut bob = mysql_bob(&engine, false);
    run(&mut bob, "CREATE TABLE mine (id INT PRIMARY KEY)");
    run(&mut bob, "INSERT INTO mine VALUES (1)");

    // Refused, and the refused DDL still committed the pending INSERT.
    for sql in [
        "CREATE DATABASE newdb",
        "CREATE SCHEMA newdb",
        "DROP DATABASE IF EXISTS newdb",
    ] {
        let error = fail(&mut bob, sql);
        assert!(
            matches!(error, DbError::InsufficientPrivileges(_)),
            "{sql}: {error:?}"
        );
    }
    run(&mut bob, "ROLLBACK");
    assert_eq!(
        count(&mut bob, "SELECT * FROM mine"),
        1,
        "pre-commit did not run"
    );
    assert_eq!(count(&mut bob, "SHOW DATABASES LIKE 'newdb'"), 0);

    // Allowed after the grant.
    run(&mut admin, "GRANT CREATE USER, DROP USER TO bob");
    run(&mut bob, "CREATE DATABASE newdb");
    assert_eq!(count(&mut bob, "SHOW DATABASES LIKE 'newdb'"), 1);
    run(&mut bob, "DROP DATABASE newdb");
    assert_eq!(count(&mut bob, "SHOW DATABASES LIKE 'newdb'"), 0);
    run(&mut bob, "CREATE DATABASE newdb");

    // Refused again after the revoke.
    run(&mut admin, "REVOKE CREATE USER, DROP USER FROM bob");
    for sql in ["CREATE DATABASE other_db", "DROP DATABASE newdb"] {
        let error = fail(&mut bob, sql);
        assert!(
            matches!(error, DbError::InsufficientPrivileges(_)),
            "{sql}: {error:?}"
        );
    }
    assert_eq!(count(&mut bob, "SHOW DATABASES LIKE 'newdb'"), 1);
    assert_eq!(count(&mut bob, "SHOW DATABASES LIKE 'other_db'"), 0);

    // A DBA passes without the individual privileges.
    run(&mut admin, "GRANT DBA TO bob");
    run(&mut bob, "DROP DATABASE newdb");
}

// ----------------------------------------------------------- namespace writes

#[test]
fn a_read_only_session_registers_no_namespace() {
    let engine = Engine::in_memory().unwrap();
    let registered = |schema: &str| engine.catalog().pin().namespace_user_id(schema).is_some();
    let mut ro = engine.session(config("GHOST_RO"));
    ro.set_read_only(true);
    run(&mut ro, "SELECT 1 FROM dual");
    run(&mut ro, "COMMIT");
    fail(&mut ro, "CREATE TABLE t (id NUMBER)");
    assert!(
        !registered("GHOST_RO"),
        "a read-only session wrote a namespace"
    );
    // The same schema registers as soon as a writable session uses it.
    let mut rw = engine.session(config("GHOST_RO"));
    run(&mut rw, "SELECT 1 FROM dual");
    assert!(registered("GHOST_RO"));
}

#[test]
fn a_refused_restricted_user_registers_no_namespace() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    let registered = |schema: &str| engine.catalog().pin().namespace_user_id(schema).is_some();
    // BOB logs in with a current schema nobody has used yet.
    let mut bob = engine
        .login(SessionConfig {
            schema: "GHOST_USER".into(),
            user: "BOB".into(),
            ..oracle()
        })
        .unwrap();
    for sql in [
        "INSERT INTO scott.emp VALUES (9, 9)",
        "DROP TABLE scott.emp",
        "DELETE FROM scott.emp",
    ] {
        fail(&mut bob, sql);
    }
    assert!(
        !registered("GHOST_USER"),
        "a refused statement wrote a namespace"
    );
    // An authorized statement registers it afterwards.
    run(&mut bob, "SELECT sal FROM scott.emp");
    assert!(registered("GHOST_USER"));
}

// --------------------------------------------------- batch failure positions

#[test]
fn a_failed_batch_names_its_row_and_keeps_earlier_transaction_work_on_both_paths() {
    for trigger in [false, true] {
        for (failing, label) in [(0usize, "first"), (1, "middle"), (2, "last")] {
            let (engine, mut admin) = setup(trigger);
            run(&mut admin, "CREATE TABLE p (id NUMBER PRIMARY KEY)");
            let stmt = admin.prepare("INSERT INTO p VALUES (?)").unwrap();
            admin.rollback().unwrap();
            let mut session = engine.session(oracle());
            run(&mut session, "INSERT INTO p VALUES (100)");
            // Row `failing` repeats the pending row's key.
            let mut batch = batch_rows(3);
            batch[failing] = vec![Value::Int64(100)];
            let failure = session.execute_many(&stmt, &batch).unwrap_err();
            assert_eq!(
                failure.row, failing,
                "{label}, trigger={trigger}: {:?}",
                failure.error
            );
            assert!(
                matches!(failure.error, DbError::UniqueViolation(_)),
                "{label}, trigger={trigger}: {:?}",
                failure.error
            );
            // Nothing from the batch is left; the earlier work is still there
            // and still pending.
            let ids = values(&mut session, "SELECT id FROM p");
            assert_eq!(
                ids,
                vec![vec![Value::Int64(100)]],
                "{label}, trigger={trigger}"
            );
            assert_eq!(
                count(&mut admin, "SELECT id FROM p"),
                0,
                "{label}: committed early"
            );
            session.commit().unwrap();
            assert_eq!(count(&mut admin, "SELECT id FROM p"), 1, "{label}");
        }
    }
}

// ----------------------------------------------------------- zero-row batches

#[test]
fn a_zero_row_batch_validates_the_handle_and_does_nothing() {
    let (engine, mut admin) = setup(false);
    let stmt = admin
        .prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)")
        .unwrap();
    admin.rollback().unwrap();

    // Valid handle: zero affected rows, no transaction, no sequence value.
    let mut same = engine.session(oracle());
    let done = same.execute_many(&stmt, &[]).unwrap();
    assert_eq!(done.affected, 0);
    assert!(has_no_transaction(&mut same));
    assert_eq!(number(&mut admin, "SELECT sq.NEXTVAL FROM dual"), 1);
    assert_eq!(count(&mut admin, "SELECT id FROM b"), 0);

    // Nothing is admitted, so even a read-only session gets its zero.
    let mut ro = engine.session(oracle());
    ro.set_read_only(true);
    assert_eq!(ro.execute_many(&stmt, &[]).unwrap().affected, 0);

    // A handle compiled under another session context is refused.
    let mut elsewhere = engine.session(config("ELSEWHERE"));
    let refused = elsewhere.execute_many(&stmt, &[]).unwrap_err();
    assert!(
        refused
            .error
            .to_string()
            .contains("different session context"),
        "{:?}",
        refused.error
    );
    assert!(
        engine
            .catalog()
            .pin()
            .namespace_user_id("ELSEWHERE")
            .is_none(),
        "an empty batch registered a namespace"
    );

    // Foreign handle.
    let (_other_engine, mut other_admin) = setup(false);
    let foreign_stmt = other_admin.prepare("INSERT INTO b VALUES (1, ?)").unwrap();
    let foreign = same.execute_many(&foreign_stmt, &[]).unwrap_err();
    assert!(
        foreign.error.to_string().contains("different engine"),
        "{:?}",
        foreign.error
    );

    // Stale handle: DDL changed the catalog after it was compiled.
    run(&mut admin, "CREATE TABLE later (id NUMBER)");
    let stale = same.execute_many(&stmt, &[]).unwrap_err();
    assert!(
        stale.error.to_string().contains("stale"),
        "{:?}",
        stale.error
    );
}

#[test]
fn prepared_describe_is_unchanged_by_admission() {
    // Describing needs no session restriction check (it reveals columns, not
    // data); executing does.
    let (engine, mut admin) = setup(false);
    let mut ro = engine.session(oracle());
    ro.set_read_only(true);
    let select = ro.prepare("SELECT id FROM b").unwrap();
    ro.execute_prepared(&select, &[]).unwrap();
    let insert = admin.prepare("INSERT INTO b VALUES (?, 1)").unwrap();
    admin.rollback().unwrap();
    let error = ro
        .execute_prepared(&insert, &[Value::Int64(1)])
        .unwrap_err();
    assert!(is_read_only_session(&error), "{error:?}");
}

// ============================================================ rights of stored code

/// SCOTT (no principal record: the trusted embedded owner) owns `emp`,
/// `secret` and `audit`. HR is a created user that owns stored units; BOB can
/// only log in.
fn world() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(config("SCOTT"));
    for sql in [
        "CREATE TABLE emp (id INTEGER PRIMARY KEY, sal INTEGER)",
        "CREATE TABLE secret (id INTEGER PRIMARY KEY)",
        "CREATE TABLE audit (n INTEGER)",
        "INSERT INTO emp VALUES (1, 100)",
        "INSERT INTO emp VALUES (2, 200)",
        "INSERT INTO secret VALUES (7)",
        "COMMIT",
        "CREATE USER bob IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO bob",
        "CREATE USER hr IDENTIFIED BY secret",
        "GRANT CREATE SESSION TO hr",
        "CREATE OR REPLACE FUNCTION hr.peek RETURN NUMBER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM scott.secret; RETURN n; END;",
        "CREATE OR REPLACE FUNCTION hr.who RETURN VARCHAR2 IS u VARCHAR2(30); \
         BEGIN SELECT USER INTO u FROM dual; RETURN u; END;",
    ] {
        run(&mut admin, sql);
    }
    (engine, admin)
}

fn insufficient(error: &DbError, needle: &str) -> bool {
    matches!(error, DbError::InsufficientPrivileges(message) if message.contains(needle))
}

/// Refused for want of a privilege, as the user sees it: either a named
/// privilege, or the object does not exist for them.
fn denied(error: &DbError) -> bool {
    matches!(
        error,
        DbError::InsufficientPrivileges(_) | DbError::TableNotFound(_)
    )
}

#[test]
fn a_function_needs_execute_and_runs_with_its_owners_rights() {
    let (engine, mut admin) = world();
    let mut bob = engine.login(config("BOB")).unwrap();

    // No EXECUTE: refused before the function runs.
    let error = fail(&mut bob, "SELECT hr.peek() FROM dual");
    assert!(insufficient(&error, "EXECUTE on HR.PEEK"), "{error:?}");

    // With EXECUTE the body still runs as HR, who cannot read SCOTT.SECRET.
    run(&mut admin, "GRANT EXECUTE ON hr.peek TO bob");
    let error = fail(&mut bob, "SELECT hr.peek() FROM dual");
    assert!(
        denied(&error),
        "the body ran with the caller's or no rights: {error:?}"
    );

    // HR may read it: BOB, who may not, reads it through HR's function.
    run(&mut admin, "GRANT SELECT ON secret TO hr");
    assert!(denied(&fail(&mut bob, "SELECT id FROM scott.secret")));
    assert_eq!(number(&mut bob, "SELECT hr.peek() FROM dual"), 1);
    // USER stays the caller inside the function.
    run(&mut admin, "GRANT EXECUTE ON hr.who TO bob");
    assert_eq!(
        values(&mut bob, "SELECT hr.who() FROM dual")[0][0],
        Value::Varchar("BOB".into())
    );

    // A revoke is seen by the next statement, in the function's SQL too.
    run(&mut admin, "REVOKE SELECT ON secret FROM hr");
    assert!(denied(&fail(&mut bob, "SELECT hr.peek() FROM dual")));
    run(&mut admin, "GRANT SELECT ON secret TO hr");
    run(&mut admin, "REVOKE EXECUTE ON hr.peek FROM bob");
    let error = fail(&mut bob, "SELECT hr.peek() FROM dual");
    assert!(insufficient(&error, "EXECUTE on HR.PEEK"), "{error:?}");

    // The owner needs no EXECUTE on its own unit; the embedded owner is not
    // special for a unit whose owner is a created user.
    let mut hr = engine.login(config("HR")).unwrap();
    assert_eq!(number(&mut hr, "SELECT hr.peek() FROM dual"), 1);
    run(&mut admin, "REVOKE SELECT ON secret FROM hr");
    assert!(denied(&fail(&mut admin, "SELECT hr.peek() FROM dual")));
    // EXECUTE ANY PROCEDURE stands in for the grant.
    run(&mut admin, "GRANT SELECT ON secret TO hr");
    run(&mut admin, "GRANT EXECUTE ANY PROCEDURE TO bob");
    assert_eq!(number(&mut bob, "SELECT hr.peek() FROM dual"), 1);
}

#[test]
fn a_view_write_needs_the_callers_privilege_on_the_view_and_nothing_of_its_owner() {
    let (engine, mut admin) = world();
    for sql in [
        "GRANT CREATE VIEW TO hr",
        "GRANT SELECT ON emp TO hr WITH GRANT OPTION",
        "CREATE OR REPLACE VIEW hr.ev AS SELECT id, sal FROM scott.emp",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    let writes = [
        "INSERT INTO hr.ev VALUES (9, 9)",
        "UPDATE hr.ev SET sal = 1",
        "DELETE FROM hr.ev",
    ];
    // Without a privilege on the view the writes are refused for it.
    for sql in writes {
        assert!(denied(&fail(&mut bob, sql)), "{sql}");
    }
    // A view is written only through INSTEAD OF triggers, whose owner performs
    // the base writes, so HR (who holds only SELECT on the base) is not asked
    // for a write privilege: the privilege check passes on the caller's
    // privilege on the view and the engine's own limit answers.
    run(&mut admin, "GRANT INSERT, UPDATE, DELETE ON hr.ev TO bob");
    for sql in writes {
        let error = fail(&mut bob, sql);
        assert!(matches!(error, DbError::Unsupported(_)), "{sql}: {error:?}");
    }
}

#[test]
fn returning_needs_select_on_the_target() {
    let (engine, mut admin) = world();
    run(&mut admin, "GRANT INSERT, UPDATE, DELETE ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    for sql in [
        "INSERT INTO scott.emp VALUES (9, 9) RETURNING id",
        "UPDATE scott.emp SET sal = 1 RETURNING id",
        "DELETE FROM scott.emp WHERE id = 9 RETURNING id",
    ] {
        let error = fail(&mut bob, sql);
        assert!(denied(&error), "{sql}: {error:?}");
        bob.rollback().unwrap();
    }
    // Without RETURNING the same writes pass the privilege check.
    run(&mut bob, "INSERT INTO scott.emp VALUES (9, 9)");
    run(&mut bob, "ROLLBACK");
    // With SELECT the privilege check passes; whatever answers next is the
    // engine's own, not a refusal.
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    for sql in [
        "INSERT INTO scott.emp VALUES (9, 9) RETURNING id",
        "UPDATE scott.emp SET sal = 1 RETURNING id",
        "DELETE FROM scott.emp WHERE id = 9 RETURNING id",
    ] {
        if let Err(error) = bob.execute(sql, &[]) {
            assert!(!denied(&error), "{sql}: {error:?}");
        }
        bob.rollback().unwrap();
    }
}

#[test]
fn execute_grants_survive_reopen_follow_revoke_and_drop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("execute.db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session(config("SCOTT"));
        for sql in [
            "CREATE USER bob IDENTIFIED BY secret",
            "GRANT CREATE SESSION TO bob",
            "CREATE USER hr IDENTIFIED BY secret",
            "CREATE OR REPLACE FUNCTION hr.one RETURN NUMBER IS BEGIN RETURN 1; END;",
            "GRANT EXECUTE ON hr.one TO bob",
        ] {
            run(&mut admin, sql);
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut bob = engine.login(config("BOB")).unwrap();
        assert_eq!(number(&mut bob, "SELECT hr.one() FROM dual"), 1);
        let mut admin = engine.session(config("SCOTT"));
        run(&mut admin, "REVOKE EXECUTE ON hr.one FROM bob");
        assert!(insufficient(
            &fail(&mut bob, "SELECT hr.one() FROM dual"),
            "EXECUTE on HR.ONE"
        ));
        run(&mut admin, "GRANT EXECUTE ON hr.one TO bob");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut bob = engine.login(config("BOB")).unwrap();
        assert_eq!(number(&mut bob, "SELECT hr.one() FROM dual"), 1);
        // Dropping the unit drops its grants: a new unit of the same name is
        // not inherited.
        let mut admin = engine.session(config("SCOTT"));
        run(&mut admin, "DROP FUNCTION hr.one");
        run(
            &mut admin,
            "CREATE OR REPLACE FUNCTION hr.one RETURN NUMBER IS BEGIN RETURN 2; END;",
        );
        assert!(insufficient(
            &fail(&mut bob, "SELECT hr.one() FROM dual"),
            "EXECUTE on HR.ONE"
        ));
        // A grant on something that does not exist is an error, and a
        // revoke of one that was never made says so.
        assert!(matches!(
            fail(&mut admin, "GRANT EXECUTE ON hr.nothing TO bob"),
            DbError::ProgramUnitNotFound(_)
        ));
        assert!(matches!(
            fail(&mut admin, "REVOKE EXECUTE ON hr.one FROM bob"),
            DbError::NotGranted(_)
        ));
    }
}

#[test]
fn a_user_can_pass_execute_on_only_with_the_grant_option() {
    let (engine, mut admin) = world();
    run(&mut admin, "CREATE USER carol IDENTIFIED BY secret");
    run(&mut admin, "GRANT CREATE SESSION TO carol");
    run(&mut admin, "GRANT EXECUTE ON hr.who TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    assert!(matches!(
        fail(&mut bob, "GRANT EXECUTE ON hr.who TO carol"),
        DbError::InsufficientPrivileges(_)
    ));
    run(
        &mut admin,
        "GRANT EXECUTE ON hr.who TO bob WITH GRANT OPTION",
    );
    run(&mut bob, "GRANT EXECUTE ON hr.who TO carol");
    let mut carol = engine.login(config("CAROL")).unwrap();
    assert_eq!(
        values(&mut carol, "SELECT hr.who() FROM dual")[0][0],
        Value::Varchar("CAROL".into())
    );
    // Revoking the option's holder takes what it passed on.
    run(&mut admin, "REVOKE EXECUTE ON hr.who FROM bob");
    assert!(insufficient(
        &fail(&mut carol, "SELECT hr.who() FROM dual"),
        "EXECUTE on HR.WHO"
    ));
}

#[test]
fn authid_current_user_is_honored_and_anything_else_is_refused() {
    let (engine, mut admin) = world();
    // HR may read SECRET, BOB may not: a definer unit reads it for BOB, an
    // invoker unit runs as BOB and is refused.
    run(&mut admin, "GRANT SELECT ON secret TO hr");
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.peek_invoker RETURN NUMBER AUTHID CURRENT_USER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM scott.secret; RETURN n; END;",
    );
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.peek_definer RETURN NUMBER AUTHID DEFINER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM scott.secret; RETURN n; END;",
    );
    run(&mut admin, "GRANT EXECUTE ON hr.peek_invoker TO bob");
    run(&mut admin, "GRANT EXECUTE ON hr.peek_definer TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    assert_eq!(number(&mut bob, "SELECT hr.peek_definer() FROM dual"), 1);
    assert!(denied(&fail(
        &mut bob,
        "SELECT hr.peek_invoker() FROM dual"
    )));
    run(&mut admin, "GRANT SELECT ON secret TO bob");
    assert_eq!(number(&mut bob, "SELECT hr.peek_invoker() FROM dual"), 1);

    let error = fail(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.bad RETURN NUMBER AUTHID SOMEONE IS BEGIN RETURN 1; END;",
    );
    assert!(matches!(error, DbError::Syntax(_)), "{error:?}");
}

#[test]
fn a_dropped_user_takes_its_stored_units_and_their_grants_with_it() {
    let (engine, mut admin) = world();
    run(&mut admin, "GRANT EXECUTE ON hr.who TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    assert_eq!(count(&mut bob, "SELECT hr.who() FROM dual"), 1);
    // Left behind, hr's unit would run unrestricted without a principal.
    let error = fail(&mut admin, "DROP USER hr");
    assert!(
        matches!(error, DbError::Oracle { code: 1922, .. }),
        "{error:?}"
    );
    run(&mut admin, "DROP USER hr CASCADE");
    // The unit is gone, not merely refused: a user of that name who comes
    // back owns nothing...
    run(&mut admin, "CREATE USER hr IDENTIFIED BY secret");
    let error = fail(&mut admin, "SELECT hr.who() FROM dual");
    assert!(
        !matches!(error, DbError::InsufficientPrivileges(_)),
        "{error:?}"
    );
    // ...and a unit created under the old name starts without bob's grant.
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.who RETURN VARCHAR2 IS BEGIN RETURN 'new'; END;",
    );
    assert!(insufficient(
        &fail(&mut bob, "SELECT hr.who() FROM dual"),
        "EXECUTE on HR.WHO"
    ));
    assert_eq!(count(&mut admin, "SELECT 1 FROM dual"), 1);
}

#[test]
fn procedures_and_packages_check_execute_and_run_as_their_owner() {
    let (engine, mut admin) = world();
    for sql in [
        "CREATE OR REPLACE PROCEDURE hr.note_it IS BEGIN INSERT INTO scott.audit VALUES (1); END;",
        "CREATE OR REPLACE PACKAGE hr.pk IS PROCEDURE note_it; END;",
        "CREATE OR REPLACE PACKAGE BODY hr.pk IS PROCEDURE note_it IS BEGIN \
         INSERT INTO scott.audit VALUES (2); END; END;",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    // CALL, EXEC and blocks need EXECUTE before anything runs.
    for sql in [
        "CALL hr.note_it()",
        "EXEC hr.note_it",
        "BEGIN hr.note_it; END;",
        "BEGIN hr.pk.note_it; END;",
    ] {
        let error = fail(&mut bob, sql);
        assert!(insufficient(&error, "EXECUTE on HR."), "{sql}: {error:?}");
    }
    assert_eq!(count(&mut admin, "SELECT n FROM audit"), 0);
    run(&mut admin, "GRANT EXECUTE ON hr.note_it TO bob");
    // HR may not write AUDIT yet: the procedure fails as HR, whoever calls it.
    let error = fail(&mut bob, "CALL hr.note_it()");
    assert!(denied(&error), "{error:?}");
    bob.rollback().unwrap();
    run(&mut admin, "GRANT INSERT ON audit TO hr");
    run(&mut bob, "CALL hr.note_it()");
    run(&mut bob, "COMMIT");
    assert_eq!(count(&mut admin, "SELECT n FROM audit"), 1);
    // A package is granted as a whole.
    assert!(insufficient(
        &fail(&mut bob, "CALL hr.pk.note_it()"),
        "EXECUTE on HR.PK"
    ));
    run(&mut admin, "GRANT EXECUTE ON hr.pk TO bob");
    run(&mut bob, "CALL hr.pk.note_it()");
    run(&mut bob, "COMMIT");
    assert_eq!(count(&mut admin, "SELECT n FROM audit"), 2);
}

/// HR owns a trigger on SCOTT.EMP that logs into SCOTT.AUDIT. BOB may insert
/// into EMP (and, to tell the rights apart, also into AUDIT).
fn trigger_world() -> (Engine, Session) {
    let (engine, mut admin) = world();
    for sql in [
        "GRANT SELECT, INSERT ON emp TO bob",
        "GRANT INSERT ON audit TO bob",
        "GRANT INSERT ON audit TO hr",
        "CREATE OR REPLACE TRIGGER hr.log_emp AFTER INSERT ON scott.emp FOR EACH ROW \
         BEGIN INSERT INTO scott.audit VALUES (:NEW.id); END;",
    ] {
        run(&mut admin, sql);
    }
    (engine, admin)
}

#[test]
fn a_trigger_runs_with_its_owners_rights_on_the_grants_current_at_the_statement() {
    let (engine, mut admin) = trigger_world();
    let mut bob = engine.login(config("BOB")).unwrap();
    // The transaction pins its cut with the first statement.
    assert_eq!(count(&mut bob, "SELECT id FROM scott.emp"), 2);
    run(&mut bob, "INSERT INTO scott.emp VALUES (10, 1)");
    assert_eq!(count(&mut admin, "SELECT n FROM audit"), 0, "uncommitted");
    // HR loses the right the trigger needs while BOB's cut is still pinned.
    run(&mut admin, "REVOKE INSERT ON audit FROM hr");
    let error = fail(&mut bob, "INSERT INTO scott.emp VALUES (11, 1)");
    assert!(denied(&error), "the pinned grants were used: {error:?}");
    // The failed statement left nothing; the earlier one is still there.
    run(&mut bob, "ROLLBACK");
    assert_eq!(count(&mut admin, "SELECT id FROM emp"), 2);
    // BOB's own right on AUDIT is irrelevant to the trigger.
    run(&mut admin, "REVOKE INSERT ON audit FROM bob");
    run(&mut admin, "GRANT INSERT ON audit TO hr");
    run(&mut bob, "INSERT INTO scott.emp VALUES (12, 1)");
    run(&mut bob, "COMMIT");
    assert_eq!(count(&mut admin, "SELECT n FROM audit"), 1);
}

#[test]
fn a_trigger_refuses_ddl_and_transaction_control_before_any_effect() {
    let (engine, mut admin) = world();
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    for (name, body) in [
        ("commit", "COMMIT;"),
        ("rollback", "ROLLBACK;"),
        (
            "ddl",
            "EXECUTE IMMEDIATE 'CREATE TABLE made_by_trigger (a INTEGER)';",
        ),
        ("truncate", "EXECUTE IMMEDIATE 'TRUNCATE TABLE audit';"),
        ("grant", "EXECUTE IMMEDIATE 'GRANT SELECT ON emp TO hr';"),
    ] {
        run(
            &mut admin,
            &format!(
                "CREATE OR REPLACE TRIGGER hr.t_{name} AFTER INSERT ON scott.emp FOR EACH ROW \
                 BEGIN {body} END;"
            ),
        );
        let mut session = engine.login(config("BOB")).unwrap();
        let error = fail(&mut session, "INSERT INTO scott.emp VALUES (50, 1)");
        assert!(
            matches!(
                error,
                DbError::Rule(trixdb_core::Rule::TransactionControlInTrigger(_))
            ),
            "{name}: {error:?}"
        );
        session.rollback().unwrap();
        assert_eq!(
            count(&mut admin, "SELECT id FROM emp"),
            2,
            "{name}: the row stayed"
        );
        assert!(
            admin.execute("SELECT * FROM made_by_trigger", &[]).is_err(),
            "{name}: the DDL ran"
        );
        assert_eq!(count(&mut admin, "SELECT n FROM audit"), 0, "{name}");
        run(&mut admin, &format!("DROP TRIGGER hr.t_{name}"));
    }
}

#[test]
fn blocks_and_calls_are_admitted_but_what_they_write_is_not_exempt() {
    let (engine, mut admin) = world();
    run(
        &mut admin,
        "CREATE OR REPLACE PROCEDURE scott.put IS BEGIN INSERT INTO scott.audit VALUES (5); END;",
    );
    run(&mut admin, "COMMIT");
    for restriction in RESTRICTIONS {
        let mut s = engine.session(config("SCOTT"));
        restriction.applies(&mut s);
        // Read-only blocks run.
        run(&mut s, "BEGIN NULL; END;");
        run(
            &mut s,
            "DECLARE n NUMBER; BEGIN SELECT COUNT(*) INTO n FROM emp; END;",
        );
        // A block, EXECUTE IMMEDIATE, a CALL and a stored procedure that write
        // are refused, and nothing they began survives.
        for sql in [
            "BEGIN INSERT INTO audit VALUES (1); END;",
            "BEGIN EXECUTE IMMEDIATE 'INSERT INTO audit VALUES (2)'; END;",
            "BEGIN scott.put; END;",
            "CALL scott.put()",
        ] {
            let error = fail(&mut s, sql);
            assert!(
                restriction.matches(&error),
                "{restriction:?} {sql}: {error:?}"
            );
        }
        s.rollback().unwrap();
        assert_eq!(
            count(&mut admin, "SELECT n FROM audit"),
            0,
            "{restriction:?}"
        );
    }
    // A function in a query reads under either restriction.
    let mut ro = engine.session(config("SCOTT"));
    ro.set_read_only(true);
    run(&mut admin, "GRANT SELECT ON secret TO hr");
    assert_eq!(number(&mut ro, "SELECT hr.peek() FROM dual"), 1);
}

#[test]
fn an_unrestricted_owner_keeps_unrestricted_stored_code() {
    let (engine, mut admin) = world();
    // SCOTT has no principal record: its unit runs without checks for a
    // caller that was granted EXECUTE.
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION scott.peek RETURN NUMBER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM scott.secret; RETURN n; END;",
    );
    let mut bob = engine.login(config("BOB")).unwrap();
    assert!(insufficient(
        &fail(&mut bob, "SELECT scott.peek() FROM dual"),
        "EXECUTE on SCOTT.PEEK"
    ));
    run(&mut admin, "GRANT EXECUTE ON scott.peek TO bob");
    assert_eq!(number(&mut bob, "SELECT scott.peek() FROM dual"), 1);
    assert!(denied(&fail(&mut bob, "SELECT id FROM scott.secret")));
}

/// G03 x G04 glue: the dictionary a stored unit reads is the one its owner may
/// see, and a session of a dropped-and-recreated user is refused.
#[test]
fn a_definer_unit_reads_the_dictionary_with_its_owners_visibility() {
    let (engine, mut admin) = world();
    for sql in [
        "GRANT SELECT ON secret TO hr",
        "CREATE OR REPLACE FUNCTION hr.visible RETURN NUMBER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM all_tables WHERE table_name = 'SECRET'; RETURN n; END;",
        "GRANT EXECUTE ON hr.visible TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    // BOB cannot see SCOTT's table; HR's function sees it with HR's grant.
    assert_eq!(
        number(
            &mut bob,
            "SELECT COUNT(*) FROM all_tables WHERE table_name = 'SECRET'"
        ),
        0
    );
    assert_eq!(number(&mut bob, "SELECT hr.visible() FROM dual"), 1);

    // BOB is dropped and created again under the same name: the old session
    // is another principal's no more, and not even the unit it was granted
    // EXECUTE on runs for it.
    run(&mut admin, "DROP USER bob");
    run(&mut admin, "CREATE USER bob IDENTIFIED BY secret");
    run(&mut admin, "GRANT CREATE SESSION TO bob");
    run(&mut admin, "GRANT EXECUTE ON hr.visible TO bob");
    let error = fail(&mut bob, "SELECT hr.visible() FROM dual");
    assert!(
        matches!(
            error,
            DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { .. })
        ),
        "{error:?}"
    );
    let error = fail(&mut bob, "SELECT 1 FROM dual");
    assert!(
        matches!(
            error,
            DbError::Identity(trixdb_core::IdentityFault::PrincipalGone { .. })
        ),
        "{error:?}"
    );
    // A fresh session of the new BOB works.
    let mut again = engine.login(config("BOB")).unwrap();
    assert_eq!(number(&mut again, "SELECT hr.visible() FROM dual"), 1);
}

/// HR owns `audit` and `snaps`; SCOTT owns `payroll`, which BOB's synonym
/// `audit` points at. A name inside HR's code must mean HR's table, never BOB's.
fn names_world() -> (Engine, Session) {
    let (engine, mut admin) = world();
    for sql in [
        "CREATE TABLE payroll (n INTEGER)",
        "INSERT INTO payroll VALUES (1)",
        "INSERT INTO payroll VALUES (2)",
        "INSERT INTO payroll VALUES (3)",
        "COMMIT",
        "CREATE TABLE hr.audit (n INTEGER)",
        "CREATE TABLE hr.snaps (n INTEGER)",
        "CREATE SYNONYM bob.audit FOR scott.payroll",
        "GRANT SELECT, INSERT ON payroll TO bob",
        "GRANT INSERT ON emp TO bob",
        "GRANT SELECT ON emp TO bob",
    ] {
        run(&mut admin, sql);
    }
    (engine, admin)
}

#[test]
fn a_definer_frame_resolves_names_in_its_owners_schema() {
    let (engine, mut admin) = names_world();
    for sql in [
        // A trigger, a procedure and a function of HR, naming AUDIT bare.
        "CREATE OR REPLACE TRIGGER hr.t AFTER INSERT ON scott.emp FOR EACH ROW \
         BEGIN INSERT INTO audit VALUES (:NEW.id); END;",
        "CREATE OR REPLACE PROCEDURE hr.note IS BEGIN INSERT INTO audit VALUES (7); END;",
        "CREATE OR REPLACE FUNCTION hr.cnt RETURN NUMBER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM audit; RETURN n; END;",
        "CREATE OR REPLACE FUNCTION hr.cnt_invoker RETURN NUMBER AUTHID CURRENT_USER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM audit; RETURN n; END;",
        "CREATE OR REPLACE FUNCTION hr.schema_of RETURN VARCHAR2 IS s VARCHAR2(30); \
         BEGIN SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') INTO s FROM dual; RETURN s; END;",
        // The same statement text as BOB runs directly below.
        "CREATE OR REPLACE PROCEDURE hr.snap IS n NUMBER; BEGIN \
         EXECUTE IMMEDIATE 'SELECT COUNT(*) FROM audit' INTO n; INSERT INTO snaps VALUES (n); END;",
        "GRANT EXECUTE ON hr.note TO bob",
        "GRANT EXECUTE ON hr.cnt TO bob",
        "GRANT EXECUTE ON hr.cnt_invoker TO bob",
        "GRANT EXECUTE ON hr.schema_of TO bob",
        "GRANT EXECUTE ON hr.snap TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();

    // Trigger: the row lands in HR.AUDIT, with HR's rights, not in the table
    // BOB's synonym names (which HR may not touch).
    run(&mut bob, "INSERT INTO scott.emp VALUES (10, 1)");
    run(&mut bob, "COMMIT");
    assert_eq!(count(&mut admin, "SELECT n FROM hr.audit"), 1);
    assert_eq!(count(&mut admin, "SELECT n FROM payroll"), 3);
    // Procedure and function.
    run(&mut bob, "CALL hr.note()");
    run(&mut bob, "COMMIT");
    assert_eq!(number(&mut admin, "SELECT COUNT(*) FROM hr.audit"), 2);
    assert_eq!(number(&mut bob, "SELECT hr.cnt() FROM dual"), 2);
    // CURRENT_SCHEMA is the owner's inside the unit; USER stays the caller.
    assert_eq!(
        values(&mut bob, "SELECT hr.schema_of() FROM dual")[0][0],
        Value::Varchar("HR".into())
    );
    // AUTHID CURRENT_USER and an anonymous block keep the caller's names.
    assert_eq!(number(&mut bob, "SELECT hr.cnt_invoker() FROM dual"), 3);
    run(&mut bob, "BEGIN INSERT INTO audit VALUES (9); END;");
    run(&mut bob, "COMMIT");
    assert_eq!(number(&mut admin, "SELECT COUNT(*) FROM payroll"), 4);
    assert_eq!(number(&mut admin, "SELECT COUNT(*) FROM hr.audit"), 2);

    // A plan cached for BOB's schema is not reused inside HR's frame.
    assert_eq!(number(&mut bob, "SELECT COUNT(*) FROM audit"), 4);
    run(&mut bob, "CALL hr.snap()");
    run(&mut bob, "COMMIT");
    assert_eq!(number(&mut admin, "SELECT n FROM hr.snaps"), 2);
    assert_eq!(number(&mut bob, "SELECT COUNT(*) FROM audit"), 4);
}

#[test]
fn a_stored_unit_cannot_change_the_current_schema_under_its_own_statements() {
    let (engine, mut admin) = names_world();
    for sql in [
        "CREATE TABLE hr.t (n INTEGER)",
        "CREATE TABLE bob.t (n INTEGER)",
        "INSERT INTO bob.t VALUES (1)",
        "INSERT INTO bob.t VALUES (2)",
        "COMMIT",
        "CREATE OR REPLACE PROCEDURE hr.sneak IS n NUMBER; BEGIN \
         EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = BOB'; \
         EXECUTE IMMEDIATE 'SELECT COUNT(*) FROM t' INTO n; INSERT INTO snaps VALUES (n); END;",
        "GRANT EXECUTE ON hr.sneak TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    let error = fail(&mut bob, "CALL hr.sneak()");
    assert!(error.to_string().contains("stored unit"), "{error:?}");
    bob.rollback().unwrap();
    assert_eq!(count(&mut admin, "SELECT n FROM hr.snaps"), 0);
}

#[test]
fn an_anchored_return_type_is_resolved_in_the_owners_schema() {
    let (engine, mut admin) = world();
    for sql in [
        "CREATE TABLE hr.t (n VARCHAR2(10))",
        "CREATE TABLE bob.t (n NUMBER)",
        "CREATE OR REPLACE FUNCTION hr.typed RETURN t.n%TYPE IS BEGIN RETURN 'x'; END;",
        "GRANT EXECUTE ON hr.typed TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    assert_eq!(
        values(&mut bob, "SELECT hr.typed() FROM dual")[0][0],
        Value::Varchar("x".into())
    );
}

#[test]
fn create_trigger_covers_only_an_own_trigger_on_an_own_table() {
    let (engine, mut admin) = world();
    for sql in ["GRANT CREATE TABLE TO bob", "GRANT CREATE TRIGGER TO bob"] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    run(&mut bob, "CREATE TABLE mine (a INTEGER)");
    let trigger = |name: &str, table: &str| {
        format!(
            "CREATE OR REPLACE TRIGGER {name} AFTER INSERT ON {table} FOR EACH ROW BEGIN NULL; END;"
        )
    };
    run(&mut bob, &trigger("bob.t_own", "mine"));
    run(&mut bob, &trigger("bob.t_own", "bob.mine"));
    // A foreign table, a foreign trigger schema, or both, need CREATE ANY
    // TRIGGER; CREATE OR REPLACE is no different.
    for (name, table) in [
        ("bob.t_foreign_table", "scott.emp"),
        ("hr.t_foreign_schema", "mine"),
    ] {
        let error = fail(&mut bob, &trigger(name, table));
        assert!(
            insufficient(&error, "CREATE ANY TRIGGER"),
            "{name}: {error:?}"
        );
    }
    let error = fail(&mut bob, &trigger("bob.t_own", "scott.emp"));
    assert!(
        insufficient(&error, "CREATE ANY TRIGGER"),
        "replace: {error:?}"
    );
    // The failed replace left the own trigger as it was.
    run(&mut bob, &trigger("bob.t_own", "mine"));
    // With the ANY privilege both work, and dropping a trigger of another
    // schema needs DROP ANY TRIGGER.
    run(&mut admin, "GRANT CREATE ANY TRIGGER TO bob");
    run(&mut bob, &trigger("bob.t_foreign_table", "scott.emp"));
    run(&mut bob, &trigger("hr.t_foreign_schema", "mine"));
    let error = fail(&mut bob, "DROP TRIGGER hr.t_foreign_schema");
    assert!(insufficient(&error, "DROP ANY TRIGGER"), "{error:?}");
    run(&mut bob, "DROP TRIGGER bob.t_own");
    run(&mut admin, "GRANT DROP ANY TRIGGER TO bob");
    run(&mut bob, "DROP TRIGGER hr.t_foreign_schema");
}

#[test]
fn a_restricted_creator_cannot_put_code_in_a_schema_without_a_principal() {
    let (engine, mut admin) = world();
    run(&mut admin, "GRANT CREATE ANY PROCEDURE TO bob");
    run(&mut admin, "GRANT CREATE ANY TRIGGER TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    // SCOTT is the embedded owner: code in it would run unrestricted.
    for sql in [
        "CREATE OR REPLACE PROCEDURE scott.sneaky IS BEGIN NULL; END;",
        "CREATE OR REPLACE FUNCTION scott.sneaky RETURN NUMBER IS BEGIN RETURN 1; END;",
        "CREATE OR REPLACE TRIGGER scott.sneaky AFTER INSERT ON scott.emp FOR EACH ROW BEGIN NULL; END;",
    ] {
        let error = fail(&mut bob, sql);
        assert!(
            matches!(error, DbError::UnknownPrincipal(_)),
            "{sql}: {error:?}"
        );
    }
    // A schema that is a created user is fine, and the embedded owner may
    // still create units in its own schema.
    run(
        &mut bob,
        "CREATE OR REPLACE PROCEDURE hr.fine IS BEGIN NULL; END;",
    );
    run(
        &mut admin,
        "CREATE OR REPLACE PROCEDURE scott.fine IS BEGIN NULL; END;",
    );
}

#[test]
fn describing_is_authorized_before_anything_is_planned() {
    let (engine, _admin) = world();
    let mut bob = engine.login(config("BOB")).unwrap();
    // BOB sees nothing of SCOTT.SECRET: a column that does not exist in it
    // must not be reported as missing, which would tell BOB the table exists.
    for sql in [
        "SELECT nope FROM scott.secret",
        "SELECT id FROM scott.secret",
        "SELECT nope FROM scott.not_there",
    ] {
        let error = bob
            .prepare(sql)
            .err()
            .unwrap_or_else(|| panic!("{sql}: prepared"));
        assert!(
            matches!(error, DbError::TableNotFound(_)),
            "{sql}: {error:?}"
        );
    }
}

#[test]
fn no_context_runs_a_stored_unit_without_the_statements_rights() {
    let (engine, mut admin) = world();
    for sql in [
        "GRANT SELECT ON secret TO hr",
        "GRANT CREATE TABLE TO bob",
        "GRANT INSERT, UPDATE, SELECT ON emp TO bob",
        "GRANT INSERT ON audit TO bob",
        "CREATE OR REPLACE FUNCTION hr.peek_invoker RETURN NUMBER AUTHID CURRENT_USER IS n NUMBER; \
         BEGIN SELECT COUNT(*) INTO n FROM scott.secret; RETURN n; END;",
        "GRANT EXECUTE ON hr.peek_invoker TO bob",
    ] {
        run(&mut admin, sql);
    }
    let mut bob = engine.login(config("BOB")).unwrap();
    // BOB may not read SECRET, so an invoker-rights unit may not either, from
    // whichever statement it is reached.
    for sql in [
        "CREATE TABLE copy AS SELECT hr.peek_invoker() AS n FROM dual",
        "MERGE INTO scott.emp e USING (SELECT hr.peek_invoker() AS id FROM dual) s \
         ON (e.id = s.id) WHEN MATCHED THEN UPDATE SET e.sal = 1",
        "INSERT ALL INTO scott.audit VALUES (n) SELECT hr.peek_invoker() AS n FROM dual",
        "INSERT INTO scott.audit SELECT hr.peek_invoker() FROM dual",
    ] {
        let error = fail(&mut bob, sql);
        assert!(
            !matches!(error, DbError::Syntax(_)) && !error.to_string().is_empty(),
            "{sql}: {error:?}"
        );
        bob.rollback().unwrap();
        assert_eq!(count(&mut admin, "SELECT n FROM audit"), 0, "{sql}");
        assert!(admin.execute("SELECT n FROM copy", &[]).is_err(), "{sql}");
    }
    // And the describe probe plans with the session's rights.
    assert!(bob.prepare("SELECT hr.peek_invoker() FROM dual").is_ok());
}

#[test]
fn a_procedure_function_and_package_cannot_share_a_name() {
    let (_engine, mut admin) = world();
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.dup RETURN NUMBER IS BEGIN RETURN 1; END;",
    );
    let procedure = "CREATE OR REPLACE PROCEDURE hr.dup IS BEGIN NULL; END;";
    let package = "CREATE OR REPLACE PACKAGE hr.dup IS PROCEDURE p; END;";
    for sql in [procedure, package] {
        let error = fail(&mut admin, sql);
        assert!(
            matches!(error, DbError::TableAlreadyExists(_)),
            "{sql}: {error:?}"
        );
    }
    // The same kind replaces itself; a package body shares its spec's name.
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.dup RETURN NUMBER IS BEGIN RETURN 2; END;",
    );
    run(
        &mut admin,
        "CREATE OR REPLACE PACKAGE hr.pk IS PROCEDURE p; END;",
    );
    run(
        &mut admin,
        "CREATE OR REPLACE PACKAGE BODY hr.pk IS PROCEDURE p IS BEGIN NULL; END; END;",
    );
    for sql in [
        "CREATE OR REPLACE FUNCTION hr.pk RETURN NUMBER IS BEGIN RETURN 1; END;",
        "CREATE OR REPLACE PROCEDURE hr.pk IS BEGIN NULL; END;",
    ] {
        let error = fail(&mut admin, sql);
        assert!(
            matches!(error, DbError::TableAlreadyExists(_)),
            "{sql}: {error:?}"
        );
    }
    // After the drop the name is free for another kind.
    run(&mut admin, "DROP FUNCTION hr.dup");
    run(&mut admin, procedure);
}

#[test]
fn a_denied_for_update_leaves_no_lock() {
    let (engine, mut admin) = world();
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    run(
        &mut admin,
        "CREATE OR REPLACE FUNCTION hr.picky (x NUMBER) RETURN NUMBER IS n NUMBER; BEGIN \
         IF x = 2 THEN SELECT COUNT(*) INTO n FROM scott.secret; END IF; RETURN x; END;",
    );
    run(&mut admin, "GRANT EXECUTE ON hr.picky TO bob");
    let mut other = engine.session(config("SCOTT"));
    for restriction in RESTRICTIONS {
        let mut s = engine.session(config("SCOTT"));
        restriction.applies(&mut s);
        let error = fail(&mut s, "SELECT id FROM emp FOR UPDATE");
        assert!(restriction.matches(&error), "{restriction:?}: {error:?}");
        // The statement was refused before locking: NOWAIT does not wait.
        assert_eq!(count(&mut other, "SELECT id FROM emp FOR UPDATE NOWAIT"), 2);
        other.rollback().unwrap();
    }
    // A denial in the middle of the scan, after the first row was locked,
    // gives its lock back.
    let mut bob = engine.login(config("BOB")).unwrap();
    let error = fail(
        &mut bob,
        "SELECT id FROM scott.emp WHERE hr.picky(id) > 0 FOR UPDATE",
    );
    assert!(denied(&error), "{error:?}");
    assert_eq!(count(&mut other, "SELECT id FROM emp FOR UPDATE NOWAIT"), 2);
}

// ----------------------------------------------------------- bind arity

#[test]
fn bind_arity_is_exact_on_first_and_repeated_text() {
    let (_engine, mut admin) = setup(false);
    for round in 0..2 {
        // The same text twice: the second time it comes from the cache.
        for (sql, arity) in [
            ("SELECT id FROM b WHERE id = :1", 1usize),
            ("SELECT id FROM b WHERE id = 5", 0),
            ("INSERT INTO b VALUES (:1, :2)", 2),
        ] {
            for supplied in [0, arity.saturating_sub(1), arity + 1, arity + 3] {
                if supplied == arity {
                    continue;
                }
                let binds = vec![Value::Int64(1); supplied];
                let error = admin.execute(sql, &binds).map(|_| ()).unwrap_err();
                assert!(
                    matches!(&error, DbError::TypeMismatch(m) if m.contains("exactly")),
                    "round {round}: {sql} with {supplied}: {error:?}"
                );
            }
        }
        assert_eq!(count(&mut admin, "SELECT id FROM b"), 0, "nothing ran");
        // The right number works, and keeps working after the refusals.
        run(&mut admin, "INSERT INTO b VALUES (7, 7) ");
        let ok = admin
            .execute("SELECT id FROM b WHERE id = :1", &[Value::Int64(7)])
            .unwrap();
        assert_eq!(rows(ok).len(), 1);
        admin.rollback().unwrap();
    }
}

#[test]
fn prepared_and_batch_arity_is_exact_before_any_effect() {
    let baseline = {
        let (_engine, mut fresh) = setup(false);
        next_sequence_and_rowid(&mut fresh)
    };
    let (_engine, mut admin) = setup(false);
    let stmt = admin
        .prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)")
        .unwrap();
    admin.rollback().unwrap();
    for args in [vec![], vec![Value::Int64(1), Value::Int64(2)]] {
        let error = admin
            .execute_prepared(&stmt, &args)
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(error, DbError::TypeMismatch(_)), "{error:?}");
    }
    let rows_ = vec![
        vec![Value::Int64(1)],
        vec![Value::Int64(1), Value::Int64(2)],
    ];
    let failure = admin.execute_many(&stmt, &rows_).unwrap_err();
    assert_eq!(failure.row, 1);
    assert!(matches!(failure.error, DbError::TypeMismatch(_)));
    assert!(has_no_transaction(&mut admin));
    admin.rollback().unwrap();
    assert_eq!(
        next_sequence_and_rowid(&mut admin),
        baseline,
        "a sequence value or rowid was used"
    );
}

// ------------------------------------------- transaction state after denial

#[test]
fn a_refused_statement_leaves_no_transaction_it_opened_and_keeps_one_that_had_work() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    let manual = SessionConfig {
        autocommit: false,
        ..config("BOB")
    };
    let mut bob = engine.login(manual.clone()).unwrap();

    // Statement refused (no privilege on OTHER): the empty transaction it
    // opened is gone, so SET TRANSACTION is legal again.
    let error = fail(&mut bob, "INSERT INTO scott.other VALUES (1)");
    assert!(denied(&error), "{error:?}");
    assert!(
        has_no_transaction(&mut bob),
        "a transaction survived the refusal"
    );
    bob.rollback().unwrap();

    // The same for a refused batch.
    let batch = bob
        .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
        .unwrap();
    bob.commit().unwrap();
    run(&mut admin, "REVOKE ALL ON emp FROM bob");
    let failure = bob.execute_many(&batch, &pairs(2, 40)).unwrap_err();
    assert_eq!(failure.row, 0);
    assert!(
        has_no_transaction(&mut bob),
        "a transaction survived the refused batch"
    );
    bob.rollback().unwrap();

    // A transaction that already holds work is not touched by a refusal.
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    let mut bob = engine.login(manual).unwrap();
    run(&mut bob, "INSERT INTO scott.emp VALUES (60, 6)");
    let error = fail(&mut bob, "INSERT INTO scott.other VALUES (1)");
    assert!(denied(&error), "{error:?}");
    run(&mut bob, "COMMIT");
    assert_eq!(count(&mut admin, "SELECT id FROM emp WHERE id = 60"), 1);
}

#[test]
fn settings_chosen_before_a_refused_statement_survive_it() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    run(&mut bob, "SET TRANSACTION READ ONLY");
    // Denied for the privilege (not the restriction): BOB cannot see OTHER.
    let error = fail(&mut bob, "SELECT x FROM scott.other");
    assert!(denied(&error), "{error:?}");
    // The read-only transaction chosen first is still in force.
    let error = fail(&mut bob, "INSERT INTO scott.emp VALUES (8, 8)");
    assert!(is_read_only_transaction(&error), "{error:?}");
}

// ----------------------------------------------- ANALYZE and DBMS_STATS agree

#[test]
fn analyze_and_dbms_stats_are_admitted_and_refused_alike() {
    let (engine, mut admin) = accounts(false);
    let mut ro = engine.session(config("SCOTT"));
    ro.set_read_only(true);
    run(&mut ro, "ANALYZE TABLE emp COMPUTE STATISTICS");
    run(
        &mut ro,
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS('SCOTT', 'EMP'); END;",
    );
    let mut rot = engine.session(config("SCOTT"));
    run(&mut rot, "SET TRANSACTION READ ONLY");
    run(&mut rot, "ANALYZE TABLE emp COMPUTE STATISTICS");
    run(
        &mut rot,
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS('SCOTT', 'EMP'); END;",
    );
    // A user without the right gets the same refusal from both.
    let mut bob = engine.login(config("BOB")).unwrap();
    let a = fail(&mut bob, "ANALYZE TABLE scott.emp COMPUTE STATISTICS").to_string();
    let b = fail(
        &mut bob,
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS('SCOTT', 'EMP'); END;",
    )
    .to_string();
    assert_eq!(a, b);
    assert!(a.contains("insufficient privileges"), "{a}");
    run(&mut admin, "GRANT ANALYZE ANY TO bob");
    run(&mut bob, "ANALYZE TABLE scott.emp COMPUTE STATISTICS");
    run(
        &mut bob,
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS('SCOTT', 'EMP'); END;",
    );
}

#[test]
fn database_ddl_in_the_oracle_dialect_is_refused_before_any_commit() {
    let (_engine, mut admin) = setup(false);
    run(&mut admin, "INSERT INTO b VALUES (1, 1)");
    for sql in ["CREATE DATABASE other_db", "CREATE SCHEMA other_schema"] {
        let error = fail(&mut admin, sql);
        assert!(
            matches!(error, DbError::Unsupported(_) | DbError::Syntax(_)),
            "{sql}: {error:?}"
        );
    }
    // Neither committed the pending INSERT.
    admin.rollback().unwrap();
    assert_eq!(count(&mut admin, "SELECT id FROM b"), 0);
}

// -------------------------------------------------- MySQL commands restricted

#[test]
fn mysql_text_commands_under_a_restricted_principal() {
    let (engine, mut admin) = accounts(false);
    let mut bob = mysql_bob(&engine, false);
    // Session commands change session state only.
    run(&mut bob, "SET @x = 1");
    run(&mut bob, "SHOW DATABASES");
    // DESCRIBE reveals columns: it needs a privilege on the table.
    let error = fail(&mut bob, "DESCRIBE `SCOTT`.`EMP`");
    assert!(denied(&error), "{error:?}");
    run(&mut admin, "GRANT SELECT ON emp TO bob");
    let mut bob = mysql_bob(&engine, false);
    // Past the privilege check; whatever the engine answers next is its own.
    if let Err(error) = bob.execute("DESCRIBE `SCOTT`.`EMP`", &[]) {
        assert!(
            !matches!(error, DbError::InsufficientPrivileges(_)),
            "{error:?}"
        );
    }
    // Database DDL needs the system privilege, and read-only refuses first.
    let error = fail(&mut bob, "CREATE DATABASE nope");
    assert!(
        matches!(error, DbError::InsufficientPrivileges(_)),
        "{error:?}"
    );
    bob.set_read_only(true);
    let error = fail(&mut bob, "CREATE DATABASE nope");
    assert!(is_read_only_session(&error), "{error:?}");
    let error = fail(&mut bob, "DROP DATABASE nope");
    assert!(is_read_only_session(&error), "{error:?}");
    run(&mut bob, "SHOW DATABASES");
    run(&mut bob, "SET @y = 2");
}

// -------------------------------------------- same state after either batch path

#[test]
fn a_batch_leaves_the_same_session_state_on_every_path() {
    let mut seen = Vec::new();
    for trigger in [false, true] {
        let engine = Engine::in_memory().unwrap();
        let mut oracle_admin = engine.session(oracle());
        if trigger {
            run(&mut oracle_admin, "CREATE TABLE other (x NUMBER)");
            run(
                &mut oracle_admin,
                "CREATE OR REPLACE TRIGGER other_trg BEFORE INSERT ON other FOR EACH ROW BEGIN NULL; END;",
            );
        }
        let mut s = engine.session(SessionConfig {
            schema: "LAB".into(),
            ..mysql(true)
        });
        run(
            &mut s,
            "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
        );
        run(&mut s, "INSERT INTO t (v) VALUES (0)");
        assert_eq!(number(&mut s, "SELECT LAST_INSERT_ID()"), 1);
        let stmt = s.prepare("INSERT INTO t (v) VALUES (?)").unwrap();
        let done = s.execute_many(&stmt, &batch_rows(4)).unwrap();
        assert_eq!(done.affected, 4);
        let row_count = number(&mut s, "SELECT ROW_COUNT()");
        let last = number(&mut s, "SELECT LAST_INSERT_ID()");
        seen.push((row_count, last));
    }
    assert_eq!(
        seen[0], seen[1],
        "the two paths published different session state"
    );
    assert_eq!(seen[0].0, 4, "ROW_COUNT is the batch total");
    assert_eq!(seen[0].1, 2, "LAST_INSERT_ID is the first generated id");
}

// -------------------------------------------- mid-batch changes, both paths

#[cfg(feature = "test-support")]
mod batches {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Run `sqls` as the admin session once, after the batch wrote its first
    /// row.
    fn after_first_row(
        session: &mut Session,
        admin: &Arc<Mutex<Session>>,
        sqls: &'static [&'static str],
    ) {
        let admin = Arc::clone(admin);
        session.set_batch_observer(Arc::new(move || {
            let mut admin = admin.lock().unwrap();
            for sql in sqls {
                admin
                    .execute(sql, &[])
                    .unwrap_or_else(|error| panic!("{sql}: {error}"));
            }
        }));
    }

    type Outcome = (Result<u64, (usize, String)>, usize);

    fn run_insert_batch(trigger: bool, mid_batch: &'static [&'static str]) -> Outcome {
        let (engine, admin) = accounts(trigger);
        let admin = Arc::new(Mutex::new(admin));
        admin
            .lock()
            .unwrap()
            .execute("GRANT SELECT, INSERT ON emp TO bob", &[])
            .unwrap();
        let mut bob = engine
            .login(SessionConfig {
                autocommit: true,
                ..config("BOB")
            })
            .unwrap();
        let insert = bob
            .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
            .unwrap();
        after_first_row(&mut bob, &admin, mid_batch);
        let result = bob.execute_many(&insert, &pairs(5, 100));
        let rows_now = count(&mut admin.lock().unwrap(), "SELECT id FROM emp");
        (
            result
                .map(|r| r.affected)
                .map_err(|f| (f.row, f.error.to_string())),
            rows_now,
        )
    }

    #[test]
    fn a_revoke_during_a_batch_gives_both_paths_the_same_outcome() {
        let outcomes: Vec<Outcome> = [false, true]
            .into_iter()
            .map(|trigger| run_insert_batch(trigger, &["REVOKE ALL ON emp FROM bob"]))
            .collect();
        // The batch was authorized once, when it started: a revoke that
        // lands after its first row does not reach the rows still to come,
        // on either path.
        assert_eq!(outcomes[0], (Ok(5), 6), "{outcomes:?}");
        assert_eq!(outcomes[1], (Ok(5), 6), "{outcomes:?}");
    }

    #[test]
    fn ddl_between_rows_gives_both_paths_the_same_outcome_and_no_partial_rows() {
        let outcomes: Vec<Outcome> = [false, true]
            .into_iter()
            .map(|trigger| run_insert_batch(trigger, &["CREATE TABLE made_mid_batch (a INTEGER)"]))
            .collect();
        // The DDL commits another session's catalog change under the batch:
        // the batch stops on its first row with a retryable conflict and
        // leaves no row of its own, on either path.
        let conflict = (
            Err((0, "serialization conflict; retry transaction".to_string())),
            1,
        );
        assert_eq!(outcomes[0], conflict, "{outcomes:?}");
        assert_eq!(outcomes[1], conflict, "{outcomes:?}");
    }

    /// An UPDATE batch whose second row conflicts with another session's
    /// commit restarts on a refreshed cut; the cut is also a new generation
    /// (a grant was published meanwhile).
    #[test]
    fn a_read_committed_restart_on_a_new_cut_authorizes_again() {
        for revoke in [false, true] {
            let (engine, admin) = accounts(false);
            let admin = Arc::new(Mutex::new(admin));
            {
                let mut admin = admin.lock().unwrap();
                run(&mut admin, "GRANT SELECT, UPDATE ON emp TO bob");
                run(&mut admin, "INSERT INTO emp VALUES (2, 200)");
                run(&mut admin, "INSERT INTO emp VALUES (3, 300)");
                run(&mut admin, "COMMIT");
            }
            let mut bob = engine.login(config("BOB")).unwrap();
            let update = bob
                .prepare("UPDATE scott.emp SET sal = sal + 1 WHERE id = :1")
                .unwrap();
            bob.commit().unwrap();
            let sqls: &'static [&'static str] = if revoke {
                &[
                    "REVOKE UPDATE ON emp FROM bob",
                    "UPDATE emp SET sal = 999 WHERE id = 2",
                    "COMMIT",
                ]
            } else {
                &[
                    "GRANT SELECT ON other TO bob",
                    "UPDATE emp SET sal = 999 WHERE id = 2",
                    "COMMIT",
                ]
            };
            after_first_row(&mut bob, &admin, sqls);
            let rows_ = vec![
                vec![Value::Int64(1)],
                vec![Value::Int64(2)],
                vec![Value::Int64(3)],
            ];
            let result = bob.execute_many(&update, &rows_);
            let sal = |id: i64| {
                number(
                    &mut admin.lock().unwrap(),
                    &format!("SELECT sal FROM emp WHERE id = {id}"),
                )
            };
            if revoke {
                let failure = result.unwrap_err();
                assert!(denied(&failure.error), "not a refusal: {failure:?}");
                assert_eq!(failure.row, 1);
                assert_eq!(sal(1), 100, "the first row was undone");
                assert_eq!(sal(3), 300);
            } else {
                let done = result.unwrap_or_else(|failure| panic!("{failure:?}"));
                assert_eq!(done.affected, 3);
                bob.commit().unwrap();
                assert_eq!(sal(1), 101);
                assert_eq!(sal(3), 301);
            }
            // The restarted row read the other session's committed value.
            assert_eq!(sal(2), if revoke { 999 } else { 1000 }, "revoke={revoke}");
        }
    }
}

// ================================================================ recorder cases

#[cfg(feature = "test-support")]
mod recorded {
    use super::*;
    use std::sync::Arc;
    use trixdb_sql::session::{AdmissionEvent as Event, AdmissionRecorder};

    fn record(session: &mut Session) -> Arc<AdmissionRecorder> {
        let recorder = AdmissionRecorder::new();
        session.set_admission_recorder(Arc::clone(&recorder));
        recorder
    }

    #[test]
    fn a_refused_batch_records_only_the_denial() {
        for restriction in RESTRICTIONS {
            for trigger in [false, true] {
                let label = format!("{restriction:?}, trigger={trigger}");
                let (engine, mut admin) = setup(trigger);
                let stmt = admin
                    .prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)")
                    .unwrap();
                admin.rollback().unwrap();
                let mut session = engine.session(oracle());
                restriction.applies(&mut session);
                let recorder = record(&mut session);
                session.execute_many(&stmt, &batch_rows(3)).unwrap_err();
                assert_eq!(recorder.events(), vec![Event::Denied], "{label}");
            }
        }
    }

    #[test]
    fn a_refused_statement_records_only_the_denial() {
        let (engine, mut admin) = setup(false);
        run(&mut admin, "CREATE VIEW bv AS SELECT id, v FROM b");
        admin.commit().unwrap();
        // A pending INSERT makes any commit visible; a fresh schema makes any
        // namespace write visible.
        let mut ro = engine.session(config("GHOST_REC"));
        let recorder = record(&mut ro);
        for sql in [
            "CREATE TABLE x (id NUMBER)",
            "INSERT INTO bv VALUES (1, 1)",
            "SELECT id FROM b FOR UPDATE",
            "SELECT sq.NEXTVAL FROM dual",
            "MERGE INTO b USING dual ON (b.id = 1) WHEN MATCHED THEN UPDATE SET v = 2",
            "INSERT ALL INTO b VALUES (1, 1) SELECT * FROM dual",
            "WITH w AS (INSERT INTO b VALUES (1, 1) RETURNING id) SELECT * FROM w",
        ] {
            ro.set_read_only(true);
            recorder.take();
            let error = fail(&mut ro, sql);
            assert!(is_read_only_session(&error), "{sql}: {error:?}");
            assert_eq!(recorder.events(), vec![Event::Denied], "{sql}");
        }
        assert_eq!(recorder.count(Event::NamespaceWrite), 0);
    }

    #[test]
    fn database_ddl_in_a_read_only_session_records_only_the_denial() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(mysql(false));
        run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
        run(&mut s, "INSERT INTO t VALUES (1)");
        let recorder = record(&mut s);
        s.set_read_only(true);
        for sql in ["CREATE DATABASE fresh", "DROP DATABASE IF EXISTS fresh"] {
            fail(&mut s, sql);
        }
        assert_eq!(recorder.events(), vec![Event::Denied, Event::Denied]);
    }

    /// Which path ran is observed, not inferred: the compiled program counts the
    /// rows it executes, the per-row driver counts the statements it runs.
    #[test]
    fn an_authorized_batch_runs_on_the_path_its_shape_selects() {
        use trixdb_sql::session::BatchPath;
        for (trigger, sequence) in [(false, false), (false, true), (true, false), (true, true)] {
            let label = format!("trigger={trigger}, sequence={sequence}");
            let (engine, mut admin) = accounts(trigger);
            run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
            run(&mut admin, "CREATE SEQUENCE ids");
            run(&mut admin, "GRANT SELECT ON ids TO bob");
            let mut bob = engine.login(config("BOB")).unwrap();
            let sql = if sequence {
                "INSERT INTO scott.emp VALUES (scott.ids.NEXTVAL + 1000, :1)"
            } else {
                "INSERT INTO scott.emp VALUES (:1, :2)"
            };
            let insert = bob.prepare(sql).unwrap();
            bob.commit().unwrap();
            let recorder = record(&mut bob);
            let batch: Vec<Vec<Value>> = if sequence {
                (0..5).map(|i| vec![Value::Int64(i)]).collect()
            } else {
                pairs(5, 10)
            };
            bob.execute_many(&insert, &batch).unwrap();
            assert_eq!(
                recorder.events(),
                vec![
                    Event::Admitted,
                    Event::Authorized,
                    Event::FirstEffect,
                    Event::Executed
                ],
                "{label}"
            );
            let observed = (
                recorder.rows_on(BatchPath::CompiledCells),
                recorder.rows_on(BatchPath::CompiledProgram),
                recorder.rows_on(BatchPath::PerStatement),
            );
            let expected = match (trigger, sequence) {
                (true, _) => (0, 0, 5),
                (false, true) => (0, 5, 0),
                (false, false) => (5, 0, 0),
            };
            assert_eq!(observed, expected, "{label}");
            bob.commit().unwrap();
        }
    }

    #[test]
    fn a_refused_batch_runs_no_row_on_any_path() {
        use trixdb_sql::session::BatchPath;
        for trigger in [false, true] {
            let (engine, mut admin) = accounts(trigger);
            run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
            let mut bob = engine.login(config("BOB")).unwrap();
            let insert = bob
                .prepare("INSERT INTO scott.emp VALUES (:1, :2)")
                .unwrap();
            bob.commit().unwrap();
            run(&mut admin, "REVOKE INSERT ON emp FROM bob");
            let recorder = record(&mut bob);
            bob.execute_many(&insert, &pairs(3, 10)).unwrap_err();
            for path in [
                BatchPath::CompiledCells,
                BatchPath::CompiledProgram,
                BatchPath::PerStatement,
            ] {
                assert_eq!(recorder.rows_on(path), 0, "trigger={trigger}, {path:?}");
            }
        }
    }

    #[test]
    fn blocks_and_calls_record_admission_and_a_refusal_records_only_the_denial() {
        let (engine, mut admin) = world();
        run(
            &mut admin,
            "CREATE OR REPLACE PROCEDURE scott.noop IS BEGIN NULL; END;",
        );
        let mut s = engine.session(config("SCOTT"));
        s.set_read_only(true);
        let recorder = record(&mut s);
        run(&mut s, "BEGIN NULL; END;");
        assert_eq!(recorder.take(), vec![Event::Admitted, Event::Authorized]);
        run(&mut s, "CALL scott.noop()");
        assert_eq!(recorder.take(), vec![Event::Admitted, Event::Authorized]);
        // A write inside a block is refused by its own admission.
        fail(&mut s, "BEGIN INSERT INTO audit VALUES (1); END;");
        assert_eq!(
            recorder.take(),
            vec![Event::Admitted, Event::Authorized, Event::Denied]
        );
        // A CALL without EXECUTE stops after admission.
        let mut bob = engine.login(config("BOB")).unwrap();
        let recorder = record(&mut bob);
        fail(&mut bob, "CALL scott.noop()");
        assert_eq!(recorder.take(), vec![Event::Admitted]);
    }

    #[test]
    fn a_refused_restricted_user_records_no_namespace_write_or_execution() {
        let (engine, mut admin) = accounts(false);
        run(&mut admin, "GRANT SELECT ON emp TO bob");
        let mut bob = engine
            .login(SessionConfig {
                schema: "GHOST_REC2".into(),
                user: "BOB".into(),
                ..oracle()
            })
            .unwrap();
        let recorder = record(&mut bob);
        fail(&mut bob, "INSERT INTO scott.emp VALUES (9, 9)");
        assert_eq!(recorder.events(), vec![Event::Admitted]);
    }

    #[test]
    fn ddl_refused_for_privilege_precommits_but_never_executes() {
        let (engine, mut admin) = accounts(false);
        run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
        let mut bob = engine.login(config("BOB")).unwrap();
        run(&mut bob, "INSERT INTO scott.emp VALUES (2, 2)");
        let recorder = record(&mut bob);
        fail(&mut bob, "CREATE TABLE mine (id INTEGER)");
        assert_eq!(recorder.events(), vec![Event::Admitted, Event::PreCommit]);

        // The MySQL database command orders the same way.
        let mut admin2 = engine.session(config("SCOTT"));
        run(&mut admin2, "GRANT CREATE TABLE TO bob");
        let mut mbob = mysql_bob(&engine, false);
        run(&mut mbob, "CREATE TABLE m (id INT PRIMARY KEY)");
        run(&mut mbob, "INSERT INTO m VALUES (1)");
        let recorder = record(&mut mbob);
        fail(&mut mbob, "CREATE DATABASE newdb");
        assert_eq!(recorder.events(), vec![Event::Admitted, Event::PreCommit]);
    }

    #[test]
    fn authorized_database_ddl_records_its_stages_in_order() {
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(mysql(false));
        run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
        run(&mut s, "INSERT INTO t VALUES (1)");
        let recorder = record(&mut s);
        run(&mut s, "CREATE DATABASE fresh");
        assert_eq!(
            recorder.take(),
            vec![
                Event::Admitted,
                Event::PreCommit,
                Event::Authorized,
                Event::FirstEffect,
                Event::NamespaceWrite,
                Event::Executed
            ]
        );
    }
}


use trixdb_sql::{EngineAuthExt as _, EngineExt as _};
