//! D3.6 transaction control state machine: scope Idle/Implicit/Explicit,
//! effective autocommit = configured && scope != Explicit, MySQL START
//! TRANSACTION and SET autocommit semantics, explicit SET TRANSACTION
//! failure without state change, and observer visibility rules.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn observed(engine: &Engine, sql: &str) -> Vec<Vec<Value>> {
    // A fresh observer session per read, exactly as the spec requires: no
    // observer transaction can pin stale visibility across observations.
    let mut observer = engine.session(SessionConfig::mysql());
    rows(&mut observer, sql)
}

fn setup(engine: &Engine) {
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE txs(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session.commit().unwrap();
}

#[test]
fn mysql_autocommit_publishes_every_statement() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("INSERT INTO txs VALUES (1, 10)", &[])
        .unwrap();
    // No explicit commit: autocommit already published the row.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 1");
    assert_eq!(seen, vec![vec![Value::Int64(1)]]);
}

#[test]
fn start_transaction_suspends_autocommit_until_commit() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).unwrap();
    session
        .execute("INSERT INTO txs VALUES (2, 20)", &[])
        .unwrap();
    // Inside explicit scope the insert is invisible to observers.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 2");
    assert!(seen.is_empty(), "uncommitted insert must not be visible");
    // The writing session sees its own row.
    let own = rows(&mut session, "SELECT id FROM txs WHERE id = 2");
    assert_eq!(own, vec![vec![Value::Int64(2)]]);
    // COMMIT publishes and returns the session to autocommit behavior.
    session.execute("COMMIT", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 2");
    assert_eq!(seen, vec![vec![Value::Int64(2)]]);
    // Autocommit restoration: the next statement self-commits.
    session
        .execute("INSERT INTO txs VALUES (3, 30)", &[])
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 3");
    assert_eq!(
        seen,
        vec![vec![Value::Int64(3)]],
        "autocommit must be restored after the explicit scope ends"
    );
}

#[test]
fn repeated_start_transaction_commits_previous_work() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).unwrap();
    session
        .execute("INSERT INTO txs VALUES (4, 40)", &[])
        .unwrap();
    // A repeated START finishes the active transaction first.
    session.execute("START TRANSACTION", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 4");
    assert_eq!(
        seen,
        vec![vec![Value::Int64(4)]],
        "repeated START TRANSACTION must implicitly commit prior work"
    );
    // The new explicit scope is still active.
    session
        .execute("INSERT INTO txs VALUES (5, 50)", &[])
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 5");
    assert!(seen.is_empty());
    session.execute("ROLLBACK", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 5");
    assert!(seen.is_empty(), "rolled-back work never becomes visible");
}

#[test]
fn rollback_inside_explicit_scope_discards_then_restores() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).unwrap();
    session
        .execute("INSERT INTO txs VALUES (6, 60)", &[])
        .unwrap();
    session.execute("ROLLBACK", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 6");
    assert!(seen.is_empty());
    let own = rows(&mut session, "SELECT id FROM txs WHERE id = 6");
    assert!(
        own.is_empty(),
        "rolled-back row must vanish for the writer too"
    );
}

#[test]
fn set_autocommit_zero_disables_and_one_commits_first() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("SET autocommit = 0", &[]).unwrap();
    session
        .execute("INSERT INTO txs VALUES (7, 70)", &[])
        .unwrap();
    // autocommit=0: no self-commit.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 7");
    assert!(seen.is_empty());
    // Switching back to 1 commits the pending transaction first.
    session.execute("SET autocommit = 1", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 7");
    assert_eq!(
        seen,
        vec![vec![Value::Int64(7)]],
        "SET autocommit=1 must commit pending work before flipping"
    );
    // And statements self-commit again.
    session
        .execute("INSERT INTO txs VALUES (8, 80)", &[])
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 8");
    assert_eq!(seen, vec![vec![Value::Int64(8)]]);
}

#[test]
fn failed_explicit_statement_undoes_only_that_statement() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).unwrap();
    session
        .execute("INSERT INTO txs VALUES (9, 90)", &[])
        .unwrap();
    // A failing statement inside an explicit transaction undoes only itself;
    // the earlier row survives in the transaction buffer.
    let failure = session.execute("INSERT INTO txs VALUES (9, 91)", &[]);
    assert!(failure.is_err(), "duplicate key must fail");
    let own = rows(&mut session, "SELECT id, v FROM txs WHERE id = 9");
    assert_eq!(own, vec![vec![Value::Int64(9), Value::Int64(90)]]);
    session.execute("COMMIT", &[]).unwrap();
    let seen = observed(&engine, "SELECT id, v FROM txs WHERE id = 9");
    assert_eq!(seen, vec![vec![Value::Int64(9), Value::Int64(90)]]);
}

#[test]
fn failed_autocommit_statement_leaves_no_residue() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("INSERT INTO txs VALUES (10, 100)", &[])
        .unwrap();
    // Autocommit mode: the failing statement rolls its whole transaction
    // back. The session stays usable with no residue.
    let failure = session.execute("INSERT INTO txs VALUES (10, 101)", &[]);
    assert!(failure.is_err());
    let own = rows(&mut session, "SELECT v FROM txs WHERE id = 10");
    assert_eq!(own, vec![vec![Value::Int64(100)]]);
}

