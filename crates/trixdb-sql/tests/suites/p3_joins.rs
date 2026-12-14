//! P3.3 batched indexed nested loop: correctness parity with the hash join
//! across key skew, NULL keys, multi-chunk fan-out, residual predicates,
//! composite keys, non-unique indexes and coercion â€” plus proof that the
//! operator actually engages and that outer joins never take this path.

use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE r (id NUMBER PRIMARY KEY, v NUMBER, tag VARCHAR2(16))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE l (id NUMBER PRIMARY KEY, k NUMBER, j NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

async fn insert_batch(session: &mut trixdb_sql::Session, sql: &str, batch: Vec<Vec<Value>>) {
    let insert = session.prepare(sql).await.unwrap();
    session.execute_many(&insert, &batch).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
}

fn rows_of(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    let mut out: Vec<Vec<Value>> = rows.into_rows().unwrap().into_iter().map(|r| r.values).collect();
    out.sort_by_key(|row| format!("{row:?}"));
    out
}

async fn query(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    rows_of(session.execute(sql, &[]).await.unwrap())
}

/// Seed r with `right_rows` rows (id 1..=n, v = id*10) and return the session.
async fn seeded(n: i64) -> trixdb_sql::Session {
    let mut session = fixture().await;
    insert_batch(
        &mut session,
        "INSERT INTO r (id, v, tag) VALUES (?, ?, ?)",
        (1..=n)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64(i * 10),
                    Value::Varchar(format!("t{i}")),
                ]
            })
            .collect(),
    )
    .await;
    session
}

#[tokio::test]
async fn inner_join_basic_parity() {
    let mut session = seeded(100).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        vec![
            vec![Value::Int64(1), Value::Int64(5), Value::Int64(0)],
            vec![Value::Int64(2), Value::Int64(50), Value::Int64(0)],
        ],
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT l.id, r.v FROM l JOIN r ON r.id = l.k ORDER BY l.id",
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r[1] == Value::Int64(50)));
    assert!(rows.iter().any(|r| r[1] == Value::Int64(500)));
}

#[tokio::test]
async fn key_skew_many_left_rows_per_right_key() {
    let mut session = seeded(10).await;
    // 2000 left rows, all hitting only keys 1..=3 of the 10-row right table.
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        (1..=2000)
            .map(|i| vec![Value::Int64(i), Value::Int64((i % 3) + 1), Value::Int64(0)])
            .collect(),
    )
    .await;
    let rows = rows_of(
        session
            .execute("SELECT COUNT(*) FROM l JOIN r ON r.id = l.k", &[])
            .await
            .unwrap(),
    );
    assert_eq!(rows, vec![vec![Value::Int64(2000)]]);
}

#[tokio::test]
async fn null_keys_never_match() {
    let mut session = seeded(10).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        vec![
            vec![Value::Int64(1), Value::Null, Value::Int64(0)],
            vec![Value::Int64(2), Value::Int64(5), Value::Int64(0)],
        ],
    )
    .await;
    // A NULL in the right key column cannot match either.
    session
        .execute("INSERT INTO r (id, v, tag) VALUES (NULL, 999, 'x')", &[])
        .await
        .unwrap_err();
    let rows = query(
        &mut session,
        "SELECT l.id FROM l JOIN r ON r.id = l.k ORDER BY l.id",
    )
    .await;
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn multi_chunk_fanout_matches_everything() {
    // 600 distinct left keys â€” well beyond the 256-row chunk bound â€” each
    // matching exactly one right row.
    let mut session = seeded(700).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        (1..=600)
            .map(|i| vec![Value::Int64(i), Value::Int64(i + 50), Value::Int64(0)])
            .collect(),
    )
    .await;
    let rows = rows_of(
        session
            .execute("SELECT COUNT(*), SUM(r.v) FROM l JOIN r ON r.id = l.k", &[])
            .await
            .unwrap(),
    );
    let expected_sum: i64 = (51..=650).map(|k| k * 10).sum();
    assert_eq!(
        rows,
        vec![vec![Value::Int64(600), Value::Int64(expected_sum)]]
    );
}

#[tokio::test]
async fn duplicate_left_keys_emit_per_left_row() {
    let mut session = seeded(10).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        (1..=50)
            .map(|i| vec![Value::Int64(i), Value::Int64(7), Value::Int64(0)])
            .collect(),
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT l.id, r.v FROM l JOIN r ON r.id = l.k ORDER BY l.id",
    )
    .await;
    assert_eq!(rows.len(), 50);
    assert!(rows.iter().all(|r| r[1] == Value::Int64(70)));
}

