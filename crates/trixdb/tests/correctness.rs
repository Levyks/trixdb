//! Behavioral regressions for the correctness contracts in ROADMAP.md.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Outcome, Value};

fn scalar(session: &mut trixdb::Session, sql: &str) -> Value {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows from {sql}");
    };
    let mut rows = rows.into_rows().unwrap();
    assert_eq!(rows.len(), 1, "{sql}");
    rows.remove(0).values.remove(0)
}

fn ids(session: &mut trixdb::Session, sql: &str) -> Vec<i64> {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows from {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| match &row.values[0] {
            Value::Int64(value) => *value,
            other => panic!("expected integer id, got {other:?}"),
        })
        .collect()
}

#[test]
fn between_is_and_of_two_comparisons_with_sql_three_valued_logic() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT 10 BETWEEN NULL AND 5 FROM DUAL"),
        Value::Bool(false)
    );
    assert_eq!(
        scalar(&mut session, "SELECT 10 NOT BETWEEN NULL AND 5 FROM DUAL"),
        Value::Bool(true)
    );
    assert_eq!(
        scalar(&mut session, "SELECT 10 BETWEEN 1 AND NULL FROM DUAL"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT 10 BETWEEN NULL AND 20 FROM DUAL"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT 10 NOT BETWEEN 1 AND NULL FROM DUAL"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT NULL BETWEEN 1 AND 5 FROM DUAL"),
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT NULL NOT BETWEEN 20 AND 5 FROM DUAL"),
        Value::Null
    );

    session
        .execute(
            "CREATE TABLE between_rows (id NUMBER PRIMARY KEY, v NUMBER, lo NUMBER, hi NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO between_rows VALUES (1, 10, NULL, 5), (2, 10, 1, NULL), (3, NULL, 1, 20), (4, 10, 1, 20)",
            &[],
        )
        .unwrap();
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM between_rows WHERE v NOT BETWEEN lo AND 5 ORDER BY id"
        ),
        vec![1, 2, 4]
    );
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM between_rows WHERE v BETWEEN lo AND 5 ORDER BY id"
        ),
        Vec::<i64>::new()
    );
    assert_eq!(
        ids(
            &mut session,
            "SELECT id FROM between_rows WHERE v NOT BETWEEN lo AND hi ORDER BY id"
        ),
        vec![1]
    );
}

#[test]
fn not_between_keeps_unmatched_outer_join_rows() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE outer_left (id NUMBER PRIMARY KEY, v NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE outer_right (id NUMBER PRIMARY KEY, lo NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO outer_left VALUES (1, 10)", &[])
        .unwrap();
    // With no matching right row the right side is NULL. `10 >= NULL` is
    // UNKNOWN, `10 <= 5` is FALSE, so `10 NOT BETWEEN NULL AND 5` is TRUE and
    // the outer row must survive; the join cannot be reduced to an inner join.
    assert_eq!(
        ids(
            &mut session,
            "SELECT l.id FROM outer_left l LEFT JOIN outer_right r ON l.id = r.id \
             WHERE l.v NOT BETWEEN r.lo AND 5 ORDER BY l.id"
        ),
        vec![1]
    );
}

#[test]
fn deferred_cursor_batch_survives_intervening_work_and_reset_refusal() {
    use std::num::NonZeroUsize;
    use trixdb::FetchLimits;

    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE stream_t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("INSERT INTO stream_t VALUES (1), (2), (3)", &[])
        .unwrap();
    session.commit().unwrap();

    let mut cursor = session
        .query("SELECT id FROM stream_t ORDER BY id", &[])
        .unwrap();
    // One row fits the byte budget; the second row is pulled and retained as
    // the deferred pending row.
    let first = cursor
        .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 8))
        .unwrap();
    assert_eq!(first.rows.len(), 1);
    assert!(!first.eof);

    // A different call on the session (including a commit and a reset
    // refusal) must not disturb the cursor's frozen cut or pending row.
    session
        .execute("INSERT INTO stream_t VALUES (4)", &[])
        .unwrap();
    session.commit().unwrap();
    assert!(
        session.reset().is_err(),
        "open streaming cursor refuses reset"
    );
    let second = cursor
        .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 8))
        .unwrap();
    assert_eq!(second.rows.len(), 1);
    let third = cursor
        .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 8))
        .unwrap();
    assert_eq!(third.rows.len(), 1);
    assert!(third.eof);
    let ids: Vec<i64> = first
        .rows
        .into_iter()
        .chain(second.rows)
        .chain(third.rows)
        .map(|row| match row.values[0] {
            Value::Int64(id) => id,
            ref other => panic!("expected id, got {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec![1, 2, 3], "cursor keeps its original snapshot");
    drop(cursor);
    session.reset().unwrap();
}



