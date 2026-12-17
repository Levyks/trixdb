#[allow(unused_imports)]
use trixdb_core::{DbError, Value};
use trixdb_engine::result::Execution;
use trixdb_sql::{Engine, Outcome, SessionConfig};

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

#[test]
fn unicode_sql_round_trips_through_hidden_rowid_preprocessing() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE unicode_t (s VARCHAR2(200))", &[])
        .unwrap();
    let text = "cafÃƒÂ© Ã°Å¸Å¡â‚¬ ";
    let literal_result = session
        .execute(&format!("SELECT '{text}' FROM DUAL"), &[])
        .unwrap();
    assert_eq!(
        rows(literal_result),
        vec![vec![Value::Varchar(text.to_string())]],
        "literal alone should round-trip"
    );
    session
        .execute(&format!("INSERT INTO unicode_t VALUES ('{text}')"), &[])
        .unwrap();

    let result = session
        .execute(
            &format!("SELECT _rowid, s FROM unicode_t WHERE s = '{text}'"),
            &[],
        )
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][1], Value::Varchar(text.to_string()));
}

#[test]
fn order_by_non_projected_input_column_preserves_projection_shape() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE order_t (a INTEGER, b INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO order_t VALUES (1, 3), (2, 1), (3, 2)", &[])
        .unwrap();

    let result = session
        .execute("SELECT a FROM order_t ORDER BY b", &[])
        .unwrap();
    let (width, rows) = rows_and_width(result);
    assert_eq!(width, 1);
    assert_eq!(rows, int_rows(&[2, 3, 1]));

    session
        .execute("CREATE TABLE order_group_t (a INTEGER)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO order_group_t VALUES (3), (3), (3), (2), (1), (1)",
            &[],
        )
        .unwrap();
    let result = session
        .execute(
            "SELECT COUNT(*) FROM order_group_t GROUP BY a ORDER BY a DESC",
            &[],
        )
        .unwrap();
    let (width, grouped_rows) = rows_and_width(result);
    assert_eq!(width, 1);
    assert_eq!(grouped_rows, int_rows(&[3, 1, 2]));

    let err = session
        .execute("SELECT DISTINCT a FROM order_t ORDER BY b", &[])
        .unwrap_err();
    assert!(
        matches!(err, DbError::DistinctOrderByNotSelected(_)),
        "DISTINCT ORDER BY must reference a projected expression, got {err:?}"
    );
    assert_eq!(trixdb_sql::oracle::code(&err), 1791);
}

#[test]
fn desc_and_explicit_null_ordering_are_oracle_correct() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE null_order_t (id INTEGER, v INTEGER)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO null_order_t VALUES (1, NULL), (2, 10), (3, 5)",
            &[],
        )
        .unwrap();

    let result = session
        .execute("SELECT id FROM null_order_t ORDER BY v DESC", &[])
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 2, 3]));

    let result = session
        .execute(
            "SELECT id FROM null_order_t ORDER BY v DESC NULLS LAST",
            &[],
        )
        .unwrap();
    assert_eq!(rows(result), int_rows(&[2, 3, 1]));

    let result = session
        .execute(
            "SELECT id FROM null_order_t ORDER BY v ASC NULLS FIRST",
            &[],
        )
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 3, 2]));
}

#[test]
fn rownum_predicates_use_oracle_numbering_semantics() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE rownum_t (id INTEGER, flag VARCHAR2(1))", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO rownum_t VALUES (1, 'n'), (2, 'y'), (3, 'y'), (4, 'y')",
            &[],
        )
        .unwrap();

    let result = session
        .execute("SELECT id FROM rownum_t WHERE ROWNUM = 2", &[])
        .unwrap();
    assert!(rows(result).is_empty());

    let result = session
        .execute(
            "SELECT id FROM rownum_t WHERE flag = 'y' AND ROWNUM <= 2",
            &[],
        )
        .unwrap();
    assert_eq!(rows(result), int_rows(&[2, 3]));

    let result = session
        .execute("SELECT id FROM rownum_t WHERE ROWNUM <= 2", &[])
        .unwrap();
    assert_eq!(rows(result), int_rows(&[1, 2]));
}