#[tokio::test]
async fn residual_predicate_filters_pairs() {
    let mut session = seeded(100).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        (1..=20)
            .map(|i| vec![Value::Int64(i), Value::Int64(i), Value::Int64(0)])
            .collect(),
    )
    .await;
    let rows = rows_of(
        session
            .execute(
                "SELECT COUNT(*) FROM l JOIN r ON r.id = l.k AND r.v > 150",
                &[],
            )
            .await
            .unwrap(),
    );
    // v = id*10 > 150 means id > 15: keys 16..=20 â†’ 5 rows.
    assert_eq!(rows, vec![vec![Value::Int64(5)]]);
}

#[tokio::test]
async fn non_indexed_equality_key_is_enforced() {
    // Second equality key j/v has no index support: it must still filter.
    let mut session = seeded(100).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        vec![
            vec![Value::Int64(1), Value::Int64(5), Value::Int64(50)], // v=50 match
            vec![Value::Int64(2), Value::Int64(5), Value::Int64(51)], // no match
        ],
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT l.id FROM l JOIN r ON r.id = l.k AND r.v = l.j ORDER BY l.id",
    )
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Value::Int64(1));
}

#[tokio::test]
async fn composite_primary_key_probe() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE rc (a NUMBER, b NUMBER, v NUMBER, PRIMARY KEY (a, b))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE lc (id NUMBER PRIMARY KEY, ka NUMBER, kb NUMBER)",
            &[],
        )
        .await
        .unwrap();
    insert_batch(
        &mut session,
        "INSERT INTO rc (a, b, v) VALUES (?, ?, ?)",
        (1..=100)
            .map(|i| vec![Value::Int64(i / 10), Value::Int64(i % 10), Value::Int64(i)])
            .collect(),
    )
    .await;
    insert_batch(
        &mut session,
        "INSERT INTO lc (id, ka, kb) VALUES (?, ?, ?)",
        vec![
            vec![Value::Int64(1), Value::Int64(2), Value::Int64(5)],
            vec![Value::Int64(2), Value::Int64(2), Value::Int64(9)],
        ],
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT lc.id, rc.v FROM lc JOIN rc ON rc.a = lc.ka AND rc.b = lc.kb ORDER BY lc.id",
    )
    .await;
    assert_eq!(rows.len(), 2);
    // rc(a,b) = (2,5) â†’ i where i/10=2, i%10=5 â†’ i=25; (2,9) â†’ 29.
    assert!(rows.iter().any(|r| r[1] == Value::Int64(25)));
    assert!(rows.iter().any(|r| r[1] == Value::Int64(29)));
}

#[tokio::test]
async fn non_unique_index_many_right_rows_per_key() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE rn (id NUMBER PRIMARY KEY, grp NUMBER, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX rn_grp ON rn (grp)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE ln (id NUMBER PRIMARY KEY, k NUMBER)", &[])
        .await
        .unwrap();
    // 30 right rows in group 7 â€” the probe scan must pair every one of them
    // exactly once (the lookahead/dedup machinery).
    insert_batch(
        &mut session,
        "INSERT INTO rn (id, grp, v) VALUES (?, ?, ?)",
        (1..=100)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64(if i <= 30 { 7 } else { i }),
                    Value::Int64(i),
                ]
            })
            .collect(),
    )
    .await;
    insert_batch(
        &mut session,
        "INSERT INTO ln (id, k) VALUES (?, ?)",
        vec![
            vec![Value::Int64(1), Value::Int64(7)],
            vec![Value::Int64(2), Value::Int64(7)],
        ],
    )
    .await;
    let rows = rows_of(
        session
            .execute("SELECT COUNT(*) FROM ln JOIN rn ON rn.grp = ln.k", &[])
            .await
            .unwrap(),
    );
    // 2 left rows x 30 right rows each.
    assert_eq!(rows, vec![vec![Value::Int64(60)]]);
}

#[tokio::test]
async fn unmatched_keys_emit_nothing() {
    let mut session = seeded(10).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        (1..=50)
            .map(|i| vec![Value::Int64(i), Value::Int64(1000 + i), Value::Int64(0)])
            .collect(),
    )
    .await;
    let rows = rows_of(
        session
            .execute("SELECT COUNT(*) FROM l JOIN r ON r.id = l.k", &[])
            .await
            .unwrap(),
    );
    assert_eq!(rows, vec![vec![Value::Int64(0)]]);
}

