//! K3.6 consistency matrix: every constraint scenario verifies the exact
//! error category, the row set, and a clean physical consistency report —
//! not just visible results.

#![cfg(feature = "test-support")]

use trixdb_core::{DbError, Value};
use trixdb_sql::consistency::check_table_consistency;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

async fn ids(session: &mut trixdb_sql::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("not rows: {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(match row.values[0] {
            Value::Int64(v) => v,
            ref other => panic!("{other:?}"),
        });
    }
    out
}

fn assert_consistent(engine: &Engine, table_name: &str) {
    let catalog = engine.catalog();
    let table = catalog.table("DEFAULT", table_name).expect("table exists");
    let mut partitions = catalog.partitions(table.id);
    if partitions.is_empty() {
        partitions = vec![trixdb_core::PartitionMeta {
            id: 0,
            name: "P0".to_string(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }];
    }
    let txn = engine.storage().begin().expect("read txn");
    let report = check_table_consistency(&txn, &table, &partitions).expect("checker runs");
    assert!(
        report.is_consistent(),
        "{table_name} consistency violations: {}",
        report.summary()
    );
}

#[tokio::test]
async fn composite_null_permutations_are_consistent() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE cn (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX cn_ab ON cn(a, b)", &[])
        .await
        .unwrap();
    // Oracle policy: all-NULL keys are exempt; partially NULL composites
    // conflict on equal remaining values.
    for (id, a, b) in [
        (1, Some(1), None),
        (2, None, Some(1)),
        (3, None, None),
        (4, None, None),
        (5, Some(1), Some(2)),
    ] {
        let a = a.map_or("NULL".to_string(), |v| v.to_string());
        let b = b.map_or("NULL".to_string(), |v| v.to_string());
        session
            .execute(&format!("INSERT INTO cn VALUES ({id}, {a}, {b})"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    // (1, NULL) again: same remaining values as id 1 — violation.
    let dup = session
        .execute("INSERT INTO cn VALUES (6, 1, NULL)", &[])
        .await;
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "partially-null composite repeat must violate: {dup:?}"
    );
    // (NULL, 1) again: same remaining values as id 2 — violation.
    let dup = session
        .execute("INSERT INTO cn VALUES (7, NULL, 1)", &[])
        .await;
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "partially-null composite repeat must violate: {dup:?}"
    );
    // Third all-NULL row: exempt.
    session
        .execute("INSERT INTO cn VALUES (8, NULL, NULL)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM cn ORDER BY id").await,
        vec![1, 2, 3, 4, 5, 8]
    );
    assert_consistent(&engine, "CN");
}

#[tokio::test]
async fn repeated_pk_values_across_partitions_are_rejected() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE rp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, u INTEGER UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).await.unwrap();
    session
        .execute(
            "INSERT INTO rp VALUES (1, TIMESTAMP '2024-01-15 00:00:00', 10)",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    // Same PK in a different partition: violation, exact category.
    let dup = session
        .execute(
            "INSERT INTO rp VALUES (1, TIMESTAMP '2024-02-15 00:00:00', 20)",
            &[],
        )
        .await;
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "cross-partition PK repeat must violate: {dup:?}"
    );
    // Same unique value in a different partition: violation through the
    // global guard.
    let dup = session
        .execute(
            "INSERT INTO rp VALUES (2, TIMESTAMP '2024-02-15 00:00:00', 10)",
            &[],
        )
        .await;
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "cross-partition unique repeat must violate: {dup:?}"
    );
    session.rollback().await.ok();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM rp ORDER BY id").await,
        vec![1]
    );
    assert_consistent(&engine, "RP");
}

#[tokio::test]
async fn duplicate_inside_one_multirow_insert_is_atomic() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE dm (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    let result = session
        .execute(
            "INSERT INTO dm SELECT 1, 10 FROM DUAL UNION ALL SELECT 2, 10 FROM DUAL",
            &[],
        )
        .await;
    assert!(
        result.is_err(),
        "duplicate unique value inside one insert must fail"
    );
    session.rollback().await.ok();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert!(
        ids(&mut fresh, "SELECT id FROM dm ORDER BY id")
            .await
            .is_empty(),
        "atomic statement: no partial rows survive"
    );
    assert_consistent(&engine, "DM");
}

