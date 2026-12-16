//! SELECT DISTINCT + ORDER BY: Oracle requires every ordering expression to
//! appear in the select list (ORA-01791 otherwise); when it does, the sort
//! key is the projected output column even though DISTINCT collapses rows
//! before sorting. Regression coverage for the application-acceptance shape
//! `SELECT DISTINCT t.a, t.b ... ORDER BY t.b` (Hibernate pagination idiom).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_engine::result::{Execution};
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE m (id NUMBER PRIMARY KEY, asset VARCHAR2(20), model VARCHAR2(20))",
            &[],
        )
        .unwrap();
    for (id, asset, model) in [
        (1, "c-asset", "mb"),
        (2, "a-asset", "mb"),
        (3, "b-asset", "other"),
    ] {
        session
            .execute(
                &format!("INSERT INTO m (id, asset, model) VALUES ({id}, '{asset}', '{model}')"),
                &[],
            )
            .unwrap();
    }
    session.execute("COMMIT", &[]).unwrap();
    session
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!()
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[test]
fn distinct_order_by_qualified_selected_column() {
    let mut session = fixture();
    // The exact failing shape: qualified ORDER BY reference to a selected
    // column under DISTINCT, no output aliases.
    let result = session
        .execute(
            "SELECT DISTINCT t.id, t.asset FROM m t WHERE t.model = 'mb' ORDER BY t.asset ASC",
            &[],
        )
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Varchar("a-asset".into()));
    assert_eq!(rows[1][1], Value::Varchar("c-asset".into()));
}

#[test]
fn distinct_order_by_aliased_projection() {
    let mut session = fixture();
    // Hibernate pagination shape: aliased projection, qualified ORDER BY.
    let result = session
        .execute(
            "SELECT DISTINCT t.id AS id1_, t.asset AS asset2_ FROM m t ORDER BY t.asset ASC",
            &[],
        )
        .unwrap();
    let rows = rows(result);
    let assets: Vec<&Value> = rows.iter().map(|r| &r[1]).collect();
    assert_eq!(
        assets,
        vec![
            &Value::Varchar("a-asset".into()),
            &Value::Varchar("b-asset".into()),
            &Value::Varchar("c-asset".into()),
        ]
    );
}

#[test]
fn distinct_order_by_output_alias_still_wins() {
    let mut session = fixture();
    let result = session
        .execute(
            "SELECT DISTINCT t.asset AS a1 FROM m t ORDER BY a1 DESC",
            &[],
        )
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows[0][0], Value::Varchar("c-asset".into()));
    assert_eq!(rows[2][0], Value::Varchar("a-asset".into()));
}

#[test]
fn distinct_order_by_ordinal() {
    let mut session = fixture();
    let result = session
        .execute("SELECT DISTINCT t.asset FROM m t ORDER BY 1 DESC", &[])
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows[0][0], Value::Varchar("c-asset".into()));
}

#[test]
fn distinct_order_by_unselected_expression_fails_honestly() {
    let mut session = fixture();
    // `model` is not in the select list: Oracle raises ORA-01791. TrixDB
    // must fail honestly rather than sort by collapsing input values.
    let result = session.execute("SELECT DISTINCT t.asset FROM m t ORDER BY t.model", &[]);
    let err = result.expect_err("unselected ORDER BY term must fail");
    assert!(
        matches!(err, trixdb_core::DbError::DistinctOrderByNotSelected(_)),
        "structured DistinctOrderByNotSelected expected, got {err:?}"
    );
    assert_eq!(
        trixdb_sql::oracle::code(&err),
        1791,
        "exact Oracle vendor code"
    );
}

#[test]
fn non_distinct_order_by_source_column_still_works() {
    let mut session = fixture();
    // Without DISTINCT, ordering by a non-selected source column is legal
    // (input-carry path) Ã¢â‚¬â€ regression guard that the distinct rule did not
    // tighten the general case.
    let result = session
        .execute("SELECT t.asset FROM m t ORDER BY t.id DESC", &[])
        .unwrap();
    let rows = rows(result);
    assert_eq!(rows[0][0], Value::Varchar("b-asset".into()));
}


use trixdb_sql::EngineExt as _;
