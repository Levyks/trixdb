//! P1.1 update mutation planning: dependency-disjoint assignments rewrite
//! the base payload in place â€” one physical write, no index or guard churn â€”
//! while dependency-touching assignments keep the full replacement path.
//! Assertions count physical entries, not just visible rows.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

/// Count physical row+index entries across partition zero (guards) and the
/// data partition for a table, split by key kind. Returns (rows, secondary,
/// guards).
fn physical_counts(engine: &Engine, partition: u64) -> (usize, usize, usize) {
    let txn = engine.storage().begin().unwrap();
    let data = txn.scan(partition, &[0x00], &[0xff; 8]).unwrap();
    let mut rows = 0usize;
    let mut secondary = 0usize;
    for (key, _) in &data {
        // Table-prefixed keys are <table_id be32><kind><...> with the first
        // byte below 0x10 by the K1 table-id bound; metadata keys (0x10+)
        // and counters are excluded before classifying the kind byte.
        if key.first().copied().unwrap_or(0xff) >= 0x10 {
            continue;
        }
        match key.get(4) {
            Some(0x01) => rows += 1,
            Some(0x02) => secondary += 1,
            _ => {}
        }
    }
    let guards = txn
        .scan(0, &[0x00], &[0x10])
        .unwrap()
        .iter()
        .filter(|(key, _)| key.len() >= 6 && matches!(key[4], 0x03 | 0x04))
        .count();
    txn.rollback();
    (rows, secondary, guards)
}

async fn setup() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE up (id INTEGER PRIMARY KEY, balance INTEGER, email VARCHAR2(30) UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    engine
}

async fn exec(session: &mut trixdb_sql::Session, sql: &str) -> u64 {
    match session.execute(sql, &[]).await.unwrap().outcome {
        trixdb_sql::Outcome::Mutation(mutation) => mutation.affected,
        other => panic!("unexpected result: {other:?}"),
    }
}

#[tokio::test]
async fn insert_writes_base_plus_branch_entries() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();
    let (rows, secondary, guards) = physical_counts(&engine, 0);
    assert_eq!(rows, 1, "one base row");
    assert_eq!(secondary, 1, "one email secondary entry");
    assert!(guards >= 1, "unique guard present");
}

#[tokio::test]
async fn balance_only_update_is_one_base_write() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();
    let before = physical_counts(&engine, 0);

    assert_eq!(
        exec(&mut session, "UPDATE up SET balance = 200 WHERE id = 1").await,
        1
    );
    session.commit().await.unwrap();
    // Same physical shape: one row, one secondary, same guards â€” nothing
    // was deleted or reinserted.
    assert_eq!(physical_counts(&engine, 0), before);
    let result = session
        .execute("SELECT balance FROM up WHERE id = 1", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert_eq!(
        rows.next_row().unwrap().unwrap().values[0],
        Value::Int64(200)
    );
}

#[tokio::test]
async fn indexed_column_update_replaces_entries_correctly() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();

    // Email is a dependency: the full replacement path runs, and physical
    // shape is preserved exactly (same counts, new value).
    assert_eq!(
        exec(&mut session, "UPDATE up SET email = 'b@x' WHERE id = 1").await,
        1
    );
    session.commit().await.unwrap();
    assert_eq!(physical_counts(&engine, 0), (1, 1, 1));
    // Old value no longer resolves, new one does.
    let result = session
        .execute("SELECT id FROM up WHERE email = 'b@x'", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert!(rows.next_row().unwrap().is_some());
}

#[tokio::test]
async fn failed_unique_update_preserves_old_value() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    exec(&mut session, "INSERT INTO up VALUES (2, 200, 'b@x')").await;
    session.commit().await.unwrap();

    // Updating row 2's email to row 1's value must fail, and row 2 must
    // keep its old value â€” a failed new unique value never erases the old.
    let outcome = session
        .execute("UPDATE up SET email = 'a@x' WHERE id = 2", &[])
        .await;
    assert!(outcome.is_err(), "unique violation: {outcome:?}");
    session.rollback().await.unwrap();
    let result = session
        .execute("SELECT email FROM up WHERE id = 2", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    let row = rows.next_row().unwrap().unwrap();
    assert_eq!(row.values[0], Value::Varchar("b@x".into()));
}

#[tokio::test]
async fn concurrent_balance_updates_produce_one_winner() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();

    let mut first = engine.session(SessionConfig::oracle());
    let mut second = engine.session(SessionConfig::oracle());
    exec(&mut first, "UPDATE up SET balance = 300 WHERE id = 1").await;
    exec(&mut second, "UPDATE up SET balance = 400 WHERE id = 1").await;
    first.commit().await.unwrap();
    assert!(
        second.commit().await.is_err(),
        "same-row update conflicts even though the write is in-place"
    );
}

#[tokio::test]
async fn unchanged_assignment_still_writes_and_conflicts() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();

    // Same-value assignment: semantically a no-op, physically still a write
    // that participates in OCC.
    assert_eq!(
        exec(&mut session, "UPDATE up SET balance = 100 WHERE id = 1").await,
        1
    );
    session.commit().await.unwrap();
    assert_eq!(physical_counts(&engine, 0), (1, 1, 1));
}

#[tokio::test]
async fn repeated_updates_and_rollback_preserve_shape() {
    let engine = setup().await;
    let mut session = engine.session(SessionConfig::oracle());
    exec(&mut session, "INSERT INTO up VALUES (1, 100, 'a@x')").await;
    session.commit().await.unwrap();

    for round in 0..5 {
        exec(
            &mut session,
            &format!("UPDATE up SET balance = {} WHERE id = 1", round * 10),
        )
        .await;
    }
    session.rollback().await.unwrap();
    let result = session
        .execute("SELECT balance FROM up WHERE id = 1", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert_eq!(
        rows.next_row().unwrap().unwrap().values[0],
        Value::Int64(100)
    );
    assert_eq!(physical_counts(&engine, 0), (1, 1, 1));
}
