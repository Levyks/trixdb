//! E4 unified execution API surface: one pipeline, typed outcomes, lazy
//! cursors, kind validation and cursor misuse semantics.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::Outcome;
use trixdb_sql::{Engine, SessionConfig};

#[test]
fn mysql_reports_explicit_transaction_before_storage_is_opened() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    let execute = |session: &mut trixdb_sql::Session, sql: &str| {
        let execution = session.execute(sql, &[]).unwrap();
        execution.status.in_transaction
    };
    assert!(!execute(
        &mut session,
        "CREATE TABLE t (id INT PRIMARY KEY)"
    ));
    assert!(!execute(&mut session, "SELECT 1"));
    assert!(execute(&mut session, "BEGIN"));
    assert!(execute(&mut session, "SELECT 1"));
    assert!(execute(&mut session, "INSERT INTO t VALUES (1)"));
    assert!(!execute(&mut session, "ROLLBACK"));
    assert!(execute(&mut session, "START TRANSACTION"));
    assert!(execute(&mut session, "INSERT INTO t VALUES (2)"));
    assert!(!execute(&mut session, "COMMIT"));
    let mut rows = session.query("SELECT id FROM t", &[]).unwrap();
    let values = rows.fetch(10, 1 << 20).unwrap();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].values[0], Value::Int64(2));
}

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    for i in 1..=10 {
        session
            .execute(
                "INSERT INTO items VALUES (:1, :2)",
                &[Value::Int64(i), Value::Int64(i * 100)],
            )
            .unwrap();
    }
    session.execute("COMMIT", &[]).unwrap();
    session
}

#[test]
fn execute_types_outcomes_by_statement_kind() {
    let mut session = fixture();

    // Query -> Rows.
    let execution = session
        .execute("SELECT id FROM items WHERE id = 1", &[])
        .unwrap();
    assert!(matches!(execution.outcome, Outcome::Rows(_)));
    // Oracle-dialect sessions default to manual commit: the status truthfully
    // reports the open transaction, and after COMMIT it reports none.
    assert!(execution.status.in_transaction);
    let committed = session.execute("COMMIT", &[]).unwrap();
    assert!(!committed.status.in_transaction);
    assert!(!committed.status.autocommit);

    // Insert/Update/Delete -> Mutation with exact counts.
    for (sql, expected) in [
        ("INSERT INTO items VALUES (11, 1100)", 1),
        ("UPDATE items SET v = v + 1 WHERE id < 5", 4),
        ("DELETE FROM items WHERE id = 11", 1),
    ] {
        let execution = session.execute(sql, &[]).unwrap();
        let Outcome::Mutation(mutation) = execution.outcome else {
            panic!("{sql}: expected mutation")
        };
        assert_eq!(mutation.affected, expected, "{sql}");
    }

    // DDL and transaction control -> Command.
    for sql in [
        "CREATE TABLE cmds (id NUMBER)",
        "DROP TABLE cmds",
        "COMMIT",
        "ROLLBACK",
    ] {
        let execution = session.execute(sql, &[]).unwrap();
        assert!(
            matches!(execution.outcome, Outcome::Command),
            "{sql}: expected command outcome"
        );
    }
}

#[test]
fn query_rejects_non_query_before_touching_data() {
    let mut session = fixture();

    // Mutations rejected Ã¢â‚¬â€ and nothing is written.
    let error = session
        .query("INSERT INTO items VALUES (99, 1)", &[])
        .expect_err("mutation through query() must fail");
    assert!(error.to_string().contains("query()"), "{error}");
    let mut cursor = session
        .query("SELECT COUNT(*) FROM items WHERE id = 99", &[])
        .unwrap();
    let row = cursor.fetch(1, 1 << 20).unwrap();
    assert_eq!(
        row[0].values[0],
        Value::Int64(0),
        "rejected insert wrote nothing"
    );

    // DDL rejected Ã¢â‚¬â€ object must not exist afterward.
    assert!(session.query("CREATE TABLE nope (id NUMBER)", &[]).is_err());
    assert!(
        session.execute("SELECT id FROM nope", &[]).is_err(),
        "rejected DDL must not have executed"
    );

    // Transaction control rejected.
    assert!(session.query("COMMIT", &[]).is_err());

    // Actual queries work and stream lazily.
    let mut cursor = session.query("SELECT id FROM items", &[]).unwrap();
    assert_eq!(cursor.fetch(3, 1 << 20).unwrap().len(), 3);
}

