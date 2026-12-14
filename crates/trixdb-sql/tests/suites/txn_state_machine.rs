//! D3.6 transaction control state machine: scope Idle/Implicit/Explicit,
//! effective autocommit = configured && scope != Explicit, MySQL START
//! TRANSACTION and SET autocommit semantics, explicit SET TRANSACTION
//! failure without state change, and observer visibility rules.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

async fn observed(engine: &Engine, sql: &str) -> Vec<Vec<Value>> {
    // A fresh observer session per read, exactly as the spec requires: no
    // observer transaction can pin stale visibility across observations.
    let mut observer = engine.session(SessionConfig::mysql());
    rows(&mut observer, sql).await
}

async fn setup(engine: &Engine) {
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE txs(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
}

#[tokio::test]
async fn mysql_autocommit_publishes_every_statement() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("INSERT INTO txs VALUES (1, 10)", &[])
        .await
        .unwrap();
    // No explicit commit: autocommit already published the row.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 1").await;
    assert_eq!(seen, vec![vec![Value::Int64(1)]]);
}

#[tokio::test]
async fn start_transaction_suspends_autocommit_until_commit() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).await.unwrap();
    session
        .execute("INSERT INTO txs VALUES (2, 20)", &[])
        .await
        .unwrap();
    // Inside explicit scope the insert is invisible to observers.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 2").await;
    assert!(seen.is_empty(), "uncommitted insert must not be visible");
    // The writing session sees its own row.
    let own = rows(&mut session, "SELECT id FROM txs WHERE id = 2").await;
    assert_eq!(own, vec![vec![Value::Int64(2)]]);
    // COMMIT publishes and returns the session to autocommit behavior.
    session.execute("COMMIT", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 2").await;
    assert_eq!(seen, vec![vec![Value::Int64(2)]]);
    // Autocommit restoration: the next statement self-commits.
    session
        .execute("INSERT INTO txs VALUES (3, 30)", &[])
        .await
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 3").await;
    assert_eq!(
        seen,
        vec![vec![Value::Int64(3)]],
        "autocommit must be restored after the explicit scope ends"
    );
}

#[tokio::test]
async fn repeated_start_transaction_commits_previous_work() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).await.unwrap();
    session
        .execute("INSERT INTO txs VALUES (4, 40)", &[])
        .await
        .unwrap();
    // A repeated START finishes the active transaction first.
    session.execute("START TRANSACTION", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 4").await;
    assert_eq!(
        seen,
        vec![vec![Value::Int64(4)]],
        "repeated START TRANSACTION must implicitly commit prior work"
    );
    // The new explicit scope is still active.
    session
        .execute("INSERT INTO txs VALUES (5, 50)", &[])
        .await
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 5").await;
    assert!(seen.is_empty());
    session.execute("ROLLBACK", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 5").await;
    assert!(seen.is_empty(), "rolled-back work never becomes visible");
}

#[tokio::test]
async fn rollback_inside_explicit_scope_discards_then_restores() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).await.unwrap();
    session
        .execute("INSERT INTO txs VALUES (6, 60)", &[])
        .await
        .unwrap();
    session.execute("ROLLBACK", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 6").await;
    assert!(seen.is_empty());
    let own = rows(&mut session, "SELECT id FROM txs WHERE id = 6").await;
    assert!(
        own.is_empty(),
        "rolled-back row must vanish for the writer too"
    );
}

#[tokio::test]
async fn set_autocommit_zero_disables_and_one_commits_first() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("SET autocommit = 0", &[]).await.unwrap();
    session
        .execute("INSERT INTO txs VALUES (7, 70)", &[])
        .await
        .unwrap();
    // autocommit=0: no self-commit.
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 7").await;
    assert!(seen.is_empty());
    // Switching back to 1 commits the pending transaction first.
    session.execute("SET autocommit = 1", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 7").await;
    assert_eq!(
        seen,
        vec![vec![Value::Int64(7)]],
        "SET autocommit=1 must commit pending work before flipping"
    );
    // And statements self-commit again.
    session
        .execute("INSERT INTO txs VALUES (8, 80)", &[])
        .await
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM txs WHERE id = 8").await;
    assert_eq!(seen, vec![vec![Value::Int64(8)]]);
}

