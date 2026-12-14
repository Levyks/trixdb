//! K3.4 unique-index build workspace tests: exact guard-byte hash set,
//! bounded workspace with explicit failure, atomic publish-or-discard.

use trixdb_core::Value;
use trixdb_sql::config::EngineOptions;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::test]
async fn unique_build_budget_exceeded_fails_without_publishing() {
    let engine = Engine::in_memory_with_options(EngineOptions {
        unique_build_budget: 2,
        ..EngineOptions::default()
    })
    .unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ub(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    for n in 1..=5 {
        session
            .execute(&format!("INSERT INTO ub VALUES ({n}, {n}0)"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    let build = session
        .execute("CREATE UNIQUE INDEX ub_v ON ub(v)", &[])
        .await;
    let error = build.expect_err("exceeding the budget must fail the build");
    assert!(
        error.to_string().contains("workspace budget"),
        "expected explicit resource error, got: {error}"
    );
    session.rollback().await.unwrap();
    // Nothing was published: the index does not exist and inserts are
    // unconstrained by it.
    let count = {
        let result = session
            .execute(
                "SELECT COUNT(*) FROM USER_INDEXES WHERE TABLE_NAME = 'UB' AND INDEX_NAME = 'UB_V'",
                &[],
            )
            .await
            .unwrap();
        let trixdb_sql::Outcome::Rows(mut rows) = result.outcome else {
            panic!("expected rows");
        };
        rows.next_row().unwrap().unwrap().values[0].clone()
    };
    assert_eq!(count, Value::Int64(0), "failed build must publish nothing");
}

#[tokio::test]
async fn unique_build_within_budget_succeeds_and_enforces() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ub2(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    for n in 1..=50 {
        session
            .execute(&format!("INSERT INTO ub2 VALUES ({n}, {n}0)"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    session
        .execute("CREATE UNIQUE INDEX ub2_v ON ub2(v)", &[])
        .await
        .expect("small build within the default budget succeeds");
    session.commit().await.unwrap();
    let dup = session
        .execute("INSERT INTO ub2 VALUES (99, 100)", &[])
        .await;
    assert!(dup.is_err(), "built index must enforce uniqueness");
}

#[tokio::test]
async fn nonunique_build_tracks_nothing_and_allows_duplicates() {
    let engine = Engine::in_memory_with_options(EngineOptions {
        // Even a zero budget must not affect nonunique builds: they track no
        // duplicate-detection workspace at all.
        unique_build_budget: 0,
        ..EngineOptions::default()
    })
    .unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ub3(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    for n in 1..=10 {
        session
            .execute(&format!("INSERT INTO ub3 VALUES ({n}, 7)"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    session
        .execute("CREATE INDEX ub3_v ON ub3(v)", &[])
        .await
        .expect("nonunique build with duplicates and zero budget must succeed");
    session.commit().await.unwrap();
}
