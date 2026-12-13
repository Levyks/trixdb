//! D3.4 ORDER BY NULL placement: positional NULL ordering is resolved once at
//! plan time. Explicit NULLS FIRST/LAST wins in both dialects; otherwise
//! Oracle defaults to NULLs last ascending / first descending, MySQL to NULLs
//! first ascending / last descending. Direction reversal never moves NULLs.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn ints(rows: &[Vec<Value>]) -> Vec<Option<i64>> {
    rows.iter()
        .map(|row| match row[0] {
            Value::Int64(v) => Some(v),
            Value::Null => None,
            ref other => panic!("unexpected value {other:?}"),
        })
        .collect()
}

async fn fixture(engine: &Engine) {
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE obt(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    // Deliberately unsorted insertion with NULLs on both sides of the range.
    for (id, v) in [(1, 20), (2, 10), (3, 30)] {
        session
            .execute(&format!("INSERT INTO obt VALUES ({id}, {v})"), &[])
            .await
            .unwrap();
    }
    session
        .execute("INSERT INTO obt VALUES (4, NULL)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO obt VALUES (5, NULL)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
}

async fn ordered_ids(session: &mut trixdb_sql::Session, sql: &str) -> Vec<i64> {
    rows(session, sql)
        .await
        .iter()
        .map(|row| match row[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected id {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn oracle_defaults_nulls_last_ascending_first_descending() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine).await;
    let mut oracle = engine.session(SessionConfig::oracle());
    // ASC: values ascending, NULLs last. ids 2,1,3 then the two NULL rows.
    let ids = ordered_ids(&mut oracle, "SELECT id, v FROM obt ORDER BY v, id").await;
    assert_eq!(ids, vec![2, 1, 3, 4, 5]);
    // DESC: NULLs first, then values descending.
    let ids = ordered_ids(&mut oracle, "SELECT id, v FROM obt ORDER BY v DESC, id").await;
    assert_eq!(ids, vec![4, 5, 3, 1, 2]);
}

#[tokio::test]
async fn mysql_defaults_nulls_first_ascending_last_descending() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine).await;
    let mut mysql = engine.session(SessionConfig::mysql());
    // ASC: NULLs first, then values ascending.
    let ids = ordered_ids(&mut mysql, "SELECT id, v FROM obt ORDER BY v, id").await;
    assert_eq!(ids, vec![4, 5, 2, 1, 3]);
    // DESC: values descending, NULLs last.
    let ids = ordered_ids(&mut mysql, "SELECT id, v FROM obt ORDER BY v DESC, id").await;
    assert_eq!(ids, vec![3, 1, 2, 4, 5]);
}

#[tokio::test]
async fn explicit_null_placement_wins_in_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine).await;
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        let ids = ordered_ids(
            &mut session,
            "SELECT id, v FROM obt ORDER BY v NULLS FIRST, id",
        )
        .await;
        assert_eq!(ids, vec![4, 5, 2, 1, 3]);
        let ids = ordered_ids(
            &mut session,
            "SELECT id, v FROM obt ORDER BY v NULLS LAST, id",
        )
        .await;
        assert_eq!(ids, vec![2, 1, 3, 4, 5]);
        // Explicit placement is positional: DESC does not move it.
        let ids = ordered_ids(
            &mut session,
            "SELECT id, v FROM obt ORDER BY v DESC NULLS FIRST, id",
        )
        .await;
        assert_eq!(ids, vec![4, 5, 3, 1, 2]);
        let ids = ordered_ids(
            &mut session,
            "SELECT id, v FROM obt ORDER BY v DESC NULLS LAST, id",
        )
        .await;
        assert_eq!(ids, vec![3, 1, 2, 4, 5]);
    }
}

#[tokio::test]
async fn expression_keys_and_multiple_keys_follow_the_same_rule() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine).await;
    let mut oracle = engine.session(SessionConfig::oracle());
    // v+1 ordering matches v ordering; NULL+anything stays NULL.
    let ids = ordered_ids(&mut oracle, "SELECT id, v FROM obt ORDER BY v+1, id").await;
    assert_eq!(ids, vec![2, 1, 3, 4, 5]);
    // Multiple keys: second key breaks ties only after first-key placement.
    let ids = ordered_ids(
        &mut oracle,
        "SELECT id, v FROM obt ORDER BY v DESC NULLS LAST, id DESC",
    )
    .await;
    assert_eq!(ids, vec![3, 1, 2, 5, 4]);

    let mut mysql = engine.session(SessionConfig::mysql());
    let ids = ordered_ids(&mut mysql, "SELECT id, v FROM obt ORDER BY v+1, id").await;
    assert_eq!(ids, vec![4, 5, 2, 1, 3]);
}

#[tokio::test]
async fn limit_and_indexed_scans_keep_dialect_null_placement() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine).await;
    // Index on v: ordering claims must prove null placement too.
    {
        let mut setup = engine.session(SessionConfig::oracle());
        setup
            .execute("CREATE INDEX obt_v ON obt(v)", &[])
            .await
            .unwrap();
        setup.commit().await.unwrap();
    }
    for (config, first_two, first_two_desc) in [
        (SessionConfig::oracle(), vec![2, 1], vec![4, 5]),
        (SessionConfig::mysql(), vec![4, 5], vec![3, 1]),
    ] {
        let mut session = engine.session(config);
        let ids = ordered_ids(&mut session, "SELECT id, v FROM obt ORDER BY v, id LIMIT 2").await;
        assert_eq!(ids, first_two);
        let ids = ordered_ids(
            &mut session,
            "SELECT id, v FROM obt ORDER BY v DESC, id LIMIT 2",
        )
        .await;
        assert_eq!(ids, first_two_desc);
    }
}

#[tokio::test]
async fn null_ordering_applies_before_direction_for_non_null_pairs() {
    let engine = Engine::in_memory().unwrap();
    // A column whose values include NULL ordering edge cases under reverse:
    // reversing must not turn into NULL-first for Oracle ASC.
    fixture(&engine).await;
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT v FROM obt ORDER BY v ASC, id").await;
    assert_eq!(
        ints(&result),
        vec![Some(10), Some(20), Some(30), None, None]
    );
    let result = rows(&mut oracle, "SELECT v FROM obt ORDER BY v DESC, id").await;
    assert_eq!(
        ints(&result),
        vec![None, None, Some(30), Some(20), Some(10)]
    );
}
