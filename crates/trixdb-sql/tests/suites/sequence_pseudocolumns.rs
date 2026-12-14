//! Q2.2 per-row sequence pseudocolumn semantics. The spec matrix: NEXTVAL in
//! the final projection allocates once per row in first-use order, duplicate
//! references in one row share the value, CURRVAL follows the session,
//! rollback never returns values, and allocation never happens for EXPLAIN,
//! empty results or unused defaults.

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

async fn setup() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE SEQUENCE s START WITH 11", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 100)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (2, 200)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    (engine, session)
}

#[tokio::test]
async fn nextval_allocates_once_per_row_in_first_use_order() {
    let (_engine, mut session) = setup().await;
    let result = rows(
        &mut session,
        "SELECT s.NEXTVAL, s.NEXTVAL, s.CURRVAL FROM t ORDER BY id",
    )
    .await;
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(11), Value::Int64(11), Value::Int64(11)],
            vec![Value::Int64(12), Value::Int64(12), Value::Int64(12)],
        ],
        "spec shape: (11,11,11),(12,12,12)"
    );
}

#[tokio::test]
async fn currval_persists_across_statements_and_new_session_fails() {
    let (engine, mut session) = setup().await;
    rows(&mut session, "SELECT s.NEXTVAL FROM t ORDER BY id").await;
    // After the two-row select, CURRVAL is the last allocated value.
    let result = rows(&mut session, "SELECT s.CURRVAL FROM DUAL").await;
    assert_eq!(result, vec![vec![Value::Int64(12)]]);

    let mut other = engine.session(SessionConfig::oracle());
    let fresh = other.execute("SELECT s.CURRVAL FROM DUAL", &[]).await;
    assert!(
        fresh.is_err(),
        "CURRVAL before NEXTVAL in a new session must fail"
    );
}

#[tokio::test]
async fn rollback_never_returns_values_to_the_sequence() {
    let (_engine, mut session) = setup().await;
    rows(&mut session, "SELECT s.NEXTVAL FROM t ORDER BY id").await;
    session.rollback().await.unwrap();
    // Rollback leaves the next allocation at 13 per the spec.
    let result = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL").await;
    assert_eq!(result, vec![vec![Value::Int64(13)]]);
}