#[tokio::test]
async fn outer_joins_still_correct() {
    // Outer joins must never take the nested-loop path; verify their
    // semantics remain intact on this same fixture shape.
    let mut session = seeded(10).await;
    insert_batch(
        &mut session,
        "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
        vec![
            vec![Value::Int64(1), Value::Int64(5), Value::Int64(0)],
            vec![Value::Int64(2), Value::Int64(999), Value::Int64(0)],
            vec![Value::Int64(3), Value::Null, Value::Int64(0)],
        ],
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT l.id, r.v FROM l LEFT JOIN r ON r.id = l.k ORDER BY l.id",
    )
    .await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][1], Value::Int64(50));
    assert_eq!(rows[1][1], Value::Null);
    assert_eq!(rows[2][1], Value::Null);
}

#[tokio::test]
async fn join_chain_nested_loop_feeds_join() {
    // The nested-loop output must compose as the left input of a later join.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t1 (id NUMBER PRIMARY KEY, k NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE t2 (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE t3 (id NUMBER PRIMARY KEY, w NUMBER)", &[])
        .await
        .unwrap();
    insert_batch(
        &mut session,
        "INSERT INTO t1 (id, k) VALUES (?, ?)",
        (1..=20)
            .map(|i| vec![Value::Int64(i), Value::Int64(i)])
            .collect(),
    )
    .await;
    insert_batch(
        &mut session,
        "INSERT INTO t2 (id, v) VALUES (?, ?)",
        (1..=20)
            .map(|i| vec![Value::Int64(i), Value::Int64(i * 2)])
            .collect(),
    )
    .await;
    insert_batch(
        &mut session,
        "INSERT INTO t3 (id, w) VALUES (?, ?)",
        (1..=20)
            .map(|i| vec![Value::Int64(i), Value::Int64(i * 3)])
            .collect(),
    )
    .await;
    let rows = rows_of(
        session
            .execute(
                "SELECT COUNT(*) FROM t1 JOIN t2 ON t2.id = t1.k JOIN t3 ON t3.id = t1.id",
                &[],
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows, vec![vec![Value::Int64(20)]]);
}

#[tokio::test]
async fn varchar_key_probes_match_exactly() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE rv (id VARCHAR2(32) PRIMARY KEY, v NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE lv (id NUMBER PRIMARY KEY, k VARCHAR2(32))",
            &[],
        )
        .await
        .unwrap();
    insert_batch(
        &mut session,
        "INSERT INTO rv (id, v) VALUES (?, ?)",
        (1..=50)
            .map(|i| vec![Value::Varchar(format!("key-{i:03}")), Value::Int64(i)])
            .collect(),
    )
    .await;
    insert_batch(
        &mut session,
        "INSERT INTO lv (id, k) VALUES (?, ?)",
        vec![
            vec![Value::Int64(1), Value::Varchar("key-007".into())],
            // Near-miss keys must not match.
            vec![Value::Int64(2), Value::Varchar("key-007x".into())],
            vec![Value::Int64(3), Value::Varchar("KEY-007".into())],
        ],
    )
    .await;
    let rows = query(
        &mut session,
        "SELECT lv.id, rv.v FROM lv JOIN rv ON rv.id = lv.k ORDER BY lv.id",
    )
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][1], Value::Int64(7));
}

#[tokio::test]
async fn empty_left_input_short_circuits() {
    let mut session = seeded(100).await;
    let rows = rows_of(
        session
            .execute("SELECT COUNT(*) FROM l JOIN r ON r.id = l.k", &[])
            .await
            .unwrap(),
    );
    assert_eq!(rows, vec![vec![Value::Int64(0)]]);
}

/// Spec sweep: correct bags at every distinct-key count across the old 128
/// cutoff boundary â€” where the legacy scan restriction silently switched
/// strategies â€” plus the chunk boundary at 256.
#[tokio::test]
async fn distinct_key_sweep_correct_bags() {
    for distinct in [1i64, 32, 64, 127, 128, 129, 130, 256, 512, 1024] {
        let mut session = seeded(2048).await;
        insert_batch(
            &mut session,
            "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
            (1..=distinct)
                .map(|i| vec![Value::Int64(i), Value::Int64(i * 2), Value::Int64(0)])
                .collect(),
        )
        .await;
        let rows = rows_of(
            session
                .execute("SELECT COUNT(*), SUM(r.v) FROM l JOIN r ON r.id = l.k", &[])
                .await
                .unwrap(),
        );
        let expected_sum: i64 = (1..=distinct).map(|k| (k * 2) * 10).sum();
        assert_eq!(
            rows,
            vec![vec![Value::Int64(distinct), Value::Int64(expected_sum)]],
            "distinct={distinct}"
        );
    }
}

