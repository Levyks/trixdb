//! Q1 plan-equivalence hard assertions.
//!
//! Converted from `review/review_cases.rs` reproductions: implicit joins must
//! return correct rows under every execution strategy — native, forced full
//! decode, generic-only — on both backends. Values, bag multiplicity and
//! column labels are compared exactly.
#![cfg(feature = "test-support")]

mod support;

use support::rows;
use trixdb_core::Value;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, SessionConfig};
use trixdb_storage::Storage;

fn decode_modes() -> Vec<(&'static str, PlanControls)> {
    vec![
        ("native", PlanControls::default()),
        (
            "full_decode",
            PlanControls {
                full_decode: true,
                ..PlanControls::default()
            },
        ),
        (
            "generic",
            PlanControls {
                generic_only: true,
                ..PlanControls::default()
            },
        ),
    ]
}

async fn fresh_engine() -> Engine {
    Engine::new(Storage::in_memory().unwrap()).unwrap()
}

async fn seed_lr(engine: &Engine, extra: &str) {
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, x INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, y INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (1,10)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO rgt VALUES (1,11)", &[])
        .await
        .unwrap();
    if !extra.is_empty() {
        s.execute(extra, &[]).await.unwrap();
    }
    s.commit().await.unwrap();
}

/// Run `sql` in every decode mode against a fresh clone of the same logical
/// fixture and assert every mode returns exactly `expected`.
async fn assert_modes(engine: &Engine, sql: &str, expected: Vec<Vec<Value>>) {
    for (name, controls) in decode_modes() {
        let mut session = engine.session(SessionConfig::oracle());
        session.set_plan_controls(controls);
        let result = session
            .execute(sql, &[])
            .await
            .unwrap_or_else(|error| panic!("mode {name}: {sql} failed: {error}"));
        let got = rows(result).await;
        assert_eq!(got, expected, "mode {name}: wrong result for {sql}");
    }
}

#[tokio::test]
async fn using_natural_on_joins_produce_identical_rows() {
    let engine = fresh_engine().await;
    seed_lr(&engine, "").await;
    let expected = vec![vec![Value::Int64(10), Value::Int64(11)]];
    assert_modes(
        &engine,
        "SELECT x,y FROM lft JOIN rgt USING(k)",
        expected.clone(),
    )
    .await;
    assert_modes(
        &engine,
        "SELECT x,y FROM lft NATURAL JOIN rgt",
        expected.clone(),
    )
    .await;
    assert_modes(
        &engine,
        "SELECT x,y FROM lft JOIN rgt ON lft.k=rgt.k",
        expected,
    )
    .await;
}

#[tokio::test]
async fn using_inner_wildcard_exposes_common_key_once() {
    let engine = fresh_engine().await;
    seed_lr(&engine, "").await;
    let result = {
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("SELECT * FROM lft JOIN rgt USING(k)", &[])
            .await
            .unwrap()
    };
    let got = rows(result).await;
    assert_eq!(
        got,
        vec![vec![Value::Int64(1), Value::Int64(10), Value::Int64(11)]],
        "inner USING wildcard must show the common key exactly once"
    );
}

#[tokio::test]
async fn using_repeated_keys_preserve_bag_multiplicity() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, x INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, y INTEGER)", &[])
        .await
        .unwrap();
    // Two left rows and two right rows on the same key: 2x2 = 4 pairs.
    for sql in [
        "INSERT INTO lft VALUES (1,10)",
        "INSERT INTO lft VALUES (1,20)",
        "INSERT INTO rgt VALUES (1,11)",
        "INSERT INTO rgt VALUES (1,21)",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    s.commit().await.unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let mut got = rows(
        session
            .execute("SELECT x,y FROM lft JOIN rgt USING(k)", &[])
            .await
            .unwrap(),
    )
    .await;
    got.sort_by_key(|row| format!("{row:?}"));
    assert_eq!(
        got,
        vec![
            vec![Value::Int64(10), Value::Int64(11)],
            vec![Value::Int64(10), Value::Int64(21)],
            vec![Value::Int64(20), Value::Int64(11)],
            vec![Value::Int64(20), Value::Int64(21)],
        ]
    );
}

#[tokio::test]
async fn using_null_keys_never_match() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, x INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, y INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (NULL,10)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO rgt VALUES (NULL,11)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (1,1)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO rgt VALUES (1,2)", &[])
        .await
        .unwrap();
    s.commit().await.unwrap();
    assert_modes(
        &engine,
        "SELECT x,y FROM lft JOIN rgt USING(k)",
        vec![vec![Value::Int64(1), Value::Int64(2)]],
    )
    .await;
}

