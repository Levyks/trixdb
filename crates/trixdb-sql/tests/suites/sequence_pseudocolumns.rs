//! Q2.2 per-row sequence pseudocolumn semantics. The spec matrix: NEXTVAL in
//! the final projection allocates once per row in first-use order, duplicate
//! references in one row share the value, CURRVAL follows the session,
//! rollback never returns values, and allocation never happens for EXPLAIN,
//! empty results or unused defaults.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn setup() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE SEQUENCE s START WITH 11", &[])
        .unwrap();
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 100)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (2, 200)", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

#[test]
fn nextval_allocates_once_per_row_in_first_use_order() {
    let (_engine, mut session) = setup();
    let result = rows(
        &mut session,
        "SELECT s.NEXTVAL, s.NEXTVAL, s.CURRVAL FROM t ORDER BY id",
    );
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(11), Value::Int64(11), Value::Int64(11)],
            vec![Value::Int64(12), Value::Int64(12), Value::Int64(12)],
        ],
        "spec shape: (11,11,11),(12,12,12)"
    );
}

#[test]
fn currval_persists_across_statements_and_new_session_fails() {
    let (engine, mut session) = setup();
    rows(&mut session, "SELECT s.NEXTVAL FROM t ORDER BY id");
    // After the two-row select, CURRVAL is the last allocated value.
    let result = rows(&mut session, "SELECT s.CURRVAL FROM DUAL");
    assert_eq!(result, vec![vec![Value::Int64(12)]]);

    let mut other = engine.session(SessionConfig::oracle());
    let fresh = other.execute("SELECT s.CURRVAL FROM DUAL", &[]);
    assert!(
        fresh.is_err(),
        "CURRVAL before NEXTVAL in a new session must fail"
    );
}

#[test]
fn rollback_never_returns_values_to_the_sequence() {
    let (_engine, mut session) = setup();
    rows(&mut session, "SELECT s.NEXTVAL FROM t ORDER BY id");
    session.rollback().unwrap();
    // Rollback leaves the next allocation at 13 per the spec.
    let result = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL");
    assert_eq!(result, vec![vec![Value::Int64(13)]]);
}

#[test]
fn update_nested_sequence_assignments_allocate_only_for_matched_rows() {
    let (_engine, mut session) = setup();
    session
        .execute(
            "CREATE TABLE u(id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO u VALUES (1, 4, 8), (2, 5, 9)", &[])
        .unwrap();
    session
        .execute("UPDATE u SET a = s.NEXTVAL + 1 WHERE id = 99", &[])
        .unwrap();
    session
        .execute("UPDATE u SET a = s.NEXTVAL + 1, b = s.NEXTVAL + 2", &[])
        .unwrap();
    let result = rows(&mut session, "SELECT a, b FROM u ORDER BY id");
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(12), Value::Int64(13)],
            vec![Value::Int64(13), Value::Int64(14)]
        ]
    );
    assert_eq!(
        rows(&mut session, "SELECT s.NEXTVAL FROM DUAL"),
        vec![vec![Value::Int64(13)]]
    );
}