#[tokio::test]
async fn failed_explicit_statement_undoes_only_that_statement() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("START TRANSACTION", &[]).await.unwrap();
    session
        .execute("INSERT INTO txs VALUES (9, 90)", &[])
        .await
        .unwrap();
    // A failing statement inside an explicit transaction undoes only itself;
    // the earlier row survives in the transaction buffer.
    let failure = session.execute("INSERT INTO txs VALUES (9, 91)", &[]).await;
    assert!(failure.is_err(), "duplicate key must fail");
    let own = rows(&mut session, "SELECT id, v FROM txs WHERE id = 9").await;
    assert_eq!(own, vec![vec![Value::Int64(9), Value::Int64(90)]]);
    session.execute("COMMIT", &[]).await.unwrap();
    let seen = observed(&engine, "SELECT id, v FROM txs WHERE id = 9").await;
    assert_eq!(seen, vec![vec![Value::Int64(9), Value::Int64(90)]]);
}

#[tokio::test]
async fn failed_autocommit_statement_leaves_no_residue() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("INSERT INTO txs VALUES (10, 100)", &[])
        .await
        .unwrap();
    // Autocommit mode: the failing statement rolls its whole transaction
    // back. The session stays usable with no residue.
    let failure = session
        .execute("INSERT INTO txs VALUES (10, 101)", &[])
        .await;
    assert!(failure.is_err());
    let own = rows(&mut session, "SELECT v FROM txs WHERE id = 10").await;
    assert_eq!(own, vec![vec![Value::Int64(100)]]);
}

#[tokio::test]
async fn failed_ddl_in_autocommit_publishes_nothing() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut session = engine.session(SessionConfig::mysql());
    // CREATE then a failing duplicate CREATE: the failure must not leave a
    // half-published object or a stuck transaction.
    session
        .execute("CREATE TABLE ddx(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    let failure = session
        .execute("CREATE TABLE ddx(id INTEGER PRIMARY KEY)", &[])
        .await;
    assert!(failure.is_err(), "duplicate table must fail");
    // Session remains usable and the first table is intact.
    session
        .execute("INSERT INTO ddx VALUES (1)", &[])
        .await
        .unwrap();
    let seen = observed(&engine, "SELECT id FROM ddx").await;
    assert_eq!(seen, vec![vec![Value::Int64(1)]]);
}

#[tokio::test]
async fn set_transaction_accepts_only_the_supported_model() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        // The default access mode describes the engine's one behavior.
        session
            .execute("SET TRANSACTION READ WRITE", &[])
            .await
            .unwrap();
        // Everything else fails explicitly and changes nothing.
        let err = session
            .execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not supported"),
            "isolation clause must fail: {err}"
        );
        let err = session
            .execute("SET TRANSACTION READ ONLY", &[])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not supported"));
        // State unchanged: the session still executes normally.
        session.execute("SELECT 1", &[]).await.unwrap_or_else(|e| {
            // Oracle SELECT without FROM may differ; only the error-free
            // transaction state matters here.
            panic!("session must stay usable after rejected SET TRANSACTION: {e}")
        });
    }
}

#[tokio::test]
async fn oracle_rejects_mysql_transaction_syntax() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let err = oracle.execute("START TRANSACTION", &[]).await.unwrap_err();
    assert!(err.to_string().contains("MySQL syntax"));
    let err = oracle.execute("SET autocommit = 0", &[]).await.unwrap_err();
    assert!(err.to_string().contains("MySQL syntax"));
}

#[tokio::test]
async fn oracle_implicit_transactions_keep_existing_semantics() {
    let engine = Engine::in_memory().unwrap();
    setup(&engine).await;
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("INSERT INTO txs VALUES (11, 110)", &[])
        .await
        .unwrap();
    // Oracle default is no autocommit: invisible until committed. The
    // observer is a fresh session per read â€” a pinned snapshot could never
    // observe the commit, by correct MVCC design.
    let seen = {
        let mut observer = engine.session(SessionConfig::oracle());
        rows(&mut observer, "SELECT id FROM txs WHERE id = 11").await
    };
    assert!(seen.is_empty());
    oracle.commit().await.unwrap();
    let seen = {
        let mut observer = engine.session(SessionConfig::oracle());
        rows(&mut observer, "SELECT id FROM txs WHERE id = 11").await
    };
    assert_eq!(seen, vec![vec![Value::Int64(11)]]);
}