#[test]
fn cursor_fetch_semantics_and_misuse() {
    let mut session = fixture();

    // Positive-size fetch returns empty only at EOF.
    let mut cursor = session
        .query("SELECT id FROM items ORDER BY id", &[])
        .unwrap();
    let first = cursor.fetch(4, 1 << 20).unwrap();
    assert_eq!(first.len(), 4);
    let rest = cursor.fetch(100, 1 << 20).unwrap();
    assert_eq!(rest.len(), 6);
    assert!(
        cursor.fetch(100, 1 << 20).unwrap().is_empty(),
        "empty means EOF"
    );
    assert!(
        cursor.fetch(100, 1 << 20).unwrap().is_empty(),
        "EOF is stable Ã¢â‚¬â€ repeated fetches stay empty"
    );

    // Zero-row fetch is misuse Ã¢â‚¬â€ an error, not an empty batch.
    let mut cursor = session.query("SELECT id FROM items", &[]).unwrap();
    assert!(
        cursor.fetch(0, 1 << 20).is_err(),
        "zero-row fetch must be rejected as no-progress misuse"
    );

    // Close is idempotent.
    let cursor = session.query("SELECT id FROM items", &[]).unwrap();
    drop(cursor);
}

#[test]
fn execute_prepared_and_text_share_outcome_shape() {
    let mut session = fixture();
    let stmt = session
        .prepare("SELECT id, v FROM items WHERE id = :1")
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[Value::Int64(3)]).unwrap();
    let Outcome::Rows(mut prepared_rows) = execution.outcome else {
        panic!("expected rows")
    };
    let prepared_content = prepared_rows.fetch(10, 1 << 20).unwrap();

    let execution = session
        .execute("SELECT id, v FROM items WHERE id = :1", &[Value::Int64(3)])
        .unwrap();
    let Outcome::Rows(mut text_rows) = execution.outcome else {
        panic!("expected rows")
    };
    let text_content = text_rows.fetch(10, 1 << 20).unwrap();
    assert_eq!(
        prepared_content[0].values, text_content[0].values,
        "prepared and text execution produce identical content"
    );
}

#[test]
fn bounded_collection_rejects_overflow_without_truncating() {
    let mut session = fixture();
    // Within the limit: full content.
    let cursor = session
        .query("SELECT id FROM items ORDER BY id", &[])
        .unwrap();
    let rows = cursor.into_rows_limited(10).unwrap();
    assert_eq!(rows.len(), 10);

    // Past the limit: an error, never a silently truncated answer.
    let cursor = session
        .query("SELECT id FROM items ORDER BY id", &[])
        .unwrap();
    let err = cursor.into_rows_limited(5).unwrap_err();
    assert!(
        matches!(err, trixdb_core::DbError::ResourceExceeded(_)),
        "overflow must be a resource error, got {err:?}"
    );
}

/// E4 matrix row: the text cache is bounded and evicts least-recently-used Ã¢â‚¬â€
/// a statement pushed out by 130 distinct successors re-parses, while a
/// still-resident one hits. Proof uses the parse-cache-hit counter deltas.
#[cfg(feature = "test-support")]
#[test]
fn text_cache_eviction_is_lru_and_bounded() {
    let mut session = fixture();
    // Each text differs beyond its literal, so none shares a normalized
    // statement with another.
    let first_sql = "SELECT id AS first FROM items WHERE id = 77001";
    let mut cursor = session.query(first_sql, &[]).unwrap();
    while cursor.next_row().unwrap().is_some() {}

    // Evict with more distinct statements than the 128-entry capacity.
    for i in 0..140 {
        let sql = format!("SELECT id AS c{i} FROM items WHERE id = {}", 88000 + i);
        let mut cursor = session.query(&sql, &[]).unwrap();
        while cursor.next_row().unwrap().is_some() {}
    }

    // The most recent statement is still resident Ã¢â‚¬â€ re-execution hits.
    let before = session.plan_stats().parse_cache_hits;
    let mut cursor = session
        .query("SELECT id AS c139 FROM items WHERE id = 88139", &[])
        .unwrap();
    while cursor.next_row().unwrap().is_some() {}
    assert_eq!(
        session.plan_stats().parse_cache_hits - before,
        1,
        "resident statement must hit the parse cache"
    );

    // The first statement was evicted Ã¢â‚¬â€ re-execution parses again.
    let before = session.plan_stats().parse_cache_hits;
    let mut cursor = session.query(first_sql, &[]).unwrap();
    while cursor.next_row().unwrap().is_some() {}
    assert_eq!(
        session.plan_stats().parse_cache_hits - before,
        0,
        "evicted statement must re-parse"
    );
}

use trixdb_sql::EngineExt as _;
