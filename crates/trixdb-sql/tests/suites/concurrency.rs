#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn count(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("rows")
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("{other:?}"),
    }
}

#[test]
fn concurrent_disjoint_primary_key_inserts_do_not_conflict() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute("CREATE TABLE cdi (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            for n in 0..10u32 {
                let id = worker * 10 + n;
                session
                    .execute(
                        "INSERT INTO cdi VALUES (:1, :2)",
                        &[Value::Int64(id.into()), Value::Int64(n.into())],
                    )
                    .unwrap();
                session.commit().unwrap();
            }
        }));
    }
    for task in tasks {
        task.join().unwrap();
    }
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cdi"), 80);
}

#[test]
fn concurrent_same_primary_key_has_one_winner() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute("CREATE TABLE csi (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            // Depending on scheduler interleaving, the losing transaction can
            // either see the winner at statement execution time (a legitimate
            // unique violation) or lose OCC validation at commit. Both count
            // as losing the race; only a fully committed insert is a winner.
            if session
                .execute(
                    "INSERT INTO csi VALUES (1, :1)",
                    &[Value::Int64(worker.into())],
                )
                .is_err()
            {
                return false;
            }
            session.commit().is_ok()
        }));
    }
    let mut successes = 0;
    for task in tasks {
        successes += usize::from(task.join().unwrap());
    }
    assert_eq!(successes, 1);
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM csi"), 1);
}

#[test]
fn sequence_allocation_is_not_rolled_back() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE SEQUENCE sr", &[]).unwrap();
    session
        .execute("CREATE TABLE st (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO st VALUES (sr.NEXTVAL)", &[])
        .unwrap();
    session.rollback().unwrap();
    let Outcome::Rows(mut rows) = session
        .execute("SELECT sr.NEXTVAL FROM DUAL", &[])
        .unwrap()
        .outcome
    else {
        panic!("rows")
    };
    assert_eq!(rows.next_row().unwrap().unwrap().values[0], Value::Int64(2));
}

#[test]
fn concurrent_same_unique_secondary_value_has_one_winner() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE cu (id INTEGER PRIMARY KEY, email VARCHAR2(50) UNIQUE)",
            &[],
        )
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            // As with primary-key races, a loser may fail either at statement
            // execution or commit validation depending on timing.
            if session
                .execute(
                    "INSERT INTO cu VALUES (:1, 'same')",
                    &[Value::Int64(worker.into())],
                )
                .is_err()
            {
                return false;
            }
            session.commit().is_ok()
        }));
    }
    let mut successes = 0;
    for task in tasks {
        successes += usize::from(task.join().unwrap());
    }
    assert_eq!(successes, 1, "unique index race allowed duplicate commits");
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cu"), 1);
}

#[test]
fn concurrent_interval_partition_creation_is_serialized() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup.execute(
        "CREATE TABLE cip (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    "INSERT INTO cip VALUES (:1, TIMESTAMP '2024-01-15 00:00:00')",
                    &[Value::Int64(worker.into())],
                )
                .unwrap();
            session.commit().unwrap();
        }));
    }
    for task in tasks {
        task.join().unwrap();
    }
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cip"), 8);
    assert_eq!(
        count(
            &mut setup,
            "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME='CIP'"
        ),
        1
    );
}

#[test]
fn retention_releases_unique_guards_from_dropped_partition() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE ru (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).unwrap();
    session
        .execute(
            "INSERT INTO ru VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(engine.run_retention_now().unwrap(), 1);
    session
        .execute(
            "INSERT INTO ru VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'x')",
            &[],
        )
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM ru"), 1);
}

#[test]
fn dropping_unique_index_releases_value_guards() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE du (id INTEGER PRIMARY KEY, email VARCHAR2(30))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO du VALUES (1, 'x')", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX du_email ON du(email)", &[])
        .unwrap();
    assert!(
        session
            .execute("INSERT INTO du VALUES (2, 'x')", &[])
            .is_err()
    );
    session.rollback().unwrap();
    session.execute("DROP INDEX du_email", &[]).unwrap();
    session
        .execute("INSERT INTO du VALUES (2, 'x')", &[])
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM du"), 2);
}

use trixdb_sql::EngineExt as _;

#[test]
fn mysql_counter_updates_and_locking_reads_do_not_lose_increments() {
    for locking_read in [false, true] {
        let engine = Engine::in_memory().unwrap();
        let mut setup = engine.session(SessionConfig::mysql());
        setup
            .execute(
                "CREATE TABLE counter_updates (id INT PRIMARY KEY, n INT NOT NULL)",
                &[],
            )
            .unwrap();
        setup
            .execute("INSERT INTO counter_updates VALUES (1, 0)", &[])
            .unwrap();
        setup.commit().unwrap();

        let start = std::sync::Arc::new(std::sync::Barrier::new(12));
        let tasks: Vec<_> = (0..12)
            .map(|_| {
                let engine = engine.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let mut session = engine.session(SessionConfig::mysql());
                    start.wait();
                    for _ in 0..25 {
                        session.execute("START TRANSACTION", &[]).unwrap();
                        if locking_read {
                            let n = count(
                                &mut session,
                                "SELECT n FROM counter_updates WHERE id = 1 FOR UPDATE",
                            );
                            session
                                .execute(
                                    &format!(
                                        "UPDATE counter_updates SET n = {} WHERE id = 1",
                                        n + 1
                                    ),
                                    &[],
                                )
                                .unwrap();
                        } else {
                            session
                                .execute("UPDATE counter_updates SET n = n + 1 WHERE id = 1", &[])
                                .unwrap();
                        }
                        session.commit().unwrap();
                    }
                })
            })
            .collect();
        for task in tasks {
            task.join().unwrap();
        }
        assert_eq!(
            count(&mut setup, "SELECT n FROM counter_updates WHERE id = 1"),
            300
        );
    }
}
