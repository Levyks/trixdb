//! P2 text cache behavior: bounded LRU eviction keeps correctness, and
//! oversized statements bypass caching without failing.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

#[tokio::test]
async fn eviction_beyond_capacity_stays_correct() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO items (id, v) VALUES (1, 42)", &[])
        .await
        .unwrap();
    // 200 distinct statements â€” well past the 128-entry limit â€” interleaved
    // with repeats of the first one. Correctness must not depend on
    // residency.
    for round in 0..200 {
        let sql = format!("SELECT v FROM items WHERE id = 1 AND v + {round} >= 0");
        let result = session.execute(&sql, &[]).await.unwrap();
        let Outcome::Rows(mut rows) = result.outcome else {
            panic!()
        };
        assert_eq!(
            rows.next_row().unwrap().unwrap().values[0],
            Value::Int64(42)
        );
        if round % 37 == 0 {
            let again = session
                .execute("SELECT v FROM items WHERE id = 1", &[])
                .await
                .unwrap();
            let Outcome::Rows(mut rows) = again.outcome else {
                panic!()
            };
            assert_eq!(
                rows.next_row().unwrap().unwrap().values[0],
                Value::Int64(42)
            );
        }
    }
}

#[tokio::test]
async fn oversized_statements_bypass_cache() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO items (id, v) VALUES (1, 42)", &[])
        .await
        .unwrap();
    // A statement larger than the 2 MiB byte budget must still parse and
    // execute â€” it simply is not cached.
    // A giant block comment inflates the text past the byte budget without
    // parser recursion.
    let mut sql = String::from("SELECT v FROM items WHERE id = 1 /* ");
    sql.push_str(&"x".repeat(3 * 1024 * 1024));
    sql.push_str(" */");
    assert!(sql.len() > 2 * 1024 * 1024);
    let result = session.execute(&sql, &[]).await.unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!()
    };
    assert_eq!(
        rows.next_row().unwrap().unwrap().values[0],
        Value::Int64(42)
    );
}

#[tokio::test]
async fn generation_invalidation_recompiles() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    let sql = "SELECT v FROM items WHERE id = 1";
    // Warm the cache, then advance the generation with unrelated DDL and run
    // the same text again â€” execution must observe the current catalog.
    session.execute(sql, &[]).await.unwrap();
    session
        .execute("CREATE TABLE other_objects (id NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    let result = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 0);
}
