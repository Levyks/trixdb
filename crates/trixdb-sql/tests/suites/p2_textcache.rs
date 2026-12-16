//! P2 text cache behavior: bounded LRU eviction keeps correctness, and
//! oversized statements bypass caching without failing.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

#[test]
fn eviction_beyond_capacity_stays_correct() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO items (id, v) VALUES (1, 42)", &[])
        .unwrap();
    // 200 distinct statements Ã¢â‚¬â€ well past the 128-entry limit Ã¢â‚¬â€ interleaved
    // with repeats of the first one. Correctness must not depend on
    // residency.
    for round in 0..200 {
        let sql = format!("SELECT v FROM items WHERE id = 1 AND v + {round} >= 0");
        let result = session.execute(&sql, &[]).unwrap();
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

#[test]
fn oversized_statements_bypass_cache() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO items (id, v) VALUES (1, 42)", &[])
        .unwrap();
    // A statement larger than the 2 MiB byte budget must still parse and
    // execute Ã¢â‚¬â€ it simply is not cached.
    // A giant block comment inflates the text past the byte budget without
    // parser recursion.
    let mut sql = String::from("SELECT v FROM items WHERE id = 1 /* ");
    sql.push_str(&"x".repeat(3 * 1024 * 1024));
    sql.push_str(" */");
    assert!(sql.len() > 2 * 1024 * 1024);
    let result = session.execute(&sql, &[]).unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!()
    };
    assert_eq!(
        rows.next_row().unwrap().unwrap().values[0],
        Value::Int64(42)
    );
}

#[test]
fn generation_invalidation_recompiles() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let sql = "SELECT v FROM items WHERE id = 1";
    // Warm the cache, then advance the generation with unrelated DDL and run
    // the same text again Ã¢â‚¬â€ execution must observe the current catalog.
    session.execute(sql, &[]).unwrap();
    session
        .execute("CREATE TABLE other_objects (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let result = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap().len(), 0);
}

#[test]
fn literal_only_point_queries_share_cached_plan_and_preserve_oracle_nulls() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, code VARCHAR2(20), v INTEGER)",
            &[],
        )
        .unwrap();
    for id in 1..=5 {
        session
            .execute(
                "INSERT INTO items (id, code, v) VALUES (:1, :2, :3)",
                &[
                    Value::Int64(id),
                    Value::Varchar(format!("K{id}")),
                    Value::Int64(id * 10),
                ],
            )
            .unwrap();
    }

    for id in 1..=5 {
        let sql = format!("SELECT code, v FROM items WHERE id = {id}");
        let mut cursor = session.query(&sql, &[]).unwrap();
        let row = cursor.next_row().unwrap().unwrap();
        assert_eq!(row.values[0], Value::Varchar(format!("K{id}")));
        assert_eq!(row.values[1], Value::Int64(id * 10));
        assert!(cursor.next_row().unwrap().is_none());
    }

    // String literal & empty-string-as-NULL under Oracle dialect.
    let mut c = session
        .query("SELECT id FROM items WHERE code = 'K3'", &[])
        .unwrap();
    assert_eq!(c.next_row().unwrap().unwrap().values[0], Value::Int64(3));
    let mut empty = session
        .query("SELECT id FROM items WHERE code = ''", &[])
        .unwrap();
    assert!(empty.next_row().unwrap().is_none());

    // Escaped quotes inside literal string.
    session
        .execute(
            "INSERT INTO items (id, code, v) VALUES (6, 'A''B', 60)",
            &[],
        )
        .unwrap();
    let mut quoted = session
        .query("SELECT id FROM items WHERE code = 'A''B'", &[])
        .unwrap();
    assert_eq!(
        quoted.next_row().unwrap().unwrap().values[0],
        Value::Int64(6)
    );
}


use trixdb_sql::EngineExt as _;
