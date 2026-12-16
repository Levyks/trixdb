//! ANALYZE TABLE acceptance and statistics-column honesty: the statement
//! is a semantic no-op (statistics are optimizer cost inputs, never result
//! inputs, and this engine's planner consumes none), the target table must
//! exist, and dictionary statistics columns report NULL rather than
//! invented cardinalities.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn fixture() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

#[test]
fn analyze_table_is_accepted_as_noop() {
    let (_engine, mut session) = fixture();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    session
        .execute("ANALYZE TABLE SYSTEM.t COMPUTE STATISTICS", &[])
        .expect_err("SYSTEM.t does not exist and must error");
    // data path unaffected
    assert_eq!(rows(&mut session, "SELECT id FROM t").len(), 0);
}

#[test]
fn statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let rows = rows(
        &mut session,
        "SELECT num_rows, blocks FROM all_tables WHERE table_name = 'T'",
    );
    assert_eq!(rows.len(), 1, "table row present: {rows:?}");
    assert!(rows[0][0].is_null(), "num_rows honest NULL");
    assert!(rows[0][1].is_null(), "blocks honest NULL");
}

#[test]
fn index_statistics_columns_exist_and_are_null() {
    let (_engine, mut session) = fixture();
    session
        .execute("CREATE UNIQUE INDEX ux ON t(v)", &[])
        .unwrap();
    session.commit().unwrap();
    let rows = rows(
        &mut session,
        "SELECT uniqueness, table_owner, distinct_keys, leaf_blocks \
         FROM all_indexes WHERE table_name = 'T' AND index_name = 'UX'",
    );
    assert_eq!(rows.len(), 1, "index row present: {rows:?}");
    assert_eq!(rows[0][0], Value::Varchar("UNIQUE".into()));
    assert!(rows[0][2].is_null(), "distinct_keys honest NULL");
    assert!(rows[0][3].is_null(), "leaf_blocks honest NULL");
}

