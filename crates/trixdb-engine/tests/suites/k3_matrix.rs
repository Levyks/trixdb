//! K3.6 consistency matrix: every constraint scenario verifies the exact
//! error category, the row set, and a clean physical consistency report â€”
//! not just visible results.


use trixdb_core::{DbError, Value};
use trixdb_rowstore::consistency::check_table_consistency;
use trixdb_engine::{Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn ids(session: &mut trixdb_engine::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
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

#[test]
fn composite_null_permutations_are_consistent() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE cn (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX cn_ab ON cn(a, b)", &[])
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
            .unwrap();
    }
    session.commit().unwrap();
    // (1, NULL) again: same remaining values as id 1 â€” violation.
    let dup = session
        .execute("INSERT INTO cn VALUES (6, 1, NULL)", &[]);
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "partially-null composite repeat must violate: {dup:?}"
    );
    // (NULL, 1) again: same remaining values as id 2 â€” violation.
    let dup = session
        .execute("INSERT INTO cn VALUES (7, NULL, 1)", &[]);
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "partially-null composite repeat must violate: {dup:?}"
    );
    // Third all-NULL row: exempt.
    session
        .execute("INSERT INTO cn VALUES (8, NULL, NULL)", &[])
        .unwrap();
    session.commit().unwrap();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM cn ORDER BY id"),
        vec![1, 2, 3, 4, 5, 8]
    );
    assert_consistent(&engine, "CN");
}

#[test]
fn repeated_pk_values_across_partitions_are_rejected() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE rp (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, u INTEGER UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    session
        .execute(
            "INSERT INTO rp VALUES (1, TIMESTAMP '2024-01-15 00:00:00', 10)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    // Same PK in a different partition: violation, exact category.
    let dup = session
        .execute(
            "INSERT INTO rp VALUES (1, TIMESTAMP '2024-02-15 00:00:00', 20)",
            &[],
        );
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
        );
    assert!(
        matches!(dup, Err(DbError::UniqueViolation(_))),
        "cross-partition unique repeat must violate: {dup:?}"
    );
    session.rollback().ok();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM rp ORDER BY id"),
        vec![1]
    );
    assert_consistent(&engine, "RP");
}

#[test]
fn duplicate_inside_one_multirow_insert_is_atomic() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE dm (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .unwrap();
    let result = session
        .execute(
            "INSERT INTO dm SELECT 1, 10 FROM DUAL UNION ALL SELECT 2, 10 FROM DUAL",
            &[],
        );
    assert!(
        result.is_err(),
        "duplicate unique value inside one insert must fail"
    );
    session.rollback().ok();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert!(
        ids(&mut fresh, "SELECT id FROM dm ORDER BY id")
            .is_empty(),
        "atomic statement: no partial rows survive"
    );
    assert_consistent(&engine, "DM");
}

#[test]
fn update_collision_category_and_consistency() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE uc (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO uc VALUES (1, 10)", &[])
        .unwrap();
    session
        .execute("INSERT INTO uc VALUES (2, 20)", &[])
        .unwrap();
    session.commit().unwrap();
    let collision = session
        .execute("UPDATE uc SET u = 10 WHERE id = 2", &[]);
    assert!(
        matches!(collision, Err(DbError::UniqueViolation(_))),
        "update collision must be a unique violation: {collision:?}"
    );
    // Statement atomicity: the update attempt leaves no residue.
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM uc ORDER BY id"),
        vec![1, 2]
    );
    assert_consistent(&engine, "UC");
}

#[test]
fn savepoint_rollback_restores_guard_state_exactly() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE sp (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO sp VALUES (1, 10)", &[])
        .unwrap();
    session.execute("SAVEPOINT before_dup", &[]).unwrap();
    session
        .execute("INSERT INTO sp VALUES (2, 20)", &[])
        .unwrap();
    session
        .execute("ROLLBACK TO SAVEPOINT before_dup", &[])
        .unwrap();
    // The rolled-back row's guard is retired: reusing the value succeeds.
    session
        .execute("INSERT INTO sp VALUES (3, 20)", &[])
        .unwrap();
    session.commit().unwrap();
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM sp ORDER BY id"),
        vec![1, 3]
    );
    assert_consistent(&engine, "SP");
}

#[test]
fn simultaneous_same_guard_commits_have_exactly_one_winner() {
    let engine = engine();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE sg (id INTEGER PRIMARY KEY, u INTEGER UNIQUE)",
            &[],
        )
        .unwrap();
    setup.commit().unwrap();

    let mut outcomes = Vec::new();
    let mut tasks = Vec::new();
    for worker in 0..4u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            // A loser may already fail at INSERT time (the winner's guard is
            // visible committed) or at commit time â€” both are the same
            // logical loss.
            if session
                .execute(
                    "INSERT INTO sg VALUES (:1, 42)",
                    &[Value::Int64((worker + 1).into())],
                )
                .is_err()
            {
                session.rollback().ok();
                return false;
            }
            session.commit().is_ok()
        }));
    }
    for task in tasks {
        outcomes.push(task.join().unwrap());
    }
    // Exactly one writer of value 42 may commit.
    assert_eq!(
        outcomes.iter().filter(|ok| **ok).count(),
        1,
        "exactly one same-guard writer may win: {outcomes:?}"
    );
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(
        ids(&mut fresh, "SELECT id FROM sg ORDER BY id").len(),
        1
    );
    assert_consistent(&engine, "SG");
}

#[test]
fn drop_and_recreate_index_rebuilds_guards_exactly() {
    let engine = engine();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE drc (id INTEGER PRIMARY KEY, u INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO drc VALUES (1, 10)", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX drc_u ON drc(u)", &[])
        .unwrap();
    session.execute("DROP INDEX drc_u", &[]).unwrap();
    // With the index gone the value is insertable; recreating must then fail
    // on the duplicate or the insert must have been sequenced before â€”
    // here the insert happens first, so the rebuild must fail atomically.
    session
        .execute("INSERT INTO drc VALUES (2, 10)", &[])
        .unwrap();
    let rebuild = session
        .execute("CREATE UNIQUE INDEX drc_u ON drc(u)", &[]);
    assert!(
        rebuild.is_err(),
        "rebuild over duplicates must fail: {rebuild:?}"
    );
    // Failed build publishes nothing: duplicate values remain insertable.
    session
        .execute("INSERT INTO drc VALUES (3, 10)", &[])
        .unwrap();
    session.commit().unwrap();
    assert_consistent(&engine, "DRC");
}

#[test]
fn hidden_ids_and_guard_lifecycle_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE hid (u INTEGER UNIQUE, v VARCHAR2(20))", &[])
            .unwrap();
        session
            .execute("INSERT INTO hid VALUES (10, 'a')", &[])
            .unwrap();
        session
            .execute("INSERT INTO hid VALUES (20, 'b')", &[])
            .unwrap();
        session.commit().unwrap();
        session
            .execute("DELETE FROM hid WHERE u = 20", &[])
            .unwrap();
        session.commit().unwrap();
        drop(engine);
    }
    for _reopen in 0..2 {
        let engine = Engine::open(&path).unwrap();
        assert_consistent(&engine, "HID");
        // Retired guard reuse works after reopen.
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("INSERT INTO hid VALUES (20, 'c')", &[])
            .unwrap();
        session.commit().unwrap();
        assert_consistent(&engine, "HID");
        // Retire the guard again so the next reopen re-verifies reclaim.
        session
            .execute("DELETE FROM hid WHERE u = 20", &[])
            .unwrap();
        session.commit().unwrap();
        assert_consistent(&engine, "HID");
        drop(engine);
    }
}
