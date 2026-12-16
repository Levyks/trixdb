//! ANALYZE TABLE acceptance and statistics-column honesty: the statement
//! is a semantic no-op (statistics are optimizer cost inputs, never result
//! inputs, and this engine's planner consumes none), the target table must
//! exist, and dictionary statistics columns report NULL rather than
//! invented cardinalities.

use trixdb_core::Value;
use trixdb_engine::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_engine::Session, sql: &str) -> Vec<Vec<Value>> {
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

fn fixture() -> (Engine, trixdb_engine::Session) {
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
            .execute("INSERT INTO t VALUES(?, ?)", &[Value::Int64(id), Value::Int64(id % 17)])
            .unwrap();
    }
    session.commit().unwrap();
    session
        .execute("ANALYZE TABLE t COMPUTE STATISTICS", &[])
        .unwrap();
    let state = engine.catalog().pin();
    let table = state.tables().next().expect("table exists");
    let stats = state.statistics().get(table.id).expect("statistics published");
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

fn explain(session: &mut trixdb_engine::Session, sql: &str) -> String {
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
            .execute("INSERT INTO t VALUES(?, ?)", &[Value::Int64(id), Value::Int64(id % 10)])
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