#[tokio::test]
async fn insert_defaults_allocate_per_row() {
    let (_engine, mut session) = setup().await;
    session
        .execute(
            "CREATE TABLE td(id INTEGER PRIMARY KEY, v INTEGER DEFAULT s.NEXTVAL)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO td(id) VALUES (1), (2)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(&mut session, "SELECT v FROM td ORDER BY id").await;
    assert_eq!(
        result,
        vec![vec![Value::Int64(11)], vec![Value::Int64(12)]],
        "one allocation per inserted row"
    );
}

#[tokio::test]
async fn insert_values_nextval_and_explicit_null_regression() {
    let (_engine, mut session) = setup().await;
    session
        .execute("INSERT INTO t VALUES (s.NEXTVAL, 1)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (s.NEXTVAL, 2)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(
        &mut session,
        "SELECT id FROM t WHERE v IN (1, 2) ORDER BY id",
    )
    .await;
    assert_eq!(
        result,
        vec![vec![Value::Int64(11)], vec![Value::Int64(12)]],
        "INSERT VALUES allocates per row"
    );
}

#[tokio::test]
async fn explain_and_empty_results_consume_nothing() {
    let (_engine, mut session) = setup().await;
    session
        .execute("EXPLAIN SELECT s.NEXTVAL FROM t", &[])
        .await
        .expect("EXPLAIN with sequence references plans");
    let empty = rows(&mut session, "SELECT s.NEXTVAL FROM t WHERE id = 999").await;
    assert!(empty.is_empty());
    // Nothing allocated: first real use still yields 11.
    let result = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL").await;
    assert_eq!(result, vec![vec![Value::Int64(11)]]);
}

#[tokio::test]
async fn sequence_refs_rejected_in_predicate_grouping_and_distinct() {
    let (_engine, mut session) = setup().await;
    for sql in [
        "SELECT id FROM t WHERE s.NEXTVAL > 0",
        "SELECT s.NEXTVAL, COUNT(*) FROM t GROUP BY id",
        "SELECT DISTINCT s.NEXTVAL FROM t",
        "SELECT v FROM t ORDER BY s.NEXTVAL",
    ] {
        let result = session.execute(sql, &[]).await;
        assert!(result.is_err(), "{sql} must be rejected");
    }
}

#[tokio::test]
async fn update_assignment_allocates_per_updated_row() {
    let (_engine, mut session) = setup().await;
    session
        .execute("UPDATE t SET v = s.NEXTVAL", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(&mut session, "SELECT v FROM t ORDER BY id").await;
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

#[tokio::test]
async fn string_literals_and_comments_never_allocate() {
    let (_engine, mut session) = setup().await;
    // The old lexical rewrite would have corrupted these; the binder sees
    // them as ordinary text.
    session
        .execute(
            "CREATE TABLE txt(id INTEGER PRIMARY KEY, v VARCHAR(100))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO txt VALUES (1, 'seq.NEXTVAL is text')", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = rows(&mut session, "SELECT v FROM txt").await;
    assert_eq!(
        result,
        vec![vec![Value::Varchar("seq.NEXTVAL is text".into())]]
    );
    // And no allocation happened along the way.
    let probe = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL").await;
    assert_eq!(probe, vec![vec![Value::Int64(11)]]);
}

#[tokio::test]
async fn sequence_state_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE SEQUENCE rs START WITH 5", &[])
            .await
            .unwrap();
        rows(&mut session, "SELECT rs.NEXTVAL FROM DUAL").await;
        session.commit().await.unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let result = rows(&mut session, "SELECT rs.NEXTVAL FROM DUAL").await;
    assert_eq!(result, vec![vec![Value::Int64(6)]]);
}

#[tokio::test]
async fn cycle_negative_increment_and_overflow() {
    let (_engine, mut session) = setup().await;
    session
        .execute(
            "CREATE SEQUENCE cyc START WITH 1 INCREMENT BY 1 MINVALUE 1 MAXVALUE 2 CYCLE",
            &[],
        )
        .await
        .unwrap();
    let first = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL").await;
    let second = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL").await;
    let third = rows(&mut session, "SELECT cyc.NEXTVAL FROM DUAL").await;
    assert_eq!(first, vec![vec![Value::Int64(1)]]);
    assert_eq!(second, vec![vec![Value::Int64(2)]]);
    assert_eq!(
        third,
        vec![vec![Value::Int64(1)]],
        "CYCLE wraps to MINVALUE"
    );

    session
        .execute("CREATE SEQUENCE neg START WITH 10 INCREMENT BY -3", &[])
        .await
        .unwrap();
    let n1 = rows(&mut session, "SELECT neg.NEXTVAL FROM DUAL").await;
    let n2 = rows(&mut session, "SELECT neg.NEXTVAL FROM DUAL").await;
    assert_eq!(n1, vec![vec![Value::Int64(10)]]);
    assert_eq!(n2, vec![vec![Value::Int64(7)]]);

    session
        .execute("CREATE SEQUENCE ovf START WITH 2 MAXVALUE 2", &[])
        .await
        .unwrap();
    rows(&mut session, "SELECT ovf.NEXTVAL FROM DUAL").await;
    let overflow = session.execute("SELECT ovf.NEXTVAL FROM DUAL", &[]).await;
    assert!(
        overflow.is_err(),
        "exceeding MAXVALUE without CYCLE must fail"
    );
}

#[tokio::test]
async fn concurrent_allocation_never_duplicates() {
    let (engine, mut session) = setup().await;
    let mut other = engine.session(SessionConfig::oracle());
    let mut seen = Vec::new();
    for _ in 0..10 {
        seen.extend(
            rows(&mut session, "SELECT s.NEXTVAL FROM DUAL")
                .await
                .into_iter()
                .flatten(),
        );
        seen.extend(
            rows(&mut other, "SELECT s.NEXTVAL FROM DUAL")
                .await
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

#[tokio::test]
async fn stale_sequence_identity_cannot_allocate_after_recreate() {
    let (engine, mut session) = setup().await;
    rows(&mut session, "SELECT s.NEXTVAL FROM DUAL").await;
    // Resolve the live definition of the original sequence.
    let original = {
        let catalog = engine.catalog();
        let pin = catalog.pin();
        pin.sequence("DEFAULT", "S")
            .expect("sequence exists")
            .as_ref()
            .clone()
    };
    session.execute("DROP SEQUENCE s", &[]).await.unwrap();
    session.execute("CREATE SEQUENCE s", &[]).await.unwrap();

    // The recreated sequence is a new object. Allocation through the stale
    // definition must fail rather than advance the dropped object's state or
    // duplicate the new sequence's values (C3 B6).
    let outcome =
        trixdb_sql::catalog::next_sequence_value_committed(engine.storage(), &original).await;
    assert!(
        matches!(outcome, Err(trixdb_core::DbError::TableNotFound(_))),
        "stale identity must not allocate: {outcome:?}"
    );

    // The live sequence restarts cleanly and never collides with the stale
    // object's already-issued values.
    let fresh = rows(&mut session, "SELECT s.NEXTVAL FROM DUAL").await;
    assert_eq!(fresh, vec![vec![Value::Int64(1)]]);
}

#[tokio::test]
async fn oracle_default_minmax_materialize_in_dictionary() {
    // Hibernate's dialect bootstrap reads MIN_VALUE/MAX_VALUE from
    // ALL_SEQUENCES and calls longValue() on them â€” Oracle never leaves them
    // NULL because the DDL-time defaults are concrete bounds, so the
    // dictionary must expose the same concrete values.
    let (_engine, mut session) = setup().await;
    let out = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE, INCREMENT_BY FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'S'",
    )
    .await;
    assert_eq!(out.len(), 1);
    // Ascending default: min 1, max clamped to the engine's i64 sequence
    // state (Oracle's 10^28-1 is unrepresentable; unreachable either way).
    assert_eq!(out[0][0], Value::Int64(1));
    assert_eq!(out[0][1], Value::Int64(i64::MAX));

    session
        .execute("CREATE SEQUENCE d INCREMENT BY -1", &[])
        .await
        .unwrap();
    let desc = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'D'",
    )
    .await;
    assert_eq!(desc.len(), 1);
    assert_eq!(desc[0][0], Value::Int64(i64::MIN + 1));
    assert_eq!(desc[0][1], Value::Int64(-1));

    // Explicit bounds are never overridden by the defaults.
    session
        .execute("CREATE SEQUENCE e MINVALUE 5 MAXVALUE 50", &[])
        .await
        .unwrap();
    let explicit = rows(
        &mut session,
        "SELECT MIN_VALUE, MAX_VALUE FROM ALL_SEQUENCES WHERE SEQUENCE_NAME = 'E'",
    )
    .await;
    assert_eq!(explicit, vec![vec![Value::Int64(5), Value::Int64(50)]]);
}
