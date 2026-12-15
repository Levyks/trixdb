//! Prepared-plan validity, pinned-cut invalidation, unique-index program path
//! and cross-session runtime-slot isolation. Source-only regression cases;
//! not executed during the source pass.

use trixdb::{Database, DbError, Outcome, SessionConfig, Value};

fn rows(session: &mut trixdb::Session, sql: &str, binds: &[Value]) -> Vec<trixdb::Row> {
    let execution = session.execute(sql, binds).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("query must return rows");
    };
    cursor.into_rows().unwrap()
}

fn prepared_rows(
    session: &mut trixdb::Session,
    statement: &trixdb::Prepared,
    binds: &[Value],
) -> Vec<trixdb::Row> {
    let execution = session.execute_prepared(statement, binds).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("prepared query must return rows");
    };
    cursor.into_rows().unwrap()
}

#[test]
fn prepared_primary_and_unique_index_reads_reuse_programs_and_reject_changed_cut() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::oracle()).unwrap();
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 'a@example.com')", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (2, 'b@example.com')", &[])
        .unwrap();
    session.commit().unwrap();

    let by_id = session
        .prepare("SELECT email FROM items WHERE id = :1")
        .unwrap();
    let by_email = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    for _ in 0..4 {
        let hit_id = prepared_rows(&mut session, &by_id, &[Value::Int64(2)]);
        assert_eq!(hit_id.len(), 1);
        assert_eq!(hit_id[0].values[0], Value::Varchar("b@example.com".into()));
        let hit_email = prepared_rows(
            &mut session,
            &by_email,
            &[Value::Varchar("a@example.com".into())],
        );
        assert_eq!(hit_email.len(), 1);
        assert_eq!(hit_email[0].values[0], Value::Int64(1));
    }
    let miss = prepared_rows(
        &mut session,
        &by_email,
        &[Value::Varchar("missing@example.com".into())],
    );
    assert!(miss.is_empty());

    // A catalog change invalidates both prepared handles against the new cut.
    session
        .execute("CREATE TABLE unrelated (id NUMBER)", &[])
        .unwrap();
    session.commit().unwrap();
    let stale_id = session
        .execute_prepared(&by_id, &[Value::Int64(1)])
        .unwrap_err();
    assert!(
        matches!(
            stale_id,
            DbError::StaleStatement(trixdb_core::StaleReason::CatalogChanged { .. })
        ),
        "{stale_id:?}"
    );
    let stale_email = session
        .execute_prepared(&by_email, &[Value::Varchar("a@example.com".into())])
        .unwrap_err();
    assert!(
        matches!(
            stale_email,
            DbError::StaleStatement(trixdb_core::StaleReason::CatalogChanged { .. })
        ),
        "{stale_email:?}"
    );

    // A binding-context change invalidates the handle before any row access.
    let fresh = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    session
        .execute("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'", &[])
        .unwrap();
    let context_stale = session
        .execute_prepared(&fresh, &[Value::Varchar("a@example.com".into())])
        .unwrap_err();
    assert!(
        matches!(
            context_stale,
            DbError::StaleStatement(trixdb_core::StaleReason::ContextChanged)
        ),
        "{context_stale:?}"
    );
    // Re-preparing under the new settings recovers; the original search path
    // cache was cleared through the single session-config setter.
    let recovered = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    assert_eq!(
        prepared_rows(
            &mut session,
            &recovered,
            &[Value::Varchar("a@example.com".into())]
        )[0]
            .values[0],
        Value::Int64(1)
    );
}

#[test]
fn shared_prepared_unique_handle_uses_each_sessions_runtime_slots() {
    let db = Database::in_memory().unwrap();
    let mut admin = db.session_with(SessionConfig::oracle()).unwrap();
    admin
        .execute(
            "CREATE TABLE contacts (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
            &[],
        )
        .unwrap();
    admin
        .execute("INSERT INTO contacts VALUES (1, 'shared@example.com')", &[])
        .unwrap();
    admin.commit().unwrap();

    let mut cfg1 = SessionConfig::oracle();
    cfg1.user = "ALPHA".into();
    let mut s1 = db.session_with(cfg1).unwrap();
    let mut cfg2 = SessionConfig::oracle();
    cfg2.user = "BETA".into();
    let mut s2 = db.session_with(cfg2).unwrap();

    let shared = s1
        .prepare("SELECT USER, id FROM contacts WHERE email = :1")
        .unwrap();
    let r1 = prepared_rows(
        &mut s1,
        &shared,
        &[Value::Varchar("shared@example.com".into())],
    );
    let r2 = prepared_rows(
        &mut s2,
        &shared,
        &[Value::Varchar("shared@example.com".into())],
    );
    assert_eq!(r1[0].values[0], Value::Varchar("ALPHA".into()));
    assert_eq!(r2[0].values[0], Value::Varchar("BETA".into()));
    assert_eq!(r1[0].values[1], Value::Int64(1));
    assert_eq!(r2[0].values[1], Value::Int64(1));

    // Repeating the text execution in each session continues to isolate slots.
    assert_eq!(
        rows(
            &mut s1,
            "SELECT USER FROM contacts WHERE email = :1",
            &[Value::Varchar("shared@example.com".into())]
        )[0]
            .values[0],
        Value::Varchar("ALPHA".into())
    );
    assert_eq!(
        rows(
            &mut s2,
            "SELECT USER FROM contacts WHERE email = :1",
            &[Value::Varchar("shared@example.com".into())]
        )[0]
            .values[0],
        Value::Varchar("BETA".into())
    );
}
