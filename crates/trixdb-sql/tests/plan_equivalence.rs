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
        (
            "poison_decode",
            PlanControls {
                poison_decode: true,
                ..PlanControls::default()
            },
        ),
        (
            "generic_poison",
            PlanControls {
                generic_only: true,
                poison_decode: true,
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

// ---------------------------------------------------------------------------
// Q1.1 step 2: implicit-join decode dependency matrix. Every case runs under
// native (projected), full-decode, poisoned-projection and generic modes; the
// column labels and row multisets must be identical across all of them. The
// poison mode turns any omitted-slot read into a visible sentinel, so a usage
// analysis hole cannot hide behind NULL placeholders.
// ---------------------------------------------------------------------------

/// Compare full results (labels + bag of rows) across every decode mode.
async fn assert_join_case(case: &str, fixture: &str, sql: &str) {
    for backend in [support::Backend::Memory, support::Backend::File] {
        let mut expected: Option<(Vec<String>, Vec<Vec<Value>>)> = None;
        for (name, controls) in decode_modes() {
            let mut fixture_sess = support::Fixture::new(backend).await;
            if !fixture.is_empty() {
                for statement in fixture.split(';').filter(|part| !part.trim().is_empty()) {
                    fixture_sess
                        .alice
                        .execute(statement.trim(), &[])
                        .await
                        .unwrap_or_else(|error| panic!("{case}: fixture `{statement}`: {error}"));
                }
                fixture_sess.alice.commit().await.unwrap();
            }
            let mut session = fixture_sess.engine.session(SessionConfig::oracle());
            session.set_plan_controls(controls);
            let result = session
                .execute(sql, &[])
                .await
                .unwrap_or_else(|error| panic!("{case} mode {name}: {sql} failed: {error}"));
            let (schema, rows) = support::rows_and_schema(result).await;
            let labels: Vec<String> = schema.iter().map(|column| column.name.clone()).collect();
            let mut bag = rows.clone();
            bag.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
            let current = (labels, bag);
            match &expected {
                Some((expected_labels, expected_bag)) => {
                    assert_eq!(
                        &current.0, expected_labels,
                        "{case} mode {name}: column labels diverge"
                    );
                    assert_eq!(
                        &current.1, expected_bag,
                        "{case} mode {name}: row multiset diverges (poisoned read or usage hole)"
                    );
                }
                None => expected = Some(current),
            }
        }
    }
}

const LR: &str = "CREATE TABLE lft(k INTEGER, x INTEGER);
CREATE TABLE rgt(k INTEGER, y INTEGER);
INSERT INTO lft VALUES (1,10);
INSERT INTO rgt VALUES (1,11)";

#[tokio::test]
async fn using_key_not_in_projection() {
    // Filler columns force the projection mask to omit slots; the join key
    // is needed for the equality but never appears in output — the central
    // dependency the usage analysis must represent.
    assert_join_case(
        "using key absent from projection",
        "CREATE TABLE lft(k INTEGER, x INTEGER, fill_l INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER, fill_r INTEGER);
         INSERT INTO lft VALUES (1,10,100);
         INSERT INTO rgt VALUES (1,11,200)",
        "SELECT x, y FROM lft JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_with_aliases() {
    assert_join_case(
        "using with aliases",
        LR,
        "SELECT a.x AS ax, b.y AS byy FROM lft a JOIN rgt b USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_same_name_non_key_columns() {
    assert_join_case(
        "same-name non-key columns",
        "CREATE TABLE lft(k INTEGER, x INTEGER);
         CREATE TABLE rgt(k INTEGER, x INTEGER);
         INSERT INTO lft VALUES (1,10);
         INSERT INTO rgt VALUES (1,20)",
        "SELECT lft.x, rgt.x FROM lft JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_repeated_keys_multiplicity() {
    assert_join_case(
        "repeated keys",
        "CREATE TABLE lft(k INTEGER, x INTEGER, fill_l INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER, fill_r INTEGER);
         INSERT INTO lft VALUES (1,10,100);
         INSERT INTO lft VALUES (1,11,101);
         INSERT INTO rgt VALUES (1,20,200);
         INSERT INTO rgt VALUES (1,21,201)",
        "SELECT x, y FROM lft JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_null_keys_matrix() {
    assert_join_case(
        "null keys",
        "CREATE TABLE lft(k INTEGER, x INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER);
         INSERT INTO lft VALUES (NULL,10);
         INSERT INTO lft VALUES (1,11);
         INSERT INTO rgt VALUES (NULL,20);
         INSERT INTO rgt VALUES (1,21)",
        "SELECT x, y FROM lft JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_empty_left_side() {
    assert_join_case(
        "empty left",
        "CREATE TABLE lft(k INTEGER, x INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER);
         INSERT INTO rgt VALUES (1,21)",
        "SELECT x, y FROM lft JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn using_chained_joins() {
    assert_join_case(
        "chained joins",
        "CREATE TABLE t1(k INTEGER, a INTEGER, fill1 INTEGER);
         CREATE TABLE t2(k INTEGER, b INTEGER, fill2 INTEGER);
         CREATE TABLE t3(k INTEGER, c INTEGER, fill3 INTEGER);
         INSERT INTO t1 VALUES (1,10,100);
         INSERT INTO t2 VALUES (1,20,200);
         INSERT INTO t3 VALUES (1,30,300)",
        "SELECT a, b, c FROM t1 JOIN t2 USING(k) JOIN t3 USING(k)",
    )
    .await;
}

#[tokio::test]
async fn left_join_using_unmatched() {
    assert_join_case(
        "left join using",
        "CREATE TABLE lft(k INTEGER, x INTEGER, fill_l INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER, fill_r INTEGER);
         INSERT INTO lft VALUES (1,10,100);
         INSERT INTO lft VALUES (2,11,101);
         INSERT INTO rgt VALUES (1,20,200)",
        "SELECT x, y FROM lft LEFT JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn left_join_using_wildcard_shape() {
    assert_join_case(
        "left join using wildcard",
        "CREATE TABLE lft(k INTEGER, x INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER);
         INSERT INTO lft VALUES (1,10);
         INSERT INTO lft VALUES (2,11);
         INSERT INTO rgt VALUES (1,20)",
        "SELECT * FROM lft LEFT JOIN rgt USING(k)",
    )
    .await;
}

#[tokio::test]
async fn natural_join_shared_keys() {
    assert_join_case(
        "natural join",
        "CREATE TABLE lft(k INTEGER, x INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER);
         INSERT INTO lft VALUES (1,10);
         INSERT INTO rgt VALUES (1,20)",
        "SELECT x, y FROM lft NATURAL JOIN rgt",
    )
    .await;
}

#[tokio::test]
async fn natural_join_no_shared_columns() {
    // NATURAL join with no shared columns degenerates to a cross product in
    // SQL semantics; both modes must agree on the shape.
    assert_join_case(
        "natural no shared",
        "CREATE TABLE lft(a INTEGER, x INTEGER);
         CREATE TABLE rgt(b INTEGER, y INTEGER);
         INSERT INTO lft VALUES (1,10);
         INSERT INTO rgt VALUES (2,20)",
        "SELECT x, y FROM lft NATURAL JOIN rgt",
    )
    .await;
}

#[tokio::test]
async fn using_key_in_where_and_order_by() {
    assert_join_case(
        "using key in clauses",
        LR,
        "SELECT x, y FROM lft JOIN rgt USING(k) WHERE k >= 1 ORDER BY k",
    )
    .await;
}

#[tokio::test]
async fn using_key_in_group_by() {
    assert_join_case(
        "using key grouped",
        "CREATE TABLE lft(k INTEGER, x INTEGER, fill_l INTEGER);
         CREATE TABLE rgt(k INTEGER, y INTEGER, fill_r INTEGER);
         INSERT INTO lft VALUES (1,10,100);
         INSERT INTO lft VALUES (1,11,101);
         INSERT INTO rgt VALUES (1,20,200)",
        "SELECT k, COUNT(*) FROM lft JOIN rgt USING(k) GROUP BY k",
    )
    .await;
}
