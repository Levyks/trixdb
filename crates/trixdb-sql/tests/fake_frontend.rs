//! Fake second-frontend contract test.
//!
//! Exercises exactly the operations a wire adapter drives through `Session`:
//! queries with rows, empty result sets, mutations and affected counts,
//! transaction control including rollback and failed commit, and unsupported
//! statements. No wire crate or feature is involved: the point is that the
//! session contract is complete enough that a second protocol frontend needs
//! nothing else.

use trixdb_core::DbError;
use trixdb_sql::{Dialect, Engine, prepared::Outcome as Outcome, SessionConfig};
use trixdb_storage::Storage;

async fn new_session() -> trixdb_sql::Session {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    engine.session(SessionConfig::oracle())
}

#[tokio::test]
async fn frontend_query_zero_rows_and_affected_counts() {
    let mut session = new_session().await;
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, name VARCHAR2(50))",
            &[],
        )
        .await
        .unwrap();

    // Query returning rows.
    session
        .execute("INSERT INTO items VALUES (1, 'alpha')", &[])
        .await
        .unwrap();
    let rows = match session
        .execute("SELECT id, name FROM items", &[])
        .await
        .unwrap().outcome
    {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(rows.columns().len(), 2);
    assert_eq!(rows.into_rows().unwrap().len(), 1);

    // Query over an empty relation: well-formed metadata, zero rows.
    let empty = match session
        .execute("SELECT id, name FROM items WHERE id = 999", &[])
        .await
        .unwrap().outcome
    {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(empty.columns().len(), 2);
    assert_eq!(empty.into_rows().unwrap().len(), 0);

    // Mutations report exact affected counts, including zero rows matched.
    let updated = match session
        .execute("UPDATE items SET name = 'beta' WHERE id = 999", &[])
        .await
        .unwrap().outcome
    {
        trixdb_sql::Outcome::Mutation(m) => m.affected,
        other => panic!("expected affected, got {other:?}"),
    };
    assert_eq!(updated, 0);
}

#[tokio::test]
async fn frontend_rollback_discards_uncommitted_mutation() {
    let mut session = new_session().await;
    session
        .execute("CREATE TABLE ledger (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    // Oracle has no BEGIN statement: the session transaction starts
    // implicitly under the default autocommit-off Oracle profile and is
    // controlled through explicit transaction methods.
    session
        .execute("INSERT INTO ledger VALUES (1)", &[])
        .await
        .unwrap();
    session.rollback().await.unwrap();

    let empty = match session.execute("SELECT id FROM ledger", &[]).await.unwrap().outcome {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(
        empty.into_rows().unwrap().len(),
        0,
        "rollback must discard the insert"
    );
}

#[tokio::test]
async fn frontend_failed_commit_reports_structured_conflict() {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut a = engine.session(SessionConfig::oracle());
    let mut b = engine.session(SessionConfig::oracle());
    a.execute("CREATE TABLE acct (id NUMBER PRIMARY KEY, bal NUMBER)", &[])
        .await
        .unwrap();
    a.execute("INSERT INTO acct VALUES (1, 100)", &[])
        .await
        .unwrap();
    a.commit().await.unwrap();

    // Two overlapping write transactions on the same row: second committer
    // must observe a structured serialization conflict, never corruption.
    a.execute("UPDATE acct SET bal = 90 WHERE id = 1", &[])
        .await
        .unwrap();
    b.execute("UPDATE acct SET bal = 80 WHERE id = 1", &[])
        .await
        .unwrap();
    a.commit().await.unwrap();
    let err = b.commit().await.unwrap_err();
    assert!(
        matches!(err, DbError::SerializationConflict),
        "expected serialization conflict, got {err:?}"
    );
}

#[tokio::test]
async fn frontend_unsupported_statement_is_structured_error() {
    let mut session = new_session().await;
    let err = session.execute("MERGE INTO x USING y ON (1=1)", &[]).await;
    match err {
        Err(DbError::Unsupported(_)) | Err(DbError::Syntax(_)) => {}
        other => panic!("unsupported statement must surface a structured error, got {other:?}"),
    }

    // The session must remain usable after the error.
    session
        .execute("SELECT 1 FROM DUAL", &[])
        .await
        .expect("session must survive a rejected statement");
}

#[tokio::test]
async fn frontend_mysql_profile_session_drives_same_contract() {
    // A second dialect profile is the closest existing analogue of a second
    // frontend: the session contract is dialect-parameterized, not special.
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    assert_eq!(session.config().dialect, Dialect::MySql);
    session
        .execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1)", &[])
        .await
        .unwrap();
    let rows = match session.execute("SELECT id FROM t", &[]).await.unwrap().outcome {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}