#[test]
fn failed_ddl_in_autocommit_publishes_nothing() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut session = engine.session(SessionConfig::mysql());
    // CREATE then a failing duplicate CREATE: the failure must not leave a
    // half-published object or a stuck transaction.
    session
        .execute("CREATE TABLE ddx(id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    let failure = session.execute("CREATE TABLE ddx(id INTEGER PRIMARY KEY)", &[]);
    assert!(failure.is_err(), "duplicate table must fail");
    // Session remains usable and the first table is intact.
    session.execute("INSERT INTO ddx VALUES (1)", &[]).unwrap();
    let seen = observed(&engine, "SELECT id FROM ddx");
    assert_eq!(seen, vec![vec![Value::Int64(1)]]);
}

#[test]
fn set_transaction_accepts_only_the_supported_model() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let engine_dialect = config.dialect;
        let mut session = engine.session(config);
        // The default access mode describes the engine's one behavior.
        session.execute("SET TRANSACTION READ WRITE", &[]).unwrap();
        // Oracle SERIALIZABLE is the engine's snapshot isolation. MySQL's
        // also locks what it reads, which the engine does not do.
        let serializable = session.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[]);
        if engine_dialect == trixdb_core::Dialect::Oracle {
            serializable.unwrap();
        } else {
            assert!(matches!(
                serializable,
                Err(trixdb_core::DbError::Unsupported(_))
            ));
        }
        // MySQL READ UNCOMMITTED runs with READ COMMITTED guarantees; Oracle
        // has no such level.
        let uncommitted = session.execute("SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED", &[]);
        if engine_dialect == trixdb_core::Dialect::MySql {
            uncommitted.unwrap();
        } else {
            let err = uncommitted.unwrap_err();
            assert!(
                matches!(
                    err,
                    trixdb_core::DbError::Unsupported(_) | trixdb_core::DbError::Syntax(_)
                ),
                "Oracle READ UNCOMMITTED must fail: {err}"
            );
        }
        session.execute("SET TRANSACTION READ ONLY", &[]).unwrap();
        session.commit().unwrap();
        // State unchanged: the session still executes normally.
        session.execute("SELECT 1", &[]).unwrap_or_else(|e| {
            // Oracle SELECT without FROM may differ; only the error-free
            // transaction state matters here.
            panic!("session must stay usable after rejected SET TRANSACTION: {e}")
        });
    }
}

#[test]
fn oracle_rejects_mysql_transaction_syntax() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let err = oracle.execute("START TRANSACTION", &[]).unwrap_err();
    assert!(err.to_string().contains("MySQL syntax"));
    let err = oracle.execute("SET autocommit = 0", &[]).unwrap_err();
    assert!(err.to_string().contains("MySQL syntax"));
}

#[test]
fn oracle_implicit_transactions_keep_existing_semantics() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine);
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("INSERT INTO txs VALUES (11, 110)", &[])
        .unwrap();
    // Oracle default is no autocommit: invisible until committed. The
    // observer is a fresh session per read Ã¢â‚¬â€ a pinned snapshot could never
    // observe the commit, by correct MVCC design.
    let seen = {
        let mut observer = engine.session(SessionConfig::oracle());
        rows(&mut observer, "SELECT id FROM txs WHERE id = 11")
    };
    assert!(seen.is_empty());
    oracle.commit().unwrap();
    let seen = {
        let mut observer = engine.session(SessionConfig::oracle());
        rows(&mut observer, "SELECT id FROM txs WHERE id = 11")
    };
    assert_eq!(seen, vec![vec![Value::Int64(11)]]);
}

use trixdb_sql::EngineExt as _;

/// MySQL READ UNCOMMITTED is accepted and reported, and runs with READ
/// COMMITTED guarantees: no dirty read, but a later statement sees a commit.
#[test]
fn mysql_read_uncommitted_reads_only_committed_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::mysql());
    owner
        .execute("CREATE TABLE ru_t (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    owner.commit().unwrap();

    let mut reader = engine.session(SessionConfig::mysql());
    reader
        .execute(
            "SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows(&mut reader, "SELECT @@transaction_isolation"),
        vec![vec![Value::Varchar("READ-UNCOMMITTED".into())]]
    );
    reader.execute("START TRANSACTION", &[]).unwrap();

    let mut writer = engine.session(SessionConfig::mysql());
    writer.execute("START TRANSACTION", &[]).unwrap();
    writer.execute("INSERT INTO ru_t VALUES (1)", &[]).unwrap();
    assert_eq!(
        rows(&mut reader, "SELECT COUNT(*) FROM ru_t"),
        vec![vec![Value::Int64(0)]],
        "an uncommitted insert must stay invisible"
    );
    writer.commit().unwrap();
    assert_eq!(
        rows(&mut reader, "SELECT COUNT(*) FROM ru_t"),
        vec![vec![Value::Int64(1)]],
        "each statement sees the latest commit"
    );
    reader.commit().unwrap();
}
