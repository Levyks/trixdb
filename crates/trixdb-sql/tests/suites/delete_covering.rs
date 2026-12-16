//! Regression: DELETE/UPDATE through covering secondary-index scans.
//!
//! audit-b10419b follow-up: covering index reconstruction emitted rows with
//! an empty `LocatedRow.key` because "no covering consumer" needed it Ã¢â‚¬â€ but
//! DELETE and UPDATE locate rows through exactly this scan. The mutation
//! then targeted an empty key: the row survived, `affected` still counted
//! it, and the commit later panicked decoding the malformed empty key in
//! the catalog diff (`catalog.rs` index-out-of-bounds). Any table whose
//! columns are all either indexed or part of the primary key Ã¢â‚¬â€ the common
//! narrow-table shape Ã¢â‚¬â€ engaged the covering path, so this corrupted every
//! indexed DELETE/UPDATE on such tables regardless of column types.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

fn session(engine: &Engine) -> Session {
    engine.session(SessionConfig::oracle())
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let execution = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected")
    };
    match &rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(v) => *v,
        other => panic!("count integer expected, got {other:?}"),
    }
}

fn affected(session: &mut Session, sql: &str) -> u64 {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    match execution.outcome {
        Outcome::Mutation(m) => m.affected,
        other => panic!("mutation expected for {sql}, got {other:?}"),
    }
}

#[test]
fn delete_through_covering_index_removes_row_and_commits() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .unwrap();
    s.execute("COMMIT", &[]).unwrap();
    // Index created after rows: backfill path.
    s.execute("CREATE INDEX tv ON t(v)", &[]).unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v = 200"), 1);
    // Own writes visible before commit.
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 1);
    // The commit must not panic on malformed keys.
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 1);
    let execution = s.execute("SELECT id FROM t", &[]).unwrap();
    let Outcome::Rows(rows) = execution.outcome else {
        panic!()
    };
    assert_eq!(rows.into_rows().unwrap()[0].values, vec![Value::Int64(1)]);
}

#[test]
fn delete_through_preexisting_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .unwrap();
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v = 200"), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 1);
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 1);
}

#[test]
fn update_through_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).unwrap();
    s.execute("INSERT INTO t VALUES (1, 100), (2, 200)", &[])
        .unwrap();
    s.execute("COMMIT", &[]).unwrap();
    // In-place update (v unchanged in key terms Ã¢â‚¬â€ the predicate column is
    // indexed, so the scan engages covering reconstruction).
    assert_eq!(affected(&mut s, "UPDATE t SET v = 250 WHERE v = 200"), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 250"), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 200"), 0);
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE v = 250"), 1);
    // Key-changing update exercises the delete+rewrite branch.
    assert_eq!(affected(&mut s, "UPDATE t SET id = 3 WHERE v = 250"), 1);
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t WHERE id = 3"), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 2);
}

#[test]
fn delete_all_rows_through_covering_index() {
    let engine = Engine::in_memory().unwrap();
    let mut s = session(&engine);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    s.execute("CREATE INDEX tv ON t(v)", &[]).unwrap();
    for i in 1..=50 {
        s.execute(&format!("INSERT INTO t VALUES ({i}, {i})",), &[])
            .unwrap();
    }
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(affected(&mut s, "DELETE FROM t WHERE v >= 10"), 41);
    s.execute("COMMIT", &[]).unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM t"), 9);
}


use trixdb_sql::EngineExt as _;
