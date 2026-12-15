//! G03: one admission boundary for every statement.
//!
//! No execution path may skip the session restrictions (read-only session,
//! READ ONLY transaction) or the privilege check. The optimized batch path and
//! the per-row path (forced here by an unrelated trigger) must refuse the same
//! things before any effect, and the MySQL database commands run through the
//! same boundary. Cases that read the admission recorder need `test-support`.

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

fn fail(session: &mut Session, sql: &str) -> DbError {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: succeeded"),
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
    matches!(error, DbError::Oracle { code: 1456, .. })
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

const RESTRICTIONS: [Restriction; 2] = [Restriction::ReadOnlySession, Restriction::ReadOnlyTransaction];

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
        run(&mut admin, "CREATE TABLE other (x NUMBER)");
        run(
            &mut admin,
            "CREATE OR REPLACE TRIGGER other_trg BEFORE INSERT ON other FOR EACH ROW BEGIN NULL; END;",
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
            let stmt = admin.prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)").unwrap();
            admin.rollback().unwrap();

            let mut session = engine.session(oracle());
            restriction.applies(&mut session);
            let failure = session
                .execute_many(&stmt, &batch_rows(3))
                .expect_err(&label);
            assert_eq!(failure.row, 0, "{label}");
            assert!(restriction.matches(&failure.error), "{label}: {:?}", failure.error);

            assert_eq!(count(&mut admin, "SELECT id FROM b"), 0, "{label}: rows written");
            assert_eq!(
                next_sequence_and_rowid(&mut admin),
                baseline,
                "{label}: sequence or rowid was used"
            );
            // No transaction was opened, none committed, the restriction holds.
            assert!(has_no_transaction(&mut session), "{label}: a transaction was opened");
            if let Restriction::ReadOnlyTransaction = restriction {
                let error = fail(&mut session, "INSERT INTO b VALUES (1, 1)");
                assert!(is_read_only_transaction(&error), "{label}: the READ ONLY transaction ended");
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
        assert_eq!(number(&mut session, "SELECT COUNT(*) FROM p"), 1, "trigger={trigger}");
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
    let error = ro.execute_prepared(&insert, &[Value::Int64(1)]).unwrap_err();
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
    assert!(is_read_only_transaction(&fail(&mut session, "DELETE FROM b")));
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
    assert_eq!(count(&mut s, "SELECT * FROM t"), 0, "the pending INSERT was committed");
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'a'"), 1);
    assert_eq!(count(&mut s, "SHOW DATABASES LIKE 'b'"), 1);
}

#[test]
fn describe_keeps_quoted_names() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(mysql(true));
    run(&mut s, "CREATE TABLE `my table` (`select` INT PRIMARY KEY, `a b` INT)");
    run(&mut s, "CREATE TABLE `order` (id INT PRIMARY KEY)");
    let fields: Vec<Value> = values(&mut s, "DESCRIBE `my table`")
        .into_iter()
        .map(|row| row[0].clone())
        .collect();
    assert_eq!(
        fields,
        vec![Value::Varchar("select".into()), Value::Varchar("a b".into())]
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
            "CREATE OR REPLACE TRIGGER other_trg BEFORE INSERT ON other FOR EACH ROW BEGIN NULL; END;",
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
        let insert = bob.prepare("INSERT INTO scott.emp VALUES (:1, :2)").unwrap();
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
        assert_eq!(count(&mut admin, "SELECT id FROM emp"), 3, "trigger={trigger}");
    }
    assert_eq!(errors[0], errors[1], "both paths give the same error");
}

#[test]
fn authorized_batches_and_statements_still_commit() {
    for trigger in [false, true] {
        let (engine, mut admin) = accounts(trigger);
        run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
        let mut bob = engine.login(SessionConfig { autocommit: true, ..config("BOB") }).unwrap();
        let insert = bob.prepare("INSERT INTO scott.emp VALUES (:1, :2)").unwrap();
        let done = bob.execute_many(&insert, &pairs(3, 10)).unwrap();
        assert_eq!(done.affected, 3);
        run(&mut bob, "INSERT INTO scott.emp VALUES (50, 5)");
        // Autocommit published both without a COMMIT from bob.
        assert_eq!(count(&mut admin, "SELECT id FROM emp"), 5, "trigger={trigger}");
    }
    // The unrestricted batch commits too, on both paths.
    for trigger in [false, true] {
        let (engine, mut admin) = setup(trigger);
        let mut session = engine.session(SessionConfig { autocommit: true, ..oracle() });
        let stmt = session.prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)").unwrap();
        assert_eq!(session.execute_many(&stmt, &batch_rows(4)).unwrap().affected, 4);
        assert_eq!(count(&mut admin, "SELECT id FROM b"), 4, "trigger={trigger}");
    }
}