#[tokio::test]
async fn natural_join_without_shared_columns_is_cross_product() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE a(p INTEGER)", &[]).await.unwrap();
    s.execute("CREATE TABLE b(q INTEGER)", &[]).await.unwrap();
    s.execute("INSERT INTO a VALUES (1)", &[]).await.unwrap();
    s.execute("INSERT INTO b VALUES (2)", &[]).await.unwrap();
    s.execute("INSERT INTO b VALUES (3)", &[]).await.unwrap();
    s.commit().await.unwrap();
    let mut got = {
        let mut session = engine.session(SessionConfig::oracle());
        rows(
            session
                .execute("SELECT p,q FROM a NATURAL JOIN b", &[])
                .await
                .unwrap(),
        )
        .await
    };
    got.sort_by_key(|row| format!("{row:?}"));
    assert_eq!(
        got,
        vec![
            vec![Value::Int64(1), Value::Int64(2)],
            vec![Value::Int64(1), Value::Int64(3)],
        ]
    );
}

#[tokio::test]
async fn using_with_empty_side_produces_no_rows() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, x INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, y INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (1,10)", &[])
        .await
        .unwrap();
    s.commit().await.unwrap();
    assert_modes(&engine, "SELECT x,y FROM lft JOIN rgt USING(k)", vec![]).await;
}

#[tokio::test]
async fn chained_using_joins_match_keys_across_three_tables() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE a(k INTEGER, av INTEGER)",
        "CREATE TABLE b(k INTEGER, bv INTEGER)",
        "CREATE TABLE c(k INTEGER, cv INTEGER)",
        "INSERT INTO a VALUES (1,10)",
        "INSERT INTO b VALUES (1,20)",
        "INSERT INTO c VALUES (1,30)",
        "INSERT INTO c VALUES (2,40)",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    s.commit().await.unwrap();
    assert_modes(
        &engine,
        "SELECT av,bv,cv FROM a JOIN b USING(k) JOIN c USING(k)",
        vec![vec![Value::Int64(10), Value::Int64(20), Value::Int64(30)]],
    )
    .await;
}

#[tokio::test]
async fn same_name_non_key_columns_both_survive_qualified() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, v INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (1,10)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO rgt VALUES (1,11)", &[])
        .await
        .unwrap();
    s.commit().await.unwrap();
    assert_modes(
        &engine,
        "SELECT lft.v, rgt.v FROM lft JOIN rgt USING(k)",
        vec![vec![Value::Int64(10), Value::Int64(11)]],
    )
    .await;
}

#[tokio::test]
async fn using_join_with_aliases_resolves_through_alias() {
    let engine = fresh_engine().await;
    seed_lr(&engine, "").await;
    assert_modes(
        &engine,
        "SELECT l.x, r.y FROM lft l JOIN rgt r USING(k)",
        vec![vec![Value::Int64(10), Value::Int64(11)]],
    )
    .await;
}

#[tokio::test]
async fn left_outer_using_keeps_unmatched_left_rows() {
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE lft(k INTEGER, x INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE rgt(k INTEGER, y INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (1,10)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO lft VALUES (2,20)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO rgt VALUES (1,11)", &[])
        .await
        .unwrap();
    s.commit().await.unwrap();
    let mut got = {
        let mut session = engine.session(SessionConfig::oracle());
        rows(
            session
                .execute("SELECT x,y FROM lft LEFT JOIN rgt USING(k)", &[])
                .await
                .unwrap(),
        )
        .await
    };
    got.sort_by_key(|row| format!("{row:?}"));
    assert_eq!(
        got,
        vec![
            vec![Value::Int64(10), Value::Int64(11)],
            vec![Value::Int64(20), Value::Null],
        ]
    );
}

#[tokio::test]
async fn self_equality_join_pair_count_matches_review() {
    // From review_cases: z(v) with rows (1),(1) joined on v=v yields COUNT 4?
    // The review observed [[Int64(2)]] for rows (1),(2) — only equal keys pair.
    let engine = fresh_engine().await;
    let mut s = engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE z(v INTEGER)", &[]).await.unwrap();
    s.execute("INSERT INTO z VALUES (1)", &[]).await.unwrap();
    s.execute("INSERT INTO z VALUES (2)", &[]).await.unwrap();
    s.commit().await.unwrap();
    assert_modes(
        &engine,
        "SELECT COUNT(*) FROM z a JOIN z b ON a.v=b.v",
        vec![vec![Value::Int64(2)]],
    )
    .await;
}

#[tokio::test]
async fn file_backend_implicit_joins_agree_with_memory() {
    let dir = tempfile::tempdir().unwrap();
    let engine =
        Engine::open_with_options(dir.path().join("db"), trixdb_sql::EngineOptions::default())
            .unwrap();
    let _keep = dir;
    seed_lr(&engine, "").await;
    let expected = vec![vec![Value::Int64(10), Value::Int64(11)]];
    assert_modes(
        &engine,
        "SELECT x,y FROM lft JOIN rgt USING(k)",
        expected.clone(),
    )
    .await;
    assert_modes(&engine, "SELECT x,y FROM lft NATURAL JOIN rgt", expected).await;
}