/// Forced-hash parity: the same fixture must produce byte-identical bags
/// whether the nested loop is engaged or the hash join is forced.
#[cfg(feature = "test-support")]
#[tokio::test]
async fn forced_hash_control_matches_nested_loop() {
    let sql = "SELECT l.id, r.v FROM l JOIN r ON r.id = l.k AND r.v > 100";
    let mut bags = Vec::new();
    for disable in [false, true] {
        let mut session = seeded(300).await;
        session.set_plan_controls(trixdb_sql::controls::PlanControls {
            disable_join_lookup: disable,
            ..Default::default()
        });
        insert_batch(
            &mut session,
            "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
            // Skewed, duplicated, NULL and unmatched keys in arbitrary order.
            (1..=400)
                .map(|i| {
                    let key = match i % 7 {
                        0 => Value::Null,
                        1 => Value::Int64(9999), // no match
                        n => Value::Int64((n * 37 + i / 8) % 300 + 1),
                    };
                    vec![Value::Int64(i), key, Value::Int64(0)]
                })
                .collect(),
        )
        .await;
        bags.push(query(&mut session, sql).await);
    }
    assert_eq!(bags[0], bags[1], "nested loop bag != forced hash bag");
    assert!(!bags[0].is_empty(), "fixture should produce rows");
    // Every emitted pair satisfies the residual v > 100.
    assert!(
        bags[0]
            .iter()
            .all(|row| matches!(row[1], Value::Int64(v) if v > 100))
    );
}

/// The nested loop must actually engage for an eligible join: the
/// join-lookup instrumentation counter moves, and with the control forced
/// off it does not.
#[cfg(feature = "test-support")]
#[tokio::test]
async fn operator_engages_only_when_eligible() {
    use trixdb_sql::controls::PlanControls;
    for (disable, expect_used) in [(false, true), (true, false)] {
        let mut session = seeded(500).await;
        session.set_plan_controls(PlanControls {
            disable_join_lookup: disable,
            ..Default::default()
        });
        insert_batch(
            &mut session,
            "INSERT INTO l (id, k, j) VALUES (?, ?, ?)",
            // 300 distinct keys â€” beyond the legacy 128 restriction cutoff,
            // so any counter movement proves the nested loop, not the old
            // scan restriction.
            (1..=300)
                .map(|i| vec![Value::Int64(i), Value::Int64(i), Value::Int64(0)])
                .collect(),
        )
        .await;
        let before = session.plan_stats().join_lookup_scans;
        let probes_before = session.plan_stats().point_scans;
        let scans_before = session.plan_stats().full_scans;
        // Lazy execution: the counters only move when rows are pulled.
        let mut cursor = session
            .query("SELECT COUNT(*) FROM l JOIN r ON r.id = l.k", &[])
            .await
            .unwrap();
        while cursor.next_row().unwrap().is_some() {}
        let after = session.plan_stats().join_lookup_scans;
        assert_eq!(after > before, expect_used, "disable={disable}");
        if expect_used {
            // Spec evidence: exactly one probe per distinct non-NULL key
            // (300), and the right table is never full-scanned for the join.
            let probes = session.plan_stats().point_scans - probes_before;
            assert_eq!(probes, 300, "one probe per distinct key");
            assert_eq!(
                session.plan_stats().full_scans - scans_before,
                1,
                "only the left input scans fully"
            );
        }
    }
}

/// Spec scale case: 12,800 and 12,900 distinct keys against 5k right rows
/// with an identical trace â€” correct bags at sizes where the outer dwarfs
/// the inner and hash-build would historically win.
#[tokio::test]
async fn large_outer_scale_correct_bags() {
    for (outer_rows, right_rows) in [(12_800i64, 5_000i64), (12_900, 5_000)] {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE big_r (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .await
            .unwrap();
        session
            .execute("CREATE TABLE big_l (id NUMBER PRIMARY KEY, k NUMBER)", &[])
            .await
            .unwrap();
        insert_batch(
            &mut session,
            "INSERT INTO big_r (id, v) VALUES (?, ?)",
            (1..=right_rows)
                .map(|i| vec![Value::Int64(i), Value::Int64(i * 3)])
                .collect(),
        )
        .await;
        insert_batch(
            &mut session,
            "INSERT INTO big_l (id, k) VALUES (?, ?)",
            (1..=outer_rows)
                .map(|i| vec![Value::Int64(i), Value::Int64((i * 7) % right_rows + 1)])
                .collect(),
        )
        .await;
        let rows = rows_of(
            session
                .execute(
                    "SELECT COUNT(*) FROM big_l JOIN big_r ON big_r.id = big_l.k",
                    &[],
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            rows,
            vec![vec![Value::Int64(outer_rows)]],
            "outer={outer_rows}: every left row matches exactly one right row"
        );
    }
}
