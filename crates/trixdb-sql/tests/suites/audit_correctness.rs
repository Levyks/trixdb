use trixdb_core::{DbError, Value};
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine_session() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::oracle());
    (engine, session)
}

fn rows_and_width(result: Execution) -> (usize, Vec<Vec<Value>>) {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows")
    };
    let width = rows.columns().len();
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    (width, out)
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    rows_and_width(result).1
}

fn int_rows(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

#[tokio::test]
async fn unicode_sql_round_trips_through_hidden_rowid_preprocessing() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE unicode_t (s VARCHAR2(200))", &[])
        .await
        .unwrap();
    let text = "cafÃ© ðŸš€ ";
    let literal_result = session
        .execute(&format!("SELECT '{text}' FROM DUAL"), &[])
        .await
        .unwrap();
    assert_eq!(
        rows(literal_result),
        vec![vec![Value::Varchar(text.to_string())]],
        "literal alone should round-trip"
    );
    session
        .execute(&format!("INSERT INTO unicode_t VALUES ('{text}')"), &[])
        .await
        .unwrap();

    let result = session
        .execute(
            &format!("SELECT _rowid, s FROM unicode_t WHERE s = '{text}'"),
            &[],
        )
        .await
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][1], Value::Varchar(text.to_string()));
}

#[tokio::test]
async fn order_by_non_projected_input_column_preserves_projection_shape() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE order_t (a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO order_t VALUES (1, 3), (2, 1), (3, 2)", &[])
        .await
        .unwrap();

    let result = session
        .execute("SELECT a FROM order_t ORDER BY b", &[])
        .await
        .unwrap();
    let (width, rows) = rows_and_width(result);
    assert_eq!(width, 1);
    assert_eq!(rows, int_rows(&[2, 3, 1]));

    session
        .execute("CREATE TABLE order_group_t (a INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO order_group_t VALUES (3), (3), (3), (2), (1), (1)",
            &[],
        )
        .await
        .unwrap();
    let result = session
        .execute(
            "SELECT COUNT(*) FROM order_group_t GROUP BY a ORDER BY a DESC",
            &[],
        )
        .await
        .unwrap();
    let (width, grouped_rows) = rows_and_width(result);
    assert_eq!(width, 1);
    assert_eq!(grouped_rows, int_rows(&[3, 1, 2]));

    let err = session
        .execute("SELECT DISTINCT a FROM order_t ORDER BY b", &[])
        .await
        .unwrap_err();
    assert!(
        matches!(err, DbError::DistinctOrderByNotSelected(_)),
        "DISTINCT ORDER BY must reference a projected expression, got {err:?}"
    );
    assert_eq!(trixdb_core::codes::oracle(&err), 1791);
}

#[tokio::test]
async fn desc_and_explicit_null_ordering_are_oracle_correct() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE null_order_t (id INTEGER, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO null_order_t VALUES (1, NULL), (2, 10), (3, 5)",
            &[],
        )
        .await
        .unwrap();

    let result = session
        .execute("SELECT id FROM null_order_t ORDER BY v DESC", &[])
        .await
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 2, 3]));

    let result = session
        .execute(
            "SELECT id FROM null_order_t ORDER BY v DESC NULLS LAST",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows(result), int_rows(&[2, 3, 1]));

    let result = session
        .execute(
            "SELECT id FROM null_order_t ORDER BY v ASC NULLS FIRST",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 3, 2]));
}

#[tokio::test]
async fn rownum_predicates_use_oracle_numbering_semantics() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE rownum_t (id INTEGER, flag VARCHAR2(1))", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO rownum_t VALUES (1, 'n'), (2, 'y'), (3, 'y'), (4, 'y')",
            &[],
        )
        .await
        .unwrap();

    let result = session
        .execute("SELECT id FROM rownum_t WHERE ROWNUM = 2", &[])
        .await
        .unwrap();
    assert!(rows(result).is_empty());

    let result = session
        .execute(
            "SELECT id FROM rownum_t WHERE flag = 'y' AND ROWNUM <= 2",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows(result), int_rows(&[2, 3]));

    let result = session
        .execute("SELECT id FROM rownum_t WHERE ROWNUM <= 2", &[])
        .await
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 2]));
}

#[tokio::test]
async fn oracle_plus_outer_join_marker_is_rejected_not_inner_joined() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE plus_a (id INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE plus_b (id INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO plus_a VALUES (1)", &[])
        .await
        .unwrap();

    let err = session
        .execute(
            "SELECT a.id FROM plus_a a, plus_b b WHERE a.id = b.id(+)",
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, DbError::Unsupported(_)),
        "expected Unsupported, got {err:?}"
    );
}

#[tokio::test]
async fn like_escape_makes_wildcards_literal() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE like_t (s VARCHAR2(20))", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO like_t VALUES ('100%'), ('100x'), ('10_')", &[])
        .await
        .unwrap();

    let result = session
        .execute("SELECT s FROM like_t WHERE s LIKE '100!%' ESCAPE '!'", &[])
        .await
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Varchar("100%".into())]]);

    let result = session
        .execute("SELECT s FROM like_t WHERE s LIKE '10!_' ESCAPE '!'", &[])
        .await
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Varchar("10_".into())]]);
}

#[tokio::test]
async fn repeated_named_bind_reuses_same_positional_slot() {
    let (_engine, mut session) = engine_session();
    let result = session
        .execute(
            "SELECT :x, :x, :y FROM DUAL",
            &[
                Value::Varchar("first".into()),
                Value::Varchar("second".into()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        rows(result),
        vec![vec![
            Value::Varchar("first".into()),
            Value::Varchar("first".into()),
            Value::Varchar("second".into()),
        ]]
    );
}

#[tokio::test]
async fn group_by_rejects_non_grouped_non_aggregate_references() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE group_t (a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO group_t VALUES (1, 10), (2, 10)", &[])
        .await
        .unwrap();

    for sql in [
        "SELECT a, COUNT(*) FROM group_t GROUP BY b",
        "SELECT a, COUNT(*) FROM group_t",
        "SELECT b, COUNT(*) FROM group_t GROUP BY b HAVING a = 1",
    ] {
        let err = session.execute(sql, &[]).await.unwrap_err();
        assert!(
            matches!(err, DbError::TypeMismatch(_)),
            "{sql}: expected TypeMismatch, got {err:?}"
        );
    }

    let result = session
        .execute(
            "SELECT b, COUNT(*) FROM group_t GROUP BY b HAVING COUNT(*) = 2",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Int64(10), Value::Int64(2)]]);
}