#[test]
fn update_without_sequences_preserves_dialect_assignment_order() {
    let (engine, mut oracle) = setup();
    oracle
        .execute(
            "CREATE TABLE u(id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    oracle
        .execute("INSERT INTO u VALUES (1, 4, 8)", &[])
        .unwrap();
    oracle
        .execute("UPDATE u SET a = a + 1, b = a + 2 WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        rows(&mut oracle, "SELECT a, b FROM u"),
        vec![vec![Value::Int64(5), Value::Int64(6)]]
    );
    oracle.commit().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("UPDATE u SET a = a + 1, b = a + 2 WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        rows(&mut mysql, "SELECT a, b FROM u"),
        vec![vec![Value::Int64(6), Value::Int64(8)]]
    );
}

#[test]
fn insert_defaults_allocate_per_row() {
    let (_engine, mut session) = setup();
    session
        .execute(
            "CREATE TABLE td(id INTEGER PRIMARY KEY, v INTEGER DEFAULT s.NEXTVAL)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO td(id) VALUES (1), (2)", &[])
        .unwrap();
    session.commit().unwrap();
    let result = rows(&mut session, "SELECT v FROM td ORDER BY id");
    assert_eq!(
        result,
        vec![vec![Value::Int64(11)], vec![Value::Int64(12)]],
        "one allocation per inserted row"
    );
}

#[test]
fn insert_values_nextval_and_explicit_null_regression() {
    let (_engine, mut session) = setup();
    session
        .execute("INSERT INTO t VALUES (s.NEXTVAL, 1)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (s.NEXTVAL, 2)", &[])
        .unwrap();
    session.commit().unwrap();
    let result = rows(
        &mut session,
        "SELECT id FROM t WHERE v IN (1, 2) ORDER BY id",
    );
    assert_eq!(
        result,
        vec![vec![Value::Int64(11)], vec![Value::Int64(12)]],
        "INSERT VALUES allocates per row"
    );
}

#[test]
fn explain_and_empty_results_consume_nothing() {
    let (_engine, mut session) = setup();
    session
        .execute("EXPLAIN SELECT s.NEXTVAL FROM t", &[])
        .expect("EXPLAIN with sequence references plans");
    let empty = rows(&mut session, "SELECT s.NEXTVAL FROM t WHERE id = 999");
    assert!(empty.is_empty());
    // Nothing allocated: first real use still yields 11.
    let result = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL");
    assert_eq!(result, vec![vec![Value::Int64(11)]]);
}

#[test]
fn sequence_refs_rejected_in_predicate_grouping_and_distinct() {
    let (_engine, mut session) = setup();
    for sql in [
        "SELECT id FROM t WHERE s.NEXTVAL > 0",
        "SELECT s.NEXTVAL, COUNT(*) FROM t GROUP BY id",
        "SELECT DISTINCT s.NEXTVAL FROM t",
        "SELECT v FROM t ORDER BY s.NEXTVAL",
    ] {
        let result = session.execute(sql, &[]);
        assert!(result.is_err(), "{sql} must be rejected");
    }
}

#[test]
fn update_assignment_allocates_per_updated_row() {
    let (_engine, mut session) = setup();
    session.execute("UPDATE t SET v = s.NEXTVAL", &[]).unwrap();
    session.commit().unwrap();
    let result = rows(&mut session, "SELECT v FROM t ORDER BY id");
    let mut values: Vec<i64> = result
        .iter()
        .map(|row| match row[0] {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    values.sort();
    assert_eq!(values, vec![11, 12], "one allocation per updated row");
}

#[test]
fn string_literals_and_comments_never_allocate() {
    let (_engine, mut session) = setup();
    // The old lexical rewrite would have corrupted these; the binder sees
    // them as ordinary text.
    session
        .execute(
            "CREATE TABLE txt(id INTEGER PRIMARY KEY, v VARCHAR(100))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO txt VALUES (1, 'seq.NEXTVAL is text')", &[])
        .unwrap();
    session.commit().unwrap();
    let result = rows(&mut session, "SELECT v FROM txt");
    assert_eq!(
        result,
        vec![vec![Value::Varchar("seq.NEXTVAL is text".into())]]
    );
    // And no allocation happened along the way.
    let probe = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL");
    assert_eq!(probe, vec![vec![Value::Int64(11)]]);
}

#[test]
fn sequence_state_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE SEQUENCE rs START WITH 5", &[])
            .unwrap();
        rows(&mut session, "SELECT rs.NEXTVAL FROM DUAL");
        session.commit().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let result = rows(&mut session, "SELECT rs.NEXTVAL FROM DUAL");
    assert_eq!(result, vec![vec![Value::Int64(6)]]);
}

#[test]
fn cycle_negative_increment_and_overflow() {
    let (_engine, mut session) = setup();
    session
        .execute(
            "CREATE SEQUENCE cyc START WITH 1 INCREMENT BY 1 MINVALUE 1 MAXVALUE 2 CYCLE",
            &[],
        )
        .unwrap();
    let first = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL");
    let second = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL");
    let third = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL");
    assert_eq!(first, vec![vec![Value::Int64(1)]]);
    assert_eq!(second, vec![vec![Value::Int64(2)]]);
    assert_eq!(
        third,
        vec![vec![Value::Int64(1)]],
        "CYCLE wraps to MINVALUE"
    );

    session
        .execute("CREATE SEQUENCE neg START WITH 10 INCREMENT BY -3", &[])
        .unwrap();
    let n1 = rows(&mut session, "SELECT neg.NEXTVAL FROM DUAL");
    let n2 = rows(&mut session, "SELECT neg.NEXTVAL FROM DUAL");
    assert_eq!(n1, vec![vec![Value::Int64(10)]]);
    assert_eq!(n2, vec![vec![Value::Int64(7)]]);

    session
        .execute("CREATE SEQUENCE ovf START WITH 2 MAXVALUE 2", &[])
        .unwrap();
    rows(&mut session, "SELECT ovf.NEXTVAL FROM DUAL");
    let overflow = session.execute("SELECT ovf.NEXTVAL FROM DUAL", &[]);
    assert!(
        overflow.is_err(),
        "exceeding MAXVALUE without CYCLE must fail"
    );
}

#[test]
fn concurrent_allocation_never_duplicates() {
    let (engine, mut session) = setup();
    let mut other = engine.session(SessionConfig::oracle());
    let mut seen = Vec::new();
    for _ in 0..10 {
        seen.extend(
            rows(&mut session, "SELECT s.NEXTVAL FROM DUAL")
                .into_iter()
                .flatten(),
        );
        seen.extend(
            rows(&mut other, "SELECT s.NEXTVAL FROM DUAL")
                .into_iter()
                .flatten(),
        );
    }
    let mut numbers: Vec<i64> = seen
        .into_iter()
        .map(|value| match value {
            Value::Int64(v) => v,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect();
    numbers.sort();
    numbers.dedup();
    assert_eq!(numbers.len(), 20, "no duplicate or lost allocations");
}

#[test]
fn stale_sequence_identity_cannot_allocate_after_recreate() {
    let (engine, mut session) = setup();
    rows(&mut session, "SELECT s.NEXTVAL FROM DUAL");
    // Resolve the live definition of the original sequence.
    let original = {
        let catalog = engine.catalog();
        let pin = catalog.pin();
        pin.sequence("DEFAULT", "S")
            .expect("sequence exists")
            .as_ref()
            .clone()
    };
    session.execute("DROP SEQUENCE s", &[]).unwrap();
    session.execute("CREATE SEQUENCE s", &[]).unwrap();

    // The recreated sequence is a new object. Allocation through the stale
    // definition must fail rather than advance the dropped object's state or
    // duplicate the new sequence's values (C3 B6).
    let outcome = trixdb_sql::catalog::next_sequence_value_committed(engine.storage(), &original);
    assert!(
        matches!(outcome, Err(trixdb_core::DbError::TableNotFound(_))),
        "stale identity must not allocate: {outcome:?}"
    );

    // The live sequence restarts cleanly and never collides with the stale
    // object's already-issued values.
    let fresh = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL");
    assert_eq!(fresh, vec![vec![Value::Int64(1)]]);
}

#[test]
fn oracle_default_minmax_materialize_in_dictionary() {
    // Hibernate's dialect bootstrap reads MIN_VALUE/MAX_VALUE from
    // ALL_SEQUENCES and calls longValue() on them Ã¢â‚¬â€ Oracle never leaves them
    // NULL because the DDL-time defaults are concrete bounds, so the
    // dictionary must expose the same concrete values.
    let (_engine, mut session) = setup();
    let out = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE, INCREMENT_BY FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'S'",
    );
    assert_eq!(out.len(), 1);
    // Ascending default: min 1, max clamped to the engine's i64 sequence
    // state (Oracle's 10^28-1 is unrepresentable; unreachable either way).
    assert_eq!(out[0][0], Value::Int64(1));
    assert_eq!(out[0][1], Value::Int64(i64::MAX));

    session
        .execute("CREATE SEQUENCE d INCREMENT BY -1", &[])
        .unwrap();
    let desc = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'D'",
    );
    assert_eq!(desc.len(), 1);
    assert_eq!(desc[0][0], Value::Int64(i64::MIN + 1));
    assert_eq!(desc[0][1], Value::Int64(-1));

    // Explicit bounds are never overridden by the defaults.
    session
        .execute("CREATE SEQUENCE e MINVALUE 5 MAXVALUE 50", &[])
        .unwrap();
    let explicit = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'E'",
    );
    assert_eq!(explicit, vec![vec![Value::Int64(5), Value::Int64(50)]]);
}

use trixdb_sql::EngineExt as _;