#[test]
fn ddl_refused_for_privilege_still_precommits_in_oracle() {
    let (engine, mut admin) = accounts(false);
    run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
    let mut bob = engine.login(config("BOB")).unwrap();
    run(&mut bob, "INSERT INTO scott.emp VALUES (2, 2)");
    let error = fail(&mut bob, "CREATE TABLE mine (id INTEGER)");
    assert!(matches!(error, DbError::InsufficientPrivileges(_)), "{error:?}");
    bob.rollback().unwrap();
    assert_eq!(count(&mut admin, "SELECT id FROM emp"), 2, "the pending INSERT was not committed");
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
    for sql in ["CREATE DATABASE newdb", "CREATE SCHEMA newdb", "DROP DATABASE IF EXISTS newdb"] {
        let error = fail(&mut bob, sql);
        assert!(matches!(error, DbError::InsufficientPrivileges(_)), "{sql}: {error:?}");
    }
    run(&mut bob, "ROLLBACK");
    assert_eq!(count(&mut bob, "SELECT * FROM mine"), 1, "pre-commit did not run");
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
        assert!(matches!(error, DbError::InsufficientPrivileges(_)), "{sql}: {error:?}");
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
    assert!(!registered("GHOST_RO"), "a read-only session wrote a namespace");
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
    for sql in ["INSERT INTO scott.emp VALUES (9, 9)", "DROP TABLE scott.emp", "DELETE FROM scott.emp"] {
        fail(&mut bob, sql);
    }
    assert!(!registered("GHOST_USER"), "a refused statement wrote a namespace");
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
            assert_eq!(failure.row, failing, "{label}, trigger={trigger}: {:?}", failure.error);
            assert!(
                matches!(failure.error, DbError::UniqueViolation(_)),
                "{label}, trigger={trigger}: {:?}",
                failure.error
            );
            // Nothing from the batch is left; the earlier work is still there
            // and still pending.
            let ids = values(&mut session, "SELECT id FROM p");
            assert_eq!(ids, vec![vec![Value::Int64(100)]], "{label}, trigger={trigger}");
            assert_eq!(count(&mut admin, "SELECT id FROM p"), 0, "{label}: committed early");
            session.commit().unwrap();
            assert_eq!(count(&mut admin, "SELECT id FROM p"), 1, "{label}");
        }
    }
}

// ----------------------------------------------------------- zero-row batches

#[test]
fn a_zero_row_batch_validates_the_handle_and_does_nothing() {
    let (engine, mut admin) = setup(false);
    let stmt = admin.prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)").unwrap();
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
    assert!(refused.error.to_string().contains("different session context"), "{:?}", refused.error);
    assert!(
        engine.catalog().pin().namespace_user_id("ELSEWHERE").is_none(),
        "an empty batch registered a namespace"
    );

    // Foreign handle.
    let (_other_engine, mut other_admin) = setup(false);
    let foreign_stmt = other_admin.prepare("INSERT INTO b VALUES (1, ?)").unwrap();
    let foreign = same.execute_many(&foreign_stmt, &[]).unwrap_err();
    assert!(foreign.error.to_string().contains("different engine"), "{:?}", foreign.error);

    // Stale handle: DDL changed the catalog after it was compiled.
    run(&mut admin, "CREATE TABLE later (id NUMBER)");
    let stale = same.execute_many(&stmt, &[]).unwrap_err();
    assert!(stale.error.to_string().contains("stale"), "{:?}", stale.error);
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
    let error = ro.execute_prepared(&insert, &[Value::Int64(1)]).unwrap_err();
    assert!(is_read_only_session(&error), "{error:?}");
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
                let stmt = admin.prepare("INSERT INTO b VALUES (sq.NEXTVAL, ?)").unwrap();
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

    #[test]
    fn an_authorized_batch_is_admitted_and_authorized_once_on_both_paths() {
        for trigger in [false, true] {
            let (engine, mut admin) = accounts(trigger);
            run(&mut admin, "GRANT SELECT, INSERT ON emp TO bob");
            let mut bob = engine.login(config("BOB")).unwrap();
            let insert = bob.prepare("INSERT INTO scott.emp VALUES (:1, :2)").unwrap();
            bob.commit().unwrap();
            let recorder = record(&mut bob);
            bob.execute_many(&insert, &pairs(5, 10)).unwrap();
            assert_eq!(
                recorder.events(),
                vec![Event::Admitted, Event::Authorized, Event::FirstEffect, Event::Executed],
                "trigger={trigger}"
            );
        }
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
