//! K3.2 unique-constraint NULL policy tests. Oracle semantics: multiple
//! all-NULL keys are allowed, but a repeated partially NULL composite whose
//! remaining values are equal is rejected. The policy is persisted with the
//! constraint at creation; writers never consult the session dialect.

use trixdb_sql::{Engine, SessionConfig};

async fn setup() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE unq(a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX unq_ab ON unq(a, b)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    (engine, session)
}

async fn insert_result(session: &mut trixdb_sql::Session, a: &str, b: &str) -> Result<(), String> {
    session
        .execute(&format!("INSERT INTO unq VALUES ({a}, {b})"), &[])
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn oracle_all_null_keys_are_exempt() {
    let (_engine, mut session) = setup().await;
    insert_result(&mut session, "NULL", "NULL").await.unwrap();
    // Oracle: a second all-NULL key is also exempt â€” no violation.
    insert_result(&mut session, "NULL", "NULL")
        .await
        .expect("all-NULL keys must be exempt under Oracle policy");
}

#[tokio::test]
async fn oracle_partial_null_composite_conflicts() {
    let (_engine, mut session) = setup().await;
    insert_result(&mut session, "1", "NULL").await.unwrap();
    // Oracle: repeating the partially NULL composite with equal remaining
    // values IS a violation â€” this is where Oracle differs from MySQL.
    let dup = insert_result(&mut session, "1", "NULL").await;
    assert!(
        dup.is_err(),
        "repeated (1, NULL) must violate under Oracle policy"
    );
    session.rollback().await.unwrap();

    insert_result(&mut session, "NULL", "1").await.unwrap();
    let dup = insert_result(&mut session, "NULL", "1").await;
    assert!(
        dup.is_err(),
        "repeated (NULL, 1) must violate under Oracle policy"
    );
}

#[tokio::test]
async fn oracle_distinct_partial_nulls_coexist() {
    let (_engine, mut session) = setup().await;
    insert_result(&mut session, "1", "NULL").await.unwrap();
    // Different remaining values do not conflict.
    insert_result(&mut session, "2", "NULL")
        .await
        .expect("distinct partial keys must coexist");
    insert_result(&mut session, "NULL", "1")
        .await
        .expect("(1,NULL) and (NULL,1) differ in the remaining values");
}

#[tokio::test]
async fn oracle_full_keys_conflict_normally() {
    let (_engine, mut session) = setup().await;
    insert_result(&mut session, "1", "2").await.unwrap();
    let dup = insert_result(&mut session, "1", "2").await;
    assert!(dup.is_err(), "repeated (1, 2) must violate");
}

#[tokio::test]
async fn policy_applies_to_updates_and_backfill() {
    let (_engine, mut session) = setup().await;
    insert_result(&mut session, "1", "NULL").await.unwrap();
    insert_result(&mut session, "2", "2").await.unwrap();
    session.commit().await.unwrap();
    // Update collision into the partial-null space of another row.
    let dup = session
        .execute("UPDATE unq SET a = 1, b = NULL WHERE a = 2", &[])
        .await;
    assert!(
        dup.is_err(),
        "update into an existing partial-null key must violate"
    );

    // Backfill: building a unique index over existing duplicate partial-null
    // rows must fail under Oracle policy.
    let (_engine2, mut session2) = {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE bf(a INTEGER, b INTEGER)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO bf VALUES (1, NULL)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO bf VALUES (1, NULL)", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        (engine, session)
    };
    let build = session2
        .execute("CREATE UNIQUE INDEX bf_ab ON bf(a, b)", &[])
        .await;
    assert!(
        build.is_err(),
        "backfill over duplicate partial-null keys must fail under Oracle policy"
    );
}
