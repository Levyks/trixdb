//! EXISTS cardinality semantics: audit-b10419b repair coverage.
//!
//! Oracle-verified (23.4): an ungrouped aggregate query produces exactly one
//! row even over empty input, so `EXISTS(SELECT COUNT(*) ... WHERE false)`
//! is TRUE. EXISTS is defined over row presence alone Ã¢â‚¬â€ never over the
//! projection's values or their nullness.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO a VALUES (1, 1), (2, 2), (3, 1)", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    session
}

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

fn exists_scalar(session: &mut Session, inner: &str) -> bool {
    let sql = format!("SELECT 1 FROM dual WHERE EXISTS({inner})");
    !rows_of(session, &sql).is_empty()
}

#[test]
fn ungrouped_aggregate_over_empty_input_exists() {
    let mut s = fixture();
    // The audit case: COUNT over empty input is one row, so EXISTS is true.
    assert!(exists_scalar(&mut s, "SELECT COUNT(*) FROM a WHERE id = 0"));
    assert!(!exists_scalar(
        &mut s,
        "SELECT COUNT(*) FROM a WHERE id = 0 HAVING COUNT(*) > 5"
    ));
    // MAX over empty input produces a row whose value is NULL Ã¢â‚¬â€ presence
    // must not depend on the value's nullness.
    assert!(exists_scalar(&mut s, "SELECT MAX(id) FROM a WHERE id = 0"));
}

#[test]
fn not_exists_inverts_aggregate_cardinality() {
    let mut s = fixture();
    let rows = rows_of(
        &mut s,
        "SELECT 1 FROM dual WHERE NOT EXISTS(SELECT COUNT(*) FROM a WHERE id = 0)",
    );
    assert!(
        rows.is_empty(),
        "NOT EXISTS over an aggregate row must be false"
    );
    let rows = rows_of(
        &mut s,
        "SELECT 1 FROM dual WHERE NOT EXISTS(SELECT id FROM a WHERE id = 0)",
    );
    assert_eq!(
        rows.len(),
        1,
        "NOT EXISTS over truly empty input must be true"
    );
}

#[test]
fn group_by_and_having_cardinality() {
    let mut s = fixture();
    // GROUP BY over empty input: no groups, no rows Ã¢â‚¬â€ false.
    assert!(!exists_scalar(
        &mut s,
        "SELECT k, COUNT(*) FROM a WHERE id = 0 GROUP BY k"
    ));
    // GROUP BY over nonempty input: groups exist Ã¢â‚¬â€ true.
    assert!(exists_scalar(
        &mut s,
        "SELECT k, COUNT(*) FROM a GROUP BY k"
    ));
    // HAVING can filter all groups away.
    assert!(!exists_scalar(
        &mut s,
        "SELECT k, COUNT(*) FROM a GROUP BY k HAVING COUNT(*) > 100"
    ));
    assert!(exists_scalar(
        &mut s,
        "SELECT k, COUNT(*) FROM a GROUP BY k HAVING COUNT(*) >= 1"
    ));
}

#[test]
fn distinct_and_null_projection_preserve_presence() {
    let mut s = fixture();
    // DISTINCT collapses duplicates but never creates or destroys presence.
    assert!(exists_scalar(&mut s, "SELECT DISTINCT k FROM a"));
    assert!(!exists_scalar(
        &mut s,
        "SELECT DISTINCT k FROM a WHERE id = 0"
    ));
    // NULL-projection rows exist Ã¢â‚¬â€ presence is not nullness.
    assert!(exists_scalar(&mut s, "SELECT NULL FROM a"));
    // LIMIT preserves presence of at least one row.
    assert!(exists_scalar(
        &mut s,
        "SELECT id FROM a FETCH FIRST 1 ROW ONLY"
    ));
}

#[test]
fn correlated_exists_and_limits() {
    let mut s = fixture();
    // Correlated: rows whose k matches some other row's id.
    let rows = rows_of(
        &mut s,
        "SELECT id FROM a x WHERE EXISTS(SELECT 1 FROM a b WHERE b.k = x.id) ORDER BY id",
    );
    assert_eq!(rows, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    // Correlated against an aggregate projection.
    let rows = rows_of(
        &mut s,
        "SELECT id FROM a x WHERE EXISTS(SELECT COUNT(*) FROM a b WHERE b.k = x.k) ORDER BY id",
    );
    // Aggregate rows always exist Ã¢â‚¬â€ every outer row qualifies.
    assert_eq!(rows.len(), 3);
}

#[test]
fn exists_over_set_operation() {
    let mut s = fixture();
    // Set operations are a documented unsupported boundary; whatever the
    // outcome it must be explicit, never a wrong answer.
    let result = s.execute(
        "SELECT 1 FROM dual WHERE EXISTS(SELECT id FROM a UNION ALL SELECT id FROM a)",
        &[],
    );
    match result {
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else {
                panic!()
            };
            assert!(
                !rows.into_rows().unwrap().is_empty(),
                "UNION ALL of nonempty inputs exists"
            );
        }
        Err(error) => {
            let text = format!("{error:?}");
            assert!(
                text.contains("Unsupported") || text.contains("not supported"),
                "unsupported shapes must fail explicitly: {text}"
            );
        }
    }
}


use trixdb_sql::EngineExt as _;