#[test]
fn oracle_plus_outer_join_marker_keeps_the_preserved_row() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE plus_a (id INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE TABLE plus_b (id INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO plus_a VALUES (1)", &[])
        .unwrap();

    // The marked table is optional: the unmatched row of plus_a survives.
    let execution = session
        .execute(
            "SELECT a.id, b.id FROM plus_a a, plus_b b WHERE a.id = b.id(+)",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].values[1].is_null());
}

#[test]
fn like_escape_makes_wildcards_literal() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE like_t (s VARCHAR2(20))", &[])
        .unwrap();
    session
        .execute("INSERT INTO like_t VALUES ('100%'), ('100x'), ('10_')", &[])
        .unwrap();

    let result = session
        .execute("SELECT s FROM like_t WHERE s LIKE '100!%' ESCAPE '!'", &[])
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Varchar("100%".into())]]);

    let result = session
        .execute("SELECT s FROM like_t WHERE s LIKE '10!_' ESCAPE '!'", &[])
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Varchar("10_".into())]]);
}

#[test]
fn repeated_named_bind_reuses_same_positional_slot() {
    let (_engine, mut session) = engine_session();
    let result = session
        .execute(
            "SELECT :x, :x, :y FROM DUAL",
            &[
                Value::Varchar("first".into()),
                Value::Varchar("second".into()),
            ],
        )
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

#[test]
fn group_by_rejects_non_grouped_non_aggregate_references() {
    let (_engine, mut session) = engine_session();
    session
        .execute("CREATE TABLE group_t (a INTEGER, b INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO group_t VALUES (1, 10), (2, 10)", &[])
        .unwrap();

    // Oracle raises ORA-00979 for the grouped queries and ORA-00937 without a
    // GROUP BY.
    use trixdb_core::Rule;
    for (sql, rule) in [
        (
            "SELECT a, COUNT(*) FROM group_t GROUP BY b",
            Rule::SelectNotGrouped,
        ),
        (
            "SELECT a, COUNT(*) FROM group_t",
            Rule::SelectNotSingleGroup,
        ),
        (
            "SELECT b, COUNT(*) FROM group_t GROUP BY b HAVING a = 1",
            Rule::HavingNotGrouped,
        ),
    ] {
        let err = session.execute(sql, &[]).unwrap_err();
        assert!(
            matches!(&err, DbError::Rule(found) if *found == rule),
            "{sql}: expected {rule:?}, got {err:?}"
        );
    }

    let result = session
        .execute(
            "SELECT b, COUNT(*) FROM group_t GROUP BY b HAVING COUNT(*) = 2",
            &[],
        )
        .unwrap();
    assert_eq!(rows(result), vec![vec![Value::Int64(10), Value::Int64(2)]]);
}

#[test]
fn bind_dependent_result_type_matches_between_planned_and_generic_execution() {
    let (_engine, mut session) = engine_session();
    // First execution compiles and caches the query program from the template
    // whose untyped bind slot has only a placeholder type. The descriptor of
    // the result must still follow the runtime bind value.
    for _ in 0..2 {
        let result = session
            .execute("SELECT :1 * 2 FROM DUAL", &[Value::Float64(1.25)])
            .unwrap();
        let Outcome::Rows(mut cursor) = result.outcome else {
            panic!("expected rows")
        };
        assert_eq!(cursor.schema()[0].data_type, trixdb_core::DataType::Float64);
        let fetched = cursor.fetch(10, 1 << 20).unwrap();
        assert_eq!(fetched[0].values, vec![Value::Float64(2.5)]);
    }
    // The cached program is generic for another runtime bind type as well.
    let result = session
        .execute("SELECT :1 * 2 FROM DUAL", &[Value::Int64(21)])
        .unwrap();
    let Outcome::Rows(mut cursor) = result.outcome else {
        panic!("expected rows")
    };
    assert_eq!(cursor.schema()[0].data_type, trixdb_core::DataType::Int64);
    let fetched = cursor.fetch(10, 1 << 20).unwrap();
    assert_eq!(fetched[0].values, vec![Value::Int64(42)]);
}

use trixdb_sql::EngineExt as _;
