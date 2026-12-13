use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn count(session: &mut trixdb_sql::Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("rows")
    };
    let row = rows.next_row().unwrap().unwrap();
    match row.values[0] {
        Value::Int64(v) => v,
        ref other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_disjoint_primary_key_inserts_do_not_conflict() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute("CREATE TABLE cdi (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            for n in 0..10u32 {
                let id = worker * 10 + n;
                session
                    .execute(
                        "INSERT INTO cdi VALUES (:1, :2)",
                        &[Value::Int64(id.into()), Value::Int64(n.into())],
                    )
                    .await
                    .unwrap();
                session.commit().await.unwrap();
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cdi").await, 80);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_primary_key_has_one_winner() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute("CREATE TABLE csi (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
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
                .await
                .is_err()
            {
                return false;
            }
            session.commit().await.is_ok()
        }));
    }
    let mut successes = 0;
    for task in tasks {
        successes += usize::from(task.await.unwrap());
    }
    assert_eq!(successes, 1);
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM csi").await, 1);
}

#[tokio::test]
async fn sequence_allocation_is_not_rolled_back() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE SEQUENCE sr", &[]).await.unwrap();
    session
        .execute("CREATE TABLE st (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO st VALUES (sr.NEXTVAL)", &[])
        .await
        .unwrap();
    session.rollback().await.unwrap();
    let Outcome::Rows(mut rows) = session
        .execute("SELECT sr.NEXTVAL FROM DUAL", &[])
        .await
        .unwrap().outcome
    else {
        panic!("rows")
    };
    assert_eq!(rows.next_row().unwrap().unwrap().values[0], Value::Int64(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_unique_secondary_value_has_one_winner() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup
        .execute(
            "CREATE TABLE cu (id INTEGER PRIMARY KEY, email VARCHAR2(50) UNIQUE)",
            &[],
        )
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            // As with primary-key races, a loser may fail either at statement
            // execution or commit validation depending on timing.
            if session
                .execute(
                    "INSERT INTO cu VALUES (:1, 'same')",
                    &[Value::Int64(worker.into())],
                )
                .await
                .is_err()
            {
                return false;
            }
            session.commit().await.is_ok()
        }));
    }
    let mut successes = 0;
    for task in tasks {
        successes += usize::from(task.await.unwrap());
    }
    assert_eq!(successes, 1, "unique index race allowed duplicate commits");
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cu").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_interval_partition_creation_is_serialized() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    setup.execute(
        "CREATE TABLE cip (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).await.unwrap();
    let mut tasks = Vec::new();
    for worker in 0..8u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    "INSERT INTO cip VALUES (:1, TIMESTAMP '2024-01-15 00:00:00')",
                    &[Value::Int64(worker.into())],
                )
                .await
                .unwrap();
            session.commit().await.unwrap();
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(count(&mut setup, "SELECT COUNT(*) FROM cip").await, 8);
    assert_eq!(
        count(
            &mut setup,
            "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME='CIP'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn retention_releases_unique_guards_from_dropped_partition() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute(
        "CREATE TABLE ru (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    ).await.unwrap();
    session
        .execute(
            "INSERT INTO ru VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(engine.run_retention_now().await.unwrap(), 1);
    session
        .execute(
            "INSERT INTO ru VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'x')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM ru").await, 1);
}

#[tokio::test]
async fn dropping_unique_index_releases_value_guards() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE du (id INTEGER PRIMARY KEY, email VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO du VALUES (1, 'x')", &[])
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX du_email ON du(email)", &[])
        .await
        .unwrap();
    assert!(
        session
            .execute("INSERT INTO du VALUES (2, 'x')", &[])
            .await
            .is_err()
    );
    session.rollback().await.unwrap();
    session.execute("DROP INDEX du_email", &[]).await.unwrap();
    session
        .execute("INSERT INTO du VALUES (2, 'x')", &[])
        .await
        .unwrap();
    assert_eq!(count(&mut session, "SELECT COUNT(*) FROM du").await, 2);
}
