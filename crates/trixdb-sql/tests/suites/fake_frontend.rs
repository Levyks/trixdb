//! Fake second-frontend contract test.
//!
//! Exercises exactly the operations a wire adapter drives through `Session`:
//! queries with rows, empty result sets, mutations and affected counts,
//! transaction control including rollback and failed commit, and unsupported
//! statements. No wire crate or feature is involved: the point is that the
//! session contract is complete enough that a second protocol frontend needs
//! nothing else.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::DbError;
use trixdb_core::Dialect;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};
use trixdb_storage::Storage;

fn new_session() -> trixdb_sql::Session {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    engine.session(SessionConfig::oracle())
}

#[test]
fn frontend_query_zero_rows_and_affected_counts() {
    let mut session = new_session();
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, name VARCHAR2(50))",
            &[],
        )
        .unwrap();

    // Query returning rows.
    session
        .execute("INSERT INTO items VALUES (1, 'alpha')", &[])
        .unwrap();
    let rows = match session
        .execute("SELECT id, name FROM items", &[])
        .unwrap()
        .outcome
    {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(rows.columns().len(), 2);
    assert_eq!(rows.into_rows().unwrap().len(), 1);

    // Query over an empty relation: well-formed metadata, zero rows.
    let empty = match session
        .execute("SELECT id, name FROM items WHERE id = 999", &[])
        .unwrap()
        .outcome
    {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(empty.columns().len(), 2);
    assert_eq!(empty.into_rows().unwrap().len(), 0);

    // Mutations report exact affected counts, including zero rows matched.
    let updated = match session
        .execute("UPDATE items SET name = 'beta' WHERE id = 999", &[])
        .unwrap()
        .outcome
    {
        trixdb_engine::result::Outcome::Mutation(m) => m.affected,
        other => panic!("expected affected, got {other:?}"),
    };
    assert_eq!(updated, 0);
}

#[test]
fn frontend_rollback_discards_uncommitted_mutation() {
    let mut session = new_session();
    session
        .execute("CREATE TABLE ledger (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    // Oracle has no BEGIN statement: the session transaction starts
    // implicitly under the default autocommit-off Oracle profile and is
    // controlled through explicit transaction methods.
    session
        .execute("INSERT INTO ledger VALUES (1)", &[])
        .unwrap();
    session.rollback().unwrap();

    let empty = match session
        .execute("SELECT id FROM ledger", &[])
        .unwrap()
        .outcome
    {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(
        empty.into_rows().unwrap().len(),
        0,
        "rollback must discard the insert"
    );
}

#[test]
fn frontend_failed_commit_reports_structured_conflict() {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut a = engine.session(SessionConfig::oracle());
    a.execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();
    let mut b = engine.session(SessionConfig::oracle());
    b.execute("ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE", &[])
        .unwrap();
    a.execute("CREATE TABLE acct (id NUMBER PRIMARY KEY, bal NUMBER)", &[])
        .unwrap();
    a.execute("INSERT INTO acct VALUES (1, 100)", &[]).unwrap();
    a.commit().unwrap();

    // Two overlapping write transactions on the same row: second committer
    // must observe a structured serialization conflict, never corruption.
    a.execute("UPDATE acct SET bal = 90 WHERE id = 1", &[])
        .unwrap();
    b.execute("UPDATE acct SET bal = 80 WHERE id = 1", &[])
        .unwrap();
    a.commit().unwrap();
    let err = b.commit().unwrap_err();
    assert!(
        matches!(err, DbError::SerializationConflict),
        "expected serialization conflict, got {err:?}"
    );
}

#[test]
fn frontend_unsupported_statement_is_structured_error() {
    let mut session = new_session();
    let err = session.execute("MERGE INTO x USING y ON (1=1)", &[]);
    match err {
        Err(DbError::Unsupported(_)) | Err(DbError::Syntax(_)) => {}
        other => panic!("unsupported statement must surface a structured error, got {other:?}"),
    }

    // The session must remain usable after the error.
    session
        .execute("SELECT 1 FROM DUAL", &[])
        .expect("session must survive a rejected statement");
}

#[test]
fn frontend_mysql_profile_session_drives_same_contract() {
    // A second dialect profile is the closest existing analogue of a second
    // frontend: the session contract is dialect-parameterized, not special.
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    assert_eq!(session.config().dialect, Dialect::MySql);
    session
        .execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    let rows = match session.execute("SELECT id FROM t", &[]).unwrap().outcome {
        Outcome::Rows(rows) => rows,
        other => panic!("expected rows, got {other:?}"),
    };
    assert_eq!(rows.into_rows().unwrap().len(), 1);
}


use trixdb_sql::EngineExt as _;