#[tokio::test]
async fn update_collision_category_and_consistency() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE uc (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO uc VALUES (1, 10)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO uc VALUES (2, 20)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let collision = session
        .execute("UPDATE uc SET u = 10 WHERE id = 2", &[])
        .await;
    assert!(
        matches!(collision, Err(DbError::UniqueViolation(_))),
        "update collision must be a unique violation: {collision:?}"
    );
    // Statement atomicity: the update attempt leaves no residue.
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM uc ORDER BY id").await,
        vec![1, 2]
    );
    assert_consistent(&engine, "UC");
}

#[tokio::test]
async fn savepoint_rollback_restores_guard_state_exactly() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE sp (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO sp VALUES (1, 10)", &[])
        .await
        .unwrap();
    session.execute("SAVEPOINT before_dup", &[]).await.unwrap();
    session
        .execute("INSERT INTO sp VALUES (2, 20)", &[])
        .await
        .unwrap();
    session
        .execute("ROLLBACK TO SAVEPOINT before_dup", &[])
        .await
        .unwrap();
    // The rolled-back row's guard is retired: reusing the value succeeds.
    session
        .execute("INSERT INTO sp VALUES (3, 20)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM sp ORDER BY id").await,
        vec![1, 3]
    );
    assert_consistent(&engine, "SP");
}

#[tokio::test]
async fn simultaneous_same_guard_commits_have_exactly_one_winner() {
    let engine = engine();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE sg (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let mut outcomes = Vec::new();
    let mut tasks = Vec::new();
    for worker in 0..4u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            // A loser may already fail at INSERT time (the winner's guard is
            // visible committed) or at commit time — both are the same
            // logical loss.
            if session
                .execute(
                    "INSERT INTO sg VALUES (:1, 42)",
                    &[Value::Int64((worker + 1).into())],
                )
                .await
                .is_err()
            {
                session.rollback().await.ok();
                return false;
            }
            session.commit().await.is_ok()
        }));
    }
    for task in tasks {
        outcomes.push(task.await.unwrap());
    }
    // Exactly one writer of value 42 may commit.
    assert_eq!(
        outcomes.iter().filter(|ok| **ok).count(),
        1,
        "exactly one same-guard writer may win: {outcomes:?}"
    );
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM sg ORDER BY id").await.len(),
        1
    );
    assert_consistent(&engine, "SG");
}

#[tokio::test]
async fn drop_and_recreate_index_rebuilds_guards_exactly() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE drc (id INTEGER PRIMARY KEY, u INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO drc VALUES (1, 10)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX drc_u ON drc(u)", &[])
        .await
        .unwrap();
    session.execute("DROP INDEX drc_u", &[]).await.unwrap();
    // With the index gone the value is insertable; recreating must then fail
    // on the duplicate or the insert must have been sequenced before —
    // here the insert happens first, so the rebuild must fail atomically.
    session
        .execute("INSERT INTO drc VALUES (2, 10)", &[])
        .await
        .unwrap();
    let rebuild = session
        .execute("CREATE UNIQUE INDEX drc_u ON drc(u)", &[])
        .await;
    assert!(
        rebuild.is_err(),
        "rebuild over duplicates must fail: {rebuild:?}"
    );
    // Failed build publishes nothing: duplicate values remain insertable.
    session
        .execute("INSERT INTO drc VALUES (3, 10)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_consistent(&engine, "DRC");
}

#[tokio::test]
async fn hidden_ids_and_guard_lifecycle_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE hid (u INTEGER UNIQUE, v VARCHAR2(20))", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO hid VALUES (10, 'a')", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO hid VALUES (20, 'b')", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        session
            .execute("DELETE FROM hid WHERE u = 20", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        drop(engine);
    }
    for _reopen in 0..2 {
        let engine = Engine::open(&path).unwrap();
        assert_consistent(&engine, "HID");
        // Retired guard reuse works after reopen.
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("INSERT INTO hid VALUES (20, 'c')", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        assert_consistent(&engine, "HID");
        // Retire the guard again so the next reopen re-verifies reclaim.
        session
            .execute("DELETE FROM hid WHERE u = 20", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        assert_consistent(&engine, "HID");
        drop(engine);
    }
}