#[test]
fn analyze_publishes_bounded_sample_metadata_and_histogram() {
    let (engine, mut session) = fixture();
    for id in 0..5_000i64 {
        session
            .execute(
                "INSERT INTO t VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id % 17)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let state = engine.catalog().pin();
    let table = state.tables().next().expect("table exists");
    let stats = state
        .statistics()
        .get(table.id)
        .expect("statistics published");
    assert_eq!(stats.rows, 5_000);
    assert_eq!(stats.definition_version, table.definition_version);
    assert_eq!(stats.generation, state.generation());
    assert!(stats.sample_seed != 0);
    assert!(stats.total_bytes > 0);
    assert!(stats.sampled_rows <= 4_096);
    assert!(!stats.is_exact());
    assert!(stats.confidence_bps() < 10_000);
    let primary = stats
        .columns
        .get(&table.primary_key[0])
        .expect("primary-key column stats");
    assert!(!primary.histogram.is_empty());
    assert!(primary.histogram.len() <= trixdb_catalog::HISTOGRAM_BUCKETS);
    assert!(primary.min.is_some() && primary.max.is_some());

    // Re-running on the same cut is reproducible.
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let again = state.statistics().get(table.id).unwrap();
    assert_eq!(again.sample_seed, stats.sample_seed);
    assert_eq!(again.sampled_rows, stats.sampled_rows);
}

fn explain(session: &mut trixdb_sql::Session, sql: &str) -> String {
    let result = rows(session, sql);
    match &result[0][0] {
        Value::Varchar(text) => text.clone(),
        other => panic!("explain output was {other:?}"),
    }
}

#[test]
fn explain_reports_statistics_estimates_and_cut_metadata() {
    let (_engine, mut session) = fixture();
    for id in 0..100i64 {
        session
            .execute(
                "INSERT INTO t VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id % 10)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    let before = explain(&mut session, "EXPLAIN SELECT id FROM t WHERE id = 5");
    assert!(
        before.contains("estimated_rows=unavailable"),
        "no statistics must be reported honestly: {before}"
    );
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let after = explain(&mut session, "EXPLAIN SELECT id FROM t WHERE id = 5");
    assert!(
        after.contains("estimated_rows=1 estimated_bytes="),
        "point estimate must use equality selectivity: {after}"
    );
    assert!(after.contains("stats_generation="), "{after}");
    assert!(after.contains("sample_seed="), "{after}");
    assert!(after.contains("confidence_bps=10000"), "{after}");

    let json = explain(
        &mut session,
        "EXPLAIN FORMAT=JSON SELECT id FROM t WHERE id = 5",
    );
    assert!(json.contains("\"estimated_rows\":1"), "{json}");
    assert!(json.contains("\"confidence_bps\":10000"), "{json}");
    assert!(json.contains("\"stats_generation\":"), "{json}");
}

#[test]
fn join_search_chooses_smaller_join_order_with_statistics() {
    let (_engine, mut session) = fixture();
    session
        .execute("CREATE TABLE a(id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    session
        .execute(
            "CREATE TABLE b(id INTEGER PRIMARY KEY, a_k INTEGER, c_k INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE TABLE c(id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    for id in 0..400i64 {
        session
            .execute(
                "INSERT INTO a VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id % 20)],
            )
            .unwrap();
    }
    for id in 0..200i64 {
        session
            .execute(
                "INSERT INTO b VALUES(?, ?, ?)",
                &[
                    Value::Int64(id),
                    Value::Int64(id % 20),
                    Value::Int64(id % 50),
                ],
            )
            .unwrap();
    }
    for id in 0..50i64 {
        session
            .execute(
                "INSERT INTO c VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    for table in ["a", "b", "c"] {
        session
            .execute(&format!("ANALYZE TABLE {table} COMPUTE STATISTICS"), &[])
            .unwrap();
    }
    let sql = "EXPLAIN SELECT a.id FROM a JOIN b ON b.a_k = a.k JOIN c ON c.k = b.c_k";
    let plan = explain(&mut session, sql);
    let b_at = plan.find("table=DEFAULT.B").expect("B scan");
    let c_at = plan.find("table=DEFAULT.C").expect("C scan");
    let a_at = plan.find("table=DEFAULT.A").expect("A scan");
    assert!(
        b_at < c_at && c_at < a_at,
        "statistics-driven search must choose B, C, A: {plan}"
    );
    let result = rows(
        &mut session,
        "SELECT a.id FROM a JOIN b ON b.a_k = a.k JOIN c ON c.k = b.c_k",
    );
    assert_eq!(result.len(), 4000);
    let wildcard = rows(
        &mut session,
        "SELECT * FROM a JOIN b ON b.a_k = a.k JOIN c ON c.k = b.c_k \
         WHERE a.id = 5 AND b.id = 25 AND c.id = 25",
    );
    assert_eq!(wildcard.len(), 1);
    assert_eq!(
        wildcard[0],
        vec![
            Value::Int64(5),
            Value::Int64(5),
            Value::Int64(25),
            Value::Int64(5),
            Value::Int64(25),
            Value::Int64(25),
            Value::Int64(25),
        ],
        "SELECT * keeps the written relation column order"
    );
}

#[test]
fn join_search_keeps_written_order_without_statistics() {
    let (_engine, mut session) = fixture();
    for table in ["a", "b", "c"] {
        session
            .execute(
                &format!("CREATE TABLE {table}(id INTEGER PRIMARY KEY, k INTEGER)"),
                &[],
            )
            .unwrap();
    }
    let plan = explain(
        &mut session,
        "EXPLAIN SELECT a.id FROM a JOIN b ON b.k = a.k JOIN c ON c.k = b.k",
    );
    let a_at = plan.find("table=DEFAULT.A").expect("A scan");
    let b_at = plan.find("table=DEFAULT.B").expect("B scan");
    let c_at = plan.find("table=DEFAULT.C").expect("C scan");
    assert!(
        a_at < b_at && b_at < c_at,
        "no statistics, written order: {plan}"
    );
}

#[test]
fn join_search_is_deterministic_for_long_chains() {
    let (_engine, mut session) = fixture();
    let counts = [10i64, 9, 8, 7, 6, 1, 2, 3, 4, 5];
    for (index, count) in counts.iter().enumerate() {
        session
            .execute(
                &format!("CREATE TABLE t{index}(id INTEGER PRIMARY KEY, k INTEGER)"),
                &[],
            )
            .unwrap();
        for id in 0..*count {
            session
                .execute(
                    &format!("INSERT INTO t{index} VALUES(?, ?)"),
                    &[Value::Int64(id), Value::Int64(id)],
                )
                .unwrap();
        }
    }
    session.commit().unwrap();
    let mut sql = String::from("SELECT t0.id FROM t0");
    for index in 1..10 {
        sql.push_str(&format!(" JOIN t{index} ON t{index}.k = t{}.k", index - 1));
    }
    for index in 0..10 {
        session
            .execute(&format!("ANALYZE TABLE t{index} COMPUTE STATISTICS"), &[])
            .unwrap();
    }
    let scans = |plan: &str| {
        plan.lines()
            .filter(|line| line.starts_with("PARTITION SCAN"))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let plan = explain(&mut session, &format!("EXPLAIN {sql}"));
    let again = explain(&mut session, &format!("EXPLAIN {sql}"));
    assert_eq!(
        scans(&plan),
        scans(&again),
        "greedy expansion must be deterministic"
    );
    assert!(
        plan.find("table=DEFAULT.T5").unwrap() < plan.find("table=DEFAULT.T6").unwrap(),
        "the smallest leaf seeds greedy expansion: {plan}"
    );
    let result = rows(&mut session, &sql);
    assert_eq!(result, vec![vec![Value::Int64(0)]]);
}

#[test]
fn join_search_handles_more_than_32_connected_factors() {
    let (_engine, mut session) = fixture();
    for index in 0..33 {
        session
            .execute(
                &format!("CREATE TABLE j{index}(id INTEGER PRIMARY KEY, k INTEGER)"),
                &[],
            )
            .unwrap();
        session
            .execute(
                &format!("INSERT INTO j{index} VALUES(?, ?)"),
                &[Value::Int64(index), Value::Int64(0)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    for index in 0..33 {
        session
            .execute(&format!("ANALYZE TABLE j{index} COMPUTE STATISTICS"), &[])
            .unwrap();
    }
    let mut sql = String::from("SELECT j0.id FROM j0");
    for index in 1..33 {
        sql.push_str(&format!(" JOIN j{index} ON j{index}.k = j{}.k", index - 1));
    }
    let plan = explain(&mut session, &format!("EXPLAIN {sql}"));
    assert!(plan.contains("PARTITION SCAN"), "{plan}");
    let result = rows(&mut session, &sql);
    assert_eq!(result, vec![vec![Value::Int64(0)]]);
}

#[test]
fn join_search_preserves_outer_join_barriers() {
    let (_engine, mut session) = fixture();
    for table in ["a", "b", "c"] {
        session
            .execute(
                &format!("CREATE TABLE {table}(id INTEGER PRIMARY KEY, k INTEGER)"),
                &[],
            )
            .unwrap();
    }
    for id in 0..5i64 {
        session
            .execute(
                "INSERT INTO a VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id)],
            )
            .unwrap();
        session
            .execute(
                "INSERT INTO b VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id)],
            )
            .unwrap();
    }
    session.execute("INSERT INTO c VALUES(0, 0)", &[]).unwrap();
    session.commit().unwrap();
    for table in ["a", "b", "c"] {
        session
            .execute(&format!("ANALYZE TABLE {table} COMPUTE STATISTICS"), &[])
            .unwrap();
    }
    let result = rows(
        &mut session,
        "SELECT a.id, b.id, c.id FROM c LEFT JOIN b ON b.k = c.k JOIN a ON a.k = c.k",
    );
    assert_eq!(
        result,
        vec![vec![Value::Int64(0), Value::Int64(0), Value::Int64(0)]]
    );
}


use trixdb_sql::EngineExt as _;
